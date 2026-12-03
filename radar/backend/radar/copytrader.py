"""The copy trader: mirror the wallets you follow — fast, sized by what copying each of them has actually earned.

  their buy   → the brains judge it (trust, how late we are, how big they went) → copy it at once: demo fills on the exact
                bonding-curve / PumpSwap maths ~0.8 s later (like a real transaction landing); real sends a signed
                transaction straight away and reads the exact fill back from the chain afterwards.
  their sell  → we sell the same FRACTION of our copy (they sell half their bag → we sell half ours).
  every tick  → the wallet's learned exit playbook and your safety limits (stop, take-profit, trailing, max hold) run on
                live prices; every closed copy teaches the brains.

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
from .copybrain import PLAYS, CopyBrain
from .hub import hub
from .prices import Prices
from .solwallet import TradeError
from .watcher import ChainWatcher, Endpoints, PumpWatch, Seen

log = logging.getLogger("radar.copy")
SUPPLY = 1e9
REAL_PHRASE = "I UNDERSTAND THIS USES REAL MONEY"
DEMO_START = float(os.environ.get("COPY_DEMO_START_SOL", "100"))
ADDR = re.compile(r"[1-9A-HJ-NP-Za-km-z]{32,44}")
DEFAULT: dict[str, Any] = {
    "mode": "off",                      # off | demo | real
    "size_sol": 0.5,                    # base copy size (a wallet can override it)
    "size_mode": "brain",               # brain (base × what the wallet has earned × their conviction) | fixed | ratio
    "ratio": 0.1,                       # size_mode ratio: copy this fraction of the wallet's own buy
    "max_buy_sol": 5.0,                 # cap per copy (demo and real)
    "max_buy_sol_hard": 1.0,            # REAL money hard cap per copy
    "min_leader_sol": 0.05,             # ignore dust buys
    "max_chase_pct": 35,                # skip when the price already ran this far past their fill
    "max_open": 40,
    "max_per_wallet": 10,
    "copy_adds": True,                  # copy their add-on buys into the same position (half size, at most twice)
    "learn_sizing": True,
    "daily_loss_limit_sol": 0.0,        # real money: stop copying for the day after losing this much (0 = off)
    "exits": {"brain": True, "mirror": True, "stop_loss_pct": 45, "take_profit_pct": 0, "trailing_pct": 0, "max_hold_min": 0},
    "exec": {"slippage_pct": 25, "priority_fee_sol": 0.001,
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
    c["size_mode"] = c["size_mode"] if c["size_mode"] in ("brain", "fixed", "ratio") else "brain"
    for k, lo, hi in (("size_sol", 0.001, 100), ("ratio", 0.001, 10), ("max_buy_sol", 0.001, 500), ("max_buy_sol_hard", 0.001, 50),
                      ("min_leader_sol", 0, 1000), ("max_chase_pct", 1, 500), ("max_open", 1, 200), ("max_per_wallet", 1, 100),
                      ("daily_loss_limit_sol", 0, 1000)):
        c[k] = max(lo, min(hi, float(c[k])))
    c["max_open"], c["max_per_wallet"] = int(c["max_open"]), int(c["max_per_wallet"])
    e = c["exits"]
    for k, lo, hi in (("stop_loss_pct", 1, 95), ("take_profit_pct", 0, 5000), ("trailing_pct", 0, 95), ("max_hold_min", 0, 100000)):
        e[k] = max(lo, min(hi, float(e[k])))
    x = c["exec"]
    x["slippage_pct"] = max(1, min(99, float(x["slippage_pct"])))
    x["priority_fee_sol"] = max(0.0, min(0.05, float(x["priority_fee_sol"])))
    x["route"] = x["route"] if x["route"] in ("auto", "lightning", "local") else "auto"
    return c


class CopyTrader:
    def __init__(self, db: Any, cfg: Any, wallet: Any, alerts: Any, ep: Endpoints | None = None) -> None:
        self.db, self.cfg, self.wallet, self.alerts = db, cfg, wallet, alerts
        self.ep = ep or Endpoints()
        self.prices = Prices()
        self.brain = CopyBrain()
        self.chain = ChainWatcher(self.ep, self.on_leader_trade, self.prices.update)
        self.pump = PumpWatch(self.on_leader_trade, self.prices.update, self.prices.migrated)
        self.prices.listeners.append(self._on_price)
        self.seen = Seen()
        self.c: dict[str, Any] = copy.deepcopy(DEFAULT)
        self.wallets: dict[str, dict[str, Any]] = {}
        self.open: dict[int, dict[str, Any]] = {}
        self.leader_pos: dict[tuple[str, str], float] = {}
        self.feed: deque[dict[str, Any]] = deque(maxlen=150)
        self.symbols: dict[str, str] = {}
        self.busy: set[int] = set()
        self.lock = asyncio.Lock()
        self.fill_latency = float(os.environ.get("COPY_DEMO_LATENCY_S", "0.8") or 0)
        self.stats = {"leader_trades": 0, "copied": 0, "skipped": 0, "first": {"chain": 0, "chain-tx": 0, "pumpportal": 0},
                      "detect_to_order_ms": deque(maxlen=200), "errors": 0, "last_error": None}
        self._pub = 0.0
        self._pub_pending = False
        self._brain_dirty = 0.0

    # ---------------- lifecycle ----------------
    async def load(self) -> None:
        self.c = validate(merge(DEFAULT, await self.cfg.kv_get("copy:cfg") or {}))
        self.brain.restore(await self.cfg.kv_get("copy:brain"))
        for r in await self.db.all("SELECT * FROM copy_wallets"):
            self.wallets[r["address"]] = r
        for p in await self.db.all("SELECT * FROM copy_positions WHERE status IN ('open','pending')"):
            p = dict(p)
            p["meta"] = json.loads(p.get("meta_json") or "{}")
            self.open[p["id"]] = p
            self.brain.open(p["id"], p["wallet"], p.get("play") or "mirror_stop", float(p["meta"].get("slip", 0)))
            got = await self.db.one("SELECT COALESCE(SUM(CASE WHEN side='buy' THEN tokens ELSE -tokens END),0) t FROM copy_trades "
                                    "WHERE wallet=? AND mint=? AND ts>=?", (p["wallet"], p["mint"], p["opened"] - 3600))
            self.leader_pos[(p["wallet"], p["mint"])] = max(0.0, float((got or {}).get("t") or 0))
        await self.resync()

    async def run(self) -> None:
        """Background: the watcher, prices, the pumpportal stream, the safety-exit tick, balances and equity snapshots."""
        await self.load()
        tasks = [asyncio.create_task(self.chain.run()), asyncio.create_task(self.prices.poll_loop())]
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
        d = await self.cfg.kv_get("copy:demo") or {}
        if "balance" not in d:
            d = {"balance": DEMO_START, "start": DEMO_START, "started": time.time()}
            await self.cfg.kv_set("copy:demo", d)
        return float(d["balance"])

    async def _demo_add(self, delta: float) -> None:
        d = await self.cfg.kv_get("copy:demo") or {"balance": DEMO_START, "start": DEMO_START}
        d["balance"] = float(d.get("balance", DEMO_START)) + delta
        await self.cfg.kv_set("copy:demo", d)

    async def reset_demo(self) -> None:
        for p in [p for p in self.open.values() if p["mode"] == "demo"]:
            await self.sell(p, 1.0, "demo reset")
        await self.cfg.kv_set("copy:demo", {"balance": DEMO_START, "start": DEMO_START, "started": time.time()})

    # ---------------- their trades ----------------
    async def on_leader_trade(self, t: dict[str, Any]) -> None:
        sig = t.get("sig")
        if not sig or not t.get("mint") or not self.seen.add(sig):
            return                                                                # the other path saw it first
        w = self.wallets.get(t["wallet"])
        if not w:
            return
        now = time.time()
        self.stats["leader_trades"] += 1
        self.stats["first"][t.get("source", "chain")] = self.stats["first"].get(t.get("source", "chain"), 0) + 1
        if t.get("mcap_sol"):
            await self.prices.update({"mint": t["mint"], "mcap_sol": t["mcap_sol"], "vsol": t.get("vsol"), "src": "leader", "ts": now,
                                      "pool": t.get("pool")})
        key = (t["wallet"], t["mint"])
        before = self.leader_pos.get(key, 0.0)
        tokens = float(t.get("tokens") or 0)
        self.leader_pos[key] = before + tokens if t["side"] == "buy" else max(0.0, before - tokens)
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

    def _slip(self, t: dict[str, Any]) -> float:
        """How far the price has already run past the wallet's own fill (0.12 = we'd pay 12% more than they did)."""
        e = self.prices.get(t["mint"])
        ref = t.get("price_sol")
        if t.get("source") in ("chain", "pumpportal") and t.get("sol") and t.get("tokens"):
            ref = float(t["sol"]) / float(t["tokens"])                       # their average fill on the curve
        if not e or not ref:
            return 0.0
        return max(0.0, e["px"] / ref - 1)

    async def _copy_buy(self, t: dict[str, Any], w: dict[str, Any]) -> tuple[str, int | None]:
        c, mode = self.c, self.c["mode"]
        if mode == "off":
            return "watching (copying is off)", None
        if not w.get("enabled"):
            return "wallet paused", None
        lsol = float(t.get("sol") or 0)
        if lsol < c["min_leader_sol"]:
            return f"skipped: their buy ◎{lsol:.3f} is under the ◎{c['min_leader_sol']} minimum", None
        mine = [p for p in self.open.values() if p["mode"] == mode]
        holding = next((p for p in mine if p["wallet"] == t["wallet"] and p["mint"] == t["mint"]), None)
        if holding and (not c["copy_adds"] or holding["meta"].get("adds", 0) >= 2):
            return "already holding their earlier buy", None
        if not holding and len(mine) >= c["max_open"]:
            return f"skipped: {c['max_open']} copies already open", None
        if not holding and sum(1 for p in mine if p["wallet"] == t["wallet"]) >= c["max_per_wallet"]:
            return f"skipped: {c['max_per_wallet']} copies of this wallet already open", None
        if mode == "real" and c["daily_loss_limit_sol"] and -(await self.today_pnl("real")) >= c["daily_loss_limit_sol"]:
            return "skipped: daily loss limit hit", None
        slip = self._slip(t)
        d = self.brain.decide(t["wallet"], lsol, slip, c["max_chase_pct"] / 100, c["learn_sizing"])
        if not d["ok"]:
            self.stats["skipped"] += 1
            return f"skipped: {d['why']}", None
        base = float(w.get("size_sol") or c["size_sol"])
        size = {"brain": base * d["mult"], "fixed": base, "ratio": lsol * c["ratio"]}[c["size_mode"]]
        if d["probe"]:
            size = base * 0.3
        if holding:
            size *= 0.5
        size = min(size, c["max_buy_sol"], c["max_buy_sol_hard"] if mode == "real" else 1e9)
        if mode == "demo" and await self.demo_balance() < size + 0.002:
            return "skipped: demo balance too low", None
        if size < 0.001:
            return "skipped: size rounds to zero", None
        detected = t.get("detected") or time.time()
        p = await self.buy(t, size, mode, d, slip, holding)
        self.stats["detect_to_order_ms"].append((time.time() - detected) * 1000)
        self.stats["copied"] += 1
        what = "added to copy" if holding else "copied"
        return (f"{what} ◎{size:.3f} ({mode}) · trust {d['trust']:.2f}{' · probe' if d['probe'] else ''} · "
                f"{slip * 100:+.0f}% vs their fill · exit: {PLAYS[d['play']]['label']}"), p["id"]

    async def _mirror_sell(self, t: dict[str, Any], before: float, sold: float) -> tuple[str, int | None]:
        frac = 1.0 if before <= 0 else min(1.0, sold / before)
        if before > 0 and before - sold <= before * 0.05:
            frac = 1.0                                                           # dust left: they're out
        hit = [p for p in self.open.values() if p["wallet"] == t["wallet"] and p["mint"] == t["mint"]]
        if not hit:
            return f"they sold {frac * 100:.0f}% (we hold none)", None
        acted = []
        for p in hit:
            self.brain.leader_sold(p["id"], frac)
            ex = self.c["exits"]
            follow = ex["mirror"] and (not ex["brain"] or PLAYS.get(p.get("play") or "", {}).get("mirror", True))
            if follow:
                left = p["tokens_left"] * (1 - frac)
                f = 1.0 if frac >= 0.95 or left * (p["last_price_sol"] or 0) < 0.002 else frac
                await self.sell(p, f, f"mirrored their sell ({frac * 100:.0f}% of their bag)")
                acted.append(f"sold {f * 100:.0f}%")
        return (f"they sold {frac * 100:.0f}% → " + (", ".join(acted) if acted else "held (this wallet's exit style ignores their sells)")), hit[0]["id"]

    # ---------------- execution ----------------
    async def buy(self, t: dict[str, Any], size: float, mode: str, d: dict[str, Any], slip: float,
                  holding: dict[str, Any] | None = None) -> dict[str, Any]:
        mint, now = t["mint"], time.time()
        prio, slip_pct = self.c["exec"]["priority_fee_sol"], self.c["exec"]["slippage_pct"]
        mkt = self.prices.market(mint)
        e = self.prices.get(mint)
        px = e["px"] if e else (t.get("price_sol") or 0)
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
        else:
            await self._demo_add(-(size + prio))
            if mkt:
                k, v, fee = mkt
                curve_s = size * (1 - fee)
                tokens = curve.tokens_for(v, curve_s, k)
            elif px:
                tokens = size * 0.985 / (px * 1.02)
        sol_in = size + prio
        lat = (time.time() - t0) * 1000
        if holding:                                                          # an add-on buy: same position, more of it
            p = holding
            p["sol_in"] += sol_in
            p["tokens"] += tokens
            p["tokens_left"] += tokens
            p["curve_s"] = (p.get("curve_s") or 0) + (curve_s or 0) if curve_s is not None else p.get("curve_s")
            p["entry_price_sol"] = p["sol_in"] / p["tokens"] if p["tokens"] else p["entry_price_sol"]
            p["meta"]["adds"] = p["meta"].get("adds", 0) + 1
            await self._persist(p)
        else:
            meta = {"slip": round(slip, 4), "trust": d["trust"], "probe": d["probe"], "conviction": d["conviction"], "leader_sol": t.get("sol"),
                    "source": t.get("source"), "adds": 0, "route": route}
            pid = await self.db.exec(
                "INSERT INTO copy_positions (mode, wallet, mint, symbol, opened, entry_price_sol, leader_price_sol, sol_in, tokens, tokens_left, "
                "sol_out, peak_price_sol, last_price_sol, status, buy_sig, leader_sig, curve_s, play, meta_json) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (mode, t["wallet"], mint, self.symbols.get(mint), now, (sol_in / tokens) if tokens else px, t.get("price_sol"), sol_in, tokens,
                 tokens, 0.0, px, px, status, sig, t.get("sig"), curve_s, d["play"], json.dumps(meta)))
            p = {"id": pid, "mode": mode, "wallet": t["wallet"], "mint": mint, "symbol": self.symbols.get(mint), "opened": now,
                 "entry_price_sol": (sol_in / tokens) if tokens else px, "leader_price_sol": t.get("price_sol"), "sol_in": sol_in,
                 "tokens": tokens, "tokens_left": tokens, "sol_out": 0.0, "peak_price_sol": px, "last_price_sol": px, "status": status,
                 "buy_sig": sig, "leader_sig": t.get("sig"), "curve_s": curve_s, "play": d["play"], "meta": meta}
            self.open[pid] = p
            self.brain.open(pid, t["wallet"], d["play"], slip)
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
        except Exception as e:  # noqa: BLE001
            p["status"] = "failed"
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

    async def sell(self, p: dict[str, Any], frac: float, reason: str) -> None:
        if p["id"] in self.busy or p["tokens_left"] <= 0 or p["status"] == "pending":
            return
        if p.get("fill_at"):
            await self._complete_fill(p)
        self.busy.add(p["id"])
        try:
            qty = p["tokens_left"] if frac >= 0.999 else p["tokens_left"] * frac
            e = self.prices.get(p["mint"])
            px = e["px"] if e else p["last_price_sol"]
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
            closing = p["tokens_left"] <= p["tokens"] * 0.001
            await self._order(p["mode"], p["id"], "sell", p["mint"], got, qty, px, sig, "filled", None, reason, (time.time() - t0) * 1000)
            if closing:
                p.update(status="closed", exit_reason=reason, closed=time.time(), pnl_sol=p["sol_out"] - p["sol_in"])
                self.open.pop(p["id"], None)
                net = p["sol_out"] / p["sol_in"] - 1 if p["sol_in"] else 0.0
                msg = self.brain.close(p["id"], net, p["pnl_sol"], bool(p["meta"].get("probe")))
                self._brain_dirty = self._brain_dirty or time.time()
                self.note("close", f"{'🟢' if net > 0 else '🔴'} {self.label(p['wallet'])} · ${p.get('symbol') or p['mint'][:6]} closed "
                                   f"{net * 100:+.1f}% (◎{p['pnl_sol']:+.3f}) — {reason}" + (f" · {msg}" if msg else ""), p["wallet"])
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
            await self.publish()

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
                pb = PLAYS.get(p.get("play") or "") if ex["brain"] else None
                stop = ex["stop_loss_pct"] / 100
                if pb:
                    stop = min(stop, pb["stop"])
                tp = (pb or {}).get("tp") or (ex["take_profit_pct"] / 100 if ex["take_profit_pct"] else None)
                arm, trail = ((pb["arm"], pb["trail"]) if pb and pb.get("trail") else
                              (0.2, ex["trailing_pct"] / 100) if ex["trailing_pct"] else (None, None))
                reason = None
                if x <= 1 - stop:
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
                "pnl_sol": round(p["sol_out"] + value - p["sol_in"], 5), "status": p["status"], "play": p.get("play"),
                "play_label": PLAYS.get(p.get("play") or "", {}).get("label"), "slip_pct": round(p["meta"].get("slip", 0) * 100, 1),
                "adds": p["meta"].get("adds", 0), "pending": bool(p.get("fill_at")) or p["status"] == "pending", "route": p["meta"].get("route")}

    async def snapshot(self, light: bool = False) -> dict[str, Any]:
        lat = sorted(self.stats["detect_to_order_ms"])
        out: dict[str, Any] = {
            "mode": self.c["mode"], "open": sorted((self._pos_row(p) for p in self.open.values()), key=lambda r: -r["opened"]),
            "demo_balance": round(await self.demo_balance(), 4), "feed": list(self.feed)[:60],
            "stats": {**{k: v for k, v in self.stats.items() if k != "detect_to_order_ms"},
                      "detect_to_order_ms_p50": round(lat[len(lat) // 2]) if lat else None,
                      "detect_to_order_ms_p90": round(lat[int(len(lat) * 0.9)]) if lat else None},
            "watch": {"chain": self.chain.snapshot(), "pumpportal": self.pump.snapshot(), "wallets": sum(1 for w in self.wallets.values() if w.get("enabled"))},
            "route": self.route(),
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
                   wallets=[{**w, "label_or_short": self.label(a)} for a, w in self.wallets.items()],
                   equity_now=round(await self.equity(self.c["mode"] if self.c["mode"] != "off" else "demo"), 4))
        return out
