//! 启动器持有唯一的本机管道服务端；中继只回答按尝试 ID 查询的内存快照。
//! 不复用插件凭据、启动握手或 app-server 的输入管道。
use super::Observer;
use crate::uuid::Uuid;
use codey_plugin_sdk::appserver::{DesktopEvidence, DesktopTarget};
use std::io::{self, Read, Write};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

pub(crate) const ENV: &str = "CODEY_DESKTOP_EVIDENCE_PIPE";
const MAX_REPLY: usize = 256 * 1024;
static CHANNEL: tokio::sync::Mutex<Option<Channel>> = tokio::sync::Mutex::const_new(None);
static RELAY: OnceLock<Mutex<Observer>> = OnceLock::new();

struct Channel {
    server: NamedPipeServer,
    hello: Option<(Uuid, Uuid)>,
}

fn name(id: Uuid) -> String {
    format!(r"\\.\pipe\codey-evidence-{id}")
}

pub(crate) async fn prepare(environment: &mut Vec<(String, String)>, enabled: bool) {
    let mut slot = CHANNEL.lock().await;
    *slot = None;
    if !enabled {
        return;
    }
    let (id, relay, host) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    match ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .create(name(id))
    {
        Ok(server) => {
            *slot = Some(Channel {
                server,
                hello: Some((relay, host)),
            });
            environment.push((ENV.into(), format!("{id},{relay},{host}")));
        }
        Err(e) => eprintln!("Codey 桌面观察管道不可用：{e}"),
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        // 不等运行时回收未完成的异步读；立即解除中继侧的阻塞读取。
        let _ = self.server.disconnect();
    }
}

impl Channel {
    async fn query(&mut self, key: &str) -> io::Result<DesktopEvidence> {
        if let Some((relay, host)) = self.hello.take() {
            let mut peer = [0; 16];
            self.server.read_exact(&mut peer).await?;
            if &peer != relay.as_bytes() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.server.write_all(host.as_bytes()).await?;
        }
        self.server.write_u8(key.len() as u8).await?;
        self.server.write_all(key.as_bytes()).await?;
        let len = self.server.read_u32().await? as usize;
        if len > MAX_REPLY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; len];
        self.server.read_exact(&mut bytes).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

pub(crate) async fn read(target: Option<&DesktopTarget>) -> DesktopEvidence {
    let mut slot = CHANNEL.lock().await;
    // 启动中的探测不能消费尚未连接的通道。
    if let Some(channel) = slot.as_ref()
        && channel.hello.is_some()
        && !matches!(
            tokio::time::timeout(Duration::from_secs(1), channel.server.connect()).await,
            Ok(Ok(()))
        )
    {
        return DesktopEvidence::default();
    }
    // 取消或超时不复用半帧；旧进程断开后绝不返回上次的缓存。
    let Some(mut channel) = slot.take() else {
        return DesktopEvidence::default();
    };
    let key = target.map_or("", |t| &t.attempt_id);
    let Ok(Ok(reply)) = tokio::time::timeout(Duration::from_secs(1), channel.query(key)).await
    else {
        return DesktopEvidence::default();
    };
    *slot = Some(channel);
    if target.is_some_and(|t| Some(&t.endpoint) != reply.endpoint.as_ref()) {
        return DesktopEvidence {
            conflict: true,
            ..DesktopEvidence::default()
        };
    }
    reply
}

pub(crate) fn start() {
    let Ok(value) = std::env::var(ENV) else {
        return;
    };
    let observer = RELAY.get_or_init(|| Mutex::new(Observer::new()));
    if let Err(e) = std::thread::Builder::new()
        .name("codey-desktop-evidence".into())
        .spawn(move || {
            if let Err(e) = serve(&value, observer)
                && e.kind() != io::ErrorKind::BrokenPipe
                && e.kind() != io::ErrorKind::UnexpectedEof
            {
                eprintln!("Codey 桌面观察通道中断：{e}");
            }
        })
    {
        eprintln!("Codey 桌面观察线程不可用：{e}");
    }
}

#[cfg(test)]
pub(super) fn test_relay() -> &'static Mutex<Observer> {
    RELAY.get_or_init(|| Mutex::new(Observer::new()))
}

pub(super) fn serve(value: &str, observer: &Mutex<Observer>) -> io::Result<()> {
    let mut parts = value.split(',');
    let mut next = || {
        parts
            .next()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(io::ErrorKind::InvalidInput)
    };
    let (id, relay, host) = (next()?, next()?, next()?);
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(name(id))?;
    pipe.write_all(relay.as_bytes())?;
    let mut peer = [0; 16];
    pipe.read_exact(&mut peer)?;
    if &peer != host.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    loop {
        let mut len = [0];
        pipe.read_exact(&mut len).map_err(|error| {
            // 服务端主动断开时，Windows 可能返回未被 std 分类的 ERROR_PIPE_NOT_CONNECTED。
            if error.raw_os_error()
                == Some(windows::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED.0 as i32)
            {
                io::Error::new(io::ErrorKind::BrokenPipe, error)
            } else {
                error
            }
        })?;
        let mut bytes = vec![0; len[0] as usize];
        pipe.read_exact(&mut bytes)?;
        let key = std::str::from_utf8(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        let reply = observer.lock().unwrap().read(key);
        let body = serde_json::to_vec(&reply)?;
        pipe.write_all(&(body.len() as u32).to_be_bytes())?;
        pipe.write_all(&body)?;
    }
}

pub(crate) fn observe(line: &[u8], input: bool) {
    let Some(observer) = RELAY.get() else { return };
    // 不为流式增量解析正文，也不让普通桌面请求进入尝试表。
    if !input
        && ![
            b"\"id\"".as_slice(),
            b"\"turn/",
            b"\"item/started\"",
            b"\"thread/",
        ]
        .iter()
        .any(|tag| memchr::memmem::find(line, tag).is_some())
    {
        return;
    }
    observer.lock().unwrap().observe_line(line, input);
}

pub(crate) fn observation_gap() {
    if let Some(observer) = RELAY.get() {
        observer.lock().unwrap().observation_gap();
    }
}
