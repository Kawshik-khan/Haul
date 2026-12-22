'use strict';
// Haul license admin. Plain JS, no build step. Every server value goes through esc()
// before it reaches innerHTML; handlers are wired by data-act, never inline (the CSP forbids it).

const $ = (s, el = document) => el.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const app = $('#app');
const S = {
  pubkey: '', db: '', view: '', keysFilter: 'all', q: '', appVer: '', expiringDays: 30,
  rows: [], total: 0, totals: null, appVersions: [], made: null, devices: 1,
  auditFilter: 'all', reqFilter: 'new', newRequests: 0,
  dashMode: 'expiring', dashDays: 30, dashMonths: 6, lookup: null,
};

// ---------------------------------------------------------------- server
async function api(path, body) {
  const opt = body === undefined ? {} : { method: 'POST', headers: { 'content-type': 'application/json', 'x-haul-admin': '1' }, body: JSON.stringify(body) };
  const r = await fetch('/admin/api/' + path, { credentials: 'same-origin', ...opt });
  let v = {};
  try { v = await r.json(); } catch { /* not json */ }
  if (r.status === 401 && path !== 'login') { showLogin(); throw new Error('signed out'); }
  if (!r.ok || v.ok === false) throw new Error(v.error || 'The server had a problem.');
  return v;
}

function toast(msg, bad = false) {
  const t = $('#toast');
  t.textContent = msg; t.className = 'toast' + (bad ? ' bad' : ''); t.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => (t.hidden = true), 2800);
}

// ---------------------------------------------------------------- formatting
const num = (n) => Number(n || 0).toLocaleString('en-US');
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const pad = (n) => String(n).padStart(2, '0');
function day(ts) { const d = new Date(ts * 1000); return `${d.getDate()} ${MONTHS[d.getMonth()]}`; }
function stamp(ts) { const d = new Date(ts * 1000); return `${day(ts)}, ${pad(d.getHours())}:${pad(d.getMinutes())}`; }
function full(ts) { const d = new Date(ts * 1000); return `${day(ts)} ${d.getFullYear()}, ${pad(d.getHours())}:${pad(d.getMinutes())}`; }
function ago(ts) {
  if (!ts) return '–';
  const s = Math.floor(Date.now() / 1000) - ts;
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 2 * 86400) return 'Yesterday';
  return day(ts);
}
function when(ts) {
  const d = new Date(ts * 1000), n = new Date();
  return d.toDateString() === n.toDateString() ? `Today, ${pad(d.getHours())}:${pad(d.getMinutes())}` : stamp(ts);
}
const shortDev = (h) => (h && h.length > 12 ? `${h.slice(0, 4)}…${h.slice(-4)}` : h || '–');
const PLAN = { lifetime: 'Lifetime', '1year': '1 year' };
const PRICE = { '1year': '100 tk a year' };
const planName = (p) => PLAN[p] || p;
/** "Ends 10 Dec 2027", "Ends 10 Dec 2027 · 5d left", "Ended …", "Starts at activation". */
function endsInfo(r) {
  if (r.plan !== '1year') return { text: '', soon: false };
  if (!r.expires_at) return { text: 'Starts at activation', soon: false };
  const d = `${day(r.expires_at)} ${new Date(r.expires_at * 1000).getFullYear()}`;
  const left = r.expires_at - Math.floor(Date.now() / 1000);
  if (left <= 0) return { text: `Ended ${d}`, soon: false };
  const leftDays = Math.max(1, Math.ceil(left / 86400));
  if (r.status !== 'revoked' && leftDays <= S.expiringDays) {
    return { text: `Ends ${d} · ${leftDays}d left`, soon: true };
  }
  return { text: `Ends ${d}`, soon: false };
}
const verLabel = (v) => (!v ? '–' : v === 'unknown' ? 'Unknown' : `v${v}`);
const pcs = (n) => `${n} ${n === 1 ? 'PC' : 'PCs'}`;
const bdt = (n) => `${num(n)} tk`;
const bdtSigned = (n) => (Number(n) < 0 ? `−${bdt(-Number(n))}` : `+${bdt(n)}`);
function monthLabel(ym) {
  const [y, m] = String(ym || '').split('-');
  const mi = Number(m) - 1;
  return mi >= 0 && mi < 12 ? `${MONTHS[mi]} '${y.slice(2)}` : ym;
}
function expiryCountdown(ts, nowTs) {
  if (!ts) return { label: '–', tone: '' };
  const diff = ts - nowTs;
  if (diff <= 0) {
    const over = Math.max(1, Math.floor(-diff / 86400));
    return { label: over === 1 ? 'Ended 1d ago' : `Ended ${over}d ago`, tone: 'red' };
  }
  const days = Math.max(1, Math.ceil(diff / 86400));
  if (days <= 7) return { label: days === 1 ? 'Ends tomorrow' : `${days}d left`, tone: 'red' };
  if (days <= 30) return { label: `${days}d left`, tone: 'amber' };
  return { label: `${days}d left`, tone: 'blue' };
}
function renewReminderMsg(r) {
  const endDate = r.expires_at ? `${day(r.expires_at)} ${new Date(r.expires_at * 1000).getFullYear()}` : 'soon';
  const expired = r.expires_at && r.expires_at * 1000 <= Date.now();
  const statusLine = expired
    ? `Your Haul license (${r.lid}) ended on ${endDate}.`
    : `Your Haul license (${r.lid}) expires on ${endDate}.`;
  return `Hi! ${statusLine}\n\nSend 100 tk via bKash or Nagad to renew for another year. Once renewed, Haul unlocks automatically within 10 minutes — no new key needed.`;
}
const PAY_METHOD = { bkash: 'bKash', nagad: 'Nagad', rocket: 'Rocket', whatsapp: 'WhatsApp', manual: 'Manual', other: 'Other' };
const PAY_KIND = { sale: ['Sale', 'green'], renewal: ['Renewal', 'blue'], refund: ['Refund', 'red'] };
const kindChip = (k) => chip(...(PAY_KIND[k] || [k, '']));

const STATUS = {
  active: ['Active', 'green'], unused: ['Not used', ''], expired: ['Year over', 'amber'], free: ['All PCs freed', 'blue'], revoked: ['Revoked', 'red'],
};
const chip = (label, tone, big = false) => `<span class="chip ${tone}${big ? ' big' : ''}">${esc(label)}</span>`;
const statusChip = (s) => chip(...(STATUS[s] || [s, '']));

