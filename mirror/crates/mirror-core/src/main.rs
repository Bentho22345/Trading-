//! `mirror-core`: the trading process.
//!
//! Subcommands:
//!   run [--config P] [--leaders P] [--secrets P]   (default)
//!   check-config [--config P]
//!   soak-report [--config P]       compute + store the Phase 6 soak report
//!   go-live [--config P]           type GO LIVE after a passing soak report
//!   totp-setup                     print a new dashboard TOTP secret
//!   scout [--csv P] [--days N]     grade tracked wallets from recorded trades
//!   replay --dir P                 shadow-replay recorded transactions
//!
//! Threads: one pinned engine thread (all trading state), a tokio runtime
//! for feeds/senders/API/Telegram/metrics, one SQLite writer thread.
use anyhow::Result;
use base64::Engine as _;
use mimalloc::MiMalloc;
use mirror_api::secrets::{self, SecretStore};
use mirror_common::config::{LeadersFile, MirrorConfig, RunMode};
use mirror_common::events::{AlertLevel, BusEvent, CommandEnvelope};
use mirror_common::types::SourceKind;
use mirror_common::Pubkey;
use mirror_core::engine::{Engine, EngineDeps, Input};
use mirror_core::runtime::RuntimeIo;
use mirror_core::{gate, keystore};
use mirror_exec::jupiter::Jupiter;
use mirror_exec::plan::Planner;
use mirror_exec::sender::Senders;
use mirror_positions::Book;
use mirror_signal::grpc::Interest;
use mirror_signal::ws::{self, Frame};
use mirror_signal::{grpc, helius};
use mirror_state::State;
use mirror_storage::{Db, DbWrite};
use mirror_telemetry::Metrics;
use mirror_venues::Programs;
use parking_lot::RwLock;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

struct Args {
    cmd: String,
    config: PathBuf,
    leaders: PathBuf,
    secrets: PathBuf,
    csv: Option<PathBuf>,
    days: u32,
    dir: Option<PathBuf>,
}

fn args() -> Args {
    let mut a = Args { cmd: "run".into(), config: "config/mirror.toml".into(), leaders: "config/leaders.toml".into(), secrets: "secrets/connectors.json".into(), csv: None, days: 30, dir: None };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--config" => a.config = it.next().unwrap_or_default().into(),
            "--leaders" => a.leaders = it.next().unwrap_or_default().into(),
            "--secrets" => a.secrets = it.next().unwrap_or_default().into(),
            "--csv" => a.csv = it.next().map(Into::into),
            "--dir" => a.dir = it.next().map(Into::into),
            "--days" => a.days = it.next().and_then(|d| d.parse().ok()).unwrap_or(30),
            c if !c.starts_with('-') => a.cmd = c.to_string(),
            other => {
                eprintln!("unknown flag {other}");
                std::process::exit(2);
            }
        }
    }
    a
}

