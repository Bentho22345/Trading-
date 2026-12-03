'use client';
import { useCallback, useEffect, useState } from 'react';
import { Dot } from '@/components/ui';
import { api } from '@/lib/api';
import { ago } from '@/lib/format';

type Field = { name: string; label: string; secret: boolean; optional: boolean; placeholder: string; value: string; from_env: boolean };
type Conn = {
  id: string; name: string; category: string; kind: 'key'; what: string; used_for: string; phase: number;
  signup_url?: string; how?: string; cost: string; state: string; last_test?: number; last_msg?: string; testable: boolean; fields: Field[];
};
type Wallet = { address: string; label: string | null; enabled: number; size_sol: number | null; added: number;
  brain?: { copies: number; win_pct: number | null; pnl_sol: number; trust: number; benched: boolean } | null };

const STATE_LABEL: Record<string, string> = { needs_key: 'Not connected', saved: 'Saved', connected: 'Connected', error: 'Error' };

export default function ConnectorsPage() {
  const [data, setData] = useState<{ connectors: Conn[] } | null>(null);
  const load = useCallback(() => api('/api/connectors').then(setData).catch(() => {}), []);
  useEffect(() => { load(); const t = setInterval(load, 15000); return () => clearInterval(t); }, [load]);
  const groups = ['Speed', 'Alerts', 'Accounts'];
  return (
    <div className="mx-auto max-w-6xl space-y-6 pt-2">
      <header>
        <div className="eyebrow">connectors</div>
        <h1 className="display text-[44px] leading-none md:text-[56px]">Who to copy, <span className="grad-text">and how fast.</span></h1>
        <p className="mt-2 max-w-3xl text-[13px] text-white/60">Add the wallets you want to copy. Then connect speed: PumpPortal pushes their pump.fun trades the instant they land,
          and Helius or your own RPC node watches every other DEX and sends your copies. Keys are encrypted on the server and never sent back to the browser.</p>
      </header>

      <Wallets />

      {!data ? <div className="skeleton h-40" /> : groups.map((g) => {
        const cs = data.connectors.filter((c) => c.category === g);
        if (!cs.length) return null;
        return (
          <section key={g}>
            <h2 className="eyebrow mb-2">{g === 'Speed' ? 'Speed — the faster these are, the earlier you copy' : g}</h2>
            <div className="grid gap-3 md:grid-cols-2">{cs.sort((a, b) => a.phase - b.phase).map((c) => <KeyCard key={c.id} c={c} onChange={load} />)}</div>
          </section>
        );
      })}
    </div>
  );
}

