//! SQLite storage (WAL). The hot path never touches the database: it
//! `try_send`s `DbWrite`s to a writer thread; if the queue is full the write
//! is dropped and counted. Readers (API, Telegram, scout, reports) open
//! their own connections.
use anyhow::{Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use mirror_common::clock::wall_ms;
use mirror_common::events::{AlertLevel, BusEvent, FillReport, LatencyRecord};
use mirror_common::types::TradeEvent;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct LeaderTradeRow {
    pub leader: String,
    pub leader_name: String,
    pub mint: String,
    pub side: String,
    pub venue: String,
    pub sol_lamports: u64,
    pub tokens: u64,
    pub leader_sol_pre: u64,
    pub slot: u64,
    pub ts_ms: i64,
}

const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE IF NOT EXISTS leader_trades (
        signature TEXT PRIMARY KEY,
        leader TEXT NOT NULL, leader_name TEXT NOT NULL,
        mint TEXT NOT NULL, side TEXT NOT NULL, venue TEXT NOT NULL,
        sol_lamports INTEGER NOT NULL, tokens INTEGER NOT NULL, decimals INTEGER NOT NULL,
        leader_sol_pre INTEGER NOT NULL, leader_token_pre INTEGER NOT NULL, leader_token_post INTEGER NOT NULL,
        slot INTEGER NOT NULL, tx_index INTEGER, source TEXT NOT NULL,
        precision TEXT NOT NULL, routed INTEGER NOT NULL, ts_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS leader_trades_leader ON leader_trades(leader, ts_ms);
    CREATE TABLE IF NOT EXISTS copies (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts_ms INTEGER NOT NULL, leader_sig TEXT NOT NULL, leader TEXT NOT NULL,
        side TEXT, outcome TEXT NOT NULL, slot_delta INTEGER, tracking_error_bps REAL,
        recv_to_send_ns INTEGER, fee_ratio REAL, json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS copies_ts ON copies(ts_ms);
    CREATE INDEX IF NOT EXISTS copies_leader ON copies(leader, ts_ms);
    CREATE TABLE IF NOT EXISTS fills (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts_ms INTEGER NOT NULL, shadow INTEGER NOT NULL, side TEXT NOT NULL,
        leader TEXT NOT NULL, leader_name TEXT NOT NULL, mint TEXT NOT NULL, venue TEXT NOT NULL,
        my_sol REAL NOT NULL, pnl_sol REAL, leader_sig TEXT NOT NULL, my_sig TEXT, json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS fills_ts ON fills(ts_ms);
    CREATE TABLE IF NOT EXISTS skips (
        id INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL,
        leader_name TEXT NOT NULL, mint TEXT NOT NULL, side TEXT NOT NULL,
        reason TEXT NOT NULL, detail TEXT NOT NULL, leader_sig TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS source_race (
        signature TEXT PRIMARY KEY, winner TEXT NOT NULL, arrivals TEXT NOT NULL, ts_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS alerts (
        id INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL,
        level TEXT NOT NULL, title TEXT NOT NULL, detail TEXT NOT NULL
    );
    -- Append-only: every command, config change and mode change.
    CREATE TABLE IF NOT EXISTS audit_log (
        id INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL,
        actor TEXT NOT NULL, action TEXT NOT NULL, detail TEXT NOT NULL
    );
    CREATE TRIGGER IF NOT EXISTS audit_no_update BEFORE UPDATE ON audit_log BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS audit_no_delete BEFORE DELETE ON audit_log BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
    CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, ts_ms INTEGER NOT NULL);
    "#,
];

pub struct Db {
    pub conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn)
    }
    pub fn memory() -> Result<Db> {
        Self::init(Connection::open_in_memory()?)
    }
    fn init(conn: Connection) -> Result<Db> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let db = Db { conn };
        db.migrate()?;
        Ok(db)
    }
    fn migrate(&self) -> Result<()> {
        let v: i64 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, m) in MIGRATIONS.iter().enumerate().skip(v as usize) {
            self.conn.execute_batch(m).with_context(|| format!("migration {}", i + 1))?;
            self.conn.pragma_update(None, "user_version", (i + 1) as i64)?;
        }
        Ok(())
    }

    pub fn insert_leader_trade(&self, t: &TradeEvent, leader_name: &str, source: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO leader_trades VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            params![
                t.signature.to_string(),
                t.leader.to_string(),
                leader_name,
                t.mint.to_string(),
                t.side.as_str(),
                t.venue.as_str(),
                t.sol_amount as i64,
                t.token_amount as i64,
                t.token_decimals,
                t.leader_sol_pre as i64,
                t.leader_token_pre as i64,
                t.leader_token_post as i64,
                t.slot as i64,
                t.tx_index.map(|x| x as i64),
                source,
                format!("{:?}", t.precision).to_lowercase(),
                t.routed,
                wall_ms()
            ],
        )?;
        Ok(())
    }

    /// Recorded leader trades since `ts_ms` (scout input), oldest first.
    pub fn leader_trades_since(&self, ts_ms: i64) -> Result<Vec<LeaderTradeRow>> {
        let mut st = self.conn.prepare("SELECT leader, leader_name, mint, side, venue, sol_lamports, tokens, leader_sol_pre, slot, ts_ms FROM leader_trades WHERE ts_ms >= ?1 ORDER BY slot, ts_ms")?;
        let rows = st.query_map([ts_ms], |r| {
            Ok(LeaderTradeRow {
                leader: r.get(0)?,
                leader_name: r.get(1)?,
                mint: r.get(2)?,
                side: r.get(3)?,
                venue: r.get(4)?,
                sol_lamports: r.get::<_, i64>(5)? as u64,
                tokens: r.get::<_, i64>(6)? as u64,
                leader_sol_pre: r.get::<_, i64>(7)? as u64,
                slot: r.get::<_, i64>(8)? as u64,
                ts_ms: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_copy(&self, r: &LatencyRecord) -> Result<()> {
        let first_send = r.t_sent_ns.iter().map(|(_, t)| *t).min();
        self.conn.execute(
            "INSERT INTO copies (ts_ms, leader_sig, leader, side, outcome, slot_delta, tracking_error_bps, recv_to_send_ns, fee_ratio, json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                wall_ms(),
                r.leader_sig,
                r.leader,
                r.side.map(|s| s.as_str()),
                r.outcome,
                r.slot_delta,
                r.tracking_error_bps,
                first_send.map(|t| t.saturating_sub(r.t_recv_ns) as i64),
                r.fee_ratio,
                serde_json::to_string(r)?
            ],
        )?;
        Ok(())
    }

    pub fn insert_fill(&self, f: &FillReport) -> Result<()> {
        self.conn.execute(
            "INSERT INTO fills (ts_ms, shadow, side, leader, leader_name, mint, venue, my_sol, pnl_sol, leader_sig, my_sig, json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![wall_ms(), f.shadow, f.side.as_str(), f.leader, f.leader_name, f.mint, f.venue.as_str(), f.my_sol, f.pnl_sol, f.leader_sig, f.my_sig, serde_json::to_string(f)?],
        )?;
        Ok(())
    }

    pub fn audit(&self, actor: &str, action: &str, detail: &str) -> Result<()> {
        self.conn.execute("INSERT INTO audit_log (ts_ms, actor, action, detail) VALUES (?1,?2,?3,?4)", params![wall_ms(), actor, action, detail])?;
        Ok(())
    }

    pub fn kv_set(&self, k: &str, v: &str) -> Result<()> {
        self.conn.execute("INSERT INTO kv VALUES (?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value, ts_ms=excluded.ts_ms", params![k, v, wall_ms()])?;
        Ok(())
    }
    pub fn kv_get(&self, k: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM kv WHERE key=?1", [k], |r| r.get(0)).optional()?)
    }

    pub fn apply_event(&self, e: &BusEvent) -> Result<()> {
        match e {
            BusEvent::Filled(f) => self.insert_fill(f),
            BusEvent::Latency(r) => self.insert_copy(r),
            BusEvent::Skipped { leader_name, mint, side, reason, detail, leader_sig } => {
                self.conn.execute(
                    "INSERT INTO skips (ts_ms, leader_name, mint, side, reason, detail, leader_sig) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![wall_ms(), leader_name, mint, side.as_str(), reason, detail, leader_sig],
                )?;
                Ok(())
            }
            BusEvent::Alert { level, title, detail } => {
                let lvl = match level {
                    AlertLevel::Info => "info",
                    AlertLevel::Warn => "warn",
                    AlertLevel::Critical => "critical",
                };
                self.conn.execute("INSERT INTO alerts (ts_ms, level, title, detail) VALUES (?1,?2,?3,?4)", params![wall_ms(), lvl, title, detail])?;
                Ok(())
            }
            BusEvent::SourceRace { signature, winner, arrivals } => {
                self.conn.execute("INSERT OR IGNORE INTO source_race VALUES (?1,?2,?3,?4)", params![signature, winner.as_str(), serde_json::to_string(arrivals)?, wall_ms()])?;
                Ok(())
            }
            BusEvent::ConfigChanged { key, old, new, actor } => self.audit(actor, "config_set", &format!("{key}: {old} -> {new}")),
            _ => Ok(()),
        }
    }

    // ---- reads (API / reports) ----

    pub fn recent_fills(&self, limit: usize) -> Result<Vec<FillReport>> {
        let mut st = self.conn.prepare("SELECT json FROM fills ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn copies_since(&self, ts_ms: i64) -> Result<Vec<LatencyRecord>> {
        let mut st = self.conn.prepare("SELECT json FROM copies WHERE ts_ms >= ?1 ORDER BY id")?;
        let rows = st.query_map([ts_ms], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn fills_since(&self, ts_ms: i64) -> Result<Vec<FillReport>> {
        let mut st = self.conn.prepare("SELECT json FROM fills WHERE ts_ms >= ?1 ORDER BY id")?;
        let rows = st.query_map([ts_ms], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn audit_tail(&self, limit: usize) -> Result<Vec<(i64, String, String, String)>> {
        let mut st = self.conn.prepare("SELECT ts_ms, actor, action, detail FROM audit_log ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Skip reasons with counts since `ts_ms`.
    pub fn skip_counts(&self, ts_ms: i64) -> Result<Vec<(String, i64)>> {
        let mut st = self.conn.prepare("SELECT reason, COUNT(*) FROM skips WHERE ts_ms >= ?1 GROUP BY reason ORDER BY 2 DESC")?;
        let rows = st.query_map([ts_ms], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Writes requested by the hot path / core.
#[derive(Debug, Clone)]
pub enum DbWrite {
    Event(Box<BusEvent>),
    LeaderTrade { trade: Box<TradeEvent>, leader_name: String, source: String },
    Audit { actor: String, action: String, detail: String },
    Kv { key: String, value: String },
}

#[derive(Clone)]
pub struct Writer {
    tx: Sender<DbWrite>,
    pub dropped: Arc<AtomicU64>,
}

impl Writer {
    /// Never blocks. Returns false (and counts) when the queue is full.
    pub fn send(&self, w: DbWrite) -> bool {
        match self.tx.try_send(w) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }
    /// Audit writes must not be lost: blocking send with a short timeout,
    /// used only off the hot path (command handling).
    pub fn audit(&self, actor: &str, action: &str, detail: &str) {
        let w = DbWrite::Audit { actor: actor.into(), action: action.into(), detail: detail.into() };
        if self.tx.send_timeout(w, std::time::Duration::from_secs(2)).is_err() {
            tracing::error!("audit write lost: {action}");
        }
    }
}

/// Start the writer thread. Returns the handle and the thread.
pub fn spawn_writer(path: &Path, capacity: usize) -> Result<(Writer, std::thread::JoinHandle<()>)> {
    let db = Db::open(path)?;
    let (tx, rx) = bounded(capacity);
    let h = std::thread::Builder::new().name("db-writer".into()).spawn(move || writer_loop(db, rx))?;
    Ok((Writer { tx, dropped: Arc::new(AtomicU64::new(0)) }, h))
}

fn writer_loop(db: Db, rx: Receiver<DbWrite>) {
    while let Ok(first) = rx.recv() {
        // Batch whatever is queued into one transaction.
        let _ = db.conn.execute_batch("BEGIN");
        let handle = |w: DbWrite| {
            let r = match w {
                DbWrite::Event(e) => db.apply_event(&e),
                DbWrite::LeaderTrade { trade, leader_name, source } => db.insert_leader_trade(&trade, &leader_name, &source),
                DbWrite::Audit { actor, action, detail } => db.audit(&actor, &action, &detail),
                DbWrite::Kv { key, value } => db.kv_set(&key, &value),
            };
            if let Err(e) = r {
                tracing::warn!("db write failed: {e:#}");
            }
        };
        handle(first);
        for w in rx.try_iter().take(1000) {
            handle(w);
        }
        let _ = db.conn.execute_batch("COMMIT");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_common::types::{Side, SourceKind, Venue};

    fn fill() -> FillReport {
        FillReport {
            shadow: true,
            side: Side::Buy,
            leader_name: "a".into(),
            leader: "L".into(),
            mint: "M".into(),
            venue: Venue::PumpCurve,
            routed: false,
            leader_sol: 1.0,
            leader_fraction: 0.1,
            my_sol: 0.1,
            my_tokens: 5,
            token_decimals: 6,
            my_fraction: 0.05,
            bankroll_sol: 2.0,
            leader_slot: 1,
            my_slot: Some(2),
            slot_delta: Some(1),
            detect_to_send_us: Some(900),
            source: SourceKind::Grpc,
            entry_delta_pct: Some(1.0),
            fees_sol: 0.001,
            fee_ratio: 0.01,
            leader_sig: "S".into(),
            my_sig: None,
            pnl_sol: None,
            pnl_pct: None,
            leader_pnl_pct: None,
            hold_secs: None,
            full_exit: false,
        }
    }

    #[test]
    fn roundtrip_and_audit_is_append_only() {
        let db = Db::memory().unwrap();
        db.apply_event(&BusEvent::Filled(fill())).unwrap();
        assert_eq!(db.recent_fills(10).unwrap(), vec![fill()]);
        db.audit("telegram:1", "kill", "").unwrap();
        assert!(db.conn.execute("DELETE FROM audit_log", []).is_err());
        assert!(db.conn.execute("UPDATE audit_log SET actor='x'", []).is_err());
        assert_eq!(db.audit_tail(5).unwrap().len(), 1);
        db.kv_set("risk", "{}").unwrap();
        db.kv_set("risk", "{1}").unwrap();
        assert_eq!(db.kv_get("risk").unwrap().as_deref(), Some("{1}"));
        db.apply_event(&BusEvent::Skipped { leader_name: "a".into(), mint: "m".into(), side: Side::Buy, reason: "fee_ratio".into(), detail: "".into(), leader_sig: "s".into() }).unwrap();
        assert_eq!(db.skip_counts(0).unwrap(), vec![("fee_ratio".into(), 1)]);
        assert!(db.leader_trades_since(0).unwrap().is_empty());
        db.conn.execute("INSERT INTO leader_trades VALUES ('s','L','a','M','buy','pump_curve',5,7,6,100,0,7,9,NULL,'grpc','exact',0,42)", []).unwrap();
        let r = db.leader_trades_since(0).unwrap();
        assert_eq!((r[0].side.as_str(), r[0].sol_lamports, r[0].tokens, r[0].slot, r[0].ts_ms), ("buy", 5, 7, 9, 42));
        assert!(db.leader_trades_since(43).unwrap().is_empty());
    }

    #[test]
    fn writer_thread() {
        let dir = std::env::temp_dir().join(format!("mirror-test-{}", std::process::id()));
        let path = dir.join("t.sqlite");
        let (w, h) = spawn_writer(&path, 16).unwrap();
        for _ in 0..5 {
            assert!(w.send(DbWrite::Event(Box::new(BusEvent::Filled(fill())))));
        }
        w.audit("pwa:x", "pause_buys", "");
        drop(w);
        h.join().unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(db.recent_fills(10).unwrap().len(), 5);
        assert_eq!(db.audit_tail(10).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).ok();
    }
}
