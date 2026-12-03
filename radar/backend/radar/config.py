"""Runtime settings (environment variables)."""
from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path


def _env(name: str, default: str) -> str:
    return os.environ.get(name, default)


def _i(name: str, default: int) -> int:
    return int(os.environ.get(name, default))


@dataclass(frozen=True)
class Settings:
    db_path: Path = field(default_factory=lambda: Path(_env("RADAR_DB_PATH", "data/radar.db")))
    web_dir: Path = field(default_factory=lambda: Path(_env("RADAR_WEB_DIR", "../web/out")))
    cors_origins: tuple[str, ...] = field(
        default_factory=lambda: tuple(o for o in _env("RADAR_CORS_ORIGINS", "http://localhost:3000").split(",") if o)
    )

    pumpportal_ws: str = field(default_factory=lambda: _env("PUMPPORTAL_WS_URL", "wss://pumpportal.fun/api/data"))
    max_trade_subscriptions: int = field(default_factory=lambda: _i("MAX_TRADE_SUBS", 300))


settings = Settings()
