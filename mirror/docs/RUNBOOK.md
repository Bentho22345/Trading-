# RUNBOOK

## 1. Pick a region

MIRROR should run close to your stream source and senders. You're in US East,
so try New York/Newark first, then Frankfurt and Amsterdam for comparison. On each
candidate VPS:

```bash
python3 scripts/region_probe config/mirror.toml
```

Pick the host with the lowest median RTT to the LaserStream endpoint and the
Helius Sender. Under ~2 ms is good co-location; 10 ms+ costs you slots.

## 2. Install (systemd, the only supported way to go live)

Build on the server:

```bash
cargo build --release --locked -p mirror-core
```

Then follow the commented steps at the top of
`deploy/systemd/mirror-core.service` (user, directories, config, env file,
encrypted hot key, enable). Key points:

- `/etc/mirror/mirror.toml`: start from `config/mirror.example.toml`. Set
  `api.static_dir = "/opt/mirror/web"`.
- `/etc/mirror/mirror.env` (mode 600): `MIRROR_TOTP_SECRET`, `TZ`, and
  optionally `HELIUS_API_KEY` / `JUPITER_API_KEY` / `TELEGRAM_BOT_TOKEN`. API
  keys can be pasted on the Connectors page instead; environment variables win.
- **Shadow first:** leave `[keys] source = "none"` and remove the
  `LoadCredentialEncrypted=` line until you're ready for live.

Install the secret scanner if you'll commit from this checkout:

```bash
./scripts/install-hooks.sh
```

### Shadow-only alternative: docker compose

The stack runs mirror + Prometheus (`127.0.0.1:9090`) + Grafana (`127.0.0.1:3000`,
"MIRROR" dashboard). Copy `config/mirror.example.toml` to
`deploy/mirror.toml` and `deploy/mirror.env.example` to `deploy/mirror.env`,
then:

```bash
docker compose -f deploy/docker-compose.yml up -d --build
```

The container has no access to the systemd credential store, so it can't trade
live.

## 3. Dashboard login (TOTP)

```bash
mirror-core totp-setup
```

Scan the printed URI with your authenticator app and put the secret in
`MIRROR_TOTP_SECRET`. Without it the dashboard stays off. The dashboard
binds to `127.0.0.1:8787`; reach it with:

```bash
ssh -L 8787:127.0.0.1:8787 you@server
```

or bind `api.bind` to the server's Tailscale IP. Public binds are rejected at
startup. Sessions are HttpOnly + SameSite=Strict cookies; 5 failed logins in 5
minutes locks login briefly.

## 4. Connect services (Connectors page)

| Card | What you paste | Test does |
|---|---|---|
| Helius | API key | `getSlot` through your key |
| RPC | URL (+ key) | `getSlot` |
| Jupiter | API key (optional) | probes `/build`; 401/403 = key rejected |
| Telegram | bot token, your user ID, chat ID | `getMe` (Bot API details marked TODO_VERIFY) |
| LaserStream / Jito | endpoint | TCP reachability |
| Custom | URL + header | GET |

Values are stored in `secrets/connectors.json` (0600) and shown back only as
`••••last4`. Saving a field empty keeps the old value. Pasting anything that
looks like a private key or seed phrase is refused.

**Restart after changing feed keys** (the gRPC/WS feeds read them at startup).

## 5. Choose leaders

1. On **Connectors → Wallets**, add candidate addresses as **track only**.
   They're recorded (every trade goes to `leader_trades`) but not copied. You
   can also import a GMGN/Kolscan/Cielo-style CSV with `scout --csv` (step 6).
2. Let them run for days, ideally a week or more.
3. Score them:

   ```bash
   mirror-core scout --days 14
   ```

   Read **followability**, not raw PnL: it's what you'd have made entering 1 or 2
   slots late at your bankroll, after fees. A wallet with high PnL but negative
   "follow +1" is a fast flipper you can't catch. Flags: bot-like, same-slot
   buy+sell, copier-bait (exits within 5 s), PnL concentrated in 3 trades.
   The tail of the report is ready-to-paste `leaders.toml` entries.
4. Switch the good ones to **copy** (instant, no restart; `leaders.toml` is
   rewritten).

`w_mult` scales a leader's sizing (1.0 = same fraction as the leader).

Note: wallets added while running get the gRPC feed immediately; the WS
fallback feeds pick them up after a restart.

## 6. Shadow soak (72 h minimum)

Run in shadow mode with your real leaders. Watch the dashboard, `/latency`,
and Grafana. Then generate the report:

