"""The copy brains: trust from real results, bench + probe, the exit playbook each wallet earns, the chase limit."""
from radar.copybrain import DEFAULT_PLAY, MIN_N, PROBE_EVERY, CopyBrain

W = "Leader" + "9" * 38


def copy(b: CopyBrain, pid: int, path: list[float], net: float, leader_sells_at: int | None = None, slip: float = 0.02,
         probe: bool = False, wallet: str = W) -> str | None:
    b.open(pid, wallet, b.play(wallet), slip)
    for i, x in enumerate(path):
        b.step(pid, x)
        if leader_sells_at == i:
            b.leader_sold(pid, 1.0)
    return b.close(pid, net, net * 0.5, probe)


def test_trust_grows_with_winners_and_a_loser_gets_benched_then_probed_back():
    b = CopyBrain()
    assert b.trust(W) == 0.5 and b.size_mult(W) == 1.0                 # unknown wallet: neutral
    for i in range(10):
        copy(b, i, [1.1, 1.3], 0.25)
    assert b.trust(W) > 0.85 and b.size_mult(W) > 1.5
    bad = "Loser" + "1" * 39
    msgs = [copy(b, 100 + i, [0.9, 0.7], -0.25, wallet=bad) for i in range(MIN_N)]
    assert any(m and "benched" in m for m in msgs)
    decisions = [b.decide(bad, 1.0, 0.0, 0.35) for _ in range(PROBE_EVERY * 2)]
    probes = [d for d in decisions if d["ok"]]
    assert len(probes) == 2 and all(d["probe"] and d["mult"] == 0.3 for d in probes)
    back = [copy(b, 200 + i, [1.2, 1.4], 0.3, probe=True, wallet=bad) for i in range(3)]
    assert any(m and "back on" in m for m in back) and b.decide(bad, 1.0, 0.0, 0.35)["ok"]


def test_each_wallet_earns_its_own_exit_playbook():
    b = CopyBrain()
    assert b.play(W) == DEFAULT_PLAY
    # this wallet's coins run to +120% AFTER it sells: following its exits leaves money on the table
    for i in range(MIN_N + 2):
        copy(b, i, [1.2, 1.3, 1.6, 2.2, 1.9], 0.1, leader_sells_at=1)
    assert b.play(W) == "mirror_tp" or b.play(W) == "quick"
    plays = {r["play"]: r for r in b.snapshot()[0]["plays"]}
    assert plays["mirror"]["avg_pct"] < plays[b.play(W)]["avg_pct"]
    # a wallet that dumps right before its coins crash: mirroring its sells is the edge
    sharp = "Sharp" + "2" * 39
    for i in range(MIN_N + 2):
        copy(b, 100 + i, [1.4, 1.5, 0.5, 0.3], 0.2, leader_sells_at=1, wallet=sharp)
    assert b.play(sharp) in ("mirror", "mirror_stop", "mirror_tp", "trail")


def test_late_copies_that_lose_shrink_the_chase_limit_and_conviction_scales():
    b = CopyBrain()
    assert b.chase_limit(W, 0.35) == 0.35
    for i in range(6):
        copy(b, i, [0.8], -0.15, slip=0.3)                              # copies 20-35% late kept losing
    for i in range(6):
        copy(b, 50 + i, [1.3], 0.2, slip=0.03)                          # early ones won
    lim = b.chase_limit(W, 0.35)
    assert lim <= 0.20 and b.decide(W, 1.0, 0.3, 0.35)["ok"] is False and "too late" in b.decide(W, 1.0, 0.3, 0.35)["why"]
    for s in (1.0, 1.0, 1.0, 1.0, 1.0):
        b.decide(W, s, 0.0, 0.35)
    assert b.conviction(W, 4.0) > 1.5 and b.conviction(W, 0.25) < 0.7
    b2 = CopyBrain()
    b2.restore(b.state())
    assert b2.trust(W) == b.trust(W) and b2.chase_limit(W, 0.35) == lim
