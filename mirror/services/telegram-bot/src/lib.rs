//! Telegram bot: notification cards + control commands, locked to one user.
//!
//! Bot API usage (TODO_VERIFY every item against
//! https://core.telegram.org/bots/api; the docs could not be read from the
//! build environment):
//! - method URL `https://api.telegram.org/bot<token>/<method>`, JSON POST
//! - `getUpdates` {offset, timeout, allowed_updates}: long polling
//! - `sendMessage` {chat_id, text, parse_mode:"HTML", reply_markup}
//! - `answerCallbackQuery` {callback_query_id}
//! - 429 responses carry `parameters.retry_after` (seconds)
//! - message text limit 4096 chars; callback_data ≤ 64 bytes
//!
//! The token is never logged: request errors are stripped of their URL.
pub mod cards;
pub mod commands;

use anyhow::{bail, Result};
use commands::{Action, Query};
use mirror_common::config::{NotifyLevel, TelegramCfg};
use mirror_common::events::{BusEvent, CommandEnvelope, FillReport, LatencyRecord, PositionView, StatusSnapshot};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Notify};

pub const API_BASE: &str = "https://api.telegram.org"; // TODO_VERIFY
pub const MAX_TEXT: usize = 4096; // TODO_VERIFY
const QUEUE_CAP: usize = 500;

pub type CommandSink = Arc<dyn Fn(CommandEnvelope) -> bool + Send + Sync>;

pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    pub fn new(token: &str) -> Result<Self> {
        if token.is_empty() || !token.contains(':') {
            bail!("telegram bot token missing or malformed");
        }
        Ok(Client { http: reqwest::Client::builder().timeout(Duration::from_secs(40)).build()?, base: format!("{API_BASE}/bot{token}") })
    }

    /// Ok(result) | Err((retry_after_secs, message)). Never includes the URL.
    pub async fn call(&self, method: &str, body: &Value) -> std::result::Result<Value, (Option<u64>, String)> {
        let r = self.http.post(format!("{}/{method}", self.base)).json(body).send().await.map_err(|e| (None, e.without_url().to_string()))?;
        let status = r.status();
        let v: Value = r.json().await.map_err(|_| (None, format!("HTTP {status}: not JSON")))?;
        if v["ok"].as_bool() == Some(true) {
            Ok(v["result"].clone())
        } else {
            Err((v["parameters"]["retry_after"].as_u64(), format!("HTTP {status}: {}", v["description"].as_str().unwrap_or("error"))))
        }
    }
}

pub fn send_body(chat_id: i64, c: &cards::Card) -> Value {
    let mut text = c.text.clone();
    if text.chars().count() > MAX_TEXT {
        text = text.chars().take(MAX_TEXT - 1).collect::<String>() + "…";
    }
    let mut b = json!({"chat_id": chat_id, "text": text, "parse_mode": "HTML"});
    if !c.buttons.is_empty() {
        let kb: Vec<Vec<Value>> = c.buttons.iter().map(|row| row.iter().map(|x| json!({"text": x.text, "callback_data": x.data})).collect()).collect();
        b["reply_markup"] = json!({"inline_keyboard": kb});
    }
    b
}

/// Outgoing queue: critical messages jump ahead; normal ones drop oldest
/// when the queue is full (a burst never blocks the bus).
#[derive(Default)]
pub struct Outbox {
    critical: Mutex<VecDeque<cards::Card>>,
    normal: Mutex<VecDeque<cards::Card>>,
    pub dropped: std::sync::atomic::AtomicU64,
    notify: Notify,
}

