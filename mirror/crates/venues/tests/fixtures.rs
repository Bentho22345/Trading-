//! Decode every saved mainnet transaction in `fixtures/<venue>/` with the
//! fee payer as the "leader" and check venue, side and amounts.
use mirror_common::tx::TxView;
use mirror_common::types::{LeaderAction, Side, Venue};
use mirror_venues::{decode_meta, decode_raw, DecodeOutcome, Programs, RawAmounts, TipAccounts};
use std::path::PathBuf;

fn fixtures() -> Vec<(String, String, serde_json::Value)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let mut out = Vec::new();
    for dir in std::fs::read_dir(&root).unwrap() {
        let dir = dir.unwrap().path();
        if !dir.is_dir() || dir.ends_with("accounts") {
            continue;
        }
        let venue = dir.file_name().unwrap().to_string_lossy().to_string();
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).collect();
        files.sort();
        for f in files {
            if f.extension().map(|e| e == "json").unwrap_or(false) {
                let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
                out.push((venue.clone(), f.file_name().unwrap().to_string_lossy().to_string(), v));
            }
        }
    }
    assert!(out.len() >= 90, "expected the saved fixtures, found {}", out.len());
    out
}

fn expected(dir: &str) -> Option<Venue> {
    Some(match dir {
        "pump_curve" => Venue::PumpCurve,
        "pumpswap" => Venue::PumpSwap,
        "launchlab" => Venue::RaydiumLaunchLab,
        "meteora_dbc" => Venue::MeteoraDbc,
        "meteora_damm_v2" => Venue::MeteoraDammV2,
        "raydium_cpmm" => Venue::RaydiumCpmm,
        "raydium_amm_v4" => Venue::RaydiumAmmV4,
        _ => return None, // jupiter: any venue
    })
}

/// Pump `TradeEvent` emitted via self-CPI: (sol_amount, token_amount, is_buy, mint).
fn pump_trade_event(tx: &TxView) -> Option<(u64, u64, bool, mirror_common::Pubkey)> {
    let pump = mirror_common::ids::pk::PUMP_CURVE();
    for (ix, _) in tx.all_instructions() {
        if tx.key(ix.program_idx) == Some(&pump) && ix.data.len() >= 16 + 32 + 17 && ix.data[..8] == mirror_venues::pump::ANCHOR_EVENT_IX {
            let d = &ix.data[16..]; // 8 ix prefix + 8 event discriminator
            let mint = mirror_common::Pubkey::try_from(&d[0..32]).ok()?;
            let sol = u64::from_le_bytes(d[32..40].try_into().unwrap());
            let tok = u64::from_le_bytes(d[40..48].try_into().unwrap());
            return Some((sol, tok, d[48] == 1, mint));
        }
    }
    None
}

#[test]
fn decode_all_fixtures() {
    let progs = Programs::mainnet();
    let tips = TipAccounts::with_defaults();
    let (mut trades, mut other) = (0, Vec::new());
    let mut per_venue: std::collections::BTreeMap<String, usize> = Default::default();
    let mut mismatched = Vec::new();
    for (dir, name, v) in fixtures() {
        let tx = TxView::from_rpc_json(&v).unwrap_or_else(|e| panic!("{dir}/{name}: {e}"));
        let leader = *tx.fee_payer().unwrap();
        match decode_meta(&tx, &leader, &progs, &tips) {
            DecodeOutcome::Action(LeaderAction::Trade(t)) => {
                trades += 1;
                assert!(t.sol_amount > 0 && t.token_amount > 0, "{dir}/{name}: {t:?}");
                if let Some(exp) = expected(&dir) {
                    if t.venue == exp {
                        *per_venue.entry(dir.clone()).or_default() += 1;
                        assert_ne!(t.pool, mirror_common::Pubkey::default(), "{dir}/{name}");
                    } else {
                        // Multi-venue bot/arb txs: the net leg can be elsewhere.
                        mismatched.push(format!("{dir}/{name}: {:?}", t.venue));
                    }
                } else {
                    *per_venue.entry(dir.clone()).or_default() += 1;
                }
                if t.venue == Venue::PumpCurve {
                    if let Some((sol, tok, is_buy, mint)) = pump_trade_event(&tx) {
                        assert_eq!(mint, t.mint, "{dir}/{name}");
                        assert_eq!(tok, t.token_amount, "{dir}/{name} token amount vs TradeEvent");
                        assert_eq!(is_buy, t.side == Side::Buy, "{dir}/{name}");
                        // Our SOL leg includes fees and platform charges; the
                        // event reports the curve amount. Must be within 10%.
                        let ratio = t.sol_amount as f64 / sol as f64;
                        assert!((0.9..1.1).contains(&ratio), "{dir}/{name}: ours {} vs event {sol}", t.sol_amount);
                    }
                }
                println!("{dir:16} {name:24} {:?} {:?} sol={} tok={} routed={}", t.venue, t.side, t.sol_amount, t.token_amount, t.routed);
            }
            o => {
                println!("{dir:16} {name:24} -> {o:?}");
                other.push((dir, name, format!("{o:?}")));
            }
        }
    }
    println!("trades={trades} other={} per_venue={per_venue:?} mismatched={mismatched:?}", other.len());
    // Fixtures are raw program activity (bots, arbs, non-SOL pairs included),
    // so not every tx is a SOL trade. Every venue must decode some trades.
    for v in ["pump_curve", "pumpswap", "launchlab", "meteora_dbc", "meteora_damm_v2", "raydium_cpmm", "raydium_amm_v4", "jupiter"] {
        assert!(per_venue.get(v).copied().unwrap_or(0) >= 2, "{v}: too few decoded trades: {per_venue:?}");
    }
    assert!(mismatched.len() <= 2, "{mismatched:?}");
    assert!(trades >= 60, "only {trades} decoded");
}

#[test]
fn raw_decode_agrees_with_meta() {
    let progs = Programs::mainnet();
    let tips = TipAccounts::with_defaults();
    let mut checked = 0;
    for (dir, name, v) in fixtures() {
        let tx = TxView::from_rpc_json(&v).unwrap();
        let leader = *tx.fee_payer().unwrap();
        // Resolver as LeaderState would provide it: the leader's token accounts.
        let meta = tx.meta.clone().unwrap();
        let keys = tx.account_keys.clone();
        let resolve = move |a: &mirror_common::Pubkey| {
            meta.pre_token.iter().chain(meta.post_token.iter()).find(|t| keys.get(t.account_index as usize) == Some(a)).map(|t| t.mint)
        };
        let Some(raw) = decode_raw(&tx.without_meta(), &leader, &progs, &resolve) else { continue };
        let DecodeOutcome::Action(LeaderAction::Trade(t)) = decode_meta(&tx, &leader, &progs, &tips) else { continue };
        if t.routed {
            continue;
        }
        checked += 1;
        assert_eq!(raw.mint, t.mint, "{dir}/{name}");
        assert_eq!(raw.side, t.side, "{dir}/{name}");
        assert_eq!(raw.pool, t.pool, "{dir}/{name}");
        match raw.amounts {
            RawAmounts::BaseIn { base_in, .. } => assert_eq!(base_in, t.token_amount, "{dir}/{name}"),
            RawAmounts::QuoteIn { quote_in, .. } => assert!(quote_in as f64 >= t.sol_amount as f64 * 0.8, "{dir}/{name}"),
            _ => {}
        }
    }
    println!("raw checked {checked}");
    assert!(checked >= 20, "only {checked} top-level trades checked");
}
