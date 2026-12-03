# SOURCES — verification log

**Checked:** 2026-12-02 (Phase 0)

## How this was checked, and its limits
This session's network blocks direct page fetches (docs.raydium.io, helius.dev, deepwiki.com and docs.solanatracker.io all failed DNS) and Solana RPC (`api.mainnet-beta.solana.com` was refused by the proxy). That left web search over official docs, plus several independent secondary sources to cross-check.

Status values used below:
- **S1:** confirmed by an official source, seen through a search snippet.
- **S2:** confirmed by at least two independent secondary sources (Bitquery, Helius parsed-data, Solana Tracker, crates).
- **ONCHAIN:** account fetched from `api.mainnet-beta.solana.com` on 2026-12-02 (cluster slot 476,737,678) and seen to be executable, owned by `BPFLoaderUpgradeab1e11111111111111111111111`.

**Update (same day):** network access was granted, and all 8 venue program IDs plus the Pump fee program are now **ONCHAIN**-verified. The "Last upgrade slot" column is the baseline for the venue version guard.

Until a row reaches ONCHAIN, code must load these values from config, not from constants, and startup must check them on-chain (`getAccountInfo` → `executable == true`, owner = an upgradeable BPF loader). Startup must also record the program-data slot for the venue version guard (§5.2).

---

## Program IDs

| Venue | Program ID | Status | Sources |
|---|---|---|---|
| Pump.fun bonding curve | `6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P` | **ONCHAIN** · last upgrade slot 474,715,515 (about 9 days ago!) | pump-public-docs (via DocSearch/DeepWiki), Helius parsed-data, `pumpfun` crate |
| PumpSwap AMM | `pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA` | **ONCHAIN** · last upgrade slot 471,854,493 | pump-public-docs (DeepWiki), Solana Tracker, Bitquery, `carbon-pump-swap-decoder` |
| Pump fee program | `pfeeUxB6jkeY1Hxd7CsFCAjcbHA9rWtchMGdZ6VojVZ` | **ONCHAIN** | Fixed address in the official `pump.json` / `pump_amm.json` IDLs (`idl/pump/`) |
| Raydium LaunchLab | `LanMV9sAd7wArD4vJFi2qDdfnVhFxYSUg6eADduJ3uj` | **ONCHAIN** · last upgrade slot 446,221,802 | Helius parsed-data, Bitquery, devrels.xyz, `raydium-launchlab-sdk`. Chainstack labels it wrongly as AMM v4. |
| Raydium CPMM | `CPMMoo8L3F4NbTegBCKVNunggL7H1ZpdTHKxQB5qKP1C` | **ONCHAIN** · last upgrade slot 463,522,946 | docs.raydium.io/reference/program-addresses (snippet) |
| Raydium AMM v4 | `675kPX9MHTjS2zt1qfr1NYHuzeLXfQM9H24wFSUt1Mp8` | **ONCHAIN** · last upgrade slot 445,763,204 | docs.raydium.io/reference/program-addresses (snippet). The Raydium IDL page mislabels it under LaunchLab, so treat the program-addresses page as canonical. |
| Meteora DBC | `dbcij3LWUppWqq96dh6gJWwBifmcGfLSB5D4DuSMaqN` | **ONCHAIN** · last upgrade slot 457,502,600 | Meteora TS SDK reference, MeteoraAg/dynamic-bonding-curve repo |
| Meteora DAMM v2 (`cp_amm`) | `cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG` | **ONCHAIN** · last upgrade slot 457,080,014 | Meteora docs, Bitquery |
| Meteora DAMM v1 | `Eo7WjKq67rjJQSZxS6z3YkapzY3eMj6Xy8X5EQVn5UaB` | **ONCHAIN** · last upgrade slot 468,782,174 | Search results (DBC pools can graduate to v1 too) |
| Jupiter aggregator v6 | `TODO_VERIFY` | not checked yet | — |
| Jito tip accounts (8) | `TODO_VERIFY` | not checked yet | Fetch at runtime from the block engine `getTipAccounts`; never hardcode |
| Terminal routers (Axiom, GMGN, Photon, BullX, Trojan, BonkBot) | `TODO_VERIFY` | not checked yet | Must be derived from real fixture transactions in Phase 2 |

