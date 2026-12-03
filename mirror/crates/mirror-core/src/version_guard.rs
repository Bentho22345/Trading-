//! Program version guard (startup, off the hot path).
//!
//! For each venue program we read its upgradeable-loader `Program` account,
//! follow it to the `ProgramData` account and take the last-deployed slot.
//! The first run records a baseline in the kv table; any later change raises
//! a critical alert ("venue program upgraded — review before trusting native
//! builders"). Layout per `solana-loader-v3-interface` 9.0.0
//! `UpgradeableLoaderState` (bincode: u32 tag, then fields):
//!   Program     = tag 2, programdata_address: Pubkey          (36 bytes)
//!   ProgramData = tag 3, slot: u64, authority: Option<Pubkey> (45 bytes + code)
use mirror_common::Pubkey;
use mirror_storage::Db;

pub fn programdata_address(program_account: &[u8]) -> Option<Pubkey> {
    if program_account.len() < 36 || program_account[..4] != 2u32.to_le_bytes() {
        return None;
    }
    Some(Pubkey::new_from_array(program_account[4..36].try_into().ok()?))
}

pub fn last_deploy_slot(programdata_account: &[u8]) -> Option<u64> {
    if programdata_account.len() < 12 || programdata_account[..4] != 3u32.to_le_bytes() {
        return None;
    }
    Some(u64::from_le_bytes(programdata_account[4..12].try_into().ok()?))
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Baseline,
    Unchanged,
    Upgraded { was: u64 },
}

/// Compare with the stored baseline and record the new slot.
pub fn check(db: &Db, program: &str, slot: u64) -> anyhow::Result<Verdict> {
    let key = format!("program_deploy_slot:{program}");
    let prev = db.kv_get(&key)?.and_then(|v| v.parse::<u64>().ok());
    db.kv_set(&key, &slot.to_string())?;
    Ok(match prev {
        None => Verdict::Baseline,
        Some(p) if p == slot => Verdict::Unchanged,
        Some(p) => Verdict::Upgraded { was: p },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loader_accounts_and_tracks_upgrades() {
        let pd = Pubkey::new_unique();
        let mut prog = 2u32.to_le_bytes().to_vec();
        prog.extend_from_slice(pd.as_ref());
        assert_eq!(programdata_address(&prog), Some(pd));
        assert_eq!(programdata_address(&prog[..20]), None);
        let mut data = 3u32.to_le_bytes().to_vec();
        data.extend_from_slice(&474_715_515u64.to_le_bytes());
        data.push(0);
        assert_eq!(last_deploy_slot(&data), Some(474_715_515));
        assert_eq!(last_deploy_slot(&prog), None);

        let db = Db::memory().unwrap();
        assert_eq!(check(&db, "pump", 10).unwrap(), Verdict::Baseline);
        assert_eq!(check(&db, "pump", 10).unwrap(), Verdict::Unchanged);
        assert_eq!(check(&db, "pump", 12).unwrap(), Verdict::Upgraded { was: 10 });
        assert_eq!(check(&db, "pump", 12).unwrap(), Verdict::Unchanged);
    }
}
