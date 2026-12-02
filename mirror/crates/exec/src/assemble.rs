//! Transaction assembly and signing. Layout:
//! [SetComputeUnitLimit, SetComputeUnitPrice, venue instructions..., tip].
//! Legacy messages for native venues; v0 with lookup tables for Jupiter
//! routes. Signing happens exactly once per copy; resends reuse the bytes.
use anyhow::{Context, Result};
use base64::Engine;
use mirror_common::ids::pk;
use solana_sdk::message::AddressLookupTableAccount;
use solana_sdk::hash::Hash;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::message::{v0, Message, VersionedMessage};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signature, Signer};
use solana_sdk::transaction::VersionedTransaction;

pub fn ix_cu_limit(units: u32) -> Instruction {
    let mut d = vec![2u8];
    d.extend_from_slice(&units.to_le_bytes());
    Instruction { program_id: pk::COMPUTE_BUDGET(), accounts: vec![], data: d }
}

pub fn ix_cu_price(micro_lamports: u64) -> Instruction {
    let mut d = vec![3u8];
    d.extend_from_slice(&micro_lamports.to_le_bytes());
    Instruction { program_id: pk::COMPUTE_BUDGET(), accounts: vec![], data: d }
}

pub fn ix_transfer(from: &Pubkey, to: &Pubkey, lamports: u64) -> Instruction {
    let mut d = 2u32.to_le_bytes().to_vec();
    d.extend_from_slice(&lamports.to_le_bytes());
    Instruction { program_id: pk::SYSTEM_PROGRAM(), accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)], data: d }
}

#[derive(Debug, Clone)]
pub struct SignedTx {
    pub signature: Signature,
    pub wire: Vec<u8>,
    pub base64: String,
}

pub struct TxParts<'a> {
    pub payer: &'a Keypair,
    pub cu_limit: u32,
    pub cu_price: u64,
    pub ixs: Vec<Instruction>,
    pub tip: Option<(Pubkey, u64)>,
    pub alts: Vec<AddressLookupTableAccount>,
    pub blockhash: Hash,
}

pub fn sign_tx(p: TxParts<'_>) -> Result<SignedTx> {
    let payer = p.payer.pubkey();
    let mut ixs = Vec::with_capacity(p.ixs.len() + 3);
    ixs.push(ix_cu_limit(p.cu_limit));
    ixs.push(ix_cu_price(p.cu_price));
    ixs.extend(p.ixs);
    if let Some((to, amt)) = p.tip {
        ixs.push(ix_transfer(&payer, &to, amt));
    }
    let msg = if p.alts.is_empty() {
        VersionedMessage::Legacy(Message::new_with_blockhash(&ixs, Some(&payer), &p.blockhash))
    } else {
        VersionedMessage::V0(v0::Message::try_compile(&payer, &ixs, &p.alts, p.blockhash).context("compile v0")?)
    };
    let tx = VersionedTransaction::try_new(msg, &[p.payer]).context("sign")?;
    let wire = bincode::serialize(&tx).context("serialize")?;
    if wire.len() > 1232 {
        anyhow::bail!("transaction too large: {} bytes", wire.len());
    }
    Ok(SignedTx { signature: tx.signatures[0], base64: base64::engine::general_purpose::STANDARD.encode(&wire), wire })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_and_parse_back() {
        let kp = Keypair::new();
        let tip_to = Pubkey::new_unique();
        let s = sign_tx(TxParts {
            payer: &kp,
            cu_limit: 150_000,
            cu_price: 200_000,
            ixs: vec![Instruction::new_with_bytes(Pubkey::new_unique(), &[1], vec![AccountMeta::new(kp.pubkey(), true)])],
            tip: Some((tip_to, 1_000_000)),
            alts: vec![],
            blockhash: Hash::new_from_array([1; 32]),
        })
        .unwrap();
        let (v, _) = mirror_common::tx::TxView::from_wire(&s.wire, 0, None).unwrap();
        assert_eq!(v.signature, s.signature);
        assert_eq!(v.instructions.len(), 4);
        assert_eq!(v.key(v.instructions[0].program_idx), Some(&pk::COMPUTE_BUDGET()));
        assert_eq!(v.instructions[1].data[0], 3);
        assert_eq!(v.key(v.instructions[3].program_idx), Some(&pk::SYSTEM_PROGRAM()));
        assert!(v.mentions(&tip_to));
    }
}
