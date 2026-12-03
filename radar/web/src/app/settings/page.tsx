'use client';
import { useCallback, useEffect, useState } from 'react';
import { api } from '@/lib/api';

type Cfg = {
  mode: string; size_sol: number; size_mode: 'match' | 'fixed' | 'ratio'; bankroll_sol: number; ratio: number; max_buy_sol: number; max_buy_sol_hard: number;
  min_leader_sol: number; max_chase_pct: number; max_open: number; max_per_wallet: number; copy_adds: boolean; daily_loss_limit_sol: number;
  min_leader_hold_s: number; max_crowd: number;
  exits: { mirror: boolean; stop_loss_pct: number; take_profit_pct: number; trailing_pct: number; max_hold_min: number; early_exit_pct: number };
  exec: { slippage_pct: number; priority_fee_sol: number; route: 'auto' | 'lightning' | 'local'; jito: boolean; jito_tip_sol: number };
};
type Overview = { settings: Cfg; demo_balance: number; trading_wallet: { pubkey: string | null; sol: number | null; payout: string | null }; password_set: boolean;
  route: 'lightning' | 'local'; lightning: { key: boolean; pubkey: string | null; sol: number | null };
  speed: { rpc_ms: number | null; chain_lag_ms: number | null; custom_rpc: boolean; helius: boolean; tx_stream: boolean; tx_stream_url: boolean;
    pumpportal_stream: boolean; route: string; jito: boolean; priority_fee_sol: number; region: string | null;
    lookup_rpcs?: number; backup_rpc?: boolean; senders?: number; lookup_ms?: number | null };
  jito: { bundles: number; bundle_errors: number; last_error: string | null } | null };

