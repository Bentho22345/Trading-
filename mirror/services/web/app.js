// MIRROR PWA. No framework, no third-party code. All server/chain text is
// escaped before it reaches the DOM (token names are attacker-controlled).
"use strict";

const $ = s => document.querySelector(s);
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const short = s => (s && s.length > 12 ? s.slice(0, 4) + "…" + s.slice(-4) : s || "");
const sol = v => (v == null ? "–" : (Math.abs(v) < 1 ? v.toFixed(4) : v.toFixed(3)) + " SOL");
const time = () => new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });

let feed = [], log = [], ws = null, catalog = [], connected = [];

function toast(msg) {
  const t = $("#toast");
  t.textContent = msg;
  t.classList.remove("hidden");
  clearTimeout(toast.h);
  toast.h = setTimeout(() => t.classList.add("hidden"), 3500);
}

async function api(method, path, body) {
  const opt = { method, headers: { "x-mirror": "1" }, credentials: "same-origin" };
  if (body !== undefined) {
    opt.headers["content-type"] = "application/json";
    opt.body = JSON.stringify(body);
  }
  const r = await fetch(path, opt);
  if (r.status === 401) {
    showLogin();
    throw new Error("login required");
  }
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || "HTTP " + r.status);
  return j;
}

// ---------------- auth ----------------
function showLogin() {
  $("#app").classList.add("hidden");
  $("#login").classList.remove("hidden");
  $("#code").focus();
}
async function doLogin() {
  $("#loginErr").textContent = "";
  try {
    await api("POST", "/api/login", { code: $("#code").value.trim() });
    $("#code").value = "";
    start();
  } catch (e) {
    $("#loginErr").textContent = e.message;
  }
}
$("#loginBtn").onclick = doLogin;
$("#code").addEventListener("keyup", e => e.key === "Enter" && doLogin());

// ---------------- routing ----------------
function route() {
  const v = (location.hash || "#dash").slice(1);
  document.querySelectorAll(".view").forEach(x => x.classList.toggle("hidden", x.id !== "view-" + v));
  document.querySelectorAll("nav a").forEach(a => a.classList.toggle("on", a.dataset.v === v));
  if (v === "conn") loadConnectors();
}
addEventListener("hashchange", route);

// ---------------- live data ----------------
function renderStatus(s) {
  if (!s) return;
  const m = $("#mode");
  m.textContent = s.run_mode.toUpperCase();
  m.className = "pill " + s.run_mode;
  $("#s-bank").textContent = sol(s.bankroll_sol);
  $("#s-free").textContent = sol(s.free_sol);
  $("#s-open").textContent = s.open_positions;
  $("#s-today").textContent = sol(s.realized_today_sol);
  const f = [];
  if (s.killed) f.push("KILLED");
  if (s.buys_paused) f.push("BUYS PAUSED");
  (s.paused_venues || []).forEach(v => f.push("venue paused: " + v));
  $("#flags").innerHTML = f.map(x => `<span>${esc(x)}</span>`).join("");
  $("#sources").innerHTML = "<tr><th>Source</th><th>OK</th><th>Lag</th><th>Wins</th></tr>" +
    (s.sources || []).map(x => `<tr><td>${esc(x.source)}</td><td>${x.healthy ? "✅" : "❌"}</td><td>${esc(x.lag_slots)}</td><td>${esc(x.wins)}/${esc(x.arrivals)}</td></tr>`).join("");
}

function renderPositions(ps) {
  const el = $("#positions");
  if (!ps || !ps.length) {
    el.innerHTML = '<p class="muted">No open positions.</p>';
    return;
  }
  el.innerHTML = ps.map(p => `
    <div class="card">
      <div class="conn-h"><b>${esc(short(p.mint))}</b><span class="badge">${esc(p.venue)}${p.shadow ? " · shadow" : ""}</span></div>
      <div class="kv">leader ${esc(p.leader_name)} · cost ${sol(p.cost_sol)} · value ${sol(p.value_sol)} · uPnL ${sol(p.unrealized_sol)}</div>
      <div class="row">
        <button class="small" data-sell="${esc(p.lot_id)}" data-f="0.5">Sell 50%</button>
        <button class="small" data-sell="${esc(p.lot_id)}" data-f="1">Sell 100%</button>
      </div>
    </div>`).join("");
  el.querySelectorAll("[data-sell]").forEach(b => b.onclick = async () => {
    if (!confirm(`Sell ${b.dataset.f * 100}% of ${b.dataset.sell}?`)) return;
    try {
      await api("POST", "/api/command", { cmd: "sell_lot", lot_id: b.dataset.sell, fraction: Number(b.dataset.f) });
      toast("Sell sent");
    } catch (e) { toast(e.message); }
  });
}

