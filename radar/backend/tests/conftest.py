"""Tests never touch the network or your data: a throwaway database, and every upstream pointed at a dead local port."""
import os
import tempfile

_tmp = tempfile.mkdtemp(prefix="radar-test-")
os.environ.setdefault("RADAR_DB_PATH", os.path.join(_tmp, "radar.db"))
os.environ.setdefault("RADAR_WEB_DIR", os.path.join(_tmp, "no-web"))
os.environ.setdefault("SOLANA_WS_URL", "ws://127.0.0.1:9")
os.environ.setdefault("SOLANA_RPC_URL", "http://127.0.0.1:9")
os.environ.setdefault("JUPITER_PRICE_URL", "http://127.0.0.1:9/price")
os.environ.setdefault("JUPITER_TOKENS_URL", "http://127.0.0.1:9/tokens")
os.environ.setdefault("PUMPPORTAL_WS_URL", "ws://127.0.0.1:9")
os.environ.pop("RADAR_PASSWORD", None)
