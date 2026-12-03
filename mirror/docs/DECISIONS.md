# DECISIONS

## Checkpoint 0 (answered by the user, 2026-12-02)
| Question | Answer |
|---|---|
| Target latency tier | Tier 3: raw shreds + own deshredder, co-located |
| User / server location | US East: New York/Newark first, Frankfurt/Amsterdam as comparison |
| Language | Rust for bot, API and dashboard backend (Axum + teloxide); thin PWA client |
| Key storage | OS secret store: systemd `LoadCredentialEncrypted=`, zeroized in memory |

## Checkpoints 1–6 waived ("skip straight to the full build out")
The user asked for the full build without stopping at checkpoints. Each open question was answered with the spec default, as listed below. **Each of these can be changed in `config/mirror.toml`.** None of them unlocks live trading: that still needs the config flag, the typed confirmation and the user typing "GO LIVE" after a passing soak report.

| Area | Default chosen | Why |
|---|---|---|
| Run mode | `shadow` | Spec: paper before live |
| Signal mode | `confirmed_signal` | No orphan risk. Speculative is opt-in (`preconf`/`preprocessed`, orphan policy `sell_immediately`) |
| Feeds, phase order | LaserStream gRPC (EWR) first; Helius WS / RPC WS fallback; shred UDP/multicast adapter built but disabled until a feed is purchased | Tier 3 requires a paid shred feed (Helius $1,000/mo per IP or DoubleZero Edge $30–100/epoch). The user picks one |
| Senders | Helius Sender (auto Max/SWQOS by fee budget) + plain RPC; Jito off | Sender already includes Jito routing. A separate Jito tip would double-tip |
| Native builders | pump curve (v3) and PumpSwap (v2) | These cover most memecoin flow. Other venues and cashback coins go through Jupiter Swap v2 `/build` (no Jupiter fee) |
| Bankroll | dynamic (free SOL − 0.05 reserve + open cost), WSOL included | Spec default |
| Trade clamps | min 0.005 / max 0.25 SOL, fee-ratio cap 3% | Spec default |
| Exits | ≥98% or dust → sell 100%; transfer-out → treated as sell | Spec default |
| Chase guard | skip if our expected price > leader +15% | Spec default |
| Risk caps | per leader 1 SOL, per mint 0.5, 10 open, daily loss 0.5 SOL, 5 failed tx → pause buys, signal age ≤ 2 s | Spec default. Exits always win |
| Filters (§6 extras) | all OFF, alert mode | Spec: pure copy unless the user enables them |
| TP/SL, boosts, other §6 extras | not built, except the replay simulator (needed for Phase 6 acceptance) | To be asked at the end |
| Telegram | disabled until `allowed_user_id` is set; locked to that one user | Spec |
| Dashboard | `127.0.0.1:8787`, TOTP. Non-loopback, non-Tailscale binds are rejected | Spec |
| Digest | 21:00 America/New_York | US East |

## Engineering decisions
- **Exact decode from balances.** Meta decode is venue-agnostic: it uses the leader's token and SOL deltas, minus fee, tips and rent. Instruction tables only identify the venue and pool. Routed trades (Jupiter, terminals) are therefore decoded exactly. See `crates/venues/src/decode.rs`.
- **Raw (pre-execution) decode** is estimated. It returns nothing when ambiguous, so the copy waits for the executed tx.
- **No RPC in the hot path.** Pool, curve, fee-config, leader and wallet state are streamed into memory (account subscriptions). RPC is used only at startup, for reconciliation and for the blockhash backup.
- **Builder validation: NOT built yet.** The plan was to simulate every native builder at startup (`sigVerify:false`, `replaceRecentBlockhash`, real wallet as signer) and pause failing venues. What exists: unit tests of the builders against real mainnet account snapshots, plus the startup check that each program is executable. Simulate the first live buy manually (or keep `max_trade_sol` tiny) until this is added.
- **Version guard (alert only).** Startup reads each venue program's ProgramData deploy slot, stores the first value seen as a baseline, and raises a critical alert when it changes. It does **not** pause the venue automatically: `/pause` and review.

## Build-out decisions (2026-12-02/03)
| Decision | Why |
|---|---|
| **Mayhem-mode coins are ignored entirely**, and unverifiable pump coins are skipped | Operator decision. Mayhem trades don't follow the constant-product curve (see SOURCES) |
| Telegram via the raw Bot API (reqwest), not teloxide | Smaller dependency surface; the handful of methods we need. Endpoint details are `TODO_VERIFY` (docs unreachable from the build sandbox) |
| PWA is static HTML/CSS/JS with no npm dependencies | Nothing to audit or build; served by the API process |
| **Connectors page** (operator request): paste/test API keys, add/track/copy/remove wallets at runtime | Secrets in a 0600 file, masked in every response; private keys and seed phrases refused; wallet changes rewrite `leaders.toml` and apply without restart |
| Scout grades on *followability* (our PnL entering k slots late) rather than raw PnL | Raw PnL rewards wallets that can't be copied. Per-slot price penalty is an assumption (150 bps/leg/slot) to calibrate from your own shadow tracking error |
| Scout does not detect insiders, wash trading or funding graphs | Needs data the bot doesn't record; not in scope without asking |
| Daily digest uses the server's local time (`TZ`) | No time-zone database in the binary; `telegram.timezone` is informational |
| Docker is shadow-only; live runs under systemd | Encrypted systemd credentials keep the key off disk; containers can't use them |
| CI pins `actions/checkout@v4` and installs `cargo-audit` via cargo | Fewest third-party actions; pin to a commit SHA you verify |
