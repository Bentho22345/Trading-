//! Reconnecting WebSocket client. The URL may contain an API key: it is
//! never logged (only `label` is).
use crate::SignalTx;
use futures::{SinkExt, StreamExt};
use mirror_common::types::SourceKind;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

pub enum Frame<'a> {
    Text(&'a str),
    Binary(&'a [u8]),
}

/// Connect, send `subscribe`, feed frames to `on_frame` until the stream
/// ends, then reconnect with capped exponential backoff. Runs forever.
pub async fn run<F>(label: &'static str, source: SourceKind, url: String, subscribe: String, sig: SignalTx, mut on_frame: F)
where
    F: FnMut(Frame<'_>, u64) + Send,
{
    let mut backoff = Duration::from_millis(100);
    loop {
        match tokio_tungstenite::connect_async(url.as_str()).await {
            Ok((mut ws, _)) => {
                tracing::info!(feed = label, "connected");
                sig.health.connected(source, true);
                if let Err(e) = ws.send(Message::Text(subscribe.clone().into())).await {
                    tracing::warn!(feed = label, "subscribe failed: {e}");
                } else {
                    backoff = Duration::from_millis(100);
                    let mut ping = tokio::time::interval(Duration::from_secs(30));
                    loop {
                        tokio::select! {
                            m = ws.next() => {
                                let now = mirror_common::clock::now_ns();
                                match m {
                                    Some(Ok(Message::Binary(b))) => { sig.health.frame(source); on_frame(Frame::Binary(&b), now) }
                                    Some(Ok(Message::Text(t))) => { sig.health.frame(source); on_frame(Frame::Text(&t), now) }
                                    Some(Ok(Message::Close(c))) => { tracing::warn!(feed = label, "closed by server: {c:?}"); break }
                                    Some(Ok(_)) => {}
                                    Some(Err(e)) => { tracing::warn!(feed = label, "read error: {e}"); break }
                                    None => break,
                                }
                            }
                            _ = ping.tick() => {
                                if ws.send(Message::Ping(Vec::new().into())).await.is_err() { break }
                            }
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(feed = label, "connect failed: {}", redact_url(&e.to_string())),
        }
        sig.health.connected(source, false);
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

/// Strip `api-key=...` from error strings that may echo the URL.
pub fn redact_url(s: &str) -> String {
    let mut out = s.to_string();
    while let Some(i) = out.find("api-key=") {
        let end = out[i..].find(|c: char| c == '&' || c.is_whitespace() || c == '"').map(|e| i + e).unwrap_or(out.len());
        out.replace_range(i + 8..end, "***");
        if !out[i + 8..].starts_with("***") {
            break;
        }
        if out[i + 11..].find("api-key=").is_none() {
            break;
        }
    }
    out
}

pub fn with_key(endpoint: &str, key: &str) -> String {
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    format!("{endpoint}{sep}api-key={key}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn redacts() {
        assert_eq!(super::redact_url("failed wss://x/?api-key=SECRET123 now"), "failed wss://x/?api-key=*** now");
        assert_eq!(super::with_key("wss://a/", "k"), "wss://a/?api-key=k");
    }
}