export default function SettingsPage() {
  const [o, setO] = useState<Overview | null>(null);
  const [c, setC] = useState<Cfg | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const load = useCallback(() => api<Overview>('/api/copy').then((x) => { setO(x); setC(x.settings); }).catch(() => {}), []);
  useEffect(() => { load(); }, [load]);
  if (!o || !c) return <div className="mx-auto max-w-5xl pt-6"><div className="skeleton h-60" /></div>;
  const set = (patch: Partial<Cfg>) => setC({ ...c, ...patch });
  const setEx = (patch: Partial<Cfg['exits']>) => setC({ ...c, exits: { ...c.exits, ...patch } });
  const setX = (patch: Partial<Cfg['exec']>) => setC({ ...c, exec: { ...c.exec, ...patch } });
  const save = () => api('/api/copy/settings', { method: 'POST', body: JSON.stringify(c) }).then((r) => { setC(r); setMsg('Saved — live immediately'); setTimeout(() => setMsg(null), 2000); });
  return (
    <div className="mx-auto max-w-5xl space-y-4 pt-2">
      <header className="flex flex-wrap items-end gap-3">
        <div><div className="eyebrow">settings</div><h1 className="display text-[44px] leading-none md:text-[56px]">How to copy.</h1></div>
        <div className="ml-auto flex items-center gap-2">{msg && <span className="text-[12px] text-up">{msg}</span>}<button onClick={save} className="btn-primary !py-2">Save</button></div>
      </header>

      <Card title="Size">
        <Row label="Sizing">
          {(['match', 'fixed', 'ratio'] as const).map((m) => (
            <button key={m} onClick={() => set({ size_mode: m })} className={`rounded-full border px-3 py-1 text-[12px] ${c.size_mode === m ? 'border-accent bg-accent/20' : 'border-white/15 text-white/55'}`}>
              {m === 'match' ? 'Match their share (exact copy)' : m === 'fixed' ? 'Fixed' : 'Ratio of their buy'}</button>))}
        </Row>
        {c.size_mode === 'match' && <>
          <Num label="Money you give Radar (◎, 0 = whole balance)" v={c.bankroll_sol} on={(v) => set({ bankroll_sol: v })} step={0.1}
            hint="they spend 10% of their SOL → you spend 10% of this (what's left of it). Sells mirror their exact fraction." />
          <p className="text-[11.5px] text-white/50">Their balance is read live from the chain. Until it's known for a brand-new wallet, a copy uses the fixed size below.</p>
        </>}
        <Num label={c.size_mode === 'fixed' ? 'Copy size (◎)' : 'Fallback size (◎)'} v={c.size_sol} on={(v) => set({ size_sol: v })} step={0.01} hint="a wallet's own size (Connectors) overrides everything" />
        {c.size_mode === 'ratio' && <Num label="Ratio of their buy" v={c.ratio} on={(v) => set({ ratio: v })} step={0.01} hint="0.1 = they buy ◎5 → you buy ◎0.5" />}
        <Num label="Max per copy (◎)" v={c.max_buy_sol} on={(v) => set({ max_buy_sol: v })} step={0.1} />
        <Num label="Real-money hard cap (◎)" v={c.max_buy_sol_hard} on={(v) => set({ max_buy_sol_hard: v })} step={0.05} hint="no real copy is ever bigger than this" />
        <Toggle label="Copy their add-on buys (every one, sized the same way)" on={c.copy_adds} set={(v) => set({ copy_adds: v })} />
      </Card>

      <Card title="Which trades">
        <p className="text-[11.5px] text-white/50">Default: copy every trade exactly. These only exist if you want to filter.</p>
        <Num label="Skip fast flippers (s, 0 = off)" v={c.min_leader_hold_s} on={(v) => set({ min_leader_hold_s: v })}
          hint="skip wallets that usually sell within this many seconds — you can't win those from behind (needs 5 of their round trips)" />
        <Num label="Skip crowded buys (0 = off)" v={c.max_crowd} on={(v) => set({ max_crowd: v })}
          hint="skip when more than this many other buys hit the coin in their slot — other copiers got there first" />
        <Num label="Ignore their buys under (◎, 0 = copy all)" v={c.min_leader_sol} on={(v) => set({ min_leader_sol: v })} step={0.01} />
        <Num label="Don't chase past (%, 0 = never skip)" v={c.max_chase_pct} on={(v) => set({ max_chase_pct: v })} hint="skip when the price already ran this far past their fill" />
        <Num label="Max open copies" v={c.max_open} on={(v) => set({ max_open: v })} />
        <Num label="Max open per wallet" v={c.max_per_wallet} on={(v) => set({ max_per_wallet: v })} />
        <Num label="Real daily loss limit (◎, 0 = off)" v={c.daily_loss_limit_sol} on={(v) => set({ daily_loss_limit_sol: v })} step={0.1} />
      </Card>

      <Card title="Exits">
        <Toggle label="Mirror their sells (they sell half their bag → you sell half yours, at once)" on={c.exits.mirror} set={(v) => setEx({ mirror: v })} />
        <p className="text-[11.5px] text-white/50">The rest are off by default — an exact copy exits only when they do.</p>
        <Num label="Stop loss (%, 0 = off)" v={c.exits.stop_loss_pct} on={(v) => setEx({ stop_loss_pct: v })} />
        <Num label="Early exit (% of their usual gain, 0 = off)" v={c.exits.early_exit_pct} on={(v) => setEx({ early_exit_pct: v })}
          hint="e.g. 70: they usually make +50% → you take profit at +35%, before their sell hits the price" />
        <Num label="Take profit (%, 0 = off)" v={c.exits.take_profit_pct} on={(v) => setEx({ take_profit_pct: v })} />
        <Num label="Trailing stop (%, 0 = off)" v={c.exits.trailing_pct} on={(v) => setEx({ trailing_pct: v })} hint="arms at +20%" />
        <Num label="Max hold (min, 0 = off)" v={c.exits.max_hold_min} on={(v) => setEx({ max_hold_min: v })} />
      </Card>

      <Card title="Execution (real money)">
        <Row label="Send copies through">
          {(['auto', 'lightning', 'local'] as const).map((r) => (
            <button key={r} onClick={() => setX({ route: r })} className={`rounded-full border px-3 py-1 text-[12px] ${c.exec.route === r ? 'border-accent bg-accent/20' : 'border-white/15 text-white/55'}`}>
              {r === 'auto' ? 'Auto' : r === 'lightning' ? '⚡ PumpPortal Lightning' : 'Radar trading wallet'}</button>))}
        </Row>
        <p className="text-[11.5px] text-white/50">
          {o.route === 'lightning'
            ? <>⚡ Now: <b className="text-white">Lightning</b> — one call; PumpPortal signs and lands the trade from your PumpPortal-linked wallet (the fastest route). Fund that wallet with the SOL you copy with
              {o.lightning.pubkey ? <> · <span className="num">{o.lightning.pubkey.slice(0, 6)}…</span>{o.lightning.sol != null ? ` holds ◎${o.lightning.sol.toFixed(4)}` : ''}</> : ' (add its address on Connectors → PumpPortal to see its balance here)'}.</>
            : <>Now: <b className="text-white">Radar trading wallet</b> — the swap is built (PumpPortal / Jupiter), signed here and sent through your RPC.
              {!o.lightning.key && ' Add a PumpPortal API key on Connectors to unlock Lightning.'}</>}
        </p>
        <Num label="Slippage (%)" v={c.exec.slippage_pct} on={(v) => setX({ slippage_pct: v })} hint="memecoins move fast: too tight and copies fail" />
        <Num label="Priority fee (◎)" v={c.exec.priority_fee_sol} on={(v) => setX({ priority_fee_sol: v })} step={0.0001} hint="higher lands faster; 0.001 is a good start" />
        <Toggle label="Also land through Jito (trading wallet: RPC + a Jito bundle at once · Lightning: Jito only)" on={c.exec.jito} set={(v) => setX({ jito: v })} />
        {c.exec.jito && <Num label="Jito tip (◎)" v={c.exec.jito_tip_sol} on={(v) => setX({ jito_tip_sol: v })} step={0.0001}
          hint="paid only when the bundle is what lands; 0.0002–0.001 is typical" />}
        {o.jito && (o.jito.bundles > 0 || o.jito.bundle_errors > 0) && <p className="num text-[11px] text-white/45">Jito: {o.jito.bundles} bundles sent · {o.jito.bundle_errors} refused{o.jito.last_error ? ` · last: ${o.jito.last_error}` : ''}</p>}
      </Card>

      <Speed s={o.speed} />

      <Card title="Demo money">
        <div className="flex items-center gap-3 text-[13px]">
          <span className="num">◎{o.demo_balance.toFixed(3)}</span>
          <button onClick={() => confirm('Close every demo copy and reset demo money to ◎100?') && api('/api/copy/demo/reset', { method: 'POST' }).then(load)}
            className="rounded-full border border-white/15 px-3 py-1 text-[12px] text-white/70 hover:text-white">Reset to ◎100</button>
        </div>
      </Card>

      <TradingWallet o={o} reload={load} />
    </div>
  );
}

