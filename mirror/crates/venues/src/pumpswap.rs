//! PumpSwap AMM: layouts, constant-product quotes and the native v2 builders
//! (`buy_exact_quote_in_v2`, `sell_v2`) with WSOL wrap/unwrap.
//!
//! Layouts and account order: `idl/pump/pump_amm.json` (pump-sdk 4.3.1).
//! v2 instructions are for non-cashback pools; cashback pools → Jupiter.
use crate::bytes::Reader;
use crate::pda;
use crate::pump::{ix_create_ata_idempotent, FeeConfig, Fees};
use mirror_common::ids::pk;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;

pub const POOL_DISC: [u8; 8] = [241, 154, 109, 4, 17, 177, 109, 188];
pub const GLOBAL_CONFIG_DISC: [u8; 8] = [149, 8, 156, 202, 160, 252, 176, 217];
pub const BUY_EXACT_QUOTE_IN_V2: [u8; 8] = [194, 171, 28, 70, 104, 77, 91, 47];
pub const SELL_V2: [u8; 8] = [93, 246, 130, 60, 231, 233, 64, 178];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pool {
    pub index: u16,
    pub creator: Pubkey,
    pub base_mint: Pubkey,
    pub quote_mint: Pubkey,
    pub pool_base_token_account: Pubkey,
    pub pool_quote_token_account: Pubkey,
    pub coin_creator: Pubkey,
    pub is_mayhem_mode: bool,
    pub is_cashback_coin: bool,
    pub virtual_quote_reserves: i128,
    pub creator_fee_bps: u64,
    pub protocol_fees: u64,
    pub creator_fees: u64,
}

impl Pool {
    /// Native builders support pools quoted in WSOL. Some pools are inverted
    /// (base = WSOL, quote = memecoin; seen on mainnet 2026-12-02): those
    /// must go through the Jupiter fallback.
    pub fn native_supported(&self) -> bool {
        self.quote_mint == pk::WSOL_MINT() && self.base_mint != pk::WSOL_MINT() && !self.is_cashback_coin
    }
    /// The non-SOL mint of the pool, whichever side it is on.
    pub fn memecoin(&self) -> Pubkey {
        if self.base_mint == pk::WSOL_MINT() {
            self.quote_mint
        } else {
            self.base_mint
        }
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 8 || data[..8] != POOL_DISC {
            return None;
        }
        let mut r = Reader::new(data, 8);
        let _bump = r.u8()?;
        let mut p = Pool { index: r.u16()?, creator: r.pubkey()?, base_mint: r.pubkey()?, quote_mint: r.pubkey()?, ..Default::default() };
        let _lp_mint = r.pubkey()?;
        p.pool_base_token_account = r.pubkey()?;
        p.pool_quote_token_account = r.pubkey()?;
        let _lp_supply = r.u64()?;
        // Fields below were added over time; tolerate shorter accounts.
        macro_rules! opt {
            ($e:expr) => {
                match $e {
                    Some(v) => v,
                    None => return Some(p),
                }
            };
        }
        p.coin_creator = opt!(r.pubkey());
        p.is_mayhem_mode = opt!(r.bool());
        p.is_cashback_coin = opt!(r.bool());
        p.virtual_quote_reserves = opt!(r.i128());
        p.creator_fee_bps = opt!(r.u64());
        let _can_edit = opt!(r.bool());
        let _holder_reward = opt!(r.bool());
        p.protocol_fees = opt!(r.u64());
        p.creator_fees = opt!(r.u64());
        Some(p)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlobalConfig {
    pub lp_fee_bps: u64,
    pub protocol_fee_bps: u64,
    pub disable_flags: u8,
    pub coin_creator_fee_bps: u64,
    pub is_cashback_enabled: bool,
    pub buyback_fee_recipients: Vec<Pubkey>,
    pub creator_fee_configurable: bool,
}

impl GlobalConfig {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 8 || data[..8] != GLOBAL_CONFIG_DISC {
            return None;
        }
        let mut r = Reader::new(data, 8);
        let _admin = r.pubkey()?;
        let mut g = GlobalConfig { lp_fee_bps: r.u64()?, protocol_fee_bps: r.u64()?, disable_flags: r.u8()?, ..Default::default() };
        for _ in 0..8 {
            r.pubkey()?;
        }
        g.coin_creator_fee_bps = r.u64()?;
        r.take(32 * 3)?; // admin_set_coin_creator_authority, whitelist_pda, reserved_fee_recipient
        let _mayhem = r.bool()?;
        r.take(32 * 7)?;
        g.is_cashback_enabled = r.bool()?;
        for _ in 0..8 {
            let k = r.pubkey()?;
            if k != Pubkey::default() {
                g.buyback_fee_recipients.push(k);
            }
        }
        let _buyback_bps = r.u64()?;
        let _boost_authority = r.pubkey()?;
        let _boost_enabled = r.bool()?;
        g.creator_fee_configurable = r.bool().unwrap_or(false);
        Some(g)
    }
    pub fn flat_fees(&self) -> Fees {
        Fees { lp_bps: self.lp_fee_bps, protocol_bps: self.protocol_fee_bps, creator_bps: self.coin_creator_fee_bps }
    }
}

/// Live reserves (from the pool's token accounts, streamed into PoolState).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reserves {
    pub base: u64,
    /// Raw amount of the pool quote token account.
    pub quote_account: u64,
}

