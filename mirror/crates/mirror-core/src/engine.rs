//! The hot path. One thread owns all mutable trading state (book, risk gate,
//! racer, confirmation tracker) and processes inputs strictly in order:
//!
//!   signal → decode → (mayhem check) → size → risk → plan → fees → sign →
//!   send (live) | simulated fill (shadow) → book → events
//!
//! Everything slow lives behind [`Io`], whose methods must not block: HTTP
//! sends and Jupiter planning are spawned onto the async runtime and their
//! results come back as [`Input`]s. No RPC call is made here: pool, wallet
//! and blockhash state are pushed into [`State`] by the streams.
use crate::keystore::HotKey;
use mirror_common::clock::{now_ns, wall_ms};
use mirror_common::config::Leader;
use mirror_common::config::{MirrorConfig, OrphanPolicy, RunMode, SenderKind, SignalMode, TransferOutPolicy};
use mirror_common::events::{AlertLevel, BusEvent, Command, CommandEnvelope, FillReport, LatencyRecord, LeaderStatus, StatusSnapshot};
use mirror_common::ids::{self, pk};
use mirror_common::tx::TxView;
use mirror_common::types::{LeaderAction, Precision, Side, SourceKind, TradeEvent, TransferOutEvent, Venue};
use mirror_common::{lamports_to_sol, Pubkey, Signature};
use mirror_exec::confirm::{Outcome, Pending, Tracker};
use mirror_exec::fees::{self, FeePlan};
use mirror_exec::plan::{ExecPlan, PlanError, Planner, RouteKind};
use mirror_exec::sender::SendResult;
use mirror_exec::{shadow, sign_tx, SignedTx};
use mirror_positions::{Book, BuyFill};
use mirror_risk::{BuyCtx, RiskGate};
use mirror_signal::health::Health;
use mirror_signal::racer::{Racer, Stage as RaceStage};
use mirror_signal::{Payload, Signal, SlotStatus};
use mirror_sizing::{self as sizing, BuyInput, SellInput, SkipReason, Wallet};
use mirror_state::{Applied, CurveEntry, State};
use mirror_storage::DbWrite;
use mirror_telemetry::{Metrics, Stage};
use mirror_venues::pump::{self, TradeEventData};
use mirror_venues::{decode_meta, decode_raw, DecodeOutcome, Programs, RawAmounts, TipAccounts};
use rand::seq::IndexedRandom;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

/// A Jupiter `/build` request the runtime performs off-thread.
#[derive(Debug, Clone)]
pub struct JupiterJob {
    pub side: Side,
    pub venue: Venue,
    pub mint: Pubkey,
    pub amount: u64,
    pub slippage_bps: u64,
}

/// Side effects. Implementations must return immediately.
pub trait Io {
    fn publish(&self, e: BusEvent);
    fn db(&self, w: DbWrite);
    fn send(&self, copy_id: u64, tx: SignedTx, tier: Option<SenderKind>);
    fn jupiter(&self, copy_id: u64, job: JupiterJob);
    /// Subscribe these accounts on the account stream.
    fn watch(&self, accounts: Vec<Pubkey>);
    /// Check the live gate off-thread (DB read) and answer with
    /// `Input::LiveDecision`.
    fn request_live(&self, actor: String, typed: String);
    /// Add/remove a leader wallet on the transaction + token streams.
    fn track_leader(&self, leader: Pubkey, add: bool);
}

#[derive(Debug)]
pub enum Input {
    Signal(Signal),
    Planned {
        copy_id: u64,
        result: Result<ExecPlan, PlanError>,
    },
    Sent {
        copy_id: u64,
        results: Vec<SendResult>,
    },
    Command(CommandEnvelope),
    LiveDecision {
        allowed: bool,
        actor: String,
        reason: String,
    },
    /// Hot reload of mirror.toml (only sizing/risk/exec/filters apply).
    Reload(Box<MirrorConfig>),
    Tick,
}

#[derive(Debug, Clone)]
struct Copy {
    id: u64,
    leader: Pubkey,
    leader_name: String,
    side: Side,
    trade: TradeEvent,
    source: SourceKind,
    recv_ns: u64,
    decoded_ns: u64,
    sized_ns: u64,
    signed_ns: u64,
    sent: Vec<(String, u64)>,
    leader_fraction: f64,
    my_fraction: f64,
    bankroll: u64,
    amount_in: u64,
    full_exit: bool,
    /// Manual sell of one lot (phone / panic) instead of a mirrored exit.
    lot_id: Option<String>,
    plan: Option<ExecPlan>,
    fee: Option<FeePlan>,
    speculative: bool,
    /// Fraction of this buy's tokens the leader sold while it was in flight.
    leader_sold_after: f64,
    orphaned: bool,
}

pub struct EngineDeps {
    pub cfg: MirrorConfig,
    pub leaders: Vec<Leader>,
    pub progs: Programs,
    pub state: Arc<State>,
    pub key: Option<HotKey>,
    pub live: bool,
    pub metrics: Arc<Metrics>,
    pub health: Arc<Health>,
    pub book: Book,
    pub jupiter: Option<mirror_exec::jupiter::Jupiter>,
}

pub struct Engine<I: Io> {
    pub cfg: MirrorConfig,
    leaders: HashMap<Pubkey, Leader>,
    progs: Programs,
    tips: TipAccounts,
    state: Arc<State>,
    planner: Planner,
    pub book: Book,
    pub risk: RiskGate,
    racer: Racer,
    tracker: Tracker,
    key: Option<HotKey>,
    pub live: bool,
    me: Pubkey,
    /// Shadow-mode virtual free SOL (lamports).
    pub shadow_free: i64,
    metrics: Arc<Metrics>,
    health: Arc<Health>,
    io: I,
    copies: HashMap<u64, Copy>,
    next_id: u64,
    /// Leader signatures we already acted on (speculative → executed dedupe).
    acted: HashMap<Signature, u64>,
    watched: HashSet<Pubkey>,
    sender_tips: Vec<Pubkey>,
    started_ns: u64,
    last_status_ns: u64,
    last_reconcile_ns: u64,
    per_leader_copies: HashMap<Pubkey, u64>,
    /// Lots opened from speculative signals, by leader signature (orphan policy).
    spec_lots: HashMap<Signature, Vec<String>>,
}

fn skip_code(r: SkipReason) -> String {
    r.as_str().to_string()
}

impl<I: Io> Engine<I> {
    pub fn new(d: EngineDeps, io: I) -> Self {
        let me = d.state.my_pubkey;
        let mut risk = RiskGate::new(d.cfg.risk.clone());
        for l in d.leaders.iter().filter(|l| l.paused) {
            risk.state.paused_leaders.insert(l.pubkey);
        }
        let shadow_free = mirror_common::sol_to_lamports(d.cfg.sizing.fixed_bankroll_sol) as i64 - d.book.open_cost() as i64;
        Engine {
            racer: Racer::new(d.cfg.hot_path.racer_ttl_secs),
            planner: Planner { progs: d.progs.clone(), state: d.state.clone(), me, jupiter: d.jupiter },
            leaders: d.leaders.into_iter().map(|l| (l.pubkey, l)).collect(),
            tips: TipAccounts::with_defaults(),
            sender_tips: ids::HELIUS_SENDER_TIP_ACCOUNTS.iter().map(|s| Pubkey::from_str(s).unwrap()).collect(),
            progs: d.progs,
            state: d.state,
            book: d.book,
            risk,
            tracker: Tracker::default(),
            key: d.key,
            live: d.live,
            me,
            shadow_free,
            metrics: d.metrics,
            health: d.health,
            io,
            copies: HashMap::new(),
            next_id: 1,
            acted: HashMap::new(),
            watched: HashSet::new(),
            started_ns: now_ns(),
            last_status_ns: 0,
            last_reconcile_ns: now_ns(),
            per_leader_copies: HashMap::new(),
            spec_lots: HashMap::new(),
            cfg: d.cfg,
        }
    }

