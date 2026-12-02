//! Real HTTP round-trips against the router on 127.0.0.1:0.
use mirror_api::*;
use mirror_common::events::{Command, CommandEnvelope};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::sync::Arc;

async fn start() -> (String, Arc<Mutex<Vec<CommandEnvelope>>>, Arc<Mutex<Vec<String>>>, std::path::PathBuf, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("mirror-api-{}-{}", std::process::id(), rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    let cmds = Arc::new(Mutex::new(vec![]));
    let audits = Arc::new(Mutex::new(vec![]));
    let c2 = cmds.clone();
    let a2 = audits.clone();
    let secret = b"12345678901234567890".to_vec();
    let st = Arc::new(ApiState {
        totp_secret: secret.clone(),
        session_hours: 1,
        bus: tokio::sync::broadcast::channel(16).0,
        commands: Arc::new(move |c| {
            c2.lock().push(c);
            true
        }),
        audit: Arc::new(move |actor: &str, action: &str, detail: &str| a2.lock().push(format!("{actor}|{action}|{detail}"))),
        snapshot: Arc::new(RwLock::new(Snapshot::default())),
        secrets: Mutex::new(secrets::SecretStore::open(&dir.join("secrets/connectors.json")).unwrap()),
        leaders_path: dir.join("leaders.toml"),
        helius_rpc: "http://127.0.0.1:9/".into(),
        sessions: Mutex::new(Default::default()),
        login_failures: Mutex::new(Default::default()),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router(st, None)).await.unwrap() });
    (format!("http://{addr}"), cmds, audits, dir, secret)
}

#[tokio::test]
async fn login_connectors_wallets() {
    let (base, cmds, audits, dir, secret) = start().await;
    let c = reqwest::Client::new();
    // unauthenticated
    assert_eq!(c.get(format!("{base}/api/status")).send().await.unwrap().status(), 401);
    // wrong code
    assert_eq!(c.post(format!("{base}/api/login")).json(&json!({"code":"000000"})).send().await.unwrap().status(), 401);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let code = format!("{:06}", totp::code_at(&secret, now));
    let r = c.post(format!("{base}/api/login")).json(&json!({"code": code})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(r.headers()["set-cookie"].to_str().unwrap().contains("HttpOnly"));
    let get = |p: &str| c.get(format!("{base}{p}")).header("cookie", &cookie);
    let send = |m: reqwest::Method, p: &str| c.request(m, format!("{base}{p}")).header("cookie", &cookie).header("x-mirror", "1");
    assert_eq!(get("/api/status").send().await.unwrap().status(), 200);
    // mutating without X-Mirror → 403
    let r = c.post(format!("{base}/api/command")).header("cookie", &cookie).json(&Command::Kill).send().await.unwrap();
    assert_eq!(r.status(), 403);
    // connector: save, list masked, private key refused
    let r = send(reqwest::Method::PUT, "/api/connectors").json(&json!({"kind":"helius","fields":{"api_key":"abcd-efgh-ijkl-mnop-1234"}})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = get("/api/connectors").send().await.unwrap().json().await.unwrap();
    let shown = v["connected"][0]["fields"]["api_key"].as_str().unwrap();
    assert_eq!(shown, "••••1234");
    assert!(!v.to_string().contains("abcd-efgh"));
    let pk = bs58::encode([5u8; 64]).into_string();
    let r = send(reqwest::Method::PUT, "/api/connectors").json(&json!({"kind":"custom","fields":{"name":"x","header_value": pk}})).send().await.unwrap();
    assert_eq!(r.status(), 400);
    // connector test hits an unreachable RPC → reported as failed, not an HTTP error
    let r: Value = send(reqwest::Method::POST, "/api/connectors/test").json(&json!({"kind":"helius","fields":{}})).send().await.unwrap().json().await.unwrap();
    assert_eq!(r["ok"], false);
    // wallets: private key refused, bad address refused, good one saved + command sent
    let r = send(reqwest::Method::POST, "/api/wallets").json(&json!({"name":"a","address": pk})).send().await.unwrap();
    assert_eq!(r.status(), 400);
    let r = send(reqwest::Method::POST, "/api/wallets").json(&json!({"name":"a","address":"nope"})).send().await.unwrap();
    assert_eq!(r.status(), 400);
    let addr = bs58::encode([3u8; 32]).into_string();
    let r = send(reqwest::Method::POST, "/api/wallets").json(&json!({"name":"alpha","address": addr, "copy": false, "w_mult": 0.5})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let file = std::fs::read_to_string(dir.join("leaders.toml")).unwrap();
    let parsed = mirror_common::config::LeadersFile::parse(&file).unwrap();
    assert_eq!(parsed.len(), 1);
    assert!(parsed[0].paused && parsed[0].w_mult == 0.5);
    assert!(matches!(&cmds.lock()[0].command, Command::AddLeader { copy: false, .. }));
    assert_eq!(send(reqwest::Method::POST, "/api/wallets").json(&json!({"name":"alpha","address": addr})).send().await.unwrap().status(), 409);
    assert_eq!(send(reqwest::Method::PUT, "/api/wallets/alpha/mode").json(&json!({"copy": true})).send().await.unwrap().status(), 200);
    assert!(matches!(&cmds.lock()[1].command, Command::ResumeLeader { .. }));
    assert_eq!(send(reqwest::Method::DELETE, "/api/wallets/alpha").send().await.unwrap().status(), 200);
    assert!(matches!(&cmds.lock()[2].command, Command::RemoveLeader { .. }));
    // audit never contains secret values
    let a = audits.lock().join("\n");
    assert!(a.contains("connector_set") && !a.contains("abcd-efgh"));
    std::fs::remove_dir_all(&dir).ok();
}
