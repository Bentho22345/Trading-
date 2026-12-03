//! State plane (spec §5.3): everything the hot path reads, kept in memory
//! and updated by account streams. Nothing here does I/O. Readers take
//! short, uncontended locks (DashMap shards / RwLock reads).
//!
//! * LeaderState — each leader's SOL, WSOL and token balances, plus their
//!   token-account → mint map (raw decoder direction resolution).
//! * MyState     — the same for our wallet.
//! * PoolState   — pump curves, PumpSwap pools + vault reserves, fee configs.
//! * ChainState  — tip slot, latest blockhash, priority-fee estimate.
//! * AltCache    — address lookup tables seen in leader transactions.
use dashmap::DashMap;
use mirror_common::ids::pk;
use mirror_common::Pubkey;
use mirror_venues::bytes;
use mirror_venues::pump::{BondingCurve, FeeConfig};
use mirror_venues::pumpswap::{GlobalConfig, Pool, Reserves};
use parking_lot::RwLock;
use solana_sdk::hash::Hash;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// One account write from a stream (gRPC account update, WS accountNotification).
#[derive(Debug, Clone)]
pub struct AccountUpdate {
    pub pubkey: Pubkey,
    pub owner: Pubkey,
    pub lamports: u64,
    pub data: Vec<u8>,
    pub slot: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletState {
    pub sol: u64,
    pub wsol: u64,
    /// mint → total amount across token accounts.
    pub tokens: HashMap<Pubkey, u64>,
    /// token account → (mint, amount).
    pub accounts: HashMap<Pubkey, (Pubkey, u64)>,
    pub slot: u64,
}

impl WalletState {
    fn set_token_account(&mut self, acct: Pubkey, mint: Pubkey, amount: u64, slot: u64) {
        if let Some((old_mint, old_amt)) = self.accounts.insert(acct, (mint, amount)) {
            self.sub(old_mint, old_amt);
        }
        self.add(mint, amount);
        self.slot = self.slot.max(slot);
    }
    fn remove_token_account(&mut self, acct: &Pubkey) {
        if let Some((mint, amt)) = self.accounts.remove(acct) {
            self.sub(mint, amt);
        }
    }
    fn add(&mut self, mint: Pubkey, amt: u64) {
        if mint == pk::WSOL_MINT() {
            self.wsol += amt;
        } else {
            *self.tokens.entry(mint).or_default() += amt;
        }
    }
    fn sub(&mut self, mint: Pubkey, amt: u64) {
        if mint == pk::WSOL_MINT() {
            self.wsol = self.wsol.saturating_sub(amt);
        } else if let Some(v) = self.tokens.get_mut(&mint) {
            *v = v.saturating_sub(amt);
            if *v == 0 {
                self.tokens.remove(&mint);
            }
        }
    }
    pub fn token(&self, mint: &Pubkey) -> u64 {
        self.tokens.get(mint).copied().unwrap_or(0)
    }
    pub fn mint_of(&self, acct: &Pubkey) -> Option<Pubkey> {
        self.accounts.get(acct).map(|(m, _)| *m)
    }
}

#[derive(Debug, Clone)]
pub struct CurveEntry {
    pub curve: BondingCurve,
    pub slot: u64,
}

#[derive(Debug, Clone)]
pub struct AmmEntry {
    pub pool: Pool,
    pub base_reserve: Option<u64>,
    pub quote_reserve: Option<u64>,
    pub slot: u64,
}

impl AmmEntry {
    pub fn reserves(&self) -> Option<Reserves> {
        Some(Reserves { base: self.base_reserve?, quote_account: self.quote_reserve? })
    }
}

#[derive(Debug, Default)]
pub struct PoolState {
    pub curves: DashMap<Pubkey, CurveEntry>,
    pub amm: DashMap<Pubkey, AmmEntry>,
    /// vault token account → (pool, is_base)
    vaults: DashMap<Pubkey, (Pubkey, bool)>,
    pub curve_fee_config: RwLock<Option<FeeConfig>>,
    pub amm_fee_config: RwLock<Option<FeeConfig>>,
    pub amm_global: RwLock<Option<GlobalConfig>>,
    /// mint → (decimals, supply, token program)
    pub mints: DashMap<Pubkey, (u8, u64, Pubkey)>,
}

#[derive(Debug, Default)]
pub struct ChainState {
    pub slot: AtomicU64,
    blockhash: RwLock<Option<(Hash, u64)>>,
    pub priority_fee_micro_lamports: AtomicU64,
}

impl ChainState {
    pub fn set_slot(&self, s: u64) {
        self.slot.fetch_max(s, Ordering::Relaxed);
    }
    pub fn slot(&self) -> u64 {
        self.slot.load(Ordering::Relaxed)
    }
    pub fn set_blockhash(&self, h: Hash, slot: u64) {
        let mut g = self.blockhash.write();
        if g.map(|(_, s)| slot >= s).unwrap_or(true) {
            *g = Some((h, slot));
        }
    }
    /// Latest blockhash and the slot it was observed at.
    pub fn blockhash(&self) -> Option<(Hash, u64)> {
        *self.blockhash.read()
    }
    /// A blockhash is valid for ~150 slots; refuse ones older than `max_age`.
    pub fn fresh_blockhash(&self, max_age_slots: u64) -> Option<Hash> {
        let (h, s) = self.blockhash()?;
        (self.slot().saturating_sub(s) <= max_age_slots).then_some(h)
    }
}

/// Address lookup table account: 56-byte header, then 32-byte addresses.
pub const ALT_HEADER: usize = 56;

#[derive(Debug, Default)]
pub struct AltCache {
    tables: DashMap<Pubkey, Arc<Vec<Pubkey>>>,
}

impl AltCache {
    pub fn insert_raw(&self, table: Pubkey, data: &[u8]) -> bool {
        if data.len() < ALT_HEADER || u32::from_le_bytes(data[0..4].try_into().unwrap()) != 1 {
            return false;
        }
        let addrs = data[ALT_HEADER..].chunks_exact(32).map(|c| Pubkey::try_from(c).unwrap()).collect();
        self.tables.insert(table, Arc::new(addrs));
        true
    }
    pub fn get(&self, table: &Pubkey) -> Option<Arc<Vec<Pubkey>>> {
        self.tables.get(table).map(|v| v.clone())
    }
    pub fn len(&self) -> usize {
        self.tables.len()
    }
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }
}