    pub fn state(&self) -> Arc<State> {
        self.state.clone()
    }

    pub fn io(&self) -> &I {
        &self.io
    }

    pub fn handle(&mut self, input: Input) {
        match input {
            Input::Signal(s) => self.on_signal(s),
            Input::Planned { copy_id, result } => self.on_planned(copy_id, result),
            Input::Sent { copy_id, results } => self.on_sent(copy_id, results),
            Input::Command(c) => self.on_command(c),
            Input::LiveDecision { allowed, actor, reason } => self.on_live_decision(allowed, actor, reason),
            Input::Reload(c) => self.on_reload(*c),
            Input::Tick => self.on_tick(now_ns()),
        }
    }

    /// Apply hot sections from a re-read config file. Every changed section
    /// is announced (ConfigChanged → audit log + Telegram notice).
    fn on_reload(&mut self, new: MirrorConfig) {
        let sections: [(&str, String, String); 4] =
            [("sizing", j(&self.cfg.sizing), j(&new.sizing)), ("risk", j(&self.cfg.risk), j(&new.risk)), ("exec", j(&self.cfg.exec), j(&new.exec)), ("filters", j(&self.cfg.filters), j(&new.filters))];
        let mut changed = false;
        for (name, old, newv) in sections {
            if old != newv {
                changed = true;
                self.io.publish(BusEvent::ConfigChanged { key: name.into(), old: old.replace('\n', "; "), new: newv.replace('\n', "; "), actor: "config-file".into() });
            }
        }
        if changed {
            self.cfg.sizing = new.sizing;
            self.cfg.risk = new.risk;
            self.cfg.exec = new.exec;
            self.cfg.filters = new.filters;
            self.risk.reload(self.cfg.risk.clone());
        }
        if j(&new.mode) != j(&self.cfg.mode) || j(&new.feeds) != j(&self.cfg.feeds) || j(&new.keys) != j(&self.cfg.keys) {
            self.alert(AlertLevel::Warn, "Config changes need a restart", "mode/feeds/keys sections are only read at startup".into());
        }
    }

    // ------------------------------------------------------------------
    // signals

    fn on_signal(&mut self, s: Signal) {
        match s.payload {
            Payload::Account(u) => match self.state.apply(&u) {
                Applied::AmmPool(_) => {
                    let accts = self.state.pool_accounts();
                    self.watch(accts);
                }
                _ => {}
            },
            Payload::Slot { slot, status } => {
                if matches!(status, SlotStatus::Processed | SlotStatus::FirstShred | SlotStatus::Confirmed) && slot > self.state.chain.slot() {
                    self.state.chain.set_slot(slot);
                }
                for o in self.tracker.on_slot(self.state.chain.slot()) {
                    self.on_outcome(o);
                }
            }
            Payload::Blockhash { hash, slot } => self.state.chain.set_blockhash(hash, slot),
            Payload::Executed(tx) => self.on_executed(&tx, s.source, s.recv_ns),
            Payload::PreExec { tx, executed } => self.on_preexec(&tx, executed, s.source, s.recv_ns),
        }
    }

    fn leader_of(&self, tx: &TxView) -> Option<Pubkey> {
        tx.signers().iter().find(|k| self.leaders.contains_key(k)).copied()
    }

    fn on_executed(&mut self, tx: &TxView, source: SourceKind, recv_ns: u64) {
        if self.tracker.is_ours(&tx.signature) {
            if let Some(o) = self.tracker.on_executed(tx) {
                self.on_outcome(o);
            }
            return;
        }
        let Some(leader) = self.leader_of(tx) else { return };
        if !self.racer.admit(tx.signature, RaceStage::Executed, source, recv_ns) {
            return;
        }
        let failed = tx.meta.as_ref().map(|m| m.failed).unwrap_or(false);
        if self.acted.contains_key(&tx.signature) {
            // Already acted on the pre-execution signal.
            if failed {
                self.on_orphan(&tx.signature);
            }
            return;
        }
        if failed {
            return;
        }
        let events = pump::trade_events(tx, &self.progs.pump_curve);
        self.seed_curves(&events, tx.slot);
        let out = decode_meta(tx, &leader, &self.progs, &self.tips);
        let decoded_ns = now_ns();
        self.metrics.record(Stage::Decode, decoded_ns.saturating_sub(recv_ns));
        match out {
            DecodeOutcome::Action(LeaderAction::Trade(t)) => {
                let mayhem = self.mayhem_status(&t, &events);
                self.on_trade(t, source, recv_ns, decoded_ns, false, mayhem);
            }
            DecodeOutcome::Action(LeaderAction::TransferOut(t)) => self.on_transfer_out(t, source, recv_ns, decoded_ns),
            DecodeOutcome::NotATrade(_) => {}
            DecodeOutcome::Unsupported(why) => {
                let name = self.leaders.get(&leader).map(|l| l.name.clone()).unwrap_or_default();
                self.io.publish(BusEvent::Skipped { leader_name: name, mint: String::new(), side: Side::Buy, reason: "UNSUPPORTED".into(), detail: why, leader_sig: tx.signature.to_string() });
            }
        }
    }

    fn on_preexec(&mut self, tx: &TxView, executed: Option<bool>, source: SourceKind, recv_ns: u64) {
        let Some(leader) = self.leader_of(tx) else { return };
        if executed == Some(false) {
            if self.acted.contains_key(&tx.signature) {
                self.on_orphan(&tx.signature);
            }
            return;
        }
        let first = self.racer.admit(tx.signature, RaceStage::PreExec, source, recv_ns);
        if !first || self.cfg.mode.signal_mode != SignalMode::Speculative || self.acted.contains_key(&tx.signature) {
            return;
        }
        let st = self.state.clone();
        let resolver = move |acct: &Pubkey| st.leader_token_mint(&leader, acct);
        let Some(raw) = decode_raw(tx, &leader, &self.progs, &resolver) else { return };
        if !ids::is_sol_like_mint(&raw.quote_mint) {
            return;
        }
        let lw = self.state.leader(&leader).unwrap_or_default();
        let decimals = self.state.pools.mints.get(&raw.mint).map(|m| m.0).unwrap_or(6);
        let (sol, tokens) = match raw.amounts {
            RawAmounts::QuoteIn { quote_in, min_base_out } => (quote_in, min_base_out),
            RawAmounts::BaseOut { base_out, max_quote_in } => (max_quote_in, base_out),
            RawAmounts::BaseIn { base_in, min_quote_out } => (min_quote_out, base_in),
            RawAmounts::QuoteOut { quote_out, max_base_in } => (quote_out, max_base_in),
        };
        let tok_pre = lw.token(&raw.mint);
        let t = TradeEvent {
            leader,
            mint: raw.mint,
            side: raw.side,
            venue: raw.venue,
            sol_amount: sol,
            token_amount: tokens,
            token_decimals: decimals,
            token_program: raw.base_token_program.unwrap_or_else(pk::TOKEN_PROGRAM),
            leader_sol_pre: lw.sol,
            leader_wsol_pre: lw.wsol,
            leader_token_pre: tok_pre,
            leader_token_post: if raw.side == Side::Sell { tok_pre.saturating_sub(tokens) } else { tok_pre + tokens },
            pool: raw.pool,
            quote_mint: raw.quote_mint,
            slot: tx.slot,
            tx_index: tx.tx_index,
            signature: tx.signature,
            executed,
            precision: Precision::Estimated,
            routed: false,
        };
        let decoded_ns = now_ns();
        self.metrics.record(Stage::Decode, decoded_ns.saturating_sub(recv_ns));
        // No meta → no TradeEvent: mayhem known only from streamed state.
        let mayhem = self.mayhem_status(&t, &[]);
        self.on_trade(t, source, recv_ns, decoded_ns, true, mayhem);
    }

