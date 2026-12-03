//! Live-mode gating (spec §2.3, Phase 6). Live trading requires ALL of:
//! 1. `mode.run_mode = "live"` in config and a loaded key;
//! 2. a passing soak report (≥ 72 h of shadow data, zero reconciliation
//!    drift, p99 detect→sign < 10 ms, no orphaned positions, kill switch
//!    exercised from the phone);
//! 3. the operator having typed exactly `GO LIVE` (via `mirror-core go-live`
//!    or `/mode live GO LIVE`), recorded in the append-only audit log.
//! Anything missing → the process runs in shadow mode and says why.
use anyhow::Result;
use mirror_common::clock::wall_ms;
use mirror_common::config::RunMode;
use mirror_storage::Db;
use serde::{Deserialize, Serialize};

pub const GO_LIVE_PHRASE: &str = "GO LIVE";
pub const KV_GO_LIVE: &str = "go_live_confirmed_ms";
pub const KV_SOAK: &str = "soak_report";
pub const SOAK_MIN_HOURS: f64 = 72.0;
pub const SOAK_MAX_P99_DETECT_TO_SIGN_US: u64 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SoakReport {
    pub generated_ms: i64,
    pub hours: f64,
    pub copies: u64,
    pub shadow_fills: u64,
    pub p50_detect_to_sign_us: u64,
    pub p99_detect_to_sign_us: u64,
    pub median_tracking_bps: Option<f64>,
    pub same_slot_pct: Option<f64>,
    pub drift_alerts: u64,
    pub orphaned_positions: u64,
    pub kill_tested_from_phone: bool,
    pub failures: Vec<String>,
    pub passed: bool,
}

fn quantile(v: &mut [u64], q: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * q).round() as usize]
}

