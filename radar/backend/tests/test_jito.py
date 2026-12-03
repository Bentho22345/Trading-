"""Jito: a signed swap goes to the RPC and, with a tip set, to Jito as a [swap, tip] bundle on the same blockhash."""
import asyncio
import base64
import json

import httpx
from solders.hash import Hash
from solders.keypair import Keypair
from solders.signature import Signature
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


def _resolve(msg, alts):
    """Every instruction as (program, [accounts]) pubkeys, resolving lookup-table indices like the runtime does."""
    static = list(msg.account_keys)
    w, r = [], []
    for lk in msg.address_table_lookups:
        table = alts[str(lk.account_key)]
        w += [table[i] for i in bytes(lk.writable_indexes)]
        r += [table[i] for i in bytes(lk.readonly_indexes)]
    full = static + w + r
    return [(full[ix.program_id_index], [full[a] for a in bytes(ix.accounts)]) for ix in msg.instructions], full


def test_tip_goes_inside_the_swap_and_every_account_reference_still_points_at_the_same_account():
    from solders.instruction import AccountMeta, Instruction
    from solders.address_lookup_table_account import AddressLookupTableAccount
    from radar.solwallet import inject_tip
    kp = Keypair()
    prog = Pubkey.from_bytes(bytes([8]) * 32)
    table_key = Pubkey.from_bytes(bytes([6]) * 32)
    looked = [Pubkey.from_bytes(bytes([20 + i]) * 32) for i in range(4)]
    alt = AddressLookupTableAccount(table_key, looked)
    stat = Pubkey.from_bytes(bytes([4]) * 32)
    ix = Instruction(prog, b"swap", [AccountMeta(kp.pubkey(), True, True), AccountMeta(stat, False, True), AccountMeta(looked[0], False, True),
                                     AccountMeta(looked[2], False, False)])
    msg = MessageV0.try_compile(kp.pubkey(), [ix], [alt], Hash.new_unique())
    unsigned = bytes(VersionedTransaction.populate(msg, [Signature.default()]))
    before, _ = _resolve(msg, {str(table_key): looked})
    out = inject_tip(unsigned, 123456, JITO_TIP_ACCOUNTS[0])
    assert out
    new = VersionedTransaction.from_bytes(out).message
    after, full = _resolve(new, {str(table_key): looked})
    assert after[0] == before[0]                                         # the swap is untouched, lookup-table accounts included
    prog_k, accts = after[1]
    assert str(prog_k) == "11111111111111111111111111111111" and accts[0] == kp.pubkey() and str(accts[1]) == JITO_TIP_ACCOUNTS[0]
    assert bytes(new.instructions[1].data) == (2).to_bytes(4, "little") + (123456).to_bytes(8, "little")
    h = new.header                                                       # tip writable, system program read-only
    n = len(new.account_keys)
    assert new.account_keys.index(Pubkey.from_string(JITO_TIP_ACCOUNTS[0])) < n - h.num_readonly_unsigned_accounts
    assert new.account_keys.index(Pubkey.from_string("11111111111111111111111111111111")) >= n - h.num_readonly_unsigned_accounts
    signed = bytes(VersionedTransaction(new, [kp]))                      # and it still signs
    assert VersionedTransaction.from_bytes(signed).verify_with_results() == [True]