function TradingWallet({ o, reload }: { o: Overview; reload: () => void }) {
  const w = o.trading_wallet;
  const [payout, setPayout] = useState(w.payout || '');
  const [pw, setPw] = useState('');
  const [amt, setAmt] = useState('');
  const [out, setOut] = useState<string | null>(null);
  const run = (p: Promise<any>, ok: (r: any) => string) => p.then((r) => { setOut(ok(r)); reload(); }).catch((e) => setOut(String(e?.message || e)));
  return (
    <Card title="Trading wallet (real money)">
      <p className="text-[12px] text-white/55">Radar never asks for your main wallet&apos;s seed phrase. It creates a separate trading wallet, keeps its key encrypted on the server,
        and only ever holds what you deposit. Withdraw or export the key any time (both need your password).</p>
      {!w.pubkey ? (
        <button onClick={() => run(api('/api/copy/wallet', { method: 'POST' }), () => 'Trading wallet created — deposit SOL to it, then switch on Real money.')} className="btn-primary mt-3 !py-2">Create trading wallet</button>
      ) : (
        <div className="mt-3 space-y-2 text-[13px]">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-white/50">Deposit address</span>
            <button onClick={() => navigator.clipboard?.writeText(w.pubkey!)} className="num break-all text-left hover:text-accent" title="Copy">{w.pubkey}</button>
            <span className="num ml-auto">◎{(w.sol ?? 0).toFixed(4)}</span>
            <button onClick={() => run(api('/api/copy/wallet/refresh', { method: 'POST' }), (r) => `Balance ◎${r.sol.toFixed(4)}`)} className="text-[12px] text-white/50 hover:text-white">refresh</button>
          </div>
          <div className="flex flex-wrap gap-2">
            <input value={payout} onChange={(e) => setPayout(e.target.value)} placeholder="Your own wallet (where withdrawals go)" className="min-w-0 flex-1 rounded-lg border border-white/15 bg-black/40 px-3 py-1.5 text-[12px]" />
            <button onClick={() => run(api('/api/copy/wallet/payout', { method: 'POST', body: JSON.stringify({ address: payout }) }), () => 'Payout wallet saved')} className="rounded-full border border-white/15 px-3 text-[12px]">Save</button>
          </div>
          <div className="flex flex-wrap gap-2">
            <input type="password" value={pw} onChange={(e) => setPw(e.target.value)} placeholder="Password" className="w-40 rounded-lg border border-white/15 bg-black/40 px-3 py-1.5 text-[12px]" />
            <input value={amt} onChange={(e) => setAmt(e.target.value)} placeholder="◎ (empty = all)" className="w-32 rounded-lg border border-white/15 bg-black/40 px-3 py-1.5 text-[12px]" />
            <button onClick={() => run(api('/api/copy/wallet/withdraw', { method: 'POST', body: JSON.stringify({ sol: amt ? Number(amt) : null, password: pw }) }), (r) => `Sent — ${r.signature}`)} className="rounded-full border border-white/15 px-3 text-[12px]">Withdraw</button>
            <button onClick={() => run(api('/api/copy/wallet/export', { method: 'POST', body: JSON.stringify({ password: pw }) }), (r) => `Private key: ${r.private_key} — ${r.note}`)} className="rounded-full border border-white/15 px-3 text-[12px]">Export key</button>
            <button onClick={() => confirm('Forget this trading wallet? (only when it is empty)') && run(api('/api/copy/wallet/forget', { method: 'POST', body: JSON.stringify({ password: pw }) }), () => 'Forgotten')} className="rounded-full border border-down/40 px-3 text-[12px] text-down">Forget</button>
          </div>
        </div>
      )}
      {out && <p className="mt-2 break-all text-[12px] text-white/70">{out}</p>}
    </Card>
  );
}

