//! Print the singleton PDAs used by the native builders (for fetching
//! account snapshots / sanity checks): cargo run -p mirror-venues --example pdas
use mirror_common::ids::pk;
use mirror_venues::pda;
fn main() {
    println!("pump_global {}", pda::pump_global(&pk::PUMP_CURVE()));
    println!("pump_fee_config {}", pda::pump_fee_config(&pk::PUMP_FEES(), &pk::PUMP_CURVE()));
    println!("amm_fee_config {}", pda::pump_fee_config(&pk::PUMP_FEES(), &pk::PUMP_AMM()));
    println!("amm_global_config {}", pda::pump_amm_global_config(&pk::PUMP_AMM()));
    println!("pump_event_authority {}", pda::event_authority(&pk::PUMP_CURVE()));
    println!("amm_event_authority {}", pda::event_authority(&pk::PUMP_AMM()));
}