const EVENT = {
  activate_ok: ['Activated', 'green'], activate_fail: ['Wrong key', 'red'], activate_in_use: ['No free PC', 'red'],
  rate_limited: ['Slowed down', 'amber'], refresh_ok: ['Check-in', ''], refresh_revoked: ['Check-in refused', 'red'],
  deactivate: ['PC freed', 'blue'], key_made: ['Made', ''], admin_revoke: ['Revoked', 'red'],
  admin_renew: ['Renewed', 'green'], activate_expired: ['Year over', 'amber'],
  admin_free_all: ['All PCs freed', 'blue'], admin_free: ['PC freed', 'blue'], admin_login: ['Admin signed in', ''],
  admin_login_fail: ['Admin sign-in failed', 'red'], admin_login_limited: ['Admin slowed down', 'amber'],
  key_request: ['Key requested', 'blue'], admin_payment: ['Payment logged', 'green'],
};
const eventChip = (e) => chip(...(EVENT[e] || [e, '']));
const EVENT_TEXT = {
  activate_ok: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> activated the key.`,
  activate_in_use: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> tried the key, but every place was taken.`,
  refresh_ok: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> checked in.`,
  refresh_revoked: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> checked in and was turned away; the app locked.`,
  deactivate: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> was deactivated from the app.`,
  key_made: () => 'Key made.',
  admin_revoke: () => 'Revoked from the admin panel.',
  admin_free_all: () => 'Every PC freed from the admin panel.',
  admin_renew: () => 'Renewed for another year.',
  admin_payment: () => 'Payment entry logged in the admin panel.',
  activate_expired: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> tried the key after its year was over.`,
  admin_free: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> freed from the admin panel.`,
  activate_fail: () => 'Wrong key.',
};

const ICON = {
  grid: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="3" width="7" height="7" rx="1.5"></rect><rect x="14" y="3" width="7" height="7" rx="1.5"></rect><rect x="3" y="14" width="7" height="7" rx="1.5"></rect><rect x="14" y="14" width="7" height="7" rx="1.5"></rect></svg>',
  key: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="8" cy="15" r="4"></circle><path d="M11 12l9-9"></path><path d="M17 6l3 3"></path></svg>',
  lookup: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"></circle><path d="M20 20l-4-4"></path></svg>',
  mail: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="5" width="18" height="14" rx="2"></rect><path d="M3 7l9 6 9-6"></path></svg>',
  shield: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"></path></svg>',
  sail: '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v14"></path><path d="M12 4l7 11h-7"></path><path d="M3 19h18l-2 2H5z"></path></svg>',
  search: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="#3D4148" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"></circle><path d="M20 20l-4-4"></path></svg>',
  back: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M15 18l-6-6 6-6"></path></svg>',
};
const BRAND = `<div class="brand"><div class="logo">${ICON.sail}</div><div><strong>Haul</strong><span>License admin</span></div></div>`;

// ---------------------------------------------------------------- sign-in
function showLogin(msg = '') {
  S.view = 'login';
  app.className = 'login';
  app.innerHTML = `
    <form class="card" id="loginForm" autocomplete="off">
      ${BRAND}
      <h1>Sign in</h1>
      <p class="lede">Paste the admin token from <code class="mono">haul-license admin-token</code>.</p>
      <label class="field">Admin token<input id="tok" type="password" autocomplete="current-password" spellcheck="false" required></label>
      <p class="form-err" id="loginErr" role="alert"${msg ? '' : ' hidden'}>${esc(msg)}</p>
      <button class="btn primary big" type="submit">Sign in</button>
    </form>`;
  app.removeAttribute('aria-busy');
  $('#tok').focus();
  $('#loginForm').onsubmit = async (e) => {
    e.preventDefault();
    const b = e.target.querySelector('button'); b.disabled = true;
    try {
      await api('login', { token: $('#tok').value });
      await start();
    } catch (ex) {
      const p = $('#loginErr'); if (p) { p.textContent = ex.message; p.hidden = false; }
      b.disabled = false;
    }
  };
}

// ---------------------------------------------------------------- shell
function shell(active, inner) {
  app.className = 'page';
  app.innerHTML = `
    <aside class="side">
      ${BRAND}
      <nav class="nav" aria-label="Admin">
        <a href="#/overview"${active === 'overview' ? ' aria-current="page"' : ''}>${ICON.grid}Overview</a>
        <a href="#/requests"${active === 'requests' ? ' aria-current="page"' : ''}>${ICON.mail}Key requests${S.newRequests ? `<span class="badge">${num(S.newRequests)}</span>` : ''}</a>
        <a href="#/keys"${active === 'keys' ? ' aria-current="page"' : ''}>${ICON.key}License keys</a>
        <a href="#/lookup"${active === 'lookup' ? ' aria-current="page"' : ''}>${ICON.lookup}Key lookup</a>
        <a href="#/security"${active === 'security' ? ' aria-current="page"' : ''}>${ICON.shield}Security &amp; audit</a>
      </nav>
      <div class="server">
        <span class="on"><span class="dot"></span>Server online</span>
        <span class="mono muted">${esc(location.host)}</span>
        <span class="muted">DB: ${esc(S.db === 'postgres' ? 'PostgreSQL' : 'SQLite')}</span>
        <span class="muted">Signing key ${esc(S.pubkey)}</span>
        <button class="btn sm" type="button" data-act="logout">Sign out</button>
      </div>
    </aside>
    <main class="main" id="main">${inner}</main>`;
  app.removeAttribute('aria-busy');
}

// ---------------------------------------------------------------- overview (revenue + expiring soon)
function expiringRadarRows(rows, nowTs) {
  if (!rows.length) {
    const empty = S.dashMode === 'expired'
      ? 'No expired 1-year licenses.'
      : `No licenses expiring in the next ${S.dashDays} days.`;
    return `<tr><td colspan="7" class="none">${esc(empty)}</td></tr>`;
  }
  return rows.map((r) => {
    const cd = expiryCountdown(r.expires_at, nowTs);
    const endDate = r.expires_at ? `${day(r.expires_at)} ${new Date(r.expires_at * 1000).getFullYear()}` : '–';
    const remPayload = encodeURIComponent(renewReminderMsg(r));
    return `<tr>
      <th scope="row"><a class="mono" href="#/license/${r.id}">${esc(r.lid)}</a><span class="sub">${esc(planName(r.plan))}</span></th>
      <td>${esc(r.order_ref || '–')}</td>
      <td>${chip(cd.label, cd.tone)}<span class="sub">${esc(endDate)}</span></td>
      <td>${r.active_devices} / ${r.max_devices}</td>
      <td>${r.app_ver ? `<code class="ver">${esc(verLabel(r.app_ver))}</code>` : '<span class="muted">–</span>'}</td>
      <td class="muted">${esc(ago(r.last_seen))}</td>
      <td class="r"><div class="actions end">
        <button class="btn xs" type="button" data-act="copy-renew-msg" data-msg="${remPayload}">Copy reminder</button>
        <button class="btn xs primary" type="button" data-act="renew" data-id="${r.id}">Renew +1y</button>
      </div></td></tr>`;
  }).join('');
}

function paymentRowsHtml(rows, showLicense = true) {
  const cols = showLicense ? 7 : 6;
  if (!rows.length) return `<tr><td colspan="${cols}" class="none">No payments logged yet. Making a paid key, approving a request, or renewing logs here automatically.</td></tr>`;
  return rows.map((p) => `<tr>
    <td class="muted">${esc(when(p.at))}</td>
    <td>${kindChip(p.kind)}</td>
    ${showLicense ? `<td>${p.key_id ? `<a class="mono" href="#/license/${p.key_id}">${esc(p.lid)}</a>` : '<span class="muted">–</span>'}</td>` : ''}
    <td>${esc(PAY_METHOD[p.method] || p.method)}</td>
    <td class="mono ${p.amount < 0 ? 'amt-neg' : 'amt-pos'}">${esc(bdtSigned(p.amount))}</td>
    <td class="muted">${esc(p.note || p.order_ref || '–')}</td>
    <td class="r"><button class="btn xs red" type="button" data-act="del-pay" data-id="${p.id}" title="Delete ledger entry">Delete</button></td>
  </tr>`).join('');
}

async function viewOverview() {
  const qs = new URLSearchParams({
    expiring_days: String(S.dashDays),
    expiring_mode: S.dashMode,
    months: String(S.dashMonths),
  });
  const d = await api('dashboard?' + qs);
  S.newRequests = d.new_requests || 0;
  S.totals = d.totals;
  const rev = d.revenue, f = d.funnel, ec = d.expiring_counts, t = d.totals;
  const convPct = f.trials_total > 0 ? `${Math.round((f.trials_converted / f.trials_total) * 100)}%` : '–';
  const maxMonth = Math.max(1, ...d.months.map((m) => Math.max(0, m.amount_bdt)));
  const totalMethodPos = d.methods.reduce((s, m) => s + Math.max(0, m.amount_bdt), 0);

  const monthBars = d.months.map((m, i) => {
    const pos = Math.max(0, m.amount_bdt);
    const h = pos > 0 ? Math.max(10, Math.round((pos / maxMonth) * 130)) : 4;
    const isNow = i === d.months.length - 1;
    const tip = `${m.month}: ${bdt(m.amount_bdt)} (${num(m.count)} entries · sales ${bdt(m.sales_bdt)}, renewals ${bdt(m.renewals_bdt)})`;
    return `<div class="mbar-col" title="${esc(tip)}">
      <span class="mbar-val">${m.amount_bdt !== 0 ? esc(num(m.amount_bdt)) : ''}</span>
      <i class="${isNow ? 'now' : ''}" data-h="${h}"></i>
      <span class="mbar-lbl">${esc(monthLabel(m.month))}</span>
    </div>`;
  }).join('');

  const methodsHtml = !d.methods.length
    ? '<p class="muted ver-empty">No payment methods recorded yet.</p>'
    : `<div class="method-list">${d.methods.map((m) => {
        const w = totalMethodPos > 0 ? Math.max(4, Math.round((Math.max(0, m.amount_bdt) / totalMethodPos) * 100)) : 0;
        return `<div class="method-row">
          <span class="method-name"><strong>${esc(PAY_METHOD[m.method] || m.method)}</strong><span class="muted">${num(m.count)} ${m.count === 1 ? 'entry' : 'entries'}</span></span>
          <span class="ver-track"><span class="ver-fill" data-w="${w}"></span></span>
          <strong class="mono method-amt">${esc(bdt(m.amount_bdt))}</strong>
        </div>`;
      }).join('')}</div>`;

  const expTabs = [
    ['expiring', 7, 'Next 7d', ec.days_7],
    ['expiring', 14, 'Next 14d', ec.days_14],
    ['expiring', 30, 'Next 30d', ec.days_30],
    ['expiring', 60, 'Next 60d', ec.days_60],
    ['expired', 30, 'Year over', ec.expired],
  ];
  const expCsvQs = S.dashMode === 'expired'
    ? new URLSearchParams({ status: 'expired' })
    : new URLSearchParams({ status: 'expiring', expiring_days: String(S.dashDays) });

  shell('overview', `
    <header class="head">
      <div><h1>Overview</h1><p class="lede">Live revenue, trial conversion, and upcoming 1-year renewals.</p></div>
      <div class="actions">
        <a class="btn" href="#/lookup">${ICON.lookup}Lookup key</a>
        <a class="btn primary" href="#/keys">${ICON.key}Make a key</a>
      </div>
    </header>
    ${d.new_requests > 0 ? `<div class="banner info-banner" role="status">
      ${ICON.mail}
      <div class="grow-txt"><strong>${num(d.new_requests)} new key ${d.new_requests === 1 ? 'request' : 'requests'} waiting</strong>
      <span>Verify payment in your bKash / Nagad app and issue the key.</span></div>
      <a class="btn sm primary" href="#/requests">Open requests</a>
    </div>` : ''}
    <section class="tiles tiles-5" aria-label="Revenue and growth">
      <div class="tile"><span>Total net revenue</span><strong>${esc(bdt(rev.total_bdt))}</strong><small class="tile-sub">${num(rev.sales_count)} sales · ${num(rev.renewals_count)} renewals${rev.refunds_count ? ` · ${num(rev.refunds_count)} refunds` : ''}</small></div>
      <div class="tile"><span>This month</span><strong>${esc(bdt(rev.this_month_bdt))}</strong><small class="tile-sub">Last 30d: ${esc(bdt(rev.last_30d_bdt))}</small></div>
      <div class="tile"><span>Active licenses</span><strong>${num(t.active)}</strong><small class="tile-sub">${num(t.keys)} made · ${num(t.free)} freed · ${num(t.unused)} unused</small></div>
      <button class="tile btn-tile${ec.days_30 > 0 ? ' warn' : ''}" type="button" data-dash-exp="expiring:30">
        <span>Expiring soon <em>30d</em></span><strong>${num(ec.days_30)}</strong><small class="tile-sub">${num(ec.days_7)} in 7d · ${num(ec.expired)} year over</small>
      </button>
      <div class="tile dark"><span>Trial conversion</span><strong>${esc(convPct)}</strong><small class="tile-sub">${num(f.trials_converted)} of ${num(f.trials_total)} trials · ${num(f.trials_running)} live</small></div>
    </section>

    <div class="row">
      <section class="card grow2">
        <div class="chart-head">
          <div><h2>Monthly revenue</h2><span class="muted">Net BDT from sales, renewals &amp; refunds</span></div>
          <div class="pills compact" role="group" aria-label="Months">
            <button type="button" data-months="6" aria-pressed="${S.dashMonths === 6}">6 months</button>
            <button type="button" data-months="12" aria-pressed="${S.dashMonths === 12}">12 months</button>
          </div>
        </div>
        <div class="mbars" id="revBars" role="img" aria-label="Monthly revenue chart">${monthBars}</div>
        <div class="sub-section">
          <h3>By payment method</h3>
          ${methodsHtml}
        </div>
      </section>
      <section class="card dark growS">
        <h2>Trial-to-paid funnel</h2>
        <ul class="limits">
          <li><span>Trials started (all time)</span><strong>${num(f.trials_total)}</strong></li>
          <li><span>Trials running now</span><strong>${num(f.trials_running)}</strong></li>
          <li><span>Converted to paid</span><strong>${num(f.trials_converted)} (${esc(convPct)})</strong></li>
          <li><span>Expired (not converted)</span><strong>${num(f.trials_expired_unconverted)}</strong></li>
          <li><span>Direct paid PCs (no trial)</span><strong>${num(f.direct_paid_devices)}</strong></li>
          <li><span>Activations (7d / 30d)</span><strong>${num(f.activations_7d)} / ${num(f.activations_30d)}</strong></li>
        </ul>
        <p class="dark-note">${rev.unlogged_paid_keys > 0
          ? `${num(rev.unlogged_paid_keys)} non-revoked ${rev.unlogged_paid_keys === 1 ? 'key has' : 'keys have'} no payment entry logged (e.g. comp keys or keys created before the ledger). Log past payments below if needed.`
          : 'Every paid key and renewal is tracked directly in the SQLite payments ledger.'}</p>
      </section>
    </div>

    <section class="card tight" id="expRadar">
      <div class="toolbar">
        <h2>Expiring soon &amp; renewals</h2>
        <div class="pills" role="group" aria-label="Expiry window">${expTabs.map(([mode, days, lbl, cnt]) => {
          const on = S.dashMode === mode && (mode === 'expired' || S.dashDays === days);
          return `<button type="button" data-dash-exp="${mode}:${days}" aria-pressed="${on}">${lbl} ${num(cnt)}</button>`;
        }).join('')}</div>
        <a class="btn sm" href="/admin/api/licenses.csv?${expCsvQs}" download>Export CSV</a>
      </div>
      <div class="scroll"><table class="t w820">
        <thead><tr><th scope="col">License</th><th scope="col">Buyer / order</th><th scope="col">Expiry</th><th scope="col">PCs</th><th scope="col">App ver</th><th scope="col">Last check-in</th><th scope="col" class="r">Actions</th></tr></thead>
        <tbody>${expiringRadarRows(d.expiring_rows, d.now)}</tbody>
      </table></div>
      <div class="foot"><span>Showing ${d.expiring_rows.length} of ${num(d.expiring_total)}</span><a class="btn sm" href="#/keys">View all licenses</a></div>
    </section>

    <div class="row top">
      <section class="card tight grow2">
        <div class="toolbar">
          <h2>Recent payments</h2>
          <span class="ver-sub muted">Sales ${esc(bdt(rev.sales_bdt))} · Renewals ${esc(bdt(rev.renewals_bdt))}${rev.refunds_bdt < 0 ? ` · Refunds ${esc(bdt(rev.refunds_bdt))}` : ''}</span>
          <a class="btn sm" href="/admin/api/payments.csv" download>Export CSV</a>
        </div>
        <div class="scroll"><table class="t w760">
          <thead><tr><th scope="col">Time</th><th scope="col">Type</th><th scope="col">License</th><th scope="col">Method</th><th scope="col">Amount</th><th scope="col">Note</th><th scope="col" class="r">Action</th></tr></thead>
          <tbody>${paymentRowsHtml(d.recent_payments, true)}</tbody>
        </table></div>
      </section>
      <form class="card growS" id="payForm" autocomplete="off">
        <h2>Log payment / refund</h2>
        <div class="fields">
          <label class="field">Type<select id="payKind"><option value="sale">Sale</option><option value="renewal">Renewal</option><option value="refund">Refund</option></select></label>
          <label class="field small">Amount (tk)<input id="payAmt" type="number" min="1" max="1000000" value="100" required></label>
        </div>
        <div class="fields">
          <label class="field">Method<select id="payMethod"><option value="whatsapp">WhatsApp</option><option value="bkash">bKash</option><option value="nagad">Nagad</option><option value="rocket">Rocket</option><option value="manual">Manual</option><option value="other">Other</option></select></label>
          <label class="field">License (optional)<input id="payLic" maxlength="20" placeholder="lic_12"></label>
        </div>
        <label class="field">Note / TrxID (optional)<input id="payNote" maxlength="200" placeholder="e.g. bKash TrxID or buyer name"></label>
        <p class="form-err" id="payErr" role="alert" hidden></p>
        <button class="btn primary big" type="submit" id="payGo">Save entry</button>
      </form>
    </div>`);

  // Apply chart bar heights and method widths via CSSOM (strict CSP forbids inline styles)
  document.querySelectorAll('#revBars i[data-h]').forEach((el) => { el.style.height = el.dataset.h + 'px'; });
  document.querySelectorAll('.method-list .ver-fill[data-w]').forEach((el) => { el.style.width = el.dataset.w + '%'; });

  $('#payForm').onsubmit = async (e) => {
    e.preventDefault();
    const err = $('#payErr'), go = $('#payGo');
    err.hidden = true; go.disabled = true;
    try {
      await api('payments', {
        kind: $('#payKind').value,
        amount: Number($('#payAmt').value) || 0,
        method: $('#payMethod').value,
        license: $('#payLic').value.trim() || null,
        note: $('#payNote').value.trim() || null,
      });
      toast('Payment logged');
      await viewOverview();
    } catch (ex) {
      err.textContent = ex.message; err.hidden = false;
      go.disabled = false;
    }
  };
}

// ---------------------------------------------------------------- plaintext key lookup
function lookupResultHtml(res) {
  if (!res) {
    return `<section class="card">
      <h2>How support lookup works</h2>
      <p class="lede">Paste any key a buyer sends you (with or without dashes, lowercase, or look-alike letters like O/0 and I/1). The server checks the key length and Luhn check symbol first, then computes <code class="mono">HMAC-SHA256</code> in memory to look up the license record — the plaintext key is never stored or written to logs.</p>
    </section>`;
  }
  if (!res.found) {
    const bannerCls = res.tone === 'red' ? ' alarm' : ' warn-banner';
    const title = {
      bad_length: 'Incomplete or wrong key length',
      bad_chars: 'Invalid character in key',
      bad_checksum: 'Typo detected (check symbol failed)',
      not_found: 'Valid format, but not found on this server',
    }[res.diagnosis] || 'Key not found';
    return `<section class="card">
      <div class="banner${bannerCls}" role="status">
        ${ICON.lookup}
        <div><strong>${esc(title)}</strong><span>${esc(res.message)}${res.hash_prefix ? ` (Hash prefix: ${esc(res.hash_prefix)}…)` : ''}</span></div>
      </div>
    </section>`;
  }
  const l = res.license;
  const bannerCls = res.tone === 'red' ? ' alarm' : res.tone === 'amber' ? ' warn-banner' : res.tone === 'blue' ? ' info-banner' : '';
  const acts = [`<a class="btn" href="#/license/${l.id}">Open full page</a>`];
  if (l.plan === '1year' && l.expires_at && l.status !== 'revoked') acts.push(`<button class="btn primary" type="button" data-act="renew" data-id="${l.id}">Renew +1 year</button>`);
  if (l.active_devices > 0) acts.push(`<button class="btn" type="button" data-act="free-all" data-id="${l.id}">Free all PCs</button>`);
  acts.push(`<button class="btn" type="button" data-act="replace" data-id="${l.id}">Replace key</button>`);
  if (l.status !== 'revoked') acts.push(`<button class="btn danger" type="button" data-act="revoke" data-id="${l.id}">Revoke</button>`);

  const devices = res.devices.length ? res.devices.map((d) => `<tr>
      <th scope="row"><code>${esc(shortDev(d.device_hash))}</code></th>
      <td>${d.app_ver ? `<code class="ver">${esc(verLabel(d.app_ver))}</code>` : '<span class="muted">–</span>'}</td>
      <td>${esc(stamp(d.activated_at))}</td><td class="muted">${esc(ago(Math.max(d.activated_at, d.last_refresh || 0)))}</td>
      <td>${d.deactivated_at ? chip('Freed', '') : chip('Active', 'green')}</td>
      <td class="r">${d.deactivated_at ? '<span class="muted">–</span>' : `<button class="btn xs" type="button" data-act="free" data-id="${l.id}" data-dev="${esc(d.device_hash)}">Free this PC</button>`}</td></tr>`).join('')
    : '<tr><td colspan="6" class="none">No PC has used this key yet.</td></tr>';

  const history = res.history.length ? res.history.map((h) => `<li><time>${esc(when(h.at))}</time>${eventChip(h.event)}<span>${(EVENT_TEXT[h.event] || (() => ''))(h)}</span></li>`).join('')
    : '<li><span class="muted">Nothing yet.</span></li>';

  return `
    <div class="banner${bannerCls}" role="status">
      ${ICON.key}
      <div class="grow-txt"><strong>${esc(l.lid)} · ${esc((STATUS[l.status] || [l.status])[0])}</strong><span>${esc(res.message)}</span></div>
      <div class="actions">${acts.join('')}</div>
    </div>
    <div class="row top">
      <section class="card growS">
        <h2>License</h2>
        <dl class="facts">
          <dt>License</dt><dd class="mono"><a href="#/license/${l.id}">${esc(l.lid)}</a></dd>
          <dt>Plan</dt><dd>${esc(planName(l.plan))}</dd>
          <dt>Ends</dt><dd>${esc(l.plan !== '1year' ? 'Never' : l.expires_at ? full(l.expires_at) : 'A year after it is activated')}</dd>
          <dt>PCs</dt><dd>${l.active_devices} / ${l.max_devices}</dd>
          <dt>App version</dt><dd class="mono">${esc(verLabel(l.app_ver))}</dd>
          <dt>Made</dt><dd>${esc(full(l.created_at))}</dd>
          <dt>Order</dt><dd>${esc(l.order_ref || '–')}</dd>
          <dt>Key hash</dt><dd class="mono">${esc(l.hash_prefix)}…</dd>
        </dl>
      </section>
      <section class="card tight grow2">
        <h2>PCs using this key</h2>
        <div class="scroll"><table class="t w560">
          <thead><tr><th scope="col">PC</th><th scope="col">App ver</th><th scope="col">Activated</th><th scope="col">Last check-in</th><th scope="col">Status</th><th scope="col" class="r">Action</th></tr></thead>
          <tbody>${devices}</tbody>
        </table></div>
      </section>
    </div>
    <section class="card"><h2>Recent history</h2><ol class="history">${history}</ol></section>`;
}

async function viewLookup() {
  shell('lookup', `
    <header class="head">
      <div><h1>Key lookup</h1><p class="lede">Diagnose a buyer's activation key immediately. Plaintext keys are hashed in memory and never stored or logged.</p></div>
    </header>
    <form class="card" id="lookupForm" autocomplete="off">
      <label class="field">Activation key<input id="lkKey" class="mono key-field" maxlength="120" spellcheck="false" placeholder="HAUL-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX" required></label>
      <div class="actions">
        <button class="btn primary big" type="submit" id="lkGo">Look up key</button>
        <button class="btn big" type="button" data-act="clear-lookup">Clear</button>
      </div>
      <p class="form-err" id="lkErr" role="alert" hidden></p>
    </form>
    <div id="lookupResult" class="stack-gap">${lookupResultHtml(S.lookup)}</div>`);
  $('#lkKey').focus();
  $('#lookupForm').onsubmit = async (e) => {
    e.preventDefault();
    const err = $('#lkErr'), go = $('#lkGo');
    err.hidden = true; go.disabled = true;
    try {
      const res = await api('lookup', { key: $('#lkKey').value });
      S.lookup = res;
      $('#lookupResult').innerHTML = lookupResultHtml(res);
    } catch (ex) {
      err.textContent = ex.message; err.hidden = false;
    } finally { go.disabled = false; }
  };
}

// ---------------------------------------------------------------- keys
const FILTERS = [
  ['all', 'All'], ['active', 'Active'], ['expiring', 'Expiring soon'],
  ['expired', 'Year over'], ['free', 'PCs freed'], ['unused', 'Not used'], ['revoked', 'Revoked'],
];
const EXPIRING_WINDOWS = [7, 14, 30, 60, 90];

function keysForm() {
  return `
    <form class="card grow1" id="makeForm" autocomplete="off">
      <h2>Make a key</h2>
      <label class="field">Buyer or order<input id="mkOrder" maxlength="200" placeholder="e.g. rahim@example.com · order 1042"></label>
      <div class="fields">
        <label class="field">Plan<select id="mkPlan"><option value="1year">1 year · 100 tk</option><option value="lifetime">Lifetime</option></select></label>
        <label class="field small">Price / key (tk)<input id="mkPrice" type="number" min="0" max="1000000" value="100"></label>
        <label class="field small">How many<input id="mkCount" type="number" min="1" max="500" value="1"></label>
      </div>
      <div class="fields">
        <label class="field">Payment method<select id="mkPay"><option value="whatsapp">WhatsApp</option><option value="bkash">bKash</option><option value="nagad">Nagad</option><option value="rocket">Rocket</option><option value="manual">Manual</option><option value="other">Other</option></select></label>
        <fieldset class="field">
          <legend>PCs per key</legend>
          <div class="seg" id="mkDevices">${[1, 2, 3, 5].map((d) => `<button type="button" data-dev="${d}" aria-pressed="${S.devices === d}">${d}</button>`).join('')}</div>
        </fieldset>
      </div>
      <p class="form-err" id="mkErr" role="alert" hidden></p>
      <button class="btn primary big" type="submit" id="mkGo">Make key</button>
    </form>`;
}

function madeCard() {
  const m = S.made;
  if (!m) {
    return `<section class="card dark grow1" aria-live="polite" id="madeCard"><div class="empty">
      <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="#B4B9C2" stroke-width="1.6" stroke-linecap="round" aria-hidden="true"><circle cx="8" cy="15" r="4"></circle><path d="M11 12l9-9"></path><path d="M17 6l3 3"></path></svg>
      <strong>The new key shows here</strong><span>Fill in the buyer and press Make. You'll see the key once, to send it.</span></div></section>`;
  }
  const meta = (k) => [k.lid, planName(m.plan), pcs(m.devices), m.order].filter(Boolean).join(' · ');
  return `<section class="card dark grow1" aria-live="polite" id="madeCard">
    <div class="made-head"><h2>${m.keys.length > 1 ? `${m.keys.length} new keys` : 'New key'}</h2><span class="once">Shown once: copy now</span></div>
    <div class="keys-list">${m.keys.map((k) => `<div class="keybox"><code>${esc(k.key)}</code><span>${esc(meta(k))}</span></div>`).join('')}</div>
    <div class="actions">
      <button class="btn light" type="button" data-act="copy-keys">${m.keys.length > 1 ? 'Copy keys' : 'Copy key'}</button>
      <button class="btn ghost-dark" type="button" data-act="copy-msg">Copy message for buyer</button>
      <button class="btn ghost-dark" type="button" data-act="save-txt">Save as .txt</button>
    </div>
    <p class="dark-note">Once you leave this page the key can't be shown again. If a buyer loses it, open the license and press Replace key.</p>
  </section>`;
}

