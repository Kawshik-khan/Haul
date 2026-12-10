'use strict';
// Haul license admin. Plain JS, no build step. Every server value goes through esc()
// before it reaches innerHTML; handlers are wired by data-act, never inline (the CSP forbids it).

const $ = (s, el = document) => el.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const app = $('#app');
const S = { pubkey: '', view: '', keysFilter: 'all', q: '', rows: [], total: 0, made: null, devices: 1, auditFilter: 'all', reqFilter: 'new', newRequests: 0 };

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
/** "Ends 10 Dec 2027", "Ended …", "Starts at activation" for a 1-year license; '' for lifetime. */
function endsTxt(r) {
  if (r.plan !== '1year') return '';
  if (!r.expires_at) return 'Starts at activation';
  const d = `${day(r.expires_at)} ${new Date(r.expires_at * 1000).getFullYear()}`;
  return r.expires_at * 1000 <= Date.now() ? `Ended ${d}` : `Ends ${d}`;
}
const pcs = (n) => `${n} ${n === 1 ? 'PC' : 'PCs'}`;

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
  key_request: ['Key requested', 'blue'],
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
  activate_expired: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> tried the key after its year was over.`,
  admin_free: (r) => `PC <code class="mono">${esc(shortDev(r.device_hash))}</code> freed from the admin panel.`,
  activate_fail: () => 'Wrong key.',
};

const ICON = {
  key: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="8" cy="15" r="4"></circle><path d="M11 12l9-9"></path><path d="M17 6l3 3"></path></svg>',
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
        <a href="#/requests"${active === 'requests' ? ' aria-current="page"' : ''}>${ICON.mail}Key requests${S.newRequests ? `<span class="badge">${num(S.newRequests)}</span>` : ''}</a>
        <a href="#/keys"${active === 'keys' ? ' aria-current="page"' : ''}>${ICON.key}License keys</a>
        <a href="#/security"${active === 'security' ? ' aria-current="page"' : ''}>${ICON.shield}Security &amp; audit</a>
      </nav>
      <div class="server">
        <span class="on"><span class="dot"></span>Server online</span>
        <span class="mono muted">${esc(location.host)}</span>
        <span class="muted">Signing key ${esc(S.pubkey)}</span>
        <button class="btn sm" type="button" data-act="logout">Sign out</button>
      </div>
    </aside>
    <main class="main" id="main">${inner}</main>`;
  app.removeAttribute('aria-busy');
}

// ---------------------------------------------------------------- keys
const FILTERS = [['all', 'All'], ['active', 'Active'], ['unused', 'Not used'], ['expired', 'Year over'], ['revoked', 'Revoked']];

