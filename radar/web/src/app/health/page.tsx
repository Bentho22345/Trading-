'use client';
import { useEffect, useState } from 'react';
import { Dot } from '@/components/ui';
import { api } from '@/lib/api';
import { ago } from '@/lib/format';
import { useNow } from '@/lib/live';

export default function HealthPage() {
  const [h, setH] = useState<any>(null);
  const [err, setErr] = useState('');
  const now = useNow();
  useEffect(() => {
    const load = () => api('/api/health').then((d) => { setH(d); setErr(''); }).catch((e) => setErr(String(e.message || e)));
    load();
    const t = setInterval(load, 3000);
    return () => clearInterval(t);
  }, []);
  if (err) return <p className="p-6 text-down">Backend unreachable: {err}</p>;
  if (!h) return <div className="mx-auto max-w-5xl pt-6"><div className="skeleton h-40" /></div>;
  const c = h.watch.chain;
  const pp = h.watch.pumpportal;
  return (
    <div className="mx-auto max-w-5xl space-y-4 pt-2">
      <header><div className="eyebrow">health</div><h1 className="display text-[44px] leading-none">Is it fast right now?</h1></header>
      <div className="grid gap-3 md:grid-cols-2">
        <div className="glass rounded-2xl p-4 text-[13px]">
          <div className="flex items-center gap-2"><Dot status={c.connected ? 'ok' : 'down'} /><b>Chain watcher</b><span className="ml-auto text-[11px] text-white/45">{c.endpoint}</span></div>
          <div className="num mt-2 grid grid-cols-2 gap-1 text-white/70">
            <span>wallets watched {c.wallets_watched}</span><span>coins watched {c.coins_watched}</span>
            <span>notifications {c.notifications}</span><span>trades seen {c.trades}</span>
            <span>tx lookups {c.tx_lookups}</span><span>reconnects {c.reconnects}</span>
            <span>not trades {c.not_trades ?? 0}</span><span>not found {c.tx_misses ?? 0}</span>
            <span>caught by backup poll {c.from_poll ?? 0}</span><span>rate-limited {c.rate_limited ?? 0}</span>
            <span>lookup p50 {c.lookup_ms_p50 != null ? `${c.lookup_ms_p50} ms` : '—'}</span><span>behind chain {c.lag_ms_p50 != null ? `${c.lag_ms_p50} ms` : '—'}</span>
            <span>RPCs raced {c.lookup_rpcs ?? 1}</span><span>RPC round trip {h.speed?.rpc_ms != null ? `${h.speed.rpc_ms} ms` : '—'}</span>
          </div>
          {c.last_error && <p className="mt-2 break-all text-[11px] text-down">{c.last_error}</p>}
        </div>
        <div className="glass rounded-2xl p-4 text-[13px]">
          <div className="flex items-center gap-2"><Dot status={!pp.enabled ? 'stale' : pp.connected ? 'ok' : 'down'} /><b>PumpPortal stream</b></div>
          <div className="num mt-2 grid grid-cols-2 gap-1 text-white/70">
            <span>{pp.enabled ? 'key set' : 'no key'}</span><span>trades (90 s) {pp.trades_90s}</span>
            <span>cost today ◎{pp.est_cost_sol_today}</span><span>budget ◎{pp.budget_sol}/day{pp.paused_for_budget ? ' · paused' : ''}</span>
          </div>
          {pp.enabled && !pp.trades_90s && <p className="mt-2 text-[11px] text-white/50">No trades from PumpPortal in the last 90 s. That&apos;s normal when your wallets haven&apos;t traded on pump.fun / PumpSwap in that time — PumpPortal only covers those two; trades on every other DEX come through the chain watcher. (It also stays silent if the key&apos;s linked wallet drops below 0.02 SOL.)</p>}
          {(pp.says || []).map((s: any, i: number) => <p key={i} className="mt-1 break-all text-[11px] text-white/50">PumpPortal: {s.text}</p>)}
        </div>
      </div>
      <section className="glass overflow-hidden rounded-2xl">
        <header className="border-b border-white/[0.06] px-4 py-3"><b className="text-[13px] uppercase tracking-[0.14em]">Wallet transactions that weren&apos;t trades</b>
          <p className="mt-1 text-[11.5px] text-white/50">Every transaction a followed wallet makes is checked. These didn&apos;t count as a buy or sell, and why — open one on Solscan to compare.</p></header>
        {Object.keys(c.why || {}).length > 0 && (
          <div className="flex flex-wrap gap-1.5 px-4 pt-3 text-[11px]">
            {Object.entries(c.why as Record<string, number>).map(([k, n]) => <span key={k} className="num rounded bg-white/[0.06] px-2 py-0.5">{k}: {n}</span>)}
          </div>
        )}
        <ul className="max-h-[320px] divide-y divide-white/[0.05] overflow-y-auto text-[12px]">
          {(c.misses || []).map((m: any) => (
            <li key={m.sig} className="flex flex-wrap gap-x-3 px-4 py-1.5">
              <span className="num w-12 text-white/40">{ago(m.ts, now)}</span>
              <a href={`https://solscan.io/tx/${m.sig}`} target="_blank" rel="noreferrer" className="num text-accent hover:underline">{m.sig.slice(0, 10)}…</a>
              <span className="text-white/70">{m.why}</span><span className="ml-auto text-[10.5px] text-white/35">{m.source}</span>
            </li>
          ))}
          {!(c.misses || []).length && <li className="px-4 py-5 text-center text-white/40">None yet.</li>}
        </ul>
      </section>
      <div className="flex flex-wrap gap-4 text-[12px] text-white/50"><span>uptime {ago(now - h.uptime_s, now)}</span><span>event-loop lag {h.loop_lag_ms} ms</span><span>UI clients {h.ui_clients}</span></div>
      <section className="glass overflow-hidden rounded-2xl">
        <table className="num w-full text-[12px]">
          <thead className="text-left text-[11px] text-white/40"><tr>{['', 'Service', 'Status', 'Last OK', 'p50', 'Errors', 'Last error'].map((x) => <th key={x} className="px-3 py-2 font-normal">{x}</th>)}</tr></thead>
          <tbody>
            {h.adapters.map((a: any) => (
              <tr key={a.name} className="border-t border-white/[0.05]">
                <td className="px-3 py-1.5"><Dot status={a.status} /></td><td>{a.name}<div className="text-[10.5px] text-white/40">{a.description}</div></td>
                <td>{a.status}</td><td>{a.last_ok ? `${ago(a.last_ok, now)} ago` : '—'}</td><td>{a.latency_p50_ms != null ? `${a.latency_p50_ms} ms` : '—'}</td>
                <td>{a.errors ?? 0}</td><td className="max-w-[280px] truncate text-down" title={a.last_error_msg || ''}>{a.last_error_msg || ''}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}
