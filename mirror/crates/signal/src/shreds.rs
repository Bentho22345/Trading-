//! Tier 3: raw shreds over UDP (Helius raw shreds) or multicast (DoubleZero
//! Edge), deshredded into transactions in-process.
//!
//! Shred layout (agave `ledger/src/shred`): common header 83 bytes —
//! signature [0..64], variant u8 [64], slot u64 [65..73], index u32
//! [73..77], version u16 [77..79], fec_set_index u32 [79..83]; data header
//! 5 bytes — parent_offset u16 [83..85], flags u8 [85], size u16 [86..88]
//! where `size` = headers + data length. Data shreds from just after one
//! DATA_COMPLETE flag up to and including the next form one serialized
//! `Vec<Entry>`: u64 count, then per entry num_hashes u64, hash [32], u64 tx
//! count and the transactions in wire format.
//!
//! Limits (documented in docs/LATENCY.md): no Reed-Solomon recovery from
//! coding shreds — a batch with a missing data shred is skipped and the
//! other feeds cover it; packet wrappers are assumed absent (raw shred per
//! datagram) — TODO_VERIFY against the purchased feed with `shred_probe`.
use crate::{Payload, Signal, SignalTx};
use mirror_common::tx::TxView;
use mirror_common::types::SourceKind;
use std::collections::{BTreeMap, HashMap};

pub const COMMON_HEADER: usize = 83;
pub const DATA_HEADER_END: usize = 88;
pub const FLAG_DATA_COMPLETE: u8 = 0b0100_0000;
pub const FLAG_LAST_IN_SLOT: u8 = 0b1100_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Data,
    Code,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShredRef<'a> {
    pub kind: Kind,
    pub slot: u64,
    pub index: u32,
    pub flags: u8,
    pub data: &'a [u8],
}

pub fn kind_of(variant: u8) -> Option<Kind> {
    match variant {
        0xA5 => Some(Kind::Data), // legacy data
        0x5A => Some(Kind::Code), // legacy code
        v => match v & 0xF0 {
            0x80 | 0x90 | 0xB0 => Some(Kind::Data), // merkle / chained / chained+resigned
            0x40 | 0x60 | 0x70 => Some(Kind::Code),
            _ => None,
        },
    }
}

pub fn parse(pkt: &[u8]) -> Option<ShredRef<'_>> {
    if pkt.len() < DATA_HEADER_END {
        return None;
    }
    let kind = kind_of(pkt[64])?;
    let slot = u64::from_le_bytes(pkt[65..73].try_into().ok()?);
    let index = u32::from_le_bytes(pkt[73..77].try_into().ok()?);
    if kind == Kind::Code {
        return Some(ShredRef { kind, slot, index, flags: 0, data: &[] });
    }
    let flags = pkt[85];
    let size = u16::from_le_bytes(pkt[86..88].try_into().ok()?) as usize;
    if size < DATA_HEADER_END || size > pkt.len() {
        return None;
    }
    Some(ShredRef { kind, slot, index, flags, data: &pkt[DATA_HEADER_END..size] })
}