    /// Seed curve state from TradeEvents when the stream has not delivered
    /// the curve yet (or holds an older slot).
    fn seed_curves(&mut self, events: &[TradeEventData], slot: u64) {
        for e in events {
            let addr = mirror_venues::pda::pump_bonding_curve(&self.progs.pump_curve, &e.mint);
            let newer = self.state.pools.curves.get(&addr).map(|c| c.slot < slot).unwrap_or(true);
            if newer {
                if let Some(c) = e.seed_curve() {
                    self.state.pools.curves.insert(addr, CurveEntry { curve: c, slot });
                }
            }
        }
    }

    /// Some(true) mayhem, Some(false) verified not mayhem, None unknown.
    /// Only pump coins can be mayhem; other venues → Some(false) unless the
    /// mint is known from a pump curve.
    pub fn mayhem_status(&self, t: &TradeEvent, events: &[TradeEventData]) -> Option<bool> {
        if let Some(e) = events.iter().find(|e| e.mint == t.mint && e.quote_mint.is_some()) {
            return Some(e.mayhem_mode);
        }
        if let Some(c) = self.state.curve_for_mint(&self.progs, &t.mint) {
            return Some(c.curve.is_mayhem_mode);
        }
        match t.venue {
            Venue::PumpSwap => self.state.pools.amm.get(&t.pool).map(|e| e.pool.is_mayhem_mode),
            Venue::PumpCurve => None,
            _ => Some(false),
        }
    }

    fn watch(&mut self, accts: Vec<Pubkey>) {
        let new: Vec<Pubkey> = accts.into_iter().filter(|a| self.watched.insert(*a)).collect();
        if !new.is_empty() {
            self.io.watch(new);
        }
    }

    fn watch_for_trade(&mut self, t: &TradeEvent) {
        let mut v = vec![t.mint];
        match t.venue {
            Venue::PumpCurve => v.push(mirror_venues::pda::pump_bonding_curve(&self.progs.pump_curve, &t.mint)),
            Venue::PumpSwap => {
                v.push(t.pool);
                v.push(mirror_venues::pda::pump_bonding_curve(&self.progs.pump_curve, &t.mint));
            }
            _ => {}
        }
        self.watch(v);
    }

    // ------------------------------------------------------------------
    // decisions

    fn leader_name(&self, l: &Pubkey) -> String {
        self.leaders.get(l).map(|x| x.name.clone()).unwrap_or_else(|| mirror_common::types::short(l))
    }

    fn skip(&self, t: &TradeEvent, reason: &str, detail: String) {
        self.metrics.inc(&format!("skip_{}", reason.to_lowercase()));
        self.io.publish(BusEvent::Skipped { leader_name: self.leader_name(&t.leader), mint: t.mint.to_string(), side: t.side, reason: reason.into(), detail, leader_sig: t.signature.to_string() });
    }

    fn wallet(&self) -> Wallet {
        if self.live {
            let w = self.state.me.read();
            Wallet { sol: w.sol, wsol: w.wsol, open_cost: self.book.open_cost() }
        } else {
            Wallet { sol: self.shadow_free.max(0) as u64, wsol: 0, open_cost: self.book.open_cost() }
        }
    }

    fn on_trade(&mut self, t: TradeEvent, source: SourceKind, recv_ns: u64, decoded_ns: u64, speculative: bool, mayhem: Option<bool>) {
        self.io.db(DbWrite::LeaderTrade { trade: Box::new(t.clone()), leader_name: self.leader_name(&t.leader), source: source.as_str().into() });
        self.io.publish(BusEvent::Detected {
            leader_name: self.leader_name(&t.leader),
            leader: t.leader.to_string(),
            side: t.side,
            mint: t.mint.to_string(),
            venue: t.venue,
            sol: lamports_to_sol(t.sol_amount),
            slot: t.slot,
            source,
            signature: t.signature.to_string(),
        });
        self.watch_for_trade(&t);
        match t.side {
            Side::Buy => self.on_buy(t, source, recv_ns, decoded_ns, speculative, mayhem),
            Side::Sell => self.on_sell(t, source, recv_ns, decoded_ns, speculative),
        }
    }

    fn new_copy(&mut self, t: &TradeEvent, source: SourceKind, recv_ns: u64, decoded_ns: u64, speculative: bool) -> Copy {
        let id = self.next_id;
        self.next_id += 1;
        Copy {
            id,
            leader: t.leader,
            leader_name: self.leader_name(&t.leader),
            side: t.side,
            trade: t.clone(),
            source,
            recv_ns,
            decoded_ns,
            sized_ns: 0,
            signed_ns: 0,
            sent: vec![],
            leader_fraction: 0.0,
            my_fraction: 0.0,
            bankroll: 0,
            amount_in: 0,
            full_exit: false,
            lot_id: None,
            plan: None,
            fee: None,
            speculative,
            leader_sold_after: 0.0,
            orphaned: false,
        }
    }

