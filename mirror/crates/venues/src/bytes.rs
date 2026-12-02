//! Minimal little-endian readers for Anchor/borsh account and instruction
//! data. Out-of-range reads return None instead of panicking.
use solana_sdk::pubkey::Pubkey;

#[derive(Clone, Copy)]
pub struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.buf.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    pub fn bool(&mut self) -> Option<bool> {
        self.u8().map(|b| b != 0)
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn u128(&mut self) -> Option<u128> {
        self.take(16).map(|b| u128::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn i128(&mut self) -> Option<i128> {
        self.take(16).map(|b| i128::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn pubkey(&mut self) -> Option<Pubkey> {
        self.take(32).map(|b| Pubkey::new_from_array(b.try_into().unwrap()))
    }
}

pub fn u64_at(buf: &[u8], off: usize) -> Option<u64> {
    Reader::new(buf, off).u64()
}

/// SPL token account: amount at offset 64 (same for Token-2022 base layout).
pub fn token_account_amount(data: &[u8]) -> Option<u64> {
    u64_at(data, 64)
}

pub fn token_account_mint(data: &[u8]) -> Option<Pubkey> {
    Reader::new(data, 0).pubkey()
}

pub fn token_account_owner(data: &[u8]) -> Option<Pubkey> {
    Reader::new(data, 32).pubkey()
}

/// SPL mint: supply at 36, decimals at 44 (same base layout for Token-2022).
pub fn mint_supply_decimals(data: &[u8]) -> Option<(u64, u8)> {
    Some((u64_at(data, 36)?, *data.get(44)?))
}