function licenseRows() {
  if (!S.rows.length) {
    const msg = S.q || S.appVer ? 'Nothing matches that filter.' : S.keysFilter === 'expiring' ? `No licenses expiring in the next ${S.expiringDays} days.` : 'No licenses here yet.';
    return `<tr><td colspan="8" class="none">${esc(msg)}</td></tr>`;
  }
  return S.rows.map((r) => {
    const acts = [];
    if (r.plan === '1year' && r.expires_at && r.status !== 'revoked') acts.push(`<button class="btn xs" type="button" data-act="renew" data-id="${r.id}">Renew</button>`);
    if (r.status === 'active') acts.push(`<button class="btn xs" type="button" data-act="free-all" data-id="${r.id}">Free PCs</button>`);
    if (r.status !== 'revoked') acts.push(`<button class="btn xs red" type="button" data-act="revoke" data-id="${r.id}">Revoke</button>`);
    else acts.push(`<button class="btn xs" type="button" data-act="replace" data-id="${r.id}">Replace key</button>`);
    const end = endsInfo(r);
    return `<tr>
      <th scope="row"><a class="mono" href="#/license/${r.id}">${esc(r.lid)}</a><span class="sub">Made ${esc(day(r.created_at))}</span></th>
      <td>${esc(r.order_ref || '–')}</td>
      <td>${esc(planName(r.plan))}${end.text ? `<span class="sub${end.soon ? ' soon' : ''}">${esc(end.text)}</span>` : ''}</td>
      <td>${r.active_devices} / ${r.max_devices}</td>
      <td>${statusChip(r.status)}</td>
      <td>${r.app_ver ? `<code class="ver">${esc(verLabel(r.app_ver))}</code>` : '<span class="muted">–</span>'}</td>
      <td class="muted">${esc(ago(r.last_seen))}</td>
      <td class="r"><div class="actions end">${acts.join('')}</div></td></tr>`;
  }).join('');
}

