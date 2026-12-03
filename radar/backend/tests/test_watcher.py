"""Wallet watcher: pump.fun trades decoded from logs, any-DEX swaps read from the transaction, subscriptions mapped."""
import asyncio
import base64
import struct

from radar.adapters.chaintrades import TRADE_DISC
from radar.watcher import WSOL, ChainWatcher, Endpoints, Seen, parse_tx, trades_from_logs


def pk(seed: int) -> bytes:
    return bytes([seed]) * 32


def b58(raw: bytes) -> str:
    from solders.pubkey import Pubkey
    return str(Pubkey.from_bytes(raw))


def trade_event(mint=pk(7), user=pk(9), sol=1.5, tokens=12_345.678, buy=True, vsr=40.0, vtr=800_000_000.0) -> bytes:
    return (TRADE_DISC + mint + struct.pack("<QQ?32sqQQ", int(sol * 1e9), int(tokens * 1e6), buy, user, 1_790_000_000,
                                            int(vsr * 1e9), int(vtr * 1e6)) + b"\x00" * 120)


def logs_with(*events: bytes) -> list[str]:
    return ["Program 6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P invoke [1]"] + \
           ["Program data: " + base64.b64encode(e).decode() for e in events]


def test_pump_trades_are_decoded_straight_from_logs():
    out = trades_from_logs(logs_with(trade_event(sol=0.7, buy=True), trade_event(mint=pk(8), buy=False)))
    assert [t["txType"] for t in out] == ["buy", "sell"] and abs(out[0]["solAmount"] - 0.7) < 1e-9
    assert out[0]["traderPublicKey"] == b58(pk(9)) and out[1]["mint"] == b58(pk(8))
    assert trades_from_logs(["Program log: hello", "Program data: !!!"]) == []


def _tx(wallet: str, sol_pre: float, sol_post: float, tok_pre: float | None, tok_post: float, mint: str = "MemeMint" + "1" * 36,
        fee: int = 5000, extra_keys: list[str] | None = None, wsol: tuple[float, float] | None = None) -> dict:
    keys = [{"pubkey": wallet}] + [{"pubkey": k} for k in (extra_keys or ["Router" + "2" * 38])]
    pre_tb = [] if tok_pre is None else [{"owner": wallet, "mint": mint, "uiTokenAmount": {"uiAmountString": str(tok_pre)}}]
    post_tb = [{"owner": wallet, "mint": mint, "uiTokenAmount": {"uiAmountString": str(tok_post)}}]
    if wsol:
        pre_tb.append({"owner": wallet, "mint": WSOL, "uiTokenAmount": {"uiAmountString": str(wsol[0])}})
        post_tb.append({"owner": wallet, "mint": WSOL, "uiTokenAmount": {"uiAmountString": str(wsol[1])}})
    return {"blockTime": 1_790_000_123, "transaction": {"message": {"accountKeys": keys}},
            "meta": {"err": None, "fee": fee, "preBalances": [int(sol_pre * 1e9), 0], "postBalances": [int(sol_post * 1e9), 0],
                     "preTokenBalances": pre_tb, "postTokenBalances": post_tb, "loadedAddresses": {"writable": [], "readonly": []}}}


def test_any_dex_swap_is_read_from_balance_changes():
    w = "Leader" + "9" * 38
    buy = parse_tx(_tx(w, 10.0, 8.999995, None, 5_000_000), w)            # spent 1 SOL (+ the 5000-lamport fee) on 5M tokens
    assert buy and buy["side"] == "buy" and abs(buy["sol"] - 1.0) < 1e-6 and buy["tokens"] == 5_000_000
    assert abs(buy["price_sol"] - 2e-7) < 1e-12
    assert buy["wallet_sol_before"] == 10.0 and buy["tokens_after"] == 5_000_000      # their balances, for sizing and sells
    sell = parse_tx(_tx(w, 9.0, 11.499995, 5_000_000, 0), w)              # sold the bag for 2.5 SOL
    assert sell["tokens_before"] == 5_000_000 and sell["tokens_after"] == 0
    assert sell and sell["side"] == "sell" and abs(sell["sol"] - 2.5) < 1e-6 and sell["tokens"] == 5_000_000
    wrapped = parse_tx(_tx(w, 5.0, 4.999995, None, 1000, wsol=(2.0, 1.0)), w)   # paid with wrapped SOL
    assert wrapped and wrapped["side"] == "buy" and abs(wrapped["sol"] - 1.0) < 1e-6
    assert parse_tx(_tx(w, 5.0, 4.999995, 0, 0), w) is None                 # no token moved: not a swap
    failed = _tx(w, 5.0, 4.0, None, 10)
    failed["meta"]["err"] = {"InstructionError": [0, "x"]}
    assert parse_tx(failed, w) is None and parse_tx(_tx(w, 5.0, 4.0, None, 10), "Someone" + "3" * 37) is None


def test_seen_drops_the_second_report_of_a_trade():
    s = Seen(3)
    assert s.add("a") and not s.add("a") and s.add("b") and s.add("c") and s.add("d") and s.add("a")   # bounded: old ones expire


def test_wallet_notifications_become_copy_signals_and_lookups():
    async def run():
        trades, prices, looked = [], [], []

        async def on_trade(t):
            trades.append(t)

        async def on_price(p):
            prices.append(p)
        cw = ChainWatcher(Endpoints(), on_trade, on_price)
        sent = []

        class WS:
            async def send(self, m):
                sent.append(m)
        cw.ws = WS()
        leader = b58(pk(9))
        await cw.sync({leader}, {b58(pk(7))})
        assert len(sent) == 2 and all('"logsSubscribe"' in m for m in sent)
        rid_wallet = next(r for r, (k, _) in cw.pending.items() if k == "wallet")
        await cw.on_message({"jsonrpc": "2.0", "id": rid_wallet, "result": 77})
        assert cw.subs[77] == ("wallet", leader)
        note = lambda logs, sig: {"method": "logsNotification", "params": {"subscription": 77, "result": {"value": {
            "signature": sig, "err": None, "logs": logs}}}}
        await cw.on_message(note(logs_with(trade_event(user=pk(9), sol=2.0), trade_event(user=pk(5))), "SIG1"))
        assert len(trades) == 1 and trades[0]["side"] == "buy" and trades[0]["sol"] == 2.0 and trades[0]["source"] == "chain"
        assert len(prices) == 2                                              # both trades priced the coin
        cw._lookup = lambda w, s, t0, slot=None: looked.append((w, s)) or asyncio.sleep(0)
        await cw.on_message(note(["Program log: Instruction: Route"], "SIG2"))   # a Jupiter swap: needs the transaction
        await asyncio.sleep(0)
        assert looked == [(leader, "SIG2")]
        await cw.sync(set(), {b58(pk(7))})                                     # wallet removed: unsubscribed
        assert '"logsUnsubscribe"' in sent[-1] and 77 not in cw.subs
    asyncio.run(run())


def test_endpoints_prefer_custom_then_helius_then_public():
    ep = Endpoints()
    assert "mainnet-beta" in ep.ws or ep.ws.startswith("ws")
    ep.helius_key = "abc"
    assert "helius" in ep.ws and "helius" in ep.http
    ep.custom_http, ep.custom_ws = "https://my.node/x?token=1", "wss://my.node/x?token=1"
    assert ep.ws.startswith("wss://my.node") and ep.http.startswith("https://my.node") and Endpoints.safe(ep.ws) == "wss://my.node/x"
