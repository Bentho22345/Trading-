//! Replay simulator: feed recorded transactions (`getTransaction` JSON,
//! `jsonParsed` or `json` encoding) through the real engine in shadow mode
//! and report what MIRROR would have done, in order.
//!
//! Input directory layout:
//!   <dir>/**/*.json              transactions (any nesting)
//!   <dir>/accounts/<PUBKEY>.json optional `getAccountInfo` (base64) snapshots
//!                                applied before replay (fee config, pools…)
//!
//! Transactions are replayed in (slot, tx_index) order. Nothing touches the
//! network; Jupiter is disabled, so unpriceable trades fall back to the
//! shadow estimate at the leader's price (marked `est`).
use crate::engine::{Engine, EngineDeps, Input, Io, JupiterJob};
use anyhow::{Context, Result};
use base64::Engine as _;
use mirror_common::clock::now_ns;
use mirror_common::config::{Leader, MirrorConfig, RunMode, SenderKind};
use mirror_common::events::BusEvent;
use mirror_common::tx::TxView;
use mirror_common::types::SourceKind;
use mirror_common::Pubkey;
use mirror_exec::SignedTx;
use mirror_signal::{Payload, Signal};
use mirror_state::{AccountUpdate, State};
use mirror_storage::DbWrite;
use mirror_venues::Programs;
use serde_json::Value;
use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

#[derive(Default)]
pub struct ReplayIo {
    pub events: RefCell<Vec<BusEvent>>,
}

impl Io for ReplayIo {
    fn publish(&self, e: BusEvent) {
        if !matches!(e, BusEvent::Status(..) | BusEvent::Positions { .. } | BusEvent::Latency(..)) {
            self.events.borrow_mut().push(e);
        }
    }
    fn db(&self, _w: DbWrite) {}
    fn send(&self, _id: u64, _tx: SignedTx, _t: Option<SenderKind>) {}
    fn jupiter(&self, _id: u64, _job: JupiterJob) {}
    fn watch(&self, _a: Vec<Pubkey>) {}
    fn request_live(&self, _a: String, _t: String) {}
    fn track_leader(&self, _l: Pubkey, _add: bool) {}
}

fn unwrap_result(v: Value) -> Value {
    match v {
        Value::Object(mut m) if m.contains_key("result") => m.remove("result").unwrap_or(Value::Null),
        v => v,
    }
}

/// Load transactions and account snapshots from `dir`.
pub fn load_dir(dir: &Path) -> Result<(Vec<TxView>, Vec<AccountUpdate>)> {
    let mut txs = vec![];
    let mut accts = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let v = unwrap_result(serde_json::from_slice(&std::fs::read(&p)?).with_context(|| format!("{}", p.display()))?);
            let in_accounts = p.parent().and_then(|x| x.file_name()).and_then(|x| x.to_str()) == Some("accounts");
            if in_accounts {
                let Some(pk) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<Pubkey>().ok()) else {
                    continue; // snapshots must be named by their full address
                };
                let val = &v["value"];
                let (Some(owner), Some(data)) = (val["owner"].as_str(), val["data"][0].as_str()) else { continue };
                accts.push(AccountUpdate {
                    pubkey: pk,
                    owner: owner.parse()?,
                    lamports: val["lamports"].as_u64().unwrap_or(1),
                    data: base64::engine::general_purpose::STANDARD.decode(data)?,
                    slot: v["context"]["slot"].as_u64().unwrap_or(0),
                });
            } else if let Ok(t) = TxView::from_rpc_json(&v) {
                txs.push(t);
            }
        }
    }
    txs.sort_by_key(|t| (t.slot, t.tx_index.unwrap_or(0), t.signature.to_string()));
    txs.dedup_by(|a, b| a.signature == b.signature);
    Ok((txs, accts))
}

