"""FastAPI app: the copy trader's REST API + live WebSocket + the static UI, on one port."""
from __future__ import annotations

import asyncio
import json
import logging
import os
import time
from contextlib import asynccontextmanager
from typing import Any

from fastapi import FastAPI, HTTPException, Request, Response, WebSocket, WebSocketDisconnect
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import FileResponse, JSONResponse
from pydantic import BaseModel
from starlette.middleware.gzip import GZipMiddleware

from .config import settings
from .connectors import BY_ID, ConnectorStore
from .db import DB
from .health import REGISTRY
from .hub import hub

logging.basicConfig(level=os.environ.get("LOG_LEVEL", "INFO"),
                    format='{"t":"%(asctime)s","lvl":"%(levelname)s","log":"%(name)s","msg":"%(message)s"}')
log = logging.getLogger("radar")


class State:
    db: DB
    cfg: Any
    connectors: ConnectorStore
    alerts: Any
    mailer: Any
    accounts: Any
    chain: Any
    wallet: Any
    copy: Any


S = State()
STARTED = time.time()
LAG = {"ms": 0.0, "max_ms": 0.0}


async def loop_lag_monitor() -> None:
    """How late the event loop wakes up — the 'is the server keeping up?' number (shown on /api/healthz)."""
    while True:
        t = time.perf_counter()
        await asyncio.sleep(0.5)
        lag = max(0.0, (time.perf_counter() - t - 0.5) * 1000)
        LAG["ms"] = round(lag * 0.3 + LAG["ms"] * 0.7, 1)
        LAG["max_ms"] = round(max(LAG["max_ms"] * 0.98, lag), 1)


async def periodic(seconds: float, fn) -> None:
    while True:
        await asyncio.sleep(seconds)
        try:
            await fn()
        except Exception as e:  # noqa: BLE001
            log.warning("periodic %s: %s", getattr(fn, "__name__", fn), e)


@asynccontextmanager
async def lifespan(app: FastAPI):
    from . import auth as _auth
    from . import guard
    from .accounts import Accounts
    from .alerts import Alerts
    from .cfg import Config
    from .copytrader import CopyTrader
    from .mailer import Mailer
    from .solwallet import Chain, TradingWallet
    from .watcher import Endpoints

    S.db = DB(settings.db_path)
    await S.db.open()
    S.cfg = Config(S.db)
    S.connectors = ConnectorStore(S.db)
    S.alerts = Alerts(S.db, S.connectors, S.cfg)
    S.mailer = Mailer(S.connectors)
    S.accounts = Accounts(S.db, S.cfg, S.mailer)
    _auth.ACCOUNTS = S.accounts
    await S.accounts.init()
    _auth.HAS_USERS[0] = await S.accounts.any_users()
    ep = Endpoints()
    S.chain = Chain(ep)
    S.wallet = TradingWallet(S.cfg, S.chain)
    S.copy = CopyTrader(S.db, S.cfg, S.wallet, S.alerts, ep)

    async def on_change(cid: str, vals: dict[str, str]) -> None:
        """A key saved / removed on the Connectors page takes effect at once (the watcher reconnects on a new endpoint)."""
        if cid == "pumpportal":
            S.copy.pump.set_key(vals.get("api_key"))
            S.wallet.lightning_key = vals.get("api_key") or None              # Lightning execution uses the same key
            S.wallet.lightning_pub = vals.get("wallet_pubkey") or S.wallet.lightning_pub
            await S.copy.resync()
        elif cid == "helius":
            ep.helius_key = vals.get("api_key") or None
        elif cid == "rpc":
            ep.custom_http, ep.custom_ws = vals.get("http_url") or None, vals.get("ws_url") or None
            ep.custom_tx_ws = vals.get("tx_ws_url") or None
        elif cid == "rpc_backup":
            ep.backup_http = vals.get("http_url") or None
        elif cid == "senders":
            import re as _re
            S.wallet.senders = [u for u in _re.split(r"[\s,]+", vals.get("urls") or "") if u.startswith("https://")]
            S.wallet.tip_sol = float(vals.get("tip_sol") or 0.001)
        elif cid == "jito":
            from .connectors import jito_base
            S.wallet.jito_base = jito_base(vals.get("region")) if vals.get("region") else S.wallet.jito_base
            S.wallet.jito_auth = vals.get("auth_key") or None
    S.connectors.listeners.append(on_change)
    for cid in ("helius", "rpc", "pumpportal", "rpc_backup", "senders", "jito"):
        await on_change(cid, await S.connectors.values(cid))

    jobs = [S.copy.run(), loop_lag_monitor(), guard.disk_loop(S.db, str(settings.db_path)), guard.memory_loop(S),
            periodic(3600, S.accounts.prune)]
    bg = [asyncio.create_task(j) for j in jobs]
    log.info("Radar copy trader up")
    yield
    for t in bg:
        t.cancel()
    S.copy.chain.stop()
    S.copy.pump.pp.stop()
    await S.db.close()


