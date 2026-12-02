//! Turning a leader transaction into a `TradeEvent`.
//!
//! Two paths:
//! * `decode_meta` (executed tx with balances): venue-agnostic and exact. The
//!   leader's token and SOL/WSOL balance changes give side and amounts; the
//!   venue instruction (top-level or CPI, so routers/terminals/Jupiter work)
//!   gives venue and pool. Network fee, tips to known tip accounts and rent
//!   for accounts created in the tx are removed from the SOL leg.
//! * `decode_raw` (pre-execution wire tx, no balances): reads the top-level
//!   venue instruction and its arguments. Amounts are completed by the core
//!   from LeaderState/PoolState (`Precision::Estimated`). Routed trades are
//!   not decodable pre-execution (the venue call only exists as a CPI).
use crate::pda;
use crate::programs::Programs;
use crate::tables::{self, ArgLayout, IxSpec};
use mirror_common::ids::{self, pk};
use mirror_common::tx::TxView;
use mirror_common::types::{LeaderAction, Precision, Side, TradeEvent, TransferOutEvent, Venue};
use solana_sdk::pubkey::Pubkey;
use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

/// Accounts whose incoming SOL transfers from the leader count as tips, not
/// as swap input (Helius Sender, Jito, other relays; extendable via config).
#[derive(Debug, Clone, Default)]
pub struct TipAccounts(pub HashSet<Pubkey>);