/// Run the engine over `txs` in shadow mode; returns trade-relevant events.
pub fn replay(mut cfg: MirrorConfig, leaders: Vec<Leader>, txs: &[TxView], accounts: &[AccountUpdate]) -> Vec<BusEvent> {
    cfg.mode.run_mode = RunMode::Shadow;
    cfg.exec.jupiter_fallback = false;
    let progs = Programs::mainnet();
    let me = Pubkey::new_unique();
    let state = Arc::new(State::new(me, leaders.iter().map(|l| l.pubkey), &progs));
    for a in accounts {
        state.apply(a);
    }
    let deps = EngineDeps {
        cfg,
        leaders,
        progs,
        state,
        key: None,
        live: false,
        metrics: Arc::new(mirror_telemetry::Metrics::new()),
        health: Arc::new(Default::default()),
        book: Default::default(),
        jupiter: None,
    };
    let mut e = Engine::new(deps, ReplayIo::default());
    for t in txs {
        e.handle(Input::Signal(Signal { source: SourceKind::Grpc, recv_ns: now_ns(), payload: Payload::Executed(Box::new(t.clone())) }));
    }
    e.io().events.take()
}

/// One line per decision, plus a summary.
pub fn render(events: &[BusEvent]) -> String {
    let mut s = String::new();
    let (mut buys, mut sells, mut skipped, mut failed, mut pnl) = (0, 0, 0, 0, 0.0);
    for e in events {
        match e {
            BusEvent::Detected { leader_name, side, mint, venue, sol, slot, .. } => {
                s.push_str(&format!("slot {slot:>10}  DETECT {leader_name} {} {:.4} SOL {} {}\n", side.as_str(), sol, venue.as_str(), short(mint)));
            }
            BusEvent::Filled(f) => {
                if f.side == mirror_common::types::Side::Buy {
                    buys += 1
                } else {
                    sells += 1
                }
                pnl += f.pnl_sol.unwrap_or(0.0);
                s.push_str(&format!(
                    "                  {} {} {:.4} SOL ({} tokens) {}{}\n",
                    if f.side == mirror_common::types::Side::Buy { "→ BUY " } else { "→ SELL" },
                    short(&f.mint),
                    f.my_sol,
                    f.my_tokens,
                    if f.routed { "est" } else { "native" },
                    f.pnl_sol.map(|p| format!(" pnl {p:+.4}")).unwrap_or_default()
                ));
            }
            BusEvent::Skipped { reason, detail, .. } => {
                skipped += 1;
                s.push_str(&format!("                  ✗ skip {reason} {detail}\n"));
            }
            BusEvent::Failed { reason, .. } => {
                failed += 1;
                s.push_str(&format!("                  ✗ failed {reason}\n"));
            }
            _ => {}
        }
    }
    s.push_str(&format!("\nREPLAY: {buys} buys, {sells} sells, {skipped} skipped, {failed} failed; realized shadow PnL {pnl:+.4} SOL\n"));
    s
}

fn short(m: &str) -> String {
    if m.len() > 8 {
        format!("{}…", &m[..6])
    } else {
        m.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_fixture_dir_in_order() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pump_curve");
        let (txs, _) = load_dir(&dir).unwrap();
        assert!(txs.len() > 5);
        assert!(txs.windows(2).all(|w| w[0].slot <= w[1].slot));
        let buy = txs.iter().find(|t| t.signature.to_string().starts_with("3xop8qMvJkV47D5c")).unwrap();
        let leader = Leader { name: "alpha".into(), pubkey: *buy.fee_payer().unwrap(), w_mult: 1.0, paused: false };
        let mut cfg = MirrorConfig::default();
        cfg.sizing.fixed_bankroll_sol = 10.0;
        cfg.sizing.min_trade_sol = 0.0001;
        cfg.sizing.max_fee_ratio = 1.0;
        let ev = replay(cfg, vec![leader], &txs, &[]);
        assert!(ev.iter().any(|e| matches!(e, BusEvent::Detected { .. })));
        let out = render(&ev);
        assert!(out.contains("REPLAY:"), "{out}");
        assert!(out.contains("→ BUY"), "{out}");
    }
}
