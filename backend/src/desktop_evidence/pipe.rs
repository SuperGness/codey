//! 启动器持有唯一的本机管道服务端；中继只回答按尝试 ID 查询的内存快照。
//! 不复用插件凭据、启动握手或 app-server 的输入管道。
use super::Observer;
use super::exchange;
use crate::uuid::Uuid;
use codey_plugin_sdk::appserver::{DesktopEvidence, DesktopTarget};
use std::io::{self, Read, Write};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::mpsc;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED,
};

pub(crate) const ENV: &str = "CODEY_DESKTOP_EVIDENCE_PIPE";
static CHANNEL: tokio::sync::Mutex<Option<Channel>> = tokio::sync::Mutex::const_new(None);
static RELAY: OnceLock<Mutex<Observer>> = OnceLock::new();
const HELLO_TIMEOUT: Duration = Duration::from_secs(1);

struct Channel {
    requests: mpsc::Sender<exchange::Request>,
    task: tokio::task::JoinHandle<()>,
}

struct Listener(NamedPipeServer);

impl Drop for Listener {
    fn drop(&mut self) {
        // 任务取消时立即解除中继侧的阻塞读取。
        let _ = self.0.disconnect();
    }
}

fn name(id: Uuid) -> String {
    format!(r"\\.\pipe\codey-evidence-{id}")
}

fn arm_server(id: Uuid) -> io::Result<Listener> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SetSecurityDescriptorDacl, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    use windows::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::Owned;

    // 令牌和 ACL 的尾部各预留一个最大长度的 SID。按指针和 DWORD 对齐，创建管道前保持地址不变。
    const USER_BYTES: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    const ACL_BYTES: usize =
        size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + SECURITY_MAX_SID_SIZE as usize;
    let mut user = [0usize; USER_BYTES.div_ceil(size_of::<usize>())];
    let mut acl = [0u32; ACL_BYTES.div_ceil(size_of::<u32>())];
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let mut token = HANDLE::default();
    let mut returned = 0;
    // SAFETY: 缓冲区的长度、对齐和生命周期覆盖下列同步调用，系统在创建时复制安全描述符。
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        GetTokenInformation(
            *token,
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            USER_BYTES as u32,
            &mut returned,
        )?;
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let acl = acl.as_mut_ptr().cast::<ACL>();
        InitializeAcl(acl, ACL_BYTES as u32, ACL_REVISION)?;
        AddAccessAllowedAce(
            acl,
            ACL_REVISION,
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            sid,
        )?;
        let descriptor = PSECURITY_DESCRIPTOR((&raw mut descriptor).cast());
        InitializeSecurityDescriptor(descriptor, SECURITY_DESCRIPTOR_REVISION)?;
        SetSecurityDescriptorDacl(descriptor, true, Some(acl), false)?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name(id), (&raw mut attributes).cast())
            .map(Listener)
    }
}

async fn authenticate(server: &mut NamedPipeServer, relay: Uuid, host: Uuid) -> io::Result<()> {
    let mut peer = [0; 16];
    server.read_exact(&mut peer).await?;
    if &peer != relay.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    server.write_all(host.as_bytes()).await
}

async fn listen(
    mut listener: Listener,
    relay: Uuid,
    host: Uuid,
    mut requests: mpsc::Receiver<exchange::Request>,
) -> io::Result<()> {
    let server = &mut listener.0;
    loop {
        match server.connect().await {
            Ok(()) => {
                // 未认证的连接有独立期限，查询取消或长时间没有查询都不能让它一直占用管道。
                if matches!(
                    tokio::time::timeout(HELLO_TIMEOUT, authenticate(server, relay, host)).await,
                    Ok(Ok(()))
                ) {
                    match exchange::run(server, &mut requests).await {
                        Ok(()) => return Ok(()),
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                            ) => {}
                        Err(error) => eprintln!("Codey 桌面观察通道中断：{error}"),
                    }
                }
            }
            // 客户端可能在服务端确认连接前已经退出。
            Err(error) if error.raw_os_error() == Some(ERROR_NO_DATA.0 as i32) => {}
            Err(error) => return Err(error),
        }
        // 复用唯一实例，避免旧客户端仍持有句柄时无法创建同名管道。
        if let Err(error) = server.disconnect()
            && error.raw_os_error() != Some(ERROR_PIPE_NOT_CONNECTED.0 as i32)
        {
            return Err(error);
        }
    }
}

