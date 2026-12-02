//! RFC 6238 TOTP (HMAC-SHA1, 30 s step, 6 digits), RFC 4648 base32.
use hmac::{Hmac, Mac};
use sha1::Sha1;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut bits: u64 = 0;
    let mut n = 0u32;
    let mut out = Vec::new();
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '=' && *c != '-') {
        let v = ALPHABET.iter().position(|&a| a == c.to_ascii_uppercase() as u8)? as u64;
        bits = (bits << 5) | v;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    Some(out)
}

pub fn base32_encode(b: &[u8]) -> String {
    let mut out = String::new();
    let mut bits: u64 = 0;
    let mut n = 0u32;
    for &x in b {
        bits = (bits << 8) | x as u64;
        n += 8;
        while n >= 5 {
            n -= 5;
            out.push(ALPHABET[((bits >> n) & 31) as usize] as char);
        }
        bits &= (1 << n) - 1;
    }
    if n > 0 {
        out.push(ALPHABET[((bits << (5 - n)) & 31) as usize] as char);
    }
    out
}

pub fn code_at(secret: &[u8], unix_secs: u64) -> u32 {
    let counter = unix_secs / 30;
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("hmac key");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[19] & 0x0f) as usize;
    let bin = ((h[off] as u32 & 0x7f) << 24) | ((h[off + 1] as u32) << 16) | ((h[off + 2] as u32) << 8) | h[off + 3] as u32;
    bin % 1_000_000
}

/// Accept the current step and ±1 (clock skew). Constant-time-ish compare.
pub fn verify(secret: &[u8], code: &str, unix_secs: u64) -> bool {
    let Ok(c) = code.trim().parse::<u32>() else { return false };
    if code.trim().len() != 6 {
        return false;
    }
    let mut ok = false;
    for d in [-30i64, 0, 30] {
        let t = (unix_secs as i64 + d).max(0) as u64;
        ok |= code_at(secret, t) == c;
    }
    ok
}

pub fn new_secret() -> String {
    let b: [u8; 20] = rand::random();
    base32_encode(&b)
}

pub fn otpauth_uri(secret_b32: &str) -> String {
    format!("otpauth://totp/MIRROR?secret={secret_b32}&issuer=MIRROR&algorithm=SHA1&digits=6&period=30")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc6238_vectors() {
        // RFC 6238 appendix B, SHA1 secret "12345678901234567890", 8-digit codes → last 6 digits.
        let k = b"12345678901234567890";
        assert_eq!(code_at(k, 59), 287082);
        assert_eq!(code_at(k, 1111111109), 81804);
        assert_eq!(code_at(k, 1234567890), 5924);
        assert_eq!(code_at(k, 2000000000), 279037);
        assert!(verify(k, "287082", 59));
        assert!(verify(k, "287082", 80)); // within skew
        assert!(!verify(k, "287083", 59));
        assert!(!verify(k, "28708", 59));
        let s = new_secret();
        assert_eq!(base32_decode(&s).unwrap().len(), 20);
        assert_eq!(base32_encode(&base32_decode("JBSWY3DPEHPK3PXP").unwrap()), "JBSWY3DPEHPK3PXP");
    }
}