function licensesQuery(extra = {}) {
  const qs = new URLSearchParams({ status: S.keysFilter, q: S.q, expiring_days: String(S.expiringDays), ...extra });
  if (S.appVer) qs.set('app_ver', S.appVer);
  return qs;
}

function versionsCard() {
  const list = S.appVersions || [];
  const totalInstalls = list.reduce((sum, v) => sum + v.total, 0);
  const body = !list.length
    ? '<p class="muted ver-empty">No client check-ins yet. Versions appear here automatically as Haul starts trials, activates keys, or refreshes.</p>'
    : `<div class="ver-list">${list.map((v) => {
        const pct = totalInstalls ? Math.max(4, Math.round((v.total / totalInstalls) * 100)) : 0;
        const on = S.appVer === v.version;
        const label = verLabel(v.version);
        const detail = `${num(v.active_pcs)} active ${v.active_pcs === 1 ? 'PC' : 'PCs'} · ${num(v.trials)} ${v.trials === 1 ? 'trial' : 'trials'}`;
        return `<button class="ver-row" type="button" data-ver="${esc(v.version)}" aria-pressed="${on}">
          <span class="ver-head"><strong class="mono">${esc(label)}</strong><span class="muted">${esc(detail)}</span></span>
          <span class="ver-track"><span class="ver-fill" data-w="${pct}"></span></span>
          <span class="ver-num">${num(v.total)}</span>
        </button>`;
      }).join('')}</div>`;
  return `<section class="card tight" id="verCard">
    <div class="toolbar">
      <h2>Client app versions</h2>
      <span class="muted ver-sub">${totalInstalls ? `${num(totalInstalls)} active ${totalInstalls === 1 ? 'install' : 'installs'} · click a version to filter licenses` : 'Live from activations &amp; trials'}</span>
      ${S.appVer ? `<button class="btn sm" type="button" data-act="clear-ver">Clear version filter (${esc(verLabel(S.appVer))})</button>` : ''}
    </div>
    ${body}
  </section>`;
}

