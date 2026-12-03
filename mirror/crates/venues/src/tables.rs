//! Per-venue instruction tables: discriminator → name, direction, account
//! positions and argument layout. Positions/discriminators are copied from
//! the IDLs in `idl/` (see the `table_matches_idl` test, which re-derives
//! them from the JSON so a stale table fails CI).
use mirror_common::types::{Side, Venue};

/// How the instruction's two u64 arguments are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgLayout {
    /// Buy with a fixed quote budget: (quote_in, min_base_out).
    BuyExactIn,
    /// Buy a fixed base amount: (base_out, max_quote_in).
    BuyExactOut,
    /// Sell a fixed base amount: (base_in, min_quote_out).
    SellExactIn,
    /// Sell for a fixed quote amount: (quote_out, max_base_in).
    SellExactOut,
    /// Direction-agnostic swap: (amount_in, min_amount_out).
    SwapExactIn,
    /// Direction-agnostic swap: (max_amount_in, amount_out).
    SwapExactOut,
    /// Meteora swap2: (amount_0, amount_1, swap_mode u8): mode 0 = exact in
    /// (amount_0 = in, amount_1 = min out), 1 = partial fill, 2 = exact out
    /// (amount_0 = out, amount_1 = max in).
    MeteoraSwap2,
}

#[derive(Debug, Clone, Copy)]
pub struct IxSpec {
    pub venue: Venue,
    pub name: &'static str,
    /// Discriminator bytes (8 for Anchor, 1 for Raydium AMM v4).
    pub disc: &'static [u8],
    /// Fixed direction (relative to the base token), if the instruction
    /// implies one.
    pub side: Option<Side>,
    pub pool_idx: usize,
    /// Account index of the base (memecoin) mint, if present in accounts.
    pub base_mint_idx: Option<usize>,
    pub quote_mint_idx: Option<usize>,
    /// For direction-agnostic swaps: index of the user's input token account.
    pub input_account_idx: Option<usize>,
    /// Index of the token program for the base mint, if present.
    pub base_token_program_idx: Option<usize>,
    pub args: ArgLayout,
    /// Offset of the first u64 argument in instruction data.
    pub args_offset: usize,
    /// Minimum number of accounts (shorter → not this instruction).
    pub min_accounts: usize,
}

use ArgLayout::*;
use Side::*;

macro_rules! spec {
    ($venue:expr, $name:literal, [$($d:expr),*], $side:expr, pool=$p:expr, base=$b:expr, quote=$q:expr, input=$i:expr, btp=$t:expr, $args:expr, off=$o:expr, min=$m:expr) => {
        IxSpec { venue: $venue, name: $name, disc: &[$($d),*], side: $side, pool_idx: $p, base_mint_idx: $b, quote_mint_idx: $q, input_account_idx: $i, base_token_program_idx: $t, args: $args, args_offset: $o, min_accounts: $m }
    };
}

