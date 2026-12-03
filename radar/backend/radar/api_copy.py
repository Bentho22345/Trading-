"""Copy-trader endpoints: the wallets you follow, settings, mode (real money behind password + typed confirmation),
positions, the brains, and the trading wallet."""
from __future__ import annotations

import re
import time
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel

from . import auth
from .app import S
from .solwallet import TradeError

router = APIRouter(prefix="/api/copy")


async def _pw(request: Request, given: str | None) -> bool:
    return await auth.reauth(getattr(request.state, "user", None), given, request.client.host if request.client else "?")


@router.get("")
async def overview() -> dict[str, Any]:
    ct = S.copy
    pub = await S.wallet.pubkey()
    w = S.wallet
    return {**(await ct.snapshot()), "trading_wallet": {"pubkey": pub, "sol": round(w.sol_cached[1], 4) if pub else None,
                                                        "payout": await S.cfg.kv_get("autopilot:payout")},
            "lightning": {"key": bool(w.lightning_key), "pubkey": w.lightning_pub,
                          "sol": round(w.lightning_sol[1], 4) if w.lightning_sol[0] else None},
            "password_set": auth.protected()}


@router.get("/brain")
async def brain() -> dict[str, Any]:
    ct = S.copy
    labels = {a: ct.label(a) for a in ct.wallets}
    for a in ct.wallets:
        ct.brain.get(a)                                     # every followed wallet shows, even before its first copy
    from .copybrain import PLAYS
    return {"wallets": ct.brain.snapshot(labels), "log": list(ct.brain.log)[:80], "plays": {k: v["label"] for k, v in PLAYS.items()},
            "settings": {"size_mode": ct.c["size_mode"], "bankroll_sol": ct.c["bankroll_sol"], "mirror": ct.c["exits"]["mirror"]},
            "balances": {a: round(v[1], 3) for a, v in ct.leader_sol.items()}}


@router.post("/brain/reset")
async def brain_reset() -> dict[str, Any]:
    from .copybrain import CopyBrain
    S.copy.brain = CopyBrain()
    await S.cfg.kv_set("copy:brain", S.copy.brain.state())
    return {"ok": True}


# ---------------- wallets to copy ----------------
class WalletBody(BaseModel):
    address: str
    label: str | None = None
    size_sol: float | None = None
    enabled: bool = True


@router.get("/wallets")
async def wallets() -> list[dict[str, Any]]:
    ct = S.copy
    stats = {r["wallet"]: r for r in ct.brain.snapshot()}
    return [{**w, "brain": stats.get(a)} for a, w in sorted(ct.wallets.items(), key=lambda kv: -(kv[1].get("added") or 0))]


@router.post("/wallets")
async def add_wallet(b: WalletBody) -> dict[str, Any]:
    try:
        return await S.copy.add_wallet(b.address, b.label, b.size_sol, b.enabled)
    except ValueError as e:
        raise HTTPException(400, str(e)) from e


class BulkBody(BaseModel):
    text: str


@router.post("/wallets/bulk")
async def add_bulk(b: BulkBody) -> dict[str, Any]:
    """Paste many at once: one per line, optionally 'address label' or 'label: address'."""
    added = []
    for line in b.text.splitlines():
        m = re.search(r"(?<![1-9A-HJ-NP-Za-km-z])[1-9A-HJ-NP-Za-km-z]{32,44}(?![1-9A-HJ-NP-Za-km-z])", line)
        if not m:
            continue
        label = (line[:m.start()] + line[m.end():]).strip(" :,-\t") or None
        added.append((await S.copy.add_wallet(m.group(0), label))["address"])
    return {"added": added}


@router.delete("/wallets/{address}")
async def remove_wallet(address: str) -> dict[str, Any]:
    await S.copy.remove_wallet(address)
    return {"ok": True}


# ---------------- settings, mode, positions ----------------
@router.post("/settings")
async def save_settings(patch: dict[str, Any]) -> dict[str, Any]:
    return await S.copy.save(patch)


class ModeBody(BaseModel):
    mode: str
    confirm: str = ""
    password: str | None = None


@router.post("/mode")
async def mode(b: ModeBody, request: Request) -> dict[str, Any]:
    try:
        return await S.copy.set_mode(b.mode, b.confirm, (await _pw(request, b.password)) if b.mode == "real" else True)
    except ValueError as e:
        raise HTTPException(400, str(e)) from e