    fn on_buy(&mut self, t: TradeEvent, source: SourceKind, recv_ns: u64, decoded_ns: u64, speculative: bool, mayhem: Option<bool>) {
        match mayhem {
            Some(true) => return self.skip(&t, "MAYHEM_COIN", "mayhem-mode coins are ignored".into()),
            None => return self.skip(&t, "MAYHEM_UNVERIFIED", "pump coin without curve/pool state: cannot verify it is not mayhem".into()),
            Some(false) => {}
        }
        let now = now_ns();
        let age_ms = now.saturating_sub(recv_ns) / 1_000_000;
        let native = matches!(t.venue, Venue::PumpCurve | Venue::PumpSwap);
        let cap_room = match self.risk.check_buy(&BuyCtx { leader: &t.leader, mint: &t.mint, venue: t.venue, signal_age_ms: age_ms, now_ms: wall_ms(), via_fallback: !native }, &self.book) {
            Ok(r) => r,
            Err(r) => return self.skip(&t, r.code(), format!("{r:?}")),
        };
        let w = self.wallet();
        let bankroll = sizing::bankroll(&self.cfg.sizing, &w);
        let spendable = sizing::spendable(&self.cfg.sizing, &w);
        let basis = t.leader_sol_pre + if self.cfg.sizing.include_wsol { t.leader_wsol_pre } else { 0 };
        let w_mult = self.leaders.get(&t.leader).map(|l| l.w_mult).unwrap_or(0.0);
        // Provisional size → native quote → chase guard → final size.
        let provisional = if basis == 0 { 0 } else { ((t.sol_amount as f64 / basis as f64).min(1.0) * bankroll as f64 * w_mult) as u64 };
        let provisional = provisional.min(mirror_common::sol_to_lamports(self.cfg.sizing.max_trade_sol)).min(spendable).min(cap_room);
        let est_cu = self.cu_limit_for(t.venue);
        let est_fees = fees::plan(&self.cfg.exec, provisional.max(1), false, est_cu, self.network_cu_price(), self.cfg.sizing.max_fee_ratio).total;
        let leader_price = t.price_lamports_per_unit();
        let premium = |plan: &ExecPlan| -> Option<f64> {
            let ours = plan.expected_price()?;
            if leader_price > 0.0 {
                Some((ours / leader_price - 1.0) * 100.0)
            } else {
                None
            }
        };
        let probe = if provisional > 0 { self.planner.plan_native(&self.cfg.exec, Side::Buy, t.venue, &t.mint, &t.pool, &t.token_program, provisional) } else { Err(PlanError::ZeroOut) };
        if matches!(probe, Err(PlanError::Mayhem)) {
            return self.skip(&t, "MAYHEM_COIN", "mayhem-mode coins are ignored".into());
        }
        let entry_premium_pct = probe.as_ref().ok().and_then(&premium);
        let d = match sizing::size_buy(
            &self.cfg.sizing,
            &BuyInput { leader_spent: t.sol_amount, leader_basis: basis, w_mult, bankroll, spendable, cap_room, est_fixed_costs: est_fees, entry_premium_pct },
        ) {
            Ok(d) => d,
            Err(r) => return self.skip(&t, &skip_code(r).to_uppercase(), format!("{r:?}")),
        };
        let mut c = self.new_copy(&t, source, recv_ns, decoded_ns, speculative);
        c.sized_ns = now_ns();
        self.metrics.record(Stage::Size, c.sized_ns.saturating_sub(decoded_ns));
        c.leader_fraction = d.f_buy;
        c.my_fraction = d.my_fraction;
        c.bankroll = bankroll;
        c.amount_in = d.lamports;
        if speculative {
            self.acted.insert(t.signature, now_ns());
        }
        let plan = if d.lamports == provisional { probe } else { self.planner.plan_native(&self.cfg.exec, Side::Buy, t.venue, &t.mint, &t.pool, &t.token_program, d.lamports) };
        self.route(c, plan);
    }

    fn on_sell(&mut self, t: TradeEvent, source: SourceKind, recv_ns: u64, decoded_ns: u64, speculative: bool) {
        // In-flight buys for this (leader, mint): remember the fraction sold.
        let f_now = if t.leader_token_pre > 0 { (t.token_amount as f64 / t.leader_token_pre as f64).min(1.0) } else { 1.0 };
        for c in self.copies.values_mut().filter(|c| c.side == Side::Buy && c.leader == t.leader && c.trade.mint == t.mint) {
            c.leader_sold_after = 1.0 - (1.0 - c.leader_sold_after) * (1.0 - f_now);
        }
        if let Err(r) = self.risk.check_sell() {
            return self.skip(&t, r.code(), format!("{r:?}"));
        }
        let my_tokens = self.book.tokens_for(&t.leader, &t.mint);
        let d = match sizing::size_sell(&self.cfg.sizing, &SellInput { leader_sold: t.token_amount, leader_tokens_before: t.leader_token_pre, leader_tokens_after: t.leader_token_post, my_tokens }) {
            Ok(d) => d,
            Err(r) => return self.skip(&t, &skip_code(r).to_uppercase(), format!("{r:?}")),
        };
        let mut c = self.new_copy(&t, source, recv_ns, decoded_ns, speculative);
        c.sized_ns = now_ns();
        self.metrics.record(Stage::Size, c.sized_ns.saturating_sub(decoded_ns));
        c.leader_fraction = d.f_sell;
        c.my_fraction = d.tokens as f64 / my_tokens.max(1) as f64;
        c.amount_in = d.tokens;
        c.full_exit = d.full_exit;
        if speculative {
            self.acted.insert(t.signature, now_ns());
        }
        let tp = self.book.lots_for(&t.leader, &t.mint).first().map(|l| l.token_program).unwrap_or(t.token_program);
        let cfg = self.sell_cfg(d.full_exit);
        let plan = self.planner.plan_native(&cfg, Side::Sell, t.venue, &t.mint, &t.pool, &tp, d.tokens);
        self.route(c, plan);
    }

    fn on_transfer_out(&mut self, e: TransferOutEvent, source: SourceKind, recv_ns: u64, decoded_ns: u64) {
        if self.cfg.sizing.transfer_out_policy == TransferOutPolicy::Ignore {
            return;
        }
        let lot = self.book.lots_for(&e.leader, &e.mint).first().map(|l| (l.venue, l.token_program, l.decimals));
        let Some((venue, tp, decimals)) = lot else { return };
        // Treat as a sell of the same fraction on the venue we bought on.
        let t = TradeEvent {
            leader: e.leader,
            mint: e.mint,
            side: Side::Sell,
            venue,
            sol_amount: 0,
            token_amount: e.amount,
            token_decimals: decimals,
            token_program: tp,
            leader_sol_pre: 0,
            leader_wsol_pre: 0,
            leader_token_pre: e.leader_token_pre,
            leader_token_post: e.leader_token_pre.saturating_sub(e.amount),
            pool: Pubkey::default(),
            quote_mint: pk::WSOL_MINT(),
            slot: e.slot,
            tx_index: None,
            signature: e.signature,
            executed: Some(true),
            precision: Precision::Exact,
            routed: false,
        };
        self.on_sell(t, source, recv_ns, decoded_ns, false);
    }

    fn sell_cfg(&self, full_exit: bool) -> mirror_common::config::ExecCfg {
        let mut c = self.cfg.exec.clone();
        if full_exit {
            c.slippage_sell_bps = c.emergency_sell_slippage_bps;
        }
        c
    }

    fn cu_limit_for(&self, v: Venue) -> u32 {
        match v {
            Venue::PumpCurve => self.cfg.exec.cu_limit_pump_curve,
            Venue::PumpSwap => self.cfg.exec.cu_limit_pumpswap,
            _ => self.cfg.exec.cu_limit_jupiter,
        }
    }

    fn network_cu_price(&self) -> Option<u64> {
        let v = self.state.chain.priority_fee_micro_lamports.load(std::sync::atomic::Ordering::Relaxed);
        (v > 0).then_some(v)
    }

    /// Native plan if available, else Jupiter (async), else shadow estimate.
    fn route(&mut self, c: Copy, plan: Result<ExecPlan, PlanError>) {
        match plan {
            Ok(p) => self.execute(c, p),
            Err(PlanError::Mayhem) => self.skip(&c.trade, "MAYHEM_COIN", "mayhem-mode coins are ignored".into()),
            Err(e) => {
                if self.cfg.exec.jupiter_fallback && self.planner.jupiter.is_some() {
                    let slippage = if c.side == Side::Buy {
                        self.cfg.exec.slippage_buy_bps
                    } else if c.full_exit {
                        self.cfg.exec.emergency_sell_slippage_bps
                    } else {
                        self.cfg.exec.slippage_sell_bps
                    };
                    let job = JupiterJob { side: c.side, venue: c.trade.venue, mint: c.trade.mint, amount: c.amount_in, slippage_bps: slippage };
                    let id = c.id;
                    self.copies.insert(id, c);
                    self.io.jupiter(id, job);
                } else if !self.live {
                    self.shadow_estimate(c, format!("{e:?}"));
                } else {
                    self.fail(&c, "NO_ROUTE", format!("{e:?}"));
                }
            }
        }
    }

