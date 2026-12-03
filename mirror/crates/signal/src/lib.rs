//! Signal plane (spec §5.1): every feed converts what it receives into
//! `Signal`s and hands them to the hot thread through a bounded channel with
//! a non-blocking `try_send`. The `Racer` keeps the first arrival of each
//! (signature, stage) and records which source won.
//!
//! Adapters:
//! * `grpc`    — Yellowstone/LaserStream: executed txs (with meta), account
//!               updates for the state plane, slots, block meta (blockhash).
//! * `helius`  — `preconfSubscribe` / `preprocessedSubscribe` binary frames
//!               and `transactionSubscribe` JSON.
//! * `ws`      — reconnecting WebSocket client used by the Helius adapters
//!               and the standard-RPC fallback.
//! * `shreds`  — UDP/multicast shred receiver + deshredder (Tier 3).
pub mod grpc;
pub mod health;
pub mod helius;
pub mod racer;
pub mod shreds;
pub mod ws;

use mirror_common::tx::TxView;
use mirror_common::types::SourceKind;
use mirror_state::AccountUpdate;
use solana_sdk::hash::Hash;

#[derive(Debug, Clone)]
pub enum Payload {
    /// Executed transaction with meta (gRPC, transactionSubscribe, RPC).
    Executed(Box<TxView>),
    /// Transaction seen before/without execution meta. `executed`:
    /// Some(true/false) when the source knows (preconf status), else None.
    PreExec {
        tx: Box<TxView>,
        executed: Option<bool>,
    },
    Account(Box<AccountUpdate>),
    Slot {
        slot: u64,
        status: SlotStatus,
    },
    Blockhash {
        hash: Hash,
        slot: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotStatus {
    FirstShred,
    Processed,
    Confirmed,
    Finalized,
    Dead,
    Other,
}

#[derive(Debug, Clone)]
pub struct Signal {
    pub source: SourceKind,
    /// `clock::now_ns()` when the frame was received (before parsing).
    pub recv_ns: u64,
    pub payload: Payload,
}

/// Sending side handed to adapters.
#[derive(Clone)]
pub struct SignalTx {
    tx: crossbeam_channel::Sender<Signal>,
    pub health: std::sync::Arc<health::Health>,
}

impl SignalTx {
    pub fn new(tx: crossbeam_channel::Sender<Signal>, health: std::sync::Arc<health::Health>) -> Self {
        SignalTx { tx, health }
    }
    /// Never blocks; counts drops per source.
    pub fn send(&self, s: Signal) {
        let src = s.source;
        if let Payload::Slot { slot, .. } = &s.payload {
            self.health.slot(src, *slot);
        }
        if self.tx.try_send(s).is_err() {
            self.health.dropped(src);
        }
    }
}

pub fn channel(cap: usize) -> (SignalTx, crossbeam_channel::Receiver<Signal>, std::sync::Arc<health::Health>) {
    let (tx, rx) = crossbeam_channel::bounded(cap);
    let h = std::sync::Arc::new(health::Health::default());
    (SignalTx::new(tx, h.clone()), rx, h)
}
