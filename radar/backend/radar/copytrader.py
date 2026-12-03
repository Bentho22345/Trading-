"""The copy trader: copy exactly what the wallets you follow do — every buy, every add, every sell — as fast as possible.

  their buy   → copied at once, sized to match: they spent X% of their SOL, you spend X% of the money you gave Radar
                (Settings → bankroll; 0 = your whole balance). Demo fills on the exact bonding-curve / PumpSwap maths
                ~0.5 s later (like a real transaction landing); real sends straight away and reads the fill back from the chain.
  their sell  → the same FRACTION of your copy, immediately (they sell half their bag → you sell half yours). A sell that
                arrives while your buy is still landing is queued and goes out the moment it lands; a sell the stream
                missed is caught by checking their token balance every few seconds.
  safety      optional stop / take-profit / trailing / max hold (all off by default — the default is to copy exactly).

Real money keeps every safeguard: a separate trading wallet, your password, a typed confirmation, a hard per-copy cap
and an optional daily loss limit.
"""
from __future__ import annotations

import asyncio
import copy
import json
import logging
import os
import re
import time
from collections import deque
from typing import Any

from . import curve
from .copybrain import CopyBrain
from .hub import hub
from .prices import Prices
from .solwallet import TradeError
from .watcher import ChainWatcher, Endpoints, HeliusTxWatcher, PumpWatch, Seen

log = logging.getLogger("radar.copy")
SUPPLY = 1e9
REAL_PHRASE = "I UNDERSTAND THIS USES REAL MONEY"
DEMO_START = float(os.environ.get("COPY_DEMO_START_SOL", "100"))
ADDR = re.compile(r"[1-9A-HJ-NP-Za-km-z]{32,44}")
DEFAULT: dict[str, Any] = {
    "mode": "off",                      # off | demo | real
    "size_mode": "match",               # match (same share of your money as of theirs) | fixed (size_sol) | ratio (× their SOL)
    "bankroll_sol": 0.0,                # match: the money you give Radar to copy with (0 = your whole demo / trading balance)
    "size_sol": 0.1,                    # fixed size, and the fallback when their balance isn't known yet
    "ratio": 0.1,                       # size_mode ratio: copy this fraction of the wallet's own buy
    "max_buy_sol": 100.0,               # cap per copy (demo and real) — high, so copies stay exact
    "max_buy_sol_hard": 1.0,            # REAL money hard cap per copy
    "min_leader_sol": 0.0,              # ignore their buys under this (0 = copy everything)
    "max_chase_pct": 0,                 # skip when the price already ran this far past their fill (0 = never skip)
    "max_open": 100,
    "max_per_wallet": 50,
    "copy_adds": True,                  # copy their add-on buys into the same position, sized the same way
    "min_leader_hold_s": 0,             # opt-in: skip wallets that usually flip faster than this (s; needs 5+ of their round trips)
    "max_crowd": 0,                     # opt-in: skip when more than this many other buys hit the coin in their slot (0 = off)
    "daily_loss_limit_sol": 0.0,        # real money: stop copying for the day after losing this much (0 = off)
    "exits": {"mirror": True, "stop_loss_pct": 0, "take_profit_pct": 0, "trailing_pct": 0, "max_hold_min": 0,
              "early_exit_pct": 0},     # opt-in: take profit at this % of the wallet's typical gain (sell before their dump)
    "exec": {"slippage_pct": 25, "priority_fee_sol": 0.001,
             "jito": False, "jito_tip_sol": 0.0002,   # also send through Jito (bundle with a tip; Lightning: Jito-only)
             "route": "auto"},          # auto (Lightning when a PumpPortal key is set) | lightning | local (Radar's trading wallet)
}


def merge(base: dict[str, Any], over: dict[str, Any]) -> dict[str, Any]:
    out = copy.deepcopy(base)
    for k, v in (over or {}).items():
        if k in out and isinstance(out[k], dict) and isinstance(v, dict):
            out[k] = merge(out[k], v)
        elif k in out:
            out[k] = v
    return out


def validate(c: dict[str, Any]) -> dict[str, Any]:
    c["mode"] = c["mode"] if c["mode"] in ("off", "demo", "real") else "off"
    c["size_mode"] = c["size_mode"] if c["size_mode"] in ("match", "fixed", "ratio") else "match"
    for k, lo, hi in (("size_sol", 0.001, 100), ("bankroll_sol", 0, 100000), ("ratio", 0.001, 10), ("max_buy_sol", 0.001, 500),
                      ("max_buy_sol_hard", 0.001, 50), ("min_leader_sol", 0, 1000), ("max_chase_pct", 0, 500), ("max_open", 1, 500),
                      ("max_per_wallet", 1, 500), ("daily_loss_limit_sol", 0, 1000), ("min_leader_hold_s", 0, 86400), ("max_crowd", 0, 1000)):
        c[k] = max(lo, min(hi, float(c[k])))
    c["max_open"], c["max_per_wallet"], c["max_crowd"] = int(c["max_open"]), int(c["max_per_wallet"]), int(c["max_crowd"])
    e = c["exits"]
    e["mirror"] = bool(e.get("mirror", True))
    for k, lo, hi in (("stop_loss_pct", 0, 95), ("take_profit_pct", 0, 5000), ("trailing_pct", 0, 95), ("max_hold_min", 0, 100000), ("early_exit_pct", 0, 100)):
        e[k] = max(lo, min(hi, float(e[k])))
    x = c["exec"]
    x["slippage_pct"] = max(1, min(99, float(x["slippage_pct"])))
    x["priority_fee_sol"] = max(0.0, min(0.05, float(x["priority_fee_sol"])))
    x["route"] = x["route"] if x["route"] in ("auto", "lightning", "local") else "auto"
    x["jito"] = bool(x.get("jito"))
    x["jito_tip_sol"] = max(0.00001, min(0.05, float(x.get("jito_tip_sol") or 0.0002)))
    return c


def attribution(p: dict[str, Any]) -> dict[str, Any]:
    """Where a copy's result came from, vs the wallet's own prices on the same trade (all in SOL, for your size):
    their_result — what you'd have made at their entry and exit prices; entry_cost — paying more than they did (coming in
    after them and the other copiers); exit_cost — selling for less than they did (selling into their dump); fees."""
    m = p.get("meta") or {}
    tok, sold = float(p.get("tokens") or 0), float(m.get("sold_tok") or 0)
    out: dict[str, Any] = {"pnl": round(float(p.get("pnl_sol") or (p["sol_out"] - p["sol_in"])), 6),
                           "fees": round(float(m.get("fees_in", 0)) + float(m.get("fees_out", 0)), 6)}
    if not tok or not m.get("l_tok"):
        return out
    lpx = m["l_sol"] / m["l_tok"]
    our_in = max(0.0, p["sol_in"] - m.get("fees_in", 0)) / tok
    out["entry_cost"] = round(tok * (our_in - lpx), 6)
    out["entry_gap_pct"] = round((our_in / lpx - 1) * 100, 2) if lpx else None
    if m.get("lx_tok") and sold:
        lxp = m["lx_sol"] / m["lx_tok"]
        our_out = (p["sol_out"] + m.get("fees_out", 0)) / sold
        out["exit_cost"] = round(sold * (lxp - our_out), 6)
        out["exit_gap_pct"] = round((our_out / lxp - 1) * 100, 2) if lxp else None
        out["their_result"] = round(tok * (lxp - lpx), 6)
        out["their_pct"] = round((lxp / lpx - 1) * 100, 2) if lpx else None
        out["other"] = round(out["pnl"] - (out["their_result"] - out["entry_cost"] - out["exit_cost"] - out["fees"]), 6)
    return out