    fn on_planned(&mut self, id: u64, result: Result<ExecPlan, PlanError>) {
        let Some(c) = self.copies.remove(&id) else { return };
        // Buys are never sent past the signal-age guard (planning took time).
        if c.side == Side::Buy {
            let age = now_ns().saturating_sub(c.recv_ns) / 1_000_000;
            if age > self.cfg.risk.max_signal_age_ms {
                return self.skip(&c.trade, "SIGNAL_TOO_OLD", format!("{age} ms after Jupiter planning"));
            }
        }
        match result {
            Ok(p) => self.execute(c, p),
            Err(e) if !self.live => self.shadow_estimate(c, format!("{e:?}")),
            Err(e) => self.fail(&c, "NO_ROUTE", format!("{e:?}")),
        }
    }

    fn execute(&mut self, mut c: Copy, p: ExecPlan) {
        let trade_lamports = if c.side == Side::Buy { p.amount_in } else { p.expected_out };
        let fee = fees::plan(&self.cfg.exec, trade_lamports, c.side == Side::Sell, p.cu_limit, self.network_cu_price(), self.cfg.sizing.max_fee_ratio);
        c.fee = Some(fee);
        if !self.live {
            c.plan = Some(p);
            return self.shadow_fill(c);
        }
        let Some(key) = self.key.clone() else { return self.fail(&c, "NO_KEY", "live without key".into()) };
        let Some(bh) = self.state.chain.fresh_blockhash(120) else { return self.fail(&c, "NO_BLOCKHASH", "no fresh blockhash from stream".into()) };
        let tip = fee.tier.map(|_| (*self.sender_tips.choose(&mut rand::rng()).unwrap(), fee.tip));
        let signed =
            match sign_tx(mirror_exec::assemble::TxParts { payer: key.keypair(), cu_limit: fee.cu_limit, cu_price: fee.cu_price, ixs: p.ixs.clone(), tip, alts: p.alts.clone(), blockhash: bh }) {
                Ok(s) => s,
                Err(e) => return self.fail(&c, "SIGN_FAILED", format!("{e:#}")),
            };
        c.signed_ns = now_ns();
        self.metrics.record(Stage::Sign, c.signed_ns.saturating_sub(c.sized_ns));
        let (_, bh_slot) = self.state.chain.blockhash().unwrap_or((bh, self.state.chain.slot()));
        self.tracker.track(Pending {
            copy_id: c.id,
            side: c.side,
            tx: signed.clone(),
            signal_recv_ns: c.recv_ns,
            first_sent_ns: c.signed_ns,
            last_sent_ns: c.signed_ns,
            blockhash_slot: bh_slot,
            helius_tier: fee.tier,
        });
        self.io.send(c.id, signed, fee.tier);
        let sent = now_ns();
        self.metrics.record(Stage::RecvToSend, sent.saturating_sub(c.recv_ns));
        c.sent.push(("dispatch".into(), sent));
        c.plan = Some(p);
        self.copies.insert(c.id, c);
    }

    fn on_sent(&mut self, id: u64, results: Vec<SendResult>) {
        if let Some(c) = self.copies.get_mut(&id) {
            for r in &results {
                c.sent.push((format!("{:?}", r.kind), r.sent_ns));
                self.metrics.inc(&format!("send_{:?}_{}", r.kind, if r.ok { "ok" } else { "err" }).to_lowercase());
            }
        }
    }

    // ------------------------------------------------------------------
    // fills

    fn shadow_fill(&mut self, c: Copy) {
        let p = c.plan.clone().unwrap();
        let fee = c.fee.unwrap();
        let f = shadow::fill(&p, &fee, false);
        c_finish(self, c, f.sol, f.tokens, fee.total, Some(self.state.chain.slot() + self.cfg.mode.shadow_landing_slots), None, true, false);
    }

    /// No route quoted (no Jupiter key, missing state): shadow-only estimate
    /// at the leader's own price, flagged in the detail.
    fn shadow_estimate(&mut self, c: Copy, why: String) {
        let price = c.trade.price_lamports_per_unit();
        if price <= 0.0 {
            return self.skip(&c.trade, "NO_ROUTE", why);
        }
        let fee = fees::plan(&self.cfg.exec, c.amount_in, c.side == Side::Sell, self.cu_limit_for(c.trade.venue), self.network_cu_price(), self.cfg.sizing.max_fee_ratio);
        let (sol, tokens) = match c.side {
            Side::Buy => (c.amount_in + fee.total, (c.amount_in as f64 / price) as u64),
            Side::Sell => (((c.amount_in as f64 * price) as u64).saturating_sub(fee.total), c.amount_in),
        };
        self.metrics.inc("shadow_estimated_fills");
        c_finish(self, c, sol, tokens, fee.total, Some(self.state.chain.slot() + self.cfg.mode.shadow_landing_slots), None, true, true);
    }

    fn on_outcome(&mut self, o: Outcome) {
        match o {
            Outcome::Landed { pending, tx } => {
                let Some(c) = self.copies.remove(&pending.copy_id) else { return };
                if self.risk.record_tx(true) {}
                let fee = c.fee.unwrap_or(FeePlan { tier: None, tip: 0, cu_price: 0, cu_limit: 0, total: 0 });
                let net_fee = tx.meta.as_ref().map(|m| m.fee).unwrap_or(0) + fee.tip;
                match decode_meta(&tx, &self.me, &self.progs, &self.tips) {
                    DecodeOutcome::Action(LeaderAction::Trade(mine)) => {
                        let sol = match c.side {
                            Side::Buy => mine.sol_amount + net_fee,
                            Side::Sell => mine.sol_amount.saturating_sub(net_fee),
                        };
                        c_finish(self, c, sol, mine.token_amount, net_fee, Some(tx.slot), Some(tx.signature), false, false);
                    }
                    other => {
                        self.io.publish(BusEvent::Alert {
                            level: AlertLevel::Warn,
                            title: "Fill decode failed".into(),
                            detail: format!("{} landed but could not be decoded: {other:?}", tx.signature),
                        });
                    }
                }
            }
            Outcome::Failed { pending, tx } => {
                if let Some(c) = self.copies.remove(&pending.copy_id) {
                    self.fail(&c, "TX_FAILED", format!("{} failed on-chain", tx.signature));
                }
            }
            Outcome::Expired { pending } => {
                if let Some(c) = self.copies.remove(&pending.copy_id) {
                    self.fail(&c, "EXPIRED", "blockhash expired before landing".into());
                }
            }
        }
    }

