//! 每条管道只允许一个在途查询。调用者超时后，管道任务仍会读完并丢弃旧响应。
use codey_plugin_sdk::appserver::DesktopEvidence;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

pub(super) const MAX_REPLY: usize = 1024 * 1024;

pub(super) struct Request {
    key: String,
    reply: oneshot::Sender<DesktopEvidence>,
}

pub(super) async fn request(sender: &mpsc::Sender<Request>, key: &str) -> Option<DesktopEvidence> {
    let (reply, result) = oneshot::channel();
    sender
        .send(Request {
            key: key.to_owned(),
            reply,
        })
        .await
        .ok()?;
    result.await.ok()
}

pub(super) async fn run(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    requests: &mut mpsc::Receiver<Request>,
) -> io::Result<()> {
    loop {
        // 空闲时中继不会主动发送数据。监听断开事件，让重启后的中继无需等待下一次探测。
        let request = tokio::select! {
            byte = stream.read_u8() => {
                byte?;
                return Err(io::ErrorKind::InvalidData.into());
            }
            request = requests.recv() => {
                let Some(request) = request else { return Ok(()) };
                request
            }
        };
        if !request.reply.is_closed() {
            let reply = query(stream, &request.key).await?;
            let _ = request.reply.send(reply);
        }
    }
}

async fn query(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    key: &str,
) -> io::Result<DesktopEvidence> {
    let key_len = u8::try_from(key.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "desktop evidence key too long")
    })?;
    let mut request = [0_u8; 256];
    request[0] = key_len;
    request[1..1 + key.len()].copy_from_slice(key.as_bytes());
    stream.write_all(&request[..1 + key.len()]).await?;
    stream.flush().await?;
    let len = stream.read_u32().await? as usize;
    if len > MAX_REPLY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{DuplexStream, duplex};
    use tokio::time::timeout;

    fn start(
        mut stream: DuplexStream,
    ) -> (
        mpsc::Sender<Request>,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let (sender, mut requests) = mpsc::channel(1);
        let task = tokio::spawn(async move { run(&mut stream, &mut requests).await });
        (sender, task)
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_resumes_partial_frame_and_discards_late_reply() {
        let (client, mut relay) = duplex(512);
        let (sender, task) = start(client);
        let stale = serde_json::to_vec(&DesktopEvidence::default()).unwrap();
        let mut requests = [0; 4];
        let first = async {
            relay.read_exact(&mut requests[..2]).await.unwrap();
            relay.write_u32(stale.len() as u32).await.unwrap();
            relay.write_all(&stale[..3]).await.unwrap();
        };
        let (result, ()) = tokio::join!(
            timeout(Duration::from_secs(1), request(&sender, "a")),
            first
        );
        assert!(result.is_err());
        assert!(
            timeout(Duration::from_secs(1), request(&sender, "b"))
                .await
                .is_err()
        );
        relay.write_all(&stale[3..]).await.unwrap();
        let fresh = DesktopEvidence {
            endpoint: Some("latest".into()),
            ..Default::default()
        };
        let body = serde_json::to_vec(&fresh).unwrap();
        let next = async {
            relay.read_exact(&mut requests[2..]).await.unwrap();
            relay.write_u32(body.len() as u32).await.unwrap();
            relay.write_all(&body).await.unwrap();
        };
        let (result, ()) = tokio::join!(request(&sender, "c"), next);
        assert_eq!(result.unwrap(), fresh);
        assert_eq!(&requests, b"\x01a\x01c");
        drop(sender);
        task.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn closing_pending_query_releases_relay_and_bad_frames_close_channel() {
        let (client, mut relay) = duplex(16);
        let (sender, task) = start(client);
        assert!(
            timeout(Duration::from_secs(1), request(&sender, ""))
                .await
                .is_err()
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(relay.read_u8().await.unwrap(), 0);
        assert_eq!(
            relay.read_u8().await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );

        let (client, mut relay) = duplex(16);
        let (sender, task) = start(client);
        let invalid = async {
            assert_eq!(
                relay.read_u16().await.unwrap(),
                u16::from_be_bytes(*b"\x01a")
            );
            relay.write_u32(MAX_REPLY as u32 + 1).await.unwrap();
        };
        let (result, ()) = tokio::join!(request(&sender, "a"), invalid);
        assert!(result.is_none());
        assert_eq!(
            task.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(sender.is_closed());

        let (mut client, _relay) = duplex(16);
        let long_key = "k".repeat(256);
        let error = query(&mut client, &long_key).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn idle_peer_exit_is_detected_without_a_query() {
        let (client, relay) = duplex(16);
        let (sender, task) = start(client);
        drop(relay);
        let result = timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert!(sender.is_closed());
    }
}
