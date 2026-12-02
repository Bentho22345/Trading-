use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Signature;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(&self) -> &'static str {
        match self {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        })
    }
}

/// The venue program that actually moved the tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    PumpCurve,
    PumpSwap,
    RaydiumLaunchLab,
    MeteoraDbc,
    MeteoraDammV2,
    MeteoraDammV1,
    RaydiumCpmm,
    RaydiumAmmV4,
    /// Leader went through Jupiter but the inner hop was not a venue we know.
    JupiterOther,
    Unknown,
}

impl Venue {
    pub const ALL: [Venue; 10] = [
        Venue::PumpCurve,
        Venue::PumpSwap,
        Venue::RaydiumLaunchLab,
        Venue::MeteoraDbc,
        Venue::MeteoraDammV2,
        Venue::MeteoraDammV1,
        Venue::RaydiumCpmm,
        Venue::RaydiumAmmV4,
        Venue::JupiterOther,
        Venue::Unknown,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Venue::PumpCurve => "pump_curve",
            Venue::PumpSwap => "pumpswap",
            Venue::RaydiumLaunchLab => "raydium_launchlab",
            Venue::MeteoraDbc => "meteora_dbc",
            Venue::MeteoraDammV2 => "meteora_damm_v2",
            Venue::MeteoraDammV1 => "meteora_damm_v1",
            Venue::RaydiumCpmm => "raydium_cpmm",
            Venue::RaydiumAmmV4 => "raydium_amm_v4",
            Venue::JupiterOther => "jupiter_other",
            Venue::Unknown => "unknown",
        }
    }

    pub fn display(&self) -> &'static str {
        match self {
            Venue::PumpCurve => "pump.fun curve",
            Venue::PumpSwap => "PumpSwap",
            Venue::RaydiumLaunchLab => "LaunchLab",
            Venue::MeteoraDbc => "Meteora DBC",
            Venue::MeteoraDammV2 => "Meteora DAMM v2",
            Venue::MeteoraDammV1 => "Meteora DAMM v1",
            Venue::RaydiumCpmm => "Raydium CPMM",
            Venue::RaydiumAmmV4 => "Raydium AMM v4",
            Venue::JupiterOther => "Jupiter route",
            Venue::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Venue> {
        Venue::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl fmt::Display for Venue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a leader transaction was first seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Shreds,
    Preconf,
    Preprocessed,
    Grpc,
    HeliusWs,
    RpcWs,
    Replay,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceKind::Shreds => "shreds",
            SourceKind::Preconf => "preconf",
            SourceKind::Preprocessed => "preprocessed",
            SourceKind::Grpc => "grpc",
            SourceKind::HeliusWs => "helius_ws",
            SourceKind::RpcWs => "rpc_ws",
            SourceKind::Replay => "replay",
        }
    }
    /// Whether this source carries execution metadata (balances, inner ixs).
    pub fn has_meta(&self) -> bool {
        matches!(self, SourceKind::Grpc | SourceKind::HeliusWs | SourceKind::RpcWs | SourceKind::Replay)
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How the amounts in a TradeEvent were obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Precision {
    /// From executed balances (meta). Exact.
    Exact,
    /// From instruction arguments + local pool quote (pre-execution).
    Estimated,
}

/// A decoded leader trade (spec §5.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeEvent {
    pub leader: Pubkey,
    pub mint: Pubkey,
    pub side: Side,
    pub venue: Venue,
    /// Lamports the leader put in (buy) / received (sell) for the swap itself:
    /// network fee, priority fee, tips and rent are excluded.
    pub sol_amount: u64,
    /// Raw token units moved.
    pub token_amount: u64,
    pub token_decimals: u8,
    pub token_program: Pubkey,
    /// Leader SOL before the tx (lamports), plus WSOL if requested at sizing.
    pub leader_sol_pre: u64,
    pub leader_wsol_pre: u64,
    /// Leader token balance of `mint` before the tx (raw units).
    pub leader_token_pre: u64,
    pub leader_token_post: u64,
    pub pool: Pubkey,
    pub quote_mint: Pubkey,
    pub slot: u64,
    pub tx_index: Option<u64>,
    pub signature: Signature,
    pub executed: Option<bool>,
    pub precision: Precision,
    /// True if the venue instruction was reached through a router/aggregator.
    pub routed: bool,
}

impl TradeEvent {
    /// Leader's effective fill price in lamports per raw token unit.
    pub fn price_lamports_per_unit(&self) -> f64 {
        if self.token_amount == 0 {
            return 0.0;
        }
        self.sol_amount as f64 / self.token_amount as f64
    }
}

/// Leader moved tokens out without swapping (often to a second wallet).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferOutEvent {
    pub leader: Pubkey,
    pub mint: Pubkey,
    pub amount: u64,
    pub leader_token_pre: u64,
    pub destination_owner: Option<Pubkey>,
    pub slot: u64,
    pub signature: Signature,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LeaderAction {
    Trade(TradeEvent),
    TransferOut(TransferOutEvent),
}

impl LeaderAction {
    pub fn signature(&self) -> &Signature {
        match self {
            LeaderAction::Trade(t) => &t.signature,
            LeaderAction::TransferOut(t) => &t.signature,
        }
    }
    pub fn leader(&self) -> &Pubkey {
        match self {
            LeaderAction::Trade(t) => &t.leader,
            LeaderAction::TransferOut(t) => &t.leader,
        }
    }
}

/// Stage timestamps (monotonic ns) carried through the hot path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Stamps {
    pub recv: u64,
    pub decoded: u64,
    pub sized: u64,
    pub signed: u64,
    pub sent: u64,
}

pub fn short(pk: &Pubkey) -> String {
    let s = pk.to_string();
    if s.len() <= 9 {
        return s;
    }
    format!("{}…{}", &s[..4], &s[s.len() - 4..])
}

pub fn short_sig(sig: &Signature) -> String {
    let s = sig.to_string();
    format!("{}…{}", &s[..6], &s[s.len() - 4..])
}