@router.post("/panic")
async def panic() -> dict[str, Any]:
    return {"sold": await S.copy.panic()}


class SellBody(BaseModel):
    fraction: float = 1.0


@router.post("/positions/{pid}/sell")
async def sell(pid: int, b: SellBody) -> dict[str, Any]:
    p = S.copy.open.get(pid)
    if not p:
        raise HTTPException(404, "no such open copy")
    await S.copy.sell(p, max(0.01, min(1.0, b.fraction)), "sold by hand")
    return {"ok": True}


@router.post("/demo/reset")
async def demo_reset() -> dict[str, Any]:
    await S.copy.reset_demo()
    return {"balance": await S.copy.demo_balance()}


@router.get("/history")
async def history(limit: int = 200) -> dict[str, Any]:
    return {"trades": await S.db.all("SELECT * FROM copy_trades ORDER BY ts DESC LIMIT ?", (min(1000, limit),)),
            "orders": await S.db.all("SELECT * FROM copy_orders ORDER BY ts DESC LIMIT ?", (min(1000, limit),))}


# ---------------- trading wallet (real money) ----------------
@router.post("/wallet")
async def wallet_create() -> dict[str, Any]:
    try:
        return await S.wallet.create()
    except TradeError as e:
        raise HTTPException(400, str(e)) from e


class PayoutBody(BaseModel):
    address: str


@router.post("/wallet/payout")
async def wallet_payout(b: PayoutBody) -> dict[str, Any]:
    a = b.address.strip()
    if not re.fullmatch(r"[1-9A-HJ-NP-Za-km-z]{32,44}", a):
        raise HTTPException(400, "That isn't a Solana address")
    await S.cfg.kv_set("autopilot:payout", a)
    return {"payout": a}


class WithdrawBody(BaseModel):
    sol: float | None = None
    to: str | None = None
    password: str | None = None


@router.post("/wallet/withdraw")
async def wallet_withdraw(b: WithdrawBody, request: Request) -> dict[str, Any]:
    if not await _pw(request, b.password):
        raise HTTPException(403, "Wrong password")
    to = b.to or await S.cfg.kv_get("autopilot:payout")
    if not to:
        raise HTTPException(400, "Set your payout wallet first")
    try:
        sig = await S.wallet.withdraw(to, b.sol)
    except TradeError as e:
        raise HTTPException(400, str(e)) from e
    await S.db.exec("INSERT INTO copy_orders (ts, mode, side, sol, sig, status, reason) VALUES (?,?,?,?,?,?,?)",
                    (time.time(), "real", "withdraw", b.sol, sig, "filled", f"to {to}"))
    return {"signature": sig, "to": to}


class PwBody(BaseModel):
    password: str | None = None


@router.post("/wallet/refresh")
async def wallet_refresh() -> dict[str, Any]:
    try:
        return {"sol": await S.wallet.refresh_balance()}
    except Exception as e:  # noqa: BLE001
        raise HTTPException(400, f"{e}") from e


@router.post("/wallet/export")
async def wallet_export(b: PwBody, request: Request) -> dict[str, Any]:
    if not auth.protected():
        raise HTTPException(400, "Create an account (or set RADAR_PASSWORD) before exporting a key")
    if not await _pw(request, b.password):
        raise HTTPException(403, "Wrong password")
    try:
        return {"private_key": await S.wallet.export_key(), "note": "Import into Phantom: Add wallet → Import private key. Never share it."}
    except TradeError as e:
        raise HTTPException(400, str(e)) from e


@router.post("/wallet/forget")
async def wallet_forget(b: PwBody, request: Request) -> dict[str, Any]:
    if not await _pw(request, b.password):
        raise HTTPException(403, "Wrong password")
    pub = await S.wallet.pubkey()
    if pub:
        try:
            if await S.wallet.chain.sol_balance(pub) > 0.001:
                raise HTTPException(400, "Withdraw the SOL first (or export the key) — forgetting a funded wallet would lose it")
        except HTTPException:
            raise
        except Exception as e:  # noqa: BLE001
            raise HTTPException(400, f"Couldn't check the balance ({e}); export the key before forgetting the wallet") from e
    if S.copy.c["mode"] == "real":
        await S.copy.set_mode("off")
    await S.wallet.forget()
    return {"ok": True}