try:
    from fastapi.responses import ORJSONResponse as _JSON
    import orjson  # noqa: F401
except ImportError:  # pragma: no cover
    _JSON = JSONResponse
app = FastAPI(title="Radar copy trader", lifespan=lifespan, default_response_class=_JSON)
app.add_middleware(GZipMiddleware, minimum_size=800, compresslevel=5)
app.add_middleware(CORSMiddleware, allow_origins=list(settings.cors_origins), allow_methods=["*"], allow_headers=["*"],
                   allow_credentials=True)


@app.middleware("http")
async def auth_gate(request: Request, call_next):
    from . import auth
    p = request.url.path
    if p.startswith("/api/") and p not in auth.OPEN_PATHS and not p.startswith("/api/auth/") and auth.protected():
        user = await auth.current_user(dict(request.cookies))
        if user is None:
            return JSONResponse({"detail": "login required"}, status_code=401)
        if user["role"] != "owner" and request.method not in ("GET", "HEAD", "OPTIONS"):
            return JSONResponse({"detail": "Your account is read-only — ask the owner to make you an owner"}, status_code=403)
        request.state.user = user
    resp = await call_next(request)
    resp.headers.setdefault("X-Content-Type-Options", "nosniff")
    resp.headers.setdefault("Referrer-Policy", "strict-origin-when-cross-origin")
    resp.headers.setdefault("X-Frame-Options", "DENY")
    return resp


class LoginBody(BaseModel):
    password: str


@app.post("/api/login")
async def login(body: LoginBody, request: Request, response: Response) -> dict[str, Any]:
    from . import auth
    if not auth.password():
        return {"ok": True, "auth": False}
    ip = (request.headers.get("x-forwarded-for") or (request.client.host if request.client else "?")).split(",")[0].strip()
    if not auth.check_password(body.password, ip):
        raise HTTPException(401, "Wrong password (or too many attempts — wait a minute)")
    secure = request.headers.get("x-forwarded-proto", request.url.scheme) == "https"
    response.set_cookie(auth.COOKIE, auth.session_token(), max_age=30 * 86400, httponly=True, secure=secure, samesite="lax")
    return {"ok": True, "auth": True}


@app.post("/api/logout")
async def logout(response: Response) -> dict[str, bool]:
    from . import auth
    response.delete_cookie(auth.COOKIE)
    return {"ok": True}


@app.get("/api/session")
async def session(request: Request) -> dict[str, Any]:
    from . import auth
    user = await auth.current_user(dict(request.cookies))
    return {"auth_required": auth.protected(), "authed": (user is not None) or not auth.protected(), "user": user,
            "legacy_password": bool(auth.password()), "has_users": auth.HAS_USERS[0]}


@app.get("/api/healthz")
async def healthz() -> dict[str, Any]:
    """Unauthenticated liveness probe: load and pipeline counters only (no wallets, keys or trades)."""
    from . import VERSION, guard
    out: dict[str, Any] = {"ok": True, "version": VERSION, "uptime_s": round(time.time() - STARTED), "loop_lag_ms": LAG["ms"],
                           "loop_lag_max_ms": LAG["max_ms"], "rss_mb": guard.rss_mb(),
                           "storage": {k: guard.STATE[k] for k in ("disk_free_mb", "disk_total_mb", "db_mb", "wal_mb", "hard_prunes", "cache_trims")}}
    if guard.STATE["disk_free_mb"] is not None and guard.STATE["disk_free_mb"] < 150:
        out.update(ok=False, problem="disk almost full")
    ct = getattr(S, "copy", None)
    if ct is not None:
        st = (await ct.snapshot(light=True))
        out["copy"] = {"mode": ct.c["mode"], "wallets": st["watch"]["wallets"], "open": len(ct.open),
                       "watcher": {k: st["watch"]["chain"].get(k) for k in ("connected", "endpoint", "wallets_watched", "coins_watched",
                                                                             "notifications", "trades", "reconnects")},
                       "pumpportal": {k: st["watch"]["pumpportal"].get(k) for k in ("enabled", "connected", "trades_90s")},
                       "leader_trades": st["stats"]["leader_trades"], "copied": st["stats"]["copied"],
                       "detect_to_order_ms_p50": st["stats"]["detect_to_order_ms_p50"]}
    out["ws_clients"] = len(hub.clients)
    return out


