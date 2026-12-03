//! Venue knowledge: instruction tables, transaction decoding into
//! `TradeEvent`s, local quote math and native instruction builders.
//!
//! Every layout here comes from the official IDLs saved in `idl/` (pump.fun
//! IDLs from `@pump-fun/pump-sdk@4.3.1`, Raydium from raydium-io/raydium-idl,
//! Meteora from the official SDK source maps) — see docs/SOURCES.md.

pub mod bytes;
pub mod decode;
pub mod pda;
pub mod programs;
pub mod pump;
pub mod pumpswap;
pub mod tables;

pub use decode::{decode_meta, decode_raw, DecodeOutcome, RawAmounts, RawTrade, TipAccounts};
pub use programs::Programs;
