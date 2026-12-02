//! Execution plane (spec §5.7): build → sign once → fan out the same bytes
//! to every enabled sender → track confirmation. Shadow mode runs the same
//! planning and sizing but produces a simulated fill instead of sending.
pub mod assemble;
pub mod confirm;
pub mod fees;
pub mod jupiter;
pub mod plan;
pub mod sender;
pub mod shadow;

pub use assemble::{sign_tx, SignedTx};
pub use plan::{ExecPlan, PlanError, Planner};
