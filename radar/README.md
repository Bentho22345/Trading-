# Radar · Copy Trader

The fastest copy trader for the Solana wallets **you** choose. Add wallets on the Connectors page; Radar watches every
trade they make and copies it **exactly** the moment it lands — every buy, every add-on, every sell — in demo money first,
real money when you switch it on.

```
cd radar && docker compose up --build        # → http://localhost:8000
```

On Render: the `memecoin-radar` service in the repo's `render.yaml` (Docker, Starter plan, 2 GB disk). Set
`RADAR_PASSWORD`; everything else is pasted on the Connectors page.

## How a copy happens

1. **Seen.** Three watchers race; the first to report a transaction wins (duplicates are dropped by signature), and a
   report never waits behind the previous copy:
   - **Chain** — one Solana websocket (your custom RPC → Helius → public node) with a `logsSubscribe` per wallet at
     `processed` commitment, the earliest moment a node knows the transaction exists. pump.fun trades are decoded straight
     from the program's `TradeEvent` in the logs (no extra call). Swaps on any other DEX are read from the transaction
     (`getTransaction` polled every ~0.1–0.3 s until it's there): the wallet's token and SOL balance changes say exactly
     what it bought or sold. A `slotSubscribe` measures how far behind the chain notifications arrive (shown on the dashboard).
   - **Helius transaction stream** — with a Helius key on a plan that has it, `transactionSubscribe` pushes the full
     transaction for every wallet at `processed`: any DEX, no lookup.
   - **PumpPortal** — its account stream pushes the wallets' pump.fun / PumpSwap trades the instant PumpPortal sees them
     (needs an API key whose linked wallet holds ≥ 0.02 SOL; capped by `PUMPPORTAL_DAILY_SOL`, default 0.5/day).
2. **Sized — the same share of your money.** They spend 10% of their SOL → you spend 10% of the money you gave Radar
   (Settings → *Money you give Radar*; 0 = your whole demo / trading balance), out of what's left of it. Their SOL balance is
   read from the chain (all wallets in one call every 10 s, corrected by every trade they make). No trust score, no
   benching, no minimum, no chase limit — every trade is copied unless you add a filter. Per-copy caps still apply (and the
   real-money hard cap).
3. **Sent.** Demo fills on the real liquidity — the exact pump.fun bonding-curve / PumpSwap constant-product maths with the
   live reserves, or for other DEXes the wallet's own fill price plus fees and impact — ~0.5 s later, like a real
   transaction landing. Never a ◎0 trade. Real money goes out at once by one of two routes (Settings → Execution; Auto picks
   Lightning when a PumpPortal key is set):
   - **⚡ PumpPortal Lightning** — the fastest: one HTTPS call, PumpPortal signs and lands the trade from your
     PumpPortal-linked wallet (fund that wallet). The connection is kept warm so a copy never pays a TLS handshake.
   - **Radar trading wallet** — PumpPortal local transaction (Jupiter fallback), signed here with a cached key, sent
     through your RPC.
   Either way the exact fill is read back from the chain afterwards, and a copy always sells through the route that bought it.
4. **Their sells, mirrored at once by their exact fraction** — they sell 1% of their bag, you sell 1% of yours, every time;
   ten tiny sells are ten tiny sells. Their bag is read from the chain after each of their buys (it may include coins they
   bought before you followed them), and anything that *looks* like "all of it" is checked against their real balance before
   your whole copy is sold. A sell that arrives
   while your buy is still being sent or landing is **queued** and goes out the moment the buy lands — never dropped. A sell
   every stream missed is caught by the **balance check**: every 3 s the wallet's real token balance for each coin you hold
   is compared with what we saw; a gap on two checks in a row is sold, and the late report of that same sell can't sell twice.
   Stop loss / take-profit / trailing / max hold exist but are **off** by default — an exact copy exits when they do.

The dashboard shows each wallet trade as it happens, what the copier did and why, and the internal speed
(seen → order, p50 / p90).

## The brains (scoreboard)

They never change what gets copied. Per wallet: what copying it has really earned (after fees and our delay), win rate,
results by how late we got in, and what other exits *would* have earned on the same trades (mirror, mirror + stop,
take-profit ladder, trailing) — so you can see which wallets are worth following.

## Where the money went (Brains page)

Every closed copy is compared with the wallet's own prices on the same trade, for your size: **what they made**, minus
what you **paid more on the way in** (coming in after them and the other copiers), minus what you **got less on the way out**
(selling into their sell), minus **fees** = your result. Next to it: their own round trips — how many, how often they win,
how long they usually hold (⚡ = mostly flips under 30 s), their usual result. `GET /api/copy/analysis` has the numbers.

## Opt-in filters (Settings — all off by default)

- **Skip fast flippers** — wallets whose usual hold is shorter than N seconds (from 5+ of their round trips): you can't win a
  5-second flip from behind.
- **Skip crowded buys** — more than N other transactions hit the coin in their slot or the next (other copiers/bots got there first).
- **Early exit** — take profit at X% of the wallet's usual gain, so you're out before their sell hits the price.
- Price-gap limit, minimum buy, stop / take-profit / trailing / max hold.

## Going faster

- **Your own RPC** (Connectors → Custom RPC: Helius paid, QuickNode, Triton…) — the biggest win. The public node lags and
  drops notifications; a paid node sees the wallet's trade hundreds of ms sooner. Watch "ms behind" on the dashboard.
- **Helius key on a plan with Enhanced WebSockets** — turns on the full-transaction stream (any DEX, no lookup).
- **PumpPortal key with ≥ 0.02 SOL in its linked wallet** — the fastest pump.fun signal, and Lightning execution.
- **A Geyser-backed transaction websocket** (Triton, QuickNode, Shyft… — any URL that speaks `transactionSubscribe`):
  Connectors → Custom RPC → *Transaction-stream WSS*. Same stream as Helius's, from your provider.
- **Jito** (Settings → Execution): the trading-wallet route sends every swap to your RPC *and* to Jito as a bundle
  `[swap, tip]` at once — whichever lands first; the tip is only paid when the bundle is what lands. On Lightning it sends
  through Jito only.
- **Lightning route** for real money, a priority fee ≥ 0.001, slippage wide enough that copies don't fail (25%+).
- **Host near the validators.** Settings shows the round trip to your RPC; over ~60 ms, run the service in Frankfurt,
  Amsterdam or New York (on Render the region is fixed at creation: create the service again with region Frankfurt, copy
  your Connectors keys over, then delete the old one), or pick an RPC endpoint in your server's region.
- **Backup RPC** (Connectors → Backup RPC): every transaction lookup and every real send races all your RPCs; the first
  answer wins, so one slow or dropped node never costs a copy.
- **Fast senders** (Connectors → Fast senders: Helius Sender `https://sender.helius-rpc.com/fast` needs no key, tip ≥ 0.001;
  Nozomi / NextBlock with their key). Radar puts the tip *inside* the swap transaction and sprays it to every sender, your
  RPCs and Jito at once.
- **Jito region** (Connectors → Jito block engine): the block engine nearest your server, plus an auth key if you have one.
- **Backup poller**: every wallet's latest signatures are re-checked every 2 s (15 s on the public node) and right after a
  websocket reconnect, so a trade the websocket dropped is still copied (source "chain-poll").
- **Health → "Wallet transactions that weren't trades"** lists every transaction of a copied wallet that wasn't copied,
  with the reason (transfer, failed, stablecoin swap, not found on the RPC…) and a Solscan link.
- The **Speed checklist** on Settings shows which of these are on.

## Connectors

| | |
|---|---|
| Wallets to copy | Addresses (one at a time or a pasted list), names, optional fixed per-wallet size (empty = match their share), pause / resume |
| PumpPortal | Fastest pump.fun / PumpSwap copy signals; price stream for held coins |
| Helius | Reliable websocket + RPC for the watcher (all DEXes) and for sending |
| Custom RPC | Your own node (QuickNode, Triton, …) — the biggest speed upgrade; takes priority |
| Backup RPC | A second node; lookups and sends race on all of them |
| Fast senders | Helius Sender / Nozomi / NextBlock — tip inside the swap, sprayed to all at once |
| Jito block engine | Region and optional auth key for Jito sends |
| Telegram / ntfy / Discord | Phone alerts on every real copy, exit and error |
| Email | Password resets |

## Real money

Separate trading wallet created by Radar (never your main seed phrase; key encrypted with `RADAR_SECRET`), the site must be
locked (account or `RADAR_PASSWORD`), your password + a typed confirmation to switch on, a hard cap per copy
(`max_buy_sol_hard`), optional daily loss limit, Panic button. Withdraw / export / forget the wallet from Settings.

## Layout

```
backend/radar/
  watcher.py      chain websocket, Helius transaction stream, PumpPortal stream → leader trades (and prices)
  copytrader.py   the engine: size by share, send, mirror sells (queue + balance check), optional exits, records
  copybrain.py    per-wallet scoreboard and exit what-ifs (never decides)
  prices.py       live prices (trades, Jupiter backstop)
  curve.py        exact bonding-curve / PumpSwap fills and marks
  solwallet.py    trading wallet, fast send, settle from the chain
  api_copy.py     REST for the dashboard, brains, wallets, settings, trading wallet
web/src/app       / (copy dashboard) · /brains · /connectors · /settings · /health · auth pages
```

Tests: `cd backend && python -m pytest -q` (watcher decoding + any-DEX parsing, proportional sizing, mirrored / queued /
balance-check sells, demo liquidity, real-mode guards, scoreboard, API).
