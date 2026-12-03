"""Upgrading from the old all-in-one database (or a broken file) never stops startup, and never loses the wallet or keys."""
import asyncio
import sqlite3

from radar.db import DB


def test_old_database_is_rebuilt_keeping_wallet_keys_and_accounts(tmp_path):
    path = tmp_path / "radar.db"
    with sqlite3.connect(path) as c:
        c.execute("PRAGMA journal_mode=WAL")
        c.execute("CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT, updated REAL)")
        c.execute("INSERT INTO kv VALUES ('autopilot:wallet', '{\"pubkey\": \"P\", \"secret_enc\": \"ENC\"}', 1)")
        c.execute("CREATE TABLE connectors (id TEXT PRIMARY KEY, secrets_enc TEXT, status TEXT, last_test REAL, last_msg TEXT)")
        c.execute("INSERT INTO connectors VALUES ('helius', 'ENCKEY', 'ok', 1, 'fine')")
        c.execute("CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT UNIQUE NOT NULL, pw_hash TEXT NOT NULL, role TEXT, "
                  "verified INTEGER, created REAL, last_login REAL, name TEXT)")
        c.execute("INSERT INTO users (email, pw_hash, role) VALUES ('me@x.com', 'h', 'owner')")
        c.execute("CREATE TABLE pump_trades (mint TEXT, ts REAL, side TEXT, sol REAL, tokens REAL, trader TEXT, mcap_sol REAL, signature TEXT, sol_usd REAL)")
        c.executemany("INSERT INTO pump_trades VALUES (?,?,?,?,?,?,?,?,?)", [("M", i, "buy", 1, 1, "T", 30, f"s{i}", 150) for i in range(5000)])
        c.execute("CREATE TABLE tokens (address TEXT PRIMARY KEY)")

    async def run():
        db = DB(path)
        await db.open()
        names = {r["name"] for r in await db.all("SELECT name FROM sqlite_master WHERE type='table'")}
        assert "pump_trades" not in names and "tokens" not in names and "copy_positions" in names
        assert (await db.one("SELECT value FROM kv WHERE key='autopilot:wallet'"))["value"].startswith('{"pubkey": "P"')
        assert (await db.one("SELECT secrets_enc FROM connectors WHERE id='helius'"))["secrets_enc"] == "ENCKEY"
        assert (await db.one("SELECT role FROM users WHERE email='me@x.com'"))["role"] == "owner"
        await db.close()
        db2 = DB(path)                                                   # a second start: nothing to rebuild, data still there
        await db2.open()
        assert (await db2.one("SELECT COUNT(*) n FROM kv"))["n"] == 1
        await db2.close()
    asyncio.run(run())
    assert any(p.name.startswith("radar.db.pre-copy-") for p in tmp_path.iterdir())   # old file set aside (plenty of disk here)


def test_an_unreadable_file_is_kept_aside_and_the_app_still_starts(tmp_path):
    path = tmp_path / "radar.db"
    path.write_bytes(b"this is not a database" * 100)

    async def run():
        db = DB(path)
        await db.open()
        await db.exec("INSERT INTO kv (key, value, updated) VALUES ('a', '1', 0)")
        assert (await db.one("SELECT value FROM kv WHERE key='a'"))["value"] == "1"
        await db.close()
    asyncio.run(run())
    kept = [p for p in tmp_path.iterdir() if p.name.startswith("radar.db.pre-copy-")]
    assert kept and kept[0].read_bytes().startswith(b"this is not a database")