function Wallets() {
  const [ws, setWs] = useState<Wallet[] | null>(null);
  const [f, setF] = useState({ address: '', label: '', size: '' });
  const [bulk, setBulk] = useState('');
  const [showBulk, setShowBulk] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const load = useCallback(() => api<Wallet[]>('/api/copy/wallets').then(setWs).catch(() => {}), []);
  useEffect(() => { load(); }, [load]);
  const save = (w: Partial<Wallet> & { address: string }) =>
    api('/api/copy/wallets', { method: 'POST', body: JSON.stringify({ address: w.address, label: w.label, size_sol: w.size_sol, enabled: w.enabled !== 0 }) })
      .then(() => { setErr(null); load(); }).catch((e) => setErr(String(e?.message || e)));
  const add = (e: React.FormEvent) => {
    e.preventDefault();
    save({ address: f.address.trim(), label: f.label.trim() || null, size_sol: f.size ? Number(f.size) : null, enabled: 1 }).then(() => setF({ address: '', label: '', size: '' }));
  };
  const inp = 'min-w-0 rounded-lg border border-white/15 bg-black/40 px-3 py-2 outline-none focus:border-accent';
  return (
    <section className="glass grad-border rounded-2xl p-4">
      <div className="flex flex-wrap items-center gap-2">
        <b className="text-[15px]">🪞 Wallets to copy</b>
        <span className="text-[12px] text-white/45">{ws?.length ?? 0} wallets · {ws?.filter((w) => w.enabled).length ?? 0} copying</span>
        <button onClick={() => setShowBulk(!showBulk)} className="ml-auto text-[12px] text-white/55 hover:text-white">{showBulk ? 'single' : 'paste a list'}</button>
      </div>
      {showBulk ? (
        <form className="mt-3" onSubmit={(e) => { e.preventDefault(); api('/api/copy/wallets/bulk', { method: 'POST', body: JSON.stringify({ text: bulk }) }).then(() => { setBulk(''); load(); }); }}>
          <textarea value={bulk} onChange={(e) => setBulk(e.target.value)} rows={5} placeholder={'One per line — address, optionally with a name:\nwhale: 7xKX…\n9WzD… degen'}
            className={`${inp} w-full font-mono text-[12px]`} />
          <button className="btn-primary mt-2 !py-2">Add all</button>
        </form>
      ) : (
        <form onSubmit={add} className="mt-3 flex flex-wrap gap-2">
          <input required value={f.address} onChange={(e) => setF({ ...f, address: e.target.value })} placeholder="Wallet address (Solana)" className={`${inp} flex-[3_1_300px] font-mono text-[12px]`} />
          <input value={f.label} onChange={(e) => setF({ ...f, label: e.target.value })} placeholder="Name (optional)" className={`${inp} flex-[1_1_120px]`} />
          <input value={f.size} onChange={(e) => setF({ ...f, size: e.target.value })} placeholder="◎ per copy (optional)" inputMode="decimal" className={`${inp} w-40`} />
          <button className="btn-primary !py-2">Copy this wallet</button>
        </form>
      )}
      {err && <p className="mt-2 text-[12px] text-down">{err}</p>}
      <div className="mt-3 divide-y divide-white/[0.06]">
        {(ws || []).map((w) => (
          <div key={w.address} className="flex flex-wrap items-center gap-3 py-2.5 text-[13px]">
            <button onClick={() => save({ ...w, enabled: w.enabled ? 0 : 1 })} title={w.enabled ? 'Pause copying this wallet' : 'Resume copying'}
              className={`relative h-5 w-9 shrink-0 rounded-full transition ${w.enabled ? 'bg-accent' : 'bg-white/15'}`}>
              <span className={`absolute top-0.5 h-4 w-4 rounded-full bg-white transition ${w.enabled ? 'left-[18px]' : 'left-0.5'}`} />
            </button>
            <div className="min-w-0">
              <input defaultValue={w.label || ''} placeholder="name" onBlur={(e) => e.target.value !== (w.label || '') && save({ ...w, label: e.target.value || null })}
                className="w-40 bg-transparent font-semibold outline-none focus:text-accent" />
              <a href={`https://solscan.io/account/${w.address}`} target="_blank" rel="noreferrer" className="num block truncate text-[11px] text-white/40 hover:underline">{w.address}</a>
            </div>
            <label className="flex items-center gap-1 text-[11.5px] text-white/50">◎
              <input defaultValue={w.size_sol ?? ''} placeholder="default" inputMode="decimal"
                onBlur={(e) => save({ ...w, size_sol: e.target.value ? Number(e.target.value) : null })}
                className="w-16 rounded border border-white/10 bg-black/30 px-1.5 py-0.5 text-white outline-none focus:border-accent" /> per copy
            </label>
            {w.brain && w.brain.copies > 0 && (
              <span className="num text-[11.5px] text-white/55">{w.brain.copies} copies · {w.brain.win_pct}% won ·{' '}
                <b className={w.brain.pnl_sol >= 0 ? 'text-up' : 'text-down'}>{w.brain.pnl_sol >= 0 ? '+' : '−'}◎{Math.abs(w.brain.pnl_sol).toFixed(3)}</b>
                {w.brain.benched && <span className="ml-1 text-down">· benched</span>}</span>
            )}
            <button onClick={() => confirm(`Stop copying ${w.label || w.address}?`) && api(`/api/copy/wallets/${w.address}`, { method: 'DELETE' }).then(load)}
              className="ml-auto text-[12px] text-white/40 hover:text-down">remove</button>
          </div>
        ))}
        {ws && !ws.length && <p className="py-4 text-[13px] text-white/45">No wallets yet. Paste a Solana address above — find good ones on Solscan, GMGN, Birdeye or Cielo.</p>}
      </div>
    </section>
  );
}

