//! Connector catalog and connection tests for the Connectors page.
//!
//! Endpoints used by tests:
//! - Solana JSON-RPC `getSlot` / `getAccountInfo` / `getBalance` (standard
//!   JSON-RPC methods; Helius RPC URL format verified, see docs/SOURCES.md).
//! - Jupiter `GET https://api.jup.ag/swap/v2/build` with `x-api-key`
//!   (verified 2026-12-02). The test only checks the key is accepted.
//! - Telegram `getMe`: TODO_VERIFY (core.telegram.org could not be read from
//!   the build environment; see docs/SOURCES.md).
//! - LaserStream / Jito / shreds: reachability only (TCP connect), no API call.
use crate::secrets::{mask, SecretStore};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct FieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub secret: bool,
    pub placeholder: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct KindSpec {
    pub kind: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub fields: Vec<FieldSpec>,
    /// "restart" = picked up when mirror-core restarts.
    pub applies: &'static str,
    /// Env var that overrides the stored value, if any.
    pub env: Option<&'static str>,
    pub verified: bool,
}

const fn f(key: &'static str, label: &'static str, secret: bool, placeholder: &'static str) -> FieldSpec {
    FieldSpec { key, label, secret, placeholder }
}

pub fn catalog() -> Vec<KindSpec> {
    vec![
        KindSpec {
            kind: "helius",
            label: "Helius",
            help: "API key for LaserStream gRPC, Sender, WebSockets and RPC.",
            fields: vec![f("api_key", "API key", true, "paste Helius API key")],
            applies: "restart",
            env: Some("HELIUS_API_KEY"),
            verified: true,
        },
        KindSpec {
            kind: "rpc",
            label: "RPC (any provider)",
            help: "Extra JSON-RPC endpoint used off the hot path (reconcile, tests). Include the key in the URL if your provider needs it.",
            fields: vec![f("url", "RPC URL", true, "https://…")],
            applies: "restart",
            env: None,
            verified: true,
        },
        KindSpec {
            kind: "jupiter",
            label: "Jupiter",
            help: "API key for the /build fallback route (non-native venues).",
            fields: vec![f("api_key", "API key", true, "paste Jupiter API key")],
            applies: "restart",
            env: Some("JUPITER_API_KEY"),
            verified: true,
        },
        KindSpec {
            kind: "telegram",
            label: "Telegram bot",
            help: "Bot token plus YOUR numeric user id (the bot ignores everyone else).",
            fields: vec![f("bot_token", "Bot token", true, "123456:ABC…"), f("allowed_user_id", "Your user id", false, "12345678"), f("chat_id", "Chat id", false, "12345678")],
            applies: "restart",
            env: Some("TELEGRAM_BOT_TOKEN"),
            verified: false,
        },
        KindSpec {
            kind: "laserstream",
            label: "LaserStream gRPC",
            help: "Regional endpoint (uses the Helius key).",
            fields: vec![f("endpoint", "Endpoint", false, "https://laserstream-mainnet-ewr.helius-rpc.com")],
            applies: "restart",
            env: None,
            verified: true,
        },
        KindSpec { kind: "jito", label: "Jito block engine", help: "Optional extra sender.", fields: vec![f("url", "URL", false, "https://…")], applies: "restart", env: None, verified: false },
        KindSpec {
            kind: "shreds",
            label: "Shred feed (UDP)",
            help: "Bind address and multicast group from your shred provider. TODO_VERIFY against the provider's docs.",
            fields: vec![f("bind", "Bind", false, "0.0.0.0:20000"), f("multicast_group", "Multicast group", false, "provider value")],
            applies: "restart",
            env: None,
            verified: false,
        },
        KindSpec {
            kind: "custom",
            label: "Custom API",
            help: "Any other HTTP API you want to keep and test. Stored only; nothing in the bot calls it.",
            fields: vec![f("name", "Name", false, "my-api"), f("url", "URL", false, "https://…"), f("header_name", "Auth header", false, "x-api-key"), f("header_value", "Auth value", true, "secret")],
            applies: "stored only",
            env: None,
            verified: false,
        },
    ]
}