class CopyTrader:
    def __init__(self, db: Any, cfg: Any, wallet: Any, alerts: Any, ep: Endpoints | None = None) -> None:
        self.db, self.cfg, self.wallet, self.alerts = db, cfg, wallet, alerts
        self.ep = ep or Endpoints()
        self.prices = Prices()
        self.brain = CopyBrain()
        self.chain = ChainWatcher(self.ep, self.dispatch, self.prices.update)
        self.pump = PumpWatch(self.dispatch, self.prices.update, self.prices.migrated)
        self.htx = HeliusTxWatcher(self.ep, self.dispatch)
        self.prices.listeners.append(self._on_price)
        self.seen = Seen()
        self.c: dict[str, Any] = copy.deepcopy(DEFAULT)
        self.wallets: dict[str, dict[str, Any]] = {}
        self.open: dict[int, dict[str, Any]] = {}
        self.leader_pos: dict[tuple[str, str], float] = {}         # (wallet, mint) -> tokens they hold (as far as we've seen)
        self.leader_sol: dict[str, tuple[float, float]] = {}       # wallet -> (when, SOL balance)
        self.inflight: dict[tuple[str, str], list[tuple[float, str]]] = {}   # buys being sent -> sells that arrived meanwhile
        self.recon_credit: dict[tuple[str, str], float] = {}       # tokens of their sells already mirrored by the balance check
        self._recon_i = 0
        self.rpc_ms: list[float] = []
        self.lrt: dict[tuple[str, str], dict[str, float]] = {}       # their open round trip per coin (for hold time / result)
        self._demo: dict[str, Any] | None = None
        self.feed: deque[dict[str, Any]] = deque(maxlen=150)
        self.symbols: dict[str, str] = {}
        self.busy: set[int] = set()
        self.lock = asyncio.Lock()
        self.fill_latency = float(os.environ.get("COPY_DEMO_LATENCY_S", "0.5") or 0)
        self.stats = {"leader_trades": 0, "copied": 0, "skipped": 0, "sells_mirrored": 0, "sells_queued": 0, "sells_from_balance_check": 0,
                      "first": {"chain": 0, "chain-tx": 0, "helius-tx": 0, "pumpportal": 0},
                      "detect_to_order_ms": deque(maxlen=200), "errors": 0, "last_error": None}
        self._pub = 0.0
        self._pub_pending = False
        self._brain_dirty = 0.0

    # ---------------- lifecycle ----------------
    async def load(self) -> None:
        saved = await self.cfg.kv_get("copy:cfg") or {}
        upgrade = bool(saved) and "bankroll_sol" not in saved
        if upgrade:                                # settings from before exact copying: drop the old
            for k in ("size_mode", "size_sol", "max_buy_sol", "min_leader_sol", "max_chase_pct", "max_open", "max_per_wallet",
                      "learn_sizing"):                                           # filters/defaults that skipped or reshaped trades
                saved.pop(k, None)
            saved["exits"] = {"mirror": True}
        self.c = validate(merge(DEFAULT, saved))
        self._apply_exec()
        if upgrade:
            await self.cfg.kv_set("copy:cfg", self.c)
        self.brain.restore(await self.cfg.kv_get("copy:brain"))
        for r in await self.db.all("SELECT * FROM copy_wallets"):
            self.wallets[r["address"]] = r
        for p in await self.db.all("SELECT * FROM copy_positions WHERE status IN ('open','pending')"):
            p = dict(p)
            p["meta"] = json.loads(p.get("meta_json") or "{}")
            self.open[p["id"]] = p
            self.brain.open(p["id"], p["wallet"], "mirror", float(p["meta"].get("slip", 0)))
            got = await self.db.one("SELECT COALESCE(SUM(CASE WHEN side='buy' THEN tokens ELSE -tokens END),0) t FROM copy_trades "
                                    "WHERE wallet=? AND mint=? AND ts>=?", (p["wallet"], p["mint"], p["opened"] - 3600))
            self.leader_pos[(p["wallet"], p["mint"])] = max(0.0, float((got or {}).get("t") or 0))
        await self.resync()

    async def run(self) -> None:
        """Background: the watcher, prices, the pumpportal stream, the safety-exit tick, balances and equity snapshots."""
        await self.load()
        tasks = [asyncio.create_task(self.chain.run()), asyncio.create_task(self.prices.poll_loop()), asyncio.create_task(self.htx.run()),
                 asyncio.create_task(self.chain.poll_loop())]
        await self.refresh_leader_balances()
        for p in list(self.open.values()):
            asyncio.get_running_loop().create_task(self._sync_bag((p["wallet"], p["mint"]), 0))
        n = 0
        try:
            while True:
                await asyncio.sleep(1.0)
                n += 1
                try:
                    await self.manage()
                    if self._pub_pending:
                        await self.publish()
                    if self._brain_dirty and time.time() - self._brain_dirty > 10:
                        self._brain_dirty = 0.0
                        await self.cfg.kv_set("copy:brain", self.brain.state())
                    if self.c["mode"] == "real":
                        if self.route() == "lightning":
                            if n % 45 == 0:
                                await self.wallet.warm()                         # TLS stays open: no handshake on the next copy
                            if n % 15 == 0:
                                await self.wallet.refresh_lightning()
                        elif n % 15 == 0:
                            await self.wallet.refresh_balance()
                    pub = self.ep.public                                 # the free node: optional calls go slow
                    calm = time.time() - getattr(self.chain, "limited_at", 0.0) > 30   # back off for 30 s after any 429
                    if calm and n % (9 if pub else 3) == 0:
                        await self.reconcile(3 if pub else 8)
                    if self.c["exec"]["jito"] and n % 600 == 1 and hasattr(self.wallet, "refresh_tip_accounts"):
                        await self.wallet.refresh_tip_accounts()
                    if calm and n % (60 if pub else 10) == 0:
                        await self.refresh_leader_balances()
                    if calm and n % (60 if pub else 15) == 2:
                        await self.ping_rpc()
                    if n % 60 == 0:
                        await self.equity_tick()
                except Exception as e:  # noqa: BLE001
                    self.stats["errors"] += 1
                    self.stats["last_error"] = f"{type(e).__name__}: {e}"[:200]
                    log.warning("copy loop: %s", e)
        finally:
            for t in tasks:
                t.cancel()

    async def resync(self) -> None:
        """Point the watchers at the enabled wallets and the coins we hold."""
        ws = {a for a, w in self.wallets.items() if w.get("enabled")}
        mints = {p["mint"] for p in self.open.values()}
        self.prices.watch = set(mints)
        await self.chain.sync(ws, mints)
        await self.pump.sync(ws, mints)
        await self.htx.sync(ws)

    # ---------------- wallets ----------------
    async def add_wallet(self, address: str, label: str | None = None, size_sol: float | None = None, enabled: bool = True) -> dict[str, Any]:
        a = address.strip()
        if not ADDR.fullmatch(a):
            raise ValueError("That isn't a Solana wallet address")
        row = {"address": a, "label": (label or "").strip()[:40] or None, "enabled": 1 if enabled else 0,
               "size_sol": float(size_sol) if size_sol else None, "added": self.wallets.get(a, {}).get("added") or time.time()}
        await self.db.exec("INSERT INTO copy_wallets (address, label, enabled, size_sol, added) VALUES (?,?,?,?,?) ON CONFLICT(address) "
                           "DO UPDATE SET label=excluded.label, enabled=excluded.enabled, size_sol=excluded.size_sol",
                           (row["address"], row["label"], row["enabled"], row["size_sol"], row["added"]))
        self.wallets[a] = row
        await self.resync()
        asyncio.get_running_loop().create_task(self.refresh_leader_balances([a]))
        await self.publish(force=True)
        return row

    async def remove_wallet(self, address: str) -> None:
        await self.db.exec("DELETE FROM copy_wallets WHERE address=?", (address,))
        self.wallets.pop(address, None)
        await self.resync()
        await self.publish(force=True)

    def label(self, wallet: str) -> str:
        w = self.wallets.get(wallet) or {}
        return w.get("label") or f"{wallet[:4]}…{wallet[-4:]}"

    def _apply_exec(self) -> None:
        x = self.c["exec"]
        self.wallet.jito_tip = x["jito_tip_sol"] if x["jito"] else 0.0

    def route(self) -> str:
        """Where real copies execute: PumpPortal Lightning (one call, PumpPortal signs and lands it — fastest) or Radar's own
        trading wallet (PumpPortal local transaction / Jupiter, signed here, sent through your RPC)."""
        r = self.c["exec"]["route"]
        if r == "auto":
            return "lightning" if getattr(self.wallet, "lightning_key", None) else "local"
        return r

    # ---------------- settings / mode ----------------
    async def save(self, patch: dict[str, Any]) -> dict[str, Any]:
        patch = {k: v for k, v in (patch or {}).items() if k != "mode"}        # mode has its own guarded path
        self.c = validate(merge(self.c, patch))
        self._apply_exec()
        await self.cfg.kv_set("copy:cfg", self.c)
        await self.publish(force=True)
        return self.c

    async def set_mode(self, mode: str, confirm: str = "", password_ok: bool = False) -> dict[str, Any]:
        from . import auth
        if mode == "real":
            if not auth.protected():
                raise ValueError("Real copying needs the site locked first: create an account (or set RADAR_PASSWORD)")
            if not password_ok:
                raise ValueError("Re-enter your password to switch on real copying")
            if confirm.strip().upper() != REAL_PHRASE:
                raise ValueError(f"Type exactly: {REAL_PHRASE}")
            if self.route() == "lightning":
                if not getattr(self.wallet, "lightning_key", None):
                    raise ValueError("Lightning needs your PumpPortal API key (Connectors) — or switch execution to your trading wallet")
                await self.wallet.refresh_lightning()
                await self.wallet.warm()
            else:
                if not await self.wallet.pubkey():
                    raise ValueError("Create and fund a trading wallet first (Settings)")
                await self.wallet.refresh_balance()
                await self.wallet._kp()                                          # decrypt once now, not on the first copy
        self.c["mode"] = mode if mode in ("off", "demo", "real") else "off"
        await self.cfg.kv_set("copy:cfg", self.c)
        self.note("mode", f"Copying {'OFF — watching only' if self.c['mode'] == 'off' else self.c['mode'].upper()}")
        await self.publish(force=True)
        return self.c

    async def demo_balance(self) -> float:
        if self._demo is None:
            d = await self.cfg.kv_get("copy:demo") or {}
            if "balance" not in d:
                d = {"balance": DEMO_START, "start": DEMO_START, "started": time.time()}
                await self.cfg.kv_set("copy:demo", d)
            self._demo = d
        return float(self._demo["balance"])

    async def _demo_add(self, delta: float) -> None:
        await self.demo_balance()
        assert self._demo is not None
        self._demo["balance"] = float(self._demo.get("balance", DEMO_START)) + delta
        await self.cfg.kv_set("copy:demo", self._demo)

    async def reset_demo(self) -> None:
        for p in [p for p in self.open.values() if p["mode"] == "demo"]:
            await self.sell(p, 1.0, "demo reset")
        self._demo = {"balance": DEMO_START, "start": DEMO_START, "started": time.time()}
        await self.cfg.kv_set("copy:demo", self._demo)

    # ---------------- their trades ----------------
    def _intake(self, t: dict[str, Any]) -> tuple[dict[str, Any], float, float] | None:
        """Everything that must happen in arrival order, with no waiting: dedupe, their token position, their SOL balance."""
        sig = t.get("sig")
        if not sig or not t.get("mint") or not self.seen.add(sig):
            return None                                                          # the other path saw it first
        w = self.wallets.get(t["wallet"])
        if not w:
            return None
        self.stats["leader_trades"] += 1
        src = t.get("source", "chain")
        self.stats["first"][src] = self.stats["first"].get(src, 0) + 1
        key = (t["wallet"], t["mint"])
        tokens = float(t.get("tokens") or 0)
        before = self.leader_pos.get(key, 0.0)
        credit = self.recon_credit.get(key, 0.0) if t["side"] == "sell" else 0.0
        if credit > 0:                                                           # the balance check already mirrored (part of) this sell
            used = min(credit, tokens)
            self.recon_credit[key] = credit - used
            tokens -= used
            t["_credited"] = used
        elif t.get("tokens_before") is not None:                                # the transaction itself says what they held
            before = max(before, float(t["tokens_before"])) if t["side"] == "sell" else float(t["tokens_before"])
        self.leader_pos[key] = before + tokens if t["side"] == "buy" else max(0.0, before - tokens)
        if t["side"] == "sell" and t.get("tokens_after") is not None:
            self.leader_pos[key] = float(t["tokens_after"])
        self._round_trip(key, t, float(t.get("sol") or 0), float(t.get("tokens") or 0))
        lsol = float(t.get("sol") or 0)
        bal = t.get("wallet_sol_before")
        if bal is None and t["wallet"] in self.leader_sol:
            bal = self.leader_sol[t["wallet"]][1]
        t["_leader_bal"] = bal
        if bal is not None:
            self.leader_sol[t["wallet"]] = (time.time(), max(0.0, float(bal) - lsol if t["side"] == "buy" else float(bal) + lsol))
        return w, before, tokens

    def _round_trip(self, key: tuple[str, str], t: dict[str, Any], sol: float, tokens: float) -> None:
        """Their own trade from first buy to exit: how long they hold and what they make (feeds the scoreboard and filters)."""
        r = self.lrt.get(key)
        if t["side"] == "buy":
            if not r:
                r = self.lrt[key] = {"t0": time.time(), "sol_in": 0.0, "tok_in": 0.0, "sol_out": 0.0, "tok_out": 0.0, "peak": 0.0}
            r["sol_in"] += sol
            r["tok_in"] += tokens
            r["peak"] = max(r["peak"], self.leader_pos.get(key, 0.0))
            return
        if not r or not r["tok_in"]:
            return
        r["sol_out"] += sol
        r["tok_out"] += tokens
        if self.leader_pos.get(key, 0.0) <= max(r["peak"], r["tok_in"]) * 0.005:   # they're out: book it
            self.lrt.pop(key, None)
            mult = (r["sol_out"] / r["tok_out"]) / (r["sol_in"] / r["tok_in"]) if r["tok_out"] else 0.0
            self.brain.leader_round_trip(key[0], time.time() - r["t0"], mult, r["sol_out"] - r["sol_in"] * min(1.0, r["tok_out"] / r["tok_in"]),
                                         r["sol_in"])
            self._brain_dirty = self._brain_dirty or time.time()

    def _after_buy(self, t: dict[str, Any]) -> None:
        if t["side"] == "buy" and t.get("tokens_after") is None and self.c["mode"] != "off" and \
                time.time() - getattr(self.chain, "limited_at", 0.0) > 30:
            asyncio.get_running_loop().create_task(self._sync_bag((t["wallet"], t["mint"])))

    async def dispatch(self, t: dict[str, Any]) -> None:
        """What the watchers call: book it in order, then act without holding up the next notification."""
        got = self._intake(t)
        if got:
            self._after_buy(t)
            asyncio.get_running_loop().create_task(self._act(t, *got))

    async def on_leader_trade(self, t: dict[str, Any]) -> None:
        got = self._intake(t)
        if got:
            self._after_buy(t)
            await self._act(t, *got)

    async def _act(self, t: dict[str, Any], w: dict[str, Any], before: float, tokens: float) -> None:
        now = time.time()
        sig = t["sig"]
        if t.get("mcap_sol"):
            await self.prices.update({"mint": t["mint"], "mcap_sol": t["mcap_sol"], "vsol": t.get("vsol"), "src": "leader", "ts": now,
                                      "pool": t.get("pool")})
        try:                                                                     # act first; write the log after the order is out
            if t["side"] == "buy":
                action, pid = await self._copy_buy(t, w)
            else:
                action, pid = await self._mirror_sell(t, before, tokens)
        except Exception as e:  # noqa: BLE001
            action, pid = f"error: {e}"[:160], None
            self.stats["errors"] += 1
            self.stats["last_error"] = action
        await self.db.exec("INSERT OR IGNORE INTO copy_trades (ts, wallet, sig, mint, symbol, side, sol, tokens, price_sol, mcap_sol, "
                           "source, detect_ms, action, position_id) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                           (now, t["wallet"], sig, t["mint"], self.symbols.get(t["mint"]), t["side"], t.get("sol"), tokens,
                            t.get("price_sol"), t.get("mcap_sol"), t.get("source"), None, action, pid))
        ev = {"ts": now, "wallet": t["wallet"], "label": self.label(t["wallet"]), "mint": t["mint"], "symbol": self.symbols.get(t["mint"]),
              "side": t["side"], "sol": t.get("sol"), "source": t.get("source"), "action": action, "position_id": pid,
              "detect_to_order_ms": round((time.time() - (t.get("detected") or now)) * 1000)}
        self.feed.appendleft(ev)
        await hub.publish("copy_feed", ev)
        self._name(t["mint"])
        await self.publish()

    def fill_price(self, t: dict[str, Any]) -> float:
        """The best price we have for the coin right now: the live market, else what the wallet itself just paid."""
        e = self.prices.get(t["mint"])
        if e and e.get("px"):
            return float(e["px"])
        if t.get("sol") and t.get("tokens"):
            return float(t["sol"]) / float(t["tokens"])
        return float(t.get("price_sol") or 0)

    def _slip(self, t: dict[str, Any]) -> float:
        """How far the price has already run past the wallet's own fill (0.12 = we'd pay 12% more than they did)."""
        e = self.prices.get(t["mint"])
        ref = t.get("price_sol")
        if t.get("source") in ("chain", "pumpportal") and t.get("sol") and t.get("tokens"):
            ref = float(t["sol"]) / float(t["tokens"])                       # their average fill on the curve
        if not e or not ref:
            return 0.0
        return max(0.0, e["px"] / ref - 1)

    async def free_sol(self, mode: str) -> float:
        """The money there is to copy with right now: your balance, limited to the bankroll you gave Radar."""
        if mode == "demo":
            cash = await self.demo_balance()
        elif self.route() == "lightning":
            cash = self.wallet.lightning_sol[1]
        else:
            cash = self.wallet.sol_cached[1]
        cash = max(0.0, cash - (0.01 if mode == "real" else 0.0))                 # keep a little for fees
        if self.c["bankroll_sol"]:
            committed = sum(max(0.0, p["sol_in"] - p["sol_out"]) for p in self.open.values() if p["mode"] == mode)
            cash = min(cash, max(0.0, self.c["bankroll_sol"] - committed))
        return cash

    async def size_for(self, t: dict[str, Any], w: dict[str, Any], mode: str) -> tuple[float, str]:
        """How big to copy: the same share of your money as they put of theirs."""
        c, lsol = self.c, float(t.get("sol") or 0)
        if w.get("size_sol"):
            return float(w["size_sol"]), "this wallet's fixed size"
        if c["size_mode"] == "fixed":
            return c["size_sol"], "fixed size"
        if c["size_mode"] == "ratio":
            return lsol * c["ratio"], f"{c['ratio']:g}× their SOL"
        bal = t.get("_leader_bal")
        if not bal or bal <= 0:                                                  # not known yet: one quick lookup (pre-trade = now + spend)
            try:
                await asyncio.wait_for(self.refresh_leader_balances([t["wallet"]]), 1.5)
            except (asyncio.TimeoutError, Exception):  # noqa: BLE001
                pass
            if t["wallet"] in self.leader_sol and self.leader_sol[t["wallet"]][0] > (t.get("detected") or 0) - 1:
                bal = self.leader_sol[t["wallet"]][1] + lsol
                t["_leader_bal"] = bal
        if not bal or bal <= 0:
            return c["size_sol"], "their balance not known yet → fixed size"
        share = min(1.0, lsol / float(bal))
        return share * await self.free_sol(mode), f"{share * 100:.1f}% of their ◎{float(bal):.2f} → same share of yours"

    async def _copy_buy(self, t: dict[str, Any], w: dict[str, Any]) -> tuple[str, int | None]:
        c, mode = self.c, self.c["mode"]
        if mode == "off":
            return "watching (copying is off)", None
        if not w.get("enabled"):
            return "wallet paused", None
        lsol = float(t.get("sol") or 0)
        if c["min_leader_sol"] and lsol < c["min_leader_sol"]:
            return f"skipped: their buy ◎{lsol:.3f} is under your ◎{c['min_leader_sol']} minimum", None
        mine = [p for p in self.open.values() if p["mode"] == mode]
        holding = next((p for p in mine if p["wallet"] == t["wallet"] and p["mint"] == t["mint"]), None)
        if holding and not c["copy_adds"]:
            return "already holding their earlier buy", None
        if not holding and len(mine) >= c["max_open"]:
            return f"skipped: {c['max_open']} copies already open", None
        if not holding and sum(1 for p in mine if p["wallet"] == t["wallet"]) >= c["max_per_wallet"]:
            return f"skipped: {c['max_per_wallet']} copies of this wallet already open", None
        if mode == "real" and c["daily_loss_limit_sol"] and -(await self.today_pnl("real")) >= c["daily_loss_limit_sol"]:
            return "skipped: daily loss limit hit", None
        slip = self._slip(t)
        if c["max_chase_pct"] and slip > c["max_chase_pct"] / 100:
            self.stats["skipped"] += 1
            return f"skipped: price already {slip * 100:+.0f}% past their fill (your limit {c['max_chase_pct']:.0f}%)", None
        if c["min_leader_hold_s"]:
            ls = self.brain.leader_stats(t["wallet"])
            if ls["n"] >= 5 and ls["median_hold_s"] < c["min_leader_hold_s"]:
                self.stats["skipped"] += 1
                return f"skipped: this wallet usually flips in {ls['median_hold_s']:.0f}s (your minimum {c['min_leader_hold_s']:.0f}s)", None
        if c["max_crowd"] and t.get("slot") and not holding:
            crowd = await self._crowd(t)
            if crowd is not None and crowd > c["max_crowd"]:
                self.stats["skipped"] += 1
                return f"skipped: {crowd} other buys hit it in their slot (your limit {c['max_crowd']})", None
        size, why = await self.size_for(t, w, mode)
        size = min(size, c["max_buy_sol"], c["max_buy_sol_hard"] if mode == "real" else 1e9)
        if mode == "demo":
            size = min(size, await self.demo_balance() - 0.002)
        if size < 0.001:
            return f"skipped: size rounds to zero ({why})", None
        detected = t.get("detected") or time.time()
        key = (t["wallet"], t["mint"])
        self.inflight.setdefault(key, [])
        try:
            p = await self.buy(t, size, mode, slip, holding)
        finally:
            queued = self.inflight.pop(key, [])
        self.stats["detect_to_order_ms"].append((time.time() - detected) * 1000)
        self.stats["copied"] += 1
        for frac, reason in queued:                                              # they sold while our buy was going out
            await self.sell(p, frac, reason)
        what = "added to copy" if holding else "copied"
        return f"{what} ◎{size:.3f} ({mode}) · {why} · {slip * 100:+.0f}% vs their fill", p["id"]

    async def _mirror_sell(self, t: dict[str, Any], before: float, sold: float) -> tuple[str, int | None]:
        key = (t["wallet"], t["mint"])
        if t.get("_credited") and sold <= max(1e-9, t["_credited"] * 0.02):
            return "they sold — already mirrored by the balance check", None
        after = t.get("tokens_after")
        if after is None and (before <= 0 or sold >= before * 0.995):
            before = await self._verify_bag(key, before, sold)                   # looks like "all of it": check what they really hold
        if after is not None:
            before = max(before, float(after) + sold)                           # the transaction's own numbers win
        frac = 1.0 if before <= 0 else min(1.0, sold / before)
        if before > 0 and (before - sold <= before * 0.005 or (after is not None and float(after) <= before * 0.005)):
            frac = 1.0                                                           # under 0.5% of their bag left: they're out
        if key in self.inflight:
            self.inflight[key].append((frac, f"mirrored their sell ({frac * 100:.1f}% of their bag)"))
            self.stats["sells_queued"] += 1
            return f"they sold {frac * 100:.1f}% → queued: our buy is still landing, sells the moment it does", None
        hit = [p for p in self.open.values() if p["wallet"] == t["wallet"] and p["mint"] == t["mint"]]
        if not hit:
            return f"they sold {frac * 100:.1f}% (we hold none)", None
        acted = []
        for p in hit:
            p.pop("_recon", None)
            p["meta"]["lx_sol"] = p["meta"].get("lx_sol", 0.0) + float(t.get("sol") or 0)
            p["meta"]["lx_tok"] = p["meta"].get("lx_tok", 0.0) + sold
            self.brain.leader_sold(p["id"], frac)
            if self.c["exits"]["mirror"]:
                left = p["tokens_left"] * (1 - frac)
                f = 1.0 if frac >= 0.995 or left * (p["last_price_sol"] or 0) < 0.00005 else frac   # exact fraction, every time
                queued = await self.sell(p, f, f"mirrored their sell ({frac * 100:.1f}% of their bag)")
                self.stats["sells_mirrored"] += 1
                acted.append(f"{'queued' if queued else 'sold'} {f * 100:.1f}%")
        return (f"they sold {frac * 100:.1f}% → " + (", ".join(acted) if acted else "held (mirroring sells is off)")), hit[0]["id"]

    async def _verify_bag(self, key: tuple[str, str], before: float, sold: float) -> float:
        """Before treating a sell as their whole bag, ask the chain what they still hold (a bag we only partly saw — bought
        before you followed them, or before a restart — would otherwise make a tiny sell look like 100%)."""
        try:
            left = await asyncio.wait_for(self.leader_token_balance(*key), 1.5)
        except Exception:  # noqa: BLE001
            left = None
        if left is None:
            return before
        self.leader_pos[key] = left
        return max(before, left + sold)

    async def _sync_bag(self, key: tuple[str, str], delay: float = 1.5) -> None:
        """After their buy: learn their real bag (it may include coins bought before we were watching). Only ever raises
        our count — a drop is a sell, and sells are handled by the sell path and the balance check."""
        await asyncio.sleep(delay)
        try:
            bal = await self.leader_token_balance(*key)
        except Exception:  # noqa: BLE001
            return
        if bal is not None and bal > self.leader_pos.get(key, 0.0):
            self.leader_pos[key] = bal

    async def _crowd(self, t: dict[str, Any]) -> int | None:
        """How many other transactions touched the coin in the wallet's slot or the next one (other copiers, bots)."""
        try:
            sigs = await asyncio.wait_for(self._rpc("getSignaturesForAddress", [t["mint"], {"limit": 50, "commitment": "confirmed"}]), 1.5)
        except Exception:  # noqa: BLE001
            return None
        base = str(t["sig"]).split(":")[0]
        return sum(1 for x in sigs or [] if x.get("slot") in (t["slot"], t["slot"] + 1) and x.get("signature") != base)

    # ---------------- missed sells: their real token balance ----------------
    async def _rpc(self, method: str, params: list[Any]) -> Any:
        r = await self.chain.http.post(self.ep.http, json={"jsonrpc": "2.0", "id": 1, "method": method, "params": params}, timeout=4)
        if r.status_code == 429:
            self.chain.stats["rate_limited"] += 1
            self.chain.limited_at = time.time()
            raise TradeError("RPC rate limit (429)")
        return r.json().get("result")

    async def ping_rpc(self) -> None:
        """Round trip to your RPC (getSlot): the floor under every lookup and send — shows whether a closer / paid node helps."""
        t0 = time.perf_counter()
        try:
            await self._rpc("getSlot", [{"commitment": "processed"}])
        except Exception:  # noqa: BLE001
            return
        self.rpc_ms = (self.rpc_ms + [(time.perf_counter() - t0) * 1000])[-40:]

    def speed(self) -> dict[str, Any]:
        """What's on and what would make copies land sooner (the Settings checklist)."""
        def p50(v: list[float]) -> int | None:
            return round(sorted(v)[len(v) // 2]) if v else None
        pp = self.pump.snapshot()
        return {"rpc_ms": p50(self.rpc_ms), "public_rpc": self.ep.public, "rate_limited": self.chain.stats.get("rate_limited", 0), "chain_lag_ms": p50(self.chain.lag_ms), "custom_rpc": bool(self.ep.custom_http),
                "helius": bool(self.ep.helius_key), "tx_stream": bool(self.htx.available), "tx_stream_url": bool(self.htx.url),
                "pumpportal_stream": bool(pp.get("enabled")) and bool(pp.get("connected")), "route": self.route(),
                "jito": self.c["exec"]["jito"], "priority_fee_sol": self.c["exec"]["priority_fee_sol"],
                "region": os.environ.get("RADAR_REGION") or os.environ.get("RENDER_REGION"),
                "lookup_rpcs": len(self.ep.lookup_urls), "backup_rpc": bool(self.ep.backup_http),
                "senders": len(getattr(self.wallet, "senders", []) or []), "lookup_ms": self.chain.snapshot().get("lookup_ms_p50"),
                "backup_poll": True}

    async def refresh_leader_balances(self, only: list[str] | None = None) -> None:
        """Every followed wallet's SOL balance (one call per 100), for sizing copies by the share of their money they spend."""
        ws = only or [a for a, w in self.wallets.items() if w.get("enabled")]
        for i in range(0, len(ws), 100):
            chunk = ws[i:i + 100]
            try:
                res = await self._rpc("getMultipleAccounts", [chunk, {"encoding": "base64", "commitment": "processed",
                                                                       "dataSlice": {"offset": 0, "length": 0}}])
            except Exception:  # noqa: BLE001 - no RPC right now: keep the last known balances
                return
            for a, acc in zip(chunk, (res or {}).get("value") or []):
                self.leader_sol[a] = (time.time(), (acc or {}).get("lamports", 0) / 1e9)

    async def leader_token_balance(self, wallet: str, mint: str) -> float | None:
        res = await self._rpc("getTokenAccountsByOwner", [wallet, {"mint": mint}, {"encoding": "jsonParsed", "commitment": "processed"}])
        if res is None:
            return None
        return sum(float(((((a.get("account") or {}).get("data") or {}).get("parsed") or {}).get("info") or {})
                         .get("tokenAmount", {}).get("uiAmountString") or 0) for a in res.get("value") or [])

    async def reconcile(self, per_pass: int = 8) -> None:
        """Catch sells the streams missed: compare what each wallet really holds with what we think it holds. A gap has to
        show on two checks in a row (a few seconds apart) so a sell that is merely still on its way isn't sold twice."""
        held = [p for p in self.open.values() if p["status"] == "open" and time.time() - p["opened"] > 6 and p["id"] not in self.busy]
        if not held:
            return
        self._recon_i = (self._recon_i + 1) % len(held)
        for p in (held[self._recon_i:] + held[:self._recon_i])[:per_pass]:
            key = (p["wallet"], p["mint"])
            try:
                bal = await self.leader_token_balance(*key)
            except Exception:  # noqa: BLE001
                return
            if bal is None:
                continue
            think = self.leader_pos.get(key, 0.0)
            if bal >= think * 0.97 or think <= 0:
                if bal > think:
                    self.leader_pos[key] = bal                                   # they hold more than we saw (a buy we missed)
                p.pop("_recon", None)
                continue
            prev = p.get("_recon")
            if prev is None or abs(prev - bal) > think * 0.01:
                p["_recon"] = bal                                                # first sighting: confirm on the next check
                continue
            p.pop("_recon", None)
            frac = 1.0 if bal <= think * 0.05 else 1 - bal / think
            if frac >= 1.0:
                self.lrt.pop(key, None)                                          # their exit wasn't seen: no hold/result to book
            self.recon_credit[key] = self.recon_credit.get(key, 0.0) + (think - bal)
            self.leader_pos[key] = bal
            self.stats["sells_from_balance_check"] += 1
            self.brain.leader_sold(p["id"], frac)
            if self.c["exits"]["mirror"]:
                await self.sell(p, frac, f"mirrored their sell ({frac * 100:.0f}% of their bag · balance check)")

    # ---------------- execution ----------------
    async def buy(self, t: dict[str, Any], size: float, mode: str, slip: float,
                  holding: dict[str, Any] | None = None) -> dict[str, Any]:
        mint, now = t["mint"], time.time()
        prio, slip_pct = self.c["exec"]["priority_fee_sol"], self.c["exec"]["slippage_pct"]
        mkt = self.prices.market(mint)
        px = self.fill_price(t)
        if mode != "real" and not px and not mkt:
            raise TradeError("no price for this coin yet")                     # never book a trade with nothing behind it
        sig, curve_s, tokens, status = None, None, 0.0, "open"
        t0 = time.time()
        route = self.route() if mode == "real" else "demo"
        if mode == "real":
            if route == "lightning":
                res = await self.wallet.lightning_buy(mint, size, slip_pct, prio)
            else:
                res = await self.wallet.fast_buy(mint, size, slip_pct, prio)
            sig, status = res["sig"], "pending"
            if mkt:
                k, v, fee = mkt
                tokens = curve.tokens_for(v, size * (1 - fee), k)                  # estimate until the chain says
            if tokens <= 0 and px:
                tokens = size * 0.985 / (px * 1.02)
        else:
            await self._demo_add(-(size + prio))
            if mkt:                                                          # the real curve / pool reserves: exact fill
                k, v, fee = mkt
                curve_s = size * (1 - fee)
                tokens = curve.tokens_for(v, curve_s, k)
            if tokens <= 0:                                                  # any other DEX: their own fill price + fees/impact
                tokens = size * 0.985 / (px * 1.02)
        sol_in = size + prio
        fee_rate = mkt[2] if mkt else (0.015 if mode != "real" else 0.01)
        fees_in = prio + size * fee_rate
        lat = (time.time() - t0) * 1000
        if holding:                                                          # an add-on buy: same position, more of it
            p = holding
            p["sol_in"] += sol_in
            p["tokens"] += tokens
            p["tokens_left"] += tokens
            p["curve_s"] = (p.get("curve_s") or 0) + (curve_s or 0) if curve_s is not None else p.get("curve_s")
            p["entry_price_sol"] = p["sol_in"] / p["tokens"] if p["tokens"] else p["entry_price_sol"]
            p["meta"]["adds"] = p["meta"].get("adds", 0) + 1
            m = p["meta"]
            m["l_sol"] = m.get("l_sol", 0.0) + float(t.get("sol") or 0)
            m["l_tok"] = m.get("l_tok", 0.0) + float(t.get("tokens") or 0)
            m["fees_in"] = m.get("fees_in", 0.0) + fees_in
            await self._persist(p)
        else:
            meta = {"slip": round(slip, 4), "leader_sol": t.get("sol"), "leader_bal": t.get("_leader_bal"),
                    "source": t.get("source"), "adds": 0, "route": route, "l_sol": float(t.get("sol") or 0),
                    "l_tok": float(t.get("tokens") or 0), "fees_in": fees_in, "fees_out": 0.0, "lx_sol": 0.0, "lx_tok": 0.0,
                    "sold_tok": 0.0, "delay_ms": round((time.time() - (t.get("detected") or time.time())) * 1000)}
            pid = await self.db.exec(
                "INSERT INTO copy_positions (mode, wallet, mint, symbol, opened, entry_price_sol, leader_price_sol, sol_in, tokens, tokens_left, "
                "sol_out, peak_price_sol, last_price_sol, status, buy_sig, leader_sig, curve_s, play, meta_json) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (mode, t["wallet"], mint, self.symbols.get(mint), now, (sol_in / tokens) if tokens else px, t.get("price_sol"), sol_in, tokens,
                 tokens, 0.0, px, px, status, sig, t.get("sig"), curve_s, "mirror", json.dumps(meta)))
            p = {"id": pid, "mode": mode, "wallet": t["wallet"], "mint": mint, "symbol": self.symbols.get(mint), "opened": now,
                 "entry_price_sol": (sol_in / tokens) if tokens else px, "leader_price_sol": t.get("price_sol"), "sol_in": sol_in,
                 "tokens": tokens, "tokens_left": tokens, "sol_out": 0.0, "peak_price_sol": px, "last_price_sol": px, "status": status,
                 "buy_sig": sig, "leader_sig": t.get("sig"), "curve_s": curve_s, "play": "mirror", "meta": meta}
            self.open[pid] = p
            self.brain.open(pid, t["wallet"], "mirror", slip)
            await self.resync()
        if mode == "demo" and self.fill_latency > 0 and curve_s is not None:
            p["fill_at"] = time.time() + self.fill_latency
        await self._order(mode, p["id"], "buy", mint, size + prio, tokens, px, sig, "sent" if mode == "real" else "filled", None,
                          f"copy of {self.label(t['wallet'])}" + (f" · {route}" if mode == "real" else ""), lat)
        if mode == "real":
            asyncio.get_running_loop().create_task(self._settle_buy(p, sig, sol_in, route == "lightning"))
            await self.alerts.send("buy", f"🪞 COPIED {self.label(t['wallet'])} · ${self.symbols.get(mint) or mint[:6]}",
                                   f"◎{size:.3f} sent · {slip * 100:+.0f}% vs their fill", token=mint, dedupe=f"copy:buy:{sig}", ttl=86400)
        return p

    async def _settle_buy(self, p: dict[str, Any], sig: str, sol_in: float, payer: bool = False) -> None:
        try:
            got = await self.wallet.settle(sig, payer=payer) if payer else await self.wallet.settle(sig)
            p["tokens"] = p["tokens_left"] = got["tokens"]
            p["sol_in"] = got["sol"] + self.c["exec"]["priority_fee_sol"]
            p["entry_price_sol"] = p["sol_in"] / got["tokens"] if got["tokens"] else p["entry_price_sol"]
            p["status"] = "open"
            await self._order("real", p["id"], "buy", p["mint"], p["sol_in"], got["tokens"], None, sig, "filled", None, "settled")
            self._run_queued(p)
        except Exception as e:  # noqa: BLE001
            p["status"] = "failed"
            p.pop("_queued", None)
            self.open.pop(p["id"], None)
            self.brain.track.pop(p["id"], None)
            await self._order("real", p["id"], "buy", p["mint"], sol_in, 0, None, sig, "failed", str(e)[:200], "settle")
            await self.alerts.send("info", f"⚠️ Copy buy failed · ${p.get('symbol') or p['mint'][:6]}", str(e)[:200], token=p["mint"])
        await self._persist(p)
        await self.resync()
        await self.publish()

    async def _complete_fill(self, p: dict[str, Any]) -> None:
        """A demo order lands now: fill it on the market as it is at this moment (same SOL in, different tokens)."""
        p.pop("fill_at", None)
        mkt = self.prices.market(p["mint"])
        if not mkt or not p.get("curve_s") or p["tokens_left"] != p["tokens"]:
            return
        k, v, _ = mkt
        tokens = curve.tokens_for(v, p["curve_s"], k)
        if tokens > 0:
            px = self.prices.get(p["mint"])["px"]
            p.update(tokens=tokens, tokens_left=tokens, entry_price_sol=p["sol_in"] / tokens, peak_price_sol=px, last_price_sol=px)
            await self._persist(p)

    def mark(self, p: dict[str, Any]) -> float | None:
        """What the copy is worth per token if sold now (our own SOL still in the market counted, as on chain)."""
        e = self.prices.get(p["mint"])
        if not e or p["tokens_left"] <= 0:
            return e["px"] if e else None
        mkt = self.prices.market(p["mint"])
        if not mkt:
            return e["px"]
        k, v, _ = mkt
        if p["mode"] == "real":
            return curve.liquidation_px(v, 0.0, p["tokens_left"], k)
        if p.get("curve_s") is None:
            p["curve_s"] = max(0.0, p["sol_in"] - self.c["exec"]["priority_fee_sol"]) * 0.985 * p["tokens_left"] / max(1e-12, p["tokens"])
        return curve.liquidation_px(max(v * 0.5, v + p["curve_s"]), 0.0, p["tokens_left"], k)

    def _queue_sell(self, p: dict[str, Any], frac: float, reason: str) -> None:
        q = p.get("_queued")
        keep = (1 - (q[0] if q else 0.0)) * (1 - frac)                           # two queued halves = sell three quarters
        p["_queued"] = (1.0 if frac >= 0.999 else 1 - keep, reason)
        self.stats["sells_queued"] += 1

    def _run_queued(self, p: dict[str, Any]) -> None:
        q = p.pop("_queued", None)
        if q and p["status"] == "open" and p["tokens_left"] > 0:
            asyncio.get_running_loop().create_task(self.sell(p, q[0], q[1]))

    async def sell(self, p: dict[str, Any], frac: float, reason: str) -> bool:
        """Sell `frac` of what's left now. Returns True when it had to wait (buy still landing / a sell already going out):
        then it goes out the moment that finishes."""
        if p["tokens_left"] <= 0 and p["status"] != "pending":
            return False
        if p["status"] == "pending" or p["id"] in self.busy:
            self._queue_sell(p, frac, reason)
            return True
        if p.get("fill_at"):
            await self._complete_fill(p)
        self.busy.add(p["id"])
        try:
            qty = p["tokens_left"] if frac >= 0.999 else p["tokens_left"] * frac
            e = self.prices.get(p["mint"])
            px = (e["px"] if e else None) or p["last_price_sol"] or p["entry_price_sol"]
            prio, sig, t0 = self.c["exec"]["priority_fee_sol"], None, time.time()
            if p["mode"] == "real":
                lightning = p["meta"].get("route") == "lightning"            # tokens sit where they were bought: sell the same way
                seller = self.wallet.lightning_sell if lightning else self.wallet.fast_sell
                res = await seller(p["mint"], qty, frac >= 0.999, self.c["exec"]["slippage_pct"], prio)
                sig = res["sig"]
                got = await self._settle_sell(sig, qty, px, lightning)
            else:
                mkt = self.prices.market(p["mint"])
                cs = p.get("curve_s")
                if mkt and cs is not None:
                    k, v, fee = mkt
                    gross = curve.sol_for(max(v * 0.5, v + cs), qty, k)
                    p["curve_s"] = cs - gross
                    got = max(0.0, gross * (1 - fee) - prio)
                else:
                    got = max(0.0, qty * (px or 0) * 0.985 * 0.98 - prio)
                await self._demo_add(got)
            p["tokens_left"] = max(0.0, p["tokens_left"] - qty)
            p["sol_out"] += got
            mk = self.prices.market(p["mint"])
            p["meta"]["fees_out"] = p["meta"].get("fees_out", 0.0) + prio + got * (mk[2] if mk else 0.015 if p["mode"] != "real" else 0.01)
            p["meta"]["sold_tok"] = p["meta"].get("sold_tok", 0.0) + qty
            closing = p["tokens_left"] <= p["tokens"] * 0.001
            await self._order(p["mode"], p["id"], "sell", p["mint"], got, qty, px, sig, "filled", None, reason, (time.time() - t0) * 1000)
            if closing:
                p.update(status="closed", exit_reason=reason, closed=time.time(), pnl_sol=p["sol_out"] - p["sol_in"])
                p["meta"]["attr"] = attribution(p)
                self.open.pop(p["id"], None)
                net = p["sol_out"] / p["sol_in"] - 1 if p["sol_in"] else 0.0
                self.brain.close(p["id"], net, p["pnl_sol"])
                self._brain_dirty = self._brain_dirty or time.time()
                self.note("close", f"{'🟢' if net > 0 else '🔴'} {self.label(p['wallet'])} · ${p.get('symbol') or p['mint'][:6]} closed "
                                   f"{net * 100:+.1f}% (◎{p['pnl_sol']:+.3f}) — {reason}", p["wallet"])
                await self.resync()
            await self._persist(p)
            if p["mode"] == "real":
                await self.alerts.send("exit", f"🪞 {'CLOSED' if closing else 'SOLD'} ${p.get('symbol') or p['mint'][:6]} — {reason}",
                                       f"◎{got:.3f} back" + (f" · PnL ◎{p['pnl_sol']:+.3f}" if closing else ""), token=p["mint"],
                                       dedupe=f"copy:sell:{sig}", ttl=86400)
        except (TradeError, Exception) as e:  # noqa: BLE001
            self.stats["errors"] += 1
            self.stats["last_error"] = f"sell {p.get('symbol') or p['mint'][:6]}: {e}"[:200]
            await self._order(p["mode"], p["id"], "sell", p["mint"], 0, 0, None, None, "failed", str(e)[:200], reason)
        finally:
            self.busy.discard(p["id"])
            self._run_queued(p)
            await self.publish()
        return False

    async def _settle_sell(self, sig: str, qty: float, px: float | None, payer: bool = False) -> float:
        try:
            got = await self.wallet.settle(sig, payer=payer) if payer else await self.wallet.settle(sig)
            return got["sol"]
        except Exception:  # noqa: BLE001 - confirmed later or not readable: book the estimate, the wallet balance is the truth
            return qty * (px or 0) * 0.97

    # ---------------- exits ----------------
    async def _on_price(self, mint: str) -> None:
        if any(p["mint"] == mint for p in self.open.values()):
            await self.manage(mint)

    async def manage(self, only: str | None = None) -> None:
        async with self.lock:
            now = time.time()
            ex = self.c["exits"]
            for p in list(self.open.values()):
                if only and p["mint"] != only:
                    continue
                if p.get("fill_at"):
                    if now < p["fill_at"]:
                        continue
                    await self._complete_fill(p)
                if p["status"] != "open" or p["id"] in self.busy or p.get("_exiting"):
                    continue
                px = self.mark(p)
                if not px:
                    continue
                p["last_price_sol"] = px
                p["peak_price_sol"] = max(p["peak_price_sol"] or px, px)
                x = px / p["entry_price_sol"] if p["entry_price_sol"] else 1.0
                peak_x = p["peak_price_sol"] / p["entry_price_sol"] if p["entry_price_sol"] else 1.0
                self.brain.step(p["id"], x)
                stop = ex["stop_loss_pct"] / 100
                tp = ex["take_profit_pct"] / 100 if ex["take_profit_pct"] else None
                if ex["early_exit_pct"]:
                    ls = self.brain.leader_stats(p["wallet"])
                    if ls["n"] >= 5 and ls["median_mult"] > 1.02:
                        early = (ls["median_mult"] - 1) * ex["early_exit_pct"] / 100
                        tp = min(tp, early) if tp else early
                arm, trail = (0.2, ex["trailing_pct"] / 100) if ex["trailing_pct"] else (None, None)
                reason = None
                if stop and x <= 1 - stop:
                    reason = f"stop −{stop * 100:.0f}%"
                elif tp and x >= 1 + tp:
                    reason = f"take profit +{tp * 100:.0f}%"
                elif trail and peak_x >= 1 + arm and x <= peak_x * (1 - trail):
                    reason = f"trailing stop ({peak_x:.2f}× peak)"
                elif ex["max_hold_min"] and now - p["opened"] > ex["max_hold_min"] * 60:
                    reason = f"held {ex['max_hold_min']:.0f} min"
                if reason:
                    p["_exiting"] = True                                 # one exit per position, however many ticks arrive
                    asyncio.get_running_loop().create_task(self._exit(p, reason))
            self._pub_pending = True

    async def _exit(self, p: dict[str, Any], reason: str) -> None:
        try:
            await self.sell(p, 1.0, reason)
        finally:
            p.pop("_exiting", None)

    # ---------------- records ----------------
    async def _persist(self, p: dict[str, Any]) -> None:
        await self.db.exec("UPDATE copy_positions SET symbol=?, entry_price_sol=?, sol_in=?, tokens=?, tokens_left=?, sol_out=?, peak_price_sol=?, "
                           "last_price_sol=?, status=?, closed=?, exit_reason=?, pnl_sol=?, curve_s=?, meta_json=? WHERE id=?",
                           (p.get("symbol"), p["entry_price_sol"], p["sol_in"], p["tokens"], p["tokens_left"], p["sol_out"], p["peak_price_sol"],
                            p["last_price_sol"], p["status"], p.get("closed"), p.get("exit_reason"), p.get("pnl_sol"), p.get("curve_s"),
                            json.dumps(p.get("meta") or {}), p["id"]))

    async def _order(self, mode: str, pid: int | None, side: str, mint: str, sol: float, tokens: float, px: float | None, sig: str | None,
                     status: str, error: str | None, reason: str, latency_ms: float | None = None) -> None:
        await self.db.exec("INSERT INTO copy_orders (ts, mode, position_id, side, mint, symbol, sol, tokens, price_sol, sig, status, error, reason, latency_ms) "
                           "VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)", (time.time(), mode, pid, side, mint, self.symbols.get(mint), sol, tokens, px, sig,
                                                                    status, error, reason, latency_ms))

    def note(self, kind: str, text: str, wallet: str | None = None) -> None:
        self.brain.log.appendleft({"ts": time.time(), "wallet": wallet, "kind": kind, "text": text})

    def _name(self, mint: str) -> None:
        if mint not in self.symbols:
            self.symbols[mint] = ""
            asyncio.get_running_loop().create_task(self._fetch_symbol(mint))

    async def _fetch_symbol(self, mint: str) -> None:
        try:
            r = await self.prices.client.get(os.environ.get("JUPITER_TOKENS_URL", "https://lite-api.jup.ag/tokens/v2/search"), params={"query": mint})
            rows = r.json() if r.status_code == 200 else []
            sym = next((x.get("symbol") for x in rows or [] if x.get("id") == mint), None)
        except Exception:  # noqa: BLE001
            sym = None
        if sym:
            self.symbols[mint] = sym
            for p in self.open.values():
                if p["mint"] == mint and not p.get("symbol"):
                    p["symbol"] = sym
                    await self._persist(p)
            await self.db.exec("UPDATE copy_trades SET symbol=? WHERE mint=? AND symbol IS NULL", (sym, mint))

    async def today_pnl(self, mode: str) -> float:
        start = time.time() - time.time() % 86400
        r = await self.db.one("SELECT COALESCE(SUM(pnl_sol),0) p FROM copy_positions WHERE mode=? AND status='closed' AND closed>=?", (mode, start))
        return float((r or {}).get("p") or 0)

    async def equity(self, mode: str) -> float:
        held = sum(p["tokens_left"] * (p["last_price_sol"] or 0) for p in self.open.values() if p["mode"] == mode)
        if mode == "demo":
            cash = await self.demo_balance()
        elif self.route() == "lightning":
            cash = self.wallet.lightning_sol[1]
        else:
            cash = self.wallet.sol_cached[1] if self.wallet else 0.0
        return cash + held

    async def equity_tick(self) -> None:
        if self.c["mode"] in ("demo", "real"):
            await self.db.exec("INSERT INTO copy_equity (ts, mode, equity) VALUES (?,?,?)", (time.time(), self.c["mode"], await self.equity(self.c["mode"])))

    async def panic(self) -> int:
        self.c["mode"] = "off"
        await self.cfg.kv_set("copy:cfg", self.c)
        n = 0
        for p in list(self.open.values()):
            await self.sell(p, 1.0, "panic: sell everything")
            n += 1
        return n

    # ---------------- what the page shows ----------------
    async def publish(self, force: bool = False) -> None:
        now = time.time()
        if not force and now - self._pub < 0.3:
            self._pub_pending = True
            return
        self._pub, self._pub_pending = now, False
        await hub.publish("copy", await self.snapshot(light=True))

    def _pos_row(self, p: dict[str, Any]) -> dict[str, Any]:
        x = (p["last_price_sol"] / p["entry_price_sol"]) if p.get("entry_price_sol") and p.get("last_price_sol") else None
        value = p["tokens_left"] * (p["last_price_sol"] or 0)
        return {"id": p["id"], "mode": p["mode"], "wallet": p["wallet"], "label": self.label(p["wallet"]), "mint": p["mint"],
                "symbol": p.get("symbol") or self.symbols.get(p["mint"]) or None, "opened": p["opened"], "sol_in": round(p["sol_in"], 5),
                "sol_out": round(p["sol_out"], 5), "x": round(x, 3) if x else None, "value_sol": round(value, 5),
                "pnl_sol": round(p["sol_out"] + value - p["sol_in"], 5), "status": p["status"],
                "slip_pct": round(p["meta"].get("slip", 0) * 100, 1), "adds": p["meta"].get("adds", 0),
                "pending": bool(p.get("fill_at")) or p["status"] == "pending", "route": p["meta"].get("route"),
                "sell_queued": bool(p.get("_queued")), "leader_holds": self.leader_pos.get((p["wallet"], p["mint"]))}

    async def snapshot(self, light: bool = False) -> dict[str, Any]:
        lat = sorted(self.stats["detect_to_order_ms"])
        out: dict[str, Any] = {
            "mode": self.c["mode"], "open": sorted((self._pos_row(p) for p in self.open.values()), key=lambda r: -r["opened"]),
            "demo_balance": round(await self.demo_balance(), 4), "feed": list(self.feed)[:60],
            "stats": {**{k: v for k, v in self.stats.items() if k != "detect_to_order_ms"},
                      "detect_to_order_ms_p50": round(lat[len(lat) // 2]) if lat else None,
                      "detect_to_order_ms_p90": round(lat[int(len(lat) * 0.9)]) if lat else None},
            "watch": {"chain": self.chain.snapshot(), "pumpportal": self.pump.snapshot(), "helius_tx": self.htx.snapshot(),
                      "wallets": sum(1 for w in self.wallets.values() if w.get("enabled"))},
            "route": self.route(), "speed": self.speed(),
            "jito": getattr(self.wallet, "jito_stats", None),
        }
        if light:
            return out
        closed = await self.db.all("SELECT * FROM copy_positions WHERE status='closed' ORDER BY closed DESC LIMIT 40")
        for r in closed:
            r["label"] = self.label(r["wallet"])
            r["pnl_pct"] = round((r["sol_out"] / r["sol_in"] - 1) * 100, 1) if r["sol_in"] else None
            r.pop("meta_json", None)
        tot = {}
        for m in ("demo", "real"):
            r = await self.db.one("SELECT COUNT(*) n, SUM(pnl_sol>0) w, COALESCE(SUM(pnl_sol),0) p FROM copy_positions WHERE mode=? AND status='closed'", (m,))
            tot[m] = {"closed": r["n"], "win_pct": round((r["w"] or 0) / r["n"] * 100) if r["n"] else None, "pnl_sol": round(r["p"], 4),
                      "today_sol": round(await self.today_pnl(m), 4)}
        eq = await self.db.all("SELECT ts, equity FROM copy_equity WHERE mode=? ORDER BY ts DESC LIMIT 500", (self.c["mode"] if self.c["mode"] != "off" else "demo",))
        out.update(closed=closed, totals=tot, equity=list(reversed(eq)), settings=self.c, defaults=DEFAULT, real_phrase=REAL_PHRASE,
                   wallets=[{**w, "label_or_short": self.label(a), "sol": round(self.leader_sol[a][1], 3) if a in self.leader_sol else None}
                            for a, w in self.wallets.items()],
                   equity_now=round(await self.equity(self.c["mode"] if self.c["mode"] != "off" else "demo"), 4))
        return out
