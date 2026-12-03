"""The copy brains: they learn, per wallet you follow, whether copying it actually makes money — and how to copy it.

  Trust      every closed copy books its real result (after fees, after our delay) to the wallet. A shrunk average
             (it needs evidence before it believes anything) sets the size multiplier: proven wallets get bigger copies,
             doubtful ones smaller. A wallet that keeps losing (≥ 8 copies, average < −2%, confidently below zero) is
             BENCHED: no copies for 30 min, then one small probe in four until its probes make money again.
  Timing     how late is too late? Results are kept by how far the price had already run past the wallet's own fill when
             we bought. The chase limit for that wallet shrinks to the last bucket that still makes money.
  Exits      every copied position is replayed through several exit playbooks at once — mirror the wallet's sells, mirror
             plus a stop, take-profit ladders, a trailing stop — on the real price path and the wallet's real sells. Per
             wallet, the playbook that earned the most (once it has enough paths) becomes how that wallet is copied.
  Conviction a wallet buying bigger than its usual size is a stronger signal: the copy scales with it (√, capped).
"""
from __future__ import annotations

import math
import time
from collections import deque
from typing import Any

FEE = 0.015                                   # each way: pump.fun 1% + router 0.5% (the engine prices exactly; this is for replays)
PLAYS: dict[str, dict[str, Any]] = {
    "mirror":       {"mirror": True,  "stop": 0.60, "tp": None, "arm": None, "trail": None, "label": "sell when they sell"},
    "mirror_stop":  {"mirror": True,  "stop": 0.25, "tp": None, "arm": None, "trail": None, "label": "sell when they sell, or at −25%"},
    "mirror_tp":    {"mirror": True,  "stop": 0.30, "tp": 1.00, "arm": None, "trail": None, "label": "they sell, +100%, or −30%"},
    "trail":        {"mirror": True,  "stop": 0.30, "tp": None, "arm": 0.40, "trail": 0.25, "label": "they sell, or trail 25% after +40%"},
    "quick":        {"mirror": False, "stop": 0.20, "tp": 0.50, "arm": None, "trail": None, "label": "take +50% / cut −20% (ignore their exits)"},
}
DEFAULT_PLAY = "mirror_stop"
SLIP_BUCKETS = (0.05, 0.10, 0.20, 0.35, 0.60)  # how far past the wallet's fill we got in (fraction)
MIN_N, PROBE_EVERY, BENCH_S = 8, 4, 1800


def _new() -> dict[str, Any]:
    return {"n": 0, "wins": 0, "sum": 0.0, "sumsq": 0.0, "pnl_sol": 0.0, "bench_until": 0.0, "benched": 0, "probe_tick": 0,
            "probes": [], "plays": {k: [0, 0.0] for k in PLAYS}, "slip": [[0, 0.0] for _ in range(len(SLIP_BUCKETS) + 1)],
            "buys": [], "last": [], "leader_round_trips": [0, 0.0]}


