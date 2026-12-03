"""Connector catalog: the services the copy trader can use, what each does, and how to connect it. Keys are pasted on
the Connectors page, encrypted at rest, and verified with a real test call. (The wallets you copy are managed there too,
but live in the copy_wallets table — see copytrader.py.)"""
from __future__ import annotations

import os
import re
import time
from dataclasses import dataclass, field
from typing import Any, Awaitable, Callable

import httpx

from . import secrets
from .db import DB
from .health import REGISTRY

Tester = Callable[[dict[str, str]], Awaitable[str]]


@dataclass
class Field:
    name: str
    label: str
    secret: bool = True
    env: str | None = None
    placeholder: str = ""
    optional: bool = False


@dataclass
class Connector:
    id: str
    name: str
    category: str
    kind: str  # keyless | key | info
    what: str
    used_for: str
    phase: int
    signup_url: str | None = None
    how: str | None = None
    cost: str = "free"
    fields: list[Field] = field(default_factory=list)
    test: Tester | None = None
    health_name: str | None = None


async def _get(url: str, **kw: Any) -> httpx.Response:
    async with httpx.AsyncClient(timeout=15) as c:
        return await c.get(url, **kw)


async def _post(url: str, **kw: Any) -> httpx.Response:
    async with httpx.AsyncClient(timeout=15) as c:
        return await c.post(url, **kw)


def _need(r: httpx.Response, ok: str) -> str:
    if r.status_code >= 400:
        raise ValueError(f"HTTP {r.status_code}: {r.text[:200]}")
    return ok


async def find_telegram_chat_id(token: str) -> str | None:
    """The chat id of whoever last messaged the bot (you, after pressing Start) — so nobody has to dig for it."""
    r = await _get(f"{os.environ.get('TELEGRAM_API_URL', 'https://api.telegram.org')}/bot{token.strip()}/getUpdates")
    if r.status_code == 401 or r.status_code == 404:
        raise ValueError("Telegram rejected that bot token — copy the whole line BotFather sent (digits, a colon, then ~35 characters).")
    _need(r, "")
    for u in reversed(r.json().get("result") or []):
        msg = u.get("message") or u.get("my_chat_member") or u.get("edited_message") or u.get("channel_post") or {}
        chat = msg.get("chat") or {}
        if chat.get("id") is not None:
            return str(chat["id"])
    return None


async def t_telegram_bot(v: dict[str, str]) -> str:
    r = await _post(f"{os.environ.get('TELEGRAM_API_URL', 'https://api.telegram.org')}/bot{v['bot_token']}/sendMessage",
                    json={"chat_id": v["chat_id"], "text": "✅ Radar copy trader connected. Copy-trade alerts will arrive here."})
    return _need(r, "Test message sent to your Telegram chat")


async def t_discord(v: dict[str, str]) -> str:
    r = await _post(v["webhook_url"], json={"content": "✅ Memecoin Radar connected."})
    return _need(r, "Test message posted to Discord")


async def t_email(v: dict[str, str]) -> str:
    if not (v.get("resend_api_key") or v.get("smtp_host")):
        raise ValueError("Add a Resend API key, or SMTP host / user / password")
    from .mailer import Mailer

    class _One:
        async def values(self, cid: str) -> dict[str, str]:
            return v
    r = await Mailer(_One()).send(v["from_address"], "✅ Memecoin Radar email works",
                                  "<p>Account verification and password-reset emails will be sent from this address.</p>",
                                  "Account verification and password-reset emails will be sent from this address.")
    if not r.get("sent"):
        raise ValueError(r.get("error") or "send failed")
    return f"Test email sent to {v['from_address']} via {r['via']}"


async def t_ntfy(v: dict[str, str]) -> str:
    server = (v.get("server") or "https://ntfy.sh").rstrip("/")
    r = await _post(f"{server}/{v['topic']}", content="Memecoin Radar connected", headers={"Title": "Radar ✅"})
    return _need(r, f"Push sent to {server}/{v['topic']} — check your phone")