function Speed({ s }: { s: Overview['speed'] }) {
  const items: [boolean, string, string][] = [
    [s.custom_rpc || s.helius, 'Paid RPC / Helius', s.custom_rpc ? 'your own node is used first' : s.helius ? 'Helius is used' : 'public node — slow and drops notifications. Connectors → Custom RPC or Helius'],
    [s.tx_stream, 'Full-transaction stream', s.tx_stream ? 'on — every wallet trade arrives complete, no lookup' : s.tx_stream_url ? 'your plan refused transactionSubscribe' : 'add a Geyser / Enhanced WebSocket URL (Connectors → Custom RPC) or a Helius plan that has it'],
    [!!s.backup_rpc, 'Backup RPC (raced)', s.backup_rpc ? `on — lookups and sends race ${s.lookup_rpcs} RPCs, first answer wins` : 'add a second provider (Connectors → Backup RPC) so one slow node never costs a copy'],
    [(s.senders ?? 0) > 0, 'Fast senders', (s.senders ?? 0) > 0 ? `${s.senders} sender(s) — tip inside each real swap, sprayed everywhere at once` : 'Connectors → Fast senders (e.g. Helius Sender, no key needed) — real trades land sooner'],
    [s.pumpportal_stream, 'PumpPortal live trades', s.pumpportal_stream ? 'on — fastest pump.fun signal' : 'needs a PumpPortal key whose linked wallet holds ≥ 0.02 SOL'],
    [s.route === 'lightning', 'Lightning route', s.route === 'lightning' ? 'on' : 'add a PumpPortal key for one-call sends'],
    [s.jito, 'Jito landing', s.jito ? 'on' : 'turn on above to land in the next block more often'],
    [s.priority_fee_sol >= 0.001, 'Priority fee ≥ ◎0.001', `now ◎${s.priority_fee_sol}`],
    [s.rpc_ms != null && s.rpc_ms < 60, 'Server close to the RPC', s.rpc_ms != null ? `${s.rpc_ms} ms round trip to your RPC${s.rpc_ms >= 60 ? ' — host in Frankfurt / Amsterdam / New York, or pick an RPC in your server\'s region' : ''}` : 'measuring…'],
  ];
  return (
    <Card title="Speed checklist">
      {s.chain_lag_ms != null && <p className="num text-[12px] text-white/60">Wallet notifications arrive ~{s.chain_lag_ms} ms behind the chain.</p>}
      {s.lookup_ms != null && <p className="num text-[12px] text-white/60">Non-pump.fun trades are read ~{s.lookup_ms} ms after the notification (a full-transaction stream makes this 0).</p>}
      <p className="text-[12px] text-white/50">A backup poller re-checks every wallet every 2 s, so a trade the websocket drops is still copied.</p>
      <ul className="space-y-1.5 text-[12.5px]">
        {items.map(([ok, name, why]) => (
          <li key={name} className="flex gap-2"><span className={ok ? 'text-up' : 'text-warn'}>{ok ? '✓' : '○'}</span><b className="w-56 shrink-0 font-semibold">{name}</b><span className="text-white/50">{why}</span></li>
        ))}
      </ul>
    </Card>
  );
}

function Card({ title, children }: { title: string; children: React.ReactNode }) {
  return <section className="glass rounded-2xl p-4"><div className="eyebrow mb-3">{title}</div><div className="space-y-2.5">{children}</div></section>;
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return <div className="flex flex-wrap items-center gap-2"><span className="w-56 text-[12.5px] text-white/65">{label}</span>{children}</div>;
}

function Num({ label, v, on, step = 1, hint }: { label: string; v: number; on: (v: number) => void; step?: number; hint?: string }) {
  return (
    <Row label={label}>
      <input type="number" step={step} value={v} onChange={(e) => on(Number(e.target.value))}
        className="num w-28 rounded-lg border border-white/15 bg-black/40 px-2.5 py-1 text-[13px] outline-none focus:border-accent" />
      {hint && <span className="text-[11px] text-white/40">{hint}</span>}
    </Row>
  );
}

function Toggle({ label, on, set }: { label: string; on: boolean; set: (v: boolean) => void }) {
  return (
    <button onClick={() => set(!on)} className="flex items-center gap-3 text-left text-[12.5px] text-white/75">
      <span className={`relative h-5 w-9 shrink-0 rounded-full transition ${on ? 'bg-accent' : 'bg-white/15'}`}><span className={`absolute top-0.5 h-4 w-4 rounded-full bg-white transition ${on ? 'left-[18px]' : 'left-0.5'}`} /></span>
      {label}
    </button>
  );
}
