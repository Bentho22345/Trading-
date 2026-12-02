//! Logging setup with a redaction layer of last resort.
//!
//! Primary rule: key material never reaches a log call (the keystore type
//! has no Debug/Display that prints bytes). As defence in depth, every log
//! line passes through `redact`, which masks anything that looks like a
//! 64-byte secret key (base58 of 64 bytes, 86–88 chars) or a JSON byte
//! array of 64 numbers (solana-keygen file format). The key-leak test in
//! mirror-core greps all output for the test key.
use std::io::Write;
use std::sync::OnceLock;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

static B58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

fn is_b58(c: u8) -> bool {
    B58.contains(&c)
}

/// Mask base58 runs long enough to be a 64-byte secret, and 64-element
/// numeric arrays. Signatures are also 64 bytes in base58 (87–88 chars):
/// they are masked too, unless prefixed `sig:` — callers log signatures
/// through `short_sig`, which is far shorter, or explicitly with the prefix.
pub fn redact(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < b.len() {
        if is_b58(b[i]) {
            let start = i;
            while i < b.len() && is_b58(b[i]) {
                i += 1;
            }
            let run = &line[start..i];
            let sig_prefixed = start >= 4 && &line[start - 4..start] == "sig:";
            if run.len() >= 80 && !sig_prefixed {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(run);
            }
        } else if b[i] == b'[' {
            // numeric array of >= 32 entries → redact
            let end = line[i..].find(']').map(|e| i + e + 1);
            if let Some(end) = end {
                let inner = &line[i + 1..end - 1];
                let nums = inner.split(',').filter(|s| s.trim().parse::<u8>().is_ok()).count();
                if nums >= 32 && nums == inner.split(',').count() {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
            out.push('[');
            i += 1;
        } else {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Writer that redacts each buffer before forwarding it.
pub struct RedactingWriter<W: Write>(pub W);

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let s = String::from_utf8_lossy(buf);
        self.0.write_all(redact(&s).as_bytes())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[derive(Clone, Copy)]
pub struct StderrRedacted;

impl<'a> MakeWriter<'a> for StderrRedacted {
    type Writer = RedactingWriter<std::io::Stderr>;
    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter(std::io::stderr())
    }
}

static INIT: OnceLock<()> = OnceLock::new();

pub fn init(level: &str, json: bool) {
    INIT.get_or_init(|| {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
        let b = tracing_subscriber::fmt().with_env_filter(filter).with_writer(StderrRedacted).with_target(false);
        if json {
            let _ = b.json().try_init();
        } else {
            let _ = b.try_init();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::redact;
    #[test]
    fn masks_secret_shapes() {
        let fake = "4".repeat(87);
        assert_eq!(redact(&format!("key={fake} ok")), "key=[REDACTED] ok");
        let arr = (0..64).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        assert_eq!(redact(&format!("x [{arr}] y")), "x [REDACTED] y");
        // pubkeys (32–44 chars) and short arrays stay
        let pk = "So11111111111111111111111111111111111111112";
        assert_eq!(redact(pk), pk);
        assert_eq!(redact("[1,2,3]"), "[1,2,3]");
        assert_eq!(redact(&format!("sig:{fake}")), format!("sig:{fake}"));
    }
}