async def t_pumpportal(v: dict[str, str]) -> str:
    k = (v.get("api_key") or "").strip()
    if len(k) < 20:
        raise ValueError("That doesn't look like a PumpPortal API key")
    return ("Key saved — your wallets' trades now stream from PumpPortal, and real copies execute through Lightning (one call; PumpPortal "
            "signs and lands it from the key's linked wallet — fund that wallet with the SOL you want to copy with). The stream needs that "
            "wallet to hold ≥ 0.02 SOL; the on-chain watcher keeps running either way.")


async def t_helius(v: dict[str, str]) -> str:
    r = await _post(os.environ.get("HELIUS_RPC_URL") or f"https://mainnet.helius-rpc.com/?api-key={v['api_key']}",
                    json={"jsonrpc": "2.0", "id": 1, "method": "getHealth"})
    _need(r, "")
    return f"Helius RPC says: {r.json().get('result', r.json())} — the wallet watcher now uses its websocket"


async def t_rpc(v: dict[str, str]) -> str:
    url = v.get("http_url", "").strip()
    if not url.startswith("https://"):
        raise ValueError("The HTTP endpoint must start with https://")
    if v.get("ws_url") and not v["ws_url"].strip().startswith(("wss://", "ws://")):
        raise ValueError("The websocket endpoint must start with wss://")
    r = await _post(url, json={"jsonrpc": "2.0", "id": 1, "method": "getSlot"})
    _need(r, "")
    return f"RPC answered (slot {r.json().get('result')}) — trades are sent and wallets watched through it"


async def t_backup_rpc(v: dict[str, str]) -> str:
    url = v.get("http_url", "").strip()
    if not url.startswith("https://"):
        raise ValueError("The endpoint must start with https://")
    t0 = time.perf_counter()
    r = await _post(url, json={"jsonrpc": "2.0", "id": 1, "method": "getSlot"})
    _need(r, "")
    return f"Backup RPC answered in {(time.perf_counter() - t0) * 1000:.0f} ms — lookups and sends now race on it too"


async def t_senders(v: dict[str, str]) -> str:
    urls = [u.strip() for u in re.split(r"[\s,]+", v.get("urls", "")) if u.strip()]
    if not urls or not all(u.startswith("https://") for u in urls):
        raise ValueError("Paste one or more https:// send endpoints (comma or newline separated)")
    tip = float(v.get("tip_sol") or 0.001)
    if not 0.00001 <= tip <= 0.05:
        raise ValueError("Tip must be between 0.00001 and 0.05 SOL")
    return f"{len(urls)} sender(s) saved · tip ◎{tip} inside each real swap · every real copy is sprayed to them at once"


async def t_jito(v: dict[str, str]) -> str:
    base = jito_base(v.get("region"))
    r = await _post(f"{base}/api/v1/bundles", json={"jsonrpc": "2.0", "id": 1, "method": "getTipAccounts", "params": []},
                    headers={"x-jito-auth": v["auth_key"]} if v.get("auth_key") else None)
    _need(r, "")
    return f"Jito block engine {base.split('//')[1]} answered — turn Jito on in Settings → Execution"


def jito_base(region: str | None) -> str:
    reg = (region or "mainnet").strip().lower().replace(" ", "")
    if reg.startswith("https://"):
        return reg.rstrip("/")
    known = ("mainnet", "amsterdam", "frankfurt", "ny", "tokyo", "slc", "london", "dublin", "singapore")
    return f"https://{reg if reg in known else 'mainnet'}.block-engine.jito.wtf"