/// Parse a serialized `Vec<Entry>` into transactions.
pub fn parse_entries(buf: &[u8], slot: u64) -> Option<Vec<TxView>> {
    let mut p = 0usize;
    let rd_u64 = |p: &mut usize| -> Option<u64> {
        let v = u64::from_le_bytes(buf.get(*p..*p + 8)?.try_into().ok()?);
        *p += 8;
        Some(v)
    };
    let n_entries = rd_u64(&mut p)?;
    if n_entries > 100_000 {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..n_entries {
        let _num_hashes = rd_u64(&mut p)?;
        p += 32;
        let n_tx = rd_u64(&mut p)?;
        if n_tx > 100_000 {
            return None;
        }
        for _ in 0..n_tx {
            let (tx, used) = TxView::from_wire(buf.get(p..)?, slot, None).ok()?;
            p += used;
            out.push(tx);
        }
    }
    Some(out)
}

#[derive(Default)]
struct SlotBuf {
    data: BTreeMap<u32, (Vec<u8>, u8)>,
    next_batch_start: u32,
    done: bool,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub shreds: u64,
    pub code_shreds: u64,
    pub batches_ok: u64,
    pub batches_bad: u64,
    pub txs: u64,
    pub dup_shreds: u64,
}

pub struct Deshredder {
    slots: HashMap<u64, SlotBuf>,
    tip: u64,
    pub keep_slots: u64,
    pub stats: Stats,
}

impl Default for Deshredder {
    fn default() -> Self {
        Self::new()
    }
}

impl Deshredder {
    pub fn new() -> Self {
        Deshredder { slots: HashMap::new(), tip: 0, keep_slots: 32, stats: Stats::default() }
    }

    /// Feed one packet; returns transactions from any batch it completed.
    pub fn push(&mut self, pkt: &[u8]) -> Vec<TxView> {
        let Some(s) = parse(pkt) else { return vec![] };
        self.stats.shreds += 1;
        if s.kind == Kind::Code {
            self.stats.code_shreds += 1;
            return vec![];
        }
        if s.slot + self.keep_slots < self.tip {
            return vec![];
        }
        if s.slot > self.tip {
            self.tip = s.slot;
            let floor = self.tip.saturating_sub(self.keep_slots);
            self.slots.retain(|k, _| *k >= floor);
        }
        let sb = self.slots.entry(s.slot).or_default();
        if sb.done || s.index < sb.next_batch_start {
            return vec![];
        }
        if sb.data.insert(s.index, (s.data.to_vec(), s.flags)).is_some() {
            self.stats.dup_shreds += 1;
            return vec![];
        }
        let mut out = Vec::new();
        // Emit every complete, contiguous batch starting at next_batch_start.
        loop {
            let start = sb.next_batch_start;
            let mut end = None;
            let mut i = start;
            while let Some((_, f)) = sb.data.get(&i) {
                if f & FLAG_DATA_COMPLETE != 0 {
                    end = Some(i);
                    break;
                }
                i += 1;
            }
            let Some(end) = end else { break };
            let mut buf = Vec::new();
            let mut last_flags = 0;
            for k in start..=end {
                let (d, f) = sb.data.remove(&k).unwrap();
                buf.extend_from_slice(&d);
                last_flags = f;
            }
            sb.next_batch_start = end + 1;
            if last_flags & FLAG_LAST_IN_SLOT == FLAG_LAST_IN_SLOT {
                sb.done = true;
            }
            match parse_entries(&buf, s.slot) {
                Some(txs) => {
                    self.stats.batches_ok += 1;
                    self.stats.txs += txs.len() as u64;
                    out.extend(txs);
                }
                None => self.stats.batches_bad += 1,
            }
            if sb.done {
                break;
            }
        }
        out
    }
}

/// Blocking UDP/multicast receive loop for a dedicated thread. Only
/// transactions signed by a watched leader are forwarded.
pub fn run_udp(cfg: &mirror_common::config::ShredFeedCfg, is_leader: impl Fn(&mirror_common::Pubkey) -> bool, sig: SignalTx) -> anyhow::Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::net::{Ipv4Addr, SocketAddr};
    let addr: SocketAddr = cfg.bind.parse()?;
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_recv_buffer_size(64 * 1024 * 1024)?;
    sock.bind(&addr.into())?;
    if let Some(group) = &cfg.multicast_group {
        let g: Ipv4Addr = group.parse()?;
        let iface: Ipv4Addr = cfg.multicast_iface.as_deref().unwrap_or("0.0.0.0").parse()?;
        sock.join_multicast_v4(&g, &iface)?;
    }
    let udp: std::net::UdpSocket = sock.into();
    let mut d = Deshredder::new();
    let mut buf = [0u8; 2048];
    sig.health.connected(SourceKind::Shreds, true);
    loop {
        let n = udp.recv(&mut buf)?;
        let recv_ns = mirror_common::clock::now_ns();
        sig.health.frame(SourceKind::Shreds);
        for tx in d.push(&buf[..n]) {
            if tx.signers().iter().any(&is_leader) {
                let slot = tx.slot;
                sig.send(Signal { source: SourceKind::Shreds, recv_ns, payload: Payload::PreExec { tx: Box::new(tx), executed: None } });
                sig.health.slot(SourceKind::Shreds, slot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signature::{Keypair, Signer};

    fn wire_tx(n: u8) -> Vec<u8> {
        let kp = Keypair::new();
        let ix = solana_sdk::instruction::Instruction::new_with_bytes(solana_sdk::pubkey::Pubkey::new_unique(), &vec![n; 40], vec![]);
        let msg = solana_sdk::message::Message::new(&[ix], Some(&kp.pubkey()));
        bincode::serialize(&solana_sdk::transaction::Transaction::new(&[&kp], msg, solana_sdk::hash::Hash::new_from_array([3u8; 32]))).unwrap()
    }

    fn entries(txs_per_entry: &[usize]) -> (Vec<u8>, usize) {
        let mut b = (txs_per_entry.len() as u64).to_le_bytes().to_vec();
        let mut total = 0;
        for &n in txs_per_entry {
            b.extend_from_slice(&1u64.to_le_bytes());
            b.extend_from_slice(&[9u8; 32]);
            b.extend_from_slice(&(n as u64).to_le_bytes());
            for i in 0..n {
                b.extend(wire_tx(i as u8));
                total += 1;
            }
        }
        (b, total)
    }

    fn shreds(slot: u64, first_index: u32, payload: &[u8], last_in_slot: bool) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = payload.chunks(1000).collect();
        chunks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut p = vec![0u8; DATA_HEADER_END];
                p[64] = 0x96; // chained merkle data
                p[65..73].copy_from_slice(&slot.to_le_bytes());
                p[73..77].copy_from_slice(&(first_index + i as u32).to_le_bytes());
                let last = i == chunks.len() - 1;
                p[85] = if last {
                    if last_in_slot {
                        FLAG_LAST_IN_SLOT
                    } else {
                        FLAG_DATA_COMPLETE
                    }
                } else {
                    0
                };
                let size = (DATA_HEADER_END + c.len()) as u16;
                p[86..88].copy_from_slice(&size.to_le_bytes());
                p.extend_from_slice(c);
                p.extend_from_slice(&[0xEE; 200]); // merkle proof / padding beyond `size`
                p
            })
            .collect()
    }

    #[test]
    fn reassembles_out_of_order() {
        let (b1, n1) = entries(&[3, 2]);
        let (b2, n2) = entries(&[5]);
        let s1 = shreds(100, 0, &b1, false);
        let s2 = shreds(100, s1.len() as u32, &b2, true);
        let mut all: Vec<Vec<u8>> = s1.into_iter().chain(s2).collect();
        all.reverse();
        let mut d = Deshredder::new();
        let mut got = 0;
        for p in &all {
            got += d.push(p).len();
        }
        assert_eq!(got, n1 + n2);
        assert_eq!(d.stats.batches_ok, 2);
        // replays are ignored
        for p in &all {
            assert!(d.push(p).is_empty());
        }
    }

    #[test]
    fn missing_shred_blocks_batch_only() {
        let (b1, _) = entries(&[8]);
        let (b2, n2) = entries(&[2]);
        let s1 = shreds(7, 0, &b1, false);
        assert!(s1.len() >= 2);
        let s2 = shreds(7, s1.len() as u32, &b2, false);
        let mut d = Deshredder::new();
        let mut got = 0;
        for p in s1.iter().skip(1).chain(s2.iter()) {
            got += d.push(p).len();
        }
        // first batch incomplete → nothing; second batch waits behind it
        assert_eq!(got, 0);
        got += d.push(&s1[0]).len();
        assert!(got >= n2);
        assert_eq!(kind_of(0x45), Some(Kind::Code));
        assert!(parse(&[0u8; 10]).is_none());
    }
}
