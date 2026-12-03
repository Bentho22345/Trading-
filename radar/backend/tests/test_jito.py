"""Jito: a signed swap goes to the RPC and, with a tip set, to Jito as a [swap, tip] bundle on the same blockhash."""
import asyncio
import base64
import json

import httpx
from solders.hash import Hash
from solders.keypair import Keypair
from solders.message import MessageV0
from solders.pubkey import Pubkey
from solders.system_program import TransferParams, transfer
from solders.transaction import VersionedTransaction

from radar.solwallet import JITO_TIP_ACCOUNTS, TradeError, TradingWallet


class DeadChain:
    async def send(self, raw):
        raise TradeError("rpc down")


def signed_swap(kp: Keypair) -> bytes:
    ix = transfer(TransferParams(from_pubkey=kp.pubkey(), to_pubkey=Pubkey.from_bytes(bytes([3]) * 32), lamports=1))
    return bytes(VersionedTransaction(MessageV0.try_compile(kp.pubkey(), [ix], [], Hash.new_unique()), [kp]))


def test_bundle_lands_even_when_the_rpc_send_fails_and_carries_the_tip():
    async def run():
        sent = []

        def handler(req: httpx.Request) -> httpx.Response:
            sent.append(json.loads(req.content))
            return httpx.Response(200, json={"jsonrpc": "2.0", "id": 1, "result": "bundle-id"})
        w = TradingWallet(None, DeadChain())
        w.client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        kp = Keypair()
        w._kp_cache = kp
        raw = signed_swap(kp)
        try:
            await w.send_fast(raw)                                     # no tip: only the RPC, which is down
            raise AssertionError("should have failed")
        except TradeError:
            pass
        w.jito_tip = 0.0003
        sig = await w.send_fast(raw)
        assert sig == str(VersionedTransaction.from_bytes(raw).signatures[0]) and w.jito_stats["bundles"] == 1
        txs = sent[0]["params"][0]
        assert sent[0]["method"] == "sendBundle" and len(txs) == 2 and base64.b64decode(txs[0]) == raw
        tip = VersionedTransaction.from_bytes(base64.b64decode(txs[1]))
        assert tip.message.recent_blockhash == VersionedTransaction.from_bytes(raw).message.recent_blockhash
        assert any(str(k) in JITO_TIP_ACCOUNTS for k in tip.message.account_keys)
    asyncio.run(run())
