"""The copy engine: mirror buys (sized by the brains), mirror sells by fraction, safety exits, real-money guards."""
import asyncio
import time

import pytest

from radar import curve
from radar.cfg import Config
from radar.copytrader import CopyTrader
from radar.db import DB

W = "Leader" + "9" * 38
M = "MemeMint" + "1" * 36


class Alerts:
    def __init__(self):
        self.sent = []

    async def send(self, kind, title, body="", **kw):
        self.sent.append((kind, title))


class FakeWallet:
    """The real-money path without a chain: send returns at once, settle reports what 'filled'."""
    def __init__(self):
        self.sol_cached = (time.time(), 50.0)
        self.bought, self.sold = [], []
        self.lightning_key, self.lightning_pub, self.lightning_sol = None, None, (0.0, 0.0)
        self.lbought, self.lsold, self.settled = [], [], []

    async def lightning_buy(self, mint, sol, slip, prio):
        self.lbought.append((mint, sol))
        return {"sig": f"BUYL{len(self.lbought)}", "route": "lightning"}

    async def lightning_sell(self, mint, tokens, all_, slip, prio):
        self.lsold.append((mint, tokens, all_))
        return {"sig": f"SELLL{len(self.lsold)}", "route": "lightning"}

    async def refresh_lightning(self):
        return None

    async def warm(self):
        return None

    async def pubkey(self):
        return "Trade" + "w" * 39

    async def refresh_balance(self):
        return 50.0

    async def _kp(self):
        return None

    async def fast_buy(self, mint, sol, slip, prio):
        self.bought.append((mint, sol))
        return {"sig": f"BUY{len(self.bought)}", "route": "pumpportal"}

    async def fast_sell(self, mint, tokens, all_, slip, prio):
        self.sold.append((mint, tokens, all_))
        return {"sig": f"SELL{len(self.sold)}", "route": "pumpportal"}

    async def settle(self, sig, payer=False):
        self.settled.append((sig, payer))
        await asyncio.sleep(0.03)                                       # confirmation takes a moment
        return {"tokens": 1_000_000.0, "sol": 0.25} if sig.startswith("BUY") else {"tokens": 1_000_000.0, "sol": 0.4}


async def make(tmp_path, wallet=None):
    db = DB(tmp_path / "c.db")
    await db.open()
    ct = CopyTrader(db, Config(db), wallet or FakeWallet(), Alerts())
    ct.fill_latency = 0.0
    ct._name = lambda mint: None                                    # no token-name lookups in tests
    await ct.load()
    await ct.add_wallet(W, "whale")
    return ct, db


def leader_trade(side: str, sol: float, v_before: float, sig: str, mint: str = M, wallet: str = W) -> dict:
    """A pump.fun trade by the leader that moves the curve from v_before by `sol`."""
    if side == "buy":
        tokens = curve.tokens_for(v_before, sol * 0.99)
        v_after = v_before + sol * 0.99
    else:
        v_after = v_before - sol
        tokens = curve.K / v_after - curve.K / v_before
    return {"wallet": wallet, "sig": sig, "mint": mint, "side": side, "sol": sol, "tokens": tokens, "vsol": v_after,
            "mcap_sol": v_after * v_after * 1e9 / curve.K, "price_sol": v_after * v_after / curve.K, "source": "chain",
            "detected": time.time(), "pool": "pump"}


