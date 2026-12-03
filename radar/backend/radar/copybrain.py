"""The copy record: per wallet you follow, what copying it has actually earned — and what other exits would have earned.

It never decides anything: every trade of a followed wallet is copied exactly (no trust score, no benching, no learned
exits). It keeps score so you can see which wallets are worth following:

  Results    every closed copy books its real result (after fees, after our delay) to the wallet.
  Timing     results by how far the price had already run past the wallet's own fill when we got in.
  What-ifs   every copy is replayed through other exit styles on its real price path and the wallet's real sells, so you
             can see whether a stop or a take-profit would have done better than copying their sells exactly.
"""
from __future__ import annotations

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
MIN_N = 8


def _new() -> dict[str, Any]:
    return {"n": 0, "wins": 0, "sum": 0.0, "sumsq": 0.0, "pnl_sol": 0.0, "plays": {k: [0, 0.0] for k in PLAYS},
            "slip": [[0, 0.0] for _ in range(len(SLIP_BUCKETS) + 1)], "last": [],
            "rt": []}                                    # the wallet's own round trips: [hold_s, multiple, pnl_sol, sol_in]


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
            st.update({f: v[f] for f in st if f in v})                      # old trust / bench fields are dropped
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

    def play(self, wallet: str) -> str:
        st = self.get(wallet)
        ranked = sorted(((m, k) for k, (n, m) in st["plays"].items() if n >= MIN_N), reverse=True)
        return ranked[0][1] if ranked else DEFAULT_PLAY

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

    def close(self, pid: int, net: float, sol_pnl: float) -> None:
        """A copy closed with real result `net`: book it to the wallet's record, its timing and the exit what-ifs."""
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
        return None

    # ---------------- the wallet's own trading ----------------
    def leader_round_trip(self, wallet: str, hold_s: float, mult: float, pnl_sol: float, sol_in: float) -> None:
        st = self.get(wallet)
        st["rt"] = (st["rt"] + [[round(hold_s, 1), round(mult, 4), round(pnl_sol, 4), round(sol_in, 4)]])[-80:]

    def leader_stats(self, wallet: str) -> dict[str, Any]:
        rt = self.get(wallet)["rt"]
        if not rt:
            return {"n": 0}
        holds = sorted(r[0] for r in rt)
        mults = sorted(r[1] for r in rt)
        return {"n": len(rt), "median_hold_s": holds[len(holds) // 2], "median_mult": mults[len(mults) // 2],
                "win_pct": round(sum(1 for r in rt if r[1] > 1) / len(rt) * 100), "pnl_sol": round(sum(r[2] for r in rt), 4),
                "fast_flips_pct": round(sum(1 for h in holds if h < 30) / len(rt) * 100)}

    def snapshot(self, labels: dict[str, str] | None = None) -> list[dict[str, Any]]:
        out = []
        for wallet, st in self.w.items():
            n = st["n"]
            out.append({"wallet": wallet, "label": (labels or {}).get(wallet), "copies": n, "win_pct": round(st["wins"] / n * 100) if n else None,
                        "avg_pct": round(st["sum"] / n * 100, 2) if n else None, "pnl_sol": st["pnl_sol"],
                        "best_play": self.play(wallet), "best_play_label": PLAYS[self.play(wallet)]["label"],
                        "plays": sorted(({"play": k, "label": PLAYS[k]["label"], "n": v[0], "avg_pct": round(v[1] * 100, 2)}
                                         for k, v in st["plays"].items()), key=lambda r: -r["avg_pct"]),
                        "chase": [{"upto_pct": round((SLIP_BUCKETS[i] if i < len(SLIP_BUCKETS) else 9) * 100), "n": b[0], "avg_pct": round(b[1] * 100, 2)}
                                  for i, b in enumerate(st["slip"]) if b[0]],
                        "last": st["last"][-10:], "leader": self.leader_stats(wallet)})
        out.sort(key=lambda r: -(r["pnl_sol"] or 0))
        return out
