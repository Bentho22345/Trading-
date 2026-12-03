"""The copy engine: copy exactly — buys sized to the same share of your money, every sell mirrored at once (queued while a
buy is landing, caught by the balance check if a stream missed it), optional safety exits, real-money guards."""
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


def leader_trade(side: str, sol: float, v_before: float, sig: str, mint: str = M, wallet: str = W, bal: float | None = None) -> dict:
    """A pump.fun trade by the leader that moves the curve from v_before by `sol`."""
    if side == "buy":
        tokens = curve.tokens_for(v_before, sol * 0.99)
        v_after = v_before + sol * 0.99
    else:
        v_after = v_before - sol
        tokens = curve.K / v_after - curve.K / v_before
    return {"wallet": wallet, "sig": sig, "mint": mint, "side": side, "sol": sol, "tokens": tokens, "vsol": v_after,
            "mcap_sol": v_after * v_after * 1e9 / curve.K, "price_sol": v_after * v_after / curve.K, "source": "chain",
            "detected": time.time(), "pool": "pump", "wallet_sol_before": bal}


def test_demo_copy_matches_their_share_and_mirrors_every_sell_by_fraction(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        bal0 = await ct.demo_balance()                                  # ◎100 demo
        buy = leader_trade("buy", 1.0, 32.0, "S1", bal=20.0)            # they put 5% of their ◎20 in
        await ct.on_leader_trade(buy)
        assert len(ct.open) == 1
        p = next(iter(ct.open.values()))
        assert p["mode"] == "demo" and p["wallet"] == W and p["tokens"] > 0 and ct.feed[0]["action"].startswith("copied")
        assert "5.0% of their" in ct.feed[0]["action"]
        assert abs((bal0 - await ct.demo_balance()) - 5.0) < 0.01      # → 5% of our ◎100
        assert abs(ct.leader_sol[W][1] - 19.0) < 1e-9                   # their balance follows their trades
        await ct.on_leader_trade(dict(buy))                             # the other path reports the same trade: ignored
        assert len(ct.open) == 1 and ct.stats["leader_trades"] == 1
        half = dict(leader_trade("sell", 0.5, 32.99, "S2"), tokens=buy["tokens"] / 2)
        await ct.on_leader_trade(half)
        assert p["status"] == "open" and abs(p["tokens_left"] - p["tokens"] / 2) < p["tokens"] * 0.01
        assert "they sold 50.0%" in ct.feed[0]["action"]
        rest = dict(leader_trade("sell", 0.5, 32.5, "S3"), tokens=buy["tokens"] / 2)
        await ct.on_leader_trade(rest)
        assert p["status"] == "closed" and not ct.open and "mirrored" in p["exit_reason"]
        st = ct.brain.get(W)
        assert st["n"] == 1 and sum(v[0] for v in st["plays"].values()) == 5       # the record keeps score
        snap = await ct.snapshot()
        assert snap["totals"]["demo"]["closed"] == 1 and snap["closed"][0]["label"] == "whale"
        await db.close()
    asyncio.run(run())


def test_bankroll_limits_what_it_copies_with_and_unknown_balance_falls_back(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        await ct.save({"bankroll_sol": 2.0})
        await ct.on_leader_trade(leader_trade("buy", 5.0, 32.0, "K1", bal=10.0))   # half their money → half of our ◎2
        p = next(iter(ct.open.values()))
        assert abs(p["sol_in"] - 1.0 - ct.c["exec"]["priority_fee_sol"]) < 1e-6
        await ct.on_leader_trade(leader_trade("buy", 1.0, 40.0, "K2", mint="Other" + "2" * 39))   # balance known now (◎5 left)
        q = [x for x in ct.open.values() if x["mint"] != M][0]
        assert abs(q["sol_in"] - 0.2 * (2.0 - p["sol_in"]) - ct.c["exec"]["priority_fee_sol"]) < 1e-3   # 20% of what's left of ◎2
        stranger_bal = leader_trade("buy", 1.0, 40.0, "K3", mint="Third" + "3" * 39)
        ct.leader_sol.clear()
        await ct.on_leader_trade(stranger_bal)
        assert "not known" in ct.feed[0]["action"]                       # no balance yet → the fixed fallback size
        await db.close()
    asyncio.run(run())


def test_it_copies_everything_unless_told_otherwise(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.on_leader_trade(leader_trade("buy", 1.0, 32.0, "A1"))
        assert not ct.open and ct.feed[0]["action"].startswith("watching")          # copying off: watch only
        await ct.set_mode("demo")
        await ct.on_leader_trade(leader_trade("buy", 0.01, 33.0, "A2", bal=1.0))    # tiny buys are copied too
        assert len(ct.open) == 1
        await ct.on_leader_trade(leader_trade("buy", 25.0, 30.0, "A3", mint="Late" + "5" * 40, bal=100.0))
        assert len(ct.open) == 2                                                     # however far the price ran: no chase limit
        await ct.save({"max_chase_pct": 35})
        await ct.on_leader_trade(leader_trade("buy", 25.0, 30.0, "A4", mint="Late2" + "5" * 39, bal=100.0))
        assert len(ct.open) == 2 and "past their fill" in ct.feed[0]["action"]       # ...unless you set one
        await ct.on_leader_trade(leader_trade("buy", 1.0, 40.0, "A5", wallet="Stranger" + "4" * 36))
        assert len(ct.open) == 2                                                     # not a wallet we follow
        await db.close()
    asyncio.run(run())


def test_add_ons_are_copied_and_no_stop_unless_you_set_one(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        await ct.save({"bankroll_sol": 2.0})
        await ct.on_leader_trade(leader_trade("buy", 1.0, 35.0, "B1", bal=10.0))
        p = next(iter(ct.open.values()))
        sol0 = p["sol_in"]
        for i in range(3):                                                           # every add-on, not just two
            await ct.on_leader_trade(leader_trade("buy", 1.0, 36.0 + i, f"B{2 + i}"))
        assert len(ct.open) == 1 and p["meta"]["adds"] == 3 and p["sol_in"] > sol0 * 2
        crash = {"mint": M, "mcap_sol": 33.0 ** 2 * 1e9 / curve.K * 0.4, "vsol": None, "src": "chain", "ts": time.time() + 1}
        await ct.prices.update(crash)
        await ct.manage()
        await asyncio.sleep(0.05)
        assert p["status"] == "open"                                                 # copying exactly: they still hold, so do we
        await ct.save({"exits": {"stop_loss_pct": 40}})
        await ct.prices.update(dict(crash, ts=time.time() + 2))
        await ct.manage()
        await asyncio.sleep(0.05)
        assert p["status"] == "closed" and p["exit_reason"].startswith("stop")
        await db.close()
    asyncio.run(run())


def test_real_mode_is_guarded_and_a_sell_during_the_landing_buy_goes_out_the_moment_it_lands(tmp_path):
    async def run():
        fw = FakeWallet()
        ct, db = await make(tmp_path, fw)
        with pytest.raises(ValueError):
            await ct.set_mode("real")                                   # site not locked, no password, no phrase
        ct.c["mode"] = "real"                                           # (as if every guard had been passed)
        await ct.on_leader_trade(leader_trade("buy", 1.0, 34.0, "R1", bal=2.0))
        p = next(iter(ct.open.values()))
        assert fw.bought and p["status"] == "pending" and p["buy_sig"] == "BUY1"
        assert ct.c["max_buy_sol_hard"] >= fw.bought[0][1]              # never above the real-money hard cap
        await ct.on_leader_trade(dict(leader_trade("sell", 1.0, 34.99, "R2"), tokens=10 ** 12))
        assert not fw.sold and p.get("_queued") and "queued" in ct.feed[0]["action"]   # buy still landing: queued, not dropped
        for _ in range(50):
            await asyncio.sleep(0.01)
            if p["status"] == "closed":
                break
        assert p["tokens"] == 1_000_000.0                               # the chain's fill, not the estimate
        assert len(fw.sold) == 1 and fw.sold[0][2] and p["status"] == "closed"
        assert any(k == "buy" for k, _ in ct.alerts.sent) and any(k == "exit" for k, _ in ct.alerts.sent)
        await db.close()
    asyncio.run(run())


def test_a_sell_that_arrives_while_the_buy_is_still_being_sent_is_not_lost(tmp_path):
    async def run():
        fw = FakeWallet()
        sent = asyncio.Event()

        async def slow_buy(mint, sol, slip, prio):
            sent.set()
            await asyncio.sleep(0.05)                                   # the send call itself takes a moment
            fw.bought.append((mint, sol))
            return {"sig": f"BUY{len(fw.bought)}", "route": "pumpportal"}
        fw.fast_buy = slow_buy
        ct, db = await make(tmp_path, fw)
        ct.c["mode"] = "real"
        buy = leader_trade("buy", 1.0, 34.0, "F1", bal=2.0)
        await ct.dispatch(buy)                                          # what the watchers call: returns at once
        await sent.wait()
        await ct.dispatch(dict(leader_trade("sell", 1.0, 34.99, "F2"), tokens=buy["tokens"]))
        for _ in range(100):
            await asyncio.sleep(0.01)
            if fw.sold:
                break
        assert len(fw.sold) == 1 and fw.sold[0][2]                      # sold everything right after the buy landed
        assert ct.stats["sells_queued"] >= 1
        await db.close()
    asyncio.run(run())


def test_the_balance_check_catches_a_missed_sell_without_selling_twice(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        buy = leader_trade("buy", 1.0, 32.0, "C1", bal=10.0)
        await ct.on_leader_trade(buy)
        p = next(iter(ct.open.values()))
        p["opened"] -= 30
        held = {"bal": buy["tokens"] / 2}                               # they sold half; no stream told us

        async def bal(wallet, mint):
            return held["bal"]
        ct.leader_token_balance = bal
        await ct.reconcile()
        assert abs(p["tokens_left"] - p["tokens"]) < 1                  # one sighting isn't enough (the sell may be on its way)
        await ct.reconcile()
        assert abs(p["tokens_left"] - p["tokens"] / 2) < p["tokens"] * 0.01 and "balance check" in ct.feed[0]["action"] or \
            abs(p["tokens_left"] - p["tokens"] / 2) < p["tokens"] * 0.01
        late = dict(leader_trade("sell", 0.5, 32.99, "C2"), tokens=buy["tokens"] / 2)
        await ct.on_leader_trade(late)                                  # the stream's report of that same sell, late
        assert abs(p["tokens_left"] - p["tokens"] / 2) < p["tokens"] * 0.01 and "already mirrored" in ct.feed[0]["action"]
        held["bal"] = 0.0                                               # then they dumped the rest, also unseen
        await ct.reconcile()
        await ct.reconcile()
        assert p["status"] == "closed" and ct.stats["sells_from_balance_check"] == 2
        await db.close()
    asyncio.run(run())



def test_demo_always_trades_real_amounts_even_on_a_coin_with_no_curve(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        dex = "Raydium" + "7" * 37
        t = {"wallet": W, "sig": "D1", "mint": dex, "side": "buy", "sol": 2.0, "tokens": 1_000_000.0, "price_sol": None,
             "mcap_sol": None, "vsol": None, "source": "chain-tx", "detected": time.time(), "pool": "dex", "wallet_sol_before": 20.0,
             "tokens_before": 0.0, "tokens_after": 1_000_000.0}
        await ct.on_leader_trade(t)                                      # no curve, no live price: their own fill prices it
        p = next(iter(ct.open.values()))
        assert p["tokens"] > 0 and p["sol_in"] > 9.9 and p["entry_price_sol"] > 0      # 10% of their ◎20 → 10% of our ◎100
        bal = await ct.demo_balance()
        await ct.on_leader_trade(dict(t, sig="D2", side="sell", sol=2.2, tokens=1_000_000.0, tokens_before=1_000_000.0, tokens_after=0.0))
        assert p["status"] == "closed" and p["sol_out"] > 9 and await ct.demo_balance() > bal + 9      # sold for real SOL, not ◎0
        await db.close()
    asyncio.run(run())


def test_many_tiny_sells_are_each_mirrored_exactly_never_as_a_full_exit(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        chain = {"bag": 0.0}                                            # what the chain says they hold

        async def bal(wallet, mint):
            return chain["bag"]
        ct.leader_token_balance = bal
        buy = leader_trade("buy", 1.0, 32.0, "T1", bal=20.0)
        chain["bag"] = buy["tokens"] * 10                               # they already held 9× this from before we followed them
        await ct.on_leader_trade(buy)
        p = next(iter(ct.open.values()))
        await ct._sync_bag((W, M), 0)                                   # (runs 1.5 s after their buy in production)
        assert abs(ct.leader_pos[(W, M)] - buy["tokens"] * 10) < 1
        left = p["tokens"]
        for i in range(10):                                             # ten tiny sells of 1% of their (real) bag each
            sold = ct.leader_pos[(W, M)] * 0.01
            chain["bag"] -= sold
            await ct.on_leader_trade(dict(leader_trade("sell", 0.01, 32.9, f"TS{i}"), tokens=sold))
            left *= 0.99
            assert p["status"] == "open" and abs(p["tokens_left"] - left) < p["tokens"] * 0.001, (i, p["tokens_left"] / p["tokens"])
        assert "1.0%" in ct.feed[0]["action"]

        # a bag we never saw them buy (state lost): a small sell must not be read as "everything"
        ct.leader_pos[(W, M)] = 0.0
        sold = chain["bag"] * 0.02
        chain["bag"] -= sold
        await ct.on_leader_trade(dict(leader_trade("sell", 0.02, 32.8, "TX"), tokens=sold))
        assert p["status"] == "open" and abs(p["tokens_left"] - left * 0.98) < p["tokens"] * 0.001
        await db.close()
    asyncio.run(run())


def test_where_the_money_went_and_their_round_trips(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        buy = leader_trade("buy", 1.0, 32.0, "W1", bal=10.0)
        await ct.on_leader_trade(buy)
        p = next(iter(ct.open.values()))
        await ct.on_leader_trade(dict(leader_trade("sell", 1.2, 34.0, "W2"), tokens=buy["tokens"]))
        assert p["status"] == "closed"
        a = p["meta"]["attr"]
        assert a["entry_gap_pct"] > 0 and a["entry_cost"] > 0              # we paid more than they did (their buy moved the curve)
        assert a["fees"] > 0 and "their_result" in a and "exit_cost" in a
        assert abs(a["pnl"] - (a["their_result"] - a["entry_cost"] - a["exit_cost"] - a["fees"] + a["other"])) < 1e-9
        ls = ct.brain.leader_stats(W)
        assert ls["n"] == 1 and ls["median_mult"] > 0                        # their own round trip booked
        await db.close()
    asyncio.run(run())


def test_opt_in_filters_fast_flippers_crowds_and_early_exit(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        await ct.set_mode("demo")
        for _ in range(5):
            ct.brain.leader_round_trip(W, 4.0, 1.5, 0.1, 1.0)               # flips in 4 s, makes +50% each time
        await ct.save({"min_leader_hold_s": 30})
        await ct.on_leader_trade(leader_trade("buy", 1.0, 32.0, "G1", bal=10.0))
        assert not ct.open and "flips in 4s" in ct.feed[0]["action"]
        await ct.save({"min_leader_hold_s": 0, "max_crowd": 3})

        async def rpc(method, params):
            return [{"signature": f"x{i}", "slot": 100} for i in range(6)] + [{"signature": "G2", "slot": 100}]
        ct._rpc = rpc
        await ct.on_leader_trade(dict(leader_trade("buy", 1.0, 32.0, "G2", bal=10.0), slot=100))
        assert not ct.open and "6 other buys" in ct.feed[0]["action"]
        await ct.save({"max_crowd": 0, "bankroll_sol": 2.0, "exits": {"early_exit_pct": 50}})
        await ct.on_leader_trade(leader_trade("buy", 1.0, 32.0, "G3", bal=10.0))
        p = next(iter(ct.open.values()))
        up = {"mint": M, "mcap_sol": 33.0 ** 2 * 1e9 / curve.K * 1.4, "vsol": None, "src": "chain", "ts": time.time() + 1}
        await ct.prices.update(up)
        await ct.manage()
        await asyncio.sleep(0.05)
        assert p["status"] == "closed" and p["exit_reason"].startswith("take profit +25%")   # half of their usual +50%
        await db.close()
    asyncio.run(run())


def test_wallets_and_settings_round_trip(tmp_path):
    async def run():
        ct, db = await make(tmp_path)
        with pytest.raises(ValueError):
            await ct.add_wallet("not-an-address")
        await ct.add_wallet(W, "renamed", 0.2, False)
        assert ct.wallets[W]["label"] == "renamed" and ct.wallets[W]["size_sol"] == 0.2 and not ct.wallets[W]["enabled"]
        c = await ct.save({"size_sol": 9999, "exits": {"stop_loss_pct": 20}, "mode": "real", "size_mode": "brain"})
        assert c["size_sol"] == 100 and c["exits"]["stop_loss_pct"] == 20 and c["mode"] == "off"   # clamped; mode can't sneak in
        assert c["size_mode"] == "match" and c["exits"]["mirror"] and ct.c["min_leader_sol"] == 0
        ct2 = CopyTrader(db, Config(db), FakeWallet(), Alerts())
        await ct2.load()
        assert ct2.c["exits"]["stop_loss_pct"] == 20 and W in ct2.wallets
        await ct.remove_wallet(W)
        assert W not in ct.wallets
        await db.close()
    asyncio.run(run())


def test_old_saved_settings_are_upgraded_to_exact_copying(tmp_path):
    async def run():
        db = DB(tmp_path / "o.db")
        await db.open()
        cfg = Config(db)
        await cfg.kv_set("copy:cfg", {"mode": "demo", "size_mode": "brain", "size_sol": 0.5, "max_buy_sol": 5, "min_leader_sol": 0.05,
                                      "max_chase_pct": 35, "learn_sizing": True, "max_buy_sol_hard": 0.7,
                                      "exits": {"brain": True, "mirror": True, "stop_loss_pct": 45}})
        ct = CopyTrader(db, cfg, FakeWallet(), Alerts())
        await ct.load()
        c = ct.c
        assert c["size_mode"] == "match" and c["min_leader_sol"] == 0 and c["max_chase_pct"] == 0 and c["exits"]["stop_loss_pct"] == 0
        assert c["mode"] == "demo" and c["max_buy_sol_hard"] == 0.7                  # your mode and real-money cap are kept
        assert "bankroll_sol" in await cfg.kv_get("copy:cfg")
        await db.close()
    asyncio.run(run())


def test_lightning_is_used_when_a_pumpportal_key_is_set_and_sells_go_the_same_way(tmp_path):
    async def run():
        fw = FakeWallet()
        fw.lightning_key = "k" * 40
        fw.lightning_sol = (time.time(), 5.0)                           # PumpPortal's wallet holds ◎5: real copies size from that
        ct, db = await make(tmp_path, fw)
        assert ct.route() == "lightning"
        ct.c["mode"] = "real"
        await ct.on_leader_trade(leader_trade("buy", 1.0, 34.0, "L1", bal=3.0))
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