    fn fail(&mut self, c: &Copy, reason: &str, detail: String) {
        let tripped = self.risk.record_tx(false);
        self.metrics.inc(&format!("fail_{}", reason.to_lowercase()));
        self.io.publish(BusEvent::Failed {
            leader_name: c.leader_name.clone(),
            mint: c.trade.mint.to_string(),
            side: c.side,
            reason: format!("{reason}: {detail}"),
            leader_sig: c.trade.signature.to_string(),
        });
        self.latency(c, None, None, None, reason);
        if tripped {
            self.risk.state.buys_paused = true;
            self.io.publish(BusEvent::Alert {
                level: AlertLevel::Critical,
                title: "Circuit breaker".into(),
                detail: format!("{} consecutive failed txs: buys paused (exits continue)", self.cfg.risk.max_consecutive_failed_tx),
            });
        }
    }

    fn latency(&self, c: &Copy, landed: Option<u64>, our_price: Option<f64>, fee_total: Option<u64>, outcome: &str) {
        let leader_price = c.trade.price_lamports_per_unit();
        let rec = LatencyRecord {
            leader_sig: c.trade.signature.to_string(),
            leader_slot: c.trade.slot,
            leader_tx_idx: c.trade.tx_index,
            detect_source: c.source.as_str().into(),
            t_recv_ns: c.recv_ns,
            t_decoded_ns: c.decoded_ns,
            t_sized_ns: c.sized_ns,
            // Shadow: "signed" = decision complete (no signature is made).
            t_signed_ns: if c.signed_ns > 0 { c.signed_ns } else { c.sized_ns },
            t_sent_ns: c.sent.clone(),
            landed_slot: landed,
            landed_tx_idx: None,
            slot_delta: landed.map(|s| s as i64 - c.trade.slot as i64),
            leader_price,
            our_price,
            tracking_error_bps: our_price.filter(|_| leader_price > 0.0).map(|p| sizing::tracking_error_bps(c.side == Side::Buy, leader_price, p)),
            fees_total_lamports: fee_total.unwrap_or(0),
            fee_ratio: fee_total.map(|f| f as f64 / c.amount_in.max(1) as f64).unwrap_or(0.0),
            outcome: outcome.into(),
            side: Some(c.side),
            leader: c.leader.to_string(),
        };
        self.io.publish(BusEvent::Latency(rec));
    }

    fn on_orphan(&mut self, sig: &Signature) {
        let policy = self.cfg.mode.orphan_policy;
        let ids: Vec<u64> = self.copies.values().filter(|c| &c.trade.signature == sig && c.side == Side::Buy).map(|c| c.id).collect();
        for id in ids {
            if let Some(c) = self.copies.get_mut(&id) {
                c.orphaned = true;
            }
        }
        // Already-landed speculative buys from this signal:
        if policy == OrphanPolicy::SellImmediately {
            let lots = self.spec_lots.remove(sig).unwrap_or_default();
            for id in lots {
                self.sell_lot(&id, 1.0, "orphan".into());
            }
        }
        self.io.publish(BusEvent::Alert { level: AlertLevel::Warn, title: "Leader tx failed after speculative copy".into(), detail: format!("{sig}: orphan policy {policy:?}") });
    }

    // ------------------------------------------------------------------
    // manual sells (phone / panic)

    fn sell_lot(&mut self, lot_id: &str, fraction: f64, why: String) {
        let Some(l) = self.book.lot(lot_id).cloned() else { return };
        let tokens = ((l.tokens as f64) * fraction.clamp(0.0, 1.0)) as u64;
        if tokens == 0 {
            return;
        }
        let full = fraction >= 0.999;
        let pool = self.find_pool(&l.mint, l.venue);
        let t = TradeEvent {
            leader: l.leader,
            mint: l.mint,
            side: Side::Sell,
            venue: if pool.is_some() { Venue::PumpSwap } else { l.venue },
            sol_amount: 0,
            token_amount: tokens,
            token_decimals: l.decimals,
            token_program: l.token_program,
            leader_sol_pre: 0,
            leader_wsol_pre: 0,
            leader_token_pre: 0,
            leader_token_post: 0,
            pool: pool.unwrap_or_default(),
            quote_mint: pk::WSOL_MINT(),
            slot: self.state.chain.slot(),
            tx_index: None,
            signature: Signature::default(),
            executed: None,
            precision: Precision::Exact,
            routed: false,
        };
        let now = now_ns();
        let mut c = self.new_copy(&t, SourceKind::Replay, now, now, false);
        c.sized_ns = now;
        c.amount_in = tokens;
        c.full_exit = full;
        c.leader_fraction = fraction;
        c.my_fraction = fraction;
        c.lot_id = Some(lot_id.to_string());
        let cfg = self.sell_cfg(true);
        let curve_live = self.state.curve_for_mint(&self.progs, &l.mint).map(|c| !c.curve.complete).unwrap_or(false);
        let venue = if curve_live { Venue::PumpCurve } else { t.venue };
        let plan = self.planner.plan_native(&cfg, Side::Sell, venue, &t.mint, &t.pool, &t.token_program, tokens);
        tracing::info!(lot = lot_id, fraction, why = why.as_str(), "manual sell");
        self.route(c, plan);
    }

    fn find_pool(&self, mint: &Pubkey, venue: Venue) -> Option<Pubkey> {
        if venue != Venue::PumpSwap && venue != Venue::PumpCurve {
            return None;
        }
        self.state.pools.amm.iter().find(|e| e.pool.base_mint == *mint).map(|e| *e.key())
    }

    // ------------------------------------------------------------------
    // commands