## Pump.fun account layout (official IDL + breaking-change doc, fetched 2026-12-02)
Files are saved in `idl/pump/`. Source: `raw.githubusercontent.com/pump-fun/pump-public-docs/main/idl/` and `.../docs/BREAKING_FEE_RECIPIENT.md`.
- **Curve:**
  - `buy` (disc `[102,6,61,18,1,218,235,234]`) and `buy_exact_sol_in` (`[56,252,116,8,158,223,205,95]`): 16 named accounts in the IDL, ending `... global_volume_accumulator, user_volume_accumulator, fee_config, fee_program`.
  - `sell` (`[51,230,133,164,1,127,131,173]`): 14 named accounts.
- **AMM:**
  - `buy` (same discriminator as the curve buy) and `buy_exact_quote_in` (`[198,46,21,82,180,217,232,112]`): 23 named accounts.
  - `sell`: 21 named accounts.
- **The IDL lags the live program.** The 2026-04-28 upgrade requires trailing accounts the IDL doesn't list:
  - Curve: `bonding_curve_v2`, then one of the 8 new fee recipients (mutable). Buy = 18 accounts. Sell = 16 (17 for cashback coins).
  - AMM: `pool_v2`, then a fee recipient (readonly), then that recipient's quote-mint ATA (mutable). Buy = 26 or 27. Sell = 24 (26 for cashback coins).
  - The 8 fee recipients are listed in `idl/pump/BREAKING_FEE_RECIPIENT.md`.
- **The curve was upgraded again at slot 474,715,515 (about 9 days ago), with no public note found yet.** Decoders must be built from real recent mainnet transactions (fixtures), not from the IDL alone. Reference SDKs: `@pump-fun/pump-sdk` and `@pump-fun/pump-swap-sdk` (versions at the time of the change: 1.33.0 and 1.15.0; check for newer).

## Protocol changes that affect us (newer than the spec, or contradicting it)

