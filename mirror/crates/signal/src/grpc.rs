//! Yellowstone gRPC / Helius LaserStream adapter.
//!
//! One subscription carries: executed transactions touching any leader
//! (with meta), account updates for the state plane (wallets, leaders'
//! token accounts via memcmp on the owner field, pump singletons, tracked
//! pools), all slot statuses, and block meta (blockhash for signing).
//! `from_slot` replays missed history after a reconnect (LaserStream keeps
//! ~48 h per Helius docs).
use crate::{Payload, Signal, SignalTx, SlotStatus};
use anyhow::{anyhow, Context, Result};
use futures::{SinkExt, StreamExt};
use mirror_common::ids::pk;
use mirror_common::tx::{AltLookup, InnerIxs, Ix, TokenBal, TxMeta, TxView};
use mirror_common::types::SourceKind;
use mirror_common::Pubkey;
use mirror_state::AccountUpdate;
use solana_sdk::signature::Signature;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use yellowstone_grpc_client::GeyserGrpcClient;
use yellowstone_grpc_proto::prelude::{
    subscribe_request_filter_accounts_filter::Filter, subscribe_request_filter_accounts_filter_memcmp::Data, subscribe_update::UpdateOneof, CommitmentLevel, SubscribeRequest,
    SubscribeRequestFilterAccounts, SubscribeRequestFilterAccountsFilter, SubscribeRequestFilterAccountsFilterMemcmp, SubscribeRequestFilterBlocksMeta, SubscribeRequestFilterSlots,
    SubscribeRequestFilterTransactions, SubscribeRequestPing, SubscribeUpdateTransaction,
};

/// What to subscribe to; rebuilt whenever leaders or tracked pools change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interest {
    pub leaders: Vec<Pubkey>,
    /// Accounts streamed as-is (wallets, singletons, pools, vaults, curves).
    pub accounts: Vec<Pubkey>,
    /// Owners whose SPL/Token-2022 token accounts are streamed.
    pub token_owners: Vec<Pubkey>,
}

pub fn build_request(i: &Interest, from_slot: Option<u64>) -> SubscribeRequest {
    let s = |v: &[Pubkey]| v.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let mut transactions = HashMap::new();
    if !i.leaders.is_empty() {
        transactions.insert("leaders".to_string(), SubscribeRequestFilterTransactions { vote: Some(false), failed: Some(false), account_include: s(&i.leaders), ..Default::default() });
    }
    let mut accounts = HashMap::new();
    if !i.accounts.is_empty() {
        accounts.insert("static".to_string(), SubscribeRequestFilterAccounts { account: s(&i.accounts), ..Default::default() });
    }
    for (n, owner) in i.token_owners.iter().enumerate() {
        accounts.insert(
            format!("tok{n}"),
            SubscribeRequestFilterAccounts {
                owner: vec![pk::TOKEN_PROGRAM().to_string(), pk::TOKEN_2022_PROGRAM().to_string()],
                filters: vec![SubscribeRequestFilterAccountsFilter {
                    filter: Some(Filter::Memcmp(SubscribeRequestFilterAccountsFilterMemcmp { offset: 32, data: Some(Data::Bytes(owner.to_bytes().to_vec())) })),
                }],
                ..Default::default()
            },
        );
    }
    SubscribeRequest {
        accounts,
        transactions,
        slots: HashMap::from([("slots".to_string(), SubscribeRequestFilterSlots { filter_by_commitment: Some(false), interslot_updates: Some(false) })]),
        blocks_meta: HashMap::from([("bm".to_string(), SubscribeRequestFilterBlocksMeta {})]),
        commitment: Some(CommitmentLevel::Processed as i32),
        from_slot,
        ..Default::default()
    }
}

fn pk_from(b: &[u8]) -> Result<Pubkey> {
    Pubkey::try_from(b).map_err(|_| anyhow!("bad pubkey len {}", b.len()))
}

