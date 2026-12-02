//! Helius feeds (docs: helius.dev, see docs/SOURCES.md):
//! * `preconfSubscribe` (wss://beta.helius-rpc.com) — binary frames.
//!   Type 1 (transaction): [0]=1, slot u64 LE [1..9], tx index u64 LE
//!   [9..17], status u8 [17] (0 failed, 1 success, 2 unknown), wire tx [18..].
//!   Type 128 (slot status): [0]=128, slot u64 LE [1..9], status u8 [9].
//! * `preprocessedSubscribe` (same host) — binary frames: version u8 (=1),
//!   slot u64 LE [1..9], signature [9..73], wire tx [73..]. No meta.
//! * `transactionSubscribe` (Enhanced WS) — JSON with full meta.
//! Duplicates across sources are expected; the racer dedupes by signature.
use crate::{Payload, Signal, SlotStatus};
use anyhow::{bail, Context, Result};
use mirror_common::tx::TxView;
use mirror_common::types::SourceKind;
use serde_json::{json, Value};

pub fn parse_preconf(frame: &[u8], recv_ns: u64) -> Result<Option<Signal>> {
    let Some(&kind) = frame.first() else { bail!("empty frame") };
    match kind {
        1 => {
            if frame.len() < 19 {
                bail!("short preconf tx frame");
            }
            let slot = u64::from_le_bytes(frame[1..9].try_into().unwrap());
            let idx = u64::from_le_bytes(frame[9..17].try_into().unwrap());
            let executed = match frame[17] {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            };
            let (tx, _) = TxView::from_wire(&frame[18..], slot, Some(idx))?;
            Ok(Some(Signal { source: SourceKind::Preconf, recv_ns, payload: Payload::PreExec { tx: Box::new(tx), executed } }))
        }
        128 => {
            if frame.len() < 10 {
                bail!("short slot frame");
            }
            let slot = u64::from_le_bytes(frame[1..9].try_into().unwrap());
            Ok(Some(Signal { source: SourceKind::Preconf, recv_ns, payload: Payload::Slot { slot, status: SlotStatus::Other } }))
        }
        _ => Ok(None), // unknown frame types are ignored (forward compatible)
    }
}

pub fn parse_preprocessed(frame: &[u8], recv_ns: u64) -> Result<Signal> {
    if frame.len() < 74 || frame[0] != 1 {
        bail!("bad preprocessed frame (len {}, version {:?})", frame.len(), frame.first());
    }
    let slot = u64::from_le_bytes(frame[1..9].try_into().unwrap());
    let (tx, _) = TxView::from_wire(&frame[73..], slot, None)?;
    if tx.signature.as_ref() != &frame[9..73] {
        bail!("signature mismatch in preprocessed frame");
    }
    Ok(Signal { source: SourceKind::Preprocessed, recv_ns, payload: Payload::PreExec { tx: Box::new(tx), executed: None } })
}

pub fn preconf_subscribe(leaders: &[String]) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": "preconfSubscribe", "params": [{"signerInclude": leaders}]}).to_string()
}

pub fn preprocessed_subscribe(leaders: &[String]) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": "preprocessedSubscribe", "params": [{"accountInclude": leaders}]}).to_string()
}

/// Enhanced WS `transactionSubscribe` at processed commitment.
/// TODO_VERIFY on the server: whether `maxSupportedTransactionVersion: 1`
/// is accepted (needed once leaders send v1 transactions).
pub fn transaction_subscribe(leaders: &[String]) -> String {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "transactionSubscribe",
        "params": [
            {"accountInclude": leaders, "vote": false, "failed": false},
            {"commitment": "processed", "encoding": "json", "transactionDetails": "full", "maxSupportedTransactionVersion": 0}
        ]
    })
    .to_string()
}

/// Parse a `transactionNotification`. Returns None for other messages
/// (subscription acks, pings).
pub fn parse_transaction_notification(text: &str, recv_ns: u64) -> Result<Option<Signal>> {
    let v: Value = serde_json::from_str(text).context("json")?;
    if v.get("method").and_then(Value::as_str) != Some("transactionNotification") {
        return Ok(None);
    }
    let r = &v["params"]["result"];
    let slot = r["slot"].as_u64().unwrap_or(0);
    let inner = &r["transaction"];
    let shaped = json!({"slot": slot, "transaction": inner["transaction"], "meta": inner["meta"]});
    let tx = TxView::from_rpc_json(&shaped)?;
    Ok(Some(Signal { source: SourceKind::HeliusWs, recv_ns, payload: Payload::Executed(Box::new(tx)) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::message::Message;
    use solana_sdk::signature::{Keypair, Signer};
    use solana_sdk::transaction::Transaction;

    fn wire() -> (Vec<u8>, solana_sdk::signature::Signature) {
        let kp = Keypair::new();
        let ix = solana_sdk::instruction::Instruction::new_with_bytes(solana_sdk::pubkey::Pubkey::new_unique(), &[1, 2, 3], vec![]);
        let msg = Message::new(&[ix], Some(&kp.pubkey()));
        let tx = Transaction::new(&[&kp], msg, solana_sdk::hash::Hash::new_from_array([3u8; 32]));
        (bincode::serialize(&tx).unwrap(), tx.signatures[0])
    }

    #[test]
    fn preconf_frames() {
        let (w, sig) = wire();
        let mut f = vec![1u8];
        f.extend_from_slice(&42u64.to_le_bytes());
        f.extend_from_slice(&7u64.to_le_bytes());
        f.push(1);
        f.extend_from_slice(&w);
        let s = parse_preconf(&f, 9).unwrap().unwrap();
        match s.payload {
            Payload::PreExec { tx, executed } => {
                assert_eq!((tx.slot, tx.tx_index, executed, tx.signature), (42, Some(7), Some(true), sig));
            }
            _ => panic!(),
        }
        let mut slot = vec![128u8];
        slot.extend_from_slice(&43u64.to_le_bytes());
        slot.push(1);
        assert!(matches!(parse_preconf(&slot, 0).unwrap().unwrap().payload, Payload::Slot { slot: 43, .. }));
        assert!(parse_preconf(&[1, 2], 0).is_err());
        assert!(parse_preconf(&[200], 0).unwrap().is_none());
    }

    #[test]
    fn preprocessed_frames() {
        let (w, sig) = wire();
        let mut f = vec![1u8];
        f.extend_from_slice(&5u64.to_le_bytes());
        f.extend_from_slice(sig.as_ref());
        f.extend_from_slice(&w);
        let s = parse_preprocessed(&f, 0).unwrap();
        assert!(matches!(s.payload, Payload::PreExec { executed: None, .. }));
        f[10] ^= 1;
        assert!(parse_preprocessed(&f, 0).is_err());
    }

    #[test]
    fn transaction_notification_from_fixture() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pumpswap/2555CvQzYLxg2cMW.json");
        let fx: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let note = json!({"jsonrpc":"2.0","method":"transactionNotification","params":{"subscription":1,"result":{
            "transaction":{"transaction": fx["transaction"], "meta": fx["meta"], "version": 0},
            "signature": fx["transaction"]["signatures"][0], "slot": fx["slot"]}}});
        let s = parse_transaction_notification(&note.to_string(), 0).unwrap().unwrap();
        let Payload::Executed(tx) = s.payload else { panic!() };
        let mut want = TxView::from_rpc_json(&fx).unwrap();
        want.tx_index = None; // notifications carry no transaction index
        assert_eq!(tx, Box::new(want));
        assert!(parse_transaction_notification(r#"{"jsonrpc":"2.0","result":5,"id":1}"#, 0).unwrap().is_none());
    }
}