fn lock_observer(observer: &Mutex<Observer>) -> MutexGuard<'_, Observer> {
    observer.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        guard.observation_gap();
        guard
    })
}

fn map_pipe_disconnect(error: io::Error) -> io::Error {
    // 服务端主动断开时，Windows 可能返回未被 std 分类的 ERROR_PIPE_NOT_CONNECTED。
    if error.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED.0 as i32) {
        io::Error::new(io::ErrorKind::BrokenPipe, error)
    } else {
        error
    }
}

pub(crate) async fn prepare(environment: &mut Vec<(String, String)>, enabled: bool) {
    let mut slot = CHANNEL.lock().await;
    if let Some(channel) = slot.take() {
        channel.task.abort();
        if let Err(error) = channel.task.await
            && !error.is_cancelled()
        {
            eprintln!("Codey 桌面观察管道任务异常退出：{error}");
        }
    }
    if !enabled {
        return;
    }
    let (id, relay, host) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    match arm_server(id) {
        Ok(listener) => {
            let (requests, receiver) = mpsc::channel(1);
            let task = tokio::spawn(async move {
                if let Err(error) = listen(listener, relay, host, receiver).await {
                    eprintln!("Codey 桌面观察管道不可用：{error}");
                }
            });
            *slot = Some(Channel { requests, task });
            environment.push((ENV.into(), format!("{id},{relay},{host}")));
        }
        Err(e) => eprintln!("Codey 桌面观察管道不可用：{e}"),
    }
}

pub(crate) async fn close() {
    prepare(&mut Vec::new(), false).await;
}

pub(crate) async fn read(target: Option<&DesktopTarget>) -> DesktopEvidence {
    let key = target.map_or("", |t| &t.attempt_id);
    let query = async {
        let requests = CHANNEL.lock().await.as_ref()?.requests.clone();
        exchange::request(&requests, key).await
    };
    let Ok(Some(reply)) = tokio::time::timeout(Duration::from_secs(1), query).await else {
        return DesktopEvidence::default();
    };
    if target.is_some_and(|t| Some(&t.endpoint) != reply.endpoint.as_ref()) {
        return DesktopEvidence {
            conflict: true,
            ..DesktopEvidence::default()
        };
    }
    reply
}

pub(crate) fn init_observer() {
    if std::env::var_os(ENV).is_some() {
        let _ = RELAY.get_or_init(|| Mutex::new(Observer::new()));
    }
}

pub(crate) fn spawn_client() {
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
    serve_inner(value, observer).map_err(map_pipe_disconnect)
}