/// What an update changed (for metrics / triggering re-quotes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    LeaderSol(Pubkey),
    LeaderToken(Pubkey),
    MySol,
    MyToken,
    Curve(Pubkey),
    AmmPool(Pubkey),
    AmmReserve(Pubkey),
    FeeConfig,
    AmmGlobal,
    Mint(Pubkey),
    Alt(Pubkey),
    Ignored,
}

#[derive(Debug)]
pub struct State {
    pub leaders: DashMap<Pubkey, WalletState>,
    pub me: RwLock<WalletState>,
    pub my_pubkey: Pubkey,
    pub pools: PoolState,
    pub chain: ChainState,
    pub alts: AltCache,
    curve_fee_config_addr: Pubkey,
    amm_fee_config_addr: Pubkey,
    amm_global_addr: Pubkey,
    pump_curve: Pubkey,
    pump_amm: Pubkey,
}

impl State {
    pub fn new(my_pubkey: Pubkey, leaders: impl IntoIterator<Item = Pubkey>, progs: &mirror_venues::Programs) -> Self {
        let s = State {
            leaders: DashMap::new(),
            me: RwLock::new(WalletState::default()),
            my_pubkey,
            pools: PoolState::default(),
            chain: ChainState::default(),
            alts: AltCache::default(),
            curve_fee_config_addr: mirror_venues::pda::pump_fee_config(&progs.pump_fees, &progs.pump_curve),
            amm_fee_config_addr: mirror_venues::pda::pump_fee_config(&progs.pump_fees, &progs.pump_amm),
            amm_global_addr: mirror_venues::pda::pump_amm_global_config(&progs.pump_amm),
            pump_curve: progs.pump_curve,
            pump_amm: progs.pump_amm,
        };
        for l in leaders {
            s.leaders.insert(l, WalletState::default());
        }
        s
    }

    pub fn add_leader(&self, l: Pubkey) {
        self.leaders.entry(l).or_default();
    }
    pub fn remove_leader(&self, l: &Pubkey) {
        self.leaders.remove(l);
    }

