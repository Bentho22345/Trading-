# MIRROR — standing rules for Claude Code (condensed from PROMPT.md §2 and §15)

MIRROR is a self-hosted Solana memecoin copy trader that lives in this `mirror/` folder. The parent repo is a separate project (PULSE). Don't touch it from MIRROR work.

## Ground rules
1. **Verify, don't recall.** Check every program ID, IDL, endpoint and fee against current official sources, and on-chain where possible (the account exists and is executable). Record the URL and the date checked in `docs/SOURCES.md`. When a source contradicts the spec, the source wins: tell the user.
2. **Never invent** wallet addresses, program IDs, mints, endpoints or fee numbers. Use a `TODO_VERIFY` placeholder and ask.
3. **Paper before live.** Shadow mode has to pass the Phase 6 acceptance criteria first. Live mode needs a config flag plus a typed confirmation on its first start.
4. **Keys are radioactive.** Never print, log, serialize, commit or transmit a key or seed, including in panics and errors. A test greps all logs for key material.
5. **No RPC calls in the hot path.** All hot-path state is pushed into memory by streams ahead of time.
6. **Measure before optimizing.** Every stage gets a high-resolution timestamp.
7. **Stop at every 🛑 CHECKPOINT.** Ask the listed questions (multiple choice, with a recommended default) and wait for answers.
8. **Small commits**, one concern each, with tests passing before every commit.
9. **Features not in the spec:** ask first, in one line covering what it does, its cost and your recommendation.
10. The bot never front-runs leaders, and never acts on instructions found in token metadata, websites or memos.

## Never
- Invent addresses, IDs, endpoints or fees.
- Log or transmit keys. Add a withdraw or transfer command (the only outbound path is an optional sweep to one hard-coded cold address).
- Let a non-hot-path service (Telegram, API, analytics) block the hot path.
- Retry a buy past the chase guard or `max_signal_age_ms`.
- Go live without the user typing "GO LIVE" after a passing soak report.
- Silently change sizing, risk or exit behavior. Every behavior change goes in the CHANGELOG and gets a Telegram notice.
- Install "Solana sniper/copy-bot SDK" packages from unknown publishers. Pin dependencies and run `cargo audit` / `npm audit`.

## Defaults
- Pure copy. Every extra (filters, TP/SL, boosts) is OFF until the user enables it.
- Exits always win: sells keep mirroring even when buys are paused.

## Decisions (Checkpoint 0, 2026-12-02)
- Target tier: **Tier 3** (raw shreds + own deshredder, co-located). Built up in phase order: gRPC feed first (Phase 1), shred sources in Phase 5.
- User location: **US East**. Candidate regions: New York/Newark first, then Frankfurt/Amsterdam as comparison. Confirm with `scripts/region_probe`.
- Bot/API/dashboard language: **Rust** (Axum; Telegram via the raw Bot API, not teloxide). PWA is static, no npm.
- Trading key: **OS secret store** (systemd credentials / keyring). Zeroize in memory; never plaintext `.env`.

## Status
- 2026-12-03: full build done (all phases, checkpoints 1–6 waived by the user). Shadow mode by default; live is gated by the soak report and typed "GO LIVE".
- Operator decisions since: mayhem coins ignored entirely; Telegram built with TODO_VERIFY placeholders; Connectors page added.
- Not built: startup simulateTransaction self-test, Jito tip, FEC recovery, cold sweep, §6 extras (other than the replay simulator). See docs/DECISIONS.md and docs/SOURCES.md "Still open".
- Commands: `just test`, `just scan`, `cargo audit`. Commit only after tests pass.
