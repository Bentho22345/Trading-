//! Dashboard API (Axum) for the PWA: TOTP login, live event stream over
//! WebSocket, control commands, the Connectors page (APIs, connectors,
//! wallets). Bound to localhost or a Tailscale address only (config
//! validation refuses 0.0.0.0).
//!
//! Security: session cookie (HttpOnly, SameSite=Strict); every mutating
//! request also needs the `X-Mirror: 1` header (blocks cross-site form
//! posts); login is rate limited; every control action is audited; there
//! is no withdraw/transfer endpoint.
pub mod connectors;
pub mod secrets;
pub mod totp;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use mirror_common::clock::wall_ms;
use mirror_common::config::{LeaderCfg, LeadersFile};
use mirror_common::events::{BusEvent, Command, CommandEnvelope, PositionView, StatusSnapshot};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

pub type CommandSink = Arc<dyn Fn(CommandEnvelope) -> bool + Send + Sync>;
pub type AuditSink = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

#[derive(Default)]
pub struct Snapshot {
    pub status: Option<StatusSnapshot>,
    pub positions: Vec<PositionView>,
    pub recent: VecDeque<BusEvent>,
}

pub struct ApiState {
    pub totp_secret: Vec<u8>,
    pub session_hours: u64,
    pub bus: broadcast::Sender<BusEvent>,
    pub commands: CommandSink,
    pub audit: AuditSink,
    pub snapshot: Arc<RwLock<Snapshot>>,
    pub secrets: Mutex<secrets::SecretStore>,
    pub leaders_path: PathBuf,
    /// Base Helius RPC URL (config `feeds.rpc_http`), for tests.
    pub helius_rpc: String,
    pub sessions: Mutex<HashMap<String, i64>>,
    pub login_failures: Mutex<VecDeque<i64>>,
}

pub const RECENT_EVENTS: usize = 300;

/// Keep the in-memory snapshot fed from the bus (status, positions, recent).
pub fn spawn_snapshot_feeder(mut rx: broadcast::Receiver<BusEvent>, snap: Arc<RwLock<Snapshot>>) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(e) => {
                    let mut s = snap.write();
                    match &e {
                        BusEvent::Status(st) => s.status = Some(st.clone()),
                        BusEvent::Positions { positions } => s.positions = positions.clone(),
                        BusEvent::Latency(_) => {}
                        _ => {
                            s.recent.push_back(e.clone());
                            while s.recent.len() > RECENT_EVENTS {
                                s.recent.pop_front();
                            }
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
}

type St = State<Arc<ApiState>>;

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

fn cookie_token(h: &HeaderMap) -> Option<String> {
    h.get_all(axum::http::header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| kv.trim().strip_prefix("mirror_session=").map(|s| s.to_string()))
}

/// Session check; returns the actor string for the audit log.
fn authed(st: &ApiState, h: &HeaderMap, mutating: bool) -> Result<String, Response> {
    let tok = cookie_token(h).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "login required"))?;
    let now = wall_ms();
    let mut s = st.sessions.lock();
    s.retain(|_, exp| *exp > now);
    if !s.contains_key(&tok) {
        return Err(err(StatusCode::UNAUTHORIZED, "session expired"));
    }
    if mutating && h.get("x-mirror").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(StatusCode::FORBIDDEN, "missing X-Mirror header"));
    }
    Ok(format!("pwa:{}", &tok[..8]))
}

#[derive(Deserialize)]
struct Login {
    code: String,
}

