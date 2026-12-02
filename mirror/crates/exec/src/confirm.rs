//! Confirmation tracking. Our own executed transactions arrive on the same
//! gRPC stream (our wallet is in the transaction filter), so confirmation
//! needs no polling: the fill is decoded exactly from our balance changes.
//! Resends reuse the signed bytes; buys stop resending once the signal is
//! older than `max_signal_age_ms` (spec: never retry a buy past the guard).
use crate::assemble::SignedTx;
use mirror_common::tx::TxView;
use mirror_common::types::Side;
use solana_sdk::signature::Signature;
use std::collections::HashMap;

/// Blockhash validity window in slots.
pub const BLOCKHASH_VALID_SLOTS: u64 = 150;

#[derive(Debug, Clone)]
pub struct Pending {
    pub copy_id: u64,
    pub side: Side,
    pub tx: SignedTx,
    pub signal_recv_ns: u64,
    pub first_sent_ns: u64,
    pub last_sent_ns: u64,
    pub blockhash_slot: u64,
    pub helius_tier: Option<mirror_common::config::SenderKind>,
}

#[derive(Debug, Clone)]
pub enum Outcome {
    Landed { pending: Pending, tx: Box<TxView> },
    Failed { pending: Pending, tx: Box<TxView> },
    Expired { pending: Pending },
}

#[derive(Default)]
pub struct Tracker {
    pending: HashMap<Signature, Pending>,
}

impl Tracker {
    pub fn track(&mut self, p: Pending) {
        self.pending.insert(p.tx.signature, p);
    }
    pub fn len(&self) -> usize {
        self.pending.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
    pub fn is_ours(&self, sig: &Signature) -> bool {
        self.pending.contains_key(sig)
    }

    /// Feed an executed tx (with meta). Returns the outcome if it is ours.
    pub fn on_executed(&mut self, tx: &TxView) -> Option<Outcome> {
        let p = self.pending.remove(&tx.signature)?;
        let failed = tx.meta.as_ref().map(|m| m.failed).unwrap_or(false);
        Some(if failed { Outcome::Failed { pending: p, tx: Box::new(tx.clone()) } } else { Outcome::Landed { pending: p, tx: Box::new(tx.clone()) } })
    }

    /// Expire transactions whose blockhash can no longer land.
    pub fn on_slot(&mut self, slot: u64) -> Vec<Outcome> {
        let dead: Vec<Signature> = self.pending.iter().filter(|(_, p)| slot > p.blockhash_slot + BLOCKHASH_VALID_SLOTS).map(|(s, _)| *s).collect();
        dead.into_iter().filter_map(|s| self.pending.remove(&s)).map(|pending| Outcome::Expired { pending }).collect()
    }

    /// Transactions due for a resend now.
    pub fn due_resends(&mut self, now_ns: u64, interval_ms: u64, max_buy_age_ms: u64) -> Vec<Pending> {
        let mut out = Vec::new();
        for p in self.pending.values_mut() {
            if now_ns.saturating_sub(p.last_sent_ns) < interval_ms * 1_000_000 {
                continue;
            }
            if p.side == Side::Buy && now_ns.saturating_sub(p.signal_recv_ns) > max_buy_age_ms * 1_000_000 {
                continue;
            }
            p.last_sent_ns = now_ns;
            out.push(p.clone());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pending(side: Side, sig: u8) -> Pending {
        Pending {
            copy_id: 1,
            side,
            tx: SignedTx { signature: Signature::from([sig; 64]), wire: vec![], base64: String::new() },
            signal_recv_ns: 0,
            first_sent_ns: 0,
            last_sent_ns: 0,
            blockhash_slot: 100,
            helius_tier: None,
        }
    }
    #[test]
    fn resend_rules_and_expiry() {
        let mut t = Tracker::default();
        t.track(pending(Side::Buy, 1));
        t.track(pending(Side::Sell, 2));
        // 500 ms later: both due
        assert_eq!(t.due_resends(500_000_000, 400, 2000).len(), 2);
        // 3 s after the signal: the buy is past max age; only the sell resends
        let r = t.due_resends(3_000_000_000, 400, 2000);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].side, Side::Sell);
        assert!(t.on_slot(250).is_empty());
        assert_eq!(t.on_slot(251).len(), 2);
        assert!(t.is_empty());
    }
}