def test_demo_copy_mirrors_buys_and_sells_by_fraction_and_teaches_the_brain(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        bal0 = await ct.demo_balance()
        buy = leader_trade("buy", 1.0, 32.0, "S1")
        await ct.on_leader_trade(buy)
        assert len(ct.open) == 1
        p = next(iter(ct.open.values()))
        assert p["mode"] == "demo" and p["wallet"] == W and p["tokens"] > 0 and ct.feed[0]["action"].startswith("copied")
        assert await ct.demo_balance() < bal0 - 0.4                     # ◎0.5 base copy (trust 0.5, no history: ×1)
        await ct.on_leader_trade(dict(buy))                             # the other path reports the same trade: ignored
        assert len(ct.open) == 1 and ct.stats["leader_trades"] == 1
        half = dict(leader_trade("sell", 0.5, 32.99, "S2"), tokens=buy["tokens"] / 2)
        await ct.on_leader_trade(half)
        assert p["status"] == "open" and abs(p["tokens_left"] - p["tokens"] / 2) < p["tokens"] * 0.01
        assert "they sold 50%" in ct.feed[0]["action"]
        rest = dict(leader_trade("sell", 0.5, 32.5, "S3"), tokens=buy["tokens"] / 2)
        await ct.on_leader_trade(rest)
        assert p["status"] == "closed" and not ct.open and "mirrored" in p["exit_reason"]
        st = ct.brain.get(W)
        assert st["n"] == 1 and sum(v[0] for v in st["plays"].values()) == 5       # every exit playbook learned from the path
        snap = await ct.snapshot()
        assert snap["totals"]["demo"]["closed"] == 1 and snap["closed"][0]["label"] == "whale"
        await db.close()
    asyncio.run(run())


def test_it_skips_what_it_should(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.on_leader_trade(leader_trade("buy", 1.0, 32.0, "A1"))
        assert not ct.open and ct.feed[0]["action"].startswith("watching")          # copying off: watch only
        await ct.set_mode("demo")
        await ct.on_leader_trade(leader_trade("buy", 0.01, 33.0, "A2"))
        assert not ct.open and "minimum" in ct.feed[0]["action"]
        await ct.on_leader_trade(leader_trade("buy", 25.0, 30.0, "A3"))             # their own 25 SOL buy moved the curve ~70%
        assert not ct.open and "too late" in ct.feed[0]["action"]
        await ct.on_leader_trade(leader_trade("buy", 1.0, 40.0, "A4", wallet="Stranger" + "4" * 36))
        assert not ct.open                                                           # not a wallet we follow
        await db.close()
    asyncio.run(run())


def test_stop_loss_and_add_on_buys(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        await ct.on_leader_trade(leader_trade("buy", 1.0, 35.0, "B1"))
        p = next(iter(ct.open.values()))
        sol0 = p["sol_in"]
        await ct.on_leader_trade(leader_trade("buy", 1.0, 36.0, "B2"))             # their add-on: we add half a copy
        assert len(ct.open) == 1 and p["meta"]["adds"] == 1 and p["sol_in"] > sol0
        await ct.prices.update({"mint": M, "mcap_sol": 33.0 ** 2 * 1e9 / curve.K * 0.4, "vsol": None, "src": "chain", "ts": time.time() + 1})
        await ct.manage()
        await asyncio.sleep(0.05)
        assert p["status"] == "closed" and p["exit_reason"].startswith("stop")
        await db.close()
    asyncio.run(run())


def test_real_mode_is_guarded_and_sends_fast(tmp_path):
    async def run():
        fw = FakeWallet()
        ct, db = await make(tmp_path, fw)
        with pytest.raises(ValueError):
            await ct.set_mode("real")                                   # site not locked, no password, no phrase
        ct.c["mode"] = "real"                                           # (as if every guard had been passed)
        await ct.on_leader_trade(leader_trade("buy", 1.0, 34.0, "R1"))
        p = next(iter(ct.open.values()))
        assert fw.bought and p["status"] == "pending" and p["buy_sig"] == "BUY1"
        assert ct.c["max_buy_sol_hard"] >= fw.bought[0][1]              # never above the real-money hard cap
        for _ in range(20):
            await asyncio.sleep(0.01)
            if p["status"] == "open":
                break
        assert p["status"] == "open" and p["tokens"] == 1_000_000.0     # the chain's fill, not the estimate
        await ct.on_leader_trade(dict(leader_trade("sell", 1.0, 34.99, "R2"), tokens=10 ** 12))
        for _ in range(50):                                             # one sell (mirror or stop, whichever got there first)
            await asyncio.sleep(0.01)
            if p["status"] == "closed":
                break
        assert len(fw.sold) == 1 and fw.sold[0][2] and p["status"] == "closed"
        assert any(k == "buy" for k, _ in ct.alerts.sent) and any(k == "exit" for k, _ in ct.alerts.sent)
        await db.close()
    asyncio.run(run())


def test_wallets_and_settings_round_trip(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        with pytest.raises(ValueError):
            await ct.add_wallet("not-an-address")
        await ct.add_wallet(W, "renamed", 0.2, False)
        assert ct.wallets[W]["label"] == "renamed" and ct.wallets[W]["size_sol"] == 0.2 and not ct.wallets[W]["enabled"]
        c = await ct.save({"size_sol": 9999, "exits": {"stop_loss_pct": 20}, "mode": "real"})
        assert c["size_sol"] == 100 and c["exits"]["stop_loss_pct"] == 20 and c["mode"] == "off"   # clamped; mode can't sneak in
        ct2 = CopyTrader(db, Config(db), FakeWallet(), Alerts())
        await ct2.load()
        assert ct2.c["exits"]["stop_loss_pct"] == 20 and W in ct2.wallets
        await ct.remove_wallet(W)
        assert W not in ct.wallets
        await db.close()
    asyncio.run(run())


def test_lightning_is_used_when_a_pumpportal_key_is_set_and_sells_go_the_same_way(tmp_path):
    async def run():
        fw = FakeWallet()
        fw.lightning_key = "k" * 40
        ct, db = await make(tmp_path, fw)
        assert ct.route() == "lightning"
        ct.c["mode"] = "real"
        await ct.on_leader_trade(leader_trade("buy", 1.0, 34.0, "L1"))
        p = next(iter(ct.open.values()))
        assert fw.lbought and not fw.bought and p["meta"]["route"] == "lightning"
        for _ in range(20):
            await asyncio.sleep(0.01)
            if p["status"] == "open":
                break
        assert ("BUYL1", True) in fw.settled                           # settled from PumpPortal's wallet (the fee payer)
        fw.lightning_key = None                                         # even if the key were removed, the tokens sit in that wallet:
        p["meta"]["route"] = "lightning"                                # the copy still sells through Lightning
        await ct.on_leader_trade(dict(leader_trade("sell", 1.0, 34.99, "L2"), tokens=10 ** 12))
        for _ in range(50):
            await asyncio.sleep(0.01)
            if p["status"] == "closed":
                break
        assert fw.lsold and not fw.sold and p["status"] == "closed"
        await ct.save({"exec": {"route": "local"}})
        assert ct.route() == "local"
        await db.close()
    asyncio.run(run())