fn serve_inner(value: &str, observer: &Mutex<Observer>) -> io::Result<()> {
    let mut parts = value.split(',');
    let mut next = || {
        parts
            .next()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(io::ErrorKind::InvalidInput)
    };
    let (id, relay, host) = (next()?, next()?, next()?);
    if parts.next().is_some() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut pipe = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name(id))
        {
            Ok(pipe) => break pipe,
            Err(error)
                if (error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                    || error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32))
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    };
    pipe.write_all(relay.as_bytes())?;
    let mut peer = [0; 16];
    pipe.read_exact(&mut peer)?;
    if &peer != host.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    loop {
        let mut len = [0];
        pipe.read_exact(&mut len)?;
        let mut bytes = vec![0; len[0] as usize];
        pipe.read_exact(&mut bytes)?;
        let key = std::str::from_utf8(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        let mut reply = lock_observer(observer).read(key);
        let mut body = serde_json::to_vec(&reply)?;
        if body.len() > exchange::MAX_REPLY {
            reply.view = None;
            body = serde_json::to_vec(&reply)?;
            if body.len() > exchange::MAX_REPLY {
                reply = DesktopEvidence {
                    endpoint: reply.endpoint,
                    conflict: true,
                    ..DesktopEvidence::default()
                };
                body = serde_json::to_vec(&reply)?;
            }
        }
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
    lock_observer(observer).observe_line(line, input);
}

pub(crate) fn observation_gap() {
    if let Some(observer) = RELAY.get() {
        lock_observer(observer).observation_gap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::time::timeout;

    #[tokio::test]
    async fn stalled_hello_does_not_block_a_restarting_relay() {
        let (id, relay, host) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let listener = arm_server(id).unwrap();
        let (sender, receiver) = mpsc::channel(1);
        let server = tokio::spawn(listen(listener, relay, host, receiver));
        let mut previous = ClientOptions::new().open(name(id)).unwrap();
        previous.write_all(relay.as_bytes()).await.unwrap();
        let mut hello = [0; 16];
        timeout(Duration::from_secs(2), previous.read_exact(&mut hello))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&hello, host.as_bytes());
        drop(previous);
        // 已认证的中继退出后，即使没有查询，服务端也必须重新等待连接。
        let mut stalled = timeout(Duration::from_secs(2), async {
            loop {
                match ClientOptions::new().open(name(id)) {
                    Ok(client) => return client,
                    Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("unexpected open error: {error}"),
                }
            }
        })
        .await
        .unwrap();
        stalled.write_all(&relay.as_bytes()[..3]).await.unwrap();
        let observer = Observer::new();
        let endpoint = observer.endpoint.clone();
        let worker = tokio::task::spawn_blocking(move || {
            serve(&format!("{id},{relay},{host}"), &Mutex::new(observer))
        });
        // 故意不关闭旧句柄。新连接须等服务端清掉旧握手，且不能收到旧帧。
        let evidence = timeout(Duration::from_secs(4), exchange::request(&sender, ""))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evidence.endpoint, Some(endpoint));
        assert!(
            timeout(Duration::from_secs(1), stalled.read_u8())
                .await
                .unwrap()
                .is_err()
        );
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        let error = timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
        ));
    }

    #[tokio::test]
    async fn only_the_current_user_is_granted_access_to_the_pipe() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{BOOL, HANDLE};
        use windows::Win32::Security::{
            ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
            GetKernelObjectSecurity, GetSecurityDescriptorDacl, GetTokenInformation,
            PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
        };
        use windows::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        use windows::core::Owned;

        let listener = arm_server(Uuid::new_v4()).unwrap();
        let mut descriptor = [0usize; 256];
        let mut user = [0usize; 64];
        let mut returned = 0;
        let mut present = BOOL::default();
        let mut defaulted = BOOL::default();
        let mut acl = std::ptr::null_mut();
        let mut ace = std::ptr::null_mut();
        let mut token = HANDLE::default();
        // SAFETY: 系统调用成功后才读取返回的指针，两个对齐缓冲区在比较 SID 前一直有效。
        unsafe {
            let sd = PSECURITY_DESCRIPTOR(descriptor.as_mut_ptr().cast());
            GetKernelObjectSecurity(
                HANDLE(listener.0.as_raw_handle()),
                DACL_SECURITY_INFORMATION.0,
                sd,
                size_of_val(&descriptor) as u32,
                &mut returned,
            )
            .unwrap();
            GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted).unwrap();
            assert!(present.as_bool() && !acl.is_null());
            assert_eq!((*acl).AceCount, 1);
            GetAce(acl, 0, &mut ace).unwrap();
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!((*ace).Header.AceType as u32, ACCESS_ALLOWED_ACE_TYPE);
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).unwrap();
            let token = Owned::new(token);
            GetTokenInformation(
                *token,
                TokenUser,
                Some(user.as_mut_ptr().cast()),
                size_of_val(&user) as u32,
                &mut returned,
            )
            .unwrap();
            let current = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            EqualSid(PSID((&raw mut (*ace).SidStart).cast()), current).unwrap();
        }
    }
}
