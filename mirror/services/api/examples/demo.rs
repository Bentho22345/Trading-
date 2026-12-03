//! Local UI demo: `cargo run -p mirror-api --example demo -- <dir>`.
//! Serves services/web with a fixed TEST-ONLY TOTP secret and fake events.
//! Never use this secret for a real deployment.
use mirror_api::*;
use mirror_common::events::*;
use mirror_common::types::{Side, SourceKind, Venue};
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "/tmp/mirror-demo".into()));
    std::fs::create_dir_all(&dir)?;
    let (bus, _) = tokio::sync::broadcast::channel(256);
    let snap = Arc::new(RwLock::new(Snapshot::default()));
    spawn_snapshot_feeder(bus.subscribe(), snap.clone());
    let st = Arc::new(ApiState {
        totp_secret: b"12345678901234567890".to_vec(), // RFC 6238 test secret
        session_hours: 1,
        bus: bus.clone(),
        commands: Arc::new(|c| {
            println!("command: {:?} by {}", c.command, c.actor);
            true
        }),
        audit: Arc::new(|a: &str, b: &str, c: &str| println!("audit: {a} {b} {c}")),
        snapshot: snap,
        secrets: Mutex::new(secrets::SecretStore::open(&dir.join("secrets/connectors.json"))?),
        leaders_path: dir.join("leaders.toml"),
        helius_rpc: "https://mainnet.helius-rpc.com/".into(),
        sessions: Mutex::new(Default::default()),
        login_failures: Mutex::new(Default::default()),
    });
    let b2 = bus.clone();
    tokio::spawn(async move {
        let mut i = 0u64;
        loop {
            let _ = b2.send(BusEvent::Status(StatusSnapshot {
                run_mode: "shadow".into(),
                signal_mode: "ConfirmedSignal".into(),
                bankroll_sol: 2.0,
                free_sol: 1.6,
                open_positions: 1,
                realized_today_sol: 0.042,
                sources: vec![SourceStatus { source: "grpc".into(), healthy: true, last_slot: 1000 + i, lag_slots: 0, wins: 12, arrivals: 12 }],
                ..Default::default()
            }));
            let _ = b2.send(BusEvent::Positions {
                positions: vec![PositionView {
                    lot_id: "L1".into(),
                    leader_name: "alpha".into(),
                    leader: "Alpha111".into(),
                    mint: "Mint1111111111111111111111111111111111111pump".into(),
                    venue: Venue::PumpCurve,
                    tokens: 1_000_000,
                    decimals: 6,
                    cost_sol: 0.2,
                    value_sol: Some(0.25),
                    realized_sol: 0.0,
                    unrealized_sol: Some(0.05),
                    opened_ms: 0,
                    shadow: true,
                }],
            });
            if i % 3 == 0 {
                let _ = b2.send(BusEvent::Detected {
                    leader_name: "alpha".into(),
                    leader: "A".into(),
                    side: Side::Buy,
                    mint: "Mint1111111111111111111111111111111111111pump".into(),
                    venue: Venue::PumpCurve,
                    sol: 1.2,
                    slot: 1000 + i,
                    source: SourceKind::Grpc,
                    signature: "sig".into(),
                });
            }
            if i % 5 == 0 {
                let _ = b2.send(BusEvent::Skipped { leader_name: "alpha".into(), mint: "MayhemMint".into(), side: Side::Buy, reason: "MAYHEM_COIN".into(), detail: "".into(), leader_sig: "s".into() });
            }
            i += 1;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web");
    serve("127.0.0.1:8799", st, Some(web)).await
}
