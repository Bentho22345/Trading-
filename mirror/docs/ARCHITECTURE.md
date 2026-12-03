# ARCHITECTURE

## Process layout

```
                       ┌──────────────────── tokio runtime (4 workers) ─────────────────────┐
 LaserStream gRPC ───┐ │ feeds ──► Signal channel ─┐      senders (Helius Sender / RPC)  ◄──┐ │
 Helius WS / preconf ┤ │                           │      Jupiter /build (fallback)     ◄──┤ │
 preprocessed WS ────┘ │ account stream ─► State   │      API + PWA, Telegram, metrics     │ │
                       └───────────────────────────┼───────────────────────────────────────┼─┘
 shreds UDP/multicast ─► deshred thread ───────────┤                                       │
                                                   ▼                                       │
                                  ┌──────── engine thread (pinned core) ───────┐           │
                                  │ racer → decode → mayhem check → risk →     │── Io ─────┘
                                  │ size → plan → sign → track → book          │
                                  └───────────────┬────────────────────────────┘
                                                  │ try_send (never blocks)
                                                  ▼
                                      SQLite writer thread (WAL)
```

- **One engine thread owns all trading state**: the position book, risk
  state, source racer and in-flight tracker. No locks on the hot path. Its
  inputs come in on one crossbeam channel (`Input`): signals, async results,
  commands, config reloads and a 20 ms tick.
- **Every side effect goes through the `Io` trait** (`crates/mirror-core/src/engine.rs`):
  publish an event, write to the DB, send a transaction, ask Jupiter, watch
  accounts, add or remove a leader. The runtime implementation
  (`runtime.rs`) spawns each one onto tokio and answers back via `Input`.
  Tests and the replay simulator use recording implementations, so the exact
  production engine runs without a network.
- **No RPC in the hot path.** Curves, pools, fee config, leader balances and
  our own wallet are streamed into `State` (account subscriptions) before
  they're needed. RPC is used only at startup (program checks, version
  guard), for reconciliation every 30 s in live mode, and for the blockhash backup.
- **Non-hot-path services can't block trading.** The bus is a `broadcast`
  channel (slow consumers lag and drop), DB writes are `try_send` with a
  bounded queue, and Telegram/API/metrics run on the tokio runtime.

## A copy, step by step

1. **See.** The same leader transaction may arrive from several feeds
   (gRPC, WS, preconf, shreds). The **racer** admits the first arrival per
   `(signature, stage)` and records which source won for latency stats.
2. **Decode.** `decode_meta` works from the leader's balance changes (token and
   SOL deltas minus network fee, tips and rent). It's exact and
   venue-agnostic, so routed trades through Jupiter or trading terminals decode
   correctly. Instruction tables only identify the venue and pool. Raw
   (pre-execution) decode from shreds/preprocessed is an estimate and returns
   nothing when ambiguous.
3. **Seed state.** Pump's own `TradeEvent` in the tx gives post-trade curve
   reserves, so brand-new coins can be priced immediately (not for mayhem or
   cashback coins).
4. **Mayhem check (buys).** Copy only if the coin is verifiably *not* mayhem
   mode: from the TradeEvent, the streamed curve, or the PumpSwap pool.
   Otherwise skip (`MAYHEM_COIN` / `MAYHEM_UNVERIFIED`).
5. **Risk gate.** Kill switch, paused buys or leader, signal age
   (`max_signal_age_ms`), per-leader, per-mint and open-position caps, daily
   loss, failure streak. **Exits always pass.**
6. **Size.** `our SOL = leader fraction × bankroll × w_mult`, clamped to
   min/max trade and the fee-ratio cap. Sells: the same fraction of *our* lot
   as the leader sold of theirs. ≥98% or dust means sell 100%.
7. **Plan.** A native builder (pump curve v3, PumpSwap v2) quotes from streamed
   state and applies the chase guard (skip if our expected price is more than
   15% worse than the leader's). Other venues go to Jupiter `/build` (async,
   result comes back as `Input::Planned`). In shadow mode with no route, the
   fill is estimated at the leader's price and marked `routed`/`est`.
8. **Sign once, fan out.** Compute budget + tip + swap, signed once, sent to
   every configured sender in parallel (Helius Sender Max or SWQOS, chosen by
   fee budget, plus RPC).
9. **Confirm.** Our own transaction comes back on the gRPC stream and is
   decoded like any other. Unconfirmed sends are re-sent until the blockhash
   is about to expire, but **buys are never re-sent past the signal age limit**.
   Expiry after 150 slots.
10. **Book.** Lots are kept per (leader, mint), each with entry cost, fees and
    leader reference price. Fills publish `FillReport` + `LatencyRecord`;
    storage, Telegram, dashboard and Prometheus all consume the bus.

## Crates

| Crate | Role |
|---|---|
| `common` | Types, config (hot-reloadable sections), events, clock, verified program IDs |
| `venues` | Per-venue decoders, quotes, PDAs, native builders, pump TradeEvent |
| `state` | Streamed account state (curves, pools, fee config, wallets, ALTs) |
| `signal` | gRPC, WS (enhanced, preconf, preprocessed), shreds + deshredder, racer |
| `sizing`, `risk`, `positions` | Pure logic: sizing math, risk gate, lot book |
| `exec` | Planner (native/Jupiter), fees and tips, signer, senders, confirm tracker, shadow fills |
| `telemetry` | HDR histograms per stage, Prometheus endpoint, redacting log layer |
| `storage` | SQLite schema, append-only audit log, async writer |
| `scout` | Wallet grading from recorded trades |
| `mirror-core` | Engine, runtime Io, keystore, live gate, replay, version guard, CLI |
| `services/api` | Axum API, TOTP sessions, Connectors secret store |
| `services/telegram-bot` | Raw Bot API client, cards, commands |
| `services/web` | Static PWA (no build step, no npm dependencies) |

## Live gate

`gate::decide` returns Shadow unless **all** of these hold: `mode.run_mode =
"live"`, a hot key is loaded, a soak report is stored and passing, and a `GO
LIVE` confirmation was recorded after that report. The soak report needs ≥72
hours of shadow data, detect→sign p99 ≤ 10 ms, no reconciliation drift, no
orphans, and no manual kills/panic-sells. Switching to live at runtime (`/mode
live GO LIVE` or the dashboard) runs the same check.

## Secrets

- **Trading key:** systemd encrypted credential, loaded into `HotKey`
  (`Arc<Keypair>`); `Debug` prints only the public key. Never serialized.
- **API keys:** environment variables first, then the Connectors store
  (`secrets/connectors.json`, mode 0600, atomic writes). The UI and API only
  ever show `••••last4`.
- **Key-material guards:** the Connectors store and wallet form reject
  anything that looks like a private key or seed phrase; logs go through a
  redacting layer; a test runs the real binary and greps all output for the
  test key in every encoding; the pre-commit hook blocks keypairs in commits.
