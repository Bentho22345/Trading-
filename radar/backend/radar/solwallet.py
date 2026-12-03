"""Radar's trading wallet and trade execution — the way Telegram sniping bots work, with tighter limits.

Radar NEVER asks for your main wallet's seed phrase. Instead it creates a separate trading wallet, keeps its private key
encrypted at rest (AES-256-GCM with RADAR_SECRET), and only ever holds what you deposit into it. You can withdraw to your
own wallet, or export the key into Phantom, at any time (both need your Radar password).

Execution
  pump.fun / PumpSwap / Raydium coins  PumpPortal's Local Transaction API builds the swap; Radar signs it here and sends
                                       it through your RPC (Helius when connected). PumpPortal charges a small fee per
                                       trade (0.5% per third-party docs; check pumpportal.fun).
  anything else                        Jupiter's swap API (quote → transaction) as a fallback.
Confirmation is read back from the chain (signature status, then the wallet's real token and SOL balances), so the
position book records what actually happened, not what was hoped for.
"""
from __future__ import annotations

import asyncio
import base64
import logging
import os
import time
from typing import Any

import httpx

from . import secrets
from .health import Health, register

log = logging.getLogger("radar.wallet")
exec_h = register(Health("trade_exec", "rest", "Copy trade execution (Lightning / PumpPortal local tx / Jupiter + your RPC / Jito)"))
exec_h.stale_after = 86400
WSOL = "So11111111111111111111111111111111111111112"
LAMPORTS = 1_000_000_000
JITO_BASE = os.environ.get("JITO_BLOCK_ENGINE_URL", "https://mainnet.block-engine.jito.wtf")
SYSTEM_PROGRAM = "11111111111111111111111111111111"
MAX_TX = 1232


def inject_tip(raw_unsigned: bytes, lamports: int, tip_account: str) -> bytes | None:
    """Add a SOL transfer to `tip_account` (paid by the fee payer) inside an unsigned v0 swap transaction, so the swap itself
    carries the tip that Jito / Helius Sender / other fast senders require. The new account goes at the end of the writable
    non-signers; every account index after it (including address-lookup-table ones) shifts by one. Returns None when the
    transaction isn't v0 or would get too big — then it's sent as it is."""
    from solders.instruction import CompiledInstruction
    from solders.message import MessageHeader, MessageV0
    from solders.pubkey import Pubkey
    from solders.transaction import VersionedTransaction
    tx = VersionedTransaction.from_bytes(raw_unsigned)
    msg = tx.message
    if not isinstance(msg, MessageV0):
        return None
    keys = list(msg.account_keys)
    h = msg.header
    tip = Pubkey.from_string(tip_account)
    if tip in keys:
        return None
    at = len(keys) - h.num_readonly_unsigned_accounts             # end of the writable non-signers
    keys.insert(at, tip)

    def shift(i: int) -> int:
        return i + 1 if i >= at else i
    sysp = Pubkey.from_string(SYSTEM_PROGRAM)
    ro = h.num_readonly_unsigned_accounts
    if sysp in keys:
        sys_i = keys.index(sysp)
        extra = None
    else:                                                        # program ids must be static keys: append it read-only
        sys_i = len(keys)
        keys.append(sysp)
        ro += 1
        extra = sys_i                                            # lookup-table indices after it shift once more

    def remap(i: int) -> int:
        j = shift(i)
        return j + 1 if extra is not None and j >= extra else j
    ixs = [CompiledInstruction(remap(ix.program_id_index), ix.data, bytes(remap(a) for a in ix.accounts)) for ix in msg.instructions]
    data = (2).to_bytes(4, "little") + int(lamports).to_bytes(8, "little")
    ixs.append(CompiledInstruction(sys_i, data, bytes([0, keys.index(tip)])))
    hdr = MessageHeader(h.num_required_signatures, h.num_readonly_signed_accounts, ro)
    new = MessageV0(hdr, keys, msg.recent_blockhash, ixs, list(msg.address_table_lookups))
    out = bytes(VersionedTransaction.populate(new, list(tx.signatures)))
    return out if len(out) <= MAX_TX else None
