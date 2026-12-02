//! A normalized transaction representation that every feed converts into:
//! RPC/WS JSON (with meta), Yellowstone gRPC (with meta, converted in the
//! signal crate) and raw wire bytes (legacy / v0 / v1, no meta) from shreds,
//! preconfirmations and preprocessed streams.
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Signature;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ix {
    pub program_idx: u8,
    pub accounts: Vec<u8>,
    pub data: Vec<u8>,
    /// 1 = top-level, 2+ = CPI depth. Unknown → 0.
    pub stack_height: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerIxs {
    /// Index of the top-level instruction these belong to.
    pub index: u8,
    pub ixs: Vec<Ix>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenBal {
    pub account_index: u8,
    pub mint: Pubkey,
    pub owner: Option<Pubkey>,
    pub program: Option<Pubkey>,
    pub amount: u64,
    pub decimals: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMeta {
    pub failed: bool,
    pub fee: u64,
    pub pre_balances: Vec<u64>,
    pub post_balances: Vec<u64>,
    pub pre_token: Vec<TokenBal>,
    pub post_token: Vec<TokenBal>,
    pub inner: Vec<InnerIxs>,
    pub cu_consumed: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AltLookup {
    pub table: Pubkey,
    pub writable: Vec<u8>,
    pub readonly: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxView {
    pub signature: Signature,
    pub slot: u64,
    pub tx_index: Option<u64>,
    /// Static keys followed by loaded writable then loaded readonly keys
    /// (when resolved). Indexes in instructions refer to this list.
    pub account_keys: Vec<Pubkey>,
    pub num_static_keys: usize,
    pub num_required_signatures: u8,
    pub num_readonly_signed: u8,
    pub num_readonly_unsigned: u8,
    pub lookups: Vec<AltLookup>,
    /// False when the tx uses lookup tables we have not resolved yet.
    pub alts_resolved: bool,
    pub instructions: Vec<Ix>,
    pub meta: Option<TxMeta>,
}

impl TxView {
    pub fn fee_payer(&self) -> Option<&Pubkey> {
        self.account_keys.first()
    }

    pub fn signers(&self) -> &[Pubkey] {
        let n = (self.num_required_signatures as usize).min(self.account_keys.len());
        &self.account_keys[..n]
    }

    pub fn is_signer(&self, pk: &Pubkey) -> bool {
        self.signers().iter().any(|s| s == pk)
    }

    pub fn key(&self, idx: u8) -> Option<&Pubkey> {
        self.account_keys.get(idx as usize)
    }

    pub fn index_of(&self, pk: &Pubkey) -> Option<usize> {
        self.account_keys.iter().position(|k| k == pk)
    }

    pub fn mentions(&self, pk: &Pubkey) -> bool {
        self.account_keys.iter().any(|k| k == pk)
    }

    /// Iterate (instruction, is_top_level) over top-level and inner
    /// instructions in execution order.
    pub fn all_instructions(&self) -> Vec<(&Ix, bool)> {
        let mut out = Vec::with_capacity(self.instructions.len() * 2);
        for (i, ix) in self.instructions.iter().enumerate() {
            out.push((ix, true));
            if let Some(meta) = &self.meta {
                if let Some(inner) = meta.inner.iter().find(|g| g.index as usize == i) {
                    for iix in &inner.ixs {
                        out.push((iix, false));
                    }
                }
            }
        }
        out
    }

    /// Fill in lookup-table keys from a resolver (raw path).
    pub fn resolve_alts(&mut self, mut get: impl FnMut(&Pubkey) -> Option<Vec<Pubkey>>) -> bool {
        if self.alts_resolved {
            return true;
        }
        let mut writable = Vec::new();
        let mut readonly = Vec::new();
        for l in &self.lookups {
            let Some(table) = get(&l.table) else { return false };
            for &i in &l.writable {
                match table.get(i as usize) {
                    Some(k) => writable.push(*k),
                    None => return false,
                }
            }
            for &i in &l.readonly {
                match table.get(i as usize) {
                    Some(k) => readonly.push(*k),
                    None => return false,
                }
            }
        }
        self.account_keys.truncate(self.num_static_keys);
        self.account_keys.extend(writable);
        self.account_keys.extend(readonly);
        self.alts_resolved = true;
        true
    }

    /// Parse a signed transaction in Solana wire format (legacy, v0 or v1).
    /// Returns the view and the number of bytes consumed.
    pub fn from_wire(bytes: &[u8], slot: u64, tx_index: Option<u64>) -> Result<(TxView, usize)> {
        use agave_transaction_view::transaction_view::TransactionView;
        let (tv, used) = TransactionView::try_new_unsanitized_from_prefix(bytes)
            .map_err(|e| anyhow!("wire parse: {e:?}"))?;
        let sig_bytes = tv
            .signatures()
            .first()
            .ok_or_else(|| anyhow!("no signature"))?
            .as_ref()
            .to_vec();
        let signature = Signature::try_from(sig_bytes.as_slice()).map_err(|_| anyhow!("bad sig"))?;
        let keys: Vec<Pubkey> = tv
            .static_account_keys()
            .iter()
            .map(|k| Pubkey::new_from_array(k.to_bytes()))
            .collect();
        let num_static = keys.len();
        let instructions = tv
            .instructions_iter()
            .map(|ix| Ix {
                program_idx: ix.program_id_index,
                accounts: ix.accounts.to_vec(),
                data: ix.data.to_vec(),
                stack_height: 1,
            })
            .collect();
        let lookups: Vec<AltLookup> = tv
            .address_table_lookup_iter()
            .map(|l| AltLookup {
                table: Pubkey::new_from_array(l.account_key.to_bytes()),
                writable: l.writable_indexes.to_vec(),
                readonly: l.readonly_indexes.to_vec(),
            })
            .collect();
        let alts_resolved = lookups.is_empty();
        Ok((
            TxView {
                signature,
                slot,
                tx_index,
                account_keys: keys,
                num_static_keys: num_static,
                num_required_signatures: tv.num_required_signatures(),
                num_readonly_signed: tv.num_readonly_signed_static_accounts(),
                num_readonly_unsigned: tv.num_readonly_unsigned_static_accounts(),
                lookups,
                alts_resolved,
                instructions,
                meta: None,
            },
            used,
        ))
    }

    /// Parse the JSON returned by `getTransaction` / `transactionSubscribe`
    /// with `encoding: "json"`.
    pub fn from_rpc_json(v: &Value) -> Result<TxView> {
        let slot = v.get("slot").and_then(Value::as_u64).unwrap_or(0);
        let tx = v.get("transaction").context("missing transaction")?;
        let msg = tx.get("message").context("missing message")?;
        let sig_str = tx
            .get("signatures")
            .and_then(|s| s.get(0))
            .and_then(Value::as_str)
            .context("missing signature")?;
        let signature = Signature::from_str(sig_str).map_err(|e| anyhow!("sig: {e}"))?;
        let mut keys = Vec::new();
        for k in msg.get("accountKeys").and_then(Value::as_array).context("accountKeys")? {
            let s = k.as_str().or_else(|| k.get("pubkey").and_then(Value::as_str)).context("key")?;
            keys.push(Pubkey::from_str(s).map_err(|e| anyhow!("key: {e}"))?);
        }
        let num_static = keys.len();
        let header = msg.get("header");
        let h = |n: &str| header.and_then(|h| h.get(n)).and_then(Value::as_u64).unwrap_or(0) as u8;
        let instructions = msg
            .get("instructions")
            .and_then(Value::as_array)
            .context("instructions")?
            .iter()
            .map(json_ix)
            .collect::<Result<Vec<_>>>()?;
        let lookups = msg
            .get("addressTableLookups")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| {
                        Some(AltLookup {
                            table: Pubkey::from_str(l.get("accountKey")?.as_str()?).ok()?,
                            writable: u8_arr(l.get("writableIndexes")?),
                            readonly: u8_arr(l.get("readonlyIndexes")?),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let mut meta_out = None;
        let mut alts_resolved = lookups.is_empty();
        if let Some(meta) = v.get("meta").filter(|m| !m.is_null()) {
            if let Some(la) = meta.get("loadedAddresses") {
                for part in ["writable", "readonly"] {
                    if let Some(arr) = la.get(part).and_then(Value::as_array) {
                        for k in arr {
                            keys.push(Pubkey::from_str(k.as_str().context("loaded key")?).map_err(|e| anyhow!("{e}"))?);
                        }
                    }
                }
                alts_resolved = true;
            }
            let failed = meta.get("err").map(|e| !e.is_null()).unwrap_or(false);
            let fee = meta.get("fee").and_then(Value::as_u64).unwrap_or(0);
            let bal = |n: &str| -> Vec<u64> {
                meta.get(n)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default()
            };
            let tok = |n: &str| -> Result<Vec<TokenBal>> {
                let mut out = Vec::new();
                if let Some(arr) = meta.get(n).and_then(Value::as_array) {
                    for t in arr {
                        let ui = t.get("uiTokenAmount").context("uiTokenAmount")?;
                        out.push(TokenBal {
                            account_index: t.get("accountIndex").and_then(Value::as_u64).context("accountIndex")? as u8,
                            mint: Pubkey::from_str(t.get("mint").and_then(Value::as_str).context("mint")?)
                                .map_err(|e| anyhow!("{e}"))?,
                            owner: t.get("owner").and_then(Value::as_str).and_then(|s| Pubkey::from_str(s).ok()),
                            program: t.get("programId").and_then(Value::as_str).and_then(|s| Pubkey::from_str(s).ok()),
                            amount: ui
                                .get("amount")
                                .and_then(Value::as_str)
                                .context("amount")?
                                .parse()
                                .context("amount int")?,
                            decimals: ui.get("decimals").and_then(Value::as_u64).unwrap_or(0) as u8,
                        });
                    }
                }
                Ok(out)
            };
            let mut inner = Vec::new();
            if let Some(arr) = meta.get("innerInstructions").and_then(Value::as_array) {
                for g in arr {
                    inner.push(InnerIxs {
                        index: g.get("index").and_then(Value::as_u64).context("inner index")? as u8,
                        ixs: g
                            .get("instructions")
                            .and_then(Value::as_array)
                            .context("inner ixs")?
                            .iter()
                            .map(json_ix)
                            .collect::<Result<Vec<_>>>()?,
                    });
                }
            }
            meta_out = Some(TxMeta {
                failed,
                fee,
                pre_balances: bal("preBalances"),
                post_balances: bal("postBalances"),
                pre_token: tok("preTokenBalances")?,
                post_token: tok("postTokenBalances")?,
                inner,
                cu_consumed: meta.get("computeUnitsConsumed").and_then(Value::as_u64),
            });
        }
        Ok(TxView {
            signature,
            slot,
            tx_index: v.get("transactionIndex").and_then(Value::as_u64),
            account_keys: keys,
            num_static_keys: num_static,
            num_required_signatures: h("numRequiredSignatures"),
            num_readonly_signed: h("numReadonlySignedAccounts"),
            num_readonly_unsigned: h("numReadonlyUnsignedAccounts"),
            lookups,
            alts_resolved,
            instructions,
            meta: meta_out,
        })
    }

    /// Strip execution metadata: what a pre-execution feed would deliver.
    pub fn without_meta(&self) -> TxView {
        let mut t = self.clone();
        t.meta = None;
        t
    }
}

fn u8_arr(v: &Value) -> Vec<u8> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).map(|x| x as u8).collect())
        .unwrap_or_default()
}

fn json_ix(v: &Value) -> Result<Ix> {
    let data_str = v.get("data").and_then(Value::as_str).context("ix data")?;
    let data = bs58::decode(data_str).into_vec().map_err(|e| anyhow!("ix data b58: {e}"))?;
    let program_idx = v.get("programIdIndex").and_then(Value::as_u64).context("programIdIndex")?;
    if program_idx > 255 {
        bail!("programIdIndex out of range");
    }
    Ok(Ix {
        program_idx: program_idx as u8,
        accounts: u8_arr(v.get("accounts").context("ix accounts")?),
        data,
        stack_height: v.get("stackHeight").and_then(Value::as_u64).unwrap_or(0) as u8,
    })
}
