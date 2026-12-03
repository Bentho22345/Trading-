"""SQLite storage (WAL). One writer connection plus read-only readers; every row carries a timestamp."""
from __future__ import annotations

import asyncio
from pathlib import Path
from typing import Any, Iterable

import aiosqlite

SCHEMA = """
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT, updated REAL);
CREATE TABLE IF NOT EXISTS connectors (
  id TEXT PRIMARY KEY, secrets_enc TEXT, status TEXT, last_test REAL, last_msg TEXT
);
CREATE TABLE IF NOT EXISTS alerts (
  id INTEGER PRIMARY KEY AUTOINCREMENT, ts REAL NOT NULL, kind TEXT, severity TEXT, title TEXT, body TEXT,
  token_address TEXT, dedupe TEXT, delivered_json TEXT
);
CREATE INDEX IF NOT EXISTS alerts_ts ON alerts(ts DESC);
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT UNIQUE NOT NULL, pw_hash TEXT NOT NULL, role TEXT DEFAULT 'member',
  verified INTEGER DEFAULT 0, created REAL, last_login REAL, name TEXT
);
CREATE TABLE IF NOT EXISTS sessions (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, created REAL, expires REAL, last_seen REAL, ua TEXT, ip TEXT, remember INTEGER
);
CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
CREATE TABLE IF NOT EXISTS email_tokens (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, kind TEXT, created REAL, expires REAL, used INTEGER DEFAULT 0
);

-- copy trading: the wallets you follow, every trade they make that Radar saw, our copies, and every order
CREATE TABLE IF NOT EXISTS copy_wallets (
  address TEXT PRIMARY KEY, label TEXT, enabled INTEGER DEFAULT 1, size_sol REAL, added REAL, notes TEXT
);
CREATE TABLE IF NOT EXISTS copy_trades (
  id INTEGER PRIMARY KEY AUTOINCREMENT, ts REAL NOT NULL, wallet TEXT NOT NULL, sig TEXT UNIQUE, mint TEXT, symbol TEXT,
  side TEXT, sol REAL, tokens REAL, price_sol REAL, mcap_sol REAL, source TEXT, detect_ms REAL, action TEXT, position_id INTEGER
);
CREATE INDEX IF NOT EXISTS copy_trades_ts ON copy_trades(ts DESC);
CREATE INDEX IF NOT EXISTS copy_trades_wallet ON copy_trades(wallet, ts DESC);
CREATE TABLE IF NOT EXISTS copy_positions (
  id INTEGER PRIMARY KEY AUTOINCREMENT, mode TEXT NOT NULL, wallet TEXT NOT NULL, mint TEXT NOT NULL, symbol TEXT,
  opened REAL NOT NULL, entry_price_sol REAL, leader_price_sol REAL, sol_in REAL, tokens REAL, tokens_left REAL, sol_out REAL DEFAULT 0,
  peak_price_sol REAL, last_price_sol REAL, status TEXT, closed REAL, exit_reason TEXT, pnl_sol REAL, buy_sig TEXT,
  leader_sig TEXT, curve_s REAL, play TEXT, meta_json TEXT
);
CREATE INDEX IF NOT EXISTS copy_positions_status ON copy_positions(status, mode);
CREATE TABLE IF NOT EXISTS copy_orders (
  id INTEGER PRIMARY KEY AUTOINCREMENT, ts REAL NOT NULL, mode TEXT, position_id INTEGER, side TEXT, mint TEXT, symbol TEXT,
  sol REAL, tokens REAL, price_sol REAL, sig TEXT, status TEXT, error TEXT, reason TEXT, latency_ms REAL
);
CREATE INDEX IF NOT EXISTS copy_orders_ts ON copy_orders(ts DESC);
CREATE TABLE IF NOT EXISTS copy_equity (ts REAL NOT NULL, mode TEXT, equity REAL);
"""

# tables from the old all-in-one terminal: dropped once on upgrade so their (large) data stops taking disk
OLD_TABLES = ("tokens", "pairs", "price_ticks", "safety_reports", "pump_trades", "trending", "news", "market", "api_usage",
              "custom_sources", "custom_items", "watchlist", "authors", "social_events", "narratives", "narrative_tokens",
              "flash_events", "signals", "paper_trades", "positions", "wallets", "wallet_trades", "wallet_positions", "wallet_pnl",
              "wallet_board", "wallet_external", "holder_snapshots", "image_hashes", "dev_launches", "snipe_calls", "strategies",
              "strategy_hits", "playbook_sources", "wallet_intel", "yt_videos", "ai_labels", "x_accounts", "x_tweets", "x_spawns",
              "x_calls", "x_events", "trend_items", "auto_positions", "auto_equity", "brain_examples", "auto_orders", "token_stories",
              "launch_watches", "traders", "trader_trades", "trader_stats", "sol_prices", "briefs")