impl Reserves {
    /// Pricing quote reserve: token account + virtual reserves.
    pub fn quote_for_pricing(&self, p: &Pool) -> u128 {
        (self.quote_account as i128 + p.virtual_quote_reserves).max(0) as u128
    }
    /// Quote actually withdrawable (accrued fee buckets are not).
    pub fn quote_available(&self, p: &Pool) -> u64 {
        self.quote_account.saturating_sub(p.protocol_fees).saturating_sub(p.creator_fees)
    }
}

/// Fees for a pool trade: FeeConfig tier by market cap if present, else
/// GlobalConfig flat fees; creator fee only with a coin creator.
pub fn pool_fees(p: &Pool, r: &Reserves, base_supply: u64, fc: Option<&FeeConfig>, g: &GlobalConfig) -> Fees {
    let mut f = match fc {
        Some(fc) if r.base > 0 => fc.tier_for(r.quote_for_pricing(p) * base_supply as u128 / r.base as u128),
        _ => g.flat_fees(),
    };
    if g.creator_fee_configurable && p.creator_fee_bps > 0 {
        f.creator_bps = p.creator_fee_bps;
    }
    if p.coin_creator == Pubkey::default() {
        f.creator_bps = 0;
    }
    f
}

/// Base tokens received for spending exactly `spend` quote (fees included).
pub fn quote_buy_exact_in(p: &Pool, r: &Reserves, f: &Fees, spend: u64) -> u64 {
    let net = crate::pump::net_of_fees(spend, f) as u128;
    let qr = r.quote_for_pricing(p);
    if qr == 0 {
        return 0;
    }
    (r.base as u128 * net / (qr + net)) as u64
}

/// Quote (fees included) to buy exactly `base`.
pub fn quote_buy_exact_out(p: &Pool, r: &Reserves, f: &Fees, base: u64) -> Option<u64> {
    if base >= r.base {
        return None;
    }
    let qr = r.quote_for_pricing(p);
    let raw = (qr * base as u128).div_ceil((r.base - base) as u128) as u64;
    Some(raw + f.fee_on(raw))
}

/// Quote received (after fees) for selling `base`.
pub fn quote_sell(p: &Pool, r: &Reserves, f: &Fees, base: u64) -> u64 {
    let qr = r.quote_for_pricing(p);
    let gross = (qr * base as u128 / (r.base as u128 + base as u128)) as u64;
    gross.min(r.quote_available(p)).saturating_sub(f.fee_on(gross))
}

#[derive(Debug, Clone)]
pub struct PoolCtx {
    pub program: Pubkey,
    pub fee_program: Pubkey,
    pub pool_address: Pubkey,
    pub pool: Pool,
    pub base_token_program: Pubkey,
    pub quote_token_program: Pubkey,
    /// A wallet from `GlobalConfig.buyback_fee_recipients`; the instruction
    /// takes its ATA for the quote mint.
    pub buyback_wallet: Pubkey,
}

fn v2_accounts(c: &PoolCtx, user: &Pubkey) -> Vec<AccountMeta> {
    let p = &c.pool;
    vec![
        AccountMeta::new(c.pool_address, false),
        AccountMeta::new(*user, true),
        AccountMeta::new_readonly(pda::pump_amm_global_config(&c.program), false),
        AccountMeta::new_readonly(p.base_mint, false),
        AccountMeta::new_readonly(p.quote_mint, false),
        AccountMeta::new(pda::ata(user, &p.base_mint, &c.base_token_program), false),
        AccountMeta::new(pda::ata(user, &p.quote_mint, &c.quote_token_program), false),
        AccountMeta::new(p.pool_base_token_account, false),
        AccountMeta::new(p.pool_quote_token_account, false),
        AccountMeta::new_readonly(c.base_token_program, false),
        AccountMeta::new_readonly(c.quote_token_program, false),
        AccountMeta::new_readonly(pk::SYSTEM_PROGRAM(), false),
        AccountMeta::new(pda::user_volume_accumulator(&c.program, user), false),
        AccountMeta::new_readonly(pda::pump_fee_config(&c.fee_program, &c.program), false),
        AccountMeta::new(pda::ata(&c.buyback_wallet, &p.quote_mint, &c.quote_token_program), false),
        AccountMeta::new_readonly(pda::event_authority(&c.program), false),
        AccountMeta::new_readonly(c.program, false),
    ]
}

fn system_transfer(from: &Pubkey, to: &Pubkey, lamports: u64) -> Instruction {
    let mut data = 2u32.to_le_bytes().to_vec();
    data.extend_from_slice(&lamports.to_le_bytes());
    Instruction { program_id: pk::SYSTEM_PROGRAM(), accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)], data }
}