pub fn spec(kind: &str) -> Option<KindSpec> {
    catalog().into_iter().find(|k| k.kind == kind)
}

/// Kind of a stored id: "custom:<name>" → custom, otherwise the id itself.
pub fn kind_of(id: &str) -> &str {
    id.split(':').next().unwrap_or(id)
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorView {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub fields: BTreeMap<String, String>,
    pub env_override: bool,
    pub updated_ms: i64,
}

/// Masked view for the UI. Secret fields are never returned in clear.
pub fn views(store: &SecretStore) -> Vec<ConnectorView> {
    store
        .ids()
        .into_iter()
        .filter_map(|id| {
            let e = store.entry(&id)?;
            let sp = spec(&e.kind)?;
            let fields = e
                .fields
                .iter()
                .map(|(k, v)| {
                    let secret = sp.fields.iter().find(|x| x.key == k).map(|x| x.secret).unwrap_or(true);
                    (k.clone(), if secret { mask(v) } else { v.clone() })
                })
                .collect();
            Some(ConnectorView {
                env_override: sp.env.map(|n| std::env::var(n).map(|v| !v.is_empty()).unwrap_or(false)).unwrap_or(false),
                id,
                kind: e.kind.clone(),
                label: sp.label.into(),
                fields,
                updated_ms: e.updated_ms,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TestResult {
    pub ok: bool,
    pub detail: String,
    pub latency_ms: u64,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(8)).build().expect("http client")
}

/// Strip query strings (keys) from anything echoed back to the UI.
fn redact(s: &str) -> String {
    let mut out = String::new();
    for part in s.split_whitespace() {
        if part.contains("://") && part.contains('?') {
            out.push_str(&part[..part.find('?').unwrap()]);
            out.push_str("?…");
        } else {
            out.push_str(part);
        }
        out.push(' ');
    }
    out.trim_end().to_string()
}

pub async fn rpc_call(url: &str, method: &str, params: Value) -> Result<Value, String> {
    let r = client().post(url).json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})).send().await.map_err(|e| redact(&e.without_url().to_string()))?;
    let status = r.status();
    let v: Value = r.json().await.map_err(|_| format!("HTTP {status}: not JSON"))?;
    if let Some(e) = v.get("error") {
        return Err(format!("HTTP {status}: {}", redact(&e.to_string())));
    }
    Ok(v["result"].clone())
}

async fn tcp_reachable(url: &str) -> Result<String, String> {
    let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:443") };
    tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(&addr)).await.map_err(|_| "timeout".to_string())?.map_err(|e| e.to_string())?;
    Ok(format!("TCP connect to {addr} ok (no API call made)"))
}

/// Run the test for a connector id with its stored (or env) values.
pub async fn test(kind: &str, fields: &BTreeMap<String, String>, helius_rpc_base: &str) -> TestResult {
    let t0 = std::time::Instant::now();
    let get = |k: &str| fields.get(k).cloned().unwrap_or_default();
    let res: Result<String, String> = match kind {
        "helius" => {
            let url = format!("{}?api-key={}", helius_rpc_base.trim_end_matches('/').to_string() + "/", get("api_key"));
            rpc_call(&url, "getSlot", json!([])).await.map(|v| format!("RPC ok, slot {v}"))
        }
        "rpc" => rpc_call(&get("url"), "getSlot", json!([])).await.map(|v| format!("RPC ok, slot {v}")),
        "jupiter" => {
            let r = client()
                .get("https://api.jup.ag/swap/v2/build")
                .header("x-api-key", get("api_key"))
                .query(&[("inputMint", mirror_common::ids::WSOL_MINT), ("outputMint", mirror_common::ids::WSOL_MINT), ("amount", "1"), ("taker", mirror_common::ids::SYSTEM_PROGRAM)])
                .send()
                .await;
            match r {
                Ok(r) if r.status() == 401 || r.status() == 403 => Err(format!("key rejected (HTTP {})", r.status())),
                Ok(r) => Ok(format!("key accepted (HTTP {} for a deliberately invalid probe)", r.status())),
                Err(e) => Err(e.without_url().to_string()),
            }
        }
        "telegram" => {
            // TODO_VERIFY: Bot API method URL format (https://api.telegram.org/bot<token>/getMe).
            let url = format!("https://api.telegram.org/bot{}/getMe", get("bot_token"));
            match client().get(&url).send().await {
                Ok(r) => {
                    let st = r.status();
                    let v: Value = r.json().await.unwrap_or(Value::Null);
                    if v["ok"].as_bool() == Some(true) {
                        Ok(format!("bot @{} ok", v["result"]["username"].as_str().unwrap_or("?")))
                    } else {
                        Err(format!("HTTP {st}: token rejected"))
                    }
                }
                Err(e) => Err(e.without_url().to_string()),
            }
        }
        "laserstream" => tcp_reachable(&get("endpoint")).await,
        "jito" => tcp_reachable(&get("url")).await,
        "shreds" => Err("no remote test: verify packets arrive with `mirror-core shred-check` on the server".into()),
        "custom" => {
            let mut req = client().get(get("url"));
            if !get("header_name").is_empty() {
                req = req.header(get("header_name"), get("header_value"));
            }
            match req.send().await {
                Ok(r) => {
                    let st = r.status();
                    if st.is_success() {
                        Ok(format!("HTTP {st}"))
                    } else {
                        Err(format!("HTTP {st}"))
                    }
                }
                Err(e) => Err(e.without_url().to_string()),
            }
        }
        k => Err(format!("unknown connector kind {k}")),
    };
    let latency_ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(detail) => TestResult { ok: true, detail, latency_ms },
        Err(detail) => TestResult { ok: false, detail: redact(&detail), latency_ms },
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WalletCheck {
    pub address: String,
    pub sol: Option<f64>,
    pub is_wallet: Option<bool>,
    pub detail: String,
}

/// Off-hot-path check of a wallet before tracking it: exists, SOL balance,
/// owned by the system program (a wallet, not a program or token account).
pub async fn check_wallet(rpc_url: &str, address: &str) -> WalletCheck {
    let mut w = WalletCheck { address: address.into(), sol: None, is_wallet: None, detail: String::new() };
    if mirror_common::ids::parse_pk(address).is_err() {
        w.detail = "not a valid Solana address".into();
        return w;
    }
    match rpc_call(rpc_url, "getAccountInfo", json!([address, {"encoding": "base64"}])).await {
        Ok(v) if v["value"].is_null() => w.detail = "account does not exist (never funded)".into(),
        Ok(v) => {
            let val = &v["value"];
            w.sol = val["lamports"].as_u64().map(mirror_common::lamports_to_sol);
            let owner = val["owner"].as_str().unwrap_or("");
            let exec = val["executable"].as_bool().unwrap_or(false);
            let wallet = owner == mirror_common::ids::SYSTEM_PROGRAM && !exec;
            w.is_wallet = Some(wallet);
            w.detail = if wallet { "wallet ok".into() } else { format!("not a wallet: owned by {owner}{}", if exec { " (executable program)" } else { "" }) };
        }
        Err(e) => w.detail = format!("RPC error: {e}"),
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_and_redaction() {
        let c = catalog();
        assert!(c.iter().all(|k| !k.fields.is_empty()));
        assert!(spec("helius").unwrap().fields[0].secret);
        assert_eq!(kind_of("custom:foo"), "custom");
        assert_eq!(redact("error sending https://x.com/?api-key=SECRET now"), "error sending https://x.com/?… now");
    }
}
