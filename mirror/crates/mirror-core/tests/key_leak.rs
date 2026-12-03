//! Spec §2.4: run the real binary with a file-loaded trading key, exercise
//! startup, the dashboard API and the CLI subcommands, then grep ALL output
//! (stdout + stderr) for the key in every common encoding. Any hit fails.
use solana_sdk::signature::Keypair;
use solana_sdk::signer::Signer;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn no_key_material_in_any_output() {
    let dir = std::env::temp_dir().join(format!("mirror-leak-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let kp = Keypair::new();
    let bytes = kp.to_bytes();
    let json = format!("[{}]", bytes.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","));
    let key_path = dir.join("hot.json");
    std::fs::write(&key_path, &json).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    // Config: example file with overrides.
    let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mirror.example.toml")).unwrap();
    let mut v: toml::Value = toml::from_str(&example).unwrap();
    let t = v.as_table_mut().unwrap();
    t["keys"].as_table_mut().unwrap().insert("source".into(), "file".into());
    t["keys"].as_table_mut().unwrap().insert("file_path".into(), key_path.display().to_string().into());
    t["storage"].as_table_mut().unwrap().insert("sqlite_path".into(), dir.join("m.db").display().to_string().into());
    t["api"].as_table_mut().unwrap().insert("bind".into(), "127.0.0.1:18787".into());
    t["api"].as_table_mut().unwrap().insert("static_dir".into(), dir.display().to_string().into());
    t["telemetry"].as_table_mut().unwrap().insert("prometheus_bind".into(), "127.0.0.1:19187".into());
    t["telemetry"].as_table_mut().unwrap().insert("log_level".into(), "debug".into());
    let cfg_path = dir.join("mirror.toml");
    std::fs::write(&cfg_path, toml::to_string(&v).unwrap()).unwrap();
    let bin = env!("CARGO_BIN_EXE_mirror-core");
    let totp = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"; // RFC 6238 test secret, base32

    let mut out = String::new();
    for sub in ["check-config", "soak-report"] {
        let o = Command::new(bin).args([sub, "--config"]).arg(&cfg_path).output().unwrap();
        out.push_str(&String::from_utf8_lossy(&o.stdout));
        out.push_str(&String::from_utf8_lossy(&o.stderr));
    }
    let mut child = Command::new(bin)
        .args(["run", "--config"])
        .arg(&cfg_path)
        .arg("--leaders")
        .arg(dir.join("leaders.toml"))
        .arg("--secrets")
        .arg(dir.join("secrets/connectors.json"))
        .env("MIRROR_TOTP_SECRET", totp)
        .env("HELIUS_API_KEY", "")
        .env("RUST_LOG", "debug")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    // Exercise the API: failed login, status probe, metrics.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let api_up = rt.block_on(async {
        let c = reqwest::Client::new();
        let a = c.post("http://127.0.0.1:18787/api/login").json(&serde_json::json!({"code": "000000"})).send().await.map(|r| r.status().as_u16()).unwrap_or(0);
        let _ = c.get("http://127.0.0.1:18787/api/status").send().await;
        let m = c.get("http://127.0.0.1:19187/metrics").send().await.map(|r| r.status().as_u16()).unwrap_or(0);
        (a, m)
    });
    child.kill().ok();
    let mut s = String::new();
    child.stdout.take().unwrap().read_to_string(&mut s).ok();
    child.stderr.take().unwrap().read_to_string(&mut s).ok();
    out.push_str(&s);
    std::fs::write(dir.join("captured.log"), &out).unwrap();

    assert_eq!(api_up.0, 401, "dashboard should be up and reject a wrong code; log:\n{out}");
    assert_eq!(api_up.1, 200, "metrics endpoint up");
    assert!(out.contains("starting"), "process started; log:\n{out}");
    assert!(out.contains(&kp.pubkey().to_string()), "pubkey is fine to log and should appear");

    let needles = [
        bs58::encode(&bytes).into_string(),
        bs58::encode(&bytes[..32]).into_string(),
        json.clone(),
        json[1..40].to_string(),
        hexs(&bytes[..32]),
        bytes[..16].iter().map(|b| b.to_string()).collect::<Vec<_>>().join(", "),
    ];
    for n in &needles {
        assert!(!out.contains(n.as_str()), "KEY MATERIAL LEAKED into output: {}…", &n[..8.min(n.len())]);
    }
    std::fs::remove_dir_all(&dir).ok();
}
