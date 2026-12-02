//! Events published by the hot path to non-hot-path consumers (Telegram,
//! API/PWA, storage, telemetry) and control commands flowing back.
//!
//! The hot path publishes with a non-blocking `try_send`: a slow consumer can
//! lose events, it can never stall a trade.
use crate::types::{Side, SourceKind, Venue};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    Info,
    Warn,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FillReport {
    pub shadow: bool,
    pub side: Side,
    pub leader_name: String,
    pub leader: String,
    pub mint: String,
    pub venue: Venue,
    pub routed: bool,
    pub leader_sol: f64,
    /// Leader's fraction: f_buy (of their SOL basis) or f_sell (of holdings).
    pub leader_fraction: f64,
    pub my_sol: f64,
    pub my_tokens: u64,
    pub token_decimals: u8,
    /// Our fraction of B (buy) or of our position (sell).
    pub my_fraction: f64,
    pub bankroll_sol: f64,
    pub leader_slot: u64,
    pub my_slot: Option<u64>,
    pub slot_delta: Option<i64>,
    pub detect_to_send_us: Option<u64>,
    pub source: SourceKind,
    /// (our price / leader price - 1) in percent; positive = we paid more.
    pub entry_delta_pct: Option<f64>,
    pub fees_sol: f64,
    pub fee_ratio: f64,
    pub leader_sig: String,
    pub my_sig: Option<String>,
    // sell-only
    pub pnl_sol: Option<f64>,
    pub pnl_pct: Option<f64>,
    pub leader_pnl_pct: Option<f64>,
    pub hold_secs: Option<u64>,
    pub full_exit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PositionView {
    pub lot_id: String,
    pub leader_name: String,
    pub leader: String,
    pub mint: String,
    pub venue: Venue,
    pub tokens: u64,
    pub decimals: u8,
    pub cost_sol: f64,
    pub value_sol: Option<f64>,
    pub realized_sol: f64,
    pub unrealized_sol: Option<f64>,
    pub opened_ms: i64,
    pub shadow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BusEvent {
    Detected {
        leader_name: String,
        leader: String,
        side: Side,
        mint: String,
        venue: Venue,
        sol: f64,
        slot: u64,
        source: SourceKind,
        signature: String,
    },
    Filled(FillReport),
    Skipped {
        leader_name: String,
        mint: String,
        side: Side,
        reason: String,
        detail: String,
        leader_sig: String,
    },
    Failed {
        leader_name: String,
        mint: String,
        side: Side,
        reason: String,
        leader_sig: String,
    },
    Alert {
        level: AlertLevel,
        title: String,
        detail: String,
    },
    Positions {
        positions: Vec<PositionView>,
    },
    Status(StatusSnapshot),
    Latency(LatencyRecord),
    SourceRace {
        signature: String,
        winner: SourceKind,
        arrivals: Vec<(SourceKind, u64)>,
    },
    ConfigChanged {
        key: String,
        old: String,
        new: String,
        actor: String,
    },
}

impl BusEvent {
    pub fn is_critical(&self) -> bool {
        matches!(self, BusEvent::Alert { level: AlertLevel::Critical, .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct StatusSnapshot {
    pub run_mode: String,
    pub signal_mode: String,
    pub buys_paused: bool,
    pub killed: bool,
    pub wallet: String,
    pub free_sol: f64,
    pub bankroll_sol: f64,
    pub open_positions: usize,
    pub realized_today_sol: f64,
    pub unrealized_sol: f64,
    pub leaders: Vec<LeaderStatus>,
    pub sources: Vec<SourceStatus>,
    pub paused_venues: Vec<String>,
    pub slot: u64,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LeaderStatus {
    pub name: String,
    pub address: String,
    pub w_mult: f64,
    pub paused: bool,
    pub copies: u64,
    pub same_slot_pct: f64,
    pub median_slot_delta: f64,
    pub median_tracking_bps: f64,
    pub our_pnl_sol: f64,
    pub their_pnl_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SourceStatus {
    pub source: String,
    pub healthy: bool,
    pub last_slot: u64,
    pub lag_slots: i64,
    pub wins: u64,
    pub arrivals: u64,
}

/// One row per copy attempt (spec §5.10).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LatencyRecord {
    pub leader_sig: String,
    pub leader_slot: u64,
    pub leader_tx_idx: Option<u64>,
    pub detect_source: String,
    pub t_recv_ns: u64,
    pub t_decoded_ns: u64,
    pub t_sized_ns: u64,
    pub t_signed_ns: u64,
    pub t_sent_ns: Vec<(String, u64)>,
    pub landed_slot: Option<u64>,
    pub landed_tx_idx: Option<u64>,
    pub slot_delta: Option<i64>,
    pub leader_price: f64,
    pub our_price: Option<f64>,
    pub tracking_error_bps: Option<f64>,
    pub fees_total_lamports: u64,
    pub fee_ratio: f64,
    pub outcome: String,
    pub side: Option<Side>,
    pub leader: String,
}

/// Commands from Telegram / PWA into the core. Note: there is deliberately no
/// withdraw/transfer command, and none may ever be added.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    PauseBuys,
    ResumeBuys,
    PauseLeader { name: String },
    ResumeLeader { name: String },
    Set { key: String, value: String },
    /// Stop all new buys immediately (exits keep mirroring).
    Kill,
    /// Market-exit every position.
    PanicSell,
    /// Sell a fraction (0..=1) of one lot.
    SellLot { lot_id: String, fraction: f64 },
    SetMode { mode: String, confirmation: Option<String> },
    SetNotifyLevel { level: String },
    /// Start tracking a wallet. `copy = false` → watch only (no trades).
    AddLeader { name: String, address: String, w_mult: f64, copy: bool },
    RemoveLeader { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandEnvelope {
    pub command: Command,
    /// "telegram:<user_id>" or "pwa:<session>"; written to the audit log.
    pub actor: String,
}
