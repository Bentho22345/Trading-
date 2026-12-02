//! Jupiter Swap API v2 `/build` fallback (docs: developers.jup.ag/docs/
//! swap/v2/build, read 2026-12-02): `GET https://api.jup.ag/swap/v2/build`
//! with inputMint, outputMint, amount, taker, slippageBps; header
//! `x-api-key`. Returns raw instructions (no Jupiter fee), lookup tables,
//! outAmount / otherAmountThreshold. It does not include a CU limit.
//!
//! This is an HTTP round trip, so it is slower than native builders; it is
//! used only for venues without one (and paused/cashback/inverted pools).
use anyhow::{bail, Context, Result};
use base64::Engine;
use serde::Deserialize;
use solana_sdk::message::AddressLookupTableAccount;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;
use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

pub const BUILD_URL: &str = "https://api.jup.ag/swap/v2/build";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiAccount {
    pub pubkey: String,
    pub is_signer: bool,
    pub is_writable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiInstruction {
    pub program_id: String,
    pub accounts: Vec<ApiAccount>,
    pub data: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildResponse {
    pub in_amount: String,
    pub out_amount: String,
    pub other_amount_threshold: String,
    #[serde(default)]
    pub compute_budget_instructions: Vec<ApiInstruction>,
    #[serde(default)]
    pub setup_instructions: Vec<ApiInstruction>,
    pub swap_instruction: ApiInstruction,
    pub cleanup_instruction: Option<ApiInstruction>,
    #[serde(default)]
    pub other_instructions: Vec<ApiInstruction>,
    pub addresses_by_lookup_table_address: Option<HashMap<String, Vec<String>>>,
}

#[derive(Debug, Clone)]
pub struct Route {
    pub in_amount: u64,
    pub out_amount: u64,
    pub min_out: u64,
    /// Setup + swap + cleanup + other (compute budget excluded: we set our own).
    pub instructions: Vec<Instruction>,
    pub alts: Vec<AddressLookupTableAccount>,
}

fn to_ix(a: &ApiInstruction) -> Result<Instruction> {
    Ok(Instruction {
        program_id: Pubkey::from_str(&a.program_id)?,
        accounts: a
            .accounts
            .iter()
            .map(|x| Ok(AccountMeta { pubkey: Pubkey::from_str(&x.pubkey)?, is_signer: x.is_signer, is_writable: x.is_writable }))
            .collect::<Result<Vec<_>>>()?,
        data: base64::engine::general_purpose::STANDARD.decode(&a.data)?,
    })
}

impl BuildResponse {
    pub fn into_route(self) -> Result<Route> {
        let mut ixs = Vec::new();
        for i in &self.setup_instructions {
            ixs.push(to_ix(i)?);
        }
        ixs.push(to_ix(&self.swap_instruction)?);
        if let Some(c) = &self.cleanup_instruction {
            ixs.push(to_ix(c)?);
        }
        for i in &self.other_instructions {
            ixs.push(to_ix(i)?);
        }
        let alts = self
            .addresses_by_lookup_table_address
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| Ok(AddressLookupTableAccount { key: Pubkey::from_str(&k)?, addresses: v.iter().map(|a| Pubkey::from_str(a)).collect::<Result<_, _>>()? }))
            .collect::<Result<Vec<_>>>()?;
        Ok(Route {
            in_amount: self.in_amount.parse().context("inAmount")?,
            out_amount: self.out_amount.parse().context("outAmount")?,
            min_out: self.other_amount_threshold.parse().context("otherAmountThreshold")?,
            instructions: ixs,
            alts,
        })
    }
}

#[derive(Clone)]
pub struct Jupiter {
    client: reqwest::Client,
    api_key: Option<String>,
}

impl Jupiter {
    pub fn new(api_key: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder().tcp_nodelay(true).tcp_keepalive(Duration::from_secs(15)).timeout(Duration::from_millis(1500)).build()?;
        Ok(Jupiter { client, api_key })
    }

    pub async fn build(&self, input: &Pubkey, output: &Pubkey, amount: u64, taker: &Pubkey, slippage_bps: u64) -> Result<Route> {
        let q = [
            ("inputMint", input.to_string()),
            ("outputMint", output.to_string()),
            ("amount", amount.to_string()),
            ("taker", taker.to_string()),
            ("slippageBps", slippage_bps.to_string()),
            ("maxBytes", "1000".to_string()), // leave room for CU + tip instructions
        ];
        let mut req = self.client.get(BUILD_URL).query(&q);
        if let Some(k) = &self.api_key {
            req = req.header("x-api-key", k);
        }
        let r = req.send().await?;
        if !r.status().is_success() {
            bail!("jupiter /build {}: {}", r.status(), r.text().await.unwrap_or_default().chars().take(200).collect::<String>());
        }
        r.json::<BuildResponse>().await?.into_route()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_documented_shape() {
        let j = r#"{"inputMint":"So11111111111111111111111111111111111111112","outputMint":"EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
          "inAmount":"100000000","outAmount":"15000000","otherAmountThreshold":"14850000","swapMode":"ExactIn","slippageBps":100,"routePlan":[],
          "computeBudgetInstructions":[{"programId":"ComputeBudget111111111111111111111111111111","accounts":[],"data":"AwAAAAAAAAAA"}],
          "setupInstructions":[{"programId":"ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL","accounts":[{"pubkey":"So11111111111111111111111111111111111111112","isSigner":false,"isWritable":true}],"data":"AQ=="}],
          "swapInstruction":{"programId":"JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4","accounts":[],"data":"AAEC"},
          "cleanupInstruction":null,"otherInstructions":[],"tipInstruction":null,
          "addressesByLookupTableAddress":{"BZ3iJri9NWoZyhUix6LzRo2HFXady9KJdagYfQvTwh42":["So11111111111111111111111111111111111111112"]},
          "blockhashWithMetadata":{"blockhash":[1,2,3],"lastValidBlockHeight":5}}"#;
        let r: BuildResponse = serde_json::from_str(j).unwrap();
        let route = r.into_route().unwrap();
        assert_eq!((route.in_amount, route.out_amount, route.min_out), (100_000_000, 15_000_000, 14_850_000));
        assert_eq!(route.instructions.len(), 2); // setup + swap; CU instructions dropped
        assert_eq!(route.alts.len(), 1);
        assert_eq!(route.instructions[1].data, vec![0, 1, 2]);
    }
}
