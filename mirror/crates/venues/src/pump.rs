//! pump.fun bonding curve: account layouts, fee tiers, local quotes and the
//! native v3 builders (`buy_exact_quote_in_v3`, `sell_v3`).
//!
//! Layouts and account order: `idl/pump/pump.json` (pump-sdk 4.3.1), checked
//! against mainnet fixtures (`fixtures/pump_curve`). For SOL-quoted curves the
//! quote mint is WSOL; the user's WSOL ATA is passed but need not exist
//! (observed: 0 lamports before and after in real v3 txs).
//! v3 does not support cashback coins: callers fall back to Jupiter.
use crate::bytes::Reader;
use crate::pda;
use mirror_common::ids::pk;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;

pub const BONDING_CURVE_DISC: [u8; 8] = [23, 183, 248, 55, 96, 216, 172, 96];
pub const FEE_CONFIG_DISC: [u8; 8] = [143, 52, 146, 187, 219, 123, 76, 155];
pub const BUY_EXACT_QUOTE_IN_V3: [u8; 8] = [225, 247, 80, 30, 213, 179, 132, 136];
pub const SELL_V3: [u8; 8] = [28, 146, 222, 119, 38, 196, 105, 213];
/// Anchor `emit_cpi!` instruction prefix (sha256("anchor:event")[..8]).
pub const ANCHOR_EVENT_IX: [u8; 8] = [0xe4, 0x45, 0xa5, 0x2e, 0x51, 0xcb, 0x9a, 0x1d];
pub const DEFAULT_SUPPLY: u64 = 1_000_000_000_000_000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BondingCurve {
    pub virtual_token_reserves: u64,
    pub virtual_quote_reserves: u64,
    pub real_token_reserves: u64,
    pub real_quote_reserves: u64,
    pub token_total_supply: u64,
    pub complete: bool,
    pub creator: Pubkey,
    pub is_mayhem_mode: bool,
    pub is_cashback_coin: bool,
    /// Default pubkey on SOL curves (normalised to WSOL by `quote_mint()`).
    pub quote_mint_raw: Pubkey,
    pub creator_fee_bps: u64,
}