function line(e) {
  switch (e.type) {
    case "filled": {
      const f = e;
      const pnl = f.pnl_sol != null ? ` · PnL ${sol(f.pnl_sol)} (${f.pnl_pct.toFixed(1)}%)` : "";
      return `<span class="${f.side}">${f.side === "buy" ? "🟢 BUY" : "🔴 SELL"}</span> ${esc(short(f.mint))} · ${esc(f.leader_name)} · me ${sol(f.my_sol)}${f.shadow ? " (shadow)" : ""}${f.slot_delta != null ? " · Δslot " + esc(f.slot_delta) : ""}${pnl}`;
    }
    case "detected": return `👀 ${esc(e.leader_name)} ${esc(e.side)} ${esc(short(e.mint))} ${sol(e.sol)} via ${esc(e.source)}`;
    case "skipped": return `<span class="warn">⚠️ SKIP</span> ${esc(e.leader_name)} ${esc(short(e.mint))}: ${esc(e.reason)}`;
    case "failed": return `<span class="crit">❌ FAILED</span> ${esc(e.leader_name)} ${esc(short(e.mint))}: ${esc(e.reason)}`;
    case "alert": return `<span class="${e.level === "critical" ? "crit" : e.level === "warn" ? "warn" : ""}">${e.level === "critical" ? "🚨" : "ℹ️"} ${esc(e.title)}</span> ${esc(e.detail)}`;
    case "config_changed": return `⚙️ ${esc(e.key)}: ${esc(e.old)} → ${esc(e.new)} (${esc(e.actor)})`;
    default: return null;
  }
}

const seen = new Set(), seenQ = [];
function onEvent(e) {
  if (e.type === "status") return renderStatus(e);
  if (e.type !== "positions") {
    const k = JSON.stringify(e);
    if (seen.has(k)) return;
    seen.add(k); seenQ.push(k);
    if (seenQ.length > 400) seen.delete(seenQ.shift());
  }
  if (e.type === "positions") return renderPositions(e.positions);
  const l = line(e);
  if (!l) return;
  const item = `<li><span class="t">${time()}</span>${l}</li>`;
  if (["filled", "detected"].includes(e.type)) {
    feed.unshift(item);
    feed = feed.slice(0, 80);
    $("#feed").innerHTML = feed.join("");
  } else {
    log.unshift(item);
    log = log.slice(0, 200);
    $("#log").innerHTML = log.join("");
    if (e.type === "alert" && e.level === "critical") toast("🚨 " + e.title);
  }
}

function connect() {
  if (ws) ws.close();
  ws = new WebSocket((location.protocol === "https:" ? "wss://" : "ws://") + location.host + "/api/ws");
  ws.onopen = () => $("#conn").classList.add("on");
  ws.onclose = () => {
    $("#conn").classList.remove("on");
    setTimeout(connect, 3000);
  };
  ws.onmessage = m => { try { onEvent(JSON.parse(m.data)); } catch (_) {} };
}

// ---------------- controls ----------------
function holdToConfirm(btn, ms, fire) {
  let t0 = 0, raf = 0;
  const bar = btn.querySelector("i");
  const tick = () => {
    const p = Math.min(1, (performance.now() - t0) / ms);
    bar.style.width = p * 100 + "%";
    if (p >= 1) { stop(); fire(); return; }
    raf = requestAnimationFrame(tick);
  };
  const begin = e => { e.preventDefault(); t0 = performance.now(); raf = requestAnimationFrame(tick); };
  const stop = () => { cancelAnimationFrame(raf); bar.style.width = "0"; };
  btn.addEventListener("pointerdown", begin);
  ["pointerup", "pointerleave", "pointercancel"].forEach(ev => btn.addEventListener(ev, stop));
}
document.querySelectorAll(".hold").forEach(b => holdToConfirm(b, 2000, async () => {
  try {
    await api("POST", "/api/command", { cmd: b.dataset.cmd });
    toast(b.dataset.cmd === "kill" ? "KILL sent: new buys stopped" : "PANIC SELL sent");
  } catch (e) { toast(e.message); }
}));
$("#pauseBtn").onclick = () => api("POST", "/api/command", { cmd: "pause_buys" }).then(() => toast("Buys paused"), e => toast(e.message));
$("#resumeBtn").onclick = () => api("POST", "/api/command", { cmd: "resume_buys" }).then(() => toast("Resumed"), e => toast(e.message));

