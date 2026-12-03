# LATENCY — realistic tiers and costs (as of 2026-12-02)

## The physics
- One slot is about 400 ms. The leader lands in slot **N**. The best we can do is land **later in slot N** ("zero-slot"); next best is **N+1**. We never try to land before the leader.
- The race is: `leader tx → SEE → DECIDE → SEND → LAND`. DECIDE is ours to own (target p50 < 2 ms in-process). SEE and LAND are bought with infrastructure, plus being physically close to stake.
- **Seeing a transaction early is not the same as seeing it succeed.** Shreds and `preprocessedSubscribe` arrive before execution. A trade decoded from them can still fail, so it is only usable in `speculative` mode with an orphan policy.

## Signal sources, fastest to slowest (as of today)

| Source | Execution status? | Approx. lead | Cost | Notes |
|---|---|---|---|---|
| DoubleZero Edge (multicast shreds) | No | Fastest; vendor claims p95 28 ms ahead of old ShredStream | $30–100 per ~2-day epoch per device (~$450–1,500/mo) | Needs our own deshredder; best co-located with a DZ device |
| Helius raw shreds (UDP) | No | Shred-level | $1,000/mo per IP ($800 on Pro) | Our own deshredder |
| Helius `preconfSubscribe` | Commitment-level (Helius + BAM preconfs) | Before shredding, when present | 10 credits/msg, 300-credit min per active slot | Coverage has gaps. A good fast confirmed-ish signal. Endpoint in beta |
| Helius `preprocessedSubscribe` | No | ~8 ms ahead of `processed` | 0.1 credit/msg, any paid plan | Helius deshreds for us. **Cheap speculative signal** |
| LaserStream gRPC, `processed` | Yes (metadata) | Baseline | Business plan $499/mo + 2 credits/0.1 MB | Replay plus auto-reconnect, account filters |
| Helius enhanced WS `transactionSubscribe` | Yes | Close to processed (LaserStream-backed) | Developer plan $49/mo | **Cheapest viable confirmed signal** |
| Plain RPC WS `logsSubscribe` | Partial | Slowest | Free/any | Fallback only |

## Landing paths
- **Helius Sender Max:** minimum tip **0.001 SOL** per transaction, sent over every path (Jito/BAM and other relays).
- **Helius Sender SWQOS-only:** minimum tip **0.000005 SOL**, one path.
- **Jito bundles:** minimum tip reported at 1,000 lamports (0.000001 SOL). A real contested tip is far higher. Read the tip floor at runtime.
- **Tip cost relative to trade size matters a lot.** With Sender Max, the 0.001 SOL tip alone is **1% of a 0.1 SOL trade**, and a buy plus its sell costs 2% round trip before priority fees and venue fees (pump.fun curve fees and similar). On small bankrolls, SWQOS-only or the fee-ratio guard is essential.

## Tiers and rough monthly cost (infra only; tips and priority fees are extra)
Server: a high-frequency VPS or bare metal near stake. Estimate **$100–500/mo** (not verified: get quotes once the region is chosen).

| Tier | Stack | Data cost | Expected copy delay |
|---|---|---|---|
| **1-lite** (new; possible because of 2026 Helius plan changes) | Helius Developer: enhanced WS `transactionSubscribe` (confirmed) + optionally `preprocessedSubscribe` (speculative) + Sender | **$49/mo** + credits | Mostly +1 to +2 slots |
| **1** (spec's starter) | Helius Business: LaserStream gRPC (replay, filters) + Sender | **$499/mo** + credits | Mostly +1 to +2, sometimes same slot |
| **2** | Tier 1 + `preconfSubscribe` + `preprocessedSubscribe` + several senders | **$499/mo + preconf credits** (credit price `TODO_VERIFY`) | More +1, some same slot |
| **3** | Tier 2 + DoubleZero Edge (or Helius raw shreds) + our deshredder, co-located | **+$450–1,500/mo** (DZ) or **+$1,000/mo** (Helius shreds) | The zero-slot attempt |

**Bottom line:** realistic all-in totals are about **$150–550/mo** (Tier 1-lite), **$600–1,000/mo** (Tier 1), **$700–1,200+/mo** (Tier 2) and **$1,200–3,000/mo** (Tier 3). Same-slot copying at ≥60% is only plausible at Tier 3, and even then it is not guaranteed. Every one of these numbers is a target to measure, not a promise.

All figures come from vendor docs or press found by search on 2026-12-02 (see SOURCES.md). Recheck before buying anything.

## Limits of what's built (Tier 3 path)
- **No FEC recovery.** The deshredder rebuilds entry batches from data shreds only. If any data shred of a batch is lost, the batch is skipped (no Reed-Solomon reconstruction from coding shreds). The gRPC/WS feeds still deliver that transaction, just later. On a lossy link this erodes the Tier 3 advantage; measure the skip rate before paying for shreds.
- **Shred packet format is `TODO_VERIFY`** against the purchased feed (assumed: one raw shred per datagram, no wrapper). The multicast group and interface for DoubleZero come from your subscription.
- **Jito is off and its tip isn't added.** Helius Sender already routes through Jito; enabling the Jito sender separately would need its own tip instruction, which is not implemented.
- **WS fallback feeds subscribe to the leader list at startup.** Wallets added at runtime are covered by gRPC immediately and by WS after a restart.