function applyVersionWidths() {
  document.querySelectorAll('#verCard .ver-fill[data-w]').forEach((el) => { el.style.width = el.dataset.w + '%'; });
}

function licensesCard(t) {
  const count = { all: t.keys, active: t.active, expiring: t.expiring, expired: t.expired, free: t.free, unused: t.unused, revoked: t.revoked };
  const qs = licensesQuery();
  const winSel = `<label class="win-sel"><span>Expiring window</span><select id="expDays" aria-label="Expiring soon window">${EXPIRING_WINDOWS.map((d) => `<option value="${d}"${S.expiringDays === d ? ' selected' : ''}>${d} days</option>`).join('')}</select></label>`;
  return `<section class="card tight" id="licCard">
    <div class="toolbar">
      <h2>All licenses</h2>
      <div class="pills" role="group" aria-label="Show">${FILTERS.map(([k, l]) => `<button type="button" data-filter="${k}" aria-pressed="${S.keysFilter === k}">${l} ${num(count[k])}</button>`).join('')}</div>
      ${winSel}
      <a class="btn sm" href="/admin/api/licenses.csv?${qs}" download>Export CSV</a>
    </div>
    ${S.appVer ? `<div class="active-bar"><span>Filtered by active PC version <code class="mono">${esc(verLabel(S.appVer))}</code></span><button class="btn xs" type="button" data-act="clear-ver">Clear</button></div>` : ''}
    <div class="scroll"><table class="t w820">
      <thead><tr><th scope="col">License</th><th scope="col">Buyer / order</th><th scope="col">Plan</th><th scope="col">PCs</th><th scope="col">Status</th><th scope="col">App ver</th><th scope="col">Last check-in</th><th scope="col" class="r">Actions</th></tr></thead>
      <tbody id="licRows">${licenseRows()}</tbody>
    </table></div>
    <div class="foot"><span id="licCount">Showing ${S.rows.length} of ${num(S.total)}</span>${S.rows.length < S.total ? '<button class="btn sm" type="button" data-act="more">Show more</button>' : ''}</div>
  </section>`;
}

async function loadOverview() {
  const o = await api('overview?' + new URLSearchParams({ expiring_days: String(S.expiringDays) }));
  S.totals = o.totals;
  S.appVersions = o.app_versions || [];
  S.newRequests = o.new_requests || 0;
  return o;
}

async function loadRows(append = false) {
  const qs = licensesQuery({ limit: '25', offset: String(append ? S.rows.length : 0) });
  const v = await api('licenses?' + qs);
  S.rows = append ? S.rows.concat(v.rows) : v.rows;
  S.total = v.total;
}

async function viewKeys() {
  await Promise.all([loadOverview(), loadRows()]);
  const t = S.totals;
  shell('keys', `
    <header class="head">
      <div><h1>License keys</h1><p class="lede">Make one key for each buyer. Haul keeps only the key's hash, so you see a key once, right after you make it.</p></div>
      <label class="search">${ICON.search}<span class="sr">Search licenses</span><input id="q" type="search" placeholder="Search buyer, order or lic_ id" value="${esc(S.q)}"></label>
    </header>
    ${tiles(t)}
    <div class="row">${keysForm()}${madeCard()}</div>
    ${versionsCard()}
    ${licensesCard(t)}`);
  applyVersionWidths();
  wireKeysControls();
  $('#makeForm').onsubmit = makeKeys;
  updateMakeLabel();
  $('#mkCount').oninput = updateMakeLabel;
  $('#mkPlan').onchange = (e) => {
    const p = $('#mkPrice');
    if (e.target.value === '1year' && p.value === '0') p.value = '100';
  };
}

