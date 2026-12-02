//! Parse real mainnet account snapshots (fixtures/accounts, fetched
//! 2026-12-02 via getAccountInfo) with our layouts.
use base64::Engine;
use mirror_common::ids;
use mirror_venues::{pump, pumpswap};
use std::str::FromStr;

fn data(name: &str) -> Vec<u8> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/accounts").join(format!("{name}.json"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    base64::engine::general_purpose::STANDARD.decode(v["result"]["value"]["data"][0].as_str().unwrap()).unwrap()
}

#[test]
fn bonding_curve() {
    let c = pump::BondingCurve::parse(&data("curve_5J8nkvmq")).unwrap();
    assert!(c.virtual_token_reserves > c.real_token_reserves);
    assert!(c.virtual_quote_reserves > 0);
    assert_eq!(c.token_total_supply, pump::DEFAULT_SUPPLY);
    assert!(c.is_sol_curve(), "{:?}", c.quote_mint_raw);
    assert!(c.market_cap() > 0);
}

#[test]
fn fee_configs() {
    for n in ["pump_fee_config", "amm_fee_config"] {
        let fc = pump::FeeConfig::parse(&data(n)).unwrap();
        assert!(!fc.tiers.is_empty(), "{n}");
        let mut last = 0u128;
        for t in &fc.tiers {
            assert!(t.threshold >= last, "{n}: thresholds ascending");
            last = t.threshold;
            assert!(t.fees.total() < 1_000, "{n}: total fee < 10%: {:?}", t.fees);
        }
        println!("{n}: flat {:?}, {} tiers, first {:?}, last {:?}", fc.flat, fc.tiers.len(), fc.tiers[0], fc.tiers.last().unwrap());
    }
}

#[test]
fn pumpswap_pool_and_global() {
    let p = pumpswap::Pool::parse(&data("pumpswap_pool_GkDAvFBy")).unwrap();
    // This pool is inverted (base = WSOL): real-world case, must not be native.
    assert!(p.base_mint == ids::pk::WSOL_MINT() || p.quote_mint == ids::pk::WSOL_MINT());
    assert_eq!(p.base_mint, ids::pk::WSOL_MINT());
    assert!(!p.native_supported());
    assert_ne!(p.memecoin(), ids::pk::WSOL_MINT());
    assert_ne!(p.pool_base_token_account, p.pool_quote_token_account);
    let g = pumpswap::GlobalConfig::parse(&data("amm_global_config")).unwrap();
    assert!(g.lp_fee_bps + g.protocol_fee_bps < 1_000);
    // The on-chain buyback recipients must be the ones in ids.rs.
    let listed: Vec<_> = ids::PUMP_BUYBACK_FEE_RECIPIENTS.iter().map(|s| mirror_common::Pubkey::from_str(s).unwrap()).collect();
    assert!(!g.buyback_fee_recipients.is_empty());
    for r in &g.buyback_fee_recipients {
        assert!(listed.contains(r), "unlisted buyback recipient {r}");
    }
    println!("global: lp {} protocol {} creator {} cashback {} configurable {}", g.lp_fee_bps, g.protocol_fee_bps, g.coin_creator_fee_bps, g.is_cashback_enabled, g.creator_fee_configurable);
}
