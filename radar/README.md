# Radar · Copy Trader

The fastest copy trader for the Solana wallets **you** choose. Add wallets on the Connectors page; Radar watches every
trade they make and copies it the moment it lands — in demo money first, real money when you switch it on.

```
cd radar && docker compose up --build        # → http://localhost:8000
```

On Render: the `memecoin-radar` service in the repo's `render.yaml` (Docker, Starter plan, 2 GB disk). Set
`RADAR_PASSWORD`; everything else is pasted on the Connectors page.

## How a copy happens

1. **Seen.** Two watchers race; the first to report a transaction wins (duplicates are dropped by signature):
   - **Chain** — one Solana websocket (your custom RPC → Helius → public node) with a `logsSubscribe` per wallet at
     `processed` commitment, the earliest moment a node knows the transaction exists. pump.fun trades are decoded straight
     from the program's `TradeEvent` in the logs (mint, side, SOL, tokens, curve reserves — no extra call). Swaps on any
     other DEX (PumpSwap, Raydium, Jupiter routes…) are read from the transaction: one `getTransaction`, then the wallet's
     token and SOL balance changes say exactly what it bought or sold.
   - **PumpPortal** — its account stream pushes the wallets' pump.fun / PumpSwap trades the instant PumpPortal sees them
     (needs an API key whose linked wallet holds ≥ 0.02 SOL; capped by `PUMPPORTAL_DAILY_SOL`, default 0.5/day).
2. **Judged.** The copy brains decide in microseconds: is this wallet benched? how late are we (price already past their
   fill)? how big did they go vs their usual size? → copy or skip, and how big.
3. **Sent.** Demo fills on the exact pump.fun bonding-curve / PumpSwap constant-product maths ~0.8 s later (like a real
   transaction landing). Real money goes out at once by one of two routes (Settings → Execution; Auto picks Lightning when
   a PumpPortal key is set):
   - **⚡ PumpPortal Lightning** — the fastest: one HTTPS call, PumpPortal signs and lands the trade from your
     PumpPortal-linked wallet (fund that wallet). The connection is kept warm so a copy never pays a TLS handshake.
   - **Radar trading wallet** — PumpPortal local transaction (Jupiter fallback), signed here with a cached key, sent
     through your RPC.
   Either way the exact fill is read back from the chain afterwards, and a copy always sells through the route that bought it.
4. **Followed.** Their sells are mirrored by **fraction** (they sell half their bag → you sell half yours). Live prices for
   the coins you hold come from the same websocket (`logsSubscribe` per coin), PumpPortal and Jupiter; stop loss,
   take-profit, trailing stop and max hold run on every tick.

The dashboard shows each wallet trade as it happens, what the copier did and why, and the internal speed
(seen → order, p50 / p90).

## The brains

Per wallet you follow, they learn from every closed copy (real results, after fees and our own delay):

- **Trust** — a shrunk average result sets the copy size multiplier (×0.3 … ×2). A wallet that keeps losing (≥ 8 copies,
  average < −2%, confidently below zero) is **benched**: no copies for 30 min+, then one small probe in four until its
  probes make money again.
- **Timing** — results by how far the price had already run past the wallet's fill when we got in; the chase limit shrinks
  to the last bucket that still makes money.
- **Exits** — every copy is replayed through five exit styles on its real price path and the wallet's real sells (mirror,
  mirror + −25% stop, mirror / +100% / −30%, mirror + trailing, take +50% / cut −20%). Each wallet is copied the way that
  earned the most once it has 8+ paths.
- **Conviction** — a wallet buying bigger than its usual size gets a bigger copy (√, capped ×0.6 … ×1.6).

## Connectors

| | |
|---|---|
| Wallets to copy | Addresses (one at a time or a pasted list), names, optional per-wallet size, pause / resume |
| PumpPortal | Fastest pump.fun / PumpSwap copy signals; price stream for held coins |
| Helius | Reliable websocket + RPC for the watcher (all DEXes) and for sending |
| Custom RPC | Your own node (QuickNode, Triton, …) — the biggest speed upgrade; takes priority |
| Telegram / ntfy / Discord | Phone alerts on every real copy, exit and error |
| Email | Password resets |

## Real money

Separate trading wallet created by Radar (never your main seed phrase; key encrypted with `RADAR_SECRET`), the site must be
locked (account or `RADAR_PASSWORD`), your password + a typed confirmation to switch on, a hard cap per copy
(`max_buy_sol_hard`), optional daily loss limit, Panic button. Withdraw / export / forget the wallet from Settings.

## Layout

```
backend/radar/
  watcher.py      chain websocket + PumpPortal stream → leader trades (and prices)
  copytrader.py   the engine: judge, size, send, mirror sells, exits, records
  copybrain.py    trust, bench/probe, chase limit, exit-playbook replays
  prices.py       live prices (trades, Jupiter backstop)
  curve.py        exact bonding-curve / PumpSwap fills and marks
  solwallet.py    trading wallet, fast send, settle from the chain
  api_copy.py     REST for the dashboard, brains, wallets, settings, trading wallet
web/src/app       / (copy dashboard) · /brains · /connectors · /settings · /health · auth pages
```

Tests: `cd backend && python -m pytest -q` (watcher decoding + any-DEX parsing, engine copy/mirror/exits/real-mode guards,
brains, API).