JITO_TIP_ACCOUNTS = [                                    # Jito's published tip accounts (refreshed from getTipAccounts when reachable)
    "96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5", "HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe",
    "Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY", "ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49",
    "DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh", "ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt",
    "DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL", "3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT",
]


class TradeError(RuntimeError):
    pass


class Chain:
    """Minimal Solana JSON-RPC client on the copy trader's endpoints (your custom RPC, else Helius, else public)."""

    def __init__(self, ep: Any = None) -> None:
        self.ep = ep
        self.client = httpx.AsyncClient(timeout=20, limits=httpx.Limits(max_keepalive_connections=10, keepalive_expiry=120))

    @property
    def url(self) -> str:
        if self.ep is not None:
            return self.ep.http
        return os.environ.get("SOLANA_RPC_URL") or "https://api.mainnet-beta.solana.com"

    async def rpc(self, method: str, params: list[Any]) -> Any:
        r = await self.client.post(self.url, json={"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        r.raise_for_status()
        j = r.json()
        if j.get("error"):
            raise TradeError(f"{method}: {j['error'].get('message') if isinstance(j['error'], dict) else j['error']}")
        return j.get("result")

    async def sol_balance(self, pubkey: str) -> float:
        res = await self.rpc("getBalance", [pubkey, {"commitment": "confirmed"}])
        return (res or {}).get("value", 0) / LAMPORTS

    async def token_balance(self, owner: str, mint: str) -> float:
        res = await self.rpc("getTokenAccountsByOwner", [owner, {"mint": mint}, {"encoding": "jsonParsed", "commitment": "confirmed"}])
        total = 0.0
        for a in (res or {}).get("value") or []:
            amt = (((a.get("account") or {}).get("data") or {}).get("parsed") or {}).get("info", {}).get("tokenAmount") or {}
            total += float(amt.get("uiAmount") or 0)
        return total

    async def blockhash(self) -> str:
        res = await self.rpc("getLatestBlockhash", [{"commitment": "confirmed"}])
        return res["value"]["blockhash"]

    def extra_send_urls(self) -> list[str]:
        """Other RPCs to send through at the same time (Helius / backup RPC besides the main one)."""
        if self.ep is None:
            return []
        return [u for u in getattr(self.ep, "lookup_urls", []) if u != self.url]

    async def send(self, raw: bytes) -> str:
        return await self.rpc("sendTransaction", [base64.b64encode(raw).decode(), {"encoding": "base64", "skipPreflight": True,
                                                                                   "maxRetries": 3}])

    async def confirm(self, sig: str, timeout: float = 45) -> bool:
        t0 = time.time()
        while time.time() - t0 < timeout:
            res = await self.rpc("getSignatureStatuses", [[sig], {"searchTransactionHistory": False}])
            st = ((res or {}).get("value") or [None])[0]
            if st:
                if st.get("err") is not None:
                    raise TradeError(f"transaction failed on chain: {st['err']}")
                if st.get("confirmationStatus") in ("confirmed", "finalized"):
                    return True
            await asyncio.sleep(1.0)
        return False


class TradingWallet:
    def __init__(self, cfg: Any, chain: Chain) -> None:
        self.cfg, self.chain = cfg, chain
        self.client = httpx.AsyncClient(timeout=20, limits=httpx.Limits(max_keepalive_connections=10, keepalive_expiry=120))
        self._kp_cache: Any = None                           # decrypted once: no AES work on the hot path
        self.sol_cached: tuple[float, float] = (0.0, 0.0)    # (ts, SOL balance) refreshed in the background
        self.lightning_key: str | None = None                # PumpPortal API key: Lightning trades from its linked wallet
        self.lightning_pub: str | None = None                # that linked wallet's address (optional: shows its balance)
        self.lightning_sol: tuple[float, float] = (0.0, 0.0)
        self.jito_tip: float = 0.0                           # SOL; > 0 = Jito on (the tip rides inside the swap, or a bundle)
        self.tip_sol: float = 0.0002                         # the tip paid to fast senders (Helius Sender etc. need >= 0.001)
        self.senders: list[str] = []                         # fast-send endpoints (Connectors → Fast senders): sprayed at once
        self.jito_base: str = JITO_BASE
        self.jito_auth: str | None = None
        self.tip_accounts: list[str] = list(JITO_TIP_ACCOUNTS)
        self.jito_stats = {"bundles": 0, "bundle_errors": 0, "last_error": None}

    async def info(self) -> dict[str, Any] | None:
        return await self.cfg.kv_get("autopilot:wallet")

    async def pubkey(self) -> str | None:
        return ((await self.info()) or {}).get("pubkey")

    async def create(self) -> dict[str, Any]:
        """New keypair; refuses to replace a wallet that still exists (move funds out, then forget it explicitly)."""
        from solders.keypair import Keypair
        if await self.info():
            raise TradeError("A trading wallet already exists — withdraw and remove it before creating another")
        kp = Keypair()
        w = {"pubkey": str(kp.pubkey()), "secret_enc": secrets.encrypt({"sk": str(kp)}), "created": time.time()}
        await self.cfg.kv_set("autopilot:wallet", w)
        return {"pubkey": w["pubkey"], "created": w["created"]}

    async def forget(self) -> None:
        self._kp_cache = None
        await self.cfg.kv_set("autopilot:wallet", None)

    async def _kp(self) -> Any:
        if self._kp_cache is not None:
            return self._kp_cache
        from solders.keypair import Keypair
        w = await self.info()
        if not w:
            raise TradeError("No trading wallet yet — create one on the Settings page")
        self._kp_cache = Keypair.from_base58_string(secrets.decrypt(w["secret_enc"])["sk"])
        return self._kp_cache

    async def export_key(self) -> str:
        return str(await self._kp())

    async def sign(self, raw_unsigned: bytes) -> bytes:
        from solders.transaction import VersionedTransaction
        kp = await self._kp()
        tx = VersionedTransaction.from_bytes(raw_unsigned)
        return bytes(VersionedTransaction(tx.message, [kp]))

    async def withdraw(self, to: str, sol: float | None) -> str:
        """Send SOL to your own wallet. sol=None sends everything minus the network fee."""
        from solders.hash import Hash
        from solders.message import MessageV0
        from solders.pubkey import Pubkey
        from solders.system_program import TransferParams, transfer
        from solders.transaction import VersionedTransaction
        kp = await self._kp()
        try:
            dest = Pubkey.from_string(to.strip())
        except ValueError as e:
            raise TradeError("That isn't a Solana address") from e
        bal = await self.chain.sol_balance(str(kp.pubkey()))
        lamports = int((bal - 0.00001) * LAMPORTS) if sol is None else int(sol * LAMPORTS)
        if lamports <= 0 or lamports > bal * LAMPORTS:
            raise TradeError(f"Not enough SOL (balance {bal:.4f})")
        ix = transfer(TransferParams(from_pubkey=kp.pubkey(), to_pubkey=dest, lamports=lamports))
        msg = MessageV0.try_compile(kp.pubkey(), [ix], [], Hash.from_string(await self.chain.blockhash()))
        sig = await self.chain.send(bytes(VersionedTransaction(msg, [kp])))
        await self.chain.confirm(sig)
        return sig

    # ---------------- swaps ----------------
    async def _pumpportal(self, action: str, mint: str, amount: float | str, in_sol: bool, slippage_pct: float, prio_sol: float) -> bytes:
        url = os.environ.get("PUMPPORTAL_TRADE_URL", "https://pumpportal.fun/api/trade-local")
        r = await self.client.post(url, data={"publicKey": await self.pubkey(), "action": action, "mint": mint, "amount": amount,
                                              "denominatedInSol": "true" if in_sol else "false", "slippage": slippage_pct,
                                              "priorityFee": prio_sol, "pool": "auto"})
        if r.status_code != 200:
            raise TradeError(f"PumpPortal {r.status_code}: {r.text[:160]}")
        return r.content

    async def _jupiter(self, input_mint: str, output_mint: str, amount_raw: int, slippage_pct: float, prio_sol: float) -> bytes:
        base = os.environ.get("JUPITER_URL", "https://lite-api.jup.ag")
        q = await self.client.get(f"{base}/swap/v1/quote", params={"inputMint": input_mint, "outputMint": output_mint, "amount": amount_raw,
                                                                    "slippageBps": int(slippage_pct * 100)})
        if q.status_code != 200:
            raise TradeError(f"Jupiter quote {q.status_code}: {q.text[:160]}")
        s = await self.client.post(f"{base}/swap/v1/swap", json={"quoteResponse": q.json(), "userPublicKey": await self.pubkey(),
                                                                  "wrapAndUnwrapSol": True, "prioritizationFeeLamports": int(prio_sol * LAMPORTS)})
        if s.status_code != 200:
            raise TradeError(f"Jupiter swap {s.status_code}: {s.text[:160]}")
        return base64.b64decode(s.json()["swapTransaction"])

    async def buy(self, mint: str, sol: float, slippage_pct: float, prio_sol: float) -> dict[str, Any]:
        pub = await self.pubkey()
        if not pub:
            raise TradeError("No trading wallet")
        before_sol, before_tok = await self.chain.sol_balance(pub), await self.chain.token_balance(pub, mint)
        if before_sol < sol + prio_sol + 0.003:
            raise TradeError(f"Trading wallet has {before_sol:.4f} SOL — not enough for a {sol} SOL buy plus fees")
        try:
            raw = await self._pumpportal("buy", mint, sol, True, slippage_pct, prio_sol)
            route = "pumpportal"
        except (TradeError, httpx.HTTPError) as e:
            log.info("pumpportal buy failed (%s), trying Jupiter", e)
            raw = await self._jupiter(WSOL, mint, int(sol * LAMPORTS), slippage_pct, prio_sol)
            route = "jupiter"
        sig = await self.chain.send(await self.sign(raw))
        ok = await self.chain.confirm(sig)
        if not ok:
            raise TradeError(f"not confirmed in time (signature {sig})")
        await asyncio.sleep(1.0)
        after_sol, after_tok = await self.chain.sol_balance(pub), await self.chain.token_balance(pub, mint)
        exec_h.ok()
        return {"sig": sig, "route": route, "tokens": max(0.0, after_tok - before_tok), "sol": max(0.0, before_sol - after_sol)}

    async def sell(self, mint: str, tokens: float, all_: bool, slippage_pct: float, prio_sol: float, decimals: int = 6) -> dict[str, Any]:
        pub = await self.pubkey()
        before_sol, before_tok = await self.chain.sol_balance(pub), await self.chain.token_balance(pub, mint)
        amount: float | str = "100%" if all_ else round(min(tokens, before_tok), decimals)
        if before_tok <= 0:
            raise TradeError("the wallet holds none of this token")
        try:
            raw = await self._pumpportal("sell", mint, amount, False, slippage_pct, prio_sol)
            route = "pumpportal"
        except (TradeError, httpx.HTTPError) as e:
            log.info("pumpportal sell failed (%s), trying Jupiter", e)
            qty = before_tok if all_ else min(tokens, before_tok)
            raw = await self._jupiter(mint, WSOL, int(qty * 10 ** decimals), slippage_pct, prio_sol)
            route = "jupiter"
        sig = await self.chain.send(await self.sign(raw))
        if not await self.chain.confirm(sig):
            raise TradeError(f"not confirmed in time (signature {sig})")
        await asyncio.sleep(1.0)
        after_sol, after_tok = await self.chain.sol_balance(pub), await self.chain.token_balance(pub, mint)
        exec_h.ok()
        return {"sig": sig, "route": route, "tokens": max(0.0, before_tok - after_tok), "sol": max(0.0, after_sol - before_sol)}


    # ---------------- the copy trader's fast path: send first, account after ----------------
    async def refresh_balance(self) -> float:
        pub = await self.pubkey()
        if not pub:
            return 0.0
        bal = await self.chain.sol_balance(pub)
        self.sol_cached = (time.time(), bal)
        return bal

    async def fast_buy(self, mint: str, sol: float, slippage_pct: float, prio_sol: float) -> dict[str, Any]:
        """Build (PumpPortal local tx, Jupiter fallback), sign with the cached key and send — no balance round trips on the
        way in. Returns as soon as the transaction is sent; settle() reads what actually filled."""
        if not await self.pubkey():
            raise TradeError("No trading wallet")
        ts, bal = self.sol_cached
        if ts and bal < sol + prio_sol + 0.003:
            raise TradeError(f"Trading wallet has {bal:.4f} SOL — not enough for a {sol} SOL copy plus fees")
        try:
            raw, route = await self._pumpportal("buy", mint, sol, True, slippage_pct, prio_sol), "pumpportal"
        except (TradeError, httpx.HTTPError) as e:
            log.info("pumpportal buy failed (%s), trying Jupiter", e)
            raw, route = await self._jupiter(WSOL, mint, int(sol * LAMPORTS), slippage_pct, prio_sol), "jupiter"
        raw, tipped = self._tipped(raw)
        sig = await self.send_fast(await self.sign(raw), tipped)
        self.sol_cached = (ts, bal - sol - prio_sol - (self._tip() if tipped or self.jito_tip else 0.0))
        return {"sig": sig, "route": route}

    async def fast_sell(self, mint: str, tokens: float, all_: bool, slippage_pct: float, prio_sol: float, decimals: int = 6) -> dict[str, Any]:
        amount: float | str = "100%" if all_ else round(tokens, decimals)
        try:
            raw, route = await self._pumpportal("sell", mint, amount, False, slippage_pct, prio_sol), "pumpportal"
        except (TradeError, httpx.HTTPError) as e:
            log.info("pumpportal sell failed (%s), trying Jupiter", e)
            pub = await self.pubkey()
            qty = await self.chain.token_balance(pub, mint) if all_ else tokens
            raw, route = await self._jupiter(mint, WSOL, int(qty * 10 ** decimals), slippage_pct, prio_sol), "jupiter"
        raw, tipped = self._tipped(raw)
        sig = await self.send_fast(await self.sign(raw), tipped)
        return {"sig": sig, "route": route}

    def _tip(self) -> float:
        return max(self.jito_tip, self.tip_sol) if self.senders else self.jito_tip

    def _tipped(self, raw: bytes) -> tuple[bytes, bool]:
        """With Jito or fast senders on, put the tip inside the swap (one transaction, accepted by every fast path)."""
        if not (self.senders or self.jito_tip > 0):
            return raw, False
        try:
            out = inject_tip(raw, int(self._tip() * LAMPORTS), self.tip_accounts[int(time.time() * 1000) % len(self.tip_accounts)])
        except Exception as e:  # noqa: BLE001 - never block a trade on the tip: send it untipped
            log.info("tip injection skipped: %s", e)
            out = None
        return (out, True) if out else (raw, False)

    async def _send_to(self, url: str, signed: bytes, headers: dict[str, str] | None = None) -> str:
        r = await self.client.post(url, headers=headers, timeout=5, json={
            "jsonrpc": "2.0", "id": 1, "method": "sendTransaction",
            "params": [base64.b64encode(signed).decode(), {"encoding": "base64", "skipPreflight": True, "maxRetries": 0}]})
        j = r.json()
        if r.status_code != 200 or j.get("error"):
            raise TradeError(f"{url.split('?')[0]} {r.status_code}: {str(j.get('error') or r.text)[:160]}")
        return j.get("result") or ""

    async def send_fast(self, signed: bytes, tipped: bool = False) -> str:
        """Send a signed swap every fast way at once — your RPC(s), your fast senders (Helius Sender, Nozomi, …) and Jito —
        and return the moment one accepts it. With the tip inside the swap, Jito takes it as a plain transaction; without,
        Jito gets a [swap, tip] bundle (its tip is only paid if the bundle is what lands)."""
        from solders.transaction import VersionedTransaction
        sig = str(VersionedTransaction.from_bytes(signed).signatures[0])
        paths = [asyncio.ensure_future(self.chain.send(signed))]
        for url in getattr(self.chain, "extra_send_urls", lambda: [])():
            paths.append(asyncio.ensure_future(self._send_to(url, signed)))
        if tipped:
            for url in self.senders:
                paths.append(asyncio.ensure_future(self._send_to(url, signed)))
        if self.jito_tip > 0:
            if tipped:
                hdr = {"x-jito-auth": self.jito_auth} if self.jito_auth else None
                paths.append(asyncio.ensure_future(self._send_to(f"{self.jito_base}/api/v1/transactions", signed, hdr)))
            else:
                paths.append(asyncio.ensure_future(self._jito_bundle(signed)))
        errors: list[BaseException] = []
        pending = set(paths)
        while pending:
            done, pending = await asyncio.wait(pending, return_when=asyncio.FIRST_COMPLETED)
            for d in done:
                if d.exception() is None:
                    return sig                                   # the other path keeps going on its own
                errors.append(d.exception())                    # type: ignore[arg-type]
        raise TradeError(f"send failed: {errors[0]}")

    async def _jito_bundle(self, signed: bytes) -> str:
        from solders.hash import Hash  # noqa: F401 - type of recent_blockhash
        from solders.message import MessageV0
        from solders.pubkey import Pubkey
        from solders.system_program import TransferParams, transfer
        from solders.transaction import VersionedTransaction
        kp = await self._kp()
        swap = VersionedTransaction.from_bytes(signed)
        tip_to = Pubkey.from_string(self.tip_accounts[int(time.time() * 1000) % len(self.tip_accounts)])
        ix = transfer(TransferParams(from_pubkey=kp.pubkey(), to_pubkey=tip_to, lamports=int(self.jito_tip * LAMPORTS)))
        tip = VersionedTransaction(MessageV0.try_compile(kp.pubkey(), [ix], [], swap.message.recent_blockhash), [kp])
        body = {"jsonrpc": "2.0", "id": 1, "method": "sendBundle",
                "params": [[base64.b64encode(signed).decode(), base64.b64encode(bytes(tip)).decode()], {"encoding": "base64"}]}
        try:
            r = await self.client.post(f"{self.jito_base}/api/v1/bundles", json=body, timeout=5,
                                       headers={"x-jito-auth": self.jito_auth} if self.jito_auth else None)
            j = r.json()
            if r.status_code != 200 or j.get("error"):
                raise TradeError(f"jito {r.status_code}: {str(j.get('error') or r.text)[:160]}")
        except Exception as e:
            self.jito_stats["bundle_errors"] += 1
            self.jito_stats["last_error"] = str(e)[:200]
            raise
        self.jito_stats["bundles"] += 1
        return j.get("result") or ""

    async def refresh_tip_accounts(self) -> None:
        try:
            r = await self.client.post(f"{self.jito_base}/api/v1/bundles", json={"jsonrpc": "2.0", "id": 1, "method": "getTipAccounts",
                                                                                "params": []}, timeout=5)
            got = r.json().get("result")
            if isinstance(got, list) and got:
                self.tip_accounts = [str(a) for a in got]
        except Exception:  # noqa: BLE001
            pass

    async def settle(self, sig: str, payer: bool = False) -> dict[str, Any]:
        """Wait for the transaction, then read exactly what it did to the wallet that signed it (token and SOL deltas).
        payer=True: a Lightning trade — the wallet is PumpPortal's linked wallet, i.e. the transaction's fee payer."""
        from .watcher import parse_tx
        if not await self.chain.confirm(sig, timeout=60):
            raise TradeError(f"not confirmed in time (signature {sig})")
        pub = None if payer else await self.pubkey()
        for _ in range(6):
            tx = await self.chain.rpc("getTransaction", [sig, {"encoding": "jsonParsed", "commitment": "confirmed",
                                                               "maxSupportedTransactionVersion": 0}])
            if tx:
                if pub is None:
                    k0 = (((tx.get("transaction") or {}).get("message") or {}).get("accountKeys") or [None])[0]
                    pub = k0["pubkey"] if isinstance(k0, dict) else k0
                    self.lightning_pub = self.lightning_pub or pub
                p = parse_tx(tx, pub)
                if p:
                    exec_h.ok()
                    return p
                break
            await asyncio.sleep(0.5)
        raise TradeError("confirmed, but the swap couldn't be read back from the chain")

    # ---------------- PumpPortal Lightning: one call, PumpPortal signs and lands it ----------------
    async def _lightning(self, action: str, mint: str, amount: float | str, in_sol: bool, slippage_pct: float, prio_sol: float) -> str:
        if not self.lightning_key:
            raise TradeError("Lightning needs a PumpPortal API key (Connectors)")
        url = os.environ.get("PUMPPORTAL_LIGHTNING_URL", "https://pumpportal.fun/api/trade")
        r = await self.client.post(url, params={"api-key": self.lightning_key},
                                   json={"action": action, "mint": mint, "amount": amount, "denominatedInSol": "true" if in_sol else "false",
                                         "slippage": slippage_pct, "priorityFee": prio_sol, "pool": "auto", "skipPreflight": "true",
                                         **({"jitoOnly": "true"} if self.jito_tip > 0 else {})})
        try:
            j = r.json()
        except ValueError:
            j = {}
        if r.status_code != 200 or j.get("errors") or not j.get("signature"):
            raise TradeError(f"PumpPortal Lightning {r.status_code}: {str(j.get('errors') or r.text)[:200]}")
        exec_h.ok()
        return j["signature"]

    async def lightning_buy(self, mint: str, sol: float, slippage_pct: float, prio_sol: float) -> dict[str, Any]:
        ts, bal = self.lightning_sol
        if ts and bal < sol + prio_sol + 0.003:
            raise TradeError(f"PumpPortal wallet has {bal:.4f} SOL — not enough for a {sol} SOL copy plus fees")
        sig = await self._lightning("buy", mint, sol, True, slippage_pct, prio_sol)
        if ts:
            self.lightning_sol = (ts, bal - sol - prio_sol)
        return {"sig": sig, "route": "lightning"}

    async def lightning_sell(self, mint: str, tokens: float, all_: bool, slippage_pct: float, prio_sol: float, decimals: int = 6) -> dict[str, Any]:
        amount: float | str = "100%" if all_ else round(tokens, decimals)
        return {"sig": await self._lightning("sell", mint, amount, False, slippage_pct, prio_sol), "route": "lightning"}

    async def refresh_lightning(self) -> float | None:
        if not self.lightning_pub:
            return None
        bal = await self.chain.sol_balance(self.lightning_pub)
        self.lightning_sol = (time.time(), bal)
        return bal

    async def warm(self) -> None:
        """Keep the TLS connection to PumpPortal open so the next copy skips the handshake."""
        try:
            await self.client.head(os.environ.get("PUMPPORTAL_LIGHTNING_URL", "https://pumpportal.fun/api/trade"))
        except httpx.HTTPError:
            pass