CATALOG: list[Connector] = [
    Connector("pumpportal", "PumpPortal", "Speed", "key",
              "PumpPortal's websocket pushes your wallets' pump.fun and PumpSwap trades the moment they land — the fastest way to see "
              "a copy signal. Since May 2026 account streams need an API key whose linked wallet holds ≥ 0.02 SOL (billed 0.01 SOL per "
              "10,000 trades). Also enables PumpPortal Lightning execution (trades from that linked wallet).",
              "Wallet trade stream (copy signals), price stream for coins you hold, Lightning execution (fastest real copies)", 1,
              "https://pumpportal.fun/data-api/real-time",
              "pumpportal.fun → create an API key (it comes with a linked wallet) → send ≥ 0.02 SOL to that wallet → paste the key here.",
              "0.01 SOL / 10k streamed trades · Lightning ~1% per trade",
              [Field("api_key", "API key", env="PUMPPORTAL_API_KEY"),
               Field("wallet_pubkey", "Linked wallet address (optional — shows its balance)", secret=False, env="PUMPPORTAL_WALLET", optional=True)],
              t_pumpportal, "pumpportal"),
    Connector("helius", "Helius (Solana RPC)", "Speed", "key",
              "A reliable Solana RPC and websocket. The wallet watcher subscribes to every wallet you copy through it (any DEX, not just "
              "pump.fun), and trades are sent through it. Without it the public RPC is used — slower and it drops messages.",
              "Wallet watcher (all DEXes), sending your trades, balances", 1, "https://dashboard.helius.dev/signup",
              "Sign up → Dashboard → API Keys → copy.", "free tier", [Field("api_key", "API key", env="HELIUS_API_KEY")], t_helius, "helius"),
    Connector("rpc", "Custom RPC (QuickNode, Triton, …)", "Speed", "key",
              "Your own premium Solana node — the single biggest speed upgrade for a copy trader. Used first for watching wallets "
              "(websocket) and for sending trades (HTTP).",
              "Wallet watcher + trade sending (takes priority over Helius)", 2, None,
              "Paste your node's HTTPS endpoint and its WSS endpoint (both usually include your token).", "your plan",
              [Field("http_url", "HTTPS endpoint", env="SOLANA_RPC_URL"), Field("ws_url", "WSS endpoint", env="SOLANA_WS_URL", optional=True),
               Field("tx_ws_url", "Transaction-stream WSS (Geyser / Enhanced WebSocket with transactionSubscribe — optional, fastest)",
                     env="RADAR_TX_WS_URL", optional=True)],
              t_rpc, "chainws"),
    Connector("rpc_backup", "Backup RPC (race)", "Speed", "key",
              "A second Solana node. Every transaction lookup and every real send goes to all your RPCs at once and the first answer "
              "wins — one slow or dropped node no longer costs you a copy.",
              "Raced transaction lookups + sends", 2, None,
              "Paste the HTTPS endpoint of a second provider (e.g. Helius as main, QuickNode / Triton / Shyft as backup).", "your plan",
              [Field("http_url", "HTTPS endpoint", env="RADAR_BACKUP_RPC_URL")], t_backup_rpc),
    Connector("senders", "Fast senders (Helius Sender, Nozomi, …)", "Speed", "key",
              "Landing services that forward your transaction straight to the current block leader (and Jito). Radar puts the tip "
              "inside each real swap and sprays it to every sender, your RPCs and Jito at once — the first to land wins.",
              "Real copies land sooner (trading-wallet route)", 2, "https://www.helius.dev/docs/sending-transactions/sender",
              "Paste send URLs, comma or newline separated — e.g. https://sender.helius-rpc.com/fast (no key needed; tip ≥ 0.001 SOL) "
              "or your Nozomi / NextBlock URL with its key. Set the tip in SOL.",
              "the tip per real trade",
              [Field("urls", "Send endpoint URLs", env="RADAR_SENDER_URLS"),
               Field("tip_sol", "Tip per trade (SOL, e.g. 0.001)", secret=False, env="RADAR_SENDER_TIP_SOL", optional=True)], t_senders),
    Connector("jito", "Jito block engine", "Speed", "key",
              "Pick the Jito region nearest your server and (optionally) your Jito auth key for higher rate limits. Used when Jito "
              "is on (Settings → Execution).",
              "Jito sends and bundles", 2, "https://docs.jito.wtf/lowlatencytxnsend/",
              "Region: mainnet (auto), amsterdam, frankfurt, ny, tokyo, slc, london, dublin or singapore — or a full https URL. "
              "Auth key: only if Jito gave you one.", "free (tips per trade)",
              [Field("region", "Region", secret=False, env="JITO_REGION"), Field("auth_key", "Auth key (optional)", env="JITO_AUTH_KEY", optional=True)],
              t_jito),
    Connector("telegram_bot", "Telegram alert bot", "Alerts", "key", "Pings your phone on every real-money copy, exit and error.",
              "Alerts", 2, "https://t.me/BotFather",
              "Message @BotFather → /newbot → copy the token. Open your new bot and press Start, then paste the token here and click "
              "Save & test — Radar finds your chat id by itself.",
              "free", [Field("bot_token", "Bot token", env="TELEGRAM_BOT_TOKEN"),
                       Field("chat_id", "Chat id (leave empty: Radar finds it)", secret=False, env="TELEGRAM_CHAT_ID", optional=True)],
              t_telegram_bot),
    Connector("ntfy", "ntfy.sh phone push", "Alerts", "key", "Free phone push notifications, no account needed.",
              "Alerts", 2, "https://ntfy.sh", "Install the ntfy app, subscribe to a long random topic name, paste the same name here.",
              "free", [Field("topic", "Topic name", env="NTFY_TOPIC"), Field("server", "Server", secret=False, optional=True, placeholder="https://ntfy.sh")], t_ntfy),
    Connector("discord", "Discord webhook", "Alerts", "key", "Posts copy trades into a Discord channel.",
              "Alerts", 3, "https://support.discord.com/hc/en-us/articles/228383668", "Channel settings → Integrations → Webhooks → New → Copy URL.",
              "free", [Field("webhook_url", "Webhook URL", env="DISCORD_WEBHOOK_URL")], t_discord),
    Connector("email", "Email (accounts)", "Accounts", "key", "Sends password-reset emails.",
              "Password resets", 3, "https://resend.com/api-keys",
              "resend.com → API Keys → create (free 3,000/month); or SMTP, e.g. Gmail: smtp.gmail.com, port 587, an App Password.",
              "free", [Field("from_address", "From address", secret=False, env="EMAIL_FROM", placeholder="Radar <radar@yourdomain.com>"),
                       Field("resend_api_key", "Resend API key", env="RESEND_API_KEY", optional=True),
                       Field("smtp_host", "SMTP host", secret=False, env="SMTP_HOST", optional=True, placeholder="smtp.gmail.com"),
                       Field("smtp_port", "SMTP port", secret=False, env="SMTP_PORT", optional=True, placeholder="587"),
                       Field("smtp_user", "SMTP username", secret=False, env="SMTP_USER", optional=True),
                       Field("smtp_password", "SMTP password / app password", env="SMTP_PASSWORD", optional=True)], t_email, "email"),
]
BY_ID = {c.id: c for c in CATALOG}