    fn on_command(&mut self, env: CommandEnvelope) {
        let actor = env.actor.clone();
        let audit = |io: &I, action: &str, detail: String| io.db(DbWrite::Audit { actor: actor.clone(), action: action.into(), detail });
        match env.command {
            Command::PauseBuys => {
                self.risk.state.buys_paused = true;
                audit(&self.io, "pause_buys", String::new());
                self.alert(AlertLevel::Warn, "Buys paused", format!("by {actor}; exits keep mirroring"));
            }
            Command::ResumeBuys => {
                self.risk.resume();
                audit(&self.io, "resume", String::new());
                self.alert(AlertLevel::Info, "Buys resumed", format!("by {actor}"));
            }
            Command::PauseLeader { name } | Command::ResumeLeader { name } if !self.leaders.values().any(|l| l.name == name) => {
                self.alert(AlertLevel::Warn, "Unknown leader", name);
            }
            Command::PauseLeader { name } => {
                let pk = self.leaders.values().find(|l| l.name == name).unwrap().pubkey;
                self.risk.state.paused_leaders.insert(pk);
                audit(&self.io, "pause_leader", name.clone());
                self.alert(AlertLevel::Info, "Leader paused", name);
            }
            Command::ResumeLeader { name } => {
                let pk = self.leaders.values().find(|l| l.name == name).unwrap().pubkey;
                self.risk.state.paused_leaders.remove(&pk);
                audit(&self.io, "resume_leader", name.clone());
                self.alert(AlertLevel::Info, "Leader resumed", name);
            }
            Command::Set { key, value } => match self.cfg.set_key(&key, &value) {
                Ok(old) => {
                    self.risk.reload(self.cfg.risk.clone());
                    self.io.publish(BusEvent::ConfigChanged { key, old, new: value, actor: actor.clone() });
                }
                Err(e) => self.alert(AlertLevel::Warn, "Set rejected", format!("{key}: {e:#}")),
            },
            Command::Kill => {
                self.risk.kill();
                audit(&self.io, "kill", String::new());
                self.alert(AlertLevel::Critical, "KILL switch", format!("by {actor}: all new buys stopped; exits keep mirroring"));
            }
            Command::PanicSell => {
                self.risk.kill();
                audit(&self.io, "panic_sell", String::new());
                let ids: Vec<String> = self.book.lots().filter(|l| l.shadow != self.live).map(|l| l.id.clone()).collect();
                self.alert(AlertLevel::Critical, "PANIC SELL", format!("by {actor}: exiting {} lot(s), buys stopped", ids.len()));
                for id in ids {
                    self.sell_lot(&id, 1.0, "panic".into());
                }
            }
            Command::SellLot { lot_id, fraction } => {
                audit(&self.io, "sell_lot", format!("{lot_id} {fraction}"));
                self.sell_lot(&lot_id, fraction, "manual".into());
            }
            Command::SetMode { mode, confirmation } => match mode.as_str() {
                "shadow" => {
                    if self.live {
                        self.live = false;
                        audit(&self.io, "mode_shadow", String::new());
                        self.alert(AlertLevel::Critical, "Mode: SHADOW", format!("by {actor}"));
                    }
                }
                "live" => {
                    if self.key.is_none() {
                        self.alert(AlertLevel::Warn, "Live refused", "no trading key loaded at startup".into());
                    } else {
                        self.io.request_live(actor, confirmation.unwrap_or_default());
                    }
                }
                m => self.alert(AlertLevel::Warn, "Unknown mode", m.into()),
            },
            Command::SetNotifyLevel { .. } => {} // handled by the Telegram service
            Command::AddLeader { name, address, w_mult, copy } => {
                let pk = match Pubkey::from_str(address.trim()) {
                    Ok(p) => p,
                    Err(_) => return self.alert(AlertLevel::Warn, "Add wallet rejected", "not a valid address".into()),
                };
                if pk == self.me {
                    return self.alert(AlertLevel::Warn, "Add wallet rejected", "that is the bot's own wallet".into());
                }
                if name.trim().is_empty() || self.leaders.values().any(|l| l.name == name && l.pubkey != pk) {
                    return self.alert(AlertLevel::Warn, "Add wallet rejected", format!("name {name:?} empty or already used"));
                }
                let w = if w_mult.is_finite() { w_mult.clamp(0.0, 10.0) } else { 1.0 };
                self.leaders.insert(pk, Leader { name: name.clone(), pubkey: pk, w_mult: w, paused: !copy });
                if copy {
                    self.risk.state.paused_leaders.remove(&pk);
                } else {
                    self.risk.state.paused_leaders.insert(pk);
                }
                self.state.add_leader(pk);
                self.io.track_leader(pk, true);
                audit(&self.io, "add_leader", format!("{name} {pk} w_mult={w} copy={copy}"));
                self.alert(AlertLevel::Info, if copy { "Wallet added (copying)" } else { "Wallet added (track only)" }, format!("{name} {}", mirror_common::types::short(&pk)));
            }
            Command::RemoveLeader { name } => {
                let Some(pk) = self.leaders.values().find(|l| l.name == name).map(|l| l.pubkey) else {
                    return self.alert(AlertLevel::Warn, "Unknown leader", name);
                };
                // Open lots stay in the book; their exits can still be sold manually.
                self.leaders.remove(&pk);
                self.risk.state.paused_leaders.remove(&pk);
                self.state.remove_leader(&pk);
                self.io.track_leader(pk, false);
                audit(&self.io, "remove_leader", format!("{name} {pk}"));
                let open = self.book.lots().filter(|l| l.leader == pk).count();
                self.alert(AlertLevel::Info, "Wallet removed", format!("{name}: {open} open lot(s) remain (sell manually)"));
            }
        }
    }

    fn on_live_decision(&mut self, allowed: bool, actor: String, reason: String) {
        if allowed && self.key.is_some() && self.cfg.mode.run_mode == RunMode::Live {
            self.live = true;
            self.alert(AlertLevel::Critical, "Mode: LIVE", format!("by {actor}"));
        } else {
            let why = if self.cfg.mode.run_mode != RunMode::Live { "config run_mode is shadow".to_string() } else { reason };
            self.alert(AlertLevel::Warn, "Live refused", why);
        }
    }

    fn alert(&self, level: AlertLevel, title: &str, detail: String) {
        self.io.publish(BusEvent::Alert { level, title: title.into(), detail });
    }

    // ------------------------------------------------------------------
    // periodic

    fn on_tick(&mut self, now: u64) {
        for p in self.tracker.due_resends(now, self.cfg.exec.resend_interval_ms, self.cfg.risk.max_signal_age_ms) {
            self.io.send(p.copy_id, p.tx, p.helius_tier);
        }
        // Planned copies that never came back (Jupiter timeout etc.).
        let stale: Vec<u64> = self.copies.values().filter(|c| c.plan.is_none() && now.saturating_sub(c.recv_ns) > 30_000_000_000).map(|c| c.id).collect();
        for id in stale {
            if let Some(c) = self.copies.remove(&id) {
                self.fail(&c, "TIMEOUT", "planning did not complete".into());
            }
        }
        let ttl = self.cfg.hot_path.racer_ttl_secs * 1_000_000_000;
        self.acted.retain(|_, t| now.saturating_sub(*t) < ttl);
        let acted = &self.acted;
        self.spec_lots.retain(|s, _| acted.contains_key(s));
        if self.live && now.saturating_sub(self.last_reconcile_ns) > 30_000_000_000 {
            self.last_reconcile_ns = now;
            self.reconcile();
        }
        if now.saturating_sub(self.last_status_ns) > 2_000_000_000 {
            self.last_status_ns = now;
            self.publish_status(now);
        }
    }

    pub fn reconcile(&mut self) {
        let balances = self.state.me.read().tokens.clone();
        let notes = self.book.reconcile(&balances, wall_ms(), false);
        if !notes.is_empty() {
            self.alert(AlertLevel::Critical, "Reconciliation drift", notes.join("; "));
        }
    }

    pub fn mark_price(&self, mint: &Pubkey) -> Option<f64> {
        if let Some(c) = self.state.curve_for_mint(&self.progs, mint) {
            if !c.curve.complete && c.curve.virtual_token_reserves > 0 {
                return Some(c.curve.virtual_quote_reserves as f64 / c.curve.virtual_token_reserves as f64);
            }
        }
        let pool = self.state.pools.amm.iter().find(|e| e.pool.base_mint == *mint && e.base_reserve.is_some())?;
        let r = pool.reserves()?;
        if r.base == 0 {
            return None;
        }
        Some(r.quote_account as f64 / r.base as f64)
    }

    pub fn orphaned_positions(&self) -> u64 {
        self.book.lots().filter(|l| self.state.leader(&l.leader).map(|w| w.token(&l.mint) == 0 && w.slot > 0).unwrap_or(false)).count() as u64
    }