class DB:
    def __init__(self, path: Path):
        self.path = path
        self.conn: aiosqlite.Connection | None = None
        self.readers: list[aiosqlite.Connection] = []     # read-only connections: pages never queue behind background writes
        self._ri = 0

    async def open(self) -> None:
        if str(self.path) != ":memory:":
            self.path.parent.mkdir(parents=True, exist_ok=True)
        # autocommit: each write is its own (cheap, WAL + synchronous=NORMAL) transaction, so a write is one
        # thread hop instead of two (execute + commit). Bulk writes wrap themselves in BEGIN/COMMIT (see many()).
        self.conn = await aiosqlite.connect(self.path, isolation_level=None)
        self.conn.row_factory = aiosqlite.Row
        for pragma in ("journal_mode=WAL", "synchronous=NORMAL", "temp_store=MEMORY", "cache_size=-32768",
                       "mmap_size=67108864", "busy_timeout=5000", "journal_size_limit=67108864"):
            await self.conn.execute(f"PRAGMA {pragma}")
        self._bulk = asyncio.Lock()
        await self.migrate()
        await self.conn.executescript(SCHEMA)
        await self._drop_old()
        if str(self.path) != ":memory:":
            import os
            for _ in range(int(os.environ.get("RADAR_DB_READERS", "2"))):
                r = await aiosqlite.connect(self.path, isolation_level=None)
                r.row_factory = aiosqlite.Row
                for pragma in ("query_only=1", "temp_store=MEMORY", "cache_size=-8192", "mmap_size=67108864", "busy_timeout=5000"):
                    await r.execute(f"PRAGMA {pragma}")
                self.readers.append(r)

    def _reader(self) -> aiosqlite.Connection:
        """A read connection, round-robin. While a bulk transaction is open on the writer, reads go to the writer so a
        coroutine always sees rows it just wrote (they may sit in that open transaction)."""
        assert self.conn
        if not self.readers or self._bulk.locked():
            return self.conn
        self._ri = (self._ri + 1) % len(self.readers)
        return self.readers[self._ri]

    async def migrate(self) -> None:
        """Add columns that newer versions introduced to tables created by older versions (SQLite can't do it in CREATE)."""
        import re
        assert self.conn
        stmts = [re.sub(r"--[^\n]*", "", x) for x in SCHEMA.split(";")]
        for st in stmts:
            m = re.match(r"\s*CREATE TABLE IF NOT EXISTS (\w+)\s*\(", st)
            if not m:
                continue
            table, body = m.group(1), st[m.end():st.rindex(")")]
            async with self.conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name=?", (table,)) as cur:
                if not await cur.fetchone():
                    continue
            async with self.conn.execute(f"PRAGMA table_info({table})") as cur:
                have = {r[1] for r in await cur.fetchall()}
            body = re.sub(r"--[^\n]*", "", body)
            for part in re.split(r",(?![^()]*\))", body):
                part = part.strip()
                if not part or part.upper().startswith(("PRIMARY KEY", "UNIQUE", "FOREIGN")):
                    continue
                col = part.split()[0]
                if col in have:
                    continue
                ddl = re.sub(r"\bPRIMARY KEY\b|\bAUTOINCREMENT\b|\bUNIQUE\b|\bNOT NULL\b", "", part)
                await self.conn.execute(f"ALTER TABLE {table} ADD COLUMN {ddl}")

    async def _drop_old(self) -> None:
        assert self.conn
        async with self.conn.execute("SELECT name FROM sqlite_master WHERE type='table'") as cur:
            have = {r[0] for r in await cur.fetchall()}
        for t in OLD_TABLES:
            if t in have:
                await self.conn.execute(f"DROP TABLE IF EXISTS {t}")

    async def close(self) -> None:
        for r in self.readers:
            await r.close()
        self.readers = []
        if self.conn:
            await self.conn.close()

    async def exec(self, sql: str, params: Iterable[Any] = ()) -> int:
        assert self.conn
        cur = await self.conn.execute(sql, tuple(params))
        return cur.lastrowid or cur.rowcount

    async def many(self, sql: str, rows: list[Iterable[Any]]) -> None:
        assert self.conn
        if not rows:
            return
        async with self._bulk:   # one transaction for the whole batch; the lock keeps two batches from nesting BEGINs
            await self.conn.execute("BEGIN")
            try:
                await self.conn.executemany(sql, [tuple(r) for r in rows])
            except BaseException:
                await self.conn.execute("ROLLBACK")
                raise
            await self.conn.execute("COMMIT")

    async def all(self, sql: str, params: Iterable[Any] = ()) -> list[dict[str, Any]]:
        async with self._reader().execute(sql, tuple(params)) as cur:
            return [dict(r) for r in await cur.fetchall()]

    async def one(self, sql: str, params: Iterable[Any] = ()) -> dict[str, Any] | None:
        async with self._reader().execute(sql, tuple(params)) as cur:
            r = await cur.fetchone()
            return dict(r) if r else None

    async def upsert(self, table: str, row: dict[str, Any], key: str | tuple[str, ...]) -> None:
        """Insert or update only the provided (non-None) columns."""
        cols = [k for k, v in row.items() if v is not None]
        keys = (key,) if isinstance(key, str) else key
        updates = ", ".join(f"{c}=excluded.{c}" for c in cols if c not in keys)
        sql = (f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' for _ in cols)}) "
               f"ON CONFLICT({', '.join(keys)}) DO " + (f"UPDATE SET {updates}" if updates else "NOTHING"))
        await self.exec(sql, [row[c] for c in cols])
