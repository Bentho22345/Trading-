'use client';
import Link from 'next/link';
import { useCallback, useEffect, useState } from 'react';
import { AnimatePresence, AreaSpark, motion } from '@/components/motion';
import { api } from '@/lib/api';
import { ago } from '@/lib/format';
import { useLive, useNow } from '@/lib/live';

type Pos = {
  id: number; mode: string; wallet: string; label: string; mint: string; symbol: string | null; opened: number; sol_in: number; sol_out: number;
  x: number | null; value_sol: number; pnl_sol: number; status: string; slip_pct: number; adds: number; pending: boolean;
  sell_queued: boolean; route: string | null;
};
type Feed = { ts: number; wallet: string; label: string; mint: string; symbol: string | null; side: string; sol: number; source: string; action: string; detect_to_order_ms: number };
type Closed = { id: number; mode: string; label: string; mint: string; symbol: string | null; closed: number; pnl_sol: number; pnl_pct: number | null; exit_reason: string; sol_in: number };
type Snap = {
  mode: 'off' | 'demo' | 'real'; open: Pos[]; demo_balance: number; feed: Feed[]; closed?: Closed[]; equity?: { ts: number; equity: number }[]; equity_now?: number;
  totals?: Record<'demo' | 'real', { closed: number; win_pct: number | null; pnl_sol: number; today_sol: number }>;
  stats: { leader_trades: number; copied: number; skipped: number; sells_mirrored: number; sells_queued: number; sells_from_balance_check: number;
    detect_to_order_ms_p50: number | null; detect_to_order_ms_p90: number | null; first: Record<string, number>; last_error: string | null };
  watch: { wallets: number; chain: { connected: boolean; endpoint: string; wallets_watched: number; coins_watched: number; last_error: string | null; lag_ms_p50: number | null };
    helius_tx?: { connected: boolean; available: boolean | null; trades: number };
    pumpportal: { enabled: boolean; connected: boolean; trades_90s: number; says?: { text: string }[] } };
  real_phrase?: string; password_set?: boolean; trading_wallet?: { pubkey: string | null; sol: number | null };
  route?: 'lightning' | 'local'; speed?: { rpc_ms: number | null; chain_lag_ms: number | null; public_rpc: boolean; rate_limited: number }; lightning?: { key: boolean; pubkey: string | null; sol: number | null };
};

const sym = (s: string | null, mint: string) => (s ? `$${s}` : `${mint.slice(0, 4)}…${mint.slice(-4)}`);
const sol = (v: number | null | undefined, d = 3) => (v == null ? '—' : `◎${v >= 0 ? '' : '−'}${Math.abs(v).toFixed(d)}`);
const signed = (v: number | null | undefined, d = 3) => (v == null ? '—' : `${v >= 0 ? '+' : '−'}◎${Math.abs(v).toFixed(d)}`);