impl SoakReport {
    /// Compute from the DB. `orphans` = open lots whose leader no longer holds
    /// the mint (computed by the engine from live state).
    pub fn compute(db: &Db, orphans: u64) -> Result<SoakReport> {
        let copies = db.copies_since(0)?;
        let fills = db.fills_since(0)?;
        let (t0, t1): (Option<i64>, Option<i64>) = db.conn.query_row("SELECT MIN(ts_ms), MAX(ts_ms) FROM copies", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let hours = match (t0, t1) {
            (Some(a), Some(b)) => (b - a) as f64 / 3.6e6,
            _ => 0.0,
        };
        let mut d2s: Vec<u64> = copies.iter().filter(|c| c.t_signed_ns > 0 && c.t_recv_ns > 0).map(|c| c.t_signed_ns.saturating_sub(c.t_recv_ns) / 1000).collect();
        let mut tr: Vec<f64> = copies.iter().filter_map(|c| c.tracking_error_bps).filter(|v| v.is_finite()).collect();
        tr.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let deltas: Vec<i64> = copies.iter().filter_map(|c| c.slot_delta).collect();
        let drift: i64 = db.conn.query_row("SELECT COUNT(*) FROM alerts WHERE title LIKE 'Reconciliation drift%'", [], |r| r.get(0))?;
        let kill: i64 = db.conn.query_row("SELECT COUNT(*) FROM audit_log WHERE action IN ('kill','panic_sell') AND (actor LIKE 'telegram:%' OR actor LIKE 'pwa:%')", [], |r| r.get(0))?;
        let mut r = SoakReport {
            generated_ms: wall_ms(),
            hours,
            copies: copies.len() as u64,
            shadow_fills: fills.iter().filter(|f| f.shadow).count() as u64,
            p50_detect_to_sign_us: quantile(&mut d2s.clone(), 0.5),
            p99_detect_to_sign_us: quantile(&mut d2s, 0.99),
            median_tracking_bps: tr.get(tr.len() / 2).copied(),
            same_slot_pct: if deltas.is_empty() { None } else { Some(deltas.iter().filter(|d| **d <= 0).count() as f64 * 100.0 / deltas.len() as f64) },
            drift_alerts: drift as u64,
            orphaned_positions: orphans,
            kill_tested_from_phone: kill > 0,
            failures: vec![],
            passed: false,
        };
        if r.hours < SOAK_MIN_HOURS {
            r.failures.push(format!("soak {:.1} h < {SOAK_MIN_HOURS} h", r.hours));
        }
        if r.copies == 0 {
            r.failures.push("no copies recorded".into());
        }
        if r.p99_detect_to_sign_us >= SOAK_MAX_P99_DETECT_TO_SIGN_US {
            r.failures.push(format!("p99 detect→sign {} µs ≥ 10 ms", r.p99_detect_to_sign_us));
        }
        if r.drift_alerts > 0 {
            r.failures.push(format!("{} reconciliation drift alerts", r.drift_alerts));
        }
        if r.orphaned_positions > 0 {
            r.failures.push(format!("{} orphaned positions", r.orphaned_positions));
        }
        if !r.kill_tested_from_phone {
            r.failures.push("kill switch never exercised from Telegram/PWA".into());
        }
        r.passed = r.failures.is_empty();
        Ok(r)
    }

    pub fn render(&self) -> String {
        let mut s = format!(
            "SOAK REPORT\nwindow: {:.1} h | copies: {} | shadow fills: {}\ndetect→sign p50 {} µs, p99 {} µs\nmedian tracking error: {}\nsame-slot: {}\ndrift alerts: {} | orphaned positions: {} | kill tested from phone: {}\n",
            self.hours,
            self.copies,
            self.shadow_fills,
            self.p50_detect_to_sign_us,
            self.p99_detect_to_sign_us,
            self.median_tracking_bps.map(|v| format!("{v:.1} bps")).unwrap_or("n/a".into()),
            self.same_slot_pct.map(|v| format!("{v:.1}%")).unwrap_or("n/a".into()),
            self.drift_alerts,
            self.orphaned_positions,
            self.kill_tested_from_phone
        );
        s.push_str(if self.passed { "RESULT: PASS\n" } else { "RESULT: FAIL\n" });
        for f in &self.failures {
            s.push_str(&format!("  - {f}\n"));
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Shadow { reason: String },
    Live,
}

/// Decide the effective run mode at startup.
pub fn decide(configured: RunMode, has_key: bool, db: &Db) -> Result<Decision> {
    if configured == RunMode::Shadow {
        return Ok(Decision::Shadow { reason: "config run_mode = shadow".into() });
    }
    if !has_key {
        return Ok(Decision::Shadow { reason: "no trading key loaded".into() });
    }
    let soak: Option<SoakReport> = db.kv_get(KV_SOAK)?.and_then(|s| serde_json::from_str(&s).ok());
    match soak {
        Some(r) if r.passed => {}
        Some(_) => return Ok(Decision::Shadow { reason: "last soak report did not pass".into() }),
        None => return Ok(Decision::Shadow { reason: "no soak report (run `mirror-core soak-report`)".into() }),
    }
    if db.kv_get(KV_GO_LIVE)?.is_none() {
        return Ok(Decision::Shadow { reason: "GO LIVE not confirmed (run `mirror-core go-live`)".into() });
    }
    Ok(Decision::Live)
}

/// Record the operator's typed confirmation. Only exact "GO LIVE" counts,
/// and only after a passing soak report.
pub fn confirm_go_live(db: &Db, typed: &str, actor: &str) -> Result<bool> {
    if typed.trim() != GO_LIVE_PHRASE {
        db.audit(actor, "go_live_rejected", "confirmation phrase mismatch")?;
        return Ok(false);
    }
    let soak: Option<SoakReport> = db.kv_get(KV_SOAK)?.and_then(|s| serde_json::from_str(&s).ok());
    if !soak.map(|r| r.passed).unwrap_or(false) {
        db.audit(actor, "go_live_rejected", "no passing soak report")?;
        return Ok(false);
    }
    db.kv_set(KV_GO_LIVE, &wall_ms().to_string())?;
    db.audit(actor, "go_live_confirmed", "operator typed GO LIVE")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_common::events::LatencyRecord;

    #[test]
    fn gating_requires_everything() {
        let db = Db::memory().unwrap();
        assert!(matches!(decide(RunMode::Shadow, true, &db).unwrap(), Decision::Shadow { .. }));
        assert!(matches!(decide(RunMode::Live, false, &db).unwrap(), Decision::Shadow { .. }));
        assert!(matches!(decide(RunMode::Live, true, &db).unwrap(), Decision::Shadow { reason } if reason.contains("soak")));
        // failing soak: no data
        let r = SoakReport::compute(&db, 0).unwrap();
        assert!(!r.passed && r.failures.len() >= 3);
        db.kv_set(KV_SOAK, &serde_json::to_string(&r).unwrap()).unwrap();
        assert!(!confirm_go_live(&db, "GO LIVE", "cli").unwrap());
        // passing soak (forged for the test)
        let mut ok = r.clone();
        ok.passed = true;
        db.kv_set(KV_SOAK, &serde_json::to_string(&ok).unwrap()).unwrap();
        assert!(matches!(decide(RunMode::Live, true, &db).unwrap(), Decision::Shadow { reason } if reason.contains("GO LIVE")));
        assert!(!confirm_go_live(&db, "go live", "cli").unwrap());
        assert!(!confirm_go_live(&db, "yes", "cli").unwrap());
        assert!(confirm_go_live(&db, "GO LIVE", "cli").unwrap());
        assert_eq!(decide(RunMode::Live, true, &db).unwrap(), Decision::Live);
    }

    #[test]
    fn soak_metrics() {
        let db = Db::memory().unwrap();
        for i in 0..100u64 {
            let rec = LatencyRecord {
                leader_sig: format!("s{i}"),
                t_recv_ns: 1_000,
                t_signed_ns: 1_000 + 2_000_000,
                slot_delta: Some(if i < 60 { 0 } else { 1 }),
                tracking_error_bps: Some(10.0),
                outcome: "shadow".into(),
                ..Default::default()
            };
            db.insert_copy(&rec).unwrap();
        }
        db.conn.execute("UPDATE copies SET ts_ms = ts_ms - 80*3600*1000 WHERE leader_sig='s0'", []).unwrap();
        db.audit("telegram:1", "kill", "").unwrap();
        let r = SoakReport::compute(&db, 0).unwrap();
        assert_eq!(r.p99_detect_to_sign_us, 2000);
        assert_eq!(r.same_slot_pct, Some(60.0));
        assert!(r.hours > 79.0);
        assert!(r.passed, "{}", r.render());
        let r = SoakReport::compute(&db, 1).unwrap();
        assert!(!r.passed);
    }
}
