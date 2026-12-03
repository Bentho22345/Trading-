"""Small JSON key-value store on the kv table (settings, the demo pot, the trading wallet, the brains' memory)."""
from __future__ import annotations

import json
import time
from typing import Any

from .db import DB


class Config:
    def __init__(self, db: DB) -> None:
        self.db = db

    async def load(self) -> None:
        return None

    async def kv_get(self, key: str, default: Any = None) -> Any:
        row = await self.db.one("SELECT value FROM kv WHERE key=?", (key,))
        return json.loads(row["value"]) if row else default

    async def kv_set(self, key: str, value: Any) -> None:
        await self.db.upsert("kv", {"key": key, "value": json.dumps(value), "updated": time.time()}, "key")