impl Outbox {
    pub fn push(&self, c: cards::Card) {
        if c.critical {
            self.critical.lock().push_back(c);
        } else {
            let mut q = self.normal.lock();
            if q.len() >= QUEUE_CAP {
                q.pop_front();
                self.dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            q.push_back(c);
        }
        self.notify.notify_one();
    }
    pub fn pop(&self) -> Option<cards::Card> {
        self.critical.lock().pop_front().or_else(|| self.normal.lock().pop_front())
    }
    pub fn len(&self) -> usize {
        self.critical.lock().len() + self.normal.lock().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What the bot knows, fed from the bus.
#[derive(Default)]
pub struct View {
    pub status: Option<StatusSnapshot>,
    pub positions: Vec<PositionView>,
    pub fills_today: Vec<FillReport>,
    pub latency: VecDeque<LatencyRecord>,
    pub day: i64,
    pub level_override: Option<NotifyLevel>,
}

impl View {
    pub fn apply(&mut self, e: &BusEvent, today: i64) {
        if self.day != today {
            self.day = today;
            self.fills_today.clear();
        }
        match e {
            BusEvent::Status(s) => self.status = Some(s.clone()),
            BusEvent::Positions { positions } => self.positions = positions.clone(),
            BusEvent::Filled(f) => self.fills_today.push(f.clone()),
            BusEvent::Latency(r) => {
                self.latency.push_back(r.clone());
                while self.latency.len() > 1000 {
                    self.latency.pop_front();
                }
            }
            _ => {}
        }
    }

    pub fn answer(&self, q: &Query) -> String {
        match q {
            Query::Status => self.status.as_ref().map(cards::status_text).unwrap_or("No status yet.".into()),
            Query::Positions => cards::positions_text(&self.positions),
            Query::Leaders => self.status.as_ref().map(cards::leaders_text).unwrap_or("No status yet.".into()),
            Query::Pnl | Query::Digest => {
                let buys = self.fills_today.iter().filter(|f| f.side == mirror_common::types::Side::Buy).count();
                let sells: Vec<&FillReport> = self.fills_today.iter().filter(|f| f.side == mirror_common::types::Side::Sell).collect();
                let pnl: f64 = sells.iter().filter_map(|f| f.pnl_sol).sum();
                let wins = sells.iter().filter(|f| f.pnl_sol.unwrap_or(0.0) > 0.0).count();
                let unreal: f64 = self.positions.iter().filter_map(|p| p.unrealized_sol).sum();
                format!("<b>Today</b>: {buys} buys, {} sells ({wins} winners)\nrealized {pnl:+.4} SOL | unrealized {unreal:+.4} SOL | open {}", sells.len(), self.positions.len())
            }
            Query::Latency => {
                let mut d: Vec<u64> = self.latency.iter().filter(|r| r.t_signed_ns > r.t_recv_ns).map(|r| (r.t_signed_ns - r.t_recv_ns) / 1000).collect();
                if d.is_empty() {
                    return "No copies yet.".into();
                }
                d.sort_unstable();
                let q = |p: f64| d[((d.len() - 1) as f64 * p).round() as usize];
                let deltas: Vec<i64> = self.latency.iter().filter_map(|r| r.slot_delta).collect();
                let same = if deltas.is_empty() { 0.0 } else { deltas.iter().filter(|x| **x <= 0).count() as f64 * 100.0 / deltas.len() as f64 };
                format!("detect→sign (last {}): p50 {} µs, p99 {} µs\nsame-slot {same:.0}%", d.len(), q(0.5), q(0.99))
            }
        }
    }
}

fn text_card(text: String, critical: bool) -> cards::Card {
    cards::Card { text, buttons: vec![], critical }
}

/// Run the bot until the bus closes. Requires `allowed_user_id` and `chat_id`.
pub async fn run(cfg: TelegramCfg, token: String, bus: broadcast::Sender<BusEvent>, commands: CommandSink, startup_notice: Option<String>) -> Result<()> {
    if cfg.allowed_user_id == 0 || cfg.chat_id == 0 {
        bail!("telegram.allowed_user_id and telegram.chat_id must be set");
    }
    let client = Arc::new(Client::new(&token)?);
    drop(token);
    let outbox = Arc::new(Outbox::default());
    let view = Arc::new(Mutex::new(View::default()));
    if let Some(n) = startup_notice {
        outbox.push(text_card(n, true));
    }

    // Sender: rate-limited, honours retry_after.
    {
        let (client, outbox) = (client.clone(), outbox.clone());
        let chat = cfg.chat_id;
        let gap = Duration::from_secs_f64(1.0 / cfg.max_msgs_per_sec.clamp(0.1, 25.0));
        tokio::spawn(async move {
            loop {
                let Some(c) = outbox.pop() else {
                    outbox.notify.notified().await;
                    continue;
                };
                match client.call("sendMessage", &send_body(chat, &c)).await {
                    Ok(_) => {}
                    Err((Some(retry), _)) => {
                        tokio::time::sleep(Duration::from_secs(retry.min(120))).await;
                        outbox.push(c); // requeue (critical stays first)
                    }
                    Err((None, e)) => tracing::warn!(error = e.as_str(), "telegram send failed"),
                }
                tokio::time::sleep(gap).await;
            }
        });
    }

    // Bus → cards.
    {
        let (outbox, view) = (outbox.clone(), view.clone());
        let mut rx = bus.subscribe();
        let base_level = cfg.notify_level;
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(e) => {
                        let level = {
                            let mut v = view.lock();
                            v.apply(&e, local_day());
                            v.level_override.unwrap_or(base_level)
                        };
                        if let Some(c) = cards::card(&e, level) {
                            outbox.push(c);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => outbox.push(text_card(format!("⚠️ Telegram fell behind: {n} events not shown"), false)),
                    Err(_) => break,
                }
            }
        });
    }

    // Daily digest at `digest_hour_local`, in the server's local time zone
    // (set TZ for the service; there is no tz database in the binary).
    {
        let (outbox, view) = (outbox.clone(), view.clone());
        let hour = cfg.digest_hour_local;
        tokio::spawn(async move {
            let mut last: Option<chrono::NaiveDate> = None;
            loop {
                let now = chrono::Local::now().naive_local();
                if digest_due(now, hour, last) {
                    last = Some(now.date());
                    let text = format!("🗓 <b>Daily digest</b>\n{}", view.lock().answer(&Query::Digest));
                    outbox.push(text_card(text, false));
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    // Updates: long poll; only the allowed user is obeyed.
    let mut offset: i64 = 0;
    loop {
        // TODO_VERIFY: getUpdates parameters (offset, timeout, allowed_updates).
        let body = json!({"offset": offset, "timeout": 30, "allowed_updates": ["message", "callback_query"]});
        let updates = match client.call("getUpdates", &body).await {
            Ok(v) => v,
            Err((retry, e)) => {
                tracing::warn!(error = e.as_str(), "telegram getUpdates failed");
                tokio::time::sleep(Duration::from_secs(retry.unwrap_or(5).min(60))).await;
                continue;
            }
        };
        for u in updates.as_array().cloned().unwrap_or_default() {
            offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
            handle_update(&u, &cfg, &client, &outbox, &view, &commands).await;
        }
    }
}

async fn handle_update(u: &Value, cfg: &TelegramCfg, client: &Client, outbox: &Outbox, view: &Mutex<View>, commands: &CommandSink) {
    let (from, text, cb_id, cb_data) = if let Some(m) = u.get("message") {
        (m["from"]["id"].as_i64(), m["text"].as_str().map(|s| s.to_string()), None, None)
    } else if let Some(c) = u.get("callback_query") {
        (c["from"]["id"].as_i64(), None, c["id"].as_str().map(|s| s.to_string()), c["data"].as_str().map(|s| s.to_string()))
    } else {
        return;
    };
    if from != Some(cfg.allowed_user_id) {
        tracing::warn!(from = from.unwrap_or(0), "telegram: ignored message from non-allowlisted user");
        return;
    }
    let actor = format!("telegram:{}", cfg.allowed_user_id);
    if let Some(id) = cb_id {
        let _ = client.call("answerCallbackQuery", &json!({"callback_query_id": id})).await;
        let positions = view.lock().positions.clone();
        let cmds = commands::callback(cb_data.as_deref().unwrap_or(""), &positions);
        if cmds.is_empty() {
            outbox.push(text_card("Nothing to do (position already closed?)".into(), true));
        }
        for c in cmds {
            commands(CommandEnvelope { command: c, actor: actor.clone() });
        }
        return;
    }
    let Some(text) = text else { return };
    let reply = match commands::parse(&text) {
        Action::Cmd(c) => {
            let ok = commands(CommandEnvelope { command: c, actor });
            if ok {
                "✅ sent".to_string()
            } else {
                "❌ engine queue full".to_string()
            }
        }
        Action::Query(q) => view.lock().answer(&q),
        Action::Notify(l) => {
            view.lock().level_override = l;
            format!("Notifications: {}", l.map(|l| format!("{l:?}")).unwrap_or("default".into()))
        }
        Action::Help => commands::HELP.to_string(),
        Action::Reply(r) => r,
    };
    outbox.push(text_card(reply, true));
}

/// Local calendar day number: "today" counters reset at local midnight,
/// matching the digest.
fn local_day() -> i64 {
    use chrono::Datelike;
    chrono::Local::now().date_naive().num_days_from_ce() as i64
}

/// True once per local day, in the configured hour.
pub fn digest_due(now: chrono::NaiveDateTime, hour: u32, last: Option<chrono::NaiveDate>) -> bool {
    use chrono::Timelike;
    now.hour() == hour && last != Some(now.date())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outbox_priority_and_cap() {
        let o = Outbox::default();
        for i in 0..(QUEUE_CAP + 10) {
            o.push(text_card(format!("n{i}"), false));
        }
        o.push(text_card("crit".into(), true));
        assert_eq!(o.pop().unwrap().text, "crit");
        assert_eq!(o.pop().unwrap().text, "n10");
        assert_eq!(o.dropped.load(std::sync::atomic::Ordering::Relaxed), 10);
    }
    #[test]
    fn body_shape_and_truncation() {
        let c = cards::Card { text: "x".repeat(5000), buttons: vec![vec![cards::Button { text: "Sell".into(), data: "s|50|M".into() }]], critical: false };
        let b = send_body(7, &c);
        assert_eq!(b["text"].as_str().unwrap().chars().count(), MAX_TEXT);
        assert_eq!(b["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "s|50|M");
        assert!(Client::new("").is_err());
    }

    #[test]
    fn digest_once_per_day_in_its_hour() {
        let at = |d: u32, h: u32, m: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, m, 0).unwrap();
        assert!(!digest_due(at(3, 20, 59), 21, None));
        assert!(digest_due(at(3, 21, 0), 21, None));
        let sent = Some(at(3, 21, 0).date());
        assert!(!digest_due(at(3, 21, 30), 21, sent));
        assert!(digest_due(at(4, 21, 1), 21, sent));
    }
}
