//! End-to-end engine tests on real mainnet fixtures (shadow and live paths,
//! no network): signal → decode → size → risk → plan → fill → book → events.
use base64::Engine as _;
use mirror_common::clock::now_ns;
use mirror_common::config::{Leader, MirrorConfig, SenderKind};
use mirror_common::events::{BusEvent, Command, CommandEnvelope};
use mirror_common::tx::TxView;
use mirror_common::types::{Side, SourceKind};
use mirror_common::Pubkey;
use mirror_core::engine::{Engine, EngineDeps, Input, Io, JupiterJob};
use mirror_core::keystore::HotKey;
use mirror_exec::SignedTx;
use mirror_signal::{Payload, Signal, SlotStatus};
use mirror_state::{AccountUpdate, State};
use mirror_storage::DbWrite;
use mirror_venues::Programs;
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Default)]
struct Rec {
    events: RefCell<Vec<BusEvent>>,
    db: RefCell<Vec<DbWrite>>,
    sends: RefCell<Vec<(u64, SignedTx)>>,
    jobs: RefCell<Vec<(u64, JupiterJob)>>,
    watched: RefCell<Vec<Pubkey>>,
    tracked: RefCell<Vec<(Pubkey, bool)>>,
}

impl Io for Rec {
    fn publish(&self, e: BusEvent) {
        self.events.borrow_mut().push(e);
    }
    fn db(&self, w: DbWrite) {
        self.db.borrow_mut().push(w);
    }
    fn send(&self, id: u64, tx: SignedTx, _t: Option<SenderKind>) {
        self.sends.borrow_mut().push((id, tx));
    }
    fn jupiter(&self, id: u64, job: JupiterJob) {
        self.jobs.borrow_mut().push((id, job));
    }
    fn watch(&self, a: Vec<Pubkey>) {
        self.watched.borrow_mut().extend(a);
    }
    fn request_live(&self, _a: String, _t: String) {}
    fn track_leader(&self, l: Pubkey, add: bool) {
        self.tracked.borrow_mut().push((l, add));
    }
}

fn fixture(name: &str) -> TxView {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pump_curve").join(format!("{name}.json"));
    TxView::from_rpc_json(&serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()).unwrap()
}

fn snapshot(name: &str) -> (Pubkey, Vec<u8>) {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/accounts").join(format!("{name}.json"));
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
    let val = &v["result"]["value"];
    (val["owner"].as_str().unwrap().parse().unwrap(), base64::engine::general_purpose::STANDARD.decode(val["data"][0].as_str().unwrap()).unwrap())
}

fn cfg() -> MirrorConfig {
    let mut c = MirrorConfig::default();
    c.sizing.fixed_bankroll_sol = 10.0;
    c.sizing.min_trade_sol = 0.0001;
    c.sizing.max_fee_ratio = 1.0;
    c.exec.jupiter_fallback = false;
    c
}

fn engine(leader: Pubkey, c: MirrorConfig, key: Option<HotKey>, live: bool) -> Engine<Rec> {
    let progs = Programs::mainnet();
    let me = key.as_ref().map(|k| k.pubkey()).unwrap_or_else(Pubkey::new_unique);
    let state = Arc::new(State::new(me, [leader], &progs));
    let (owner, data) = snapshot("pump_fee_config");
    let addr = mirror_venues::pda::pump_fee_config(&progs.pump_fees, &progs.pump_curve);
    state.apply(&AccountUpdate { pubkey: addr, owner, lamports: 1, data, slot: 1 });
    let deps = EngineDeps {
        cfg: c,
        leaders: vec![Leader { name: "alpha".into(), pubkey: leader, w_mult: 1.0, paused: false }],
        progs,
        state,
        key,
        live,
        metrics: Arc::new(mirror_telemetry::Metrics::new()),
        health: Arc::new(Default::default()),
        book: Default::default(),
        jupiter: None,
    };
    Engine::new(deps, Rec::default())
}

fn sig(tx: &TxView, source: SourceKind) -> Input {
    Input::Signal(Signal { source, recv_ns: now_ns(), payload: Payload::Executed(Box::new(tx.clone())) })
}

fn fills(e: &Engine<Rec>) -> Vec<mirror_common::events::FillReport> {
    e.io().events.borrow().iter().filter_map(|x| if let BusEvent::Filled(f) = x { Some(f.clone()) } else { None }).collect()
}

fn skips(e: &Engine<Rec>) -> Vec<String> {
    e.io().events.borrow().iter().filter_map(|x| if let BusEvent::Skipped { reason, .. } = x { Some(reason.clone()) } else { None }).collect()
}

