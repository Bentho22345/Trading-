"""The wallet watcher: sees every trade the wallets you copy make, as fast as the chain allows.

Two independent paths race; the first to report a transaction wins (duplicates are dropped by signature):

  chain       one Solana websocket (your custom RPC, else Helius, else the public node) with a `logsSubscribe` per wallet
              at "processed" commitment — the earliest moment a node knows about the transaction. pump.fun trades are decoded
              straight from the program's TradeEvent in the logs (mint, side, SOL, tokens, curve reserves: no extra call).
              Anything else the wallet swaps (PumpSwap, Raydium, Jupiter …) is read from the transaction itself: one
              getTransaction, then the wallet's token and SOL balance changes say what it bought or sold and for how much.
  pumpportal  PumpPortal's account stream (needs an API key whose linked wallet holds ≥ 0.02 SOL) — pushes the wallets'
              pump.fun / PumpSwap trades the instant PumpPortal sees them.

The same websocket also follows the coins you hold (`logsSubscribe` per mint) so exits run on live prices.
"""
from __future__ import annotations

import asyncio
import base64
import json
import logging
import os
import random
import time
from collections import OrderedDict, deque
from typing import Any, Awaitable, Callable

import httpx

from .adapters.chaintrades import TRADE_DISC, decode_trade
from .health import Health, register

log = logging.getLogger("radar.watcher")
ws_health = register(Health("chainws", "stream", "Wallet watcher websocket (logsSubscribe per wallet and per held coin)"))
ws_health.stale_after = 300
WSOL = "So11111111111111111111111111111111111111112"
STABLES = {"EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCECDmNHf8"}   # USDC, USDT
Emit = Callable[[dict[str, Any]], Awaitable[None]]


class Endpoints:
    """Where to watch and where to send: your custom RPC first, then Helius, then env overrides, then the public node."""

    def __init__(self) -> None:
        self.helius_key: str | None = None
        self.custom_http: str | None = None
        self.custom_ws: str | None = None
        self.custom_tx_ws: str | None = None                # a Geyser-backed websocket with transactionSubscribe (Triton, QuickNode…)
        self.backup_http: str | None = None                 # a second RPC (Connectors → Backup RPC): lookups and sends race on it

    @property
    def ws(self) -> str:
        if self.custom_ws:
            return self.custom_ws
        if self.helius_key:
            return f"wss://mainnet.helius-rpc.com/?api-key={self.helius_key}"
        return os.environ.get("SOLANA_WS_URL") or "wss://api.mainnet-beta.solana.com"

    @property
    def http(self) -> str:
        if self.custom_http:
            return self.custom_http
        if self.helius_key:
            return os.environ.get("HELIUS_RPC_URL") or f"https://mainnet.helius-rpc.com/?api-key={self.helius_key}"
        return os.environ.get("SOLANA_RPC_URL") or "https://api.mainnet-beta.solana.com"

    @property
    def lookup_urls(self) -> list[str]:
        """Every RPC worth asking for a transaction: lookups race on all of them and the first answer wins."""
        urls = [self.custom_http, self.backup_http,
                (os.environ.get("HELIUS_RPC_URL") or f"https://mainnet.helius-rpc.com/?api-key={self.helius_key}") if self.helius_key else None]
        out = [u for i, u in enumerate(urls) if u and u not in urls[:i]]
        return out or [self.http]

    @property
    def public(self) -> bool:
        """On the free public node (no custom RPC, no Helius, no env override): it rate-limits hard, so go easy on it."""
        return not (self.custom_http or self.helius_key or os.environ.get("SOLANA_RPC_URL"))

    @staticmethod
    def safe(url: str) -> str:
        return url.split("?")[0]


class Seen:
    """A bounded set of recently seen signatures (the two paths report the same trade; the first one wins)."""

    def __init__(self, n: int = 20000) -> None:
        self.d: OrderedDict[str, float] = OrderedDict()
        self.n = n

    def add(self, key: str) -> bool:
        if key in self.d:
            return False
        self.d[key] = time.time()
        if len(self.d) > self.n:
            self.d.popitem(last=False)
        return True