/// Convert a gRPC transaction update into a `TxView` (with meta).
pub fn tx_from_proto(u: &SubscribeUpdateTransaction) -> Result<TxView> {
    let info = u.transaction.as_ref().context("no tx info")?;
    let tx = info.transaction.as_ref().context("no tx")?;
    let msg = tx.message.as_ref().context("no message")?;
    let header = msg.header.as_ref().context("no header")?;
    let signature = Signature::try_from(info.signature.as_slice()).map_err(|_| anyhow!("bad signature"))?;
    let mut keys = msg.account_keys.iter().map(|k| pk_from(k)).collect::<Result<Vec<_>>>()?;
    let num_static = keys.len();
    let instructions = msg.instructions.iter().map(|ix| Ix { program_idx: ix.program_id_index as u8, accounts: ix.accounts.clone(), data: ix.data.clone(), stack_height: 1 }).collect();
    let lookups = msg
        .address_table_lookups
        .iter()
        .map(|l| Ok(AltLookup { table: pk_from(&l.account_key)?, writable: l.writable_indexes.clone(), readonly: l.readonly_indexes.clone() }))
        .collect::<Result<Vec<_>>>()?;
    let mut meta_out = None;
    let mut alts_resolved = lookups.is_empty();
    if let Some(m) = &info.meta {
        for k in m.loaded_writable_addresses.iter().chain(m.loaded_readonly_addresses.iter()) {
            keys.push(pk_from(k)?);
        }
        alts_resolved = true;
        let tok = |v: &[yellowstone_grpc_proto::prelude::TokenBalance]| -> Result<Vec<TokenBal>> {
            v.iter()
                .map(|t| {
                    let ui = t.ui_token_amount.as_ref().context("ui amount")?;
                    Ok(TokenBal {
                        account_index: t.account_index as u8,
                        mint: Pubkey::from_str(&t.mint).map_err(|e| anyhow!("mint: {e}"))?,
                        owner: Pubkey::from_str(&t.owner).ok(),
                        program: Pubkey::from_str(&t.program_id).ok(),
                        amount: ui.amount.parse().context("amount")?,
                        decimals: ui.decimals as u8,
                    })
                })
                .collect()
        };
        meta_out = Some(TxMeta {
            failed: m.err.is_some(),
            fee: m.fee,
            pre_balances: m.pre_balances.clone(),
            post_balances: m.post_balances.clone(),
            pre_token: tok(&m.pre_token_balances)?,
            post_token: tok(&m.post_token_balances)?,
            inner: m
                .inner_instructions
                .iter()
                .map(|g| InnerIxs {
                    index: g.index as u8,
                    ixs: g
                        .instructions
                        .iter()
                        .map(|i| Ix { program_idx: i.program_id_index as u8, accounts: i.accounts.clone(), data: i.data.clone(), stack_height: i.stack_height.unwrap_or(0) as u8 })
                        .collect(),
                })
                .collect(),
            cu_consumed: m.compute_units_consumed,
        });
    }
    Ok(TxView {
        signature,
        slot: u.slot,
        tx_index: Some(info.index),
        account_keys: keys,
        num_static_keys: num_static,
        num_required_signatures: header.num_required_signatures as u8,
        num_readonly_signed: header.num_readonly_signed_accounts as u8,
        num_readonly_unsigned: header.num_readonly_unsigned_accounts as u8,
        lookups,
        alts_resolved,
        instructions,
        meta: meta_out,
    })
}

fn slot_status(s: i32) -> SlotStatus {
    match s {
        0 => SlotStatus::Processed,
        1 => SlotStatus::Confirmed,
        2 => SlotStatus::Finalized,
        3 => SlotStatus::FirstShred,
        6 => SlotStatus::Dead,
        _ => SlotStatus::Other,
    }
}

