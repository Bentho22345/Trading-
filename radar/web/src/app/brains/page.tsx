'use client';
import { useCallback, useEffect, useState } from 'react';
import { api } from '@/lib/api';
import { ago } from '@/lib/format';
import { useNow } from '@/lib/live';

type Play = { play: string; label: string; n: number; avg_pct: number };
type WalletBrain = {
  wallet: string; label: string | null; copies: number; win_pct: number | null; avg_pct: number | null; pnl_sol: number;
  best_play: string; best_play_label: string; plays: Play[]; chase: { upto_pct: number; n: number; avg_pct: number }[]; last: number[];
};
type BrainData = { wallets: WalletBrain[]; log: { ts: number; wallet: string | null; kind: string; text: string }[]; plays: Record<string, string>;
  settings: { size_mode: string; bankroll_sol: number; mirror: boolean }; balances: Record<string, number> };

export default function BrainsPage() {
  const now = useNow(5000);
  const [d, setD] = useState<BrainData | null>(null);
  const load = useCallback(() => api<BrainData>('/api/copy/brain').then(setD).catch(() => {}), []);
  useEffect(() => { load(); const t = setInterval(load, 8000); return () => clearInterval(t); }, [load]);
  if (!d) return <div className="mx-auto max-w-7xl pt-6"><div className="skeleton h-40" /></div>;
  return (
    <div className="mx-auto max-w-[1500px] space-y-4 pt-2">
      <header className="flex flex-wrap items-end gap-4">
        <div>
          <div className="eyebrow">copy brains</div>
          <h1 className="display text-[44px] leading-none md:text-[64px]">Every wallet, <span className="grad-text">scored</span>.</h1>
          <p className="mt-2 max-w-3xl text-[13px] text-white/60">
            Nothing here changes what gets copied — every trade is copied exactly, sized to the same share of your money
            {d.settings.bankroll_sol ? <> (◎{d.settings.bankroll_sol} bankroll)</> : <> (your whole balance)</>}, every sell mirrored at once.
            This page keeps score: what copying each wallet has really earned (after fees and our delay), how results change with how late we got in,
            and what other exits <i>would</i> have earned on the same trades.
          </p>
        </div>
        <div className="ml-auto flex flex-wrap items-center gap-2 text-[12px]">
          <button onClick={() => confirm('Clear every wallet\'s score?') && api('/api/copy/brain/reset', { method: 'POST' }).then(load)}
            className="rounded-full border border-white/15 px-3 py-1.5 text-white/60 hover:text-white">Reset scores</button>
        </div>
      </header>

      <div className="grid gap-3 lg:grid-cols-2 2xl:grid-cols-3">
        {d.wallets.map((w) => (
          <div key={w.wallet} className="glass rounded-2xl p-4">
            <div className="flex items-start gap-3">
              <Ring v={w.win_pct} />
              <div className="min-w-0">
                <div className="truncate text-[15px] font-bold">{w.label || `${w.wallet.slice(0, 4)}…${w.wallet.slice(-4)}`}</div>
                <a href={`https://solscan.io/account/${w.wallet}`} target="_blank" rel="noreferrer" className="num text-[11px] text-white/40 hover:underline">{w.wallet.slice(0, 10)}…</a>
                <div className="num mt-1 text-[11.5px] text-white/60">
                  {d.balances[w.wallet] != null ? <>holds ◎{d.balances[w.wallet].toFixed(2)} · copied 1:1 by share</> : 'balance loading…'}
                </div>
              </div>
              <div className="num ml-auto text-right text-[12px]">
                <div className={`text-[18px] font-bold ${w.pnl_sol >= 0 ? 'text-up' : 'text-down'}`}>{w.pnl_sol >= 0 ? '+' : '−'}◎{Math.abs(w.pnl_sol).toFixed(3)}</div>
                <div className="text-white/45">{w.copies} copies · {w.win_pct ?? '—'}% won · {w.avg_pct != null ? `${w.avg_pct > 0 ? '+' : ''}${w.avg_pct}%` : '—'} avg</div>
              </div>
            </div>
            <div className="mt-3 rounded-xl bg-white/[0.03] p-2.5">
              <div className="eyebrow mb-1">What-if exits (info only — copies always follow their sells)</div>
              <table className="num w-full text-[11.5px]"><tbody>
                {w.plays.map((p) => (
                  <tr key={p.play} className={p.play === 'mirror' ? 'text-white' : 'text-white/50'}>
                    <td className="py-0.5 pr-2">{p.play === 'mirror' ? '▸ ' : ''}{p.label}</td><td className="text-white/35">{p.n}</td>
                    <td className={`text-right ${p.avg_pct >= 0 ? 'text-up' : 'text-down'}`}>{p.n ? `${p.avg_pct > 0 ? '+' : ''}${p.avg_pct}%` : '—'}</td>
                  </tr>
                ))}
              </tbody></table>
            </div>
            {w.chase.length > 0 && (
              <div className="mt-2 flex flex-wrap gap-1.5 text-[10.5px]">
                <span className="eyebrow">late by</span>
                {w.chase.map((c) => (
                  <span key={c.upto_pct} className={`num rounded px-1.5 py-0.5 ${c.avg_pct >= 0 ? 'bg-up/15 text-up' : 'bg-down/15 text-down'}`}>
                    ≤{c.upto_pct}%: {c.avg_pct > 0 ? '+' : ''}{c.avg_pct}% ({c.n})
                  </span>
                ))}
              </div>
            )}
            <div className="mt-2 flex items-center gap-1">
              {w.last.map((r, i) => <span key={i} title={`${(r * 100).toFixed(1)}%`} className={`h-3 flex-1 rounded-sm ${r >= 0 ? 'bg-up/70' : 'bg-down/70'}`} />)}
            </div>
          </div>
        ))}
        {!d.wallets.length && <p className="text-white/50">No wallets yet — add some on the Connectors page.</p>}
      </div>

      <section className="glass overflow-hidden rounded-2xl">
        <header className="border-b border-white/[0.06] px-4 py-3"><b className="text-[13px] uppercase tracking-[0.14em]">Closed copies</b></header>
        <ul className="max-h-[420px] divide-y divide-white/[0.05] overflow-y-auto text-[12.5px]">
          {d.log.map((e, i) => (
            <li key={i} className="flex gap-3 px-4 py-2"><span className="num w-12 shrink-0 text-white/40">{ago(e.ts, now)}</span><span className="text-white/75">{e.text}</span></li>
          ))}
          {!d.log.length && <li className="px-4 py-6 text-center text-white/40">Nothing yet — every closed copy shows up here with its result.</li>}
        </ul>
      </section>
    </div>
  );
}

function Ring({ v }: { v: number | null }) {
  const f = v == null ? 0 : v / 100;
  const deg = Math.round(f * 270);
  const color = v == null ? 'var(--color-accent)' : f >= 0.55 ? 'var(--color-up)' : f <= 0.4 ? 'var(--color-down)' : 'var(--color-accent)';
  return (
    <div className="relative h-14 w-14 shrink-0 rounded-full" style={{ background: `conic-gradient(from 225deg, ${color} 0deg ${deg}deg, rgba(255,255,255,.08) ${deg}deg 270deg, transparent 270deg)` }}
      title="share of closed copies that made money">
      <div className="absolute inset-[5px] flex flex-col items-center justify-center rounded-full bg-[var(--color-bg)]">
        <span className="num text-[13px] font-bold">{v == null ? '—' : `${v}%`}</span><span className="text-[8px] uppercase tracking-wider text-white/40">won</span>
      </div>
    </div>
  );
}