function wireKeysControls() {
  let timer;
  const qEl = $('#q');
  if (qEl) {
    qEl.oninput = (e) => { clearTimeout(timer); timer = setTimeout(async () => { S.q = e.target.value; await loadRows(); refreshLicenses(); }, 250); };
  }
  const expEl = $('#expDays');
  if (expEl) {
    expEl.onchange = async (e) => {
      S.expiringDays = Number(e.target.value) || 30;
      await Promise.all([loadOverview(), loadRows()]);
      refreshLicenses();
    };
  }
}

function tiles(t) {
  const tileBtn = (filter, label, val, extra = '', sub = '') =>
    `<button class="tile btn-tile${extra}" type="button" data-filter="${filter}" aria-pressed="${S.keysFilter === filter}">
      <span>${esc(label)}${sub ? ` <em>${esc(sub)}</em>` : ''}</span><strong>${num(val)}</strong>
    </button>`;
  return `<section class="tiles" aria-label="Totals" id="tiles">
      ${tileBtn('all', 'Keys made', t.keys)}
      ${tileBtn('active', 'Activated', t.active)}
      ${tileBtn('expiring', 'Expiring soon', t.expiring, t.expiring > 0 ? ' warn' : '', `${t.expiring_days}d`)}
      ${tileBtn('expired', 'Year over', t.expired, t.expired > 0 ? ' alert' : '')}
      ${tileBtn('free', 'PCs freed', t.free)}
      ${tileBtn('unused', 'Not used', t.unused)}
      ${tileBtn('revoked', 'Revoked', t.revoked)}
      <div class="tile dark"><span>Trials running</span><strong>${num(t.trials_running)}</strong></div>
    </section>`;
}

function refreshLicenses() {
  const tl = $('#tiles');
  if (tl && S.totals) tl.outerHTML = tiles(S.totals);
  const vc = $('#verCard');
  if (vc) { vc.outerHTML = versionsCard(); applyVersionWidths(); }
  const card = $('#licCard');
  if (card && S.totals) card.outerHTML = licensesCard(S.totals);
  wireKeysControls();
}
function updateMakeLabel() {
  const n = Math.max(1, Math.min(500, Number($('#mkCount').value) || 1));
  $('#mkGo').textContent = n > 1 ? `Make ${n} keys` : 'Make key';
}

async function makeKeys(e) {
  e.preventDefault();
  const err = $('#mkErr'), go = $('#mkGo');
  err.hidden = true; go.disabled = true;
  const body = {
    order: $('#mkOrder').value,
    plan: $('#mkPlan').value,
    max_devices: S.devices,
    count: Number($('#mkCount').value) || 1,
    price: Math.max(0, Number($('#mkPrice').value) || 0),
    payment_method: $('#mkPay').value,
  };
  try {
    const v = await api('keys', body);
    S.made = { keys: v.keys, plan: body.plan, devices: body.max_devices, order: body.order.trim() };
    $('#madeCard').outerHTML = madeCard();
    await Promise.all([loadOverview(), loadRows()]);
    refreshLicenses();
    toast(v.keys.length > 1 ? `${v.keys.length} keys made` : 'Key made');
  } catch (ex) {
    err.textContent = ex.message; err.hidden = false;
  } finally { go.disabled = false; }
}

function buyerMessage() {
  const ks = S.made.keys.map((k) => k.key);
  return `Thank you for buying Haul!\n\nYour activation key${ks.length > 1 ? 's' : ''}:\n${ks.join('\n')}\n\nOpen Haul, click Activate Haul in the sidebar and paste the key. It works on ${pcs(S.made.devices)}.`;
}
async function copy(text, msg) {
  try { await navigator.clipboard.writeText(text); toast(msg); } catch { toast('Copy failed: select the key and copy it by hand', true); }
}

// ---------------------------------------------------------------- one license
async function viewLicense(id) {
  const v = await api('licenses/' + encodeURIComponent(id));
  const l = v.license;
  const head = l.status === 'active' ? `Active on ${l.active_devices} of ${pcs(l.max_devices)}` : (STATUS[l.status] || [l.status])[0];
  const tone = (STATUS[l.status] || ['', ''])[1];
  const acts = [];
  if (l.plan === '1year' && l.expires_at && l.status !== 'revoked') acts.push(`<button class="btn primary" type="button" data-act="renew" data-id="${l.id}">Renew +1 year</button>`);
  if (l.active_devices > 0) acts.push(`<button class="btn" type="button" data-act="free-all" data-id="${l.id}">Free all PCs</button>`);
  acts.push(`<button class="btn" type="button" data-act="replace" data-id="${l.id}">Replace key</button>`);
  if (l.status !== 'revoked') acts.push(`<button class="btn danger" type="button" data-act="revoke" data-id="${l.id}">Revoke</button>`);
  const devices = v.devices.length ? v.devices.map((d) => `<tr>
      <th scope="row"><code>${esc(shortDev(d.device_hash))}</code></th>
      <td>${d.app_ver ? `<code class="ver">${esc(verLabel(d.app_ver))}</code>` : '<span class="muted">–</span>'}</td>
      <td>${esc(stamp(d.activated_at))}</td><td class="muted">${esc(ago(Math.max(d.activated_at, d.last_refresh || 0)))}</td>
      <td>${d.deactivated_at ? chip('Freed', '') : chip('Active', 'green')}</td>
      <td class="r">${d.deactivated_at ? '<span class="muted">–</span>' : `<button class="btn xs" type="button" data-act="free" data-id="${l.id}" data-dev="${esc(d.device_hash)}">Free this PC</button>`}</td></tr>`).join('')
    : '<tr><td colspan="6" class="none">No PC has used this key yet.</td></tr>';
  const history = v.history.length ? v.history.map((h) => `<li><time>${esc(when(h.at))}</time>${eventChip(h.event)}<span>${(EVENT_TEXT[h.event] || (() => ''))(h)}</span></li>`).join('')
    : '<li><span class="muted">Nothing yet.</span></li>';
  shell('keys', `
    <a class="btn back" href="#/keys">${ICON.back}All licenses</a>
    <header class="head">
      <div><div class="title-row"><h1 class="mono">${esc(l.lid)}</h1>${chip(head, tone, true)}</div>
        <p class="lede">${esc([l.order_ref, planName(l.plan)].filter(Boolean).join(' · '))}</p></div>
      <div class="actions">${acts.join('')}</div>
    </header>
    <div class="row top">
      <section class="card growS">
        <h2>License</h2>
        <dl class="facts">
          <dt>Plan</dt><dd>${esc(planName(l.plan))}</dd>
          <dt>Price</dt><dd>${esc(PRICE[l.plan] || '–')}</dd>
          <dt>Ends</dt><dd>${esc(l.plan !== '1year' ? 'Never' : l.expires_at ? full(l.expires_at) : 'A year after it is activated')}</dd>
          <dt>PCs allowed</dt><dd>${l.max_devices}</dd>
          <dt>App version</dt><dd class="mono">${esc(verLabel(l.app_ver))}</dd>
          <dt>Made</dt><dd>${esc(full(l.created_at))}</dd>
          <dt>First used</dt><dd>${l.used_at ? esc(full(l.used_at)) : '–'}</dd>
          <dt>Order</dt><dd>${esc(l.order_ref || '–')}</dd>
          <dt>Key hash</dt><dd class="mono">${esc(l.hash_prefix)}…</dd>
        </dl>
        <p class="hint">The key itself isn't kept, only this hash. If the buyer lost the key, <strong>Replace key</strong> revokes this one and makes a new key to send them.</p>
      </section>
      <section class="card tight grow2">
        <h2>PCs using this key</h2>
        <div class="scroll"><table class="t w560">
          <thead><tr><th scope="col">PC</th><th scope="col">App ver</th><th scope="col">Activated</th><th scope="col">Last check-in</th><th scope="col">Status</th><th scope="col" class="r">Action</th></tr></thead>
          <tbody>${devices}</tbody>
        </table></div>
        <p class="note">A PC is shown by the hash of its Windows machine id, never the id itself. Freeing a PC lets the key be used on another one.</p>
      </section>
    </div>
    ${S.made && String(S.made.forId) === String(l.id) ? `<div class="row">${madeCard()}</div>` : ''}
    <section class="card tight">
      <h2>Payments</h2>
      <div class="scroll"><table class="t w560">
        <thead><tr><th scope="col">Time</th><th scope="col">Type</th><th scope="col">Method</th><th scope="col">Amount</th><th scope="col">Note</th><th scope="col" class="r">Action</th></tr></thead>
        <tbody>${paymentRowsHtml(v.payments || [], false)}</tbody>
      </table></div>
    </section>
    <section class="card"><h2>History</h2><ol class="history">${history}</ol></section>`);
}

// ---------------------------------------------------------------- key requests
const REQ_FILTERS = [['new', 'New'], ['done', 'Key sent'], ['rejected', 'Rejected']];
const PAY = { bkash: 'bKash', nagad: 'Nagad', rocket: 'Rocket', other: 'Other' };