```bash
mirror-core soak-report
```

It passes only with ≥72 h of data, detect→sign p99 ≤ 10 ms, no reconciliation
drift alerts, no orphaned positions, and no manual kill/panic-sell. Fix what
fails and soak again.

To sanity-check behaviour on historical data, use the replay simulator. Put
`getTransaction` JSON files in a folder (plus optional
`accounts/<ADDRESS>.json` `getAccountInfo` snapshots, e.g. the pump fee
config, for native pricing), then:

```bash
mirror-core replay --dir path/to/txs
```

## 7. Go live

1. Create a **new** hot wallet, fund it with the bankroll only, and encrypt it:

   ```bash
   systemd-creds encrypt --name=mirror-hot-wallet hot.json /etc/credstore.encrypted/mirror-hot-wallet
   ```

   ```bash
   shred -u hot.json
   ```

2. In `mirror.toml`: `[keys] source = "systemd_credential"`,
   `wallet_pubkey = "<hot wallet public key>"`. Re-add the
   `LoadCredentialEncrypted=` line to the unit.
3. Confirm (shows the soak report first, then asks you to type `GO LIVE`):

   ```bash
   mirror-core go-live
   ```

4. Set `mode.run_mode = "live"`, then restart:

   ```bash
   systemctl restart mirror-core
   ```

   The startup Telegram message says `Mode: LIVE`; if any gate fails it stays in
   shadow and says why.

Start with small `sizing.max_trade_sol` and raise it as live results match the soak.

## 8. Operating

**Telegram** (only your user ID is obeyed):

| Command | Effect |
|---|---|
| `/status` `/positions` `/pnl` `/leaders` `/latency` `/digest` | read-only views |
| `/pause` / `/resume` | stop/start new buys (sells keep mirroring) |
| `/pause_leader <name>` / `/resume_leader <name>` | per leader |
| `/set <section.key> <value>` | change a hot setting, e.g. `/set sizing.max_trade_sol 0.1`. Runtime only; edit `mirror.toml` to persist |
| `/kill` | stop all new buys until resumed |
| `/sellall confirm` | market-exit every position |
| `/mode shadow` / `/mode live GO LIVE` | switch mode (live re-checks the gate) |
| `/quiet [level]` | notification level |

Trade cards have **Sell 50% / Sell 100% / Pause leader** buttons. A daily digest
is pushed at `telegram.digest_hour_local` (server time; set `TZ`).

**Dashboard:** KILL and PANIC SELL need a 2-second hold. Positions have Sell
50% / 100%.

**Config hot reload:** edits to the `sizing`, `risk`, `filters` and `exec`
sections in `mirror.toml` apply within ~2 s and each changed key is announced
(`ConfigChanged` on Telegram). Other sections need a restart.

**Behaviour changes:** every change to sizing, risk or exits goes in
`CHANGELOG.md`; the latest entries are sent on Telegram at startup.

## 9. Incidents

| Symptom | Do this |
|---|---|
| Anything looks wrong with real money at stake | `/kill` (stops buys), then `/sellall confirm` if you want out. Sells always work |
| "Venue program upgraded" alert | A DEX program was redeployed. `/pause`, read the venue's changelog/IDL; native builders may now be wrong. Resume when verified |
| "Program check failed" | A configured program ID isn't executable: wrong ID or network. Don't trade |
| "Reconciliation drift" | Book and on-chain balances disagree (live). Check `/positions` against an explorer; restart rebuilds from the stored book + reconciliation |
| Many `MAYHEM_UNVERIFIED` skips | The curve/pool for those coins isn't streamed yet (feed lag or missing account subscriptions). Expected for a moment on brand-new coins; persistent means a feed problem |
| Many `send_*` failures / buys paused with `failure_limit` | Sender down or tips too low. Check `/latency`, Helius status; buys resume with `/resume` |
| Telegram silent | Check `TELEGRAM_BOT_TOKEN`, `allowed_user_id`, `chat_id`; the bot logs `telegram stopped:` on fatal errors |
| Dashboard won't start | `MIRROR_TOTP_SECRET` missing or not base32, or `api.bind` isn't loopback/Tailscale |
| Hot wallet may be compromised | Stop the service, move funds from another machine with your own wallet software, create a new hot wallet. MIRROR intentionally has no transfer command |

Logs: `journalctl -u mirror-core -f`. Audit trail (every command, who sent it):
the `audit_log` table in `data/mirror.sqlite` (append-only).
