use mirror_common::config::ProgramsCfg;
use mirror_common::ids::parse_pk;
use mirror_common::types::Venue;
use solana_sdk::pubkey::Pubkey;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Programs {
    pub pump_curve: Pubkey,
    pub pump_amm: Pubkey,
    pub pump_fees: Pubkey,
    pub launchlab: Pubkey,
    pub cpmm: Pubkey,
    pub amm_v4: Pubkey,
    pub dbc: Pubkey,
    pub damm_v2: Pubkey,
    pub damm_v1: Pubkey,
    pub jupiter: Pubkey,
}

impl Programs {
    pub fn from_cfg(c: &ProgramsCfg) -> anyhow::Result<Self> {
        Ok(Self {
            pump_curve: parse_pk(&c.pump_curve)?,
            pump_amm: parse_pk(&c.pump_amm)?,
            pump_fees: parse_pk(&c.pump_fees)?,
            launchlab: parse_pk(&c.raydium_launchlab)?,
            cpmm: parse_pk(&c.raydium_cpmm)?,
            amm_v4: parse_pk(&c.raydium_amm_v4)?,
            dbc: parse_pk(&c.meteora_dbc)?,
            damm_v2: parse_pk(&c.meteora_damm_v2)?,
            damm_v1: parse_pk(&c.meteora_damm_v1)?,
            jupiter: parse_pk(&c.jupiter_v6)?,
        })
    }

    pub fn mainnet() -> Self {
        Self::from_cfg(&ProgramsCfg::default()).expect("defaults valid")
    }

    pub fn venue_of(&self, program: &Pubkey) -> Option<Venue> {
        Some(match *program {
            p if p == self.pump_curve => Venue::PumpCurve,
            p if p == self.pump_amm => Venue::PumpSwap,
            p if p == self.launchlab => Venue::RaydiumLaunchLab,
            p if p == self.cpmm => Venue::RaydiumCpmm,
            p if p == self.amm_v4 => Venue::RaydiumAmmV4,
            p if p == self.dbc => Venue::MeteoraDbc,
            p if p == self.damm_v2 => Venue::MeteoraDammV2,
            p if p == self.damm_v1 => Venue::MeteoraDammV1,
            _ => return None,
        })
    }

    pub fn program_of(&self, v: Venue) -> Option<Pubkey> {
        Some(match v {
            Venue::PumpCurve => self.pump_curve,
            Venue::PumpSwap => self.pump_amm,
            Venue::RaydiumLaunchLab => self.launchlab,
            Venue::RaydiumCpmm => self.cpmm,
            Venue::RaydiumAmmV4 => self.amm_v4,
            Venue::MeteoraDbc => self.dbc,
            Venue::MeteoraDammV2 => self.damm_v2,
            Venue::MeteoraDammV1 => self.damm_v1,
            Venue::JupiterOther | Venue::Unknown => return None,
        })
    }

    /// Venue programs watched by the version guard.
    pub fn guarded(&self) -> Vec<(Venue, Pubkey)> {
        Venue::ALL.iter().filter_map(|v| self.program_of(*v).map(|p| (*v, p))).collect()
    }
}