function mailtoFor(m) {
  const subject = 'Your Haul activation key';
  return `mailto:${encodeURIComponent(m.email)}?subject=${encodeURIComponent(subject)}&body=${encodeURIComponent(buyerMessage())}`;
}

function requestMadeCard() {
  const m = S.made;
  if (!m || !m.email) return '';
  return `<section class="card dark" aria-live="polite" id="madeCard">
    <div class="made-head"><h2>Key for ${esc(m.email)}</h2><span class="once">Shown once: send it now</span></div>
    <div class="keys-list">${m.keys.map((k) => `<div class="keybox"><code>${esc(k.key)}</code><span>${esc([k.lid, '1 year', '1 PC', m.order].join(' · '))}</span></div>`).join('')}</div>
    <div class="actions">
      <a class="btn light" href="${esc(mailtoFor(m))}">Open email to buyer</a>
      <button class="btn ghost-dark" type="button" data-act="copy-msg">Copy message</button>
      <button class="btn ghost-dark" type="button" data-act="copy-keys">Copy key</button>
    </div>
    <p class="dark-note">“Open email to buyer” starts a new email in your mail app with the key already in it: check it and press Send. Once you leave this page the key can't be shown again; use Replace key on the license if needed.</p>
  </section>`;
}

function requestRows(rows) {
  if (!rows.length) return `<tr><td colspan="6" class="none">${S.reqFilter === 'new' ? 'No new requests. When a buyer sends the form in Haul, it shows here.' : 'Nothing here.'}</td></tr>`;
  return rows.map((r) => {
    let acts;
    if (r.status === 'new') {
      acts = `<button class="btn xs primary" type="button" data-act="req-make" data-id="${r.id}">Make key &amp; email</button>
              <button class="btn xs red" type="button" data-act="req-reject" data-id="${r.id}">Reject</button>`;
    } else if (r.status === 'done') {
      acts = r.key_id ? `<a class="btn xs" href="#/license/${r.key_id}">lic_${r.key_id}</a>` : '<span class="muted">–</span>';
    } else {
      acts = `<button class="btn xs" type="button" data-act="req-reopen" data-id="${r.id}">Reopen</button>`;
    }
    return `<tr>
      <td class="muted">${esc(when(r.at))}</td>
      <th scope="row"><span class="sel">${esc(r.email)}</span>${r.note ? `<span class="sub">${esc(r.note)}</span>` : ''}</th>
      <td>${esc(PAY[r.payment] || r.payment)}<span class="sub mono sel">${esc(r.trx_id)}</span></td>
      <td class="mono sel">${esc(r.sender || '–')}</td>
      <td><code>${esc(shortDev(r.device_hash))}</code></td>
      <td class="r"><div class="actions end">${acts}</div></td></tr>`;
  }).join('');
}

async function viewRequests() {
  const v = await api('requests?' + new URLSearchParams({ status: S.reqFilter }));
  S.newRequests = v.counts.new;
  shell('requests', `
    <header class="head"><div><h1>Key requests</h1><p class="lede">Buyers who paid and sent their email from Haul. Check the payment in your bKash / Nagad app, then make the key and email it.</p></div></header>
    ${requestMadeCard()}
    <section class="card tight">
      <div class="toolbar">
        <h2>Requests</h2>
        <div class="pills" role="group" aria-label="Show">${REQ_FILTERS.map(([k, l]) => `<button type="button" data-req="${k}" aria-pressed="${S.reqFilter === k}">${l} ${num(v.counts[k])}</button>`).join('')}</div>
      </div>
      <div class="scroll"><table class="t w820">
        <thead><tr><th scope="col">Sent</th><th scope="col">Email</th><th scope="col">Payment / Trx ID</th><th scope="col">Paid from</th><th scope="col">PC</th><th scope="col" class="r">Action</th></tr></thead>
        <tbody>${requestRows(v.rows)}</tbody>
      </table></div>
    </section>`);
}

// ---------------------------------------------------------------- security
const AUDIT = [
  ['all', 'Everything', ''], ['act', 'Activations', 'activate_ok'], ['wrong', 'Wrong keys', 'activate_fail,activate_in_use'],
  ['slow', 'Slowed down', 'rate_limited,admin_login_limited'], ['rev', 'Revoked', 'admin_revoke,refresh_revoked'],
  ['admin', 'Admin', 'admin_login,admin_login_fail,key_made,admin_free,admin_free_all,admin_renew,admin_payment'],
];

function auditRows(log) {
  if (!log.length) return '<tr><td colspan="5" class="none">Nothing logged yet.</td></tr>';
  return log.map((r) => `<tr>
    <td class="muted">${esc(when(r.at))}</td><td>${eventChip(r.event)}</td>
    <td>${r.key_id ? `<a class="mono" href="#/license/${r.key_id}">lic_${r.key_id}</a>` : '<span class="muted">–</span>'}</td>
    <td><code>${esc(shortDev(r.device_hash))}</code></td>
    <td class="muted">${r.ip_hash === 'admin' ? 'Admin panel' : r.ip_hash === 'cli' ? 'Command line' : `<code>${esc(r.ip_hash ? r.ip_hash.slice(0, 6) + '…' : '–')}</code>`}</td></tr>`).join('');
}

async function viewSecurity() {
  const ev = (AUDIT.find((a) => a[0] === S.auditFilter) || AUDIT[0])[2];
  const v = await api('security?' + new URLSearchParams({ events: ev, limit: 50 }));
  const alarm = v.fails_last_hour >= v.alarm_at;
  const max = Math.max(1, ...v.fails_by_hour);
  const peak = Math.max(...v.fails_by_hour);
  const startHour = new Date((Math.floor(v.now / 3600) - 23) * 3600 * 1000);
  shell('security', `
    <header class="head"><div><h1>Security &amp; audit</h1><p class="lede">Who is trying keys, who got blocked, and everything the server did. IPs are kept only as a hash that changes daily.</p></div></header>
    <div class="banner${alarm ? ' alarm' : ''}" role="status">
      ${ICON.shield}
      <div><strong>${alarm ? 'Possible key guessing' : 'No guessing attack'}</strong>
      <span>${num(v.fails_last_hour)} wrong ${v.fails_last_hour === 1 ? 'key' : 'keys'} in the last hour. The alarm goes off at ${num(v.alarm_at)} an hour.</span></div>
    </div>
    <section class="tiles" aria-label="Today">
      <div class="tile"><span>Activations today</span><strong>${num(v.today.activations)}</strong></div>
      <div class="tile"><span>Wrong keys today</span><strong>${num(v.today.wrong_keys)}</strong></div>
      <div class="tile"><span>Slowed down (too many tries)</span><strong>${num(v.today.rate_limited)}</strong></div>
      <div class="tile"><span>PCs blocked for a day</span><strong>${num(v.today.blocked_devices)}</strong></div>
    </section>
    <div class="row">
      <section class="card grow2">
        <div class="chart-head"><h2>Wrong keys, last 24 hours</h2><span>per hour · peak ${num(peak)}</span></div>
        <div class="bars" id="bars" role="img" aria-label="Wrong keys per hour over the last 24 hours, peak ${peak}">${v.fails_by_hour.map((n, i) => `<i class="${i === 23 ? 'now' : n >= 5 ? 'hot' : ''}" data-h="${Math.max(4, Math.round((n / max) * 150))}" title="${n}"></i>`).join('')}</div>
        <div class="axis"><span>${pad(startHour.getHours())}:00</span><span>−18 h</span><span>−12 h</span><span>−6 h</span><span>Now</span></div>
      </section>
      <section class="card dark growS">
        <h2>Limits</h2>
        <ul class="limits">
          <li><span>Activate a key</span><strong>5 a minute per IP</strong></li>
          <li><span>Wrong keys from one PC</span><strong>20 a day</strong></li>
          <li><span>Start a trial</span><strong>10 a minute per IP</strong></li>
          <li><span>License check-in</span><strong>30 a minute per IP</strong></li>
          <li><span>Free a PC</span><strong>5 a minute per IP</strong></li>
          <li><span>Admin sign-in</span><strong>5 a minute per IP</strong></li>
        </ul>
        <p class="dark-note">Keys have 145 random bits. At these limits, guessing one would take longer than the age of the universe.</p>
      </section>
    </div>
    <section class="card tight">
      <div class="toolbar">
        <h2>Audit log</h2>
        <div class="pills" role="group" aria-label="Show">${AUDIT.map(([k, l]) => `<button type="button" data-audit="${k}" aria-pressed="${S.auditFilter === k}">${l}</button>`).join('')}</div>
        <a class="btn sm" href="/admin/api/audit.csv?${new URLSearchParams({ events: ev })}" download>Export CSV</a>
      </div>
      <div class="scroll"><table class="t w760">
        <thead><tr><th scope="col">Time</th><th scope="col">Event</th><th scope="col">License</th><th scope="col">PC</th><th scope="col">From (IP hashed)</th></tr></thead>
        <tbody>${auditRows(v.log)}</tbody>
      </table></div>
      <div class="foot"><span>Latest ${v.log.length} entries</span></div>
    </section>`);
  // heights through the CSSOM: the CSP allows no inline style attributes
  document.querySelectorAll('#bars i').forEach((b) => { b.style.height = b.dataset.h + 'px'; });
}