def trades_from_logs(logs: list[str]) -> list[dict[str, Any]]:
    """Every pump.fun TradeEvent in a transaction's logs."""
    out = []
    for line in logs or ():
        if not line.startswith("Program data: "):
            continue
        try:
            data = base64.b64decode(line[14:])
        except ValueError:
            continue
        if data[:8] == TRADE_DISC:
            t = decode_trade(data)
            if t:
                out.append(t)
    return out


def parse_tx(tx: dict[str, Any] | None, wallet: str) -> dict[str, Any] | None:
    """What `wallet` bought or sold in this transaction, from its balance changes (works for any DEX or router).
    Returns None for anything that isn't a SOL <-> token swap by that wallet."""
    return parse_tx_why(tx, wallet)[0]


def parse_tx_why(tx: dict[str, Any] | None, wallet: str) -> tuple[dict[str, Any] | None, str]:
    """parse_tx, plus why a transaction didn't count as a trade (shown on the Health page)."""
    if not tx or not tx.get("meta"):
        return None, "transaction not readable"
    if tx["meta"].get("err") is not None:
        return None, "failed on chain"
    meta, msg = tx["meta"], (tx.get("transaction") or {}).get("message") or {}
    keys = [k["pubkey"] if isinstance(k, dict) else k for k in msg.get("accountKeys") or []]
    la = meta.get("loadedAddresses") or {}
    keys += list(la.get("writable") or []) + list(la.get("readonly") or [])
    if wallet not in keys:
        return None, "wallet not in this transaction"
    i = keys.index(wallet)
    pre, post = meta.get("preBalances") or [], meta.get("postBalances") or []
    sol = ((post[i] - pre[i]) / 1e9) if i < len(pre) and i < len(post) else 0.0
    sol_before = pre[i] / 1e9 if i < len(pre) else None
    if i == 0:
        sol += (meta.get("fee") or 0) / 1e9                       # the network fee isn't part of the trade
    deltas: dict[str, float] = {}
    held: dict[str, list[float]] = {}                               # mint -> [before, after] for this wallet
    for side, sign in (("preTokenBalances", -1), ("postTokenBalances", 1)):
        for b in meta.get(side) or []:
            if b.get("owner") != wallet:
                continue
            amt = float(((b.get("uiTokenAmount") or {}).get("uiAmountString") or (b.get("uiTokenAmount") or {}).get("uiAmount") or 0))
            deltas[b["mint"]] = deltas.get(b["mint"], 0.0) + sign * amt
            held.setdefault(b["mint"], [0.0, 0.0])[0 if sign < 0 else 1] += amt
    sol += deltas.pop(WSOL, 0.0)                                    # wrapped SOL counts as SOL
    if any(abs(deltas.get(s, 0.0)) > 1e-9 for s in STABLES):
        return None, "stablecoin swap (USDC/USDT)"                  # a stablecoin leg: not a memecoin copy signal
    cands = [(m, d) for m, d in deltas.items() if abs(d) > 1e-12]
    if not cands:
        return None, (f"only SOL moved ({sol:+.4f}) — a transfer, fee or tip, no token" if abs(sol) > 1e-6 else "no SOL or token change for this wallet")
    mint, d = max(cands, key=lambda kv: abs(kv[1]))
    if d > 0 and sol < -1e-6:
        side, sol_amt = "buy", -sol
    elif d < 0 and sol > 1e-6:
        side, sol_amt = "sell", sol
    else:
        return None, (f"token {'in' if d > 0 else 'out'} with SOL {sol:+.6f} — a transfer/airdrop, not a swap" if abs(sol) <= 1e-6 else
                      f"token and SOL moved the same way ({d:+.2f} tok, {sol:+.4f} SOL)")
    before, after = held.get(mint, [None, None])
    return {"mint": mint, "side": side, "sol": sol_amt, "tokens": abs(d), "price_sol": sol_amt / abs(d) if d else None,
            "block_time": tx.get("blockTime"), "wallet_sol_before": sol_before, "tokens_before": before, "tokens_after": after}, "ok"


