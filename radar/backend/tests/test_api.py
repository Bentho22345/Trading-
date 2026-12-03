"""The app boots like it does on Render and the copy-trader endpoints work end to end."""
from fastapi.testclient import TestClient

from radar.app import app

W = "Leader" + "9" * 38


def test_copy_trader_api():
    with TestClient(app) as c:
        h = c.get("/api/healthz").json()
        assert h["ok"] and "copy" in h and h["copy"]["mode"] == "off"
        ids = [x["id"] for x in c.get("/api/connectors").json()["connectors"]]
        assert ids == ["pumpportal", "helius", "rpc", "rpc_backup", "senders", "jito", "telegram_bot", "ntfy", "discord", "email"]
        assert c.post("/api/copy/wallets", json={"address": "nope"}).status_code == 400
        assert c.post("/api/copy/wallets", json={"address": W, "label": "whale", "size_sol": 0.25}).json()["label"] == "whale"
        bulk = c.post("/api/copy/wallets/bulk", json={"text": f"alpha: {'AAAAA' + '1' * 39}\n{'BBBB' + '2' * 40} beta\nnot a wallet"}).json()
        assert len(bulk["added"]) == 2
        ws = c.get("/api/copy/wallets").json()
        assert {w["label"] for w in ws} == {"whale", "alpha", "beta"}
        assert c.post("/api/copy/mode", json={"mode": "demo"}).json()["mode"] == "demo"
        r = c.post("/api/copy/mode", json={"mode": "real", "confirm": "nope"})
        assert r.status_code == 400                                       # unlocked site / no password / wrong phrase
        s = c.post("/api/copy/settings", json={"size_sol": 0.3, "exits": {"take_profit_pct": 80}}).json()
        assert s["size_sol"] == 0.3 and s["exits"]["take_profit_pct"] == 80 and s["mode"] == "demo"
        o = c.get("/api/copy").json()
        assert o["mode"] == "demo" and o["demo_balance"] == 100 and o["watch"]["wallets"] == 3 and o["real_phrase"]
        b = c.get("/api/copy/brain").json()
        assert len(b["wallets"]) == 3 and all(w["copies"] == 0 for w in b["wallets"]) and len(b["plays"]) == 5
        an = c.get("/api/copy/analysis").json()
        assert len(an["wallets"]) == 3 and an["recent"] == []
        assert c.delete(f"/api/copy/wallets/{W}").json()["ok"] and len(c.get("/api/copy/wallets").json()) == 2
        assert c.post("/api/copy/panic").json()["sold"] == 0 and c.get("/api/copy").json()["mode"] == "off"
