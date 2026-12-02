//! Position book: lots keyed by (leader, mint). A lot follows exactly one
//! leader, so a leader's sell only ever sells the lots that copied them.
//! Sells are FIFO across a leader's lots for that mint; realized PnL uses the
//! proportional cost basis of the tokens sold.
use mirror_common::config::LotMode;
use mirror_common::events::PositionView;
use mirror_common::types::Venue;
use mirror_common::{lamports_to_sol, Pubkey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lot {
    pub id: String,
    pub leader: Pubkey,
    pub leader_name: String,
    pub mint: Pubkey,
    pub venue: Venue,
    pub token_program: Pubkey,
    pub decimals: u8,
    pub tokens: u64,
    /// Remaining cost basis (lamports, fees included).
    pub cost: u64,
    pub realized: i64,
    pub opened_ms: i64,
    pub shadow: bool,
    /// Leader's entry price for tracking/leader PnL (lamports per unit).
    pub leader_entry_price: f64,
}

impl Lot {
    pub fn view(&self, mark_price: Option<f64>) -> PositionView {
        let value = mark_price.map(|p| p * self.tokens as f64);
        PositionView {
            lot_id: self.id.clone(),
            leader_name: self.leader_name.clone(),
            leader: self.leader.to_string(),
            mint: self.mint.to_string(),
            venue: self.venue,
            tokens: self.tokens,
            decimals: self.decimals,
            cost_sol: lamports_to_sol(self.cost),
            value_sol: value.map(|v| v / 1e9),
            realized_sol: self.realized as f64 / 1e9,
            unrealized_sol: value.map(|v| (v - self.cost as f64) / 1e9),
            opened_ms: self.opened_ms,
            shadow: self.shadow,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuyFill {
    pub leader: Pubkey,
    pub leader_name: String,
    pub mint: Pubkey,
    pub venue: Venue,
    pub token_program: Pubkey,
    pub decimals: u8,
    pub tokens: u64,
    /// Total lamports spent including fees/tip.
    pub cost: u64,
    pub ts_ms: i64,
    pub shadow: bool,
    pub leader_price: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SellResult {
    pub tokens_sold: u64,
    pub cost_released: u64,
    pub proceeds: u64,
    pub pnl: i64,
    pub closed_lots: Vec<String>,
    /// Holding time of the oldest lot touched.
    pub hold_secs: u64,
    pub leader_entry_price: f64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Book {
    lots: BTreeMap<String, Lot>,
    next_id: u64,
    /// Realized PnL per UTC day (yyyymmdd → lamports).
    daily_realized: BTreeMap<u32, i64>,
}

fn day_of(ts_ms: i64) -> u32 {
    let days = ts_ms.div_euclid(86_400_000);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y * 10_000 + m * 100 + d) as u32
}

impl Book {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_json(s: &str) -> serde_json::Result<Self> {
        serde_json::from_str(s)
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("book serializes")
    }

    pub fn lots(&self) -> impl Iterator<Item = &Lot> {
        self.lots.values()
    }
    pub fn lot(&self, id: &str) -> Option<&Lot> {
        self.lots.get(id)
    }
    pub fn open_count(&self) -> usize {
        self.lots.len()
    }
    pub fn lots_for(&self, leader: &Pubkey, mint: &Pubkey) -> Vec<&Lot> {
        let mut v: Vec<&Lot> = self.lots.values().filter(|l| l.leader == *leader && l.mint == *mint).collect();
        v.sort_by_key(|l| (l.opened_ms, l.id.clone()));
        v
    }
    pub fn tokens_for(&self, leader: &Pubkey, mint: &Pubkey) -> u64 {
        self.lots_for(leader, mint).iter().map(|l| l.tokens).sum()
    }
    pub fn exposure_leader(&self, leader: &Pubkey) -> u64 {
        self.lots.values().filter(|l| l.leader == *leader).map(|l| l.cost).sum()
    }
    pub fn exposure_mint(&self, mint: &Pubkey) -> u64 {
        self.lots.values().filter(|l| l.mint == *mint).map(|l| l.cost).sum()
    }
    pub fn open_cost(&self) -> u64 {
        self.lots.values().map(|l| l.cost).sum()
    }
    pub fn holds_mint(&self, mint: &Pubkey) -> bool {
        self.lots.values().any(|l| l.mint == *mint)
    }
    pub fn realized_on(&self, ts_ms: i64) -> i64 {
        self.daily_realized.get(&day_of(ts_ms)).copied().unwrap_or(0)
    }

    /// Record a buy. Returns the lot id.
    pub fn buy(&mut self, f: BuyFill, mode: LotMode) -> String {
        if mode == LotMode::Merged {
            if let Some(l) = self.lots.values_mut().find(|l| l.leader == f.leader && l.mint == f.mint && l.shadow == f.shadow) {
                let total = l.tokens as f64 + f.tokens as f64;
                if total > 0.0 {
                    l.leader_entry_price = (l.leader_entry_price * l.tokens as f64 + f.leader_price * f.tokens as f64) / total;
                }
                l.tokens += f.tokens;
                l.cost += f.cost;
                return l.id.clone();
            }
        }
        self.next_id += 1;
        let id = format!("L{}", self.next_id);
        self.lots.insert(
            id.clone(),
            Lot {
                id: id.clone(),
                leader: f.leader,
                leader_name: f.leader_name,
                mint: f.mint,
                venue: f.venue,
                token_program: f.token_program,
                decimals: f.decimals,
                tokens: f.tokens,
                cost: f.cost,
                realized: 0,
                opened_ms: f.ts_ms,
                shadow: f.shadow,
                leader_entry_price: f.leader_price,
            },
        );
        id
    }

    /// Sell `tokens` from this leader's lots for `mint` (FIFO), receiving
    /// `proceeds` lamports net of fees.
    pub fn sell(&mut self, leader: &Pubkey, mint: &Pubkey, tokens: u64, proceeds: u64, ts_ms: i64) -> SellResult {
        let ids: Vec<String> = self.lots_for(leader, mint).iter().map(|l| l.id.clone()).collect();
        self.sell_from(&ids, tokens, proceeds, ts_ms)
    }

    /// Sell from one specific lot (manual /sell, panic sell).
    pub fn sell_lot(&mut self, id: &str, tokens: u64, proceeds: u64, ts_ms: i64) -> SellResult {
        self.sell_from(&[id.to_string()], tokens, proceeds, ts_ms)
    }

    fn sell_from(&mut self, ids: &[String], tokens: u64, proceeds: u64, ts_ms: i64) -> SellResult {
        let mut r = SellResult::default();
        let held: u64 = ids.iter().filter_map(|i| self.lots.get(i)).map(|l| l.tokens).sum();
        let mut left = tokens.min(held);
        if left == 0 {
            return r;
        }
        let total_to_sell = left;
        let mut proceeds_left = proceeds;
        let mut entry_weighted = 0.0;
        for (n, id) in ids.iter().enumerate() {
            if left == 0 {
                break;
            }
            let Some(l) = self.lots.get_mut(id) else { continue };
            let take = left.min(l.tokens);
            let cost_part = ((l.cost as u128 * take as u128) / l.tokens.max(1) as u128) as u64;
            let last = n == ids.len() - 1 || take == left;
            let proc_part = if last { proceeds_left } else { ((proceeds as u128 * take as u128) / total_to_sell as u128) as u64 };
            proceeds_left -= proc_part.min(proceeds_left);
            let pnl = proc_part as i64 - cost_part as i64;
            l.tokens -= take;
            l.cost -= cost_part;
            l.realized += pnl;
            entry_weighted += l.leader_entry_price * take as f64;
            r.hold_secs = r.hold_secs.max(((ts_ms - l.opened_ms).max(0) / 1000) as u64);
            r.tokens_sold += take;
            r.cost_released += cost_part;
            r.proceeds += proc_part;
            r.pnl += pnl;
            left -= take;
            if l.tokens == 0 {
                r.closed_lots.push(id.clone());
            }
        }
        for id in &r.closed_lots {
            self.lots.remove(id);
        }
        if r.tokens_sold > 0 {
            r.leader_entry_price = entry_weighted / r.tokens_sold as f64;
        }
        *self.daily_realized.entry(day_of(ts_ms)).or_default() += r.pnl;
        r
    }

    /// Reconcile against actual on-chain balances (mint → tokens held by our
    /// wallet). Lots are scaled down when we hold less than the book says
    /// (e.g. a fill smaller than expected); lots for mints we no longer hold
    /// are closed at zero proceeds. Returns human-readable adjustments.
    pub fn reconcile(&mut self, balances: &HashMap<Pubkey, u64>, ts_ms: i64, shadow: bool) -> Vec<String> {
        let mut notes = Vec::new();
        let mut by_mint: BTreeMap<Pubkey, Vec<String>> = BTreeMap::new();
        for l in self.lots.values().filter(|l| l.shadow == shadow) {
            by_mint.entry(l.mint).or_default().push(l.id.clone());
        }
        for (mint, ids) in by_mint {
            let book: u64 = ids.iter().map(|i| self.lots[i].tokens).sum();
            let actual = balances.get(&mint).copied().unwrap_or(0);
            if actual >= book {
                continue;
            }
            if actual == 0 {
                for id in &ids {
                    let t = self.lots[id].tokens;
                    self.sell_lot(id, t, 0, ts_ms);
                }
                notes.push(format!("{mint}: wallet holds 0, closed {} lot(s) at zero", ids.len()));
                continue;
            }
            for id in &ids {
                let l = self.lots.get_mut(id).unwrap();
                let new = ((l.tokens as u128 * actual as u128) / book as u128) as u64;
                l.tokens = new;
            }
            notes.push(format!("{mint}: book {book} > wallet {actual}, lots scaled down"));
        }
        notes
    }

    pub fn views(&self, mark: &dyn Fn(&Pubkey) -> Option<f64>) -> Vec<PositionView> {
        self.lots.values().map(|l| l.view(mark(&l.mint))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn fill(leader: Pubkey, mint: Pubkey, tokens: u64, cost: u64, ts: i64) -> BuyFill {
        BuyFill {
            leader,
            leader_name: "a".into(),
            mint,
            venue: Venue::PumpCurve,
            token_program: Pubkey::default(),
            decimals: 6,
            tokens,
            cost,
            ts_ms: ts,
            shadow: true,
            leader_price: cost as f64 / tokens as f64,
        }
    }

    #[test]
    fn lots_follow_their_leader() {
        let (a, b, m) = (Pubkey::new_unique(), Pubkey::new_unique(), Pubkey::new_unique());
        let mut book = Book::new();
        book.buy(fill(a, m, 1000, 100, 0), LotMode::Separate);
        book.buy(fill(b, m, 1000, 100, 0), LotMode::Separate);
        let r = book.sell(&a, &m, 1000, 150, 5_000);
        assert_eq!(r.pnl, 50);
        assert_eq!(r.hold_secs, 5);
        assert_eq!(book.tokens_for(&b, &m), 1000);
        assert_eq!(book.tokens_for(&a, &m), 0);
        assert_eq!(book.open_count(), 1);
    }

    #[test]
    fn fifo_partial_and_merge() {
        let (a, m) = (Pubkey::new_unique(), Pubkey::new_unique());
        let mut book = Book::new();
        book.buy(fill(a, m, 100, 100, 0), LotMode::Separate);
        book.buy(fill(a, m, 100, 300, 1), LotMode::Separate);
        let r = book.sell(&a, &m, 150, 300, 2);
        assert_eq!(r.cost_released, 100 + 150);
        assert_eq!(r.closed_lots.len(), 1);
        let mut book2 = Book::new();
        let i1 = book2.buy(fill(a, m, 100, 100, 0), LotMode::Merged);
        let i2 = book2.buy(fill(a, m, 100, 300, 1), LotMode::Merged);
        assert_eq!(i1, i2);
        assert_eq!(book2.lot(&i1).unwrap().cost, 400);
    }

    #[test]
    fn reconcile_scales_down() {
        let (a, m) = (Pubkey::new_unique(), Pubkey::new_unique());
        let mut book = Book::new();
        book.buy(fill(a, m, 1000, 100, 0), LotMode::Separate);
        let notes = book.reconcile(&HashMap::from([(m, 500)]), 1, true);
        assert_eq!(notes.len(), 1);
        assert_eq!(book.tokens_for(&a, &m), 500);
        book.reconcile(&HashMap::new(), 2, true);
        assert_eq!(book.open_count(), 0);
        assert!(book.realized_on(2) < 0);
    }

    #[test]
    fn day_bucket() {
        assert_eq!(day_of(0), 19700101);
        assert_eq!(day_of(1_796_251_223_000), 20261202);
        let b = Book::new();
        let s = b.to_json();
        Book::from_json(&s).unwrap();
    }

    proptest! {
        #[test]
        fn conservation(buys in proptest::collection::vec((1u64..1_000_000, 1u64..1_000_000_000), 1..6),
                        sells in proptest::collection::vec((1u64..2_000_000, 0u64..2_000_000_000), 1..6)) {
            let (a, m) = (Pubkey::new_unique(), Pubkey::new_unique());
            let mut book = Book::new();
            let (mut tok, mut cost) = (0u64, 0u64);
            for (i, (t, c)) in buys.iter().enumerate() { book.buy(fill(a, m, *t, *c, i as i64), LotMode::Separate); tok += t; cost += c; }
            let (mut sold, mut released, mut pnl, mut proceeds) = (0u64, 0u64, 0i64, 0u64);
            for (t, p) in sells { let r = book.sell(&a, &m, t, p, 10); sold += r.tokens_sold; released += r.cost_released; pnl += r.pnl; proceeds += r.proceeds; }
            prop_assert_eq!(book.tokens_for(&a, &m) + sold, tok);
            prop_assert_eq!(book.exposure_leader(&a) + released, cost);
            prop_assert_eq!(pnl, proceeds as i64 - released as i64);
        }
    }
}