impl BondingCurve {
    /// EOF-tolerant: older curve accounts are shorter; missing fields default.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 49 || data[..8] != BONDING_CURVE_DISC {
            return None;
        }
        let mut r = Reader::new(data, 8);
        let mut c = BondingCurve {
            virtual_token_reserves: r.u64()?,
            virtual_quote_reserves: r.u64()?,
            real_token_reserves: r.u64()?,
            real_quote_reserves: r.u64()?,
            token_total_supply: r.u64()?,
            complete: r.bool()?,
            ..Default::default()
        };
        if let Some(v) = r.pubkey() { c.creator = v } else { return Some(c) }
        if let Some(v) = r.bool() { c.is_mayhem_mode = v } else { return Some(c) }
        if let Some(v) = r.bool() { c.is_cashback_coin = v } else { return Some(c) }
        if let Some(v) = r.pubkey() { c.quote_mint_raw = v } else { return Some(c) }
        if let Some(v) = r.u64() { c.creator_fee_bps = v }
        Some(c)
    }
    pub fn quote_mint(&self) -> Pubkey {
        if self.quote_mint_raw == Pubkey::default() { pk::WSOL_MINT() } else { self.quote_mint_raw }
    }
    pub fn is_sol_curve(&self) -> bool {
        self.quote_mint() == pk::WSOL_MINT()
    }
    /// Market cap in quote lamports, as used for fee-tier selection.
    pub fn market_cap(&self) -> u128 {
        if self.virtual_token_reserves == 0 {
            return 0;
        }
        let supply = if self.is_mayhem_mode { self.token_total_supply } else { DEFAULT_SUPPLY };
        self.virtual_quote_reserves as u128 * supply as u128 / self.virtual_token_reserves as u128
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fees {
    pub lp_bps: u64,
    pub protocol_bps: u64,
    pub creator_bps: u64,
}

impl Fees {
    pub fn total(&self) -> u64 {
        self.lp_bps + self.protocol_bps + self.creator_bps
    }
    fn parts(&self) -> [u64; 3] {
        [self.lp_bps, self.protocol_bps, self.creator_bps]
    }
    /// Fee charged on `amount`: each component rounded up (program rounding).
    pub fn fee_on(&self, amount: u64) -> u64 {
        self.parts().iter().map(|&b| ceil_div(amount as u128 * b as u128, 10_000) as u64).sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeeTier {
    pub threshold: u128,
    pub fees: Fees,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FeeConfig {
    pub flat: Fees,
    pub tiers: Vec<FeeTier>,
}

impl FeeConfig {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 8 || data[..8] != FEE_CONFIG_DISC {
            return None;
        }
        let mut r = Reader::new(data, 8);
        let _bump = r.u8()?;
        let _admin = r.pubkey()?;
        let flat = Fees { lp_bps: r.u64()?, protocol_bps: r.u64()?, creator_bps: r.u64()? };
        let n = r.u32()? as usize;
        if n > 64 {
            return None;
        }
        let mut tiers = Vec::with_capacity(n);
        for _ in 0..n {
            let threshold = r.u128()?;
            tiers.push(FeeTier { threshold, fees: Fees { lp_bps: r.u64()?, protocol_bps: r.u64()?, creator_bps: r.u64()? } });
        }
        Some(FeeConfig { flat, tiers })
    }

    /// Tier for a market cap: below the first threshold → first tier;
    /// otherwise the highest tier whose threshold ≤ mcap. No tiers → flat.
    pub fn tier_for(&self, mcap: u128) -> Fees {
        let Some(first) = self.tiers.first() else { return self.flat };
        let mut f = first.fees;
        for t in &self.tiers {
            if t.threshold <= mcap {
                f = t.fees;
            }
        }
        f
    }

    /// Fees applicable to a curve trade.
    pub fn curve_fees(&self, c: &BondingCurve, creator_fee_configurable: bool) -> Fees {
        let mut f = self.tier_for(c.market_cap());
        if creator_fee_configurable && c.creator_fee_bps > 0 {
            f.creator_bps = c.creator_fee_bps;
        }
        if c.creator == Pubkey::default() {
            f.creator_bps = 0;
        }
        f
    }
}

fn ceil_div(a: u128, b: u128) -> u128 {
    a.div_ceil(b)
}

/// Net quote amount that goes into the curve when spending `spend` (fees
/// included). Largest `net` with `net + fee(net) <= spend`.
pub fn net_of_fees(spend: u64, fees: &Fees) -> u64 {
    let mut net = (spend as u128 * 10_000 / (10_000 + fees.total() as u128)) as u64;
    while net > 0 && net.saturating_add(fees.fee_on(net)) > spend {
        net -= 1;
    }
    net
}

/// Tokens received for spending exactly `spend` lamports (fees included).
pub fn quote_buy_exact_in(c: &BondingCurve, fees: &Fees, spend: u64) -> u64 {
    if c.complete || spend == 0 {
        return 0;
    }
    let net = net_of_fees(spend, fees) as u128;
    let out = net * c.virtual_token_reserves as u128 / (c.virtual_quote_reserves as u128 + net);
    (out as u64).min(c.real_token_reserves)
}

/// Lamports (fees included) needed to buy exactly `tokens`.
pub fn quote_buy_exact_out(c: &BondingCurve, fees: &Fees, tokens: u64) -> Option<u64> {
    let tokens = tokens.min(c.real_token_reserves);
    if tokens >= c.virtual_token_reserves {
        return None;
    }
    let cost = (tokens as u128 * c.virtual_quote_reserves as u128 / (c.virtual_token_reserves - tokens) as u128 + 1) as u64;
    Some(cost + fees.fee_on(cost))
}

/// Lamports received (after fees) for selling `tokens`.
pub fn quote_sell(c: &BondingCurve, fees: &Fees, tokens: u64) -> u64 {
    if c.complete || tokens == 0 {
        return 0;
    }
    let gross = (tokens as u128 * c.virtual_quote_reserves as u128 / (c.virtual_token_reserves as u128 + tokens as u128)) as u64;
    gross.saturating_sub(fees.fee_on(gross))
}

/// Curve state after a buy of `net` quote for `tokens` (for chained quoting
/// and the shadow executor).
pub fn apply_buy(c: &mut BondingCurve, net: u64, tokens: u64) {
    c.virtual_quote_reserves += net;
    c.real_quote_reserves += net;
    c.virtual_token_reserves -= tokens;
    c.real_token_reserves -= tokens;
}

pub fn apply_sell(c: &mut BondingCurve, gross: u64, tokens: u64) {
    c.virtual_quote_reserves -= gross;
    c.real_quote_reserves = c.real_quote_reserves.saturating_sub(gross);
    c.virtual_token_reserves += tokens;
    c.real_token_reserves += tokens;
}

/// Everything a v3 builder needs that is not derivable from the mint/user.
#[derive(Debug, Clone)]
pub struct CurveCtx {
    pub program: Pubkey,
    pub fee_program: Pubkey,
    pub mint: Pubkey,
    pub base_token_program: Pubkey,
    /// One of `PUMP_BUYBACK_FEE_RECIPIENTS` (SOL curves take the wallet itself).
    pub buyback_fee_recipient: Pubkey,
}

fn v3_accounts(ctx: &CurveCtx, user: &Pubkey) -> Vec<AccountMeta> {
    let wsol = pk::WSOL_MINT();
    let token = pk::TOKEN_PROGRAM();
    let curve = pda::pump_bonding_curve(&ctx.program, &ctx.mint);
    vec![
        AccountMeta::new_readonly(pda::pump_global(&ctx.program), false),
        AccountMeta::new_readonly(ctx.mint, false),
        AccountMeta::new_readonly(wsol, false),
        AccountMeta::new_readonly(ctx.base_token_program, false),
        AccountMeta::new_readonly(token, false),
        AccountMeta::new(curve, false),
        AccountMeta::new(pda::ata(&curve, &ctx.mint, &ctx.base_token_program), false),
        AccountMeta::new(pda::ata(&curve, &wsol, &token), false),
        AccountMeta::new(*user, true),
        AccountMeta::new(pda::ata(user, &ctx.mint, &ctx.base_token_program), false),
        AccountMeta::new(pda::ata(user, &wsol, &token), false),
        AccountMeta::new(pda::user_volume_accumulator(&ctx.program, user), false),
        AccountMeta::new_readonly(pda::pump_fee_config(&ctx.fee_program, &ctx.program), false),
        AccountMeta::new(ctx.buyback_fee_recipient, false),
        AccountMeta::new_readonly(pk::SYSTEM_PROGRAM(), false),
        AccountMeta::new_readonly(pda::event_authority(&ctx.program), false),
        AccountMeta::new_readonly(ctx.program, false),
    ]
}

/// `buy_exact_quote_in_v3(spendable_quote_in, min_tokens_out, partial_fill=false)`.
pub fn ix_buy_exact_quote_in_v3(ctx: &CurveCtx, user: &Pubkey, spend: u64, min_tokens_out: u64) -> Instruction {
    let mut data = Vec::with_capacity(25);
    data.extend_from_slice(&BUY_EXACT_QUOTE_IN_V3);
    data.extend_from_slice(&spend.to_le_bytes());
    data.extend_from_slice(&min_tokens_out.to_le_bytes());
    data.push(0); // OptionBool(false)
    Instruction { program_id: ctx.program, accounts: v3_accounts(ctx, user), data }
}

/// `sell_v3(amount, min_sol_output)`.
pub fn ix_sell_v3(ctx: &CurveCtx, user: &Pubkey, amount: u64, min_out: u64) -> Instruction {
    let mut data = Vec::with_capacity(24);
    data.extend_from_slice(&SELL_V3);
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(&min_out.to_le_bytes());
    Instruction { program_id: ctx.program, accounts: v3_accounts(ctx, user), data }
}

/// Associated Token Account `CreateIdempotent`.
pub fn ix_create_ata_idempotent(payer: &Pubkey, owner: &Pubkey, mint: &Pubkey, token_program: &Pubkey) -> Instruction {
    Instruction {
        program_id: pk::ATA_PROGRAM(),
        accounts: vec![
            AccountMeta::new(*payer, true),
            AccountMeta::new(pda::ata(owner, mint, token_program), false),
            AccountMeta::new_readonly(*owner, false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(pk::SYSTEM_PROGRAM(), false),
            AccountMeta::new_readonly(*token_program, false),
        ],
        data: vec![1],
    }
}

/// Minimum output after slippage (bps).
pub fn with_slippage_down(amount: u64, bps: u64) -> u64 {
    (amount as u128 * 10_000u128.saturating_sub(bps as u128) / 10_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve() -> BondingCurve {
        BondingCurve {
            virtual_token_reserves: 1_073_000_000_000_000,
            virtual_quote_reserves: 30_000_000_000,
            real_token_reserves: 793_100_000_000_000,
            real_quote_reserves: 0,
            token_total_supply: DEFAULT_SUPPLY,
            creator: Pubkey::new_unique(),
            ..Default::default()
        }
    }
    const F: Fees = Fees { lp_bps: 0, protocol_bps: 95, creator_bps: 30 };

    #[test]
    fn net_plus_fee_never_exceeds_spend() {
        for spend in [1u64, 2, 999, 10_000, 1_000_000, 123_456_789, 10_000_000_000] {
            let n = net_of_fees(spend, &F);
            assert!(n + F.fee_on(n) <= spend);
            assert!(n + 1 + F.fee_on(n + 1) > spend || n + 1 > spend);
        }
    }

    #[test]
    fn buy_then_sell_loses_only_fees_and_rounding() {
        let mut c = curve();
        let spend = 1_000_000_000;
        let toks = quote_buy_exact_in(&c, &F, spend);
        apply_buy(&mut c, net_of_fees(spend, &F), toks);
        let back = quote_sell(&c, &F, toks);
        assert!(back < spend);
        assert!(back as f64 > spend as f64 * 0.97, "{back}");
    }

    #[test]
    fn exact_out_covers_exact_in() {
        let c = curve();
        let toks = quote_buy_exact_in(&c, &F, 500_000_000);
        let cost = quote_buy_exact_out(&c, &F, toks).unwrap();
        assert!(cost <= 500_000_000 + 10, "{cost}");
    }

    #[test]
    fn tiers() {
        let t = |th, p| FeeTier { threshold: th, fees: Fees { lp_bps: 0, protocol_bps: p, creator_bps: 0 } };
        let fc = FeeConfig { flat: Fees::default(), tiers: vec![t(100, 1), t(200, 2), t(300, 3)] };
        assert_eq!(fc.tier_for(0).protocol_bps, 1);
        assert_eq!(fc.tier_for(250).protocol_bps, 2);
        assert_eq!(fc.tier_for(10_000).protocol_bps, 3);
    }

    #[test]
    fn v3_layout() {
        let ctx = CurveCtx {
            program: pk::PUMP_CURVE(),
            fee_program: pk::PUMP_FEES(),
            mint: Pubkey::new_unique(),
            base_token_program: pk::TOKEN_2022_PROGRAM(),
            buyback_fee_recipient: Pubkey::new_unique(),
        };
        let u = Pubkey::new_unique();
        let ix = ix_buy_exact_quote_in_v3(&ctx, &u, 7, 9);
        assert_eq!(ix.accounts.len(), 17);
        assert_eq!(ix.data.len(), 25);
        assert!(ix.accounts[8].is_signer && ix.accounts[8].pubkey == u);
        let spec = crate::tables::lookup(mirror_common::types::Venue::PumpCurve, &ix.data, 17).unwrap();
        assert_eq!(spec.name, "buy_exact_quote_in_v3");
        assert_eq!(crate::tables::read_args(spec, &ix.data), Some((7, 9, 0)));
        assert_eq!(ix_sell_v3(&ctx, &u, 1, 2).data.len(), 24);
    }
}
