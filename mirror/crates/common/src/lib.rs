//! Shared types for MIRROR: identifiers, normalized transactions, trade
//! events, configuration and bus events. No I/O lives here.

pub mod clock;
pub mod config;
pub mod events;
pub mod ids;
pub mod tx;
pub mod types;

pub use solana_sdk::pubkey::Pubkey;
pub use solana_sdk::signature::Signature;

pub const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

#[inline]
pub fn sol_to_lamports(sol: f64) -> u64 {
    if sol <= 0.0 {
        return 0;
    }
    (sol * LAMPORTS_PER_SOL as f64).round() as u64
}

#[inline]
pub fn lamports_to_sol(l: u64) -> f64 {
    l as f64 / LAMPORTS_PER_SOL as f64
}
