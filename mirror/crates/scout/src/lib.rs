//! Wallet Scout: grade candidate leaders from their recorded trades.
//!
//! Data source: the `leader_trades` table, filled by the bot for every
//! wallet it tracks. Add candidates as **track only** on the Connectors
//! page, let them run, then score them. Nothing here calls the network.
//!
//! Followability (the key metric): replay each round trip as if we entered
//! and exited `k` slots late. A position the leader held for less than the
//! delay is uncatchable (we would buy after they sold: counted as a fee-only
//! loss). Otherwise our return = leader return − 2·k·`late_penalty_bps`
//! (worse entry and worse exit) − fees at OUR trade size. The per-slot
//! penalty is an assumption: calibrate it from the median tracking error in
//! your own shadow copies (`Params::from_tracking`).
//!
//! Not implemented (need data the bot does not record): insider/dev-wallet
//! detection, wash-trading links, the SOL funding graph / wallet-hop tracker.
use mirror_common::types::Side;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};

#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    pub wallet: String,
    pub mint: String,
    pub side: Side,
    pub sol: u64,
    pub tokens: u64,
    pub sol_pre: u64,
    pub slot: u64,
    pub ts_ms: i64,
    pub venue: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub address: String,
    pub label: String,
}

/// Parse a CSV/paste export (GMGN, Kolscan, Cielo, Birdeye, ...): the first
/// field that is a valid Solana address is the wallet; the first other
/// non-numeric field (if any) is the label. Header lines are skipped.
pub fn parse_candidates(text: &str) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = vec![];
    for line in text.lines() {
        let fields: Vec<&str> = line.split([',', '\t', ';']).map(|f| f.trim().trim_matches('"')).collect();
        let Some(addr) = fields.iter().find(|f| mirror_common::ids::parse_pk(f).is_ok()) else { continue };
        if out.iter().any(|c| c.address == *addr) {
            continue;
        }
        let label = fields.iter().find(|f| !f.is_empty() && *f != addr && f.parse::<f64>().is_err()).map(|s| s.to_string()).unwrap_or_default();
        out.push(Candidate { address: addr.to_string(), label });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Params {
    pub bankroll_lamports: u64,
    pub max_trade_lamports: u64,
    /// Fixed cost per leg at our size (network + priority + tip), lamports.
    pub fee_per_leg: u64,
    pub slot_ms: u64,
    /// Price penalty per slot of delay, per leg (assumption; calibrate).
    pub late_penalty_bps: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params { bankroll_lamports: 2_000_000_000, max_trade_lamports: 250_000_000, fee_per_leg: 1_100_000, slot_ms: 400, late_penalty_bps: 150.0 }
    }
}