// ---------------- connectors page ----------------
function looksLikeKey(v) {
  const t = v.trim();
  if (t.startsWith("[") && t.split(",").length >= 32) return true;
  if (/^[1-9A-HJ-NP-Za-km-z]{80,90}$/.test(t)) return true;
  const w = t.split(/\s+/);
  return [12, 15, 18, 21, 24].includes(w.length) && w.every(x => /^[a-z]{3,8}$/.test(x));
}

async function loadConnectors() {
  try {
    const c = await api("GET", "/api/connectors");
    catalog = c.catalog;
    connected = c.connected;
    renderConnectors();
    const w = await api("GET", "/api/wallets");
    renderWallets(w.wallets || [], w.live || []);
  } catch (e) { toast(e.message); }
}

function renderWallets(list, live) {
  const stats = Object.fromEntries((live || []).map(l => [l.name, l]));
  $("#wallets").innerHTML = list.length ? list.map(w => {
    const s = stats[w.name] || {};
    return `<div class="card">
      <div class="conn-h"><b>${esc(w.name)}</b><span class="badge ${w.paused ? "" : "ok"}">${w.paused ? "track only" : "copying"} · ×${esc(w.w_mult)}</span></div>
      <div class="kv">${esc(w.address)}</div>
      <div class="kv">copies ${esc(s.copies ?? 0)} · our PnL ${sol(s.our_pnl_sol ?? 0)}</div>
      <div class="row">
        <button class="small" data-wtest="${esc(w.address)}">Test</button>
        <button class="small" data-wmode="${esc(w.name)}" data-copy="${w.paused}">${w.paused ? "Start copying" : "Track only"}</button>
        <button class="small" data-wdel="${esc(w.name)}">Remove</button>
      </div>
    </div>`;
  }).join("") : '<p class="muted">No wallets yet.</p>';
  document.querySelectorAll("[data-wtest]").forEach(b => b.onclick = () => testWallet(b.dataset.wtest));
  document.querySelectorAll("[data-wmode]").forEach(b => b.onclick = async () => {
    try { await api("PUT", `/api/wallets/${encodeURIComponent(b.dataset.wmode)}/mode`, { copy: b.dataset.copy === "true" }); loadConnectors(); }
    catch (e) { toast(e.message); }
  });
  document.querySelectorAll("[data-wdel]").forEach(b => b.onclick = async () => {
    if (!confirm(`Stop tracking ${b.dataset.wdel}? Open positions stay until you sell them.`)) return;
    try { await api("DELETE", `/api/wallets/${encodeURIComponent(b.dataset.wdel)}`); loadConnectors(); }
    catch (e) { toast(e.message); }
  });
}

async function testWallet(addr) {
  const msg = $("#w-msg");
  if (looksLikeKey(addr)) { msg.innerHTML = '<span class="err">That is a private key, not an address. Never paste key material.</span>'; return; }
  msg.textContent = "Checking…";
  try {
    const r = await api("POST", "/api/wallets/test", { address: addr });
    msg.innerHTML = `<span class="${r.is_wallet ? "buy" : "warn"}">${esc(r.detail)}</span>${r.sol != null ? " · " + sol(r.sol) : ""}`;
  } catch (e) { msg.innerHTML = `<span class="err">${esc(e.message)}</span>`; }
}

async function addWallet(copy) {
  const address = $("#w-addr").value.trim(), name = $("#w-name").value.trim(), w_mult = Number($("#w-mult").value || 1);
  if (looksLikeKey(address)) { $("#w-msg").innerHTML = '<span class="err">That is a private key, not an address. Never paste key material.</span>'; $("#w-addr").value = ""; return; }
  if (!address || !name) { $("#w-msg").textContent = "Address and name are required."; return; }
  try {
    await api("POST", "/api/wallets", { address, name, w_mult, copy });
    $("#w-addr").value = ""; $("#w-name").value = "";
    $("#w-msg").textContent = copy ? `Copying ${name}.` : `Tracking ${name} (no trades).`;
    loadConnectors();
  } catch (e) { $("#w-msg").innerHTML = `<span class="err">${esc(e.message)}</span>`; }
}
$("#w-test").onclick = () => testWallet($("#w-addr").value.trim());
$("#w-track").onclick = () => addWallet(false);
$("#w-copy").onclick = () => addWallet(true);

