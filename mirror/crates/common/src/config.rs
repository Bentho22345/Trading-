//! `config/mirror.toml` and `config/leaders.toml`. Secrets never live here:
//! only the *names* of environment variables / credentials that hold them.
//!
//! Defaults follow PROMPT.md. Where the spec asked a checkpoint question the
//! user waived, the default chosen is documented in docs/DECISIONS.md.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Shadow,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalMode {
    /// Act only on a leader tx seen executed successfully.
    ConfirmedSignal,
    /// Act on pre-execution signals; apply the orphan policy on failure.
    Speculative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrphanPolicy {
    SellImmediately,
    HoldUntilLeaderTradesAgain,
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BankrollMode {
    Fixed,
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChaseGuard {
    Skip,
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOutPolicy {
    TreatAsSell,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LotMode {
    Separate,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum NotifyLevel {
    All,
    TradesOnly,
    ExitsAndAlerts,
    CriticalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterMode {
    /// Run the filter before the buy (adds latency).
    Block,
    /// Run after the buy, alert only.
    Alert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    /// Helius Sender, all pathways (min tip 0.001 SOL).
    HeliusSenderMax,
    /// Helius Sender, single SWQOS path (min tip 0.000005 SOL).
    HeliusSenderSwqos,
    /// Jito block engine `sendTransaction` (needs its own Jito tip in the tx).
    Jito,
    /// Plain (ideally staked) RPC `sendTransaction`. No tip needed.
    Rpc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorConfig {
    #[serde(default)]
    pub mode: ModeCfg,
    #[serde(default)]
    pub sizing: SizingCfg,
    #[serde(default)]
    pub risk: RiskCfg,
    #[serde(default)]
    pub filters: FiltersCfg,
    #[serde(default)]
    pub exec: ExecCfg,
    #[serde(default)]
    pub feeds: FeedsCfg,
    #[serde(default)]
    pub telegram: TelegramCfg,
    #[serde(default)]
    pub api: ApiCfg,
    #[serde(default)]
    pub storage: StorageCfg,
    #[serde(default)]
    pub telemetry: TelemetryCfg,
    #[serde(default)]
    pub keys: KeysCfg,
    #[serde(default)]
    pub hot_path: HotPathCfg,
    #[serde(default)]
    pub programs: ProgramsCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ModeCfg {
    pub run_mode: RunMode,
    pub signal_mode: SignalMode,
    pub orphan_policy: OrphanPolicy,
    /// Simulated landing delay for shadow fills, in slots after the leader.
    pub shadow_landing_slots: u64,
}

impl Default for ModeCfg {
    fn default() -> Self {
        Self {
            run_mode: RunMode::Shadow,
            signal_mode: SignalMode::ConfirmedSignal,
            orphan_policy: OrphanPolicy::SellImmediately,
            shadow_landing_slots: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SizingCfg {
    pub bankroll_mode: BankrollMode,
    pub fixed_bankroll_sol: f64,
    pub reserve_sol: f64,
    pub include_wsol: bool,
    pub min_trade_sol: f64,
    pub max_trade_sol: f64,
    pub max_fee_ratio: f64,
    pub full_exit_threshold: f64,
    /// Leader remaining balance below this fraction of their pre-sell balance
    /// counts as a full exit (dust).
    pub leader_dust_ratio: f64,
    pub chase_guard: ChaseGuard,
    pub max_entry_premium_pct: f64,
    pub transfer_out_policy: TransferOutPolicy,
    pub lot_mode: LotMode,
}

impl Default for SizingCfg {
    fn default() -> Self {
        Self {
            bankroll_mode: BankrollMode::Dynamic,
            fixed_bankroll_sol: 2.0,
            reserve_sol: 0.05,
            include_wsol: true,
            min_trade_sol: 0.005,
            max_trade_sol: 0.25,
            max_fee_ratio: 0.03,
            full_exit_threshold: 0.98,
            leader_dust_ratio: 0.001,
            chase_guard: ChaseGuard::Skip,
            max_entry_premium_pct: 15.0,
            transfer_out_policy: TransferOutPolicy::TreatAsSell,
            lot_mode: LotMode::Separate,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RiskCfg {
    pub per_leader_cap_sol: f64,
    pub per_mint_cap_sol: f64,
    pub max_open_positions: usize,
    pub daily_loss_limit_sol: f64,
    pub max_consecutive_failed_tx: u32,
    pub venue_allowlist: Vec<String>,
    pub mint_blocklist: Vec<String>,
    pub exits_always_win: bool,
    /// Hard ceiling on how old a signal may be when we send (ms).
    pub max_signal_age_ms: u64,
}

impl Default for RiskCfg {
    fn default() -> Self {
        Self {
            per_leader_cap_sol: 1.0,
            per_mint_cap_sol: 0.5,
            max_open_positions: 10,
            daily_loss_limit_sol: 0.5,
            max_consecutive_failed_tx: 5,
            venue_allowlist: vec![
                "pump_curve".into(),
                "pumpswap".into(),
                "raydium_launchlab".into(),
                "meteora_dbc".into(),
                "meteora_damm_v2".into(),
                "raydium_cpmm".into(),
                "raydium_amm_v4".into(),
                "jupiter_other".into(),
            ],
            mint_blocklist: vec![],
            exits_always_win: true,
            max_signal_age_ms: 2_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct FiltersCfg {
    pub mode: FilterMode,
    pub mint_authority: bool,
    pub freeze_authority: bool,
    pub token2022_hooks_and_fees: bool,
    pub top10_concentration: bool,
    pub top10_max_pct: f64,
    pub dev_wallet_share: bool,
    pub dev_max_pct: f64,
    pub honeypot_sim: bool,
}

impl Default for FiltersCfg {
    fn default() -> Self {
        Self {
            mode: FilterMode::Alert,
            mint_authority: false,
            freeze_authority: false,
            token2022_hooks_and_fees: false,
            top10_concentration: false,
            top10_max_pct: 50.0,
            dev_wallet_share: false,
            dev_max_pct: 20.0,
            honeypot_sim: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ExecCfg {
    pub senders: Vec<SenderKind>,
    /// Choose Sender Max only when its 0.001 SOL tip fits the fee-ratio budget;
    /// otherwise fall back to SWQOS-only.
    pub auto_sender_tier: bool,
    pub max_tip_sol: f64,
    /// Fraction of trade size offered as tip (before min/max clamps).
    pub tip_ratio: f64,
    pub jito_tip_sol: f64,
    pub priority_fee_micro_lamports: u64,
    pub priority_fee_percentile: u8,
    pub max_priority_fee_micro_lamports: u64,
    pub sell_urgency_mult: f64,
    pub slippage_buy_bps: u64,
    pub slippage_sell_bps: u64,
    pub emergency_sell_slippage_bps: u64,
    pub cu_margin_pct: u64,
    pub mev_protect: bool,
    pub resend_interval_ms: u64,
    pub auto_close_empty_atas: bool,
    /// Jupiter Swap API v2 fallback for venues without a native builder.
    pub jupiter_fallback: bool,
    pub jupiter_api_key_env: String,
    /// Helius Sender endpoint (key from feeds.helius_api_key_env is appended).
    pub helius_sender_url: String,
    /// Jito JSON-RPC sendTransaction URL. Empty = disabled. Needs its own
    /// tip (`jito_tip_sol`) in addition to the Sender tip.
    pub jito_url: String,
    /// CU limits per route before `cu_margin_pct` (refined by the startup
    /// simulation self-test).
    pub cu_limit_pump_curve: u32,
    pub cu_limit_pumpswap: u32,
    pub cu_limit_jupiter: u32,
}

impl Default for ExecCfg {
    fn default() -> Self {
        Self {
            senders: vec![SenderKind::HeliusSenderMax, SenderKind::Rpc],
            auto_sender_tier: true,
            max_tip_sol: 0.002,
            tip_ratio: 0.005,
            jito_tip_sol: 0.0,
            priority_fee_micro_lamports: 200_000,
            priority_fee_percentile: 75,
            max_priority_fee_micro_lamports: 5_000_000,
            sell_urgency_mult: 1.5,
            slippage_buy_bps: 1_000,
            slippage_sell_bps: 1_500,
            emergency_sell_slippage_bps: 3_000,
            cu_margin_pct: 20,
            mev_protect: true,
            resend_interval_ms: 400,
            auto_close_empty_atas: false,
            jupiter_fallback: true,
            jupiter_api_key_env: "JUPITER_API_KEY".into(),
            helius_sender_url: "https://beta.helius-rpc.com/fast".into(),
            jito_url: String::new(),
            cu_limit_pump_curve: 150_000,
            cu_limit_pumpswap: 200_000,
            cu_limit_jupiter: 400_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields, default)]
pub struct FeedsCfg {
    /// Env var holding the Helius API key (used by every Helius endpoint).
    pub helius_api_key_env: String,
    pub laserstream: Option<GrpcFeedCfg>,
    pub helius_ws: Option<WsFeedCfg>,
    pub preconf: Option<WsFeedCfg>,
    pub preprocessed: Option<WsFeedCfg>,
    pub shreds: Option<ShredFeedCfg>,
    pub rpc_ws: Option<WsFeedCfg>,
    /// HTTP RPC used off the hot path (startup checks, ALT/account fetch,
    /// reconciliation, blockhash backup).
    pub rpc_http: String,
    pub rpc_http_api_key_env: Option<String>,
    /// Drop a source from the race when it lags the tip by more than this.
    pub max_source_slot_lag: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GrpcFeedCfg {
    pub endpoint: String,
    /// Env var with the x-token. Defaults to feeds.helius_api_key_env.
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WsFeedCfg {
    /// Full wss URL *without* the key; the key is appended from env.
    pub endpoint: String,
    #[serde(default)]
    pub key_env: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShredFeedCfg {
    /// UDP bind address, e.g. "0.0.0.0:20000".
    pub bind: String,
    /// Optional multicast group (DoubleZero Edge), e.g. "233.84.178.1".
    #[serde(default)]
    pub multicast_group: Option<String>,
    /// Interface address for multicast join.
    #[serde(default)]
    pub multicast_iface: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Pin the receive thread to this core.
    #[serde(default)]
    pub pin_core: Option<usize>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TelegramCfg {
    pub enabled: bool,
    pub bot_token_env: String,
    /// Only this Telegram user id may control the bot. 0 = not configured.
    pub allowed_user_id: i64,
    pub chat_id: i64,
    pub notify_level: NotifyLevel,
    pub digest_hour_local: u32,
    pub timezone: String,
    pub max_msgs_per_sec: f64,
}

impl Default for TelegramCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            bot_token_env: "TELEGRAM_BOT_TOKEN".into(),
            allowed_user_id: 0,
            chat_id: 0,
            notify_level: NotifyLevel::All,
            digest_hour_local: 21,
            timezone: "America/New_York".into(),
            max_msgs_per_sec: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ApiCfg {
    pub enabled: bool,
    /// Bind to localhost or a Tailscale address. Never 0.0.0.0 by default.
    pub bind: String,
    pub totp_secret_env: String,
    pub session_hours: u64,
    pub static_dir: String,
}

impl Default for ApiCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: "127.0.0.1:8787".into(),
            totp_secret_env: "MIRROR_TOTP_SECRET".into(),
            session_hours: 12,
            static_dir: "services/web".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct StorageCfg {
    pub sqlite_path: String,
}

impl Default for StorageCfg {
    fn default() -> Self {
        Self { sqlite_path: "data/mirror.sqlite".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TelemetryCfg {
    pub prometheus_bind: String,
    pub log_level: String,
    pub json_logs: bool,
}

impl Default for TelemetryCfg {
    fn default() -> Self {
        Self { prometheus_bind: "127.0.0.1:9187".into(), log_level: "info".into(), json_logs: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// systemd credential (`LoadCredentialEncrypted=`), read from
    /// $CREDENTIALS_DIRECTORY/<credential_name>. Encrypted at rest by systemd.
    SystemdCredential,
    /// A file path (0600) — for development only.
    File,
    /// No key: shadow mode only.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct KeysCfg {
    pub source: KeySource,
    pub credential_name: String,
    pub file_path: String,
    /// Public key of the hot wallet; required in shadow mode to model state.
    pub wallet_pubkey: String,
    /// Optional cold address for profit sweeps (feature off unless set).
    pub sweep_cold_address: String,
}

impl Default for KeysCfg {
    fn default() -> Self {
        Self {
            source: KeySource::None,
            credential_name: "mirror-hot-wallet".into(),
            file_path: String::new(),
            wallet_pubkey: String::new(),
            sweep_cold_address: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct HotPathCfg {
    /// Pin the decide/sign thread to this core.
    pub pin_core: Option<usize>,
    pub racer_ttl_secs: u64,
}

impl Default for HotPathCfg {
    fn default() -> Self {
        Self { pin_core: None, racer_ttl_secs: 120 }
    }
}

/// Program ids, overridable but defaulting to the verified constants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProgramsCfg {
    pub pump_curve: String,
    pub pump_amm: String,
    pub pump_fees: String,
    pub raydium_launchlab: String,
    pub raydium_cpmm: String,
    pub raydium_amm_v4: String,
    pub meteora_dbc: String,
    pub meteora_damm_v2: String,
    pub meteora_damm_v1: String,
    pub jupiter_v6: String,
}

impl Default for ProgramsCfg {
    fn default() -> Self {
        use crate::ids::*;
        Self {
            pump_curve: PUMP_CURVE.into(),
            pump_amm: PUMP_AMM.into(),
            pump_fees: PUMP_FEES.into(),
            raydium_launchlab: RAYDIUM_LAUNCHLAB.into(),
            raydium_cpmm: RAYDIUM_CPMM.into(),
            raydium_amm_v4: RAYDIUM_AMM_V4.into(),
            meteora_dbc: METEORA_DBC.into(),
            meteora_damm_v2: METEORA_DAMM_V2.into(),
            meteora_damm_v1: METEORA_DAMM_V1.into(),
            jupiter_v6: JUPITER_V6.into(),
        }
    }
}

impl Default for MirrorConfig {
    fn default() -> Self {
        toml::from_str("").expect("empty config parses")
    }
}

impl MirrorConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let s = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&s)
    }

    pub fn parse(s: &str) -> Result<Self> {
        let c: MirrorConfig = toml::from_str(s).context("parsing mirror.toml")?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        let s = &self.sizing;
        let pos = |v: f64, n: &str| -> Result<()> {
            if !(v.is_finite() && v >= 0.0) {
                bail!("{n} must be a finite non-negative number");
            }
            Ok(())
        };
        pos(s.fixed_bankroll_sol, "sizing.fixed_bankroll_sol")?;
        pos(s.reserve_sol, "sizing.reserve_sol")?;
        pos(s.min_trade_sol, "sizing.min_trade_sol")?;
        pos(s.max_trade_sol, "sizing.max_trade_sol")?;
        if s.min_trade_sol > s.max_trade_sol {
            bail!("sizing.min_trade_sol > sizing.max_trade_sol");
        }
        if !(0.0..=1.0).contains(&s.max_fee_ratio) {
            bail!("sizing.max_fee_ratio must be within 0..1");
        }
        if !(0.5..=1.0).contains(&s.full_exit_threshold) {
            bail!("sizing.full_exit_threshold must be within 0.5..1");
        }
        if !(0.0..=0.5).contains(&s.leader_dust_ratio) {
            bail!("sizing.leader_dust_ratio must be within 0..0.5");
        }
        pos(s.max_entry_premium_pct, "sizing.max_entry_premium_pct")?;
        let r = &self.risk;
        pos(r.per_leader_cap_sol, "risk.per_leader_cap_sol")?;
        pos(r.per_mint_cap_sol, "risk.per_mint_cap_sol")?;
        pos(r.daily_loss_limit_sol, "risk.daily_loss_limit_sol")?;
        for v in &r.venue_allowlist {
            if crate::types::Venue::parse(v).is_none() {
                bail!("risk.venue_allowlist: unknown venue {v:?}");
            }
        }
        for m in &r.mint_blocklist {
            crate::ids::parse_pk(m).context("risk.mint_blocklist")?;
        }
        let e = &self.exec;
        if e.senders.is_empty() {
            bail!("exec.senders must not be empty");
        }
        if e.max_tip_sol > 0.1 {
            bail!("exec.max_tip_sol above 0.1 SOL is refused as a likely typo");
        }
        for (n, v) in [
            ("slippage_buy_bps", e.slippage_buy_bps),
            ("slippage_sell_bps", e.slippage_sell_bps),
            ("emergency_sell_slippage_bps", e.emergency_sell_slippage_bps),
        ] {
            if v > 9_900 {
                bail!("exec.{n} must be < 9900");
            }
        }
        if !self.keys.wallet_pubkey.is_empty() {
            crate::ids::parse_pk(&self.keys.wallet_pubkey).context("keys.wallet_pubkey")?;
        }
        if !self.keys.sweep_cold_address.is_empty() {
            crate::ids::parse_pk(&self.keys.sweep_cold_address).context("keys.sweep_cold_address")?;
        }
        if self.mode.run_mode == RunMode::Live && self.keys.source == KeySource::None {
            bail!("live mode requires keys.source to be systemd_credential or file");
        }
        if self.api.bind.starts_with("0.0.0.0") || self.api.bind.starts_with("[::]") {
            bail!("api.bind must not listen on all interfaces; bind to 127.0.0.1 or a Tailscale IP");
        }
        let p = &self.programs;
        for v in [
            &p.pump_curve, &p.pump_amm, &p.pump_fees, &p.raydium_launchlab, &p.raydium_cpmm,
            &p.raydium_amm_v4, &p.meteora_dbc, &p.meteora_damm_v2, &p.meteora_damm_v1, &p.jupiter_v6,
        ] {
            crate::ids::parse_pk(v).context("programs")?;
        }
        Ok(())
    }

    /// Apply a live `/set key value` from the phone. Only risk/sizing/exec
    /// tuning keys are settable; mode/keys/feeds are not.
    pub fn set_key(&mut self, key: &str, value: &str) -> Result<String> {
        let mut doc: toml::Value = toml::Value::try_from(&*self)?;
        let (section, field) = key.split_once('.').context("key must be section.field, e.g. sizing.max_trade_sol")?;
        if !HOT_SECTIONS.contains(&section) {
            bail!("section {section:?} is not live-settable (allowed: {HOT_SECTIONS:?})");
        }
        let table = doc
            .get_mut(section)
            .and_then(|t| t.as_table_mut())
            .context("unknown section")?;
        let old = table.get(field).cloned().with_context(|| format!("unknown key {key}"))?;
        let new_v = match &old {
            toml::Value::Float(_) => toml::Value::Float(value.parse().context("expected number")?),
            toml::Value::Integer(_) => toml::Value::Integer(value.parse().context("expected integer")?),
            toml::Value::Boolean(_) => toml::Value::Boolean(match value {
                "true" | "on" | "1" | "yes" => true,
                "false" | "off" | "0" | "no" => false,
                _ => bail!("expected true/false"),
            }),
            toml::Value::String(_) => toml::Value::String(value.to_string()),
            toml::Value::Array(_) => toml::Value::Array(
                value
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| toml::Value::String(s.to_string()))
                    .collect(),
            ),
            _ => bail!("key {key} cannot be set from the phone"),
        };
        table.insert(field.to_string(), new_v);
        let updated: MirrorConfig = doc.try_into().context("value has wrong type")?;
        updated.validate()?;
        *self = updated;
        Ok(old.to_string())
    }

    pub fn venue_allowed(&self, v: crate::types::Venue) -> bool {
        self.risk.venue_allowlist.iter().any(|s| s == v.as_str())
    }

    pub fn mint_blocked(&self, m: &Pubkey) -> bool {
        let s = m.to_string();
        self.risk.mint_blocklist.iter().any(|b| *b == s)
    }
}

/// Sections whose keys can change at runtime (hot reload + /set).
pub const HOT_SECTIONS: [&str; 4] = ["sizing", "risk", "exec", "filters"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LeaderCfg {
    pub name: String,
    pub address: String,
    #[serde(default = "one")]
    pub w_mult: f64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub notes: String,
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct LeadersFile {
    #[serde(default, rename = "leader")]
    pub leaders: Vec<LeaderCfg>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Leader {
    pub name: String,
    pub pubkey: Pubkey,
    pub w_mult: f64,
    pub paused: bool,
}

impl LeadersFile {
    pub fn load(path: &Path) -> Result<Vec<Leader>> {
        if !path.exists() {
            return Ok(vec![]);
        }
        let s = std::fs::read_to_string(path)?;
        Self::parse(&s)
    }

    pub fn parse(s: &str) -> Result<Vec<Leader>> {
        let f: LeadersFile = toml::from_str(s).context("parsing leaders.toml")?;
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for l in f.leaders {
            let pk = crate::ids::parse_pk(&l.address).with_context(|| format!("leader {}", l.name))?;
            if !seen.insert(pk) {
                bail!("duplicate leader address {}", l.address);
            }
            if !(l.w_mult.is_finite() && (0.0..=10.0).contains(&l.w_mult)) {
                bail!("leader {}: w_mult must be within 0..10", l.name);
            }
            if l.name.trim().is_empty() {
                bail!("leader {} has an empty name", l.address);
            }
            out.push(Leader { name: l.name, pubkey: pk, w_mult: l.w_mult, paused: l.paused });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe() {
        let c = MirrorConfig::default();
        assert_eq!(c.mode.run_mode, RunMode::Shadow);
        assert_eq!(c.mode.signal_mode, SignalMode::ConfirmedSignal);
        assert!(c.risk.exits_always_win);
        assert!(!c.filters.mint_authority);
        c.validate().unwrap();
    }

    #[test]
    fn live_without_key_rejected() {
        let e = MirrorConfig::parse("[mode]\nrun_mode = \"live\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("live mode requires"));
    }

    #[test]
    fn api_public_bind_rejected() {
        assert!(MirrorConfig::parse("[api]\nbind = \"0.0.0.0:80\"\n").is_err());
    }

    #[test]
    fn set_key_hot_and_validated() {
        let mut c = MirrorConfig::default();
        let old = c.set_key("sizing.max_trade_sol", "0.4").unwrap();
        assert_eq!(old, "0.25");
        assert_eq!(c.sizing.max_trade_sol, 0.4);
        assert!(c.set_key("mode.run_mode", "live").is_err());
        assert!(c.set_key("sizing.max_fee_ratio", "7").is_err());
        assert!(c.set_key("sizing.nope", "1").is_err());
        c.set_key("risk.exits_always_win", "off").unwrap();
        assert!(!c.risk.exits_always_win);
    }

    #[test]
    fn leaders_parse() {
        let l = LeadersFile::parse(
            "[[leader]]\nname = \"Alpha\"\naddress = \"6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P\"\nw_mult = 1.5\n",
        )
        .unwrap();
        assert_eq!(l[0].w_mult, 1.5);
        assert!(LeadersFile::parse("[[leader]]\nname = \"x\"\naddress = \"bad\"\n").is_err());
    }
}

#[cfg(test)]
mod example_tests {
    use super::*;

    #[test]
    fn example_config_parses_and_matches_defaults() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/mirror.example.toml");
        let c = MirrorConfig::load(&p).unwrap();
        let d = MirrorConfig::default();
        assert_eq!(c.sizing, d.sizing);
        assert_eq!(c.risk, d.risk);
        assert_eq!(c.exec, d.exec);
        assert_eq!(c.filters, d.filters);
        assert_eq!(c.mode.run_mode, RunMode::Shadow);
        c.validate().unwrap();
        let l = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/leaders.example.toml");
        assert!(LeadersFile::load(&l).unwrap().is_empty());
    }
}
