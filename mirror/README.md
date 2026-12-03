# MIRROR

A self-hosted Solana memecoin copy trader. MIRROR watches a list of leader
wallets and mirrors their buys and sells **proportionally**: if a leader puts
5% of their SOL into a coin, MIRROR puts 5% of your bankroll in (times a
per-leader multiplier, inside your risk caps). When they sell half, you sell
half of that position.

It runs on your own server, in **shadow mode by default** (paper trading with
a virtual wallet), and can only trade real SOL after a 72-hour soak report
passes and you type `GO LIVE`.

> **Read this first: honest warnings**
>
> - **You will usually be slower than the leader.** One Solana slot is about
>   400 ms. A realistic copy lands 1–2 slots after the leader on a $500/month
>   setup. Same-slot copies need co-located shred feeds ($1,200–3,000/month all-in)
>   and still aren't guaranteed. See `docs/LATENCY.md`.
> - **Late entries cost money.** On a memecoin's bonding curve, every buyer
>   ahead of you raises your price. Leaders who flip within a slot or two
>   cannot be followed profitably. Use the Scout's *followability* score
>   before copying anyone.
> - **Fees eat small trades.** A 0.001 SOL Sender tip is 1% of a 0.1 SOL
>   trade, paid on the buy and again on the sell, before priority and
>   venue fees. The fee-ratio guard skips trades where fees are too large a
>   share.
> - **Memecoins mostly go to zero.** Copying a profitable wallet doesn't
>   copy its edge: insiders, bundlers and wallets that bait copiers exist.
>   Expect losses. Only fund the hot wallet with money you can lose entirely.
> - **This is not financial advice**, and nothing here is audited.

## Use a dedicated hot wallet

- Create a **new** keypair used only by MIRROR. Never import your main wallet.
- Fund it with the bankroll only. Keep everything else in a cold wallet.
- The key lives in an encrypted systemd credential (`systemd-creds`), is
  zeroized in memory and is never logged, displayed or sent anywhere. There is
  **no withdraw or transfer command**. The dashboard and Telegram can pause,
  kill and sell, but they can't move funds out.
- The dashboard and Connectors page **refuse pasted private keys and seed
  phrases**. Leader wallets are added by public address only.

## What's in the box

| Part | What it does |
|---|---|
| `mirror-core` | The trading process: stream feeds → decode → size → risk → build → sign → send, on one pinned thread |
| Dashboard (PWA) | `127.0.0.1:8787` with TOTP login: live feed, positions, hold-to-confirm kill/panic-sell, **Connectors** page (API keys, wallets to track, connection tests) |
| Telegram bot | Trade cards, alerts, `/status`, `/pnl`, `/pause`, `/kill`, `/sellall confirm`, daily digest. Locked to your user ID |
| Scout | `mirror-core scout`: grades tracked wallets by what *you* would have made copying them late |
| Replay | `mirror-core replay --dir`: runs recorded transactions through the real engine in shadow mode |
| Deploy | systemd unit (live), docker compose + Prometheus + Grafana (shadow/monitoring) |

## Quick start (shadow mode)

```bash
cp config/mirror.example.toml config/mirror.toml
```

```bash
cargo run --release -p mirror-core -- totp-setup
```

Add the printed secret to your authenticator app and export it as
`MIRROR_TOTP_SECRET`, then start the bot:

```bash
cargo run --release -p mirror-core -- run
```

Open `http://127.0.0.1:8787` (over an SSH tunnel or Tailscale if it's on a
server), log in with your TOTP code, and use the **Connectors** page to:
1. paste your Helius API key (and Jupiter / Telegram if you use them) and hit **Test**;
2. add leader wallets by address, first as **track only**, then switch to **copy**.

After a few days of tracking, `mirror-core scout` tells you which wallets are
worth copying. The full procedure, including going live, is in
[`docs/RUNBOOK.md`](docs/RUNBOOK.md).

## Docs

- [`docs/RUNBOOK.md`](docs/RUNBOOK.md): install, operate, go live, incidents
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): how a copy flows through the system
- [`docs/LATENCY.md`](docs/LATENCY.md): tiers, costs and what's realistic
- [`docs/DECISIONS.md`](docs/DECISIONS.md): defaults chosen and why
- [`docs/SOURCES.md`](docs/SOURCES.md): every program ID, endpoint and fee, with where and when it was verified
- [`CHANGELOG.md`](CHANGELOG.md): every behaviour change (also announced on Telegram at startup)

## Development

```bash
just test
```

`just` lists the other tasks: `lint`, `audit`, `scan` (secret scan), `hooks`
(install the pre-commit key scanner), `replay`, `scout`, `probe`, `up`.
