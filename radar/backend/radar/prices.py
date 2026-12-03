"""Live prices for the coins the copy trader touches.

Freshest source wins: the leader's own trade (exact curve state right after it), live trade events for held coins (chain
websocket / PumpPortal), and Jupiter's price API every 2 s as the catch-all (graduated coins, any DEX). Prices are SOL per
token; on the pump.fun curve the market cap in SOL is price × 1e9 and the curve reserves follow from it (curve.py).
"""
from __future__ import annotations

import asyncio
import logging
import os
import time
from typing import Any, Awaitable, Callable

import httpx

from . import curve
from .health import Health, register

log = logging.getLogger("radar.prices")
jup_health = register(Health("jupiter_price", "rest", "Jupiter price API (prices for held coins on any DEX)"))
jup_health.stale_after = 120
WSOL = "So11111111111111111111111111111111111111112"


class Prices:
    def __init__(self) -> None:
        self.p: dict[str, dict[str, Any]] = {}          # mint -> {px, mcap, vsol, grad, ts, src}
        self.graduated: set[str] = set()
        self.watch: set[str] = set()                    # held coins: polled on Jupiter, subscribed on the websocket
        self.sol_usd: float | None = None
        self.listeners: list[Callable[[str], Awaitable[None]]] = []
        self.client = httpx.AsyncClient(timeout=6)

    async def update(self, u: dict[str, Any]) -> None:
        """A trade-derived price (mcap in SOL, curve SOL when known)."""
        mint, mc = u.get("mint"), u.get("mcap_sol")
        if not mint or not mc:
            return
        vsol = u.get("vsol")
        pool = (u.get("pool") or "").lower()
        if pool and pool not in ("pump", "bonding_curve", "auto"):
            self.graduated.add(mint)
        cur = self.p.get(mint)
        ts = u.get("ts") or time.time()
        if cur and cur["ts"] > ts:
            return
        self.p[mint] = {"px": mc / 1e9, "mcap": mc, "vsol": vsol, "grad": mint in self.graduated or (vsol is None and u.get("src") != "chain"),
                        "ts": ts, "src": u.get("src") or "trade"}
        if mint in self.watch:
            for fn in self.listeners:
                await fn(mint)

    def set_px(self, mint: str, px: float, src: str, grad: bool | None = None) -> None:
        g = (mint in self.graduated) if grad is None else grad
        self.p[mint] = {"px": px, "mcap": px * 1e9, "vsol": None, "grad": g, "ts": time.time(), "src": src}

    async def migrated(self, mint: str) -> None:
        self.graduated.add(mint)
        if mint in self.p:
            self.p[mint]["grad"] = True

    def get(self, mint: str) -> dict[str, Any] | None:
        return self.p.get(mint)

    def market(self, mint: str) -> tuple[float, float, float] | None:
        """(k, SOL-side reserve, fee) of the market this coin trades in now (bonding curve or PumpSwap pool)."""
        e = self.p.get(mint)
        if not e:
            return None
        return curve.pool(e["mcap"], bool(e.get("grad")) or mint in self.graduated)

    async def poll_loop(self) -> None:
        """Jupiter every 2 s for held coins (+ SOL/USD): the backstop when no trade event has priced a coin lately."""
        base = os.environ.get("JUPITER_PRICE_URL", "https://lite-api.jup.ag/price/v3")
        while True:
            await asyncio.sleep(2.0)
            stale = [m for m in self.watch if not self.p.get(m) or time.time() - self.p[m]["ts"] > 4]
            ids = [WSOL] + stale[:49]
            try:
                r = await self.client.get(base, params={"ids": ",".join(ids)})
                if r.status_code != 200:
                    jup_health.fail(f"HTTP {r.status_code}")
                    continue
                data = r.json() or {}
                sol = (data.get(WSOL) or {}).get("usdPrice")
                if sol:
                    self.sol_usd = float(sol)
                for m in stale:
                    usd = (data.get(m) or {}).get("usdPrice")
                    if usd and self.sol_usd:
                        prev = self.p.get(m)
                        self.set_px(m, float(usd) / self.sol_usd, "jupiter")
                        if prev is None or abs(prev["px"] - self.p[m]["px"]) > 1e-15:
                            for fn in self.listeners:
                                await fn(m)
                jup_health.ok()
            except (httpx.HTTPError, ValueError) as e:
                jup_health.fail(f"{type(e).__name__}: {e}")
