//! Risk gate (spec §5.6). Buys pass through every check; sells only check
//! that the system is not hard-stopped by the operator ("exits always win":
//! pause/kill/daily-loss/failure limits stop buys, never exits).
use mirror_common::config::RiskCfg;
use mirror_common::types::Venue;
use mirror_common::{sol_to_lamports, Pubkey};
use mirror_positions::Book;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reject {
    Killed,
    BuysPaused,
    LeaderPaused,
    VenueNotAllowed(Venue),
    VenuePaused(Venue),
    MintBlocked,
    SignalTooOld { age_ms: u64 },
    MaxOpenPositions,
    LeaderCap,
    MintCap,
    DailyLossLimit,
    FailureLimit,
}

impl Reject {
    pub fn code(&self) -> &'static str {
        match self {
            Reject::Killed => "killed",
            Reject::BuysPaused => "buys_paused",
            Reject::LeaderPaused => "leader_paused",
            Reject::VenueNotAllowed(_) => "venue_not_allowed",
            Reject::VenuePaused(_) => "venue_paused",
            Reject::MintBlocked => "mint_blocked",
            Reject::SignalTooOld { .. } => "signal_too_old",
            Reject::MaxOpenPositions => "max_open_positions",
            Reject::LeaderCap => "leader_cap",
            Reject::MintCap => "mint_cap",
            Reject::DailyLossLimit => "daily_loss_limit",
            Reject::FailureLimit => "failure_limit",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RiskState {
    pub killed: bool,
    pub buys_paused: bool,
    pub paused_leaders: HashSet<Pubkey>,
    /// Venues paused by the version guard or failed builder self-test. Their
    /// trades are routed through Jupiter if enabled, else skipped (buys) /
    /// still attempted via Jupiter (sells).
    pub paused_venues: HashSet<Venue>,
    pub consecutive_failures: u32,
}

#[derive(Debug, Clone)]
pub struct RiskGate {
    pub cfg: RiskCfg,
    pub state: RiskState,
    allowed: HashSet<Venue>,
    blocked: HashSet<Pubkey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuyCtx<'a> {
    pub leader: &'a Pubkey,
    pub mint: &'a Pubkey,
    pub venue: Venue,
    pub signal_age_ms: u64,
    pub now_ms: i64,
    /// True if we will execute via Jupiter (native builder paused/absent).
    pub via_fallback: bool,
}

impl RiskGate {
    pub fn new(cfg: RiskCfg) -> Self {
        let mut g = RiskGate { cfg: cfg.clone(), state: RiskState::default(), allowed: HashSet::new(), blocked: HashSet::new() };
        g.reload(cfg);
        g
    }

    /// Apply a new config (hot reload); runtime state is kept.
    pub fn reload(&mut self, cfg: RiskCfg) {
        self.allowed = cfg.venue_allowlist.iter().filter_map(|v| Venue::parse(v)).collect();
        self.blocked = cfg.mint_blocklist.iter().filter_map(|m| m.parse().ok()).collect();
        self.cfg = cfg;
    }

    /// Ok(cap_room_lamports) or the first reason to skip.
    pub fn check_buy(&self, c: &BuyCtx, book: &Book) -> Result<u64, Reject> {
        let s = &self.state;
        if s.killed {
            return Err(Reject::Killed);
        }
        if s.buys_paused {
            return Err(Reject::BuysPaused);
        }
        if s.paused_leaders.contains(c.leader) {
            return Err(Reject::LeaderPaused);
        }
        if !self.allowed.contains(&c.venue) {
            return Err(Reject::VenueNotAllowed(c.venue));
        }
        if s.paused_venues.contains(&c.venue) && !c.via_fallback {
            return Err(Reject::VenuePaused(c.venue));
        }
        if self.blocked.contains(c.mint) {
            return Err(Reject::MintBlocked);
        }
        if c.signal_age_ms > self.cfg.max_signal_age_ms {
            return Err(Reject::SignalTooOld { age_ms: c.signal_age_ms });
        }
        if s.consecutive_failures >= self.cfg.max_consecutive_failed_tx {
            return Err(Reject::FailureLimit);
        }
        if book.realized_on(c.now_ms) <= -(sol_to_lamports(self.cfg.daily_loss_limit_sol) as i64) {
            return Err(Reject::DailyLossLimit);
        }
        // Adding to an existing position of this leader+mint does not open a new one.
        let adds = book.lots().any(|l| l.leader == *c.leader && l.mint == *c.mint);
        if !adds && book.open_count() >= self.cfg.max_open_positions {
            return Err(Reject::MaxOpenPositions);
        }
        let leader_room = sol_to_lamports(self.cfg.per_leader_cap_sol).saturating_sub(book.exposure_leader(c.leader));
        if leader_room == 0 {
            return Err(Reject::LeaderCap);
        }
        let mint_room = sol_to_lamports(self.cfg.per_mint_cap_sol).saturating_sub(book.exposure_mint(c.mint));
        if mint_room == 0 {
            return Err(Reject::MintCap);
        }
        Ok(leader_room.min(mint_room))
    }

    /// Sells are only stopped by... nothing: exits always win. The method
    /// exists so the call site is explicit and auditable.
    pub fn check_sell(&self) -> Result<(), Reject> {
        if self.cfg.exits_always_win {
            Ok(())
        } else if self.state.killed {
            Err(Reject::Killed)
        } else {
            Ok(())
        }
    }

    /// Record a confirmed or failed tx. Returns true when this failure
    /// tripped the consecutive-failure limit (caller alerts).
    pub fn record_tx(&mut self, success: bool) -> bool {
        if success {
            self.state.consecutive_failures = 0;
            false
        } else {
            self.state.consecutive_failures += 1;
            self.state.consecutive_failures == self.cfg.max_consecutive_failed_tx
        }
    }

    pub fn kill(&mut self) {
        self.state.killed = true;
    }
    /// Resuming clears kill, pause and the failure counter.
    pub fn resume(&mut self) {
        self.state.killed = false;
        self.state.buys_paused = false;
        self.state.consecutive_failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_common::config::LotMode;
    use mirror_positions::BuyFill;

    fn ctx<'a>(l: &'a Pubkey, m: &'a Pubkey) -> BuyCtx<'a> {
        BuyCtx { leader: l, mint: m, venue: Venue::PumpCurve, signal_age_ms: 100, now_ms: 0, via_fallback: false }
    }
    fn fill(l: Pubkey, m: Pubkey, cost: u64) -> BuyFill {
        BuyFill { leader: l, leader_name: "x".into(), mint: m, venue: Venue::PumpCurve, token_program: Pubkey::default(), decimals: 6, tokens: 1000, cost, ts_ms: 0, shadow: true, leader_price: 1.0 }
    }

    #[test]
    fn caps_and_switches() {
        let (l, m) = (Pubkey::new_unique(), Pubkey::new_unique());
        let mut g = RiskGate::new(RiskCfg::default());
        let mut book = Book::new();
        assert_eq!(g.check_buy(&ctx(&l, &m), &book), Ok(500_000_000));
        book.buy(fill(l, m, 400_000_000), LotMode::Separate);
        assert_eq!(g.check_buy(&ctx(&l, &m), &book), Ok(100_000_000));
        book.buy(fill(l, m, 100_000_000), LotMode::Separate);
        assert_eq!(g.check_buy(&ctx(&l, &m), &book), Err(Reject::MintCap));
        let m2 = Pubkey::new_unique();
        assert_eq!(g.check_buy(&ctx(&l, &m2), &book), Ok(500_000_000));
        let mut old = ctx(&l, &m2);
        old.signal_age_ms = 5_000;
        assert_eq!(g.check_buy(&old, &book), Err(Reject::SignalTooOld { age_ms: 5_000 }));
        for _ in 0..4 {
            assert!(!g.record_tx(false));
        }
        assert!(g.record_tx(false));
        assert_eq!(g.check_buy(&ctx(&l, &m2), &book), Err(Reject::FailureLimit));
        g.kill();
        assert_eq!(g.check_buy(&ctx(&l, &m2), &book), Err(Reject::Killed));
        assert_eq!(g.check_sell(), Ok(()));
        g.resume();
        assert!(g.check_buy(&ctx(&l, &m2), &book).is_ok());
    }

    #[test]
    fn daily_loss_and_venue() {
        let (l, m) = (Pubkey::new_unique(), Pubkey::new_unique());
        let mut g = RiskGate::new(RiskCfg::default());
        let mut book = Book::new();
        book.buy(fill(l, m, 600_000_000), LotMode::Separate);
        book.sell(&l, &m, 1000, 0, 0);
        assert_eq!(g.check_buy(&ctx(&l, &m), &book), Err(Reject::DailyLossLimit));
        let book = Book::new();
        g.state.paused_venues.insert(Venue::PumpCurve);
        assert_eq!(g.check_buy(&ctx(&l, &m), &book), Err(Reject::VenuePaused(Venue::PumpCurve)));
        let mut c = ctx(&l, &m);
        c.via_fallback = true;
        assert!(g.check_buy(&c, &book).is_ok());
        let mut cfg = RiskCfg::default();
        cfg.venue_allowlist = vec!["pumpswap".into()];
        g.reload(cfg);
        assert_eq!(g.check_buy(&c, &book), Err(Reject::VenueNotAllowed(Venue::PumpCurve)));
    }
}