const BUY: &str = "3xop8qMvJkV47D5c"; // non-mayhem pump curve buy, 0.1 SOL of 2.16
const MAYHEM_BUY: &str = "9nXzJBYEHZtesMoD";

#[test]
fn shadow_buy_native_from_seeded_curve_then_panic_sell() {
    let tx = fixture(BUY);
    let leader = *tx.fee_payer().unwrap();
    let mut e = engine(leader, cfg(), None, false);
    e.handle(sig(&tx, SourceKind::Grpc));
    let f = fills(&e);
    assert_eq!(f.len(), 1, "skips: {:?}", skips(&e));
    let b = &f[0];
    assert!(b.shadow && b.side == Side::Buy && !b.routed, "native, not estimated: {b:?}");
    assert!(b.my_sol > 0.0 && b.my_tokens > 0);
    // Proportionality: our fraction of B equals the leader's fraction of their SOL (w_mult 1).
    assert!((b.my_fraction - b.leader_fraction).abs() < 1e-3 || b.my_fraction < b.leader_fraction, "{b:?}");
    assert_eq!(e.book.open_count(), 1);
    // curve + mint subscribed for later updates
    assert!(e.io().watched.borrow().len() >= 2);
    // A duplicate arrival from a slower source is ignored.
    e.handle(sig(&tx, SourceKind::HeliusWs));
    assert_eq!(fills(&e).len(), 1);
    // Panic sell exits everything (exits allowed even though it also kills buys).
    e.handle(Input::Command(CommandEnvelope { command: Command::PanicSell, actor: "telegram:1".into() }));
    let f = fills(&e);
    assert_eq!(f.len(), 2);
    assert_eq!(f[1].side, Side::Sell);
    assert!(f[1].pnl_sol.is_some());
    assert_eq!(e.book.open_count(), 0);
    assert!(e.risk.state.killed);
    assert!(e.io().db.borrow().iter().any(|w| matches!(w, DbWrite::Audit { action, .. } if action == "panic_sell")));
}

#[test]
fn mayhem_coins_are_ignored() {
    let tx = fixture(MAYHEM_BUY);
    let leader = *tx.fee_payer().unwrap();
    let mut e = engine(leader, cfg(), None, false);
    e.handle(sig(&tx, SourceKind::Grpc));
    assert!(fills(&e).is_empty());
    assert_eq!(skips(&e), vec!["MAYHEM_COIN".to_string()]);
    // Not even via Jupiter.
    let mut c = cfg();
    c.exec.jupiter_fallback = true;
    let mut e = engine(leader, c, None, false);
    e.handle(sig(&tx, SourceKind::Grpc));
    assert!(e.io().jobs.borrow().is_empty());
}

#[test]
fn kill_and_pause_block_buys() {
    let tx = fixture(BUY);
    let leader = *tx.fee_payer().unwrap();
    let mut e = engine(leader, cfg(), None, false);
    e.handle(Input::Command(CommandEnvelope { command: Command::Kill, actor: "pwa:x".into() }));
    e.handle(sig(&tx, SourceKind::Grpc));
    assert!(fills(&e).is_empty());
    assert_eq!(skips(&e).len(), 1);
    let mut e = engine(leader, cfg(), None, false);
    e.handle(Input::Command(CommandEnvelope { command: Command::PauseLeader { name: "alpha".into() }, actor: "telegram:1".into() }));
    e.handle(sig(&tx, SourceKind::Grpc));
    assert!(fills(&e).is_empty());
}

#[test]
fn stale_signal_is_not_copied() {
    let tx = fixture(BUY);
    let leader = *tx.fee_payer().unwrap();
    let mut c = cfg();
    c.risk.max_signal_age_ms = 10;
    let mut e = engine(leader, c, None, false);
    let recv = now_ns();
    std::thread::sleep(std::time::Duration::from_millis(30));
    e.handle(Input::Signal(Signal { source: SourceKind::Grpc, recv_ns: recv, payload: Payload::Executed(Box::new(tx)) }));
    assert!(fills(&e).is_empty());
    assert_eq!(skips(&e).len(), 1);
}