async fn login(State(st): St, Json(b): Json<Login>) -> Response {
    let now = wall_ms();
    {
        let mut f = st.login_failures.lock();
        while f.front().map(|t| now - t > 300_000).unwrap_or(false) {
            f.pop_front();
        }
        if f.len() >= 5 {
            return err(StatusCode::TOO_MANY_REQUESTS, "too many attempts; wait 5 minutes");
        }
    }
    if !totp::verify(&st.totp_secret, &b.code, (now / 1000) as u64) {
        st.login_failures.lock().push_back(now);
        (st.audit)("pwa:?", "login_failed", "");
        return err(StatusCode::UNAUTHORIZED, "wrong code");
    }
    let tok: [u8; 32] = rand::random();
    let tok: String = tok.iter().map(|b| format!("{b:02x}")).collect();
    let max_age = st.session_hours * 3600;
    st.sessions.lock().insert(tok.clone(), now + max_age as i64 * 1000);
    (st.audit)(&format!("pwa:{}", &tok[..8]), "login", "");
    let cookie = format!("mirror_session={tok}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}");
    ([(axum::http::header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn logout(State(st): St, h: HeaderMap) -> Response {
    if let Some(t) = cookie_token(&h) {
        st.sessions.lock().remove(&t);
    }
    ([(axum::http::header::SET_COOKIE, "mirror_session=; Max-Age=0; Path=/".to_string())], Json(json!({"ok": true}))).into_response()
}

async fn status(State(st): St, h: HeaderMap) -> Response {
    if let Err(r) = authed(&st, &h, false) {
        return r;
    }
    let s = st.snapshot.read();
    Json(json!({"status": s.status, "positions": s.positions, "recent": s.recent.iter().rev().take(100).collect::<Vec<_>>()})).into_response()
}

async fn command(State(st): St, h: HeaderMap, Json(c): Json<Command>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if !(st.commands)(CommandEnvelope { command: c, actor }) {
        return err(StatusCode::SERVICE_UNAVAILABLE, "engine queue full");
    }
    Json(json!({"ok": true})).into_response()
}

async fn ws(State(st): St, h: HeaderMap, up: WebSocketUpgrade) -> Response {
    if let Err(r) = authed(&st, &h, false) {
        return r;
    }
    let rx = st.bus.subscribe();
    up.on_upgrade(move |sock| ws_loop(sock, rx))
}

async fn ws_loop(mut sock: WebSocket, mut rx: broadcast::Receiver<BusEvent>) {
    loop {
        tokio::select! {
            e = rx.recv() => match e {
                Ok(e) => {
                    let Ok(txt) = serde_json::to_string(&e) else { continue };
                    if sock.send(Message::Text(txt.into())).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            m = sock.recv() => match m {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
}

// ---------------- connectors ----------------

async fn connectors_list(State(st): St, h: HeaderMap) -> Response {
    if let Err(r) = authed(&st, &h, false) {
        return r;
    }
    let s = st.secrets.lock();
    Json(json!({"catalog": connectors::catalog(), "connected": connectors::views(&s)})).into_response()
}

#[derive(Deserialize)]
struct PutConnector {
    kind: String,
    fields: BTreeMap<String, String>,
}

fn connector_id(kind: &str, fields: &BTreeMap<String, String>) -> Result<String, String> {
    if kind == "custom" {
        let name = fields.get("name").map(|s| s.trim().to_string()).unwrap_or_default();
        if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("custom connectors need a name (letters, digits, - and _)".into());
        }
        Ok(format!("custom:{name}"))
    } else {
        Ok(kind.to_string())
    }
}

async fn connector_put(State(st): St, h: HeaderMap, Json(b): Json<PutConnector>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(sp) = connectors::spec(&b.kind) else { return err(StatusCode::BAD_REQUEST, "unknown connector kind") };
    let fields: BTreeMap<String, String> = b.fields.into_iter().filter(|(k, _)| sp.fields.iter().any(|f| f.key == k)).collect();
    let id = match connector_id(&b.kind, &fields) {
        Ok(i) => i,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let keys: Vec<String> = fields.iter().filter(|(_, v)| !v.trim().is_empty()).map(|(k, _)| k.clone()).collect();
    if let Err(e) = st.secrets.lock().put(&id, &b.kind, fields, wall_ms()) {
        return err(StatusCode::BAD_REQUEST, format!("{e:#}"));
    }
    // Field names only, never values.
    (st.audit)(&actor, "connector_set", &format!("{id}: {}", keys.join(",")));
    Json(json!({"ok": true, "id": id, "applies": sp.applies})).into_response()
}

async fn connector_delete(State(st): St, h: HeaderMap, AxPath(id): AxPath<String>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    match st.secrets.lock().remove(&id) {
        Ok(had) => {
            (st.audit)(&actor, "connector_removed", &id);
            Json(json!({"ok": had})).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

/// Test either a stored connector (by id) or unsaved form values.
async fn connector_test(State(st): St, h: HeaderMap, Json(b): Json<PutConnector>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let mut fields = BTreeMap::new();
    if let Ok(id) = connector_id(&b.kind, &b.fields) {
        if let Some(e) = st.secrets.lock().entry(&id) {
            fields = e.fields.clone();
        }
        if let Some(env) = connectors::spec(&b.kind).and_then(|s| s.env) {
            if let Ok(v) = std::env::var(env) {
                if !v.is_empty() {
                    let k = connectors::spec(&b.kind).unwrap().fields[0].key.to_string();
                    fields.insert(k, v);
                }
            }
        }
    }
    for (k, v) in b.fields {
        if !v.trim().is_empty() {
            if secrets::looks_like_private_key(&v) {
                return err(StatusCode::BAD_REQUEST, "that looks like a wallet private key or seed phrase: never paste key material here");
            }
            fields.insert(k, v.trim().to_string());
        }
    }
    let r = connectors::test(&b.kind, &fields, &st.helius_rpc).await;
    (st.audit)(&actor, "connector_test", &format!("{}: {}", b.kind, if r.ok { "ok" } else { "failed" }));
    Json(r).into_response()
}

// ---------------- wallets ----------------

fn rpc_url(st: &ApiState) -> Option<String> {
    let s = st.secrets.lock();
    if let Some(u) = s.get("rpc", "url") {
        return Some(u);
    }
    let key = secrets::resolve("HELIUS_API_KEY", Some(&s), "helius", "api_key")?;
    Some(format!("{}/?api-key={key}", st.helius_rpc.trim_end_matches('/')))
}

#[derive(Deserialize)]
struct AddWallet {
    name: String,
    address: String,
    #[serde(default = "one")]
    w_mult: f64,
    #[serde(default)]
    copy: bool,
    #[serde(default)]
    notes: String,
}
fn one() -> f64 {
    1.0
}

fn load_leaders(p: &std::path::Path) -> anyhow::Result<LeadersFile> {
    if !p.exists() {
        return Ok(LeadersFile::default());
    }
    Ok(toml::from_str(&std::fs::read_to_string(p)?)?)
}

fn save_leaders(p: &std::path::Path, f: &LeadersFile) -> anyhow::Result<()> {
    let tmp = p.with_extension("toml.tmp");
    let body = format!("# Managed by the MIRROR dashboard (Connectors page) and by hand.\n{}", toml::to_string(f)?);
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

async fn wallets_list(State(st): St, h: HeaderMap) -> Response {
    if let Err(r) = authed(&st, &h, false) {
        return r;
    }
    match load_leaders(&st.leaders_path) {
        Ok(f) => Json(json!({"wallets": f.leaders, "live": st.snapshot.read().status.as_ref().map(|s| s.leaders.clone())})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn wallet_add(State(st): St, h: HeaderMap, Json(b): Json<AddWallet>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if secrets::looks_like_private_key(&b.address) {
        return err(StatusCode::BAD_REQUEST, "that is a private key, not an address. Never paste key material here.");
    }
    let addr = b.address.trim().to_string();
    if mirror_common::ids::parse_pk(&addr).is_err() {
        return err(StatusCode::BAD_REQUEST, "not a valid Solana address");
    }
    let name = b.name.trim().to_string();
    if name.is_empty() || name.len() > 32 {
        return err(StatusCode::BAD_REQUEST, "name must be 1-32 characters");
    }
    let mut f = match load_leaders(&st.leaders_path) {
        Ok(f) => f,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    if f.leaders.iter().any(|l| l.name == name || l.address == addr) {
        return err(StatusCode::CONFLICT, "name or address already tracked");
    }
    let w = if b.w_mult.is_finite() { b.w_mult.clamp(0.0, 10.0) } else { 1.0 };
    f.leaders.push(LeaderCfg { name: name.clone(), address: addr.clone(), w_mult: w, paused: !b.copy, notes: b.notes });
    if let Err(e) = save_leaders(&st.leaders_path, &f) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    (st.commands)(CommandEnvelope { command: Command::AddLeader { name, address: addr, w_mult: w, copy: b.copy }, actor });
    Json(json!({"ok": true})).into_response()
}

async fn wallet_delete(State(st): St, h: HeaderMap, AxPath(name): AxPath<String>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let mut f = match load_leaders(&st.leaders_path) {
        Ok(f) => f,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let before = f.leaders.len();
    f.leaders.retain(|l| l.name != name);
    if f.leaders.len() == before {
        return err(StatusCode::NOT_FOUND, "no such wallet");
    }
    if let Err(e) = save_leaders(&st.leaders_path, &f) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    (st.commands)(CommandEnvelope { command: Command::RemoveLeader { name }, actor });
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct WalletMode {
    copy: bool,
}

async fn wallet_mode(State(st): St, h: HeaderMap, AxPath(name): AxPath<String>, Json(b): Json<WalletMode>) -> Response {
    let actor = match authed(&st, &h, true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let mut f = match load_leaders(&st.leaders_path) {
        Ok(f) => f,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let Some(l) = f.leaders.iter_mut().find(|l| l.name == name) else { return err(StatusCode::NOT_FOUND, "no such wallet") };
    l.paused = !b.copy;
    if let Err(e) = save_leaders(&st.leaders_path, &f) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    let cmd = if b.copy { Command::ResumeLeader { name } } else { Command::PauseLeader { name } };
    (st.commands)(CommandEnvelope { command: cmd, actor });
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct CheckWallet {
    address: String,
}

async fn wallet_test(State(st): St, h: HeaderMap, Json(b): Json<CheckWallet>) -> Response {
    if let Err(r) = authed(&st, &h, true) {
        return r;
    }
    if secrets::looks_like_private_key(&b.address) {
        return err(StatusCode::BAD_REQUEST, "that is a private key, not an address. Never paste key material here.");
    }
    let Some(url) = rpc_url(&st) else { return err(StatusCode::PRECONDITION_FAILED, "connect Helius or an RPC first") };
    Json(connectors::check_wallet(&url, b.address.trim()).await).into_response()
}

pub fn router(st: Arc<ApiState>, static_dir: Option<PathBuf>) -> Router {
    let api = Router::new()
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/status", get(status))
        .route("/api/command", post(command))
        .route("/api/ws", get(ws))
        .route("/api/connectors", get(connectors_list).put(connector_put))
        .route("/api/connectors/test", post(connector_test))
        .route("/api/connectors/{id}", delete(connector_delete))
        .route("/api/wallets", get(wallets_list).post(wallet_add))
        .route("/api/wallets/test", post(wallet_test))
        .route("/api/wallets/{name}", delete(wallet_delete))
        .route("/api/wallets/{name}/mode", put(wallet_mode))
        .with_state(st);
    match static_dir {
        Some(d) => api.fallback_service(tower_http::services::ServeDir::new(d)),
        None => api,
    }
}

pub async fn serve(bind: &str, st: Arc<ApiState>, static_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let l = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(bind, "dashboard API listening");
    axum::serve(l, router(st, static_dir)).await?;
    Ok(())
}

