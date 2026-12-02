# Changelog

Every change to sizing, risk or exit behaviour is recorded here and announced
on Telegram at startup (spec: never change behaviour silently).

## Unreleased

### 2026-12-02 — Mayhem-mode coins are ignored entirely (operator decision)
- Leader trades in pump.fun **mayhem-mode** coins (bonding curve or PumpSwap
  pool flagged `is_mayhem_mode`) are never copied, by any route (native or
  Jupiter). Skip reason: `MAYHEM_COIN`.
- A buy is copied only when the coin is *verifiably* not mayhem: from the
  pump TradeEvent in the leader's tx, the streamed curve account, or the
  streamed PumpSwap pool. If none of these is available yet, the buy is
  skipped as `MAYHEM_UNVERIFIED`. Sells of mayhem coins can't occur, since no
  position is ever opened.
- Why: a fixture check (`crates/venues/tests/trade_event.rs`) showed some
  mayhem trades report zero fees and do not follow the constant-product
  curve, so they can't be quoted reliably.