fn main() -> Result<()> {
    install_panic_hook();
    let a = args();
    match a.cmd.as_str() {
        "run" => run(a),
        "check-config" => {
            let c = MirrorConfig::load(&a.config)?;
            let l = if a.leaders.exists() { LeadersFile::load(&a.leaders)? } else { vec![] };
            println!("config OK: run_mode={:?} signal_mode={:?} leaders={} senders={:?}", c.mode.run_mode, c.mode.signal_mode, l.len(), c.exec.senders);
            Ok(())
        }
        "soak-report" => {
            let c = MirrorConfig::load(&a.config)?;
            let db = Db::open(Path::new(&c.storage.sqlite_path))?;
            let orphans = db.kv_get("orphaned_positions")?.and_then(|v| v.parse().ok()).unwrap_or(0);
            let r = gate::SoakReport::compute(&db, orphans)?;
            db.kv_set(gate::KV_SOAK, &serde_json::to_string(&r)?)?;
            db.audit("cli", "soak_report", if r.passed { "pass" } else { "fail" })?;
            print!("{}", r.render());
            Ok(())
        }
        "go-live" => {
            let c = MirrorConfig::load(&a.config)?;
            let db = Db::open(Path::new(&c.storage.sqlite_path))?;
            let soak: Option<gate::SoakReport> = db.kv_get(gate::KV_SOAK)?.and_then(|s| serde_json::from_str(&s).ok());
            match &soak {
                Some(r) => print!("{}", r.render()),
                None => {
                    println!("No soak report. Run `mirror-core soak-report` first.");
                    return Ok(());
                }
            }
            println!("\nLive mode trades real SOL from the hot wallet. Type GO LIVE to confirm:");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            if gate::confirm_go_live(&db, &line, "cli")? {
                println!("Confirmed. Set mode.run_mode = \"live\" in mirror.toml and restart.");
            } else {
                println!("Not confirmed (phrase mismatch or soak report not passing).");
            }
            Ok(())
        }
        "scout" => scout(a),
        "replay" => {
            let Some(dir) = &a.dir else {
                eprintln!("replay needs --dir <folder of getTransaction JSON files>");
                std::process::exit(2);
            };
            let c = MirrorConfig::load(&a.config)?;
            let leaders = LeadersFile::load(&a.leaders)?;
            if leaders.is_empty() {
                eprintln!("no leaders in {}: replay mirrors only configured leaders", a.leaders.display());
                std::process::exit(2);
            }
            let (txs, accts) = mirror_core::replay::load_dir(dir)?;
            println!("replaying {} transactions ({} account snapshots) for {} leader(s), shadow mode\n", txs.len(), accts.len(), leaders.len());
            let ev = mirror_core::replay::replay(c, leaders, &txs, &accts);
            print!("{}", mirror_core::replay::render(&ev));
            Ok(())
        }
        "totp-setup" => {
            let s = mirror_api::totp::new_secret();
            println!(
                "Add this to your authenticator app, then store the secret as MIRROR_TOTP_SECRET\n(systemd: LoadCredentialEncrypted / Environment file with mode 600):\n\nsecret: {s}\nuri:    {}",
                mirror_api::totp::otpauth_uri(&s)
            );
            Ok(())
        }
        other => {
            eprintln!("unknown command {other}");
            std::process::exit(2);
        }
    }
}

/// Wallet Scout: grade wallets from `leader_trades`. `--csv` limits the
/// report to (and labels) the candidates in an exported list; addresses not
/// yet tracked are listed so they can be added as track-only first.
fn scout(a: Args) -> Result<()> {
    use mirror_scout::{Params, Trade};
    let c = MirrorConfig::load(&a.config)?;
    let db = Db::open(Path::new(&c.storage.sqlite_path))?;
    let now = mirror_common::clock::wall_ms();
    let rows = db.leader_trades_since(now - a.days as i64 * 86_400_000)?;
    let trades: Vec<Trade> = rows
        .iter()
        .map(|r| Trade {
            wallet: r.leader.clone(),
            mint: r.mint.clone(),
            side: if r.side == "buy" { mirror_common::types::Side::Buy } else { mirror_common::types::Side::Sell },
            sol: r.sol_lamports,
            tokens: r.tokens,
            sol_pre: r.leader_sol_pre,
            slot: r.slot,
            ts_ms: r.ts_ms,
            venue: r.venue.clone(),
        })
        .collect();
    let mut names: Vec<(String, String)> = vec![];
    for r in &rows {
        if !names.iter().any(|(w, _)| *w == r.leader) {
            names.push((r.leader.clone(), r.leader_name.clone()));
        }
    }
    if let Some(csv) = &a.csv {
        let cands = mirror_scout::parse_candidates(&std::fs::read_to_string(csv)?);
        let missing: Vec<&str> = cands.iter().filter(|c| !names.iter().any(|(w, _)| *w == c.address)).map(|c| c.address.as_str()).collect();
        if !missing.is_empty() {
            println!("No recorded trades yet for {} candidate(s). Add them as track-only on the Connectors page and let them run:", missing.len());
            for m in &missing {
                println!("  {m}");
            }
            println!();
        }
        names = cands.into_iter().filter(|c| names.iter().any(|(w, _)| *w == c.address)).map(|c| (c.address, c.label)).collect();
    }
    let p = Params { bankroll_lamports: (c.sizing.fixed_bankroll_sol * 1e9) as u64, max_trade_lamports: (c.sizing.max_trade_sol * 1e9) as u64, ..Params::default() };
    let reports: Vec<_> = names.iter().map(|(w, l)| mirror_scout::score(w, l, &trades, &p, a.days, now)).collect();
    print!("{}", mirror_scout::render(&reports));
    Ok(())
}

