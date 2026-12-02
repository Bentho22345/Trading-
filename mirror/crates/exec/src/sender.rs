//! Fan-out of one signed transaction to every enabled path. HTTP clients
//! are created once and keep connections warm (no handshake per trade).
//! URLs carry API keys: never log them; errors are redacted.
use crate::assemble::SignedTx;
use anyhow::{bail, Result};
use mirror_common::clock::now_ns;
use mirror_common::config::SenderKind;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone)]
pub struct Senders {
    client: reqwest::Client,
    helius_base: Option<String>,
    rpc_url: Option<String>,
    jito_url: Option<String>,
    pub enabled: Vec<SenderKind>,
    pub mev_protect: bool,
}

#[derive(Debug, Clone)]
pub struct SendResult {
    pub kind: SenderKind,
    pub sent_ns: u64,
    pub ok: bool,
    pub error: Option<String>,
}

fn redact(s: &str) -> String {
    let mut out = s.to_string();
    if let Some(i) = out.find("api-key=") {
        let end = out[i..].find(['&', ' ', '"', ')']).map(|e| i + e).unwrap_or(out.len());
        out.replace_range(i + 8..end, "***");
    }
    out
}

impl Senders {
    pub fn new(enabled: Vec<SenderKind>, helius_sender_url: &str, helius_key: Option<&str>, rpc_url: Option<String>, jito_url: Option<String>, mev_protect: bool) -> Result<Self> {
        let client = reqwest::Client::builder()
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(15))
            .timeout(Duration::from_secs(3))
            .build()?;
        let helius_base = helius_key.map(|k| format!("{helius_sender_url}?api-key={k}"));
        Ok(Senders { client, helius_base, rpc_url, jito_url: jito_url.filter(|u| !u.is_empty()), enabled, mev_protect })
    }

    fn url_for(&self, kind: SenderKind) -> Option<String> {
        match kind {
            SenderKind::HeliusSenderMax | SenderKind::HeliusSenderSwqos => {
                let mut u = self.helius_base.clone()?;
                if kind == SenderKind::HeliusSenderSwqos {
                    u.push_str("&swqos_only=true");
                }
                if self.mev_protect {
                    u.push_str("&mev-protect=true");
                }
                Some(u)
            }
            SenderKind::Rpc => self.rpc_url.clone(),
            SenderKind::Jito => self.jito_url.clone(),
        }
    }

    pub fn body(b64: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": 1, "method": "sendTransaction",
               "params": [b64, {"encoding": "base64", "skipPreflight": true, "maxRetries": 0}]})
    }

    async fn send_one(&self, kind: SenderKind, b64: &str) -> SendResult {
        let sent_ns = now_ns();
        let res: Result<()> = async {
            let Some(url) = self.url_for(kind) else { bail!("{kind:?} not configured") };
            let r = self.client.post(url).json(&Self::body(b64)).send().await?;
            let status = r.status();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if !status.is_success() || v.get("error").is_some() {
                bail!("{status} {}", v.get("error").cloned().unwrap_or(Value::Null));
            }
            Ok(())
        }
        .await;
        SendResult { kind, sent_ns, ok: res.is_ok(), error: res.err().map(|e| redact(&format!("{e:#}"))) }
    }

    /// Send to the chosen Helius tier (if any) plus every non-Helius path,
    /// concurrently. Returns when all have answered (callers spawn this).
    pub async fn fan_out(&self, tx: &SignedTx, helius_tier: Option<SenderKind>) -> Vec<SendResult> {
        let mut kinds: Vec<SenderKind> = self.enabled.iter().copied().filter(|k| matches!(k, SenderKind::Rpc | SenderKind::Jito)).collect();
        if let Some(t) = helius_tier {
            kinds.insert(0, t);
        }
        let futs = kinds.into_iter().map(|k| self.send_one(k, &tx.base64));
        futures::future::join_all(futs).await
    }

    /// Keep connections warm (cheap JSON-RPC call to the RPC endpoint).
    pub async fn warm(&self) {
        if let Some(u) = &self.rpc_url {
            let _ = self.client.post(u).json(&json!({"jsonrpc":"2.0","id":1,"method":"getHealth"})).send().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_and_redaction() {
        let s = Senders::new(vec![SenderKind::HeliusSenderMax, SenderKind::Rpc], "https://beta.helius-rpc.com/fast", Some("KEY"), Some("http://rpc".into()), None, true).unwrap();
        assert_eq!(s.url_for(SenderKind::HeliusSenderMax).unwrap(), "https://beta.helius-rpc.com/fast?api-key=KEY&mev-protect=true");
        assert_eq!(s.url_for(SenderKind::HeliusSenderSwqos).unwrap(), "https://beta.helius-rpc.com/fast?api-key=KEY&swqos_only=true&mev-protect=true");
        assert!(s.url_for(SenderKind::Jito).is_none());
        assert_eq!(redact("error sending request for url (https://x/fast?api-key=KEY&a=1)"), "error sending request for url (https://x/fast?api-key=***&a=1)");
        let b = Senders::body("AAA");
        assert_eq!(b["params"][1]["skipPreflight"], true);
        assert_eq!(b["params"][1]["maxRetries"], 0);
    }
}
