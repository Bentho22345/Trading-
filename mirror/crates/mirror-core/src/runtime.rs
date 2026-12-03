//! Runtime implementation of the engine's [`Io`]: everything slow is
//! spawned onto the tokio runtime and answers back through the engine's
//! input channel. Nothing here blocks the engine thread.
use crate::engine::{Input, Io, JupiterJob};
use crate::gate;
use mirror_common::config::{ExecCfg, SenderKind};
use mirror_common::events::BusEvent;
use mirror_common::Pubkey;
use mirror_exec::plan::{PlanError, Planner};
use mirror_exec::sender::Senders;
use mirror_exec::SignedTx;
use mirror_signal::grpc::Interest;
use mirror_storage::{DbWrite, Writer};
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, watch};

pub struct RuntimeIo {
    pub rt: tokio::runtime::Handle,
    pub bus: broadcast::Sender<BusEvent>,
    pub writer: Writer,
    pub senders: Option<Arc<Senders>>,
    pub jupiter_planner: Option<Arc<Planner>>,
    pub exec_cfg: ExecCfg,
    pub input: crossbeam_channel::Sender<Input>,
    pub interest: Arc<RwLock<Interest>>,
    pub refresh: watch::Sender<()>,
    pub db_path: PathBuf,
}

impl Io for RuntimeIo {
    fn publish(&self, e: BusEvent) {
        // broadcast::send never blocks; with no subscriber it just drops.
        let _ = self.bus.send(e);
    }

    fn db(&self, w: DbWrite) {
        self.writer.send(w);
    }

    fn send(&self, copy_id: u64, tx: SignedTx, tier: Option<SenderKind>) {
        let Some(s) = self.senders.clone() else { return };
        let input = self.input.clone();
        self.rt.spawn(async move {
            let results = s.fan_out(&tx, tier).await;
            let _ = input.try_send(Input::Sent { copy_id, results });
        });
    }

    fn jupiter(&self, copy_id: u64, job: JupiterJob) {
        let input = self.input.clone();
        let Some(p) = self.jupiter_planner.clone() else {
            let _ = input.try_send(Input::Planned { copy_id, result: Err(PlanError::Jupiter("disabled".into())) });
            return;
        };
        let cfg = self.exec_cfg.clone();
        self.rt.spawn(async move {
            let result = p.plan_jupiter(&cfg, job.side, job.venue, &job.mint, job.amount, job.slippage_bps).await;
            let _ = input.try_send(Input::Planned { copy_id, result });
        });
    }

    fn watch(&self, accounts: Vec<Pubkey>) {
        {
            let mut i = self.interest.write();
            for a in accounts {
                if !i.accounts.contains(&a) {
                    i.accounts.push(a);
                }
            }
        }
        let _ = self.refresh.send(());
    }

    fn request_live(&self, actor: String, typed: String) {
        let input = self.input.clone();
        let path = self.db_path.clone();
        self.rt.spawn_blocking(move || {
            let res = (|| -> anyhow::Result<(bool, String)> {
                let db = mirror_storage::Db::open(&path)?;
                if !gate::confirm_go_live(&db, &typed, &actor)? {
                    return Ok((false, "typed confirmation must be exactly GO LIVE, after a passing soak report".into()));
                }
                match gate::decide(mirror_common::config::RunMode::Live, true, &db)? {
                    gate::Decision::Live => Ok((true, String::new())),
                    gate::Decision::Shadow { reason } => Ok((false, reason)),
                }
            })();
            let (allowed, reason) = res.unwrap_or_else(|e| (false, format!("{e:#}")));
            let _ = input.try_send(Input::LiveDecision { allowed, actor, reason });
        });
    }

    fn track_leader(&self, leader: Pubkey, add: bool) {
        {
            let mut i = self.interest.write();
            if add {
                if !i.leaders.contains(&leader) {
                    i.leaders.push(leader);
                }
                if !i.token_owners.contains(&leader) {
                    i.token_owners.push(leader);
                }
                if !i.accounts.contains(&leader) {
                    i.accounts.push(leader);
                }
            } else {
                i.leaders.retain(|l| l != &leader);
                i.token_owners.retain(|l| l != &leader);
                i.accounts.retain(|l| l != &leader);
            }
        }
        let _ = self.refresh.send(());
    }
}