    /// Fixed accounts to subscribe to (singletons + wallets).
    pub fn static_accounts(&self) -> Vec<Pubkey> {
        let mut v = vec![self.my_pubkey, self.curve_fee_config_addr, self.amm_fee_config_addr, self.amm_global_addr];
        v.extend(self.leaders.iter().map(|e| *e.key()));
        v
    }
    /// Owners whose token accounts must be streamed (memcmp owner @32).
    pub fn token_owners(&self) -> Vec<Pubkey> {
        let mut v = vec![self.my_pubkey];
        v.extend(self.leaders.iter().map(|e| *e.key()));
        v
    }
    /// Pool-related accounts to stream for venues we can quote locally.
    pub fn pool_accounts(&self) -> Vec<Pubkey> {
        let mut v: Vec<Pubkey> = self.pools.curves.iter().map(|e| *e.key()).collect();
        for e in self.pools.amm.iter() {
            v.push(*e.key());
            v.push(e.pool.pool_base_token_account);
            v.push(e.pool.pool_quote_token_account);
        }
        v
    }

    /// Register a PumpSwap pool so its vault updates are routed to it.
    pub fn track_amm_pool(&self, addr: Pubkey, pool: Pool, slot: u64) {
        self.pools.vaults.insert(pool.pool_base_token_account, (addr, true));
        self.pools.vaults.insert(pool.pool_quote_token_account, (addr, false));
        self.pools
            .amm
            .entry(addr)
            .and_modify(|e| {
                if slot >= e.slot {
                    e.pool = pool.clone();
                    e.slot = slot;
                }
            })
            .or_insert(AmmEntry { pool, base_reserve: None, quote_reserve: None, slot });
    }

    pub fn apply(&self, u: &AccountUpdate) -> Applied {
        self.chain.set_slot(u.slot);
        let o = &u.owner;
        if *o == pk::TOKEN_PROGRAM() || *o == pk::TOKEN_2022_PROGRAM() {
            return self.apply_token(u);
        }
        if *o == pk::SYSTEM_PROGRAM() || u.data.is_empty() {
            if u.pubkey == self.my_pubkey {
                let mut me = self.me.write();
                me.sol = u.lamports;
                me.slot = me.slot.max(u.slot);
                return Applied::MySol;
            }
            if let Some(mut l) = self.leaders.get_mut(&u.pubkey) {
                l.sol = u.lamports;
                l.slot = l.slot.max(u.slot);
                return Applied::LeaderSol(u.pubkey);
            }
            return Applied::Ignored;
        }
        if *o == self.pump_curve {
            if let Some(c) = BondingCurve::parse(&u.data) {
                self.pools
                    .curves
                    .entry(u.pubkey)
                    .and_modify(|e| {
                        if u.slot >= e.slot {
                            e.curve = c.clone();
                            e.slot = u.slot;
                        }
                    })
                    .or_insert(CurveEntry { curve: c, slot: u.slot });
                return Applied::Curve(u.pubkey);
            }
            return Applied::Ignored;
        }
        if *o == self.pump_amm {
            if u.pubkey == self.amm_global_addr {
                if let Some(g) = GlobalConfig::parse(&u.data) {
                    *self.pools.amm_global.write() = Some(g);
                    return Applied::AmmGlobal;
                }
            } else if let Some(p) = Pool::parse(&u.data) {
                self.track_amm_pool(u.pubkey, p, u.slot);
                return Applied::AmmPool(u.pubkey);
            }
            return Applied::Ignored;
        }
        if u.pubkey == self.curve_fee_config_addr || u.pubkey == self.amm_fee_config_addr {
            if let Some(fc) = FeeConfig::parse(&u.data) {
                let slot = if u.pubkey == self.curve_fee_config_addr { &self.pools.curve_fee_config } else { &self.pools.amm_fee_config };
                *slot.write() = Some(fc);
                return Applied::FeeConfig;
            }
        }
        if *o == alt_program() && self.alts.insert_raw(u.pubkey, &u.data) {
            return Applied::Alt(u.pubkey);
        }
        Applied::Ignored
    }