#[test]
fn live_buy_signs_sends_and_expires() {
    let tx = fixture(BUY);
    let leader = *tx.fee_payer().unwrap();
    let kp = solana_sdk::signature::Keypair::new();
    let json = format!("[{}]", kp.to_bytes().iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","));
    let key = HotKey::from_keypair(mirror_core::keystore::parse_keypair_json(json.as_bytes()).unwrap());
    let mut e = engine(leader, cfg(), Some(key), true);
    // live wallet: 10 SOL, fresh blockhash from the stream
    e_state(&e).me.write().sol = 10_000_000_000;
    e.handle(Input::Signal(Signal { source: SourceKind::Grpc, recv_ns: now_ns(), payload: Payload::Slot { slot: tx.slot, status: SlotStatus::Processed } }));
    e.handle(Input::Signal(Signal { source: SourceKind::Grpc, recv_ns: now_ns(), payload: Payload::Blockhash { hash: solana_sdk::hash::Hash::new_from_array([7; 32]), slot: tx.slot } }));
    e.handle(sig(&tx, SourceKind::Grpc));
    assert_eq!(e.io().sends.borrow().len(), 1, "skips {:?} events {:?}", skips(&e), e.io().events.borrow());
    assert!(fills(&e).is_empty(), "live fills only on our landed tx");
    // never lands → blockhash expiry → Failed
    e.handle(Input::Signal(Signal { source: SourceKind::Grpc, recv_ns: now_ns(), payload: Payload::Slot { slot: tx.slot + 500, status: SlotStatus::Processed } }));
    assert!(e.io().events.borrow().iter().any(|x| matches!(x, BusEvent::Failed { reason, .. } if reason.starts_with("EXPIRED"))));
    assert_eq!(e.copies_in_flight(), 0);
}

fn e_state(e: &Engine<Rec>) -> Arc<State> {
    e.state()
}


#[test]
fn pumpswap_without_pool_state_is_unverified() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pumpswap/3DSz4GDxt1RR5GmQ.json");
    let tx = TxView::from_rpc_json(&serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()).unwrap();
    let leader = *tx.fee_payer().unwrap();
    let mut e = engine(leader, cfg(), None, false);
    e.handle(sig(&tx, SourceKind::Grpc));
    assert_eq!(skips(&e), vec!["MAYHEM_UNVERIFIED".to_string()]);
    // the pool is now watched, so the next trade can be verified
    assert!(!e.io().watched.borrow().is_empty());
}

#[test]
fn add_track_only_then_copy_then_remove_wallet() {
    let tx = fixture(BUY);
    let leader = *tx.fee_payer().unwrap();
    let mut e = engine(Pubkey::new_unique(), cfg(), None, false);
    let add = |copy: bool| Input::Command(CommandEnvelope { command: Command::AddLeader { name: "beta".into(), address: leader.to_string(), w_mult: 1.0, copy }, actor: "pwa:s".into() });
    // unknown wallet → ignored entirely
    e.handle(sig(&tx, SourceKind::Grpc));
    assert!(fills(&e).is_empty() && skips(&e).is_empty());
    // track only → detected but not copied
    e.handle(add(false));
    assert_eq!(e.io().tracked.borrow().as_slice(), &[(leader, true)]);
    let tx2 = tx.clone();
    e.handle(sig(&tx2, SourceKind::Grpc));
    assert!(fills(&e).is_empty());
    assert!(e.io().events.borrow().iter().any(|x| matches!(x, BusEvent::Detected { .. })));
    // copy → next trade copies (fresh signature needed; reuse via a new engine)
    let mut e = engine(Pubkey::new_unique(), cfg(), None, false);
    e.handle(add(true));
    e.handle(sig(&tx, SourceKind::Grpc));
    assert_eq!(fills(&e).len(), 1);
    e.handle(Input::Command(CommandEnvelope { command: Command::RemoveLeader { name: "beta".into() }, actor: "pwa:s".into() }));
    assert!(!e.leaders().iter().any(|l| l.name == "beta"));
    // bad address rejected
    e.handle(Input::Command(CommandEnvelope { command: Command::AddLeader { name: "x".into(), address: "notakey".into(), w_mult: 1.0, copy: true }, actor: "pwa:s".into() }));
    assert!(!e.leaders().iter().any(|l| l.name == "x"));
}

#[test]
fn hot_reload_announces_changes() {
    let mut e = engine(Pubkey::new_unique(), cfg(), None, false);
    let mut c = e.cfg.clone();
    c.sizing.max_trade_sol = 0.05;
    e.handle(Input::Reload(Box::new(c)));
    assert_eq!(e.cfg.sizing.max_trade_sol, 0.05);
    assert!(e.io().events.borrow().iter().any(|x| matches!(x, BusEvent::ConfigChanged { key, .. } if key == "sizing")));
    let n = e.io().events.borrow().len();
    let same = e.cfg.clone();
    e.handle(Input::Reload(Box::new(same)));
    assert_eq!(e.io().events.borrow().len(), n, "no change → no notice");
}
