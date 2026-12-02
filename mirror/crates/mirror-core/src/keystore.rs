//! Trading key loading. The key is read once at startup from a systemd
//! credential (encrypted at rest by systemd, `LoadCredentialEncrypted=`) or,
//! for development only, from a 0600 file. Raw bytes are held in
//! `Zeroizing` buffers and wiped as soon as the `Keypair` is built; the
//! `Keypair`'s signing key zeroizes itself on drop (ed25519-dalek `zeroize`).
//!
//! `HotKey` deliberately has a Debug impl that prints only the public key,
//! no Serialize impl, and no accessor for the secret bytes.
use anyhow::{bail, Context, Result};
use mirror_common::config::{KeySource, KeysCfg};
use solana_sdk::signature::Keypair;
use solana_sdk::signer::Signer;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct HotKey(Arc<Keypair>);

impl HotKey {
    pub fn from_keypair(kp: Keypair) -> Self {
        HotKey(Arc::new(kp))
    }
    pub fn pubkey(&self) -> mirror_common::Pubkey {
        self.0.pubkey()
    }
    pub fn keypair(&self) -> &Keypair {
        &self.0
    }
}

impl std::fmt::Debug for HotKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HotKey({})", self.0.pubkey())
    }
}

/// Parse the Solana CLI key format (a JSON array of 64 numbers) without
/// letting the secret pass through any error message.
pub fn parse_keypair_json(raw: &[u8]) -> Result<Keypair> {
    let text = std::str::from_utf8(raw).map_err(|_| anyhow::anyhow!("key file is not UTF-8"))?;
    let inner = text.trim().strip_prefix('[').and_then(|s| s.strip_suffix(']')).ok_or_else(|| anyhow::anyhow!("key file is not a JSON byte array"))?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(64));
    for part in inner.split(',') {
        let v: u8 = part.trim().parse().map_err(|_| anyhow::anyhow!("key file contains a non-byte value"))?;
        bytes.push(v);
    }
    if bytes.len() != 64 {
        bail!("key file must hold 64 bytes, found {}", bytes.len());
    }
    let kp = Keypair::try_from(bytes.as_slice()).map_err(|_| anyhow::anyhow!("key bytes are not a valid ed25519 keypair"))?;
    Ok(kp)
}

fn read_secret_file(path: &Path, require_0600: bool) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(unix)]
    if require_0600 {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).with_context(|| format!("stat {}", path.display()))?.permissions().mode();
        if mode & 0o077 != 0 {
            bail!("{} must not be readable by group/other (chmod 600)", path.display());
        }
    }
    let _ = require_0600;
    Ok(Zeroizing::new(std::fs::read(path).with_context(|| format!("reading {}", path.display()))?))
}

/// Load the hot key per config. `KeySource::None` → Ok(None) (shadow only).
pub fn load(cfg: &KeysCfg) -> Result<Option<HotKey>> {
    let raw = match cfg.source {
        KeySource::None => return Ok(None),
        KeySource::SystemdCredential => {
            let dir = std::env::var_os("CREDENTIALS_DIRECTORY").context("CREDENTIALS_DIRECTORY not set: run under systemd with LoadCredentialEncrypted=")?;
            read_secret_file(&PathBuf::from(dir).join(&cfg.credential_name), false)?
        }
        KeySource::File => {
            if cfg.file_path.is_empty() {
                bail!("keys.file_path is empty");
            }
            read_secret_file(Path::new(&cfg.file_path), true)?
        }
    };
    let kp = parse_keypair_json(&raw)?;
    if !cfg.wallet_pubkey.is_empty() && kp.pubkey().to_string() != cfg.wallet_pubkey {
        bail!("loaded key does not match keys.wallet_pubkey");
    }
    Ok(Some(HotKey(Arc::new(kp))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_and_never_echoes_secret() {
        let kp = Keypair::new();
        let json = format!("[{}]", kp.to_bytes().iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","));
        let back = parse_keypair_json(json.as_bytes()).unwrap();
        assert_eq!(back.pubkey(), kp.pubkey());
        let hk = HotKey(Arc::new(back));
        let dbg = format!("{hk:?}");
        assert_eq!(dbg, format!("HotKey({})", kp.pubkey()));
        // error messages never contain the input
        let bad = format!("[{},999]", kp.to_bytes()[..63].iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","));
        let e = format!("{:#}", parse_keypair_json(bad.as_bytes()).unwrap_err());
        assert!(!e.contains(&json[1..20]));
    }

    #[cfg(unix)]
    #[test]
    fn file_source_requires_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mirror-ks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("k.json");
        let kp = Keypair::new();
        std::fs::write(&p, format!("[{}]", kp.to_bytes().iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","))).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let cfg = KeysCfg { source: KeySource::File, file_path: p.display().to_string(), ..Default::default() };
        assert!(load(&cfg).is_err());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load(&cfg).unwrap().unwrap().pubkey(), kp.pubkey());
        let wrong = KeysCfg { wallet_pubkey: Keypair::new().pubkey().to_string(), ..cfg };
        assert!(load(&wrong).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