    fn apply_token(&self, u: &AccountUpdate) -> Applied {
        // Mint accounts (82 bytes for SPL; Token-2022 mints carry extensions
        // but token accounts are ≥165 with account type byte 2 at 165).
        let is_token_account = u.data.len() == 165 || (u.data.len() > 165 && u.data[165] == 2);
        if !is_token_account {
            if let Some((supply, dec)) = bytes::mint_supply_decimals(&u.data) {
                if u.data.len() == 82 || (u.data.len() > 165 && u.data[165] == 1) {
                    self.pools.mints.insert(u.pubkey, (dec, supply, u.owner));
                    return Applied::Mint(u.pubkey);
                }
            }
            return Applied::Ignored;
        }
        let closed = u.lamports == 0;
        let (Some(mint), Some(owner), Some(amount)) = (bytes::token_account_mint(&u.data), bytes::token_account_owner(&u.data), bytes::token_account_amount(&u.data)) else {
            return Applied::Ignored;
        };
        if let Some(v) = self.pools.vaults.get(&u.pubkey) {
            let (pool, is_base) = *v;
            drop(v);
            if let Some(mut e) = self.pools.amm.get_mut(&pool) {
                if is_base {
                    e.base_reserve = Some(amount)
                } else {
                    e.quote_reserve = Some(amount)
                }
                e.slot = e.slot.max(u.slot);
            }
            return Applied::AmmReserve(pool);
        }
        if owner == self.my_pubkey {
            let mut me = self.me.write();
            if closed {
                me.remove_token_account(&u.pubkey)
            } else {
                me.set_token_account(u.pubkey, mint, amount, u.slot)
            }
            return Applied::MyToken;
        }
        if let Some(mut l) = self.leaders.get_mut(&owner) {
            if closed {
                l.remove_token_account(&u.pubkey)
            } else {
                l.set_token_account(u.pubkey, mint, amount, u.slot)
            }
            return Applied::LeaderToken(owner);
        }
        Applied::Ignored
    }

    /// Resolver for `decode_raw`: token account → mint, for a leader.
    pub fn leader_token_mint(&self, leader: &Pubkey, acct: &Pubkey) -> Option<Pubkey> {
        self.leaders.get(leader).and_then(|l| l.mint_of(acct))
    }

    pub fn leader(&self, l: &Pubkey) -> Option<WalletState> {
        self.leaders.get(l).map(|w| w.clone())
    }

    pub fn curve_for_mint(&self, progs: &mirror_venues::Programs, mint: &Pubkey) -> Option<CurveEntry> {
        let addr = mirror_venues::pda::pump_bonding_curve(&progs.pump_curve, mint);
        self.pools.curves.get(&addr).map(|e| e.clone())
    }
}