fn sync_native(account: &Pubkey) -> Instruction {
    Instruction { program_id: pk::TOKEN_PROGRAM(), accounts: vec![AccountMeta::new(*account, false)], data: vec![17] }
}

fn close_account(account: &Pubkey, owner: &Pubkey) -> Instruction {
    Instruction { program_id: pk::TOKEN_PROGRAM(), accounts: vec![AccountMeta::new(*account, false), AccountMeta::new(*owner, false), AccountMeta::new_readonly(*owner, true)], data: vec![9] }
}

/// Full instruction list for a buy: create base ATA, wrap SOL, buy, unwrap.
/// None if the pool is not natively supported (see `Pool::native_supported`).
pub fn build_buy(c: &PoolCtx, user: &Pubkey, spend: u64, min_base_out: u64) -> Option<Vec<Instruction>> {
    let p = &c.pool;
    if !p.native_supported() {
        return None;
    }
    let wsol_ata = pda::ata(user, &p.quote_mint, &c.quote_token_program);
    let mut data = BUY_EXACT_QUOTE_IN_V2.to_vec();
    data.extend_from_slice(&spend.to_le_bytes());
    data.extend_from_slice(&min_base_out.to_le_bytes());
    Some(vec![
        ix_create_ata_idempotent(user, user, &p.base_mint, &c.base_token_program),
        ix_create_ata_idempotent(user, user, &p.quote_mint, &c.quote_token_program),
        system_transfer(user, &wsol_ata, spend),
        sync_native(&wsol_ata),
        Instruction { program_id: c.program, accounts: v2_accounts(c, user), data },
        close_account(&wsol_ata, user),
    ])
}

/// Full instruction list for a sell: ensure WSOL ATA, sell, unwrap.
pub fn build_sell(c: &PoolCtx, user: &Pubkey, base_in: u64, min_quote_out: u64) -> Option<Vec<Instruction>> {
    let p = &c.pool;
    if !p.native_supported() {
        return None;
    }
    let wsol_ata = pda::ata(user, &p.quote_mint, &c.quote_token_program);
    let mut data = SELL_V2.to_vec();
    data.extend_from_slice(&base_in.to_le_bytes());
    data.extend_from_slice(&min_quote_out.to_le_bytes());
    Some(vec![ix_create_ata_idempotent(user, user, &p.quote_mint, &c.quote_token_program), Instruction { program_id: c.program, accounts: v2_accounts(c, user), data }, close_account(&wsol_ata, user)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> Pool {
        Pool { base_mint: Pubkey::new_unique(), quote_mint: pk::WSOL_MINT(), coin_creator: Pubkey::new_unique(), ..Default::default() }
    }

    #[test]
    fn quotes_consistent() {
        let p = pool();
        let r = Reserves { base: 200_000_000_000_000, quote_account: 85_000_000_000 };
        let f = Fees { lp_bps: 20, protocol_bps: 5, creator_bps: 5 };
        let out = quote_buy_exact_in(&p, &r, &f, 1_000_000_000);
        let cost = quote_buy_exact_out(&p, &r, &f, out).unwrap();
        assert!(cost <= 1_000_000_000 + 2, "{cost}");
        let back = quote_sell(&p, &r, &f, out);
        assert!(back < 1_000_000_000 && back > 960_000_000, "{back}"); // impact counted twice (unapplied buy)
    }

    #[test]
    fn fee_buckets_cap_sell() {
        let mut p = pool();
        p.virtual_quote_reserves = 1_000_000_000_000;
        p.protocol_fees = 900;
        let r = Reserves { base: 1_000, quote_account: 1_000 };
        assert!(quote_sell(&p, &r, &Fees::default(), 1_000_000) <= 100);
    }

    #[test]
    fn buy_layout_matches_table() {
        let c = PoolCtx {
            program: pk::PUMP_AMM(),
            fee_program: pk::PUMP_FEES(),
            pool_address: Pubkey::new_unique(),
            pool: pool(),
            base_token_program: pk::TOKEN_2022_PROGRAM(),
            quote_token_program: pk::TOKEN_PROGRAM(),
            buyback_wallet: Pubkey::new_unique(),
        };
        let ixs = build_buy(&c, &Pubkey::new_unique(), 5, 6).unwrap();
        let swap = &ixs[4];
        assert_eq!(swap.accounts.len(), 17);
        let spec = crate::tables::lookup(mirror_common::types::Venue::PumpSwap, &swap.data, 17).unwrap();
        assert_eq!(spec.name, "buy_exact_quote_in_v2");
        assert_eq!(swap.accounts[spec.base_token_program_idx.unwrap()].pubkey, pk::TOKEN_2022_PROGRAM());
        assert_eq!(build_sell(&c, &Pubkey::new_unique(), 1, 1).unwrap()[1].data.len(), 24);
        let mut inv = c.clone();
        std::mem::swap(&mut inv.pool.base_mint, &mut inv.pool.quote_mint);
        assert!(build_buy(&inv, &Pubkey::new_unique(), 5, 6).is_none());
    }
}