class ChainWatcher:
    """One websocket, one logsSubscribe per copied wallet and per held coin. Reconnects (and resubscribes) on its own."""

    def __init__(self, ep: Endpoints, on_trade: Emit, on_price: Callable[[dict[str, Any]], Awaitable[None]]) -> None:
        self.ep, self.on_trade, self.on_price = ep, on_trade, on_price
        self.want_wallets: set[str] = set()
        self.want_mints: set[str] = set()
        self.subs: dict[int, tuple[str, str]] = {}          # subscription id -> ("wallet"|"mint", address)
        self.by_addr: dict[tuple[str, str], int] = {}
        self.pending: dict[int, tuple[str, str]] = {}       # request id -> what it subscribes
        self.ws: Any = None
        self.rid = 100
        self._stop = False
        self.http = httpx.AsyncClient(timeout=10)
        self.stats = {"notifications": 0, "trades": 0, "tx_lookups": 0, "tx_misses": 0, "reconnects": 0, "rate_limited": 0,
                      "not_trades": 0, "from_poll": 0}
        self.misses: deque[dict[str, Any]] = deque(maxlen=40)   # transactions that didn't count as trades, and why
        self.why: dict[str, int] = {}
        self.handled = Seen(20000)                          # signatures already decoded or looked up (poller skips them)
        self.last_sig: dict[str, str] = {}                  # newest signature the poller has seen per wallet
        self.lookup_ms: deque[float] = deque(maxlen=200)    # notification → trade read from the transaction
        self._poll_now = asyncio.Event()
        self.limited_at = 0.0                               # last time the RPC said 429 (everything optional backs off)
        self.slot = 0                                       # the newest slot the node has told us about (slotSubscribe)
        self.lag_ms: list[float] = []                       # how far behind the chain each wallet notification arrived
        self.url_now = ""

    async def _send(self, obj: dict[str, Any]) -> None:
        if self.ws is not None:
            await self.ws.send(json.dumps(obj))

    async def _sub(self, kind: str, addr: str) -> None:
        self.rid += 1
        self.pending[self.rid] = (kind, addr)
        await self._send({"jsonrpc": "2.0", "id": self.rid, "method": "logsSubscribe",
                          "params": [{"mentions": [addr]}, {"commitment": "processed"}]})

    async def _unsub(self, kind: str, addr: str) -> None:
        sid = self.by_addr.pop((kind, addr), None)
        if sid is None:
            return
        self.subs.pop(sid, None)
        self.rid += 1
        await self._send({"jsonrpc": "2.0", "id": self.rid, "method": "logsUnsubscribe", "params": [sid]})

    async def sync(self, wallets: set[str], mints: set[str]) -> None:
        """Bring the live subscriptions in line with what should be watched (called whenever the lists change)."""
        self.want_wallets, self.want_mints = set(wallets), set(mints)
        if self.ws is None:
            return
        have = {(k, a) for (k, a) in self.by_addr} | set(self.pending.values())
        want = {("wallet", w) for w in wallets} | {("mint", m) for m in mints}
        for kind, addr in want - have:
            await self._sub(kind, addr)
        for kind, addr in {(k, a) for (k, a) in self.by_addr} - want:
            await self._unsub(kind, addr)

    def stop(self) -> None:
        self._stop = True

    async def run(self) -> None:
        import websockets
        backoff = 1.0
        while not self._stop:
            self.subs.clear()
            self.by_addr.clear()
            self.pending.clear()
            self.url_now = self.ep.ws
            try:
                async with websockets.connect(self.url_now, ping_interval=20, ping_timeout=20, open_timeout=15, max_size=2**23) as ws:
                    self.ws = ws
                    ws_health.connected = True
                    ws_health.ok()
                    backoff = 1.0
                    await self._send({"jsonrpc": "2.0", "id": 1, "method": "slotSubscribe"})
                    self._poll_now.set()                        # catch up on anything traded while we were disconnected
                    await self.sync(self.want_wallets, self.want_mints)
                    async for raw in ws:
                        ws_health.messages += 1
                        ws_health.last_ok = time.time()
                        try:
                            await self.on_message(json.loads(raw))
                        except Exception:  # noqa: BLE001 - one bad message must not kill the watcher
                            log.exception("watcher: handler error")
                        if self.ep.ws != self.url_now:          # endpoint changed (key added): reconnect on it
                            break
            except asyncio.CancelledError:
                raise
            except Exception as e:  # noqa: BLE001
                ws_health.fail(f"{type(e).__name__}: {e}".replace(self.url_now, self.ep.safe(self.url_now)))
            finally:
                self.ws = None
                ws_health.connected = False
            if self._stop:
                break
            self.stats["reconnects"] += 1
            await asyncio.sleep(backoff + random.random() * 0.5)
            backoff = min(backoff * 2, 20)

    async def on_message(self, msg: dict[str, Any]) -> None:
        if "id" in msg and msg["id"] in self.pending:
            kind, addr = self.pending.pop(msg["id"])
            if isinstance(msg.get("result"), int):
                self.subs[msg["result"]] = (kind, addr)
                self.by_addr[(kind, addr)] = msg["result"]
            else:                                            # refused (rate limit, bad address): retried on the next sync
                log.warning("watcher: subscribe %s %s refused: %s", kind, addr[:8], str(msg.get("error"))[:120])
            return
        if msg.get("method") == "slotNotification":
            self.slot = max(self.slot, int(((msg.get("params") or {}).get("result") or {}).get("slot") or 0))
            return
        if msg.get("method") != "logsNotification":
            return
        params = msg.get("params") or {}
        what = self.subs.get(params.get("subscription"))
        v = (params.get("result") or {}).get("value") or {}
        if not what or v.get("err") is not None:
            return
        self.stats["notifications"] += 1
        kind, addr = what
        sig = v.get("signature")
        slot = ((params.get("result") or {}).get("context") or {}).get("slot")
        if kind == "wallet" and slot and self.slot:
            self.lag_ms = (self.lag_ms + [max(0.0, (self.slot - slot) * 400.0)])[-200:]
        if kind == "wallet" and sig and not self.handled.add(sig):
            return                                          # the poller already looked this one up
        events = trades_from_logs(v.get("logs") or [])
        now = time.time()
        for t in events:                                    # every pump.fun trade in it is also a fresh price for that coin
            await self.on_price({"mint": t["mint"], "mcap_sol": t["marketCapSol"], "vsol": t["vSolInBondingCurve"], "src": "chain", "ts": now})
        if kind != "wallet":
            return
        mine = [t for t in events if t["traderPublicKey"] == addr]
        for k, t in enumerate(mine):
            self.stats["trades"] += 1
            await self.on_trade({"wallet": addr, "sig": sig if not k else f"{sig}:{k}", "mint": t["mint"], "side": t["txType"],
                                 "sol": t["solAmount"], "tokens": t["tokenAmount"], "mcap_sol": t["marketCapSol"],
                                 "vsol": t["vSolInBondingCurve"], "price_sol": (t["marketCapSol"] or 0) / 1e9 or None,
                                 "source": "chain", "detected": now, "pool": "pump", "slot": slot})
        if not mine and sig:
            asyncio.get_running_loop().create_task(self._lookup(addr, sig, now, slot))

    async def _get_tx(self, sig: str) -> dict[str, Any] | None:
        """getTransaction on every RPC at once; the first one that has it wins."""
        async def one(url: str) -> dict[str, Any] | None:
            r = await self.http.post(url, json={"jsonrpc": "2.0", "id": 1, "method": "getTransaction",
                                                "params": [sig, {"encoding": "jsonParsed", "commitment": "confirmed",
                                                                 "maxSupportedTransactionVersion": 0}]}, timeout=4)
            if r.status_code == 429 or '"code":429' in r.text[:300].replace(" ", ""):
                self.stats["rate_limited"] += 1
                self.limited_at = time.time()
                return None
            return r.json().get("result")
        tasks = [asyncio.ensure_future(one(u)) for u in self.ep.lookup_urls]
        try:
            for fut in asyncio.as_completed(tasks):
                try:
                    tx = await fut
                except (httpx.HTTPError, ValueError):
                    continue
                if tx:
                    return tx
            return None
        finally:
            for t in tasks:
                t.cancel()

    async def _lookup(self, wallet: str, sig: str, t0: float, slot: int | None = None, source: str = "chain-tx") -> None:
        """Not a pump.fun curve trade: read the transaction to see what the wallet swapped (any DEX)."""
        self.stats["tx_lookups"] += 1
        tx = None
        fast = (0.05, 0.1, 0.1, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.75, 1.0, 1.5, 2.0)   # paid node: fetchable within ~0.5 s
        gentle = (0.4, 0.6, 0.8, 1.2, 1.8, 2.5, 4.0)                                  # public node: fewer calls
        for delay in ((0.0,) if source == "chain-poll" else ()) + (gentle if self.ep.public else fast):
            await asyncio.sleep(delay)
            if time.time() - self.limited_at < 1.0:
                await asyncio.sleep(1.0)
            tx = await self._get_tx(sig)
            if tx:
                break
        p, why = parse_tx_why(tx, wallet)
        if not p:
            if tx is None:
                self.stats["tx_misses"] += 1
                why = "not found on the RPC in time (dropped or very slow node)"
            else:
                self.stats["not_trades"] += 1
            key = why.split(" (")[0].split(" —")[0]
            self.why[key] = self.why.get(key, 0) + 1
            self.misses.appendleft({"ts": time.time(), "wallet": wallet, "sig": sig, "why": why, "source": source})
            return
        self.stats["trades"] += 1
        if source == "chain-poll":
            self.stats["from_poll"] += 1
        self.lookup_ms.append((time.time() - t0) * 1000)
        await self.on_trade({"wallet": wallet, "sig": sig, "mint": p["mint"], "side": p["side"], "sol": p["sol"], "tokens": p["tokens"],
                             "price_sol": p["price_sol"], "mcap_sol": (p["price_sol"] or 0) * 1e9 or None, "vsol": None,
                             "source": source, "detected": t0, "pool": "dex", "wallet_sol_before": p["wallet_sol_before"],
                             "tokens_before": p["tokens_before"], "tokens_after": p["tokens_after"], "slot": slot or tx.get("slot")})

    async def poll_loop(self) -> None:
        """Backup for the websocket: every wallet's latest signatures are fetched on a timer (and right after a reconnect);
        any transaction the websocket never delivered is looked up like a notification. Nothing a wallet does is lost."""
        i = 0
        while not self._stop:
            try:
                await asyncio.wait_for(self._poll_now.wait(), 15.0 if self.ep.public else 2.0)
            except asyncio.TimeoutError:
                pass
            self._poll_now.clear()
            ws = sorted(self.want_wallets)
            if not ws or time.time() - self.limited_at < 30:
                continue
            batch = ws if len(ws) <= 10 else [ws[(i + k) % len(ws)] for k in range(10)]
            i += len(batch)
            await asyncio.gather(*(self._poll_wallet(w) for w in batch), return_exceptions=True)

    async def _poll_wallet(self, wallet: str) -> None:
        params: dict[str, Any] = {"limit": 25, "commitment": "confirmed"}
        if self.last_sig.get(wallet):
            params["until"] = self.last_sig[wallet]
        r = await self.http.post(self.ep.lookup_urls[0], json={"jsonrpc": "2.0", "id": 1, "method": "getSignaturesForAddress",
                                                               "params": [wallet, params]}, timeout=5)
        if r.status_code == 429:
            self.stats["rate_limited"] += 1
            self.limited_at = time.time()
            return
        rows = r.json().get("result") or []
        if not rows:
            return
        first = wallet not in self.last_sig
        self.last_sig[wallet] = rows[0]["signature"]
        if first:                                            # the first look just sets the starting point
            for x in rows:
                self.handled.add(x["signature"])
            return
        now = time.time()
        for x in reversed(rows):                             # oldest first, so buys come before their sells
            if x.get("err") is None and self.handled.add(x["signature"]):
                asyncio.get_running_loop().create_task(self._lookup(wallet, x["signature"], now, x.get("slot"), "chain-poll"))

    def snapshot(self) -> dict[str, Any]:
        return {"connected": self.ws is not None, "endpoint": self.ep.safe(self.url_now or self.ep.ws),
                "wallets_watched": sum(1 for k, _ in self.by_addr if k == "wallet"),
                "coins_watched": sum(1 for k, _ in self.by_addr if k == "mint"), **self.stats,
                "lag_ms_p50": round(sorted(self.lag_ms)[len(self.lag_ms) // 2]) if self.lag_ms else None,
                "lookup_ms_p50": round(sorted(self.lookup_ms)[len(self.lookup_ms) // 2]) if self.lookup_ms else None,
                "lookup_rpcs": len(self.ep.lookup_urls), "why": dict(sorted(self.why.items(), key=lambda kv: -kv[1])),
                "misses": list(self.misses)[:20],
                "last_error": ws_health.last_error_msg if ws_health.last_error and ws_health.last_error > (ws_health.last_ok or 0) else None}


class PumpWatch:
    """PumpPortal's account + token streams (only with an API key): the wallets' pump.fun / PumpSwap trades, and live trades
    of the coins you hold. Migrations mark coins as graduated."""

    def __init__(self, on_trade: Emit, on_price: Callable[[dict[str, Any]], Awaitable[None]],
                 on_migrate: Callable[[str], Awaitable[None]]) -> None:
        from .adapters.pumpportal import PumpPortal
        self.on_trade_cb, self.on_price, self.on_migrate_cb = on_trade, on_price, on_migrate
        self.wallets: set[str] = set()
        outer = self

        class _PP(PumpPortal):
            async def on_open(self) -> None:              # no launch firehose: only what the copy trader needs
                await self.send({"method": "subscribeMigration"})
                if self.over_budget:
                    self.saving = True
                    return
                if self.token_subs:
                    await self.send({"method": "subscribeTokenTrade", "keys": sorted(self.token_subs)})
                await self._chunked("subscribeAccountTrade", self.account_subs)

        async def _create(m: dict[str, Any]) -> None:
            return None

        async def _trade(m: dict[str, Any]) -> None:
            await outer._on_trade(m)

        async def _migrate(m: dict[str, Any]) -> None:
            if m.get("mint"):
                await outer.on_migrate_cb(m["mint"])
        self.pp = _PP(_create, _trade, _migrate)
        self.task: asyncio.Task | None = None

    @property
    def enabled(self) -> bool:
        return self.pp.has_key

    def set_key(self, key: str | None) -> None:
        self.pp.set_key(key)
        if self.pp.has_key and (self.task is None or self.task.done()):
            self.pp._stop = False
            self.task = asyncio.get_running_loop().create_task(self.pp.run())
        elif not self.pp.has_key and self.task is not None:
            self.pp.stop()

    async def sync(self, wallets: set[str], mints: set[str]) -> None:
        self.wallets = set(wallets)
        await self.pp.set_account_trades(set(wallets))
        await self.pp.set_token_trades(sorted(mints))

    async def _on_trade(self, m: dict[str, Any]) -> None:
        now = time.time()
        mint = m.get("mint")
        if mint and m.get("marketCapSol"):
            await self.on_price({"mint": mint, "mcap_sol": m.get("marketCapSol"), "vsol": m.get("vSolInBondingCurve"),
                                 "src": "pumpportal", "ts": now, "pool": m.get("pool")})
        w = m.get("traderPublicKey")
        if w in self.wallets and m.get("txType") in ("buy", "sell"):
            mc = m.get("marketCapSol")
            after = m.get("newTokenBalance")
            tok = float(m.get("tokenAmount") or 0)
            before = None if after is None else float(after) + (tok if m["txType"] == "sell" else -tok)
            await self.on_trade_cb({"wallet": w, "sig": m.get("signature"), "mint": mint, "side": m["txType"], "sol": m.get("solAmount"),
                                    "tokens": m.get("tokenAmount"), "mcap_sol": mc, "vsol": m.get("vSolInBondingCurve"),
                                    "price_sol": (mc / 1e9) if mc else None, "source": "pumpportal", "detected": now,
                                    "pool": m.get("pool") or "pump", "tokens_before": before, "tokens_after": after})

    def snapshot(self) -> dict[str, Any]:
        pp = self.pp
        return {"enabled": pp.has_key, "connected": pp.ws is not None, "trades_90s": pp.trade_rate(90),
                "est_cost_sol_today": pp.est_cost_sol_today(), "budget_sol": pp.budget_sol, "paused_for_budget": pp.saving,
                "says": pp.notices[:3]}


class HeliusTxWatcher:
    """Helius's enhanced websocket (transactionSubscribe): the full transaction — accounts and balance changes — for every
    transaction touching the wallets, at "processed", with no extra lookup. Plans without it refuse the subscription; then
    it backs off for an hour and the logs watcher carries on alone."""

    def __init__(self, ep: Endpoints, on_trade: Emit) -> None:
        self.ep, self.on_trade = ep, on_trade
        self.wallets: set[str] = set()
        self.ws: Any = None
        self.available: bool | None = None                 # None = not tried yet
        self.stats = {"notifications": 0, "trades": 0}
        self._stop = False
        self._resub = asyncio.Event()

    @property
    def url(self) -> str | None:
        if os.environ.get("HELIUS_ENHANCED_WS"):
            return os.environ["HELIUS_ENHANCED_WS"]
        if self.ep.custom_tx_ws:
            return self.ep.custom_tx_ws
        return f"wss://atlas-mainnet.helius-rpc.com/?api-key={self.ep.helius_key}" if self.ep.helius_key else None

    async def sync(self, wallets: set[str]) -> None:
        if set(wallets) != self.wallets:
            self.wallets = set(wallets)
            self._resub.set()

    async def _subscribe(self) -> None:
        if self.ws is not None and self.wallets:
            await self.ws.send(json.dumps({"jsonrpc": "2.0", "id": 7, "method": "transactionSubscribe", "params": [
                {"accountInclude": sorted(self.wallets), "failed": False, "vote": False},
                {"commitment": "processed", "encoding": "jsonParsed", "transactionDetails": "full", "showRewards": False,
                 "maxSupportedTransactionVersion": 0}]}))

    async def run(self) -> None:
        import websockets
        while not self._stop:
            url = self.url
            if not url or not self.wallets:
                await asyncio.sleep(5)
                continue
            try:
                async with websockets.connect(url, ping_interval=20, ping_timeout=20, open_timeout=15, max_size=2**24) as ws:
                    self.ws = ws
                    await self._subscribe()
                    self._resub.clear()
                    while not self._stop:
                        recv = asyncio.ensure_future(ws.recv())
                        flag = asyncio.ensure_future(self._resub.wait())
                        done, _ = await asyncio.wait({recv, flag}, return_when=asyncio.FIRST_COMPLETED)
                        if flag in done:
                            recv.cancel()
                            break                                # wallet list changed: reconnect with the new one
                        flag.cancel()
                        msg = json.loads(recv.result())
                        if msg.get("id") == 7:
                            if msg.get("error"):
                                self.available = False
                                log.info("helius transactionSubscribe unavailable on this plan: %s", str(msg["error"])[:120])
                                break
                            self.available = True
                            continue
                        if msg.get("method") == "transactionNotification":
                            await self._on_tx((msg.get("params") or {}).get("result") or {})
                        if self.url != url:
                            break
            except asyncio.CancelledError:
                raise
            except Exception as e:  # noqa: BLE001
                log.debug("helius tx watcher: %s", e)
            finally:
                self.ws = None
            await asyncio.sleep(3600 if self.available is False else 2)
            if self.available is False:
                self.available = None

    async def _on_tx(self, res: dict[str, Any]) -> None:
        self.stats["notifications"] += 1
        tx = res.get("transaction") or {}
        sig = res.get("signature") or ((tx.get("transaction") or {}).get("signatures") or [None])[0]
        keys = {k["pubkey"] if isinstance(k, dict) else k for k in ((tx.get("transaction") or {}).get("message") or {}).get("accountKeys") or []}
        now = time.time()
        for w in self.wallets & keys:
            p = parse_tx(tx, w)
            if not p:
                continue
            self.stats["trades"] += 1
            await self.on_trade({"wallet": w, "sig": sig, "mint": p["mint"], "side": p["side"], "sol": p["sol"], "tokens": p["tokens"],
                                 "price_sol": p["price_sol"], "mcap_sol": (p["price_sol"] or 0) * 1e9 or None, "vsol": None,
                                 "source": "helius-tx", "detected": now, "pool": "dex", "wallet_sol_before": p["wallet_sol_before"],
                                 "tokens_before": p["tokens_before"], "tokens_after": p["tokens_after"], "slot": res.get("slot")})

    def snapshot(self) -> dict[str, Any]:
        return {"connected": self.ws is not None, "available": self.available, **self.stats}