// ---------------------------------------------------------------- actions
const CONFIRM = {
  revoke: 'Revoke this license? Every PC using it locks at its next check-in, and the key never works again.',
  'free-all': 'Free every PC on this license? The key can then be activated again, on any PC.',
  free: 'Free this PC? It locks at its next check-in, and the key can be used on another PC.',
  renew: 'Renew this license for another year (100 tk)? The year is added from its end date, or from today if it already ran out. The buyer’s app unlocks on its own within 10 minutes.',
  replace: 'Replace this key? The old key is revoked, and you get a new one with the same plan and PCs to send the buyer.',
};

app.addEventListener('click', async (e) => {
  const dev = e.target.closest('[data-dev]');
  if (dev && dev.closest('#mkDevices')) {
    S.devices = Number(dev.dataset.dev);
    document.querySelectorAll('#mkDevices button').forEach((b) => b.setAttribute('aria-pressed', String(b === dev)));
    return;
  }
  const f = e.target.closest('[data-filter]');
  if (f) { S.keysFilter = f.dataset.filter; await loadRows(); refreshLicenses(); return; }
  const dashExp = e.target.closest('[data-dash-exp]');
  if (dashExp) {
    const [mode, days] = dashExp.dataset.dashExp.split(':');
    S.dashMode = mode;
    S.dashDays = Number(days) || 30;
    await viewOverview();
    const radar = $('#expRadar');
    if (dashExp.classList.contains('tile') && radar) radar.scrollIntoView({ behavior: 'smooth', block: 'start' });
    return;
  }
  const monthsBtn = e.target.closest('[data-months]');
  if (monthsBtn) { S.dashMonths = Number(monthsBtn.dataset.months) || 6; await viewOverview(); return; }
  const verBtn = e.target.closest('[data-ver]');
  if (verBtn) {
    const next = verBtn.dataset.ver;
    S.appVer = S.appVer === next ? '' : next;
    if (S.appVer && !['all', 'active', 'expiring'].includes(S.keysFilter)) S.keysFilter = 'active';
    await loadRows();
    refreshLicenses();
    return;
  }
  const rq = e.target.closest('[data-req]');
  if (rq) { S.reqFilter = rq.dataset.req; S.made = null; await viewRequests(); return; }
  const a = e.target.closest('[data-audit]');
  if (a) { S.auditFilter = a.dataset.audit; await viewSecurity(); return; }
  const el = e.target.closest('[data-act]');
  if (!el) return;
  const act = el.dataset.act, id = el.dataset.id;
  try {
    if (act === 'logout') { await api('logout', {}); S.made = null; S.lookup = null; showLogin(); return; }
    if (act === 'clear-ver') { S.appVer = ''; await loadRows(); refreshLicenses(); return; }
    if (act === 'clear-lookup') { S.lookup = null; const inp = $('#lkKey'); if (inp) { inp.value = ''; inp.focus(); } const box = $('#lookupResult'); if (box) box.innerHTML = lookupResultHtml(null); return; }
    if (act === 'copy-renew-msg') return copy(decodeURIComponent(el.dataset.msg || ''), 'Renewal reminder copied');
    if (act === 'del-pay') {
      if (!confirm('Delete this payment entry from the ledger?')) return;
      el.disabled = true;
      await api(`payments/${encodeURIComponent(id)}/delete`, {});
      toast('Payment entry deleted');
      await route();
      return;
    }
    if (act === 'more') { await loadRows(true); refreshLicenses(); return; }
    if (act === 'copy-keys') return copy(S.made.keys.map((k) => k.key).join('\n'), S.made.keys.length > 1 ? 'Keys copied' : 'Key copied');
    if (act === 'copy-msg') return copy(buyerMessage(), 'Message copied');
    if (act === 'save-txt') {
      const url = URL.createObjectURL(new Blob([buyerMessage() + '\n'], { type: 'text/plain' }));
      const link = document.createElement('a'); link.href = url; link.download = 'haul-keys.txt'; link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000); return;
    }
    if (act === 'req-make' || act === 'req-reject' || act === 'req-reopen') {
      const ask = { 'req-make': 'Make a 1-year key for this buyer? Do this only after you found the payment in your bKash / Nagad app.',
        'req-reject': 'Reject this request? Do this when the payment wasn’t found. You can reopen it later.' }[act];
      if (ask && !confirm(ask)) return;
      el.disabled = true;
      const v = await api(`requests/${encodeURIComponent(id)}/${act.slice(4)}`, {});
      if (act === 'req-make') {
        S.made = { keys: v.keys, plan: '1year', devices: 1, order: v.order, email: v.email };
        toast('Key made: email it now');
      } else toast(act === 'req-reject' ? 'Rejected' : 'Back in New');
      await viewRequests();
      window.scrollTo(0, 0);
      return;
    }
    if (CONFIRM[act]) {
      if (!confirm(CONFIRM[act])) return;
      el.disabled = true;
      const v = await api(`licenses/${encodeURIComponent(id)}/${act}`, act === 'free' ? { device: el.dataset.dev } : {});
      if (act === 'replace') {
        S.made = { keys: v.keys, plan: v.plan, devices: v.max_devices, order: v.order || '', forId: v.keys[0].id };
        location.hash = `#/license/${v.keys[0].id}`;
        toast('New key made: copy it now');
        return;
      }
      toast(act === 'renew' ? `Renewed until ${day(v.expires_at)} ${new Date(v.expires_at * 1000).getFullYear()}` : act === 'revoke' ? 'Revoked' : act === 'free' ? 'PC freed' : 'PCs freed');
      if (S.view === 'lookup' && S.lookup && S.lookup.found && String(S.lookup.license.id) === String(id)) {
        const fresh = await api('licenses/' + encodeURIComponent(id));
        const l = fresh.license;
        const msgMap = {
          revoked: ['red', 'Revoked — this key is permanently turned off and cannot activate or refresh.'],
          expired: ['amber', "Year over — activating returns 'expired'. Renew +1 year to unlock."],
          free: ['blue', 'All PCs freed — ready to activate on any PC.'],
          unused: ['green', 'Unused — ready for first activation.'],
        };
        const [tone, message] = msgMap[l.status] || (l.active_devices >= l.max_devices
          ? ['amber', "All PC slots are in use — another PC will see 'already used' until one PC is freed."]
          : ['green', 'Active with free PC slot(s) remaining — ready to activate on another PC.']);
        S.lookup = { ok: true, found: true, tone, message, license: l, devices: fresh.devices, history: fresh.history, payments: fresh.payments };
        const box = $('#lookupResult');
        if (box) box.innerHTML = lookupResultHtml(S.lookup);
        return;
      }
      await route();
    }
  } catch (ex) { if (ex.message !== 'signed out') toast(ex.message, true); el.disabled = false; }
});

// ---------------------------------------------------------------- routing
async function route() {
  const h = location.hash || '#/overview';
  const m = /^#\/license\/(\d+)$/.exec(h);
  const keepMade = m && S.made && String(S.made.forId) === m[1];
  if (!keepMade && !(h === '#/keys' && S.view === 'keys')) S.made = null; // a key is shown once, then gone
  if (h !== '#/lookup') S.lookup = null;
  try {
    if (m) { S.view = 'license'; await viewLicense(m[1]); }
    else if (h === '#/keys') { S.view = 'keys'; await viewKeys(); }
    else if (h === '#/lookup') { S.view = 'lookup'; await viewLookup(); }
    else if (h === '#/requests') { S.view = 'requests'; await viewRequests(); }
    else if (h === '#/security') { S.view = 'security'; await viewSecurity(); }
    else { S.view = 'overview'; await viewOverview(); }
    window.scrollTo(0, 0);
  } catch (ex) { if (ex.message !== 'signed out') toast(ex.message, true); }
}

async function start() {
  try { const me = await api('me'); S.pubkey = me.pubkey; S.db = me.db || 'sqlite'; } catch { return; }
  await route();
}
window.addEventListener('hashchange', () => { if (S.view !== 'login') route(); });
start();