/// Panics print only a redacted location + message (no payload dumps).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        eprintln!("panic at {loc}: {}", mirror_telemetry::logging::redact(&msg));
    }));
}

fn changelog_notice(mode_line: &str) -> String {
    let mut s = format!("🟢 <b>MIRROR started</b>\n{mode_line}");
    if let Ok(c) = std::fs::read_to_string("CHANGELOG.md") {
        let entries: Vec<&str> = c.lines().filter(|l| l.starts_with("### ")).take(3).collect();
        if !entries.is_empty() {
            s.push_str("\n\nBehaviour changes (CHANGELOG):");
            for e in entries {
                s.push_str(&format!("\n• {}", mirror_telegram::cards::esc(e.trim_start_matches("### "))));
            }
        }
    }
    s
}

fn run(a: Args) -> Result<()> {
    let cfg = MirrorConfig::load(&a.config)?;
    mirror_telemetry::logging::init(&cfg.telemetry.log_level, cfg.telemetry.json_logs);
    let leaders = if a.leaders.exists() { LeadersFile::load(&a.leaders)? } else { vec![] };
    let store = SecretStore::open(&a.secrets).map_err(|e| tracing::warn!("secrets store: {e:#}")).ok();
    let key = keystore::load(&cfg.keys)?;
    let me = match (&key, cfg.keys.wallet_pubkey.as_str()) {
        (Some(k), _) => k.pubkey(),
        (None, "") => Pubkey::new_unique(), // shadow with a virtual wallet
        (None, s) => mirror_common::ids::parse_pk(s)?,
    };

    let db_path = PathBuf::from(&cfg.storage.sqlite_path);
    if let Some(d) = db_path.parent() {
        std::fs::create_dir_all(d).ok();
    }
    let db = Db::open(&db_path)?;
    let decision = gate::decide(cfg.mode.run_mode, key.is_some(), &db)?;
    let live = decision == gate::Decision::Live;
    let mode_line = match &decision {
        gate::Decision::Live => "Mode: <b>LIVE</b>".to_string(),
        gate::Decision::Shadow { reason } => format!("Mode: SHADOW ({})", mirror_telegram::cards::esc(reason)),
    };
    tracing::info!(live, wallet = %me, leaders = leaders.len(), "starting");
    let book = db.kv_get("book")?.and_then(|s| Book::from_json(&s).ok()).unwrap_or_default();
    drop(db);
    let (writer, _wh) = mirror_storage::spawn_writer(&db_path, 65_536)?;
    writer.audit("system", "start", if live { "live" } else { "shadow" });

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().thread_name("mirror-io").build()?;
    let _rt_guard = rt.enter(); // tokio::spawn from this thread goes to `rt`
    let progs = Programs::from_cfg(&cfg.programs)?;
    let state = Arc::new(State::new(me, leaders.iter().map(|l| l.pubkey), &progs));
    let metrics = Arc::new(Metrics::new());
    let (sig, sig_rx, health) = mirror_signal::channel(65_536);
    let (bus, _) = broadcast::channel::<BusEvent>(8192);
    let (input_tx, input_rx) = crossbeam_channel::bounded::<Input>(16_384);

    // ---- secrets (env first, then the dashboard store) ----
    let s = store.as_ref();
    let helius_key = secrets::resolve(&cfg.feeds.helius_api_key_env, s, "helius", "api_key");
    let jup_key = secrets::resolve(&cfg.exec.jupiter_api_key_env, s, "jupiter", "api_key");
    let rpc_url = s.and_then(|s| s.get("rpc", "url")).or_else(|| {
        let k = cfg.feeds.rpc_http_api_key_env.as_deref().and_then(|e| secrets::resolve(e, s, "helius", "api_key"));
        k.map(|k| format!("{}?api-key={k}", cfg.feeds.rpc_http))
    });

    // ---- stream interest ----
    let mut accounts = state.static_accounts();
    accounts.extend(state.pool_accounts());
    let interest = Arc::new(RwLock::new(Interest { leaders: leaders.iter().map(|l| l.pubkey).collect(), accounts, token_owners: state.token_owners() }));
    let (refresh_tx, refresh_rx) = watch::channel(());

    // ---- feeds ----
    let leader_strs: Vec<String> = leaders.iter().map(|l| l.pubkey.to_string()).collect();
    if let Some(ls) = cfg.feeds.laserstream.clone().filter(|f| f.enabled) {
        let endpoint = s.and_then(|s| s.get("laserstream", "endpoint")).unwrap_or(ls.endpoint);
        let token = ls.token_env.as_deref().and_then(|e| secrets::resolve(e, s, "helius", "api_key")).or_else(|| helius_key.clone());
        if token.is_none() {
            tracing::error!("LaserStream enabled but no Helius key: connect Helius on the Connectors page or set the env var");
        }
        rt.spawn(grpc::run(endpoint, token, interest.clone(), refresh_rx.clone(), sig.clone()));
    }
    let ws_feed = |label: &'static str, src: SourceKind, f: &Option<mirror_common::config::WsFeedCfg>, subscribe: String, kind: u8| {
        let Some(f) = f.clone().filter(|f| f.enabled) else { return };
        let Some(k) = f.key_env.as_deref().and_then(|e| secrets::resolve(e, s, "helius", "api_key")).or_else(|| helius_key.clone()) else {
            tracing::warn!(feed = label, "no key; feed disabled");
            return;
        };
        let url = ws::with_key(&f.endpoint, &k);
        let sig2 = sig.clone();
        rt.spawn(ws::run(label, src, url, subscribe, sig.clone(), move |frame, now| {
            let bytes: &[u8] = match &frame {
                Frame::Text(t) => t.as_bytes(),
                Frame::Binary(b) => b,
            };
            let parsed = match kind {
                0 => helius::parse_transaction_notification(std::str::from_utf8(bytes).unwrap_or(""), now),
                1 => helius::parse_preconf(bytes, now),
                _ => helius::parse_preprocessed(bytes, now).map(Some),
            };
            if let Ok(Some(x)) = parsed {
                sig2.send(x);
            }
        }));
    };
    ws_feed("helius-ws", SourceKind::HeliusWs, &cfg.feeds.helius_ws, helius::transaction_subscribe(&leader_strs), 0);
    ws_feed("preconf", SourceKind::Preconf, &cfg.feeds.preconf, helius::preconf_subscribe(&leader_strs), 1);
    ws_feed("preprocessed", SourceKind::Preprocessed, &cfg.feeds.preprocessed, helius::preprocessed_subscribe(&leader_strs), 2);
    if let Some(sh) = cfg.feeds.shreds.clone().filter(|f| f.enabled) {
        let st = state.clone();
        let sig2 = sig.clone();
        std::thread::Builder::new().name("shreds".into()).spawn(move || {
            if let Some(c) = sh.pin_core {
                core_affinity::set_for_current(core_affinity::CoreId { id: c });
            }
            if let Err(e) = mirror_signal::shreds::run_udp(&sh, |k| st.leaders.contains_key(k), sig2) {
                tracing::error!("shred feed stopped: {e:#}");
            }
        })?;
    }

    // ---- execution ----
    let senders = if live {
        Some(Arc::new(Senders::new(
            cfg.exec.senders.clone(),
            &cfg.exec.helius_sender_url,
            helius_key.as_deref(),
            rpc_url.clone(),
            (!cfg.exec.jito_url.is_empty()).then(|| cfg.exec.jito_url.clone()),
            cfg.exec.mev_protect,
        )?))
    } else {
        None
    };
    if let Some(s) = senders.clone() {
        rt.spawn(async move {
            loop {
                s.warm().await;
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
        });
    }
    let jupiter = |k: &Option<String>| if cfg.exec.jupiter_fallback { k.clone().and_then(|k| Jupiter::new(Some(k)).ok()) } else { None };
    let io_planner = jupiter(&jup_key).map(|j| Arc::new(Planner { progs: progs.clone(), state: state.clone(), me, jupiter: Some(j) }));

    // ---- bus consumers: storage ----
    {
        let mut rx = bus.subscribe();
        let w = writer.clone();
        rt.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(e) => {
                        if matches!(e, BusEvent::Filled(_) | BusEvent::Latency(_) | BusEvent::Skipped { .. } | BusEvent::Alert { .. } | BusEvent::SourceRace { .. } | BusEvent::ConfigChanged { .. }) {
                            w.send(DbWrite::Event(Box::new(e)));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!(n, "storage consumer lagged"),
                    Err(_) => break,
                }
            }
        });
    }

    let cmd_sink: Arc<dyn Fn(CommandEnvelope) -> bool + Send + Sync> = {
        let tx = input_tx.clone();
        Arc::new(move |c| tx.try_send(Input::Command(c)).is_ok())
    };

    // ---- dashboard API ----
    if cfg.api.enabled {
        match std::env::var(&cfg.api.totp_secret_env).ok().and_then(|v| mirror_api::totp::base32_decode(&v)).filter(|b| b.len() >= 10) {
            None => tracing::error!(env = cfg.api.totp_secret_env.as_str(), "dashboard disabled: TOTP secret missing (run `mirror-core totp-setup`)"),
            Some(totp) => {
                let snap = Arc::new(RwLock::new(mirror_api::Snapshot::default()));
                mirror_api::spawn_snapshot_feeder(bus.subscribe(), snap.clone());
                let w = writer.clone();
                let st = Arc::new(mirror_api::ApiState {
                    totp_secret: totp,
                    session_hours: cfg.api.session_hours,
                    bus: bus.clone(),
                    commands: cmd_sink.clone(),
                    audit: Arc::new(move |a, b, c| w.audit(a, b, c)),
                    snapshot: snap,
                    secrets: parking_lot::Mutex::new(SecretStore::open(&a.secrets).unwrap_or_else(|_| SecretStore::open(Path::new("secrets/connectors.json")).expect("secrets store"))),
                    leaders_path: a.leaders.clone(),
                    helius_rpc: cfg.feeds.rpc_http.clone(),
                    sessions: Default::default(),
                    login_failures: Default::default(),
                });
                let bind = cfg.api.bind.clone();
                let dir = PathBuf::from(&cfg.api.static_dir);
                rt.spawn(async move {
                    if let Err(e) = mirror_api::serve(&bind, st, Some(dir)).await {
                        tracing::error!("dashboard API stopped: {e:#}");
                    }
                });
            }
        }
    }

    // ---- Telegram ----
    if cfg.telegram.enabled {
        let mut tg = cfg.telegram.clone();
        if tg.allowed_user_id == 0 {
            tg.allowed_user_id = s.and_then(|s| s.get("telegram", "allowed_user_id")).and_then(|v| v.parse().ok()).unwrap_or(0);
        }
        if tg.chat_id == 0 {
            tg.chat_id = s.and_then(|s| s.get("telegram", "chat_id")).and_then(|v| v.parse().ok()).unwrap_or(tg.allowed_user_id);
        }
        match secrets::resolve(&tg.bot_token_env, s, "telegram", "bot_token") {
            None => tracing::error!("Telegram enabled but no bot token"),
            Some(token) => {
                let (b, c, n) = (bus.clone(), cmd_sink.clone(), changelog_notice(&mode_line));
                rt.spawn(async move {
                    if let Err(e) = mirror_telegram::run(tg, token, b, c, Some(n)).await {
                        tracing::error!("telegram stopped: {e:#}");
                    }
                });
            }
        }
    }

    // ---- metrics ----
    rt.spawn(mirror_telemetry::serve_prometheus(cfg.telemetry.prometheus_bind.clone(), metrics.clone()));

    // ---- startup version guard (off the hot path) ----
    if let Some(url) = rpc_url.clone() {
        let b = bus.clone();
        let ids = [("pump", progs.pump_curve), ("pump_amm", progs.pump_amm), ("pump_fees", progs.pump_fees)];
        let path = db_path.clone();
        rt.spawn(async move {
            use mirror_core::version_guard::{self, Verdict};
            let fetch = |id: String, len: usize| {
                let url = url.clone();
                async move {
                    let v = mirror_api::connectors::rpc_call(&url, "getAccountInfo", serde_json::json!([id, {"encoding": "base64", "dataSlice": {"offset": 0, "length": len}}])).await?;
                    let exec = v["value"]["executable"].as_bool() == Some(true);
                    let data = v["value"]["data"][0].as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()).unwrap_or_default();
                    Ok::<_, String>((v["value"].is_object(), exec, data))
                }
            };
            for (name, id) in ids {
                let alert = |title: &str, detail: String| {
                    let _ = b.send(BusEvent::Alert { level: AlertLevel::Critical, title: title.into(), detail });
                };
                let (exists, exec, data) = match fetch(id.to_string(), 36).await {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!(program = name, "program check skipped: {e}");
                        continue;
                    }
                };
                if !exists || !exec {
                    alert("Program check failed", format!("{name} {id} is not an executable account"));
                    continue;
                }
                let Some(pd) = version_guard::programdata_address(&data) else {
                    tracing::info!(program = name, "executable, not upgradeable-loader: no version guard");
                    continue;
                };
                let slot = match fetch(pd.to_string(), 12).await {
                    Ok((_, _, d)) => version_guard::last_deploy_slot(&d),
                    Err(e) => {
                        tracing::warn!(program = name, "programdata read failed: {e}");
                        None
                    }
                };
                let Some(slot) = slot else { continue };
                let verdict = {
                    let path = path.clone();
                    tokio::task::spawn_blocking(move || mirror_storage::Db::open(&path).and_then(|db| version_guard::check(&db, name, slot))).await
                };
                match verdict {
                    Ok(Ok(Verdict::Baseline)) => tracing::info!(program = name, slot, "program deploy slot recorded (baseline)"),
                    Ok(Ok(Verdict::Unchanged)) => tracing::info!(program = name, slot, "program unchanged since last start"),
                    Ok(Ok(Verdict::Upgraded { was })) => {
                        alert("Venue program upgraded", format!("{name} {id} redeployed at slot {slot} (was {was}). Review the IDL/fee changes before trusting native builders; pause buys if unsure."))
                    }
                    Ok(Err(e)) => tracing::warn!(program = name, "version guard db error: {e:#}"),
                    Err(e) => tracing::warn!(program = name, "version guard task failed: {e}"),
                }
            }
        });
    }

    // ---- config hot reload (mtime poll) ----
    {
        let path = a.config.clone();
        let tx = input_tx.clone();
        let b = bus.clone();
        std::thread::Builder::new().name("cfg-watch".into()).spawn(move || {
            let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let mut last = mtime(&path);
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let m = mtime(&path);
                if m != last {
                    last = m;
                    match MirrorConfig::load(&path) {
                        Ok(c) => {
                            let _ = tx.try_send(Input::Reload(Box::new(c)));
                        }
                        Err(e) => {
                            let _ = b.send(BusEvent::Alert { level: AlertLevel::Warn, title: "Config reload rejected".into(), detail: format!("{e:#}") });
                        }
                    }
                }
            }
        })?;
    }

    // ---- engine thread ----
    let io = RuntimeIo {
        rt: rt.handle().clone(),
        bus: bus.clone(),
        writer: writer.clone(),
        senders,
        jupiter_planner: io_planner,
        exec_cfg: cfg.exec.clone(),
        input: input_tx.clone(),
        interest: interest.clone(),
        refresh: refresh_tx,
        db_path: db_path.clone(),
    };
    let pin = cfg.hot_path.pin_core;
    let deps = EngineDeps { cfg: cfg.clone(), leaders, progs: progs.clone(), state: state.clone(), key, live, metrics: metrics.clone(), health, book, jupiter: jupiter(&jup_key) };
    if cfg.mode.run_mode == RunMode::Live && !live {
        let _ = bus.send(BusEvent::Alert { level: AlertLevel::Critical, title: "Live requested, running SHADOW".into(), detail: mode_line.clone() });
    }
    let engine_thread = std::thread::Builder::new().name("engine".into()).spawn(move || {
        if let Some(c) = pin {
            core_affinity::set_for_current(core_affinity::CoreId { id: c });
        }
        let mut engine = Engine::new(deps, io);
        let tick = Duration::from_millis(20);
        let mut last_tick = Instant::now();
        loop {
            crossbeam_channel::select! {
                recv(sig_rx) -> m => match m {
                    Ok(s) => engine.handle(Input::Signal(s)),
                    Err(_) => break,
                },
                recv(input_rx) -> m => match m {
                    Ok(i) => engine.handle(i),
                    Err(_) => break,
                },
                default(tick) => {}
            }
            if last_tick.elapsed() >= tick {
                last_tick = Instant::now();
                engine.handle(Input::Tick);
            }
        }
    })?;

    tracing::info!("running; Ctrl-C to stop");
    rt.block_on(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    writer.audit("system", "stop", "");
    drop(engine_thread);
    std::thread::sleep(Duration::from_millis(300)); // let the writer flush
    Ok(())
}
