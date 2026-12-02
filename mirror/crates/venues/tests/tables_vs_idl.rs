//! Re-derive the instruction tables from the saved IDLs: a stale table
//! (discriminator or account position changed upstream) fails here.
use mirror_common::types::Venue;
use mirror_venues::tables::{ArgLayout, TABLE};
use serde_json::Value;

fn idl(v: Venue) -> Option<Value> {
    let f = match v {
        Venue::PumpCurve => "pump/pump.json",
        Venue::PumpSwap => "pump/pump_amm.json",
        Venue::RaydiumLaunchLab => "raydium/raydium_launchpad.json",
        Venue::MeteoraDbc => "meteora/dynamic_bonding_curve.json",
        Venue::MeteoraDammV2 => "meteora/cp_amm.json",
        Venue::RaydiumCpmm => "raydium/raydium_cp_swap.json",
        _ => return None, // AMM v4 has no Anchor IDL (raydium-sdk-v2 source)
    };
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../idl").join(f);
    Some(serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap())
}

fn acct_name(ix: &Value, i: usize) -> String {
    ix["accounts"][i]["name"].as_str().unwrap_or("<none>").to_string()
}

#[test]
fn table_matches_idl() {
    let mut checked = 0;
    for s in TABLE {
        let Some(idl) = idl(s.venue) else { continue };
        let ix = idl["instructions"].as_array().unwrap().iter().find(|i| i["name"] == s.name).unwrap_or_else(|| panic!("{:?} {} missing from IDL", s.venue, s.name));
        let disc: Vec<u8> = ix["discriminator"].as_array().unwrap().iter().map(|b| b.as_u64().unwrap() as u8).collect();
        assert_eq!(disc, s.disc, "{:?} {} discriminator", s.venue, s.name);
        let n = ix["accounts"].as_array().unwrap().len();
        assert!(n >= s.min_accounts, "{:?} {}: IDL has {n} accounts, table min {}", s.venue, s.name, s.min_accounts);

        let pool = acct_name(ix, s.pool_idx);
        assert!(["bonding_curve", "pool", "pool_state"].contains(&pool.as_str()), "{:?} {} pool idx -> {pool}", s.venue, s.name);
        if let Some(b) = s.base_mint_idx {
            let name = acct_name(ix, b);
            assert!(name.contains("mint"), "{:?} {} base idx -> {name}", s.venue, s.name);
        }
        if let Some(q) = s.quote_mint_idx {
            let name = acct_name(ix, q);
            assert!(name.contains("mint"), "{:?} {} quote idx -> {name}", s.venue, s.name);
        }
        if let Some(t) = s.base_token_program_idx {
            let name = acct_name(ix, t);
            assert!(name.contains("token_program") || name.contains("program"), "{:?} {} btp idx -> {name}", s.venue, s.name);
            assert!(!name.contains("associated"), "{:?} {} btp idx -> {name}", s.venue, s.name);
        }
        if let Some(i) = s.input_account_idx {
            assert_eq!(acct_name(ix, i), "input_token_account", "{:?} {}", s.venue, s.name);
        }
        // Args: plain u64 pair, or a params struct for Meteora.
        let args = ix["args"].as_array().unwrap();
        match s.args {
            ArgLayout::MeteoraSwap2 | ArgLayout::SwapExactIn if s.venue == Venue::MeteoraDbc || s.venue == Venue::MeteoraDammV2 => {
                assert_eq!(args.len(), 1, "{} params struct", s.name)
            }
            _ => {
                assert_eq!(args[0]["type"], "u64", "{:?} {}", s.venue, s.name);
                assert_eq!(args[1]["type"], "u64", "{:?} {}", s.venue, s.name);
            }
        }
        checked += 1;
    }
    assert!(checked >= 20);
}

#[test]
fn meteora_swap_params_layout() {
    for v in [Venue::MeteoraDbc, Venue::MeteoraDammV2] {
        let idl = idl(v).unwrap();
        let ty = |n: &str| idl["types"].as_array().unwrap().iter().find(|t| t["name"] == n).cloned().unwrap();
        let p1: Vec<_> = ty("SwapParameters")["type"]["fields"].as_array().unwrap().iter().map(|f| f["type"].clone()).collect();
        assert_eq!(p1, vec![Value::from("u64"), Value::from("u64")], "{v:?} SwapParameters");
        let p2: Vec<_> = ty("SwapParameters2")["type"]["fields"].as_array().unwrap().iter().map(|f| f["type"].clone()).collect();
        assert_eq!(p2, vec![Value::from("u64"), Value::from("u64"), Value::from("u8")], "{v:?} SwapParameters2");
    }
}
