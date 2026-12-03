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
          </div>
          {c.last_error && <p className="mt-2 break-all text-[11px] text-down">{c.last_error}</p>}
        </div>
        <div className="glass rounded-2xl p-4 text-[13px]">
          <div className="flex items-center gap-2"><Dot status={!pp.enabled ? 'stale' : pp.connected ? 'ok' : 'down'} /><b>PumpPortal stream</b></div>
          <div className="num mt-2 grid grid-cols-2 gap-1 text-white/70">
            <span>{pp.enabled ? 'key set' : 'no key'}</span><span>trades (90 s) {pp.trades_90s}</span>
            <span>cost today ◎{pp.est_cost_sol_today}</span><span>budget ◎{pp.budget_sol}/day{pp.paused_for_budget ? ' · paused' : ''}</span>
          </div>
          {pp.enabled && !pp.trades_90s && <p className="mt-2 text-[11px] text-warn">No trades yet: PumpPortal only streams when the key&apos;s linked wallet holds ≥ 0.02 SOL (and your wallets have traded).</p>}
          {(pp.says || []).map((s: any, i: number) => <p key={i} className="mt-1 break-all text-[11px] text-white/50">PumpPortal: {s.text}</p>)}
        </div>
      </div>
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