impl Params {
    /// Calibrate the per-slot penalty from observed copies: median tracking
    /// error (bps) divided by median slot delay (≥ 1).
    pub fn from_tracking(mut self, median_tracking_bps: f64, median_slot_delta: f64) -> Self {
        if median_tracking_bps.is_finite() && median_tracking_bps > 0.0 {
            self.late_penalty_bps = median_tracking_bps / median_slot_delta.max(1.0);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoundTrip {
    pub mint: String,
    pub cost: u64,
    pub proceeds: u64,
    pub hold_ms: i64,
    pub hold_slots: u64,
    /// Fraction of the leader's SOL balance spent on the entry.
    pub entry_fraction: f64,
}

/// FIFO-match buys and sells per mint into round trips (partial sells
/// close the matching share of cost).
pub fn round_trips(trades: &[Trade]) -> Vec<RoundTrip> {
    let mut t: Vec<&Trade> = trades.iter().collect();
    t.sort_by_key(|x| (x.slot, x.ts_ms));
    // per mint: queue of (tokens, cost, slot, ts, fraction)
    let mut open: HashMap<&str, VecDeque<(u64, u64, u64, i64, f64)>> = HashMap::new();
    let mut out = vec![];
    for x in t {
        match x.side {
            Side::Buy => {
                if x.tokens > 0 {
                    let f = if x.sol_pre > 0 { x.sol as f64 / x.sol_pre as f64 } else { 0.0 };
                    open.entry(&x.mint).or_default().push_back((x.tokens, x.sol, x.slot, x.ts_ms, f.min(1.0)));
                }
            }
            Side::Sell => {
                let Some(q) = open.get_mut(x.mint.as_str()) else { continue };
                let mut left = x.tokens;
                let total = x.tokens.max(1);
                while left > 0 {
                    let Some(front) = q.front_mut() else { break };
                    let take = left.min(front.0);
                    let cost = (front.1 as u128 * take as u128 / front.0.max(1) as u128) as u64;
                    let proceeds = (x.sol as u128 * take as u128 / total as u128) as u64;
                    out.push(RoundTrip { mint: x.mint.clone(), cost, proceeds, hold_ms: x.ts_ms - front.3, hold_slots: x.slot.saturating_sub(front.2), entry_fraction: front.4 });
                    front.0 -= take;
                    front.1 -= cost;
                    left -= take;
                    if front.0 == 0 {
                        q.pop_front();
                    }
                }
            }
        }
    }
    out
}

/// Our PnL (lamports) replaying `rts` `k` slots late at our bankroll.
pub fn followability(rts: &[RoundTrip], p: &Params, k: u64) -> i64 {
    rts.iter()
        .map(|r| {
            let size = ((r.entry_fraction * p.bankroll_lamports as f64) as u64).min(p.max_trade_lamports).max(1);
            let fees = 2 * p.fee_per_leg as i64;
            if r.hold_slots <= k {
                return -fees; // uncatchable: they were out before we were in
            }
            let leader_ret = r.proceeds as f64 / r.cost.max(1) as f64 - 1.0;
            let ours = leader_ret - 2.0 * k as f64 * p.late_penalty_bps / 10_000.0;
            (size as f64 * ours) as i64 - fees
        })
        .sum()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub wallet: String,
    pub label: String,
    pub window_days: u32,
    pub trades: usize,
    pub round_trips: usize,
    pub realized_pnl_sol: f64,
    pub win_rate: f64,
    pub median_hold_s: f64,
    pub trades_per_day: f64,
    pub median_buy_sol: f64,
    pub venues: usize,
    /// Share of total profit from the 3 best round trips (concentration).
    pub top3_share: f64,
    pub follow_pnl_0_sol: f64,
    pub follow_pnl_1_sol: f64,
    pub follow_pnl_2_sol: f64,
    pub copyable: bool,
    pub flags: Vec<String>,
    pub suggested_w_mult: f64,
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

pub fn score(wallet: &str, label: &str, trades: &[Trade], p: &Params, window_days: u32, now_ms: i64) -> Report {
    let from = now_ms - window_days as i64 * 86_400_000;
    let t: Vec<Trade> = trades.iter().filter(|x| x.wallet == wallet && x.ts_ms >= from).cloned().collect();
    let rts = round_trips(&t);
    let pnls: Vec<i64> = rts.iter().map(|r| r.proceeds as i64 - r.cost as i64).collect();
    let realized: i64 = pnls.iter().sum();
    let wins = pnls.iter().filter(|x| **x > 0).count();
    let mut profits: Vec<i64> = pnls.iter().copied().filter(|x| *x > 0).collect();
    profits.sort_unstable_by(|a, b| b.cmp(a));
    let total_profit: i64 = profits.iter().sum();
    let top3: i64 = profits.iter().take(3).sum();
    let span_days = match (t.iter().map(|x| x.ts_ms).min(), t.iter().map(|x| x.ts_ms).max()) {
        (Some(a), Some(b)) => ((b - a) as f64 / 86_400_000.0).max(1.0),
        _ => 1.0,
    };
    let mut venues: Vec<&str> = t.iter().map(|x| x.venue.as_str()).collect();
    venues.sort();
    venues.dedup();

    let mut flags = vec![];
    // Bot / bundler: dozens of trades in a minute.
    let mut ts: Vec<i64> = t.iter().map(|x| x.ts_ms).collect();
    ts.sort_unstable();
    let max_per_min = (0..ts.len()).map(|i| ts[i..].iter().take_while(|x| **x - ts[i] < 60_000).count()).max().unwrap_or(0);
    if max_per_min >= 20 {
        flags.push(format!("bot-like: {max_per_min} trades within one minute"));
    }
    // Same-slot buy and sell of one mint.
    let mut by_slot: BTreeMap<(&str, u64), (bool, bool)> = BTreeMap::new();
    for x in &t {
        let e = by_slot.entry((x.mint.as_str(), x.slot)).or_default();
        if x.side == Side::Buy {
            e.0 = true
        } else {
            e.1 = true
        }
    }
    let same_slot = by_slot.values().filter(|(b, s)| *b && *s).count();
    if same_slot > 0 {
        flags.push(format!("same-slot buy+sell in {same_slot} case(s)"));
    }
    // Copier-bait: most exits within seconds of entry.
    let quick = rts.iter().filter(|r| r.hold_ms < 5_000).count();
    if rts.len() >= 5 && quick * 2 >= rts.len() {
        flags.push(format!("possible copier-bait: {quick}/{} exits within 5 s", rts.len()));
    }
    if total_profit > 0 && profits.len() >= 4 && top3 as f64 / total_profit as f64 > 0.8 {
        flags.push("PnL concentrated in 3 trades (luck risk)".into());
    }

    let f0 = followability(&rts, p, 0);
    let f1 = followability(&rts, p, 1);
    let f2 = followability(&rts, p, 2);
    let copyable = rts.len() >= 5 && f1 > 0 && !flags.iter().any(|f| f.starts_with("bot-like") || f.starts_with("possible copier-bait"));
    let ratio = if f0 > 0 { f1 as f64 / f0 as f64 } else { 0.0 };
    let suggested_w_mult = if !copyable {
        0.0
    } else if ratio >= 0.7 {
        1.0
    } else if ratio >= 0.3 {
        0.5
    } else {
        0.25
    };
    Report {
        wallet: wallet.into(),
        label: label.into(),
        window_days,
        trades: t.len(),
        round_trips: rts.len(),
        realized_pnl_sol: realized as f64 / 1e9,
        win_rate: if rts.is_empty() { 0.0 } else { wins as f64 / rts.len() as f64 },
        median_hold_s: median(rts.iter().map(|r| r.hold_ms as f64 / 1000.0).collect()),
        trades_per_day: t.len() as f64 / span_days,
        median_buy_sol: median(t.iter().filter(|x| x.side == Side::Buy).map(|x| x.sol as f64 / 1e9).collect()),
        venues: venues.len(),
        top3_share: if total_profit > 0 { top3 as f64 / total_profit as f64 } else { 0.0 },
        follow_pnl_0_sol: f0 as f64 / 1e9,
        follow_pnl_1_sol: f1 as f64 / 1e9,
        follow_pnl_2_sol: f2 as f64 / 1e9,
        copyable,
        flags,
        suggested_w_mult,
    }
}

/// Ranked plain-text report plus `leaders.toml` entries for copyable wallets.
pub fn render(reports: &[Report]) -> String {
    let mut r: Vec<&Report> = reports.iter().collect();
    r.sort_by(|a, b| b.follow_pnl_1_sol.partial_cmp(&a.follow_pnl_1_sol).unwrap());
    let mut s = String::from("WALLET SCOUT (followability = our PnL entering 1/2 slots late at our bankroll; estimates)\n");
    for x in &r {
        s.push_str(&format!(
            "\n{} {} [{}d]\n  trades {} | round trips {} | realized {:+.3} SOL | win {:.0}% | hold {:.0}s | {:.1}/day | median buy {:.3} SOL | venues {} | top3 {:.0}%\n  follow: 0 slots {:+.3} | 1 slot {:+.3} | 2 slots {:+.3} SOL → {}\n",
            x.label, x.wallet, x.window_days, x.trades, x.round_trips, x.realized_pnl_sol, x.win_rate * 100.0, x.median_hold_s, x.trades_per_day, x.median_buy_sol, x.venues, x.top3_share * 100.0,
            x.follow_pnl_0_sol, x.follow_pnl_1_sol, x.follow_pnl_2_sol, if x.copyable { format!("COPYABLE (w_mult {})", x.suggested_w_mult) } else { "not copyable".into() }
        ));
        for f in &x.flags {
            s.push_str(&format!("  ⚑ {f}\n"));
        }
    }
    s.push_str("\n# leaders.toml suggestions\n");
    for x in r.iter().filter(|x| x.copyable) {
        let name = if x.label.is_empty() { x.wallet[..6].to_string() } else { x.label.replace('"', "") };
        s.push_str(&format!(
            "[[leader]]\nname = \"{name}\"\naddress = \"{}\"\nw_mult = {}\npaused = false\nnotes = \"scout {}d: follow+1 {:+.3} SOL\"\n\n",
            x.wallet, x.suggested_w_mult, x.window_days, x.follow_pnl_1_sol
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    const W: &str = "11111111111111111111111111111112";
    fn tr(side: Side, mint: &str, sol: u64, tokens: u64, slot: u64, ts: i64) -> Trade {
        Trade { wallet: W.into(), mint: mint.into(), side, sol, tokens, sol_pre: 10_000_000_000, slot, ts_ms: ts, venue: "pump_curve".into() }
    }

    #[test]
    fn csv_import() {
        let c = parse_candidates("wallet,name,pnl\n\"11111111111111111111111111111112\",Alpha,12.5\nnot-a-key,x\n11111111111111111111111111111112,dup\n");
        assert_eq!(c, vec![Candidate { address: W.into(), label: "Alpha".into() }]);
    }

    #[test]
    fn fast_flippers_are_not_copyable_but_holders_are() {
        let p = Params::default();
        // Holder: 6 round trips held 100 slots, +50% each.
        let mut t = vec![];
        for i in 0..6u64 {
            let m = format!("M{i}");
            t.push(tr(Side::Buy, &m, 1_000_000_000, 1000, i * 1000, i as i64 * 1_000_000));
            t.push(tr(Side::Sell, &m, 1_500_000_000, 1000, i * 1000 + 100, i as i64 * 1_000_000 + 40_000));
        }
        let r = score(W, "holder", &t, &p, 30, 10_000_000);
        assert_eq!(r.round_trips, 6);
        assert!(r.copyable, "{r:?}");
        assert!(r.follow_pnl_1_sol < r.follow_pnl_0_sol && r.follow_pnl_2_sol < r.follow_pnl_1_sol);
        assert_eq!(r.suggested_w_mult, 1.0);
        // Flipper: same profits but exits 1 slot later → uncatchable.
        let mut f = vec![];
        for i in 0..6u64 {
            let m = format!("M{i}");
            f.push(tr(Side::Buy, &m, 1_000_000_000, 1000, i * 1000, i as i64 * 1_000_000));
            f.push(tr(Side::Sell, &m, 1_500_000_000, 1000, i * 1000 + 1, i as i64 * 1_000_000 + 400));
        }
        let r = score(W, "flipper", &f, &p, 30, 10_000_000);
        assert!(r.realized_pnl_sol > 2.9);
        assert!(!r.copyable && r.follow_pnl_1_sol < 0.0);
        assert!(r.flags.iter().any(|x| x.contains("copier-bait")));
        assert!(render(&[r]).contains("not copyable"));
    }

    #[test]
    fn partial_sells_split_cost() {
        let t = vec![tr(Side::Buy, "M", 1_000, 100, 1, 0), tr(Side::Sell, "M", 600, 50, 5, 1), tr(Side::Sell, "M", 700, 50, 9, 2)];
        let r = round_trips(&t);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].cost + r[1].cost, 1_000);
        assert_eq!(r[0].proceeds, 600);
    }

    proptest::proptest! {
        #[test]
        fn cost_is_conserved(buys in proptest::collection::vec((1u64..1_000_000, 1u64..1_000_000), 1..8), sell_frac in 0.0f64..1.0) {
            let mut t = vec![];
            let mut tok = 0u64;
            let mut cost = 0u64;
            for (i, (s, k)) in buys.iter().enumerate() {
                t.push(tr(Side::Buy, "M", *s, *k, i as u64, i as i64));
                tok += k; cost += s;
            }
            let sell = (tok as f64 * sell_frac) as u64;
            t.push(tr(Side::Sell, "M", 1, sell, 100, 100));
            let used: u64 = round_trips(&t).iter().map(|r| r.cost).sum();
            proptest::prop_assert!(used <= cost);
        }
    }
}