@app.get("/api/health")
async def health() -> dict[str, Any]:
    ct = S.copy
    return {"now": time.time(), "uptime_s": time.time() - STARTED, "adapters": [h.snapshot() for h in REGISTRY.values()],
            "loop_lag_ms": LAG["ms"], "ui_clients": len(hub.clients), **{k: v for k, v in (await ct.snapshot(light=True)).items()
                                                                          if k in ("watch", "speed", "stats", "jito", "mode")}}


# ---------------- connectors ----------------
@app.get("/api/connectors")
async def connectors() -> dict[str, Any]:
    return {"connectors": await S.connectors.list(), "custom": []}


class SaveBody(BaseModel):
    values: dict[str, str]


@app.post("/api/connectors/{cid}")
async def save_connector(cid: str, body: SaveBody) -> dict[str, Any]:
    if cid not in BY_ID:
        raise HTTPException(404, "unknown connector")
    try:
        await S.connectors.save(cid, body.values)
    except ValueError as e:
        raise HTTPException(400, str(e)) from e
    return await S.connectors.test(cid) if BY_ID[cid].test else {"status": "saved", "message": "Saved"}


@app.post("/api/connectors/{cid}/test")
async def test_connector(cid: str) -> dict[str, Any]:
    if cid not in BY_ID:
        raise HTTPException(404, "unknown connector")
    try:
        return await S.connectors.test(cid)
    except ValueError as e:
        raise HTTPException(400, str(e)) from e


@app.delete("/api/connectors/{cid}")
async def delete_connector(cid: str) -> dict[str, str]:
    await S.connectors.remove(cid)
    return {"status": "removed"}


@app.get("/api/alerts")
async def alerts(limit: int = 50) -> list[dict[str, Any]]:
    return await S.db.all("SELECT * FROM alerts ORDER BY ts DESC LIMIT ?", (min(500, limit),))


from .api_accounts import router as _router_acc  # noqa: E402
from .api_copy import router as _router_copy  # noqa: E402

app.include_router(_router_acc)
app.include_router(_router_copy)


# ---------------- live socket ----------------
@app.websocket("/ws")
async def ws(socket: WebSocket) -> None:
    from . import auth
    if auth.protected() and await auth.current_user(dict(socket.cookies)) is None:
        await socket.close(code=4401)
        return
    await hub.connect(socket)
    try:
        while True:
            msg = json.loads(await socket.receive_text())
            if msg.get("ping"):
                await socket.send_text(json.dumps({"ch": "pong", "ts": time.time()}))
    except (WebSocketDisconnect, ValueError, RuntimeError):
        pass
    finally:
        hub.disconnect(socket)


# ---------------- static UI ----------------
if settings.web_dir.exists():
    @app.api_route("/{path:path}", methods=["GET", "HEAD"], include_in_schema=False)
    async def spa(path: str, request: Request):
        if path.startswith(("api/", "ws")):
            raise HTTPException(404)
        base = settings.web_dir.resolve()
        for cand in (base / path, base / f"{path}.html", base / path / "index.html"):
            if cand.is_file() and base in cand.resolve().parents:
                return _static(cand, path, request)
        return _static(base / "index.html", "index.html", request)


_GZ: dict[str, tuple[float, bytes, bytes]] = {}
_TYPES = {".js": "text/javascript", ".css": "text/css", ".html": "text/html; charset=utf-8", ".json": "application/json",
          ".svg": "image/svg+xml", ".txt": "text/plain; charset=utf-8", ".woff2": "font/woff2", ".png": "image/png", ".ico": "image/x-icon"}


def _static(f, path: str, request: Request) -> Response:
    """Static UI with long-lived caching for content-hashed assets and in-memory pre-compressed text files."""
    import gzip
    suffix = f.suffix.lower()
    immutable = path.startswith("_next/static/") or "/media/" in path
    headers = {"Cache-Control": "public, max-age=31536000, immutable" if immutable else "no-cache"}
    if suffix not in (".js", ".css", ".html", ".json", ".svg", ".txt"):
        return FileResponse(f, headers=headers)
    mtime = f.stat().st_mtime
    hit = _GZ.get(str(f))
    if not hit or hit[0] != mtime:
        raw = f.read_bytes()
        hit = _GZ[str(f)] = (mtime, raw, gzip.compress(raw, 7))
    headers["Vary"] = "Accept-Encoding"
    if "gzip" in request.headers.get("accept-encoding", ""):
        headers["Content-Encoding"] = "gzip"
        return Response(hit[2], media_type=_TYPES.get(suffix), headers=headers)
    return Response(hit[1], media_type=_TYPES.get(suffix), headers=headers)
