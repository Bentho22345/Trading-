//! Pump TradeEvent parsing over real fixtures, and a quote-math check:
//! reconstruct the pre-trade curve from the event's post-trade reserves and
//! re-quote the leader's trade with our formulas.
use mirror_common::tx::TxView;
use mirror_venues::pump::{self, Fees};

fn pump_fixtures() -> Vec<(String, serde_json::Value)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pump_curve");
    let mut v = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().map(|x| x == "json").unwrap_or(false) {
            v.push((p.file_name().unwrap().to_string_lossy().into_owned(), serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap()));
        }
    }
    v
}

#[test]
fn trade_events_parse_and_reprice() {
    let prog = mirror_common::ids::pk::PUMP_CURVE();
    let (mut n, mut seeded, mut checked, mut mayhem_mismatch) = (0, 0, 0, 0);
    for (name, v) in pump_fixtures() {
        let tx = TxView::from_rpc_json(&v).unwrap();
        for e in pump::trade_events(&tx, &prog) {
            n += 1;
            assert!(e.virtual_token_reserves > 0 && e.virtual_sol_reserves > 0, "{name}");
            if let Some(q) = e.quote_mint {
                assert!(q == mirror_common::ids::pk::WSOL_MINT() || q == solana_sdk::pubkey::Pubkey::default(), "{name}: unexpected quote mint {q}");
            }
            if e.seed_curve().is_some() {
                seeded += 1;
            }
            // Reprice every event (mayhem included) using the fees the event reports.
            let post = pump::BondingCurve {
                virtual_token_reserves: e.virtual_token_reserves,
                virtual_quote_reserves: e.virtual_sol_reserves,
                real_token_reserves: e.real_token_reserves,
                real_quote_reserves: e.real_sol_reserves,
                token_total_supply: pump::DEFAULT_SUPPLY,
                ..Default::default()
            };
            // pre-trade curve: undo the trade (sol_amount is the curve-side amount, fees separate)
            let mut pre = post.clone();
            let fees = Fees { lp_bps: 0, protocol_bps: e.fee_bps, creator_bps: e.creator_fee_bps };
            if e.is_buy {
                pre.virtual_quote_reserves -= e.sol_amount;
                pre.virtual_token_reserves += e.token_amount;
                let gross = e.sol_amount + e.fee + e.creator_fee;
                let out = pump::quote_buy_exact_in(&pre, &fees, gross);
                let err = (out as f64 - e.token_amount as f64).abs() / e.token_amount.max(1) as f64;
                if err >= 0.002 {
                    assert!(e.mayhem_mode, "{name}: buy quote {out} vs event {} ({err})", e.token_amount);
                    mayhem_mismatch += 1;
                }
            } else {
                pre.virtual_quote_reserves += e.sol_amount;
                pre.virtual_token_reserves -= e.token_amount;
                let net = pump::quote_sell(&pre, &fees, e.token_amount);
                let want = e.sol_amount - e.fee - e.creator_fee;
                let err = (net as f64 - want as f64).abs() / want.max(1) as f64;
                if err >= 0.002 {
                    assert!(e.mayhem_mode, "{name}: sell quote {net} vs event {want} ({err})");
                    mayhem_mismatch += 1;
                }
            }
            checked += 1;
        }
    }
    // Known: some mayhem-mode trades report zero fees and do not follow the
    // constant-product curve, so mayhem coins are ignored entirely (never copied).
    eprintln!("trade events: {n}, seeded: {seeded}, repriced: {checked}, mayhem mismatches: {mayhem_mismatch}");
    assert!(n >= 5, "expected pump trade events in fixtures");
    assert_eq!(checked, n, "every event repriced");
    assert!(seeded >= 2);
}
