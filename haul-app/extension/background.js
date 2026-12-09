// Haul browser bridge. Talks only to the Haul app on this computer, and only with the pairing code.
const API = 'http://127.0.0.1:47321';

async function settings() {
  const s = await chrome.storage.local.get({ token: '', catchDownloads: true, minSizeMB: 0, offSites: [] });
  return s;
}

async function call(path, body, token, timeoutMs = 4000) {
  const ctrl = new AbortController();
  const t = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const r = await fetch(API + path, {
      method: body ? 'POST' : 'GET',
      headers: { 'content-type': 'application/json', 'x-haul-token': token },
      body: body ? JSON.stringify(body) : undefined,
      signal: ctrl.signal,
    });
    const j = await r.json().catch(() => ({}));
    return { ok: r.ok && j.ok, status: r.status, ...j };
  } catch (e) {
    return { ok: false, status: 0, error: 'Haul is not running' };
  } finally {
    clearTimeout(t);
  }
}

async function cookieHeader(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

async function sendToHaul(info) {
  const { token } = await settings();
  if (!token) {
    await chrome.action.setBadgeText({ text: '!' });
    await chrome.action.setBadgeBackgroundColor({ color: '#B3330A' });
    return { ok: false, error: 'Not paired yet: open the Haul extension and paste the pairing code' };
  }
  const body = {
    url: info.url,
    filename: info.filename || null,
    referrer: info.referrer || null,
    cookies: info.url.startsWith('http') ? (await cookieHeader(info.url)) || null : null,
    user_agent: navigator.userAgent,
    page_title: info.pageTitle || null,
    kind: info.kind || null,
    size: info.size || null,
    format_id: info.format_id || null,
    quality: info.quality || null,
  };
  const r = await call('/v1/add', body, token);
  await chrome.action.setBadgeText({ text: r.ok ? '' : '!' });
  if (!r.ok) await chrome.action.setBadgeBackgroundColor({ color: '#B3330A' });
  return r;
}

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({ id: 'haul-link', title: 'Download link with Haul', contexts: ['link'] });
    chrome.contextMenus.create({ id: 'haul-media', title: 'Download this with Haul', contexts: ['video', 'audio', 'image'] });
    chrome.contextMenus.create({ id: 'haul-page', title: 'Grab the video on this page with Haul', contexts: ['page'] });
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const referrer = tab?.url || info.pageUrl;
  if (info.menuItemId === 'haul-link') await sendToHaul({ url: info.linkUrl, referrer, pageTitle: tab?.title });
  if (info.menuItemId === 'haul-media') {
    const u = info.srcUrl || '';
    // blob: video can't be fetched from outside the page: let Haul read the page instead
    if (u.startsWith('blob:') || u.startsWith('data:')) await sendToHaul({ url: info.pageUrl, referrer, kind: 'video', pageTitle: tab?.title });
    else await sendToHaul({ url: u, referrer, pageTitle: tab?.title });
  }
  if (info.menuItemId === 'haul-page') await sendToHaul({ url: info.pageUrl, referrer, kind: 'video', pageTitle: tab?.title });
});

// Catch downloads the browser starts and hand them to Haul instead (only when Haul answers).
chrome.downloads.onCreated.addListener(async (item) => {
  const s = await settings();
  if (!s.catchDownloads || !s.token) return;
  if (item.byExtensionId) return;
  if (!/^https?:/i.test(item.finalUrl || item.url)) return;
  if (item.state !== 'in_progress') return;
  if (s.minSizeMB > 0 && item.totalBytes > 0 && item.totalBytes < s.minSizeMB * 1e6) return;
  // sites the user switched off in the popup keep using the browser's own downloads
  const siteOf = (u) => { try { return new URL(u).hostname.replace(/^www\./, ''); } catch { return ''; } };
  if (s.offSites.includes(siteOf(item.referrer)) || s.offSites.includes(siteOf(item.finalUrl || item.url))) return;
  const alive = await call('/v1/ping', null, s.token, 800);
  if (!alive.ok) return; // Haul isn't running: let the browser download it
  try {
    await chrome.downloads.cancel(item.id);
    await chrome.downloads.erase({ id: item.id });
  } catch {}
  const name = (item.filename || '').split(/[\\/]/).pop();
  await sendToHaul({ url: item.finalUrl || item.url, referrer: item.referrer, filename: name || null, size: item.totalBytes > 0 ? item.totalBytes : null });
});

chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
  (async () => {
    if (msg.type === 'pair') {
      const r = await call('/v1/ping', null, msg.token.trim());
      if (r.ok) {
        await chrome.storage.local.set({ token: msg.token.trim() });
        await chrome.action.setBadgeText({ text: '' });
      }
      reply(r);
    } else if (msg.type === 'status') {
      const s = await settings();
      reply({ ...(s.token ? await call('/v1/ping', null, s.token, 1500) : { ok: false, error: 'Not paired' }), catchDownloads: s.catchDownloads, paired: !!s.token });
    } else if (msg.type === 'formats') {
      // from the button on videos: reading a page with yt-dlp can take a while
      const { token } = await settings();
      if (!token) return reply({ ok: false, status: 401 });
      reply(await call('/v1/formats', { url: msg.url }, token, 100000));
    } else if (msg.type === 'getYtdlp') {
      const { token } = await settings();
      reply(await call('/v1/control', { action: 'get-yt-dlp' }, token));
    } else if (msg.type === 'send') {
      reply(await sendToHaul(msg.info));
    } else if (msg.type === 'catch') {
      await chrome.storage.local.set({ catchDownloads: !!msg.value });
      reply({ ok: true });
    } else if (msg.type === 'unpair') {
      await chrome.storage.local.set({ token: '' });
      reply({ ok: true });
    }
  })();
  return true;
});
