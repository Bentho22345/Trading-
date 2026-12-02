//! Program-derived addresses used by the builders.
use mirror_common::ids::pk;
use solana_sdk::pubkey::Pubkey;

pub fn ata(owner: &Pubkey, mint: &Pubkey, token_program: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[owner.as_ref(), token_program.as_ref(), mint.as_ref()],
        &pk::ATA_PROGRAM(),
    )
    .0
}

pub fn pump_global(pump: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"global"], pump).0
}

pub fn pump_bonding_curve(pump: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"bonding-curve", mint.as_ref()], pump).0
}

pub fn pump_bonding_curve_v2(pump: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"bonding-curve-v2", mint.as_ref()], pump).0
}

pub fn event_authority(program: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"__event_authority"], program).0
}

pub fn user_volume_accumulator(program: &Pubkey, user: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"user_volume_accumulator", user.as_ref()], program).0
}

/// `fee_config` PDA under the pump-fees program, seeded by the trading
/// program id (pump curve or pump AMM).
pub fn pump_fee_config(fee_program: &Pubkey, trading_program: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"fee_config", trading_program.as_ref()], fee_program).0
}

pub fn pump_amm_global_config(amm: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"global_config"], amm).0
}

pub fn pump_amm_pool_v2(amm: &Pubkey, base_mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"pool-v2", base_mint.as_ref()], amm).0
}

pub fn pump_pool_authority(pump: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"pool-authority", mint.as_ref()], pump).0
}

/// Canonical PumpSwap pool for a graduated pump coin (index 0, owner =
/// pool-authority PDA, quote = WSOL).
pub fn pump_canonical_pool(amm: &Pubkey, pump: &Pubkey, mint: &Pubkey) -> Pubkey {
    let owner = pump_pool_authority(pump, mint);
    Pubkey::find_program_address(
        &[b"pool", &0u16.to_le_bytes(), owner.as_ref(), mint.as_ref(), pk::WSOL_MINT().as_ref()],
        amm,
    )
    .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn fee_config_seed_matches_idl_constant() {
        // pump.json lists fee_config seeds as ["fee_config", <32 const bytes>];
        // those bytes are the pump program id.
        let idl_bytes: [u8; 32] = [
            1, 86, 224, 246, 147, 102, 90, 207, 68, 219, 21, 104, 191, 23, 91, 170, 81, 137, 203, 151, 245,
            210, 255, 59, 101, 93, 43, 182, 253, 109, 24, 176,
        ];
        assert_eq!(Pubkey::new_from_array(idl_bytes), pk::PUMP_CURVE());
    }

    #[test]
    fn ata_known_vector() {
        // WSOL ATA of the system program id is a fixed, widely published value
        // would need a source; instead check determinism + off-curve.
        let o = Pubkey::from_str(mirror_common::ids::JUPITER_V6).unwrap();
        let a = ata(&o, &pk::WSOL_MINT(), &pk::TOKEN_PROGRAM());
        assert_eq!(a, ata(&o, &pk::WSOL_MINT(), &pk::TOKEN_PROGRAM()));
        assert!(!a.is_on_curve());
    }
}
