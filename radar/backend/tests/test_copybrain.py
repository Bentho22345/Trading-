"""The copy record: results per wallet, the exit what-ifs, timing — and it never blocks or resizes a copy."""
from radar.copybrain import DEFAULT_PLAY, MIN_N, CopyBrain

W = "Leader" + "9" * 38


def copy(b: CopyBrain, pid: int, path: list[float], net: float, leader_sells_at: int | None = None, slip: float = 0.02,
         wallet: str = W) -> None:
    b.open(pid, wallet, "mirror", slip)
    for i, x in enumerate(path):
        b.step(pid, x)
        if leader_sells_at == i:
            b.leader_sold(pid, 1.0)
    b.close(pid, net, net * 0.5)


def test_results_are_booked_per_wallet_and_survive_a_restart():
    b = CopyBrain()
    for i in range(10):
        copy(b, i, [1.1, 1.3], 0.25)
    bad = "Loser" + "1" * 39
    for i in range(MIN_N):
        copy(b, 100 + i, [0.9, 0.7], -0.25, wallet=bad)
    rows = {r["wallet"]: r for r in b.snapshot()}
    assert rows[W]["copies"] == 10 and rows[W]["win_pct"] == 100 and rows[W]["avg_pct"] == 25.0
    assert rows[bad]["win_pct"] == 0 and rows[bad]["pnl_sol"] < 0
    assert not hasattr(b, "decide") and "trust" not in rows[W]                  # nothing left that could skip or shrink a copy
    b2 = CopyBrain()
    b2.restore({"w": {**b.state()["w"], "Old" + "3" * 41: {"n": 2, "trust": 0.9, "bench_until": 1e12}}})
    assert b2.snapshot()[0]["copies"] == b.snapshot()[0]["copies"] and "bench_until" not in b2.get("Old" + "3" * 41)


def test_exit_what_ifs_show_what_other_exits_would_have_earned():
    b = CopyBrain()
    assert b.play(W) == DEFAULT_PLAY
    for i in range(MIN_N + 2):                                                    # coins run to +120% after the wallet sells
        copy(b, i, [1.2, 1.3, 1.6, 2.2, 1.9], 0.1, leader_sells_at=1)
    plays = {r["play"]: r for r in b.snapshot()[0]["plays"]}
    assert plays["mirror"]["avg_pct"] < plays[b.snapshot()[0]["best_play"]]["avg_pct"]
    chase = b.snapshot()[0]["chase"]
    assert chase and chase[0]["n"] == MIN_N + 2
