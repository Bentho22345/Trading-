//! Connector secrets pasted in the dashboard. Stored in one JSON file with
//! mode 0600 under the gitignored `secrets/` directory, written atomically.
//! Values never leave this module except to the code that uses them: the
//! API only returns masked values, and nothing here is logged.
//!
//! Precedence at startup: environment variable (or systemd credential
//! exposed as env) first, then this store.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub kind: String,
    pub fields: BTreeMap<String, String>,
    pub updated_ms: i64,
}

pub struct SecretStore {
    path: PathBuf,
    entries: BTreeMap<String, Entry>,
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretStore({} entries)", self.entries.len())
    }
}

/// Mask a secret for display: `••••abcd` (last 4 only, and only if long).
pub fn mask(v: &str) -> String {
    let n = v.chars().count();
    if n == 0 {
        return String::new();
    }
    if n < 12 {
        return "••••".into();
    }
    let tail: String = v.chars().skip(n - 4).collect();
    format!("••••{tail}")
}

/// Refuse anything that looks like wallet key material: a 64-byte base58
/// secret key, a JSON byte array (Solana CLI keypair), or a BIP-39-style
/// seed phrase. The trading key is loaded only from the OS secret store.
pub fn looks_like_private_key(v: &str) -> bool {
    let t = v.trim();
    if t.starts_with('[') {
        let nums = t.trim_matches(|c| c == '[' || c == ']').split(',').filter(|p| p.trim().parse::<u8>().is_ok()).count();
        if nums >= 32 {
            return true;
        }
    }
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if (64..=100).contains(&compact.len()) {
        if bs58::decode(&compact).into_vec().map(|b| b.len() == 64).unwrap_or(false) {
            return true;
        }
    }
    let words: Vec<&str> = t.split_whitespace().collect();
    if [12, 15, 18, 21, 24].contains(&words.len()) && words.iter().all(|w| w.len() >= 3 && w.len() <= 8 && w.chars().all(|c| c.is_ascii_lowercase())) {
        return true;
    }
    false
}

impl SecretStore {
    pub fn open(path: &Path) -> Result<Self> {
        let entries = if path.exists() {
            check_mode(path)?;
            serde_json::from_slice(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?).context("secrets file is not valid JSON")?
        } else {
            BTreeMap::new()
        };
        Ok(SecretStore { path: path.to_path_buf(), entries })
    }

    pub fn ids(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }
    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.get(id)
    }
    pub fn get(&self, id: &str, field: &str) -> Option<String> {
        self.entries.get(id).and_then(|e| e.fields.get(field)).filter(|v| !v.is_empty()).cloned()
    }

    /// Insert/replace fields. Empty values keep the stored one (so a form can
    /// resubmit without re-pasting secrets).
    pub fn put(&mut self, id: &str, kind: &str, fields: BTreeMap<String, String>, now_ms: i64) -> Result<()> {
        for v in fields.values() {
            if looks_like_private_key(v) {
                bail!("that looks like a wallet private key or seed phrase: never paste key material here");
            }
            if v.len() > 4096 {
                bail!("value too long");
            }
        }
        let e = self.entries.entry(id.to_string()).or_insert_with(|| Entry { kind: kind.into(), ..Default::default() });
        e.kind = kind.into();
        for (k, v) in fields {
            if !v.trim().is_empty() {
                e.fields.insert(k, v.trim().to_string());
            }
        }
        e.updated_ms = now_ms;
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> Result<bool> {
        let had = self.entries.remove(id).is_some();
        self.save()?;
        Ok(had)
    }

    fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        let data = serde_json::to_vec_pretty(&self.entries)?;
        {
            use std::io::Write;
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&tmp)?;
            f.write_all(&data)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn check_mode(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(path)?.permissions().mode();
        if m & 0o077 != 0 {
            bail!("{} must be chmod 600", path.display());
        }
    }
    let _ = path;
    Ok(())
}

/// Env var first, then the store.
pub fn resolve(env_name: &str, store: Option<&SecretStore>, id: &str, field: &str) -> Option<String> {
    std::env::var(env_name).ok().filter(|v| !v.is_empty()).or_else(|| store.and_then(|s| s.get(id, field)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guard_and_mask() {
        // 64-byte secret, as base58 and as JSON array
        let sk = bs58::encode([7u8; 64]).into_string();
        assert!(looks_like_private_key(&sk));
        let arr = format!("[{}]", vec!["12"; 64].join(","));
        assert!(looks_like_private_key(&arr));
        assert!(looks_like_private_key("abandon ability able about above absent absorb abstract absurd abuse access accident"));
        // addresses and API keys are fine
        assert!(!looks_like_private_key(&bs58::encode([9u8; 32]).into_string()));
        assert!(!looks_like_private_key("8f2c1a6e-1234-4c9a-9b1f-0a1b2c3d4e5f"));
        assert!(!looks_like_private_key("https://mainnet.helius-rpc.com/"));
        assert_eq!(mask("abcdefghijklmnop"), "••••mnop");
        assert_eq!(mask("short"), "••••");
    }

    #[test]
    fn store_roundtrip_0600_and_refusal() {
        let dir = std::env::temp_dir().join(format!("mirror-sec-{}", std::process::id()));
        let p = dir.join("connectors.json");
        let mut s = SecretStore::open(&p).unwrap();
        let mut f = BTreeMap::new();
        f.insert("api_key".into(), "key-1234567890abcd".into());
        s.put("helius", "helius", f, 1).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // empty value keeps the old one
        let mut f = BTreeMap::new();
        f.insert("api_key".into(), "".into());
        s.put("helius", "helius", f, 2).unwrap();
        let s2 = SecretStore::open(&p).unwrap();
        assert_eq!(s2.get("helius", "api_key").as_deref(), Some("key-1234567890abcd"));
        assert!(!format!("{s2:?}").contains("key-1234"));
        let mut bad = BTreeMap::new();
        bad.insert("api_key".into(), bs58::encode([1u8; 64]).into_string());
        let mut s3 = s2;
        assert!(s3.put("x", "custom", bad, 3).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