1. **Pump.fun has been upgraded several times in 2026.**
   - Buy and sell now take trailing `fee_config` and `fee_program` accounts (community index report: buy idx 14/15, sell idx 12/13).
   - The 2026-04-28 upgrade added a mutable fee-recipient account (one of 8) after `bonding-curve-v2`. Bonding-curve buy now takes about 18 accounts.
   - A "cashback" upgrade introduced Custom:6024 overflow errors for stale builders.
   - The PumpSwap buy account count is disputed (26 vs 27, pump-public-docs issue #40).
   - Buy and sell discriminators are the same on the curve and the AMM, so **always classify by program ID**.
   - Creator fees: on the curve, a `creator_vault` PDA (seed `"creator-vault"` + creator); after migration, an AMM `coin_creator` vault.
   - **Action:** pull the IDL from `github.com/pump-fun/pump-public-docs/idl` and the official SDK before writing the decoder or builder. The version guard is essential here.
2. **Raydium LaunchLab:** changelog entries dated 2026-08-17 ("CPMM-only platform config", meaning graduations go to CPMM) and 2026-09-09 ("Anchor 1 and excess lamports"). Contents not read yet, because the page was blocked. **Action:** read both before writing the LaunchLab builder.
3. **Meteora:** a DAMM v2 update added `Swap2`, `EvtSwap2` and a rate limiter (now live). A DBC update adds a minimum base fee and error surplus (announced as coming soon). The decoder must handle both `Swap` and `Swap2`.
4. **Jupiter:** Swap API v2 at `https://api.jup.ag/swap/v2` is confirmed, and it merges Ultra and Metis (March 2026 changelog). For us, `GET /swap/v2/build` returns raw instructions with no Jupiter fee, which is the right fallback path. `/order` + `/execute` is the managed path. Default `slippageBps` is 50. The `userPublicKey` → `taker` rename is unconfirmed. The old Ultra and Metis APIs still respond but are no longer maintained.
5. **Jito:** ShredStream shut down on 2026-09-05 (confirmed), and Jito points users to DoubleZero Edge. BAM has been the primary block-assembly path since September 2025. BAM Direct Bundle Ingest is whitelist-only. The minimum bundle tip is still reported as 1,000 lamports (secondary sources only).
6. **Helius products:**
   - LaserStream mainnet needs **Business ($499/mo) or Professional ($999/mo)** (plan page effective 2026-04-07). It is metered at 2 credits per 0.1 MB.
   - Since then, all Helius WebSockets run on LaserStream. Enhanced WS (`transactionSubscribe`) is available on **Developer ($49/mo)**.
   - `preprocessedSubscribe` (decoded pre-execution transactions, about 8 ms ahead of processed) is public beta on **all paid plans**, at 0.1 credit per message. It carries no execution status, so it is speculative-mode only.
   - `preconfSubscribe` (Helius + BAM preconfirmations): endpoint `wss://beta.helius-rpc.com`, 10 credits per message, with a 300-credit minimum per slot that delivers anything. The stream has gaps; handle slots with no messages.
   - Raw shreds (UDP): **$1,000/mo per IP** ($800 on Professional). Region is auto-detected.
   - Sender: **Sender Max minimum tip 0.001 SOL; SWQOS-only minimum 0.000005 SOL** (matches the spec). Tips under 0.001 on Max go out best-effort over fewer paths.
7. **DoubleZero Edge:** a paid multicast shred feed, billed in USDC **per device per epoch (about 2 days): $30 / $60 / $100 by city tier** (figures stated as valid through May 2026, so recheck). DoubleZero claims p95 28 ms ahead of ShredStream and a 70%+ leader-shred lead (vendor claims). About 59% of stake is on its fiber.
8. **Triton:** usage-based (prepaid deposit around $125), with shreds ("Deshred") billed separately. Riptide (August 2026) is a faster path into Dragon's Mouth at the same price. No public rate card.
9. **Testing tooling:** Surfpool (now under solana-foundation/surfpool) does a lazy mainnet fork on top of LiteSVM. Anchor 1.0 (April 2026) makes Surfpool and LiteSVM the defaults. Versions seen: Surfpool 1.1.2, LiteSVM 0.11.0 (April 2026). Surfpool has no MEV or contention simulation.

## Source URLs
- Jito ShredStream docs: https://docs.jito.wtf/lowlatencytxnfeed/
- ShredStream shutdown coverage: https://orbitflare.com/blog/developers/jito-shredstream-shutdown-migration-guide, https://triport.io/compare/solana-shredstream-providers, https://rpcedge.com/blog/shredstream-alternatives
- DoubleZero: https://solanacompass.com/news/doublezero-removes-unauthorized-shred-retransmitters-claims-70-plus-lead-over-all-competitors, https://www.theblock.co/post/397715/doublezero-rolls-out-edge-a-low-latency-onchain-data-delivery-service-on-its-global-fiber-depin-infrastructure
- Helius: https://www.helius.dev/docs/data-streaming, https://www.helius.dev/docs/pre-confirmations/preconf-subscribe, https://www.helius.dev/docs/shred-delivery/raw-shreds, https://www.helius.dev/docs/billing/plans, https://www.helius.dev/docs/billing/credits, https://www.helius.dev/docs/sending-transactions/sender-max, https://www.helius.dev/docs/sending-transactions/sender-swqos-only, https://www.helius.dev/blog/laserstream-websockets
- Pump.fun: https://github.com/pump-fun/pump-public-docs (IDL folder), https://github.com/pump-fun/pump-public-docs/issues/40, https://t.me/s/pump_tech_updates, https://www.helius.dev/parsed-data/pump-fun/program, https://www.helius.dev/parsed-data/pump-fun/amm
- Raydium: https://docs.raydium.io/reference/program-addresses, https://docs.raydium.io/reference/changelog/2026-08-17-launchlab-cpmm-only-platform-config, https://docs.raydium.io/reference/changelog/2026-09-09-launchlab-anchor-1-and-excess-lamports, https://www.helius.dev/parsed-data/raydium/launchlab, https://docs.bitquery.io/docs/blockchain/Solana/launchpad-raydium/
- Meteora: https://docs.meteora.ag/developer-guides/dbc, https://github.com/MeteoraAg/dynamic-bonding-curve, https://t.me/s/meteora_dev, https://docs.bitquery.io/docs/blockchain/Solana/Meteora-DAMM-v2-API/
- Jupiter: https://developers.jup.ag/changelog/2026-03, https://dev.jup.ag/docs/swap/v2/migration.md
- Jito BAM and tips: https://solanacompass.com/news/jito-announces-bam-direct-bundle-ingest-routing-solana-bundles-past-the-block-engines-50ms-hop, https://chainstack.com/jito-explained-bundles-tips-mev-solana/
- Triton: https://www.triton.one/products/streaming, https://rpcfast.com/blog/triton-one-alternatives-solana
- Surfpool and LiteSVM: https://docs.chainstack.com/docs/solana-surfpool, https://docs.chainstack.com/docs/solana-litesvm-testing, https://solana.com/docs/tools/surfpool/rpc/overview

## Build-out findings (2026-12-02, network granted)

### Pump.fun: the IDL now in `idl/pump/` is from `@pump-fun/pump-sdk@4.3.1` (published 2026-10-22)
The previous public-docs IDL was stale. The SDK-embedded IDL explains the slot-474,715,515 upgrade:
- **New instruction families:**
  - `buy_v2` / `buy_exact_quote_in_v2` (27 accounts) and `sell_v2` (26).
  - `buy_v3` / `buy_exact_quote_in_v3` / `sell_v3` (17 accounts).
  - All take `base_mint`, `quote_mint`, `base_token_program` and `quote_token_program`, i.e. the curve is now quote-mint generic.
- **SOL curves:** the curve stores `quote_mint = Pubkey::default()`, which we normalise to WSOL. In 5 real v3 txs the user's WSOL ATA had 0 lamports before and after, so it does not need to exist. The buyback fee recipient is one of the 8 listed wallets itself. `partial_fill` is sent as `0`.
- **v3 has no cashback support.** Cashback coins go through the Jupiter fallback.
- **New coins use Token-2022.** We take the base token program from the instruction or the mint owner, never assume.
- **Fees:**
  - From `FeeConfig` (PDA `["fee_config", trading_program]` under the fee program), with tiers chosen by market cap = vqr × supply / vtr. Supply is 1e15 unless mayhem mode.
  - Creator fee only when creator ≠ default. A per-curve `creator_fee_bps` overrides it when `creator_fee_configurable`.
- **Cross-check:** fixture tests compare our meta-derived token amount with pump's own self-CPI `TradeEvent` (instruction prefix `e445a52e51cb9a1d`). They match exactly.
- **PumpSwap v2 (17 accounts):**
  - Used for non-cashback pools.
  - The buyback recipient is passed as `ATA(buyback_wallet, quote_mint)`.
  - Pricing reserve = pool quote account + `pool.virtual_quote_reserves` (i128). Accrued `protocol_fees` + `creator_fees` are not withdrawable.

### Fixtures (`fixtures/<venue>/`, 12 successful mainnet txs each, slot ~476.74M)
Fetched with `scripts/fetch_fixtures.py`. These are raw program activity, so they include bots, arbs and non-SOL pairs. Results:
- 64 of 96 decode as SOL trades. Every venue is covered: CPMM 2, others 6–12.
- The rest are, correctly, non-SOL pairs (USDC, xStocks, ANTB), token-to-token routes, multi-swap arbs with no net change, or dust bots whose tokens go to a different owner than the fee payer.
- The raw (pre-execution) decoder agrees with the meta decoder on all 36 top-level single-direction trades.
- **Observed:** leaders sometimes use **non-ATA token accounts** (temporary WSOL accounts, custom base accounts). The raw decoder therefore resolves token accounts through LeaderState and returns nothing when it cannot tell the direction (it waits for meta).

### Other verified values
- Jupiter v6 program `JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4`: ONCHAIN executable.
- Memo programs `MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr` (owner BPFLoader2) and `Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo` (owner BPFLoader1): ONCHAIN executable. These are used only to recognise "plumbing" programs.
- Helius Sender tip accounts (10) are from https://www.helius.dev/docs/sending-transactions/sender. Every Sender tx must carry a tip transfer to one of them **and** a compute-unit-price instruction.
- **Helius endpoints, from the docs (not reachable from this sandbox, so to be tested on the server):**
  - Sender: `https://beta.helius-rpc.com/fast?api-key=` (WSS on the same path). `swqos_only=true` and `mev-protect=true` are query flags.
  - `preconfSubscribe` and `preprocessedSubscribe`: `wss://beta.helius-rpc.com/?api-key=`, binary frames. Layouts are in `crates/signal`.
  - LaserStream: `https://laserstream-mainnet-ewr.helius-rpc.com`. EWR is the closest to US East; other regions are pitt, slc, lax, lon, ams, fra, tyo, sgp.
- **Solana transaction format v1 (SIMD-0385)** exists alongside legacy and v0. Parsing uses `agave-transaction-view` 10.1.0, which handles all three.

## Still open
- Raydium LaunchLab changelogs (2026-08-17 / 09-09) not yet read in full; LaunchLab executes via the Jupiter fallback until then.
- Jito tip-account retrieval and BAM endpoints; Jito sender is off by default.
- Jupiter Swap v2 API key requirement: the config reads `JUPITER_API_KEY` from the environment if set.
- Native builders must be checked with `simulateTransaction` (sigVerify false, real funded signer) on the server before first use. **The automatic startup self-test is not built yet** (see DECISIONS); do this by hand before going live.
- Region RTT: `scripts/region_probe` is built; it must run from the candidate servers (no direct DNS from the build sandbox).
- **Telegram Bot API (all `TODO_VERIFY`; core.telegram.org was unreachable from the sandbox):** base `https://api.telegram.org/bot<token>/<method>`; `getUpdates` {offset, timeout, allowed_updates}; `sendMessage` {chat_id, text, parse_mode "HTML", reply_markup.inline_keyboard}; `answerCallbackQuery`; `getMe`; 429 responses carry `parameters.retry_after`; message text ≤ 4096 chars; callback data ≤ 64 bytes. Check each against https://core.telegram.org/bots/api before enabling Telegram.
- Pump `creator_fee_configurable` semantics: `TODO_VERIFY`.
- Sweep to a cold address: config field validated, feature not implemented (no outbound transfer code exists at all).

## Findings, 2026-12-02/03

### Pump TradeEvent (self-CPI event, verified against fixtures)
- Instruction data = 8-byte anchor event prefix `e445a52e51cb9a1d`, then discriminator `[189,219,127,211,78,230,97,238]`, then: mint, sol_amount, token_amount, is_buy, user, timestamp, virtual_sol/token_reserves, real_sol/token_reserves, fee_recipient, fee_basis_points, fee, creator, creator_fee_basis_points, creator_fee, track_volume, total_unclaimed_tokens, total_claimed_tokens, current_sol_volume, last_update_timestamp, ix_name (u32 length + bytes), mayhem_mode, cashback_fee_basis_points, cashback, buyback_fee_basis_points, buyback_fee, shareholders (vec of 34-byte entries), quote_mint, quote_amount, virtual_quote_reserves, real_quote_reserves, …
- Older events stop earlier; the parser tolerates EOF for the newer fields. Curve seeding is used only when the parse reaches `quote_mint`.
- Test `crates/venues/tests/trade_event.rs` reprices every fixture event from its post-trade reserves: **all non-mayhem events match within 0.2%**.
- **Mayhem-mode events don't:** some report zero fees and amounts that don't follow the constant-product curve. Hence the operator decision to ignore mayhem coins (CHANGELOG 2026-12-02). PumpSwap Buy/Sell events carry no mayhem flag; the pool account's `is_mayhem_mode` is used instead.

### Upgradeable loader layout (version guard)
`solana-loader-v3-interface` 9.0.0, `src/state.rs` (crate source from static.crates.io, 2026-12-03): `UpgradeableLoaderState` = Uninitialized | Buffer{authority} | Program{programdata_address} | ProgramData{slot, upgrade_authority}; bincode u32 tag. Program account = 36 bytes, ProgramData metadata = 45 bytes.

### Deploy images (Docker Hub, 2026-12-03)
`rust:1.100.1-trixie`, `debian:trixie-slim`, `prom/prometheus:v3.16.0`, `grafana/grafana:13.0` exist (HTTP 200 on the tag API). Pin by digest for production.

### Dependency audit (cargo audit, 2026-12-03)
- RUSTSEC-2026-0459 (`libsqlite3-sys` 0.36.0, bundled SQLite CVE-2026-119375, medium): fixed by moving to rusqlite 0.41 (libsqlite3-sys 0.39.1).
- Remaining warnings, not vulnerabilities: `bincode` 1.3.3 unmaintained (RUSTSEC-2025-0141, via Solana crates), `chrono` unmaintained (RUSTSEC-2026-0543).