export default function CopyPage() {
  const now = useNow(1000);
  const [d, setD] = useState<Snap | null>(null);
  const [realOpen, setRealOpen] = useState(false);
  const load = useCallback(() => api<Snap>('/api/copy').then(setD).catch(() => {}), []);
  useEffect(() => { load(); const t = setInterval(load, 10000); return () => clearInterval(t); }, [load]);
  useLive(({ ch, data }) => {
    if (ch === 'copy') setD((x) => (x ? { ...x, ...data } : x));
  });
  const setMode = (mode: string) => (mode === 'real' ? setRealOpen(true) : api('/api/copy/mode', { method: 'POST', body: JSON.stringify({ mode }) }).then(load));
  if (!d) return <div className="mx-auto max-w-7xl space-y-3 pt-6">{[0, 1, 2].map((i) => <div key={i} className="skeleton h-28" />)}</div>;

  const mode = d.mode === 'off' ? 'demo' : d.mode;
  const tot = d.totals?.[mode];
  const eq = (d.equity || []).map((e) => e.equity);
  const noWallets = d.watch.wallets === 0;
  return (
    <div className="mx-auto max-w-[1500px] space-y-4 pt-2">
      <header className="flex flex-wrap items-end gap-4">
        <div>
          <div className="eyebrow">copy trader</div>
          <h1 className="display text-[44px] leading-none md:text-[64px]">Copy <span className="grad-text">fast.</span></h1>
        </div>
        <div className="ml-auto flex items-center gap-2">
          {(['off', 'demo', 'real'] as const).map((m) => (
            <button key={m} onClick={() => setMode(m)}
              className={`rounded-full border px-4 py-2 text-[12px] font-bold uppercase tracking-[0.14em] transition ${d.mode === m
                ? m === 'real' ? 'border-down bg-down/20 text-down' : m === 'demo' ? 'border-accent bg-accent/20 text-white' : 'border-white/40 bg-white/10 text-white'
                : 'border-white/15 text-white/55 hover:text-white'}`}>
              {m === 'off' ? 'Watch only' : m === 'demo' ? 'Demo' : 'Real money'}
            </button>
          ))}
          <button onClick={() => confirm('Stop copying and sell every open copy now?') && api('/api/copy/panic', { method: 'POST' }).then(load)}
            className="rounded-full border border-down/50 px-3 py-2 text-[12px] font-bold text-down hover:bg-down/10">■ Panic</button>
        </div>
      </header>

      {noWallets && (
        <div className="glass grad-border rounded-2xl p-6">
          <div className="display text-[28px]">Add the wallets you want to copy</div>
          <p className="mt-1 max-w-2xl text-white/60">Paste their Solana addresses on the Connectors page. Radar watches every trade they make — pump.fun, PumpSwap,
            Raydium, Jupiter — and copies it the moment it lands.</p>
          <Link href="/connectors" className="btn-primary mt-4">Add wallets →</Link>
        </div>
      )}

      <section className="grid grid-cols-2 gap-px overflow-hidden rounded-2xl border border-white/10 bg-white/[0.06] md:grid-cols-4 xl:grid-cols-8">
        <Stat label={d.mode === 'real' ? 'Real equity' : 'Demo equity'} value={sol(d.equity_now ?? d.demo_balance, 2)}
          sub={d.mode === 'real' ? `wallet ${sol(d.trading_wallet?.sol, 3)}` : `cash ${sol(d.demo_balance, 2)}`} />
        <Stat label="Today" value={signed(tot?.today_sol)} tone={(tot?.today_sol ?? 0) >= 0 ? 'up' : 'down'} />
        <Stat label="All time" value={signed(tot?.pnl_sol)} tone={(tot?.pnl_sol ?? 0) >= 0 ? 'up' : 'down'} sub={`${tot?.closed ?? 0} closed`} />
        <Stat label="Win rate" value={tot?.win_pct != null ? `${tot.win_pct}%` : '—'} />
        <Stat label="Open copies" value={String(d.open.filter((p) => p.mode === mode).length)} />
        <Stat label="Wallets" value={String(d.watch.wallets)} sub={`${d.stats.leader_trades} trades seen`} />
        <Stat label="Speed" value={d.stats.detect_to_order_ms_p50 != null ? `${d.stats.detect_to_order_ms_p50} ms` : '—'}
          sub={`${d.stats.detect_to_order_ms_p90 != null ? `p90 ${d.stats.detect_to_order_ms_p90} · ` : ''}seen → order${d.speed?.rpc_ms != null ? ` · RPC ${d.speed.rpc_ms} ms` : ''}`} />
        <div className="bg-[var(--color-bg)]/80 p-3">
          <div className="eyebrow">Watcher</div>
          <div className="mt-1 flex items-center gap-1.5 text-[12px]"><Light on={d.watch.chain.connected} />chain · {d.watch.chain.wallets_watched} wallets
            {d.watch.chain.lag_ms_p50 != null && <span className="num text-white/45" title="how far behind the chain wallet notifications arrive (p50)">· {d.watch.chain.lag_ms_p50} ms behind</span>}</div>
          {d.watch.helius_tx?.available && <div className="flex items-center gap-1.5 text-[12px]"><Light on={d.watch.helius_tx.connected} />Helius tx stream</div>}
          <div className="flex items-center gap-1.5 text-[12px]"><Light on={d.watch.pumpportal.connected} warn={!d.watch.pumpportal.enabled} />
            PumpPortal {d.watch.pumpportal.enabled ? `· ${d.watch.pumpportal.trades_90s}/90s` : '· no key'}</div>
        </div>
      </section>
      {eq.length > 2 && <div className="glass rounded-2xl p-3"><div className="eyebrow mb-1">Equity</div><AreaSpark data={eq} w={1400} h={70} up={eq[eq.length - 1] >= eq[0]} /></div>}
      {d.stats.last_error && <p className="text-[12px] text-down">Last error: {d.stats.last_error}</p>}
      {d.speed?.public_rpc && (
        <div className="rounded-xl border border-warn/40 bg-warn/10 px-4 py-2.5 text-[12.5px]">
          <b>You&apos;re on the free public Solana node.</b> It drops wallet notifications and rate-limits lookups, so some of your wallets&apos;
          buys and sells never reach Radar{d.speed.rate_limited ? <> — it has refused Radar <b className="num">{d.speed.rate_limited}×</b> so far</> : null}.
          Add a free Helius key (or your own RPC) on <Link href="/connectors" className="underline">Connectors</Link> — it&apos;s the fix.
        </div>
      )}
      {!d.speed?.public_rpc && (d.speed?.rate_limited ?? 0) > 0 && (
        <p className="text-[12px] text-warn">Your RPC has rate-limited Radar {d.speed?.rate_limited}× — some trades may have been missed. A higher plan fixes it.</p>
      )}

      <div className="grid gap-4 xl:grid-cols-[1fr_1.15fr]">
        <section className="glass overflow-hidden rounded-2xl">
          <header className="flex items-center gap-2 border-b border-white/[0.06] px-4 py-3">
            <span className="h-2 w-2 rounded-full bg-up live-dot" /><b className="text-[13px] uppercase tracking-[0.14em]">Live · your wallets</b>
            <span className="ml-auto text-[11px] text-white/45">{d.stats.copied} buys copied · {d.stats.sells_mirrored + d.stats.sells_from_balance_check} sells mirrored</span>
          </header>
          <ul className="max-h-[640px] divide-y divide-white/[0.05] overflow-y-auto">
            <AnimatePresence initial={false}>
              {d.feed.map((f) => (
                <motion.li key={`${f.ts}${f.mint}${f.side}`} layout initial={{ opacity: 0, x: -10, backgroundColor: 'rgba(124,92,255,.18)' }}
                  animate={{ opacity: 1, x: 0, backgroundColor: 'rgba(0,0,0,0)' }} transition={{ duration: 0.5 }} className="px-4 py-2.5">
                  <div className="flex items-center gap-2 text-[12.5px]">
                    <span className="num w-10 text-white/40">{ago(f.ts, now)}</span>
                    <b className="truncate">{f.label}</b>
                    <span className={`rounded px-1.5 py-0.5 text-[10px] font-black uppercase ${f.side === 'buy' ? 'bg-up/20 text-up' : 'bg-down/20 text-down'}`}>{f.side}</span>
                    <a href={`https://dexscreener.com/solana/${f.mint}`} target="_blank" rel="noreferrer" className="font-semibold hover:underline">{sym(f.symbol, f.mint)}</a>
                    <span className="num text-white/60">{sol(f.sol, 3)}</span>
                    <span className="ml-auto text-[10px] uppercase tracking-wider text-white/35" title="which feed saw it first">{f.source}</span>
                  </div>
                  <p className={`mt-0.5 pl-12 text-[11.5px] ${f.action.startsWith('copied') || f.action.startsWith('added') || f.action.includes('→ sold') || f.action.includes('→ queued') || f.action.includes('queued') ? 'text-accent' : f.action.startsWith('error') ? 'text-down' : 'text-white/45'}`}>
                    {f.action}{f.detect_to_order_ms != null && (f.action.startsWith('copied') || f.action.startsWith('added')) ? ` · ${f.detect_to_order_ms} ms` : ''}
                  </p>
                </motion.li>
              ))}
            </AnimatePresence>
            {!d.feed.length && <li className="px-4 py-10 text-center text-white/40">{noWallets ? 'No wallets yet.' : 'Waiting for your wallets to trade…'}</li>}
          </ul>
        </section>

        <section className="space-y-4">
          <div className="glass overflow-hidden rounded-2xl">
            <header className="flex items-center gap-2 border-b border-white/[0.06] px-4 py-3">
              <b className="text-[13px] uppercase tracking-[0.14em]">Open copies</b>
              <span className="ml-auto text-[11px] text-white/45">{d.open.length}</span>
            </header>
            <div className="scroll-x">
              <table className="data-table w-full text-[12.5px]">
                <thead><tr className="text-left text-white/40">
                  <th className="px-4 py-2">Wallet · coin</th><th>In</th><th>Now</th><th>P&L</th><th className="hidden md:table-cell">Status</th><th>Age</th><th /></tr></thead>
                <tbody>
                  {d.open.map((p) => (
                    <tr key={p.id} className="border-t border-white/[0.05]">
                      <td className="px-4 py-2">
                        <div className="font-semibold">{p.label} <span className={`ml-1 rounded px-1 text-[9.5px] uppercase ${p.mode === 'real' ? 'bg-down/20 text-down' : 'bg-white/10 text-white/50'}`}>{p.mode}</span></div>
                        <a href={`https://dexscreener.com/solana/${p.mint}`} target="_blank" rel="noreferrer" className="text-[11.5px] text-white/60 hover:underline">{sym(p.symbol, p.mint)}</a>
                        {p.pending && <span className="ml-1 text-[10px] text-warn">landing…</span>}
                      </td>
                      <td className="num">{sol(p.sol_in, 3)}{p.adds ? <span className="text-white/40"> +{p.adds}</span> : null}</td>
                      <td className={`num font-bold ${(p.x ?? 1) >= 1 ? 'text-up' : 'text-down'}`}>{p.x != null ? `${p.x.toFixed(2)}×` : '—'}</td>
                      <td className={`num ${p.pnl_sol >= 0 ? 'text-up' : 'text-down'}`}>{signed(p.pnl_sol)}</td>
                      <td className="hidden text-[11px] text-white/50 md:table-cell">{p.pending ? 'landing' : p.sell_queued ? <span className="text-warn">sell queued</span> : 'mirroring their sells'}{p.route && p.route !== 'demo' ? ` · ${p.route}` : ''}</td>
                      <td className="num text-white/45">{ago(p.opened, now)}</td>
                      <td className="whitespace-nowrap pr-3 text-right">
                        <button onClick={() => api(`/api/copy/positions/${p.id}/sell`, { method: 'POST', body: JSON.stringify({ fraction: 0.5 }) }).then(load)}
                          className="rounded-full border border-white/15 px-2 py-0.5 text-[11px] text-white/70 hover:text-white">50%</button>
                        <button onClick={() => api(`/api/copy/positions/${p.id}/sell`, { method: 'POST', body: JSON.stringify({ fraction: 1 }) }).then(load)}
                          className="ml-1 rounded-full border border-down/40 px-2 py-0.5 text-[11px] text-down hover:bg-down/10">Sell</button>
                      </td>
                    </tr>
                  ))}
                  {!d.open.length && <tr><td colSpan={7} className="px-4 py-8 text-center text-white/40">{d.mode === 'off' ? 'Watching only — switch to Demo or Real to copy.' : 'No open copies.'}</td></tr>}
                </tbody>
              </table>
            </div>
          </div>
          <div className="glass overflow-hidden rounded-2xl">
            <header className="border-b border-white/[0.06] px-4 py-3"><b className="text-[13px] uppercase tracking-[0.14em]">Recently closed</b></header>
            <ul className="max-h-[320px] divide-y divide-white/[0.05] overflow-y-auto text-[12px]">
              {(d.closed || []).map((c) => (
                <li key={c.id} className="flex items-center gap-2 px-4 py-2">
                  <span className="num w-10 text-white/40">{ago(c.closed, now)}</span>
                  <b className="truncate">{c.label}</b><span className="text-white/60">{sym(c.symbol, c.mint)}</span>
                  <span className="truncate text-[11px] text-white/40">{c.exit_reason}</span>
                  <span className={`num ml-auto font-bold ${c.pnl_sol >= 0 ? 'text-up' : 'text-down'}`}>{c.pnl_pct != null ? `${c.pnl_pct > 0 ? '+' : ''}${c.pnl_pct}%` : ''} {signed(c.pnl_sol)}</span>
                </li>
              ))}
              {!d.closed?.length && <li className="px-4 py-6 text-center text-white/40">Nothing closed yet.</li>}
            </ul>
          </div>
        </section>
      </div>
      {realOpen && <RealModal phrase={d.real_phrase || ''} lightning={d.route === 'lightning'} hasWallet={d.route === 'lightning' ? !!d.lightning?.key : !!d.trading_wallet?.pubkey}
        locked={!!d.password_set} onClose={() => { setRealOpen(false); load(); }} />}
    </div>
  );
}