/// Run the subscription forever. `interest` is re-read on every reconnect
/// and whenever `refresh` fires (filters are replaced in place).
pub async fn run(endpoint: String, x_token: Option<String>, interest: Arc<parking_lot::RwLock<Interest>>, mut refresh: tokio::sync::watch::Receiver<()>, sig: SignalTx) {
    let src = SourceKind::Grpc;
    let mut last_slot: Option<u64> = None;
    let mut backoff = Duration::from_millis(200);
    loop {
        let res: Result<()> = async {
            let mut client = GeyserGrpcClient::build_from_shared(endpoint.clone())?
                .x_token(x_token.clone())?
                .tls_config(yellowstone_grpc_client::ClientTlsConfig::new().with_native_roots())?
                .connect_timeout(Duration::from_secs(5))
                .tcp_nodelay(true)
                .http2_adaptive_window(true)
                .max_decoding_message_size(64 * 1024 * 1024)
                .connect()
                .await?;
            // Replay from a little before the last slot we saw.
            let from = last_slot.map(|s| s.saturating_sub(4));
            let req = build_request(&interest.read(), from);
            let (mut sink, mut stream) = client.subscribe_with_request(Some(req)).await?;
            tracing::info!(feed = "laserstream", ?from, "subscribed");
            sig.health.connected(src, true);
            backoff = Duration::from_millis(200);
            loop {
                tokio::select! {
                    m = stream.next() => {
                        let Some(m) = m else { anyhow::bail!("stream ended") };
                        let m = m?;
                        let recv_ns = mirror_common::clock::now_ns();
                        sig.health.frame(src);
                        match m.update_oneof {
                            Some(UpdateOneof::Transaction(t)) => match tx_from_proto(&t) {
                                Ok(tx) => sig.send(Signal { source: src, recv_ns, payload: Payload::Executed(Box::new(tx)) }),
                                Err(e) => tracing::warn!("grpc tx convert: {e:#}"),
                            },
                            Some(UpdateOneof::Account(a)) => {
                                if let Some(info) = a.account {
                                    if let (Ok(pubkey), Ok(owner)) = (pk_from(&info.pubkey), pk_from(&info.owner)) {
                                        let u = AccountUpdate { pubkey, owner, lamports: info.lamports, data: info.data, slot: a.slot };
                                        sig.send(Signal { source: src, recv_ns, payload: Payload::Account(Box::new(u)) });
                                    }
                                }
                            }
                            Some(UpdateOneof::Slot(s)) => {
                                last_slot = Some(last_slot.unwrap_or(0).max(s.slot));
                                sig.send(Signal { source: src, recv_ns, payload: Payload::Slot { slot: s.slot, status: slot_status(s.status) } });
                            }
                            Some(UpdateOneof::BlockMeta(b)) => {
                                if let Ok(hash) = solana_sdk::hash::Hash::from_str(&b.blockhash) {
                                    sig.send(Signal { source: src, recv_ns, payload: Payload::Blockhash { hash, slot: b.slot } });
                                }
                            }
                            Some(UpdateOneof::Ping(_)) => {
                                sink.send(SubscribeRequest { ping: Some(SubscribeRequestPing { id: 1 }), ..Default::default() }).await?;
                            }
                            _ => {}
                        }
                    }
                    r = refresh.changed() => {
                        if r.is_err() { anyhow::bail!("refresh channel closed") }
                        let req = build_request(&interest.read(), None);
                        sink.send(req).await?;
                        tracing::info!(feed = "laserstream", "filters updated");
                    }
                }
            }
        }
        .await;
        if let Err(e) = res {
            tracing::warn!(feed = "laserstream", "disconnected: {}", crate::ws::redact_url(&format!("{e:#}")));
        }
        sig.health.connected(src, false);
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yellowstone_grpc_proto::prelude::*;

    /// Build the proto a gRPC server would send for a fixture tx.
    fn proto_of(tx: &TxView) -> SubscribeUpdateTransaction {
        let m = tx.meta.as_ref().unwrap();
        let tb = |v: &[mirror_common::tx::TokenBal]| {
            v.iter()
                .map(|t| TokenBalance {
                    account_index: t.account_index as u32,
                    mint: t.mint.to_string(),
                    ui_token_amount: Some(UiTokenAmount { ui_amount: 0.0, decimals: t.decimals as u32, amount: t.amount.to_string(), ui_amount_string: String::new() }),
                    owner: t.owner.map(|o| o.to_string()).unwrap_or_default(),
                    program_id: t.program.map(|o| o.to_string()).unwrap_or_default(),
                })
                .collect()
        };
        let n_lookup_w: usize = tx.lookups.iter().map(|l| l.writable.len()).sum();
        let loaded = &tx.account_keys[tx.num_static_keys..];
        SubscribeUpdateTransaction {
            slot: tx.slot,
            bank_id: 0,
            transaction: Some(SubscribeUpdateTransactionInfo {
                signature: tx.signature.as_ref().to_vec(),
                is_vote: false,
                index: 3,
                transaction: Some(Transaction {
                    signatures: vec![tx.signature.as_ref().to_vec()],
                    message: Some(Message {
                        header: Some(MessageHeader {
                            num_required_signatures: tx.num_required_signatures as u32,
                            num_readonly_signed_accounts: tx.num_readonly_signed as u32,
                            num_readonly_unsigned_accounts: tx.num_readonly_unsigned as u32,
                        }),
                        account_keys: tx.account_keys[..tx.num_static_keys].iter().map(|k| k.to_bytes().to_vec()).collect(),
                        recent_blockhash: vec![0; 32],
                        instructions: tx.instructions.iter().map(|i| CompiledInstruction { program_id_index: i.program_idx as u32, accounts: i.accounts.clone(), data: i.data.clone() }).collect(),
                        versioned: !tx.lookups.is_empty(),
                        address_table_lookups: tx
                            .lookups
                            .iter()
                            .map(|l| MessageAddressTableLookup { account_key: l.table.to_bytes().to_vec(), writable_indexes: l.writable.clone(), readonly_indexes: l.readonly.clone() })
                            .collect(),
                        config: None,
                    }),
                }),
                meta: Some(TransactionStatusMeta {
                    err: None,
                    fee: m.fee,
                    pre_balances: m.pre_balances.clone(),
                    post_balances: m.post_balances.clone(),
                    inner_instructions: m
                        .inner
                        .iter()
                        .map(|g| InnerInstructions {
                            index: g.index as u32,
                            instructions: g
                                .ixs
                                .iter()
                                .map(|i| InnerInstruction { program_id_index: i.program_idx as u32, accounts: i.accounts.clone(), data: i.data.clone(), stack_height: Some(i.stack_height as u32) })
                                .collect(),
                        })
                        .collect(),
                    pre_token_balances: tb(&m.pre_token),
                    post_token_balances: tb(&m.post_token),
                    loaded_writable_addresses: loaded[..n_lookup_w].iter().map(|k| k.to_bytes().to_vec()).collect(),
                    loaded_readonly_addresses: loaded[n_lookup_w..].iter().map(|k| k.to_bytes().to_vec()).collect(),
                    compute_units_consumed: m.cu_consumed,
                    ..Default::default()
                }),
            }),
        }
    }

    #[test]
    fn proto_roundtrip_over_fixtures() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let mut n = 0;
        for venue in ["pump_curve", "pumpswap", "raydium_cpmm", "jupiter"] {
            for f in std::fs::read_dir(root.join(venue)).unwrap() {
                let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(f.unwrap().path()).unwrap()).unwrap();
                let mut want = TxView::from_rpc_json(&v).unwrap();
                assert!(want.tx_index.is_some());
                let got = tx_from_proto(&proto_of(&want)).unwrap();
                want.tx_index = Some(3);
                assert_eq!(got, want);
                n += 1;
            }
        }
        assert!(n >= 40);
    }

    #[test]
    fn request_shape() {
        let l = Pubkey::new_unique();
        let r = build_request(&Interest { leaders: vec![l], accounts: vec![l], token_owners: vec![l, Pubkey::new_unique()] }, Some(9));
        assert_eq!(r.transactions["leaders"].account_include, vec![l.to_string()]);
        assert_eq!(r.transactions["leaders"].failed, Some(false));
        assert_eq!(r.accounts.len(), 3);
        assert_eq!(r.from_slot, Some(9));
        assert_eq!(r.commitment, Some(CommitmentLevel::Processed as i32));
    }
}
