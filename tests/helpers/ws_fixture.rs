use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::protocol::{Message, Role};
use tokio_tungstenite::{accept_async, WebSocketStream};

use crate::helpers::tls_harness;

pub type WsStream = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

pub async fn spawn_ws_echo_upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(echo_connection(stream));
        }
    });
    addr
}

async fn echo_connection(stream: TcpStream) {
    let mut ws = match accept_async(stream).await {
        Ok(ws) => ws,
        Err(_) => return,
    };
    while let Some(msg) = ws.next().await {
        match msg {
            Ok(m) if m.is_text() || m.is_binary() => {
                if ws.send(m).await.is_err() {
                    return;
                }
            }
            _ => return,
        }
    }
}

pub async fn spawn_ws_echo_then_drop_upstream(echos: usize) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        for _ in 0..echos {
            match tokio::time::timeout(Duration::from_secs(30), ws.next()).await {
                Ok(Some(Ok(m))) if m.is_text() || m.is_binary() => {
                    let _ = ws.send(m).await;
                }
                _ => return,
            }
        }
        drop(ws);
    });
    addr
}

pub async fn connect_websocket_through_proxy(
    proxy_addr: SocketAddr,
    host: &str,
    path: &str,
) -> WsStream {
    let mut tls_stream = tls_harness::connect_tls(proxy_addr).await;

    let handshake = format!(
        "GET {path} HTTP/1.1\r\n\
         host: {host}\r\n\
         upgrade: websocket\r\n\
         connection: Upgrade\r\n\
         sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         sec-websocket-version: 13\r\n\r\n"
    );
    tls_stream.write_all(handshake.as_bytes()).await.unwrap();

    let mut response_head = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = tls_stream.read(&mut chunk).await.unwrap();
        assert!(n > 0, "connection closed before 101 response");
        response_head.extend_from_slice(&chunk[..n]);
        if response_head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&response_head).to_ascii_lowercase();
    assert!(
        head.starts_with("http/1.1 101 switching protocols"),
        "expected 101 from proxy, got:\n{head}"
    );
    assert!(head.contains("sec-websocket-accept"), "head:\n{head}");

    WebSocketStream::from_raw_socket(tls_stream, Role::Client, None).await
}

pub async fn send_text<S>(ws: &mut WebSocketStream<S>, text: &str)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    ws.send(Message::Text(text.into())).await.unwrap();
}

pub async fn send_binary<S>(ws: &mut WebSocketStream<S>, payload: &[u8])
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    ws.send(Message::Binary(payload.to_vec().into())).await.unwrap();
}

pub async fn recv_text<S>(ws: &mut WebSocketStream<S>, timeout: Duration) -> String
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let msg = tokio::time::timeout(timeout, ws.next())
        .await
        .expect("timeout waiting for echoed websocket frame")
        .expect("websocket stream ended before echo")
        .expect("websocket echo error");
    match msg {
        Message::Text(text) => text.to_string(),
        other => panic!("expected text echo, got: {other:?}"),
    }
}

pub async fn recv_binary<S>(ws: &mut WebSocketStream<S>, timeout: Duration) -> Vec<u8>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let msg = tokio::time::timeout(timeout, ws.next())
        .await
        .expect("timeout waiting for echoed websocket frame")
        .expect("websocket stream ended before echo")
        .expect("websocket echo error");
    match msg {
        Message::Binary(data) => data.to_vec(),
        other => panic!("expected binary echo, got: {other:?}"),
    }
}

pub async fn expect_ws_termination<S>(ws: &mut WebSocketStream<S>, timeout: Duration)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let outcome = tokio::time::timeout(timeout, ws.next())
        .await
        .expect("websocket connection did not terminate in time");
    match outcome {
        None => {}
        Some(Ok(Message::Close(_))) => {}
        Some(Err(_)) => {}
        Some(Ok(other)) => panic!("expected websocket termination, got: {other:?}"),
    }
}