function Stat({ label, value, sub, tone }: { label: string; value: string; sub?: string; tone?: 'up' | 'down' }) {
  return (
    <div className="bg-[var(--color-bg)]/80 p-3">
      <div className="eyebrow">{label}</div>
      <div className={`stat mt-1 text-[24px] ${tone === 'up' ? 'text-up' : tone === 'down' ? 'text-down' : ''}`}>{value}</div>
      {sub && <div className="num text-[10.5px] text-white/40">{sub}</div>}
    </div>
  );
}

function Light({ on, warn }: { on: boolean; warn?: boolean }) {
  return <span className={`h-1.5 w-1.5 rounded-full ${warn ? 'bg-white/30' : on ? 'bg-up live-dot' : 'bg-down'}`} />;
}

function RealModal({ phrase, hasWallet, lightning, locked, onClose }: { phrase: string; hasWallet: boolean; lightning: boolean; locked: boolean; onClose: () => void }) {
  const [pw, setPw] = useState('');
  const [typed, setTyped] = useState('');
  const [err, setErr] = useState<string | null>(null);
  const go = () => api('/api/copy/mode', { method: 'POST', body: JSON.stringify({ mode: 'real', confirm: typed, password: pw }) })
    .then(onClose).catch((e) => setErr(String(e?.message || e)));
  return (
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/70 p-4" onClick={onClose}>
      <div className="glass w-full max-w-md rounded-2xl border border-down/40 p-5" onClick={(e) => e.stopPropagation()}>
        <div className="display text-[28px] text-down">Real money</div>
        <p className="mt-1 text-[13px] text-white/65">
          {lightning ? '⚡ Copies execute through PumpPortal Lightning from your PumpPortal-linked wallet' : 'Copies are sent from your Radar trading wallet'} with real SOL,
          capped per copy (Settings). Only risk what you can lose.</p>
        {!locked && <p className="mt-2 text-[12px] text-warn">Lock the site first: create an account (or set RADAR_PASSWORD).</p>}
        {!hasWallet && <p className="mt-2 text-[12px] text-warn">{lightning ? 'Add your PumpPortal API key on Connectors first.' : 'Create and fund a trading wallet on the Settings page first.'}</p>}
        <input type="password" value={pw} onChange={(e) => setPw(e.target.value)} placeholder="Your password" className="mt-3 w-full rounded-lg border border-white/15 bg-black/40 px-3 py-2" />
        <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={phrase} className="mt-2 w-full rounded-lg border border-white/15 bg-black/40 px-3 py-2 text-[12px]" />
        <p className="mt-1 text-[11px] text-white/45">Type exactly: <b>{phrase}</b></p>
        {err && <p className="mt-2 text-[12px] text-down">{err}</p>}
        <div className="mt-4 flex gap-2">
          <button onClick={go} className="rounded-full bg-down px-4 py-2 text-[13px] font-bold text-white">Switch on real copying</button>
          <button onClick={onClose} className="rounded-full border border-white/20 px-4 py-2 text-[13px]">Cancel</button>
        </div>
      </div>
    </div>
  );
}