function KeyCard({ c, onChange }: { c: Conn; onChange: () => void }) {
  const [vals, setVals] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const run = async (fn: () => Promise<any>) => {
    setBusy(true); setMsg(null);
    try {
      const r = await fn();
      if (r?.message) setMsg({ ok: r.status === 'ok', text: r.message });
      setVals({});
      onChange();
    } catch (e: any) { setMsg({ ok: false, text: String(e.message || e) }); }
    setBusy(false);
  };
  const stateCls = c.state === 'connected' ? 'text-up' : c.state === 'error' ? 'text-down' : c.state === 'needs_key' ? 'text-warn' : 'text-white/50';
  return (
    <div className="glass rounded-2xl p-4">
      <div className="flex flex-wrap items-center gap-2">
        <Dot status={c.state === 'needs_key' ? 'stale' : c.state === 'connected' ? 'ok' : c.state} /><b>{c.name}</b>
        <span className="rounded bg-white/[0.06] px-1.5 text-[10px] text-white/50">{c.cost}</span>
        <span className={`ml-auto text-[11px] ${stateCls}`}>{STATE_LABEL[c.state] || c.state}</span>
      </div>
      <p className="mt-1.5 text-[13px] text-white/75">{c.what}</p>
      <p className="mt-1 text-[11px] text-white/45">Powers: {c.used_for}</p>
      {c.how && <p className="mt-1 text-[11px] text-white/45"><b className="text-white/70">How:</b> {c.how}</p>}
      {c.signup_url && <a href={c.signup_url} target="_blank" rel="noreferrer" className="mt-1 inline-block text-[12px] text-accent hover:underline">Get it here ↗</a>}
      <form className="mt-2 space-y-1.5" onSubmit={(e) => { e.preventDefault(); run(() => api(`/api/connectors/${c.id}`, { method: 'POST', body: JSON.stringify({ values: vals }) })); }}>
        {c.fields.map((f) => (
          <label key={f.name} className="flex items-center gap-2">
            <span className="w-36 shrink-0 text-[11px] text-white/50">{f.label}{f.optional ? '' : ' *'}</span>
            <input type={f.secret ? 'password' : 'text'} autoComplete="off" value={vals[f.name] ?? ''}
              onChange={(e) => setVals((v) => ({ ...v, [f.name]: e.target.value }))}
              placeholder={f.value ? `${f.value}${f.from_env ? ' (from env)' : ''}` : f.placeholder}
              className="min-w-0 flex-1 rounded-lg border border-white/12 bg-black/30 px-2.5 py-1.5 text-[12.5px] outline-none focus:border-accent" />
          </label>
        ))}
        <div className="flex items-center gap-2 pt-1 text-[12px]">
          <button disabled={busy || !Object.values(vals).some(Boolean)} className="rounded-full bg-accent/25 px-3 py-1 font-semibold text-white disabled:opacity-40">Save & test</button>
          {c.testable && c.state !== 'needs_key' && <button type="button" disabled={busy} onClick={() => run(() => api(`/api/connectors/${c.id}/test`, { method: 'POST' }))} className="rounded-full border border-white/15 px-3 py-1 hover:border-accent">Test</button>}
          {c.state !== 'needs_key' && <button type="button" disabled={busy} onClick={() => run(() => api(`/api/connectors/${c.id}`, { method: 'DELETE' }))} className="rounded-full border border-white/15 px-3 py-1 text-white/50 hover:border-down hover:text-down">Remove</button>}
          {busy && <span className="text-white/50">…</span>}
        </div>
      </form>
      {(msg || c.last_msg) && <p className={`mt-1.5 break-words text-[11px] ${(msg ? msg.ok : c.state === 'connected') ? 'text-up' : 'text-down'}`}>
        {msg ? msg.text : `${c.last_msg}${c.last_test ? ` · ${ago(c.last_test)} ago` : ''}`}</p>}
    </div>
  );
}