pub static TABLE: &[IxSpec] = &[
    // ---- pump.fun bonding curve (idl/pump/pump.json) ----
    spec!(Venue::PumpCurve, "buy", [102, 6, 61, 18, 1, 218, 235, 234], Some(Buy), pool = 3, base = Some(2), quote = None, input = None, btp = Some(8), BuyExactOut, off = 8, min = 12),
    spec!(Venue::PumpCurve, "buy_exact_sol_in", [56, 252, 116, 8, 158, 223, 205, 95], Some(Buy), pool = 3, base = Some(2), quote = None, input = None, btp = Some(8), BuyExactIn, off = 8, min = 12),
    spec!(Venue::PumpCurve, "sell", [51, 230, 133, 164, 1, 127, 131, 173], Some(Sell), pool = 3, base = Some(2), quote = None, input = None, btp = Some(9), SellExactIn, off = 8, min = 12),
    spec!(Venue::PumpCurve, "buy_v2", [184, 23, 238, 97, 103, 197, 211, 61], Some(Buy), pool = 10, base = Some(1), quote = Some(2), input = None, btp = Some(3), BuyExactOut, off = 8, min = 26),
    spec!(
        Venue::PumpCurve,
        "buy_exact_quote_in_v2",
        [194, 171, 28, 70, 104, 77, 91, 47],
        Some(Buy),
        pool = 10,
        base = Some(1),
        quote = Some(2),
        input = None,
        btp = Some(3),
        BuyExactIn,
        off = 8,
        min = 26
    ),
    spec!(Venue::PumpCurve, "sell_v2", [93, 246, 130, 60, 231, 233, 64, 178], Some(Sell), pool = 10, base = Some(1), quote = Some(2), input = None, btp = Some(3), SellExactIn, off = 8, min = 25),
    spec!(Venue::PumpCurve, "buy_v3", [7, 5, 29, 196, 245, 23, 101, 80], Some(Buy), pool = 5, base = Some(1), quote = Some(2), input = None, btp = Some(3), BuyExactOut, off = 8, min = 17),
    spec!(
        Venue::PumpCurve,
        "buy_exact_quote_in_v3",
        [225, 247, 80, 30, 213, 179, 132, 136],
        Some(Buy),
        pool = 5,
        base = Some(1),
        quote = Some(2),
        input = None,
        btp = Some(3),
        BuyExactIn,
        off = 8,
        min = 17
    ),
    spec!(Venue::PumpCurve, "sell_v3", [28, 146, 222, 119, 38, 196, 105, 213], Some(Sell), pool = 5, base = Some(1), quote = Some(2), input = None, btp = Some(3), SellExactIn, off = 8, min = 17),
    // ---- PumpSwap AMM (idl/pump/pump_amm.json): pool 0, base 3, quote 4 ----
    spec!(Venue::PumpSwap, "buy", [102, 6, 61, 18, 1, 218, 235, 234], Some(Buy), pool = 0, base = Some(3), quote = Some(4), input = None, btp = Some(11), BuyExactOut, off = 8, min = 17),
    spec!(
        Venue::PumpSwap,
        "buy_exact_quote_in",
        [198, 46, 21, 82, 180, 217, 232, 112],
        Some(Buy),
        pool = 0,
        base = Some(3),
        quote = Some(4),
        input = None,
        btp = Some(11),
        BuyExactIn,
        off = 8,
        min = 17
    ),
    spec!(Venue::PumpSwap, "sell", [51, 230, 133, 164, 1, 127, 131, 173], Some(Sell), pool = 0, base = Some(3), quote = Some(4), input = None, btp = Some(11), SellExactIn, off = 8, min = 17),
    spec!(Venue::PumpSwap, "buy_v2", [184, 23, 238, 97, 103, 197, 211, 61], Some(Buy), pool = 0, base = Some(3), quote = Some(4), input = None, btp = Some(9), BuyExactOut, off = 8, min = 17),
    spec!(
        Venue::PumpSwap,
        "buy_exact_quote_in_v2",
        [194, 171, 28, 70, 104, 77, 91, 47],
        Some(Buy),
        pool = 0,
        base = Some(3),
        quote = Some(4),
        input = None,
        btp = Some(9),
        BuyExactIn,
        off = 8,
        min = 17
    ),
    spec!(Venue::PumpSwap, "sell_v2", [93, 246, 130, 60, 231, 233, 64, 178], Some(Sell), pool = 0, base = Some(3), quote = Some(4), input = None, btp = Some(9), SellExactIn, off = 8, min = 17),
    // ---- Raydium LaunchLab (idl/raydium/raydium_launchpad.json): pool 4, base 9, quote 10 ----
    spec!(
        Venue::RaydiumLaunchLab,
        "buy_exact_in",
        [250, 234, 13, 123, 213, 156, 19, 236],
        Some(Buy),
        pool = 4,
        base = Some(9),
        quote = Some(10),
        input = None,
        btp = Some(11),
        BuyExactIn,
        off = 8,
        min = 15
    ),
    spec!(
        Venue::RaydiumLaunchLab,
        "buy_exact_out",
        [24, 211, 116, 40, 105, 3, 153, 56],
        Some(Buy),
        pool = 4,
        base = Some(9),
        quote = Some(10),
        input = None,
        btp = Some(11),
        BuyExactOut,
        off = 8,
        min = 15
    ),
    spec!(
        Venue::RaydiumLaunchLab,
        "sell_exact_in",
        [149, 39, 222, 155, 211, 124, 152, 26],
        Some(Sell),
        pool = 4,
        base = Some(9),
        quote = Some(10),
        input = None,
        btp = Some(11),
        SellExactIn,
        off = 8,
        min = 15
    ),
    spec!(
        Venue::RaydiumLaunchLab,
        "sell_exact_out",
        [95, 200, 71, 34, 8, 9, 11, 166],
        Some(Sell),
        pool = 4,
        base = Some(9),
        quote = Some(10),
        input = None,
        btp = Some(11),
        SellExactOut,
        off = 8,
        min = 15
    ),
    // ---- Meteora DBC (idl/meteora/dynamic_bonding_curve.json): pool 2, base 7, quote 8, input 3 ----
    spec!(Venue::MeteoraDbc, "swap", [248, 198, 158, 145, 225, 117, 135, 200], None, pool = 2, base = Some(7), quote = Some(8), input = Some(3), btp = Some(10), SwapExactIn, off = 8, min = 15),
    spec!(Venue::MeteoraDbc, "swap2", [65, 75, 63, 76, 235, 91, 91, 136], None, pool = 2, base = Some(7), quote = Some(8), input = Some(3), btp = Some(10), MeteoraSwap2, off = 8, min = 15),
    // ---- Meteora DAMM v2 (idl/meteora/cp_amm.json): pool 1, mint a 6, mint b 7, input 2 ----
    // Token A/B have no fixed base/quote role; base is resolved at decode time.
    spec!(Venue::MeteoraDammV2, "swap", [248, 198, 158, 145, 225, 117, 135, 200], None, pool = 1, base = Some(6), quote = Some(7), input = Some(2), btp = Some(9), SwapExactIn, off = 8, min = 14),
    spec!(Venue::MeteoraDammV2, "swap2", [65, 75, 63, 76, 235, 91, 91, 136], None, pool = 1, base = Some(6), quote = Some(7), input = Some(2), btp = Some(9), MeteoraSwap2, off = 8, min = 14),
    // ---- Raydium CPMM (idl/raydium/raydium_cp_swap.json): pool 3, in mint 10, out mint 11 ----
    spec!(
        Venue::RaydiumCpmm,
        "swap_base_input",
        [143, 190, 90, 218, 196, 30, 51, 222],
        None,
        pool = 3,
        base = Some(11),
        quote = Some(10),
        input = Some(4),
        btp = Some(9),
        SwapExactIn,
        off = 8,
        min = 13
    ),
    spec!(
        Venue::RaydiumCpmm,
        "swap_base_output",
        [55, 217, 98, 86, 163, 74, 180, 173],
        None,
        pool = 3,
        base = Some(11),
        quote = Some(10),
        input = Some(4),
        btp = Some(9),
        SwapExactOut,
        off = 8,
        min = 13
    ),
    // ---- Raydium AMM v4 (raydium-sdk-v2 liquidity/instruction.ts): tag 9/11 (+16/17 v2), pool 1 ----
    spec!(Venue::RaydiumAmmV4, "swap_base_in", [9], None, pool = 1, base = None, quote = None, input = None, btp = None, SwapExactIn, off = 1, min = 8),
    spec!(Venue::RaydiumAmmV4, "swap_base_out", [11], None, pool = 1, base = None, quote = None, input = None, btp = None, SwapExactOut, off = 1, min = 8),
    spec!(Venue::RaydiumAmmV4, "swap_base_in_v2", [16], None, pool = 1, base = None, quote = None, input = None, btp = None, SwapExactIn, off = 1, min = 8),
    spec!(Venue::RaydiumAmmV4, "swap_base_out_v2", [17], None, pool = 1, base = None, quote = None, input = None, btp = None, SwapExactOut, off = 1, min = 8),
];

/// Find the spec for an instruction of `venue` with this data/accounts.
pub fn lookup(venue: Venue, data: &[u8], n_accounts: usize) -> Option<&'static IxSpec> {
    TABLE.iter().find(|s| {
        s.venue == venue && data.len() >= s.disc.len() && &data[..s.disc.len()] == s.disc && n_accounts >= s.min_accounts
            // AMM v4: tag must be followed by exactly two u64s.
            && (s.venue != Venue::RaydiumAmmV4 || data.len() == 17)
    })
}

/// Read the two u64 args (plus swap2 mode).
pub fn read_args(spec: &IxSpec, data: &[u8]) -> Option<(u64, u64, u8)> {
    let mut r = crate::bytes::Reader::new(data, spec.args_offset);
    let a = r.u64()?;
    let b = r.u64()?;
    let mode = if spec.args == ArgLayout::MeteoraSwap2 { r.u8()? } else { 0 };
    Some((a, b, mode))
}