function keysForm() {
  return `
    <form class="card grow1" id="makeForm" autocomplete="off">
      <h2>Make a key</h2>
      <label class="field">Buyer or order<input id="mkOrder" maxlength="200" placeholder="e.g. rahim@example.com · order 1042"></label>
      <div class="fields">
        <label class="field">Plan<select id="mkPlan"><option value="1year">1 year · 100 tk</option><option value="lifetime">Lifetime</option></select></label>
        <label class="field small">How many keys<input id="mkCount" type="number" min="1" max="500" value="1"></label>
      </div>
      <fieldset>
        <legend>PCs per key</legend>
        <div class="seg" id="mkDevices">${[1, 2, 3, 5].map((d) => `<button type="button" data-dev="${d}" aria-pressed="${S.devices === d}">${d}</button>`).join('')}</div>
      </fieldset>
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
  if (!S.rows.length) return `<tr><td colspan="7" class="none">${S.q ? 'Nothing matches that search.' : 'No licenses here yet.'}</td></tr>`;
  return S.rows.map((r) => {
    const acts = [];
    if (r.plan === '1year' && r.expires_at && r.status !== 'revoked') acts.push(`<button class="btn xs" type="button" data-act="renew" data-id="${r.id}">Renew</button>`);
    if (r.status === 'active') acts.push(`<button class="btn xs" type="button" data-act="free-all" data-id="${r.id}">Free PCs</button>`);
    if (r.status !== 'revoked') acts.push(`<button class="btn xs red" type="button" data-act="revoke" data-id="${r.id}">Revoke</button>`);
    else acts.push(`<button class="btn xs" type="button" data-act="replace" data-id="${r.id}">Replace key</button>`);
    return `<tr>
      <th scope="row"><a class="mono" href="#/license/${r.id}">${esc(r.lid)}</a><span class="sub">Made ${esc(day(r.created_at))}</span></th>
      <td>${esc(r.order_ref || '–')}</td><td>${esc(planName(r.plan))}<span class="sub">${esc(endsTxt(r))}</span></td><td>${r.active_devices} / ${r.max_devices}</td>
      <td>${statusChip(r.status)}</td><td class="muted">${esc(ago(r.last_seen))}</td>
      <td class="r"><div class="actions end">${acts.join('')}</div></td></tr>`;
  }).join('');
}

function licensesCard(t) {
  const count = { all: t.keys, active: t.active, unused: t.unused, expired: t.expired, revoked: t.revoked };
  const qs = new URLSearchParams({ status: S.keysFilter, q: S.q });
  return `<section class="card tight" id="licCard">
    <div class="toolbar">
      <h2>All licenses</h2>
      <div class="pills" role="group" aria-label="Show">${FILTERS.map(([k, l]) => `<button type="button" data-filter="${k}" aria-pressed="${S.keysFilter === k}">${l} ${num(count[k])}</button>`).join('')}</div>
      <a class="btn sm" href="/admin/api/licenses.csv?${qs}" download>Export CSV</a>
    </div>
    <div class="scroll"><table class="t w820">
      <thead><tr><th scope="col">License</th><th scope="col">Buyer / order</th><th scope="col">Plan</th><th scope="col">PCs</th><th scope="col">Status</th><th scope="col">Last check-in</th><th scope="col" class="r">Actions</th></tr></thead>
      <tbody id="licRows">${licenseRows()}</tbody>
    </table></div>
    <div class="foot"><span id="licCount">Showing ${S.rows.length} of ${num(S.total)}</span>${S.rows.length < S.total ? '<button class="btn sm" type="button" data-act="more">Show more</button>' : ''}</div>
  </section>`;
}

async function loadRows(append = false) {
  const qs = new URLSearchParams({ status: S.keysFilter, q: S.q, limit: 25, offset: append ? S.rows.length : 0 });
  const v = await api('licenses?' + qs);
  S.rows = append ? S.rows.concat(v.rows) : v.rows;
  S.total = v.total;
}

async function viewKeys() {
  const [o] = await Promise.all([api('overview'), loadRows()]);
  const t = o.totals;
  S.newRequests = o.new_requests || 0;
  shell('keys', `
    <header class="head">
      <div><h1>License keys</h1><p class="lede">Make one key for each buyer. Haul keeps only the key's hash, so you see a key once, right after you make it.</p></div>
      <label class="search">${ICON.search}<span class="sr">Search licenses</span><input id="q" type="search" placeholder="Search buyer, order or lic_ id" value="${esc(S.q)}"></label>
    </header>
    ${tiles(t)}
    <div class="row">${keysForm()}${madeCard()}</div>
    ${licensesCard(t)}`);
  S.totals = t;
  let timer;
  $('#q').oninput = (e) => { clearTimeout(timer); timer = setTimeout(async () => { S.q = e.target.value; await loadRows(); refreshLicenses(); }, 250); };
  $('#makeForm').onsubmit = makeKeys;
  updateMakeLabel();
  $('#mkCount').oninput = updateMakeLabel;
}

function tiles(t) {
  return `<section class="tiles" aria-label="Totals" id="tiles">
      <div class="tile"><span>Keys made</span><strong>${num(t.keys)}</strong></div>
      <div class="tile"><span>Activated</span><strong>${num(t.active)}</strong></div>
      <div class="tile"><span>Not used yet</span><strong>${num(t.unused)}</strong></div>
      <div class="tile"><span>Revoked</span><strong>${num(t.revoked)}</strong></div>
      <div class="tile dark"><span>Trials running</span><strong>${num(t.trials_running)}</strong></div>
    </section>`;
}

function refreshLicenses() {
  const tl = $('#tiles');
  if (tl && S.totals) tl.outerHTML = tiles(S.totals);
  const card = $('#licCard');
  if (card) card.outerHTML = licensesCard(S.totals);
}
function updateMakeLabel() {
  const n = Math.max(1, Math.min(500, Number($('#mkCount').value) || 1));
  $('#mkGo').textContent = n > 1 ? `Make ${n} keys` : 'Make key';
}

async function makeKeys(e) {
  e.preventDefault();
  const err = $('#mkErr'), go = $('#mkGo');
  err.hidden = true; go.disabled = true;
  const body = { order: $('#mkOrder').value, plan: $('#mkPlan').value, max_devices: S.devices, count: Number($('#mkCount').value) || 1 };
  try {
    const v = await api('keys', body);
    S.made = { keys: v.keys, plan: body.plan, devices: body.max_devices, order: body.order.trim() };
    $('#madeCard').outerHTML = madeCard();
    const o = await api('overview'); S.totals = o.totals; await loadRows(); refreshLicenses();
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
      <td>${esc(stamp(d.activated_at))}</td><td class="muted">${esc(ago(Math.max(d.activated_at, d.last_refresh || 0)))}</td>
      <td>${d.deactivated_at ? chip('Freed', '') : chip('Active', 'green')}</td>
      <td class="r">${d.deactivated_at ? '<span class="muted">–</span>' : `<button class="btn xs" type="button" data-act="free" data-id="${l.id}" data-dev="${esc(d.device_hash)}">Free this PC</button>`}</td></tr>`).join('')
    : '<tr><td colspan="5" class="none">No PC has used this key yet.</td></tr>';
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
          <thead><tr><th scope="col">PC</th><th scope="col">Activated</th><th scope="col">Last check-in</th><th scope="col">Status</th><th scope="col" class="r">Action</th></tr></thead>
          <tbody>${devices}</tbody>
        </table></div>
        <p class="note">A PC is shown by the hash of its Windows machine id, never the id itself. Freeing a PC lets the key be used on another one.</p>
      </section>
    </div>
    ${S.made && String(S.made.forId) === String(l.id) ? `<div class="row">${madeCard()}</div>` : ''}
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
  ['admin', 'Admin', 'admin_login,admin_login_fail,key_made,admin_free,admin_free_all,admin_renew'],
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
  const rq = e.target.closest('[data-req]');
  if (rq) { S.reqFilter = rq.dataset.req; S.made = null; await viewRequests(); return; }
  const a = e.target.closest('[data-audit]');
  if (a) { S.auditFilter = a.dataset.audit; await viewSecurity(); return; }
  const el = e.target.closest('[data-act]');
  if (!el) return;
  const act = el.dataset.act, id = el.dataset.id;
  try {
    if (act === 'logout') { await api('logout', {}); S.made = null; showLogin(); return; }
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
      await route();
    }
  } catch (ex) { if (ex.message !== 'signed out') toast(ex.message, true); el.disabled = false; }
});

// ---------------------------------------------------------------- routing
async function route() {
  const h = location.hash || '#/keys';
  const m = /^#\/license\/(\d+)$/.exec(h);
  const keepMade = m && S.made && String(S.made.forId) === m[1];
  if (!keepMade && !(h === '#/keys' && S.view === 'keys')) S.made = null; // a key is shown once, then gone
  try {
    if (m) { S.view = 'license'; await viewLicense(m[1]); }
    else if (h === '#/requests') { S.view = 'requests'; await viewRequests(); }
    else if (h === '#/security') { S.view = 'security'; await viewSecurity(); }
    else { S.view = 'keys'; await viewKeys(); }
    window.scrollTo(0, 0);
  } catch (ex) { if (ex.message !== 'signed out') toast(ex.message, true); }
}

async function start() {
  try { const me = await api('me'); S.pubkey = me.pubkey; } catch { return; }
  await route();
}
window.addEventListener('hashchange', () => { if (S.view !== 'login') route(); });
start();