pub fn alt_program() -> Pubkey {
    // Verified on-chain 2026-12-02 (executable).
    "AddressLookupTab1e1111111111111111111111111".parse().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn snap(name: &str) -> (Pubkey, Vec<u8>, u64) {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/accounts").join(format!("{name}.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let val = &v["result"]["value"];
        let data = base64::engine::general_purpose::STANDARD.decode(val["data"][0].as_str().unwrap()).unwrap();
        (val["owner"].as_str().unwrap().parse().unwrap(), data, val["lamports"].as_u64().unwrap())
    }

    fn token_acct(mint: &Pubkey, owner: &Pubkey, amount: u64) -> Vec<u8> {
        let mut d = vec![0u8; 165];
        d[0..32].copy_from_slice(mint.as_ref());
        d[32..64].copy_from_slice(owner.as_ref());
        d[64..72].copy_from_slice(&amount.to_le_bytes());
        d[108] = 1; // initialized
        d
    }

    #[test]
    fn wallets_and_tokens() {
        let (me, leader) = (Pubkey::new_unique(), Pubkey::new_unique());
        let s = State::new(me, [leader], &mirror_venues::Programs::mainnet());
        let mint = Pubkey::new_unique();
        let acct = Pubkey::new_unique();
        let tp = pk::TOKEN_PROGRAM();
        assert_eq!(s.apply(&AccountUpdate { pubkey: leader, owner: pk::SYSTEM_PROGRAM(), lamports: 5, data: vec![], slot: 1 }), Applied::LeaderSol(leader));
        s.apply(&AccountUpdate { pubkey: acct, owner: tp, lamports: 2_039_280, data: token_acct(&mint, &leader, 100), slot: 2 });
        s.apply(&AccountUpdate { pubkey: acct, owner: tp, lamports: 2_039_280, data: token_acct(&mint, &leader, 40), slot: 3 });
        let w = s.leader(&leader).unwrap();
        assert_eq!((w.sol, w.token(&mint)), (5, 40));
        assert_eq!(s.leader_token_mint(&leader, &acct), Some(mint));
        let wsol_acct = Pubkey::new_unique();
        s.apply(&AccountUpdate { pubkey: wsol_acct, owner: tp, lamports: 1, data: token_acct(&pk::WSOL_MINT(), &me, 7), slot: 4 });
        assert_eq!(s.me.read().wsol, 7);
        s.apply(&AccountUpdate { pubkey: acct, owner: tp, lamports: 0, data: token_acct(&mint, &leader, 40), slot: 5 });
        assert_eq!(s.leader(&leader).unwrap().token(&mint), 0);
        assert_eq!(s.chain.slot(), 5);
    }

    #[test]
    fn real_snapshots() {
        let progs = mirror_venues::Programs::mainnet();
        let s = State::new(Pubkey::new_unique(), [], &progs);
        let (o, d, l) = snap("curve_5J8nkvmq");
        let curve: Pubkey = "5J8nkvmqvFyVm1Xw1k6s541xYxYi76rA8q6HYQc5neCu".parse().unwrap();
        assert_eq!(s.apply(&AccountUpdate { pubkey: curve, owner: o, lamports: l, data: d, slot: 10 }), Applied::Curve(curve));
        let (o, d, l) = snap("pumpswap_pool_GkDAvFBy");
        let pool: Pubkey = "GkDAvFByDbL4JGQiWr4CJsFaKLa1beBcvgkDPwq7Y59A".parse().unwrap();
        assert_eq!(s.apply(&AccountUpdate { pubkey: pool, owner: o, lamports: l, data: d, slot: 10 }), Applied::AmmPool(pool));
        let e = s.pools.amm.get(&pool).unwrap().clone();
        let vault = e.pool.pool_base_token_account;
        let r = s.apply(&AccountUpdate { pubkey: vault, owner: pk::TOKEN_PROGRAM(), lamports: 1, data: token_acct(&e.pool.base_mint, &Pubkey::new_unique(), 999), slot: 11 });
        assert_eq!(r, Applied::AmmReserve(pool));
        assert_eq!(s.pools.amm.get(&pool).unwrap().base_reserve, Some(999));
        for (n, addr) in [("pump_fee_config", "8Wf5TiAheLUqBrKXeYg2JtAFFMWtKdG2BSFgqUcPVwTt"), ("amm_fee_config", "5PHirr8joyTMp9JMm6nW7hNDVyEYdkzDqazxPD7RaTjx")] {
            let (o, d, l) = snap(n);
            assert_eq!(s.apply(&AccountUpdate { pubkey: addr.parse().unwrap(), owner: o, lamports: l, data: d, slot: 12 }), Applied::FeeConfig);
        }
        assert!(s.pools.curve_fee_config.read().is_some() && s.pools.amm_fee_config.read().is_some());
        let (o, d, l) = snap("amm_global_config");
        assert_eq!(s.apply(&AccountUpdate { pubkey: "ADyA8hdefvWN2dbGGWFotbzWxrAvLW83WG6QCVXvJKqw".parse().unwrap(), owner: o, lamports: l, data: d, slot: 12 }), Applied::AmmGlobal);
        let (o, d, l) = snap("alt_BZ3iJri9");
        let alt: Pubkey = "BZ3iJri9NWoZyhUix6LzRo2HFXady9KJdagYfQvTwh42".parse().unwrap();
        assert_eq!(s.apply(&AccountUpdate { pubkey: alt, owner: o, lamports: l, data: d, slot: 12 }), Applied::Alt(alt));
        assert_eq!(s.alts.get(&alt).unwrap().len(), 247);
    }

    #[test]
    fn alt_resolution_matches_rpc_loaded_addresses() {
        // fixtures/raydium_cpmm/4FK7zWqwKjJJgrhW.json uses this ALT; the RPC's
        // loadedAddresses must equal our resolution.
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/raydium_cpmm/4FK7zWqwKjJJgrhW.json");
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let tx = mirror_common::tx::TxView::from_rpc_json(&v).unwrap();
        let s = State::new(Pubkey::new_unique(), [], &mirror_venues::Programs::mainnet());
        for (n, a) in [
            ("alt_BZ3iJri9", "BZ3iJri9NWoZyhUix6LzRo2HFXady9KJdagYfQvTwh42"),
            ("alt_DPQc8vZa", "DPQc8vZaqgnGBuTxgYLK5Dbbk8D1qKzZc1RB2Ra63cKX"),
            ("alt_CUZQhwZP", "CUZQhwZPc6YiH1zwCKn1h5fwM47PUBnNkydoFWxm7KfY"),
        ] {
            let (o, d, l) = snap(n);
            s.apply(&AccountUpdate { pubkey: a.parse().unwrap(), owner: o, lamports: l, data: d, slot: 1 });
        }
        let mut raw = tx.without_meta();
        raw.account_keys.truncate(raw.num_static_keys);
        raw.alts_resolved = false;
        assert!(raw.resolve_alts(|t| s.alts.get(t).map(|a| a.as_ref().clone())));
        assert_eq!(raw.account_keys, tx.account_keys);
    }
}