impl TipAccounts {
    pub fn with_defaults() -> Self {
        let mut s = HashSet::new();
        for a in ids::HELIUS_SENDER_TIP_ACCOUNTS {
            s.insert(Pubkey::from_str(a).unwrap());
        }
        Self(s)
    }
    pub fn extend<I: IntoIterator<Item = Pubkey>>(&mut self, it: I) {
        self.0.extend(it);
    }
    pub fn contains(&self, p: &Pubkey) -> bool {
        self.0.contains(p)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodeOutcome {
    Action(LeaderAction),
    NotATrade(&'static str),
    Unsupported(String),
}

/// Accounts that receive less than this in a tx where they were created are
/// treated as rent (token accounts, volume accumulators, ...).
const MAX_RENT_LIKE: u64 = 5_000_000;

#[derive(Default, Debug, Clone, Copy)]
struct MintDelta {
    pre: u64,
    post: u64,
    decimals: u8,
    program: Option<Pubkey>,
}

impl MintDelta {
    fn delta(&self) -> i128 {
        self.post as i128 - self.pre as i128
    }
}

struct VenueHit {
    venue: Venue,
    pool: Pubkey,
    quote_mint: Option<Pubkey>,
    top_level: bool,
}

pub fn decode_meta(tx: &TxView, leader: &Pubkey, progs: &Programs, tips: &TipAccounts) -> DecodeOutcome {
    let Some(meta) = &tx.meta else { return DecodeOutcome::NotATrade("no meta") };
    if meta.failed {
        return DecodeOutcome::NotATrade("tx failed");
    }
    let Some(li) = tx.index_of(leader) else { return DecodeOutcome::NotATrade("leader not in tx") };
    if meta.pre_balances.len() != tx.account_keys.len() || meta.post_balances.len() != tx.account_keys.len() {
        return DecodeOutcome::Unsupported("balance arrays do not match account keys".into());
    }
    let wsol = pk::WSOL_MINT();

    // 1. Leader-owned token balances per mint.
    let mut mints: BTreeMap<Pubkey, MintDelta> = BTreeMap::new();
    let mut pre_idx: HashSet<u8> = HashSet::new();
    let mut post_idx: HashSet<u8> = HashSet::new();
    for t in meta.pre_token.iter().filter(|t| t.owner.as_ref() == Some(leader)) {
        let e = mints.entry(t.mint).or_default();
        e.pre += t.amount;
        e.decimals = t.decimals;
        e.program = e.program.or(t.program);
        pre_idx.insert(t.account_index);
    }
    for t in meta.post_token.iter().filter(|t| t.owner.as_ref() == Some(leader)) {
        let e = mints.entry(t.mint).or_default();
        e.post += t.amount;
        e.decimals = t.decimals;
        e.program = e.program.or(t.program);
        post_idx.insert(t.account_index);
    }
    let wsol_d = mints.remove(&wsol).unwrap_or_default();

    // 2. SOL leg corrections.
    let sol_delta = meta.post_balances[li] as i128 - meta.pre_balances[li] as i128;
    let payer = li == 0;
    let fee_adj = if payer { meta.fee as i128 } else { 0 };
    let tips_paid = tips_from(tx, li, tips) as i128;
    let mut rent_created: i128 = 0;
    let mut rent_reclaimed: i128 = 0;
    for k in 0..tx.account_keys.len() {
        if k == li {
            continue;
        }
        let (pre, post) = (meta.pre_balances[k], meta.post_balances[k]);
        if payer && pre == 0 && post > 0 && post <= MAX_RENT_LIKE && !tips.contains(&tx.account_keys[k]) {
            rent_created += post as i128;
        }
        if pre > 0 && post == 0 && pre_idx.contains(&(k as u8)) && !post_idx.contains(&(k as u8)) {
            rent_reclaimed += pre as i128;
            // the closed account's own token amount was counted in its mint
            // delta; for WSOL that amount came back as lamports, already
            // netted by including wsol_d below.
        }
    }
    let rent_reclaimed_sol_only = {
        // A closed WSOL account returns amount + rent; the amount part is
        // accounted by wsol_d, so only rent must be removed. For other closed
        // token accounts the whole lamport balance is rent.
        rent_reclaimed
            - meta
                .pre_token
                .iter()
                .filter(|t| t.owner.as_ref() == Some(leader) && t.mint == wsol && !post_idx.contains(&t.account_index))
                .map(|t| t.amount as i128)
                .sum::<i128>()
    };
    let swap_sol: i128 = sol_delta + wsol_d.delta() + fee_adj + tips_paid + rent_created - rent_reclaimed_sol_only;

    // 3. Which non-SOL mint moved?
    let moved: Vec<(Pubkey, MintDelta)> = mints.into_iter().filter(|(_, d)| d.delta() != 0).collect();
    if moved.is_empty() {
        return DecodeOutcome::NotATrade("no token balance change");
    }
    let hits = venue_hits(tx, progs);
    let (mint, md) = if moved.len() == 1 {
        moved[0]
    } else {
        let ups = moved.iter().filter(|(_, d)| d.delta() > 0).count();
        let downs = moved.len() - ups;
        if ups >= 1 && downs >= 1 {
            return DecodeOutcome::Unsupported("token-to-token swap (non-SOL quote)".into());
        }
        // Prefer a mint that a venue instruction references, else the largest.
        let mut best = None;
        for (m, d) in &moved {
            if hits.iter().any(|h| h.1.contains(m)) {
                best = Some((*m, *d));
                break;
            }
        }
        match best {
            Some(b) => b,
            None => return DecodeOutcome::Unsupported(format!("{} mints changed in one tx", moved.len())),
        }
    };
    let token_delta = md.delta();
    let hit = pick_hit(&hits, &mint, tx, progs);

    // 4. No program that can swap was invoked → a plain transfer.
    let swapless = hit.is_none() && !invokes_non_plumbing(tx);
    if token_delta < 0 && swapless {
        let dest_owner = meta
            .post_token
            .iter()
            .filter(|t| t.mint == mint && t.owner.as_ref() != Some(leader))
            .find(|t| {
                let pre = meta
                    .pre_token
                    .iter()
                    .find(|p| p.account_index == t.account_index)
                    .map(|p| p.amount)
                    .unwrap_or(0);
                t.amount > pre
            })
            .and_then(|t| t.owner);
        return DecodeOutcome::Action(LeaderAction::TransferOut(TransferOutEvent {
            leader: *leader,
            mint,
            amount: (-token_delta) as u64,
            leader_token_pre: md.pre,
            destination_owner: dest_owner,
            slot: tx.slot,
            signature: tx.signature,
        }));
    }
    if token_delta > 0 && swapless {
        return DecodeOutcome::NotATrade("tokens received (transfer/airdrop)");
    }

    let side = if token_delta > 0 { Side::Buy } else { Side::Sell };
    match side {
        Side::Buy if swap_sol >= 0 => return DecodeOutcome::Unsupported("tokens up but SOL did not go down".into()),
        Side::Sell if swap_sol <= 0 => return DecodeOutcome::Unsupported("tokens down but SOL did not go up".into()),
        _ => {}
    }
    let (venue, pool, quote_mint, routed) = match &hit {
        Some(h) => (h.venue, h.pool, h.quote_mint.unwrap_or(wsol), !h.top_level),
        None => {
            let via_jup = tx.mentions(&progs.jupiter);
            (if via_jup { Venue::JupiterOther } else { Venue::Unknown }, Pubkey::default(), wsol, true)
        }
    };
    if !ids::is_sol_like_mint(&quote_mint) {
        return DecodeOutcome::Unsupported(format!("non-SOL quote mint {quote_mint}"));
    }

    DecodeOutcome::Action(LeaderAction::Trade(TradeEvent {
        leader: *leader,
        mint,
        side,
        venue,
        sol_amount: swap_sol.unsigned_abs() as u64,
        token_amount: token_delta.unsigned_abs() as u64,
        token_decimals: md.decimals,
        token_program: md.program.unwrap_or(pk::TOKEN_PROGRAM()),
        leader_sol_pre: meta.pre_balances[li],
        leader_wsol_pre: wsol_d.pre,
        leader_token_pre: md.pre,
        leader_token_post: md.post,
        pool,
        quote_mint,
        slot: tx.slot,
        tx_index: tx.tx_index,
        signature: tx.signature,
        executed: Some(true),
        precision: Precision::Exact,
        routed,
    }))
}

/// Programs that move tokens/SOL but cannot swap.
fn is_plumbing(p: &Pubkey) -> bool {
    [pk::SYSTEM_PROGRAM(), pk::TOKEN_PROGRAM(), pk::TOKEN_2022_PROGRAM(), pk::ATA_PROGRAM(), pk::COMPUTE_BUDGET(), pk::MEMO_PROGRAM(), pk::MEMO_V1_PROGRAM()]
        .contains(p)
}

/// True when any instruction (top or CPI) calls a non-plumbing program.
fn invokes_non_plumbing(tx: &TxView) -> bool {
    tx.all_instructions().iter().any(|(ix, _)| tx.key(ix.program_idx).map(|p| !is_plumbing(p)).unwrap_or(false))
}

/// Sum of system transfers from the leader to known tip accounts.
fn tips_from(tx: &TxView, li: usize, tips: &TipAccounts) -> u64 {
    let sys = pk::SYSTEM_PROGRAM();
    let mut total = 0u64;
    for (ix, _) in tx.all_instructions() {
        if tx.key(ix.program_idx) != Some(&sys) || ix.accounts.len() < 2 || ix.data.len() < 12 {
            continue;
        }
        if u32::from_le_bytes(ix.data[0..4].try_into().unwrap()) != 2 {
            continue; // not SystemInstruction::Transfer
        }
        if ix.accounts[0] as usize != li {
            continue;
        }
        if let Some(dest) = tx.key(ix.accounts[1]) {
            if tips.contains(dest) {
                total = total.saturating_add(u64::from_le_bytes(ix.data[4..12].try_into().unwrap()));
            }
        }
    }
    total
}

/// All venue instructions in the tx: (hit, mints referenced).
fn venue_hits(tx: &TxView, progs: &Programs) -> Vec<(VenueHit, Vec<Pubkey>)> {
    let mut out = Vec::new();
    for (ix, top) in tx.all_instructions() {
        let Some(program) = tx.key(ix.program_idx) else { continue };
        let Some(venue) = progs.venue_of(program) else { continue };
        let Some(spec) = tables::lookup(venue, &ix.data, ix.accounts.len()) else { continue };
        let acc = |i: usize| ix.accounts.get(i).and_then(|&k| tx.key(k)).copied();
        let Some(pool) = acc(spec.pool_idx) else { continue };
        let mut mints = Vec::new();
        if let Some(m) = spec.base_mint_idx.and_then(acc) {
            mints.push(m);
        }
        if let Some(m) = spec.quote_mint_idx.and_then(acc) {
            mints.push(m);
        }
        let quote = quote_of(spec, &mints);
        out.push((VenueHit { venue, pool, quote_mint: quote, top_level: top }, mints));
    }
    out
}

/// The quote (SOL-side) mint among the instruction's mints.
fn quote_of(spec: &IxSpec, mints: &[Pubkey]) -> Option<Pubkey> {
    match spec.venue {
        // pump legacy instructions are SOL-quoted by construction.
        Venue::PumpCurve if spec.quote_mint_idx.is_none() => Some(pk::WSOL_MINT()),
        Venue::RaydiumAmmV4 => None,
        _ => mints.iter().find(|m| ids::is_sol_like_mint(m)).copied().or_else(|| {
            // Non-SOL pair: report the quote slot as given.
            if mints.len() == 2 { Some(mints[1]) } else { None }
        }),
    }
}

fn pick_hit(hits: &[(VenueHit, Vec<Pubkey>)], mint: &Pubkey, _tx: &TxView, _progs: &Programs) -> Option<VenueHit> {
    // Prefer an instruction that names the traded mint.
    if let Some((h, _)) = hits.iter().find(|(_, ms)| ms.contains(mint)) {
        return Some(VenueHit { venue: h.venue, pool: h.pool, quote_mint: h.quote_mint, top_level: h.top_level });
    }
    // Raydium AMM v4 does not list mints: accept it when it is the only hit.
    let v4: Vec<_> = hits.iter().filter(|(h, _)| h.venue == Venue::RaydiumAmmV4).collect();
    if v4.len() == 1 && hits.len() == 1 {
        let h = &v4[0].0;
        return Some(VenueHit { venue: h.venue, pool: h.pool, quote_mint: Some(pk::WSOL_MINT()), top_level: h.top_level });
    }
    None
}

// ---------------------------------------------------------------------------
// Raw (pre-execution) path
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawAmounts {
    /// Buy spending exactly `quote_in` (fees included).
    QuoteIn { quote_in: u64, min_base_out: u64 },
    /// Buy exactly `base_out` for at most `max_quote_in`.
    BaseOut { base_out: u64, max_quote_in: u64 },
    /// Sell exactly `base_in`.
    BaseIn { base_in: u64, min_quote_out: u64 },
    /// Sell for exactly `quote_out`, at most `max_base_in`.
    QuoteOut { quote_out: u64, max_base_in: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawTrade {
    pub venue: Venue,
    pub ix_name: &'static str,
    pub pool: Pubkey,
    pub mint: Pubkey,
    pub quote_mint: Pubkey,
    pub side: Side,
    pub amounts: RawAmounts,
    pub base_token_program: Option<Pubkey>,
}

/// Decode the top-level venue instruction(s) signed by `leader`. Requires the
/// tx's lookup tables to be resolved when the venue accounts live in an ALT.
/// Returns `None` when several venue instructions disagree on mint or side
/// (bots, arbs): only the executed balances can tell the net effect.
///
/// `token_account_mint` resolves a token account to its mint (LeaderState
/// keeps the leader's token accounts); it is needed to tell the direction of
/// direction-agnostic swaps when the leader uses non-ATA token accounts.
pub fn decode_raw(tx: &TxView, leader: &Pubkey, progs: &Programs, token_account_mint: &dyn Fn(&Pubkey) -> Option<Pubkey>) -> Option<RawTrade> {
    if !tx.is_signer(leader) {
        return None;
    }
    let all = raw_trades(tx, leader, progs, token_account_mint);
    let first = all.first()?.clone();
    if all.iter().any(|t| t.mint != first.mint || t.side != first.side) {
        return None;
    }
    Some(first)
}

/// Does the swap take the base token as input? None = cannot tell.
fn input_is_base(
    leader: &Pubkey,
    input: &Pubkey,
    output: &Pubkey,
    base: &Pubkey,
    base_prog: &Pubkey,
    quote: &Pubkey,
    resolve: &dyn Fn(&Pubkey) -> Option<Pubkey>,
) -> Option<bool> {
    match (resolve(input), resolve(output)) {
        (Some(m), _) if m == *base => return Some(true),
        (Some(m), _) if m == *quote => return Some(false),
        (_, Some(m)) if m == *base => return Some(false),
        (_, Some(m)) if m == *quote => return Some(true),
        _ => {}
    }
    let base_ata = pda::ata(leader, base, base_prog);
    let quote_ata = pda::ata(leader, quote, &pk::TOKEN_PROGRAM());
    if *input == base_ata || *output == quote_ata {
        Some(true)
    } else if *output == base_ata || *input == quote_ata {
        Some(false)
    } else {
        None
    }
}

fn raw_trades(tx: &TxView, leader: &Pubkey, progs: &Programs, resolve: &dyn Fn(&Pubkey) -> Option<Pubkey>) -> Vec<RawTrade> {
    let mut out = Vec::new();
    let wsol = pk::WSOL_MINT();
    for ix in &tx.instructions {
        let Some(program) = tx.key(ix.program_idx) else { continue };
        let Some(venue) = progs.venue_of(program) else { continue };
        let Some(spec) = tables::lookup(venue, &ix.data, ix.accounts.len()) else { continue };
        let acc = |i: usize| ix.accounts.get(i).and_then(|&k| tx.key(k)).copied();
        let Some(pool) = acc(spec.pool_idx) else { continue };
        let Some((a, b, mode)) = tables::read_args(spec, &ix.data) else { continue };
        let mut btp_override = None;

        // Resolve base/quote mints and side.
        let (mint, quote, side) = match spec.venue {
            Venue::PumpCurve | Venue::PumpSwap | Venue::RaydiumLaunchLab | Venue::MeteoraDbc => {
                let Some(base) = spec.base_mint_idx.and_then(acc) else { continue };
                let quote = spec.quote_mint_idx.and_then(acc).unwrap_or(wsol);
                let side = match spec.side {
                    Some(s) => s,
                    None => {
                        // DBC: input token account idx 3, output idx 4.
                        let (Some(input), Some(output)) = (acc(3), acc(4)) else { continue };
                        let prog = spec.base_token_program_idx.and_then(acc).unwrap_or(pk::TOKEN_PROGRAM());
                        match input_is_base(leader, &input, &output, &base, &prog, &quote, resolve) {
                            Some(true) => Side::Sell,
                            Some(false) => Side::Buy,
                            None => continue,
                        }
                    }
                };
                (base, quote, side)
            }
            Venue::MeteoraDammV2 => {
                let (Some(a_m), Some(b_m)) = (acc(6), acc(7)) else { continue };
                let (base, quote) = if ids::is_sol_like_mint(&a_m) { (b_m, a_m) } else { (a_m, b_m) };
                let (Some(input), Some(output)) = (acc(2), acc(3)) else { continue };
                let base_prog = if base == a_m { acc(9) } else { acc(10) }.unwrap_or(pk::TOKEN_PROGRAM());
                let side = match input_is_base(leader, &input, &output, &base, &base_prog, &quote, resolve) {
                    Some(true) => Side::Sell,
                    Some(false) => Side::Buy,
                    None => continue,
                };
                (base, quote, side)
            }
            Venue::RaydiumCpmm => {
                let (Some(in_m), Some(out_m)) = (acc(10), acc(11)) else { continue };
                if ids::is_sol_like_mint(&in_m) {
                    (out_m, in_m, Side::Buy)
                } else {
                    btp_override = acc(8); // input_token_program
                    (in_m, out_m, Side::Sell)
                }
            }
            // AMM v4 does not name mints; needs pool state → not decodable raw.
            _ => continue,
        };
        if !ids::is_sol_like_mint(&quote) {
            continue;
        }
        let amounts = match (spec.args, side) {
            (ArgLayout::BuyExactIn, _) => RawAmounts::QuoteIn { quote_in: a, min_base_out: b },
            (ArgLayout::BuyExactOut, _) => RawAmounts::BaseOut { base_out: a, max_quote_in: b },
            (ArgLayout::SellExactIn, _) => RawAmounts::BaseIn { base_in: a, min_quote_out: b },
            (ArgLayout::SellExactOut, _) => RawAmounts::QuoteOut { quote_out: a, max_base_in: b },
            (ArgLayout::SwapExactIn, Side::Buy) => RawAmounts::QuoteIn { quote_in: a, min_base_out: b },
            (ArgLayout::SwapExactIn, Side::Sell) => RawAmounts::BaseIn { base_in: a, min_quote_out: b },
            (ArgLayout::SwapExactOut, Side::Buy) => RawAmounts::BaseOut { base_out: b, max_quote_in: a },
            (ArgLayout::SwapExactOut, Side::Sell) => RawAmounts::QuoteOut { quote_out: b, max_base_in: a },
            (ArgLayout::MeteoraSwap2, s) => match (mode, s) {
                (2, Side::Buy) => RawAmounts::BaseOut { base_out: a, max_quote_in: b },
                (2, Side::Sell) => RawAmounts::QuoteOut { quote_out: a, max_base_in: b },
                (_, Side::Buy) => RawAmounts::QuoteIn { quote_in: a, min_base_out: b },
                (_, Side::Sell) => RawAmounts::BaseIn { base_in: a, min_quote_out: b },
            },
        };
        let base_token_program = btp_override.or_else(|| spec.base_token_program_idx.and_then(acc));
        out.push(RawTrade { venue, ix_name: spec.name, pool, mint, quote_mint: quote, side, amounts, base_token_program });
    }
    out
}