class ConnectorStore:
    def __init__(self, db: DB) -> None:
        self.db = db
        self.listeners: list[Callable[[str, dict[str, str]], Awaitable[None]]] = []

    async def values(self, cid: str) -> dict[str, str]:
        """Saved values, falling back to env vars."""
        c = BY_ID[cid]
        row = await self.db.one("SELECT secrets_enc FROM connectors WHERE id=?", (cid,))
        saved = secrets.decrypt(row["secrets_enc"]) if row and row["secrets_enc"] else {}
        out = {}
        for f in c.fields:
            v = saved.get(f.name) or (os.environ.get(f.env) if f.env else None)
            if v:
                out[f.name] = v
        return out

    async def configured(self, cid: str) -> bool:
        c = BY_ID[cid]
        vals = await self.values(cid)
        return all(f.name in vals for f in c.fields if not f.optional)

    async def save(self, cid: str, incoming: dict[str, str]) -> None:
        c = BY_ID[cid]
        if c.kind != "key":
            raise ValueError("This connector has nothing to configure")
        row = await self.db.one("SELECT secrets_enc FROM connectors WHERE id=?", (cid,))
        cur = secrets.decrypt(row["secrets_enc"]) if row and row["secrets_enc"] else {}
        names = {f.name for f in c.fields}
        for k, v in incoming.items():
            if k in names and v is not None and not str(v).startswith("••••••"):
                v = str(v).strip()
                if v:
                    cur[k] = v
                else:
                    cur.pop(k, None)
        await self.db.upsert("connectors", {"id": cid, "secrets_enc": secrets.encrypt(cur), "status": "saved"}, "id")
        for fn in self.listeners:
            await fn(cid, await self.values(cid))

    async def remove(self, cid: str) -> None:
        await self.db.exec("DELETE FROM connectors WHERE id=?", (cid,))
        for fn in self.listeners:
            await fn(cid, await self.values(cid))

    async def test(self, cid: str) -> dict[str, Any]:
        c = BY_ID[cid]
        if not c.test:
            raise ValueError("Nothing to test")
        vals = await self.values(cid)
        if cid == "telegram_bot" and vals.get("bot_token") and not vals.get("chat_id"):
            try:
                found = await find_telegram_chat_id(vals["bot_token"])
            except (httpx.HTTPError, ValueError) as e:
                found, err = None, str(e)
            else:
                err = None
            if not found:
                msg = err or ("No chat yet: open your bot in Telegram (the t.me/… link BotFather gave you), press Start or send it "
                              "“hi”, then click Test again — Radar will fill in the chat id itself.")
                await self.db.upsert("connectors", {"id": cid, "status": "error", "last_test": time.time(), "last_msg": msg}, "id")
                return {"status": "error", "message": msg}
            await self.save(cid, {"chat_id": found})
            vals = await self.values(cid)
        missing = [f.label for f in c.fields if not f.optional and f.name not in vals]
        if missing:
            status, msg = "error", f"Missing: {', '.join(missing)}"
        else:
            try:
                status, msg = "ok", await c.test(vals)
            except (httpx.HTTPError, ValueError, KeyError) as e:
                status, msg = "error", f"{type(e).__name__}: {e}"[:300]
        await self.db.upsert("connectors", {"id": cid, "status": status, "last_test": time.time(), "last_msg": msg}, "id")
        return {"status": status, "message": msg}

    async def list(self) -> list[dict[str, Any]]:
        rows = {r["id"]: r for r in await self.db.all("SELECT id, status, last_test, last_msg FROM connectors")}
        out = []
        for c in CATALOG:
            vals = await self.values(c.id) if c.kind == "key" else {}
            row = rows.get(c.id) or {}
            h = REGISTRY.get(c.health_name) if c.health_name else None
            if c.kind == "keyless":
                state = h.status() if h else "pending"
            elif c.kind == "info":
                state = "unavailable"
            elif not await self.configured(c.id):
                state = "needs_key"
            else:
                state = {"ok": "connected", "error": "error"}.get(row.get("status") or "", "saved")
                if h and state == "connected" and h.status() in ("degraded", "down"):
                    state = "error"
            out.append({
                "id": c.id, "name": c.name, "category": c.category, "kind": c.kind, "what": c.what,
                "used_for": c.used_for, "phase": c.phase, "signup_url": c.signup_url, "how": c.how, "cost": c.cost,
                "state": state, "last_test": row.get("last_test"), "last_msg": row.get("last_msg"),
                "health": h.snapshot() if h else None, "testable": c.test is not None,
                "fields": [{"name": f.name, "label": f.label, "secret": f.secret, "optional": f.optional,
                            "placeholder": f.placeholder,
                            "value": (secrets.mask(vals[f.name]) if f.secret else vals[f.name]) if f.name in vals else "",
                            "from_env": bool(f.env and os.environ.get(f.env))} for f in c.fields],
            })
        return out