class CopyBrain:
    def __init__(self) -> None:
        self.w: dict[str, dict[str, Any]] = {}
        self.track: dict[int, dict[str, Any]] = {}       # position id -> counterfactual playbook replays
        self.log: deque[dict[str, Any]] = deque(maxlen=200)

    # ---------------- memory ----------------
    def state(self) -> dict[str, Any]:
        return {"w": self.w}

    def restore(self, s: dict[str, Any] | None) -> None:
        for k, v in ((s or {}).get("w") or {}).items():
            st = _new()
            st.update(v)
            for name in PLAYS:
                st["plays"].setdefault(name, [0, 0.0])
            self.w[k] = st

    def get(self, wallet: str) -> dict[str, Any]:
        return self.w.setdefault(wallet, _new())

    def note(self, wallet: str, text: str, kind: str = "brain") -> None:
        self.log.appendleft({"ts": time.time(), "wallet": wallet, "kind": kind, "text": text})

    # ---------------- reading a wallet ----------------
    @staticmethod
    def _bucket(slip: float) -> int:
        for i, b in enumerate(SLIP_BUCKETS):
            if slip <= b:
                return i
        return len(SLIP_BUCKETS)

    def shrunk(self, st: dict[str, Any]) -> float:
        return st["sum"] / (st["n"] + 5.0)               # five phantom break-even copies: evidence before belief

    def trust(self, wallet: str) -> float:
        """0…1: how much copying this wallet has earned (0.5 = unknown)."""
        st = self.get(wallet)
        return round(1 / (1 + math.exp(-12 * self.shrunk(st))), 3)

    def size_mult(self, wallet: str) -> float:
        return round(min(2.0, max(0.3, 1 + 6 * self.shrunk(self.get(wallet)))), 3)

    def chase_limit(self, wallet: str, default: float) -> float:
        """How far past the wallet's own fill we may still buy: the last slippage bucket whose copies made money."""
        st = self.get(wallet)
        lim = default
        for i, (n, mean) in enumerate(st["slip"]):
            hi = SLIP_BUCKETS[i] if i < len(SLIP_BUCKETS) else 9.0
            lo = SLIP_BUCKETS[i - 1] if i else 0.0
            if n >= 5 and mean < -0.01 and lo < lim:
                lim = max(0.03, lo)                       # copies this late have been losing: stop chasing there
                break
        return lim

    def play(self, wallet: str) -> str:
        st = self.get(wallet)
        ranked = sorted(((m, k) for k, (n, m) in st["plays"].items() if n >= MIN_N), reverse=True)
        return ranked[0][1] if ranked else DEFAULT_PLAY

    def conviction(self, wallet: str, leader_sol: float) -> float:
        buys = self.get(wallet)["buys"]
        if len(buys) < 5 or not leader_sol:
            return 1.0
        med = sorted(buys)[len(buys) // 2] or leader_sol
        return round(min(1.6, max(0.6, math.sqrt(leader_sol / med))), 3)

    # ---------------- deciding ----------------
    def decide(self, wallet: str, leader_sol: float, slip: float, default_chase: float, learn_sizing: bool = True) -> dict[str, Any]:
        st = self.get(wallet)
        now = time.time()
        conv = self.conviction(wallet, leader_sol)
        st["buys"] = (st["buys"] + [round(leader_sol or 0, 4)])[-60:]
        lim = self.chase_limit(wallet, default_chase)
        out = {"ok": True, "mult": self.size_mult(wallet) * conv if learn_sizing else 1.0, "play": self.play(wallet), "probe": False,
               "trust": self.trust(wallet), "chase_limit": round(lim, 3), "conviction": conv, "why": ""}
        if slip > lim:
            out.update(ok=False, why=f"too late: price already {slip * 100:+.0f}% past their fill (limit {lim * 100:.0f}%)")
            return out
        if st["bench_until"] > now:
            st["probe_tick"] += 1
            if st["probe_tick"] % PROBE_EVERY:
                out.update(ok=False, why=f"benched — averaging {st['sum'] / max(1, st['n']) * 100:+.1f}% over {st['n']} copies")
                return out
            out.update(probe=True, mult=0.3, why="probe copy (benched wallet earning its way back)")
        return out

    # ---------------- exit playbook replays ----------------
    def open(self, pid: int, wallet: str, play: str, slip: float) -> None:
        self.track[pid] = {"wallet": wallet, "play": play, "slip": slip, "peak": 1.0, "sold": 0.0, "last_x": 1.0,
                           "st": {k: None for k in PLAYS}}

    def step(self, pid: int, x: float) -> None:
        """x: what the whole position is worth now vs what it cost (after the entry fee; exit fee applied at the end)."""
        t = self.track.get(pid)
        if not t:
            return
        t["last_x"] = x
        t["peak"] = max(t["peak"], x)
        for name, pb in PLAYS.items():
            if t["st"][name] is not None:
                continue
            if x <= 1 - pb["stop"] or (pb["tp"] and x >= 1 + pb["tp"]) or \
               (pb["trail"] and t["peak"] >= 1 + pb["arm"] and x <= t["peak"] * (1 - pb["trail"])):
                t["st"][name] = x * (1 - FEE) - 1

    def leader_sold(self, pid: int, frac: float) -> None:
        """The wallet sold `frac` of what it held: mirror playbooks follow (fully once it has sold half or more)."""
        t = self.track.get(pid)
        if not t:
            return
        t["sold"] = min(1.0, t["sold"] + frac * (1 - t["sold"]))
        if t["sold"] >= 0.5:
            for name, pb in PLAYS.items():
                if pb["mirror"] and t["st"][name] is None:
                    t["st"][name] = t["last_x"] * (1 - FEE) - 1

    def close(self, pid: int, net: float, sol_pnl: float, probe: bool = False) -> str | None:
        """A copy closed with real result `net`: teach the wallet's record, its timing and its exit playbooks."""
        t = self.track.pop(pid, None)
        wallet = t["wallet"] if t else None
        if wallet is None:
            return None
        st = self.get(wallet)
        for name in PLAYS:                               # playbooks still open close where the position closed
            r = t["st"][name] if t["st"][name] is not None else t["last_x"] * (1 - FEE) - 1
            p = st["plays"][name]
            p[0] += 1
            p[1] += (r - p[1]) / min(p[0], 40)            # recent paths count most once there are enough
        b = st["slip"][self._bucket(t["slip"])]
        b[0] += 1
        b[1] += (net - b[1]) / min(b[0], 30)
        st["n"] += 1
        st["wins"] += int(net > 0)
        st["sum"] += net
        st["sumsq"] += net * net
        st["pnl_sol"] = round(st["pnl_sol"] + sol_pnl, 6)
        st["last"] = (st["last"] + [round(net, 4)])[-20:]
        msg = None
        now = time.time()
        if st["bench_until"] > now:
            if probe:
                st["probes"] = (st["probes"] + [net])[-4:]
                avg = sum(st["probes"]) / len(st["probes"])
                if len(st["probes"]) >= 3 and avg > 0.02:
                    st["bench_until"], st["probes"] = 0.0, []
                    msg = f"✅ back on: its probe copies are making money again ({avg * 100:+.1f}% average)"
        elif st["n"] >= MIN_N:
            mean = st["sum"] / st["n"]
            sd = math.sqrt(max(1e-6, st["sumsq"] / st["n"] - mean * mean))
            if mean < -0.02 and mean + sd / math.sqrt(st["n"]) < 0:
                st["benched"] += 1
                st["bench_until"] = now + BENCH_S * min(4, st["benched"])
                msg = (f"⛔ benched for {BENCH_S * min(4, st['benched']) / 60:.0f} min — {st['n']} copies averaging "
                       f"{mean * 100:+.1f}% after fees. One small probe in {PROBE_EVERY} until it proves itself.")
        best = self.play(wallet)
        if best != t["play"] and st["plays"][best][0] == MIN_N:
            msg = (msg + " · " if msg else "") + f"🎯 new exit style for this wallet: {PLAYS[best]['label']}"
        if msg:
            self.note(wallet, msg)
        return msg

    def snapshot(self, labels: dict[str, str] | None = None) -> list[dict[str, Any]]:
        now = time.time()
        out = []
        for wallet, st in self.w.items():
            n = st["n"]
            out.append({"wallet": wallet, "label": (labels or {}).get(wallet), "copies": n, "win_pct": round(st["wins"] / n * 100) if n else None,
                        "avg_pct": round(st["sum"] / n * 100, 2) if n else None, "pnl_sol": st["pnl_sol"], "trust": self.trust(wallet),
                        "size_mult": self.size_mult(wallet), "benched": st["bench_until"] > now, "bench_s": max(0, round(st["bench_until"] - now)),
                        "play": self.play(wallet), "play_label": PLAYS[self.play(wallet)]["label"],
                        "plays": sorted(({"play": k, "label": PLAYS[k]["label"], "n": v[0], "avg_pct": round(v[1] * 100, 2)}
                                         for k, v in st["plays"].items()), key=lambda r: -r["avg_pct"]),
                        "chase": [{"upto_pct": round((SLIP_BUCKETS[i] if i < len(SLIP_BUCKETS) else 9) * 100), "n": b[0], "avg_pct": round(b[1] * 100, 2)}
                                  for i, b in enumerate(st["slip"]) if b[0]],
                        "median_buy_sol": sorted(st["buys"])[len(st["buys"]) // 2] if st["buys"] else None, "last": st["last"][-10:]})
        out.sort(key=lambda r: -(r["pnl_sol"] or 0))
        return out