function renderConnectors() {
  const byKind = {};
  connected.forEach(c => (byKind[c.kind] = byKind[c.kind] || []).push(c));
  $("#connectors").innerHTML = catalog.map(k => {
    const items = byKind[k.kind] || [];
    const isCustom = k.kind === "custom";
    const saved = !isCustom && items[0];
    const form = k.fields.map(f => {
      const cur = saved ? saved.fields[f.key] || "" : "";
      return `<input data-k="${esc(k.kind)}" data-f="${esc(f.key)}" type="${f.secret ? "password" : "text"}" autocomplete="off" spellcheck="false"
        placeholder="${esc(f.label)}${cur ? " (saved: " + esc(cur) + ")" : " – " + esc(f.placeholder)}">`;
    }).join("");
    const customs = isCustom ? items.map(c => `<div class="kv">${esc(c.id.slice(7))}: ${esc(c.fields.url || "")} <button class="small" data-del="${esc(c.id)}">Remove</button> <button class="small" data-ctest="${esc(c.id)}">Test</button></div>`).join("") : "";
    const state = saved ? (saved.env_override ? '<span class="badge ok">env override</span>' : '<span class="badge ok">connected</span>') : '<span class="badge">not set</span>';
    return `<div class="card">
      <div class="conn-h"><b>${esc(k.label)}</b><span>${k.verified ? "" : '<span class="badge unv" title="endpoint not yet verified against official docs">TODO_VERIFY</span> '}${isCustom ? "" : state}</span></div>
      <div class="muted">${esc(k.help)} <i>Applies: ${esc(k.applies)}.</i></div>
      ${customs}
      ${form}
      <div class="row">
        <button class="small" data-test="${esc(k.kind)}">Test</button>
        <button class="small primary" data-save="${esc(k.kind)}">${isCustom ? "Add" : "Save"}</button>
        ${saved ? `<button class="small" data-del="${esc(saved.id)}">Remove</button>` : ""}
      </div>
      <div class="kv" id="res-${esc(k.kind)}"></div>
    </div>`;
  }).join("");

  const fieldsOf = kind => {
    const o = {};
    document.querySelectorAll(`input[data-k="${kind}"]`).forEach(i => (o[i.dataset.f] = i.value));
    return o;
  };
  const guard = (kind, fields) => {
    if (Object.values(fields).some(looksLikeKey)) {
      $("#res-" + kind).innerHTML = '<span class="err">That looks like a wallet private key or seed phrase. Never paste key material here.</span>';
      document.querySelectorAll(`input[data-k="${kind}"]`).forEach(i => (i.value = ""));
      return false;
    }
    return true;
  };
  document.querySelectorAll("[data-save]").forEach(b => b.onclick = async () => {
    const kind = b.dataset.save, fields = fieldsOf(kind);
    if (!guard(kind, fields)) return;
    try {
      const r = await api("PUT", "/api/connectors", { kind, fields });
      toast(`Saved ${r.id}. Applies: ${r.applies}.`);
      loadConnectors();
    } catch (e) { $("#res-" + kind).innerHTML = `<span class="err">${esc(e.message)}</span>`; }
  });
  document.querySelectorAll("[data-test]").forEach(b => b.onclick = async () => {
    const kind = b.dataset.test, fields = fieldsOf(kind);
    if (!guard(kind, fields)) return;
    $("#res-" + kind).textContent = "Testing…";
    try {
      const r = await api("POST", "/api/connectors/test", { kind, fields });
      $("#res-" + kind).innerHTML = `<span class="${r.ok ? "buy" : "err"}">${r.ok ? "✅" : "❌"} ${esc(r.detail)}</span> · ${esc(r.latency_ms)} ms`;
    } catch (e) { $("#res-" + kind).innerHTML = `<span class="err">${esc(e.message)}</span>`; }
  });
  document.querySelectorAll("[data-ctest]").forEach(b => b.onclick = async () => {
    try {
      const r = await api("POST", "/api/connectors/test", { kind: "custom", fields: { name: b.dataset.ctest.slice(7) } });
      toast(`${r.ok ? "✅" : "❌"} ${r.detail}`);
    } catch (e) { toast(e.message); }
  });
  document.querySelectorAll("[data-del]").forEach(b => b.onclick = async () => {
    if (!confirm(`Remove ${b.dataset.del}? The stored key is deleted.`)) return;
    try { await api("DELETE", `/api/connectors/${encodeURIComponent(b.dataset.del)}`); loadConnectors(); }
    catch (e) { toast(e.message); }
  });
}

// ---------------- boot ----------------
async function start() {
  try {
    const s = await api("GET", "/api/status");
    $("#login").classList.add("hidden");
    $("#app").classList.remove("hidden");
    renderStatus(s.status);
    renderPositions(s.positions);
    (s.recent || []).slice().reverse().forEach(onEvent);
    connect();
    route();
  } catch (_) { /* showLogin() already called on 401 */ }
}
if ("serviceWorker" in navigator) navigator.serviceWorker.register("sw.js").catch(() => {});
start();
