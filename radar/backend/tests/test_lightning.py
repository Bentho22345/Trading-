"""PumpPortal Lightning: one POST with the API key; PumpPortal signs and lands it; errors surface instead of passing silently."""
import asyncio
import json

import httpx
import pytest

from radar.solwallet import TradeError, TradingWallet


def test_lightning_request_and_errors():
    seen = []

    def handler(req: httpx.Request) -> httpx.Response:
        seen.append(req)
        body = json.loads(req.content)
        if body["mint"] == "BAD":
            return httpx.Response(400, json={"errors": ["Insufficient funds"]})
        return httpx.Response(200, json={"signature": "5ig", "errors": []})

    async def run():
        w = TradingWallet(None, None)
        w.client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        with pytest.raises(TradeError):
            await w.lightning_buy("M", 0.1, 25, 0.001)                  # no key yet
        w.lightning_key = "K" * 40
        r = await w.lightning_buy("M", 0.25, 25, 0.001)
        assert r == {"sig": "5ig", "route": "lightning"}
        req = seen[-1]
        body = json.loads(req.content)
        assert req.url.path == "/api/trade" and req.url.params["api-key"] == "K" * 40
        assert body == {"action": "buy", "mint": "M", "amount": 0.25, "denominatedInSol": "true", "slippage": 25,
                        "priorityFee": 0.001, "pool": "auto", "skipPreflight": "true"}
        w.jito_tip = 0.0002
        await w.lightning_sell("M", 123.0, True, 25, 0.001)
        assert json.loads(seen[-1].content)["jitoOnly"] == "true"                  # Jito on: Lightning lands through Jito only
        assert json.loads(seen[-1].content)["amount"] == "100%" and json.loads(seen[-1].content)["action"] == "sell"
        with pytest.raises(TradeError, match="Insufficient funds"):
            await w.lightning_buy("BAD", 0.25, 25, 0.001)
    asyncio.run(run())