    fn publish_status(&mut self, now: u64) {
        let views = self.book.views(&|m| self.mark_price(m));
        let unreal: f64 = views.iter().filter_map(|v| v.unrealized_sol).sum();
        let w = self.wallet();
        let racer = &self.racer;
        let sources = self.health.snapshot(self.cfg.feeds.max_source_slot_lag, &|k| (racer.wins.get(&k).copied().unwrap_or(0), racer.arrivals.get(&k).copied().unwrap_or(0)));
        let leaders = self
            .leaders
            .values()
            .map(|l| LeaderStatus {
                name: l.name.clone(),
                address: l.pubkey.to_string(),
                w_mult: l.w_mult,
                paused: self.risk.state.paused_leaders.contains(&l.pubkey),
                copies: self.per_leader_copies.get(&l.pubkey).copied().unwrap_or(0),
                our_pnl_sol: self.book.lots().filter(|x| x.leader == l.pubkey).map(|x| x.realized as f64 / 1e9).sum(),
                ..Default::default()
            })
            .collect();
        let orphans = self.orphaned_positions();
        self.metrics.set_gauge("orphaned_positions", orphans);
        self.metrics.set_gauge("open_positions", self.book.open_count() as u64);
        self.io.db(DbWrite::Kv { key: "orphaned_positions".into(), value: orphans.to_string() });
        self.io.db(DbWrite::Kv { key: "book".into(), value: self.book.to_json() });
        self.io.publish(BusEvent::Status(StatusSnapshot {
            run_mode: if self.live { "live".into() } else { "shadow".into() },
            signal_mode: format!("{:?}", self.cfg.mode.signal_mode),
            buys_paused: self.risk.state.buys_paused,
            killed: self.risk.state.killed,
            wallet: self.me.to_string(),
            free_sol: lamports_to_sol(w.sol),
            bankroll_sol: lamports_to_sol(sizing::bankroll(&self.cfg.sizing, &w)),
            open_positions: self.book.open_count(),
            realized_today_sol: self.book.realized_on(wall_ms()) as f64 / 1e9,
            unrealized_sol: unreal,
            leaders,
            sources,
            paused_venues: self.risk.state.paused_venues.iter().map(|v| v.as_str().to_string()).collect(),
            slot: self.state.chain.slot(),
            uptime_secs: now.saturating_sub(self.started_ns) / 1_000_000_000,
        }));
        self.io.publish(BusEvent::Positions { positions: views });
    }

    pub fn leaders(&self) -> Vec<Leader> {
        self.leaders.values().cloned().collect()
    }

    pub fn copies_in_flight(&self) -> usize {
        self.copies.len()
    }
}

/// Book the fill (live or shadow), publish the card and latency record.
#[allow(clippy::too_many_arguments)]
fn c_finish<I: Io>(e: &mut Engine<I>, c: Copy, sol: u64, tokens: u64, fee_total: u64, my_slot: Option<u64>, my_sig: Option<Signature>, shadow: bool, estimated: bool) {
    let ts = wall_ms();
    let leader_price = c.trade.price_lamports_per_unit();
    *e.per_leader_copies.entry(c.leader).or_default() += 1;
    let (our_price, pnl, hold, leader_pnl_pct, my_tokens) = match c.side {
        Side::Buy => {
            if tokens == 0 {
                return e.fail(&c, "ZERO_FILL", "fill returned no tokens".into());
            }
            let venue = c.plan.as_ref().map(|p| p.venue).unwrap_or(c.trade.venue);
            let lot_id = e.book.buy(
                BuyFill {
                    leader: c.leader,
                    leader_name: c.leader_name.clone(),
                    mint: c.trade.mint,
                    venue,
                    token_program: c.trade.token_program,
                    decimals: c.trade.token_decimals,
                    tokens,
                    cost: sol,
                    ts_ms: ts,
                    shadow,
                    leader_price,
                },
                e.cfg.sizing.lot_mode,
            );
            if c.speculative {
                e.spec_lots.entry(c.trade.signature).or_default().push(lot_id);
            }
            if shadow {
                e.shadow_free -= sol as i64;
            }
            (Some(sol as f64 / tokens as f64), None, None, None, tokens)
        }
        Side::Sell => {
            let r = match &c.lot_id {
                Some(id) => e.book.sell_lot(id, tokens, sol, ts),
                None => e.book.sell(&c.leader, &c.trade.mint, tokens, sol, ts),
            };
            if shadow {
                e.shadow_free += sol as i64;
            }
            let cost = r.cost_released.max(1) as f64;
            let lp = if r.leader_entry_price > 0.0 && leader_price > 0.0 { Some((leader_price / r.leader_entry_price - 1.0) * 100.0) } else { None };
            (Some(sol as f64 / tokens.max(1) as f64), Some((r.pnl, r.pnl as f64 / cost * 100.0)), Some(r.hold_secs), lp, r.tokens_sold)
        }
    };
    let entry_delta = our_price.filter(|_| leader_price > 0.0).map(|p| (p / leader_price - 1.0) * 100.0);
    let slot_delta = my_slot.map(|s| s as i64 - c.trade.slot as i64);
    if let Some(d) = slot_delta {
        e.metrics.record(Stage::SlotDelta, d.max(0) as u64 + 1);
    }
    let detect_to_send = if c.signed_ns > 0 { c.sent.first().map(|(_, t)| t.saturating_sub(c.recv_ns) / 1000) } else { Some(c.sized_ns.saturating_sub(c.recv_ns) / 1000) };
    let report = FillReport {
        shadow,
        side: c.side,
        leader_name: c.leader_name.clone(),
        leader: c.leader.to_string(),
        mint: c.trade.mint.to_string(),
        venue: c.plan.as_ref().map(|p| p.venue).unwrap_or(c.trade.venue),
        routed: c.plan.as_ref().map(|p| p.route == RouteKind::Jupiter).unwrap_or(false) || estimated,
        leader_sol: lamports_to_sol(c.trade.sol_amount),
        leader_fraction: c.leader_fraction,
        my_sol: lamports_to_sol(sol),
        my_tokens,
        token_decimals: c.trade.token_decimals,
        my_fraction: c.my_fraction,
        bankroll_sol: lamports_to_sol(c.bankroll),
        leader_slot: c.trade.slot,
        my_slot,
        slot_delta,
        detect_to_send_us: detect_to_send,
        source: c.source,
        entry_delta_pct: entry_delta,
        fees_sol: lamports_to_sol(fee_total),
        fee_ratio: fee_total as f64 / sol.max(1) as f64,
        leader_sig: c.trade.signature.to_string(),
        my_sig: my_sig.map(|s| s.to_string()),
        pnl_sol: pnl.map(|p| p.0 as f64 / 1e9),
        pnl_pct: pnl.map(|p| p.1),
        leader_pnl_pct,
        hold_secs: hold,
        full_exit: c.full_exit,
    };
    e.io.publish(BusEvent::Filled(report));
    e.latency(
        &c,
        my_slot,
        our_price,
        Some(fee_total),
        if shadow {
            if estimated {
                "shadow_estimated"
            } else {
                "shadow"
            }
        } else {
            "landed"
        },
    );
    // The leader sold (part of) this position while our buy was in flight.
    if c.side == Side::Buy && (c.leader_sold_after > 0.0 || (c.orphaned && e.cfg.mode.orphan_policy == OrphanPolicy::SellImmediately)) {
        let frac = if c.orphaned { 1.0 } else { c.leader_sold_after };
        let full = frac >= e.cfg.sizing.full_exit_threshold;
        let ids: Vec<String> = e.book.lots_for(&c.leader, &c.trade.mint).iter().map(|l| l.id.clone()).collect();
        for id in ids {
            e.sell_lot(&id, if full { 1.0 } else { frac }, "leader sold while buy in flight".into());
        }
    }
}

fn j<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}
