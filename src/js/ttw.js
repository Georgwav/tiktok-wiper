// TikTok Wiper — in-page bridge.
//
// Injected by the desktop app over the Chrome DevTools Protocol, both via
// Page.addScriptToEvaluateOnNewDocument (so it runs before TikTok's own JS on
// every navigation) and via Runtime.evaluate (for the page that is already open).
//
// What it does:
//   1. Wraps window.fetch and XMLHttpRequest so every request to TikTok's own
//      servers is recorded (method, URL, headers, body, status, response preview).
//      This is how the app "learns by example": you perform an action once by
//      hand, the app looks at the request your click produced and replays it.
//   2. Exposes a tiny API on window.__TTW that the Rust side calls with
//      Runtime.evaluate. Requests are always sent FROM THE PAGE, through
//      window.fetch / XMLHttpRequest, so TikTok's own SDK signs them
//      (X-Bogus, X-Gnarly, msToken, csrf) exactly like a normal click would.
//
// Nothing here talks to any server other than the one the page itself uses.
// No passwords, no cookies leave the browser.
(() => {
  'use strict';
  // An older bridge from a previous app version is replaced.
  if (window.__TTW && window.__TTW.version >= 4) return;

  const VERSION = 4;
  const MAX_CAPTURES = 500;
  const PREVIEW_CHARS = 4000;

  // Requests we never care about (telemetry, media, static files).
  const NOISE = /(\/video\/tos\/|\/log\/|\/monitor|\/web\/report|slardar|\/collect\b|\/v1\/list\b|mssdk|mcs\.|mon\.|webcast\/|\.(png|jpe?g|webp|gif|svg|css|js|mjs|woff2?|ttf|mp4|m3u8|ts|ico)(\?|$))/i;
  const TIKTOK_HOST = /(^|\.)(tiktok\.com|tiktokv\.com|tiktokw\.us|tiktokv\.us|tiktokv\.eu)$/i;

  // Sequence numbers are time-based (microsecond-ish), so they keep growing
  // across page loads: the app remembers "everything after X" while you
  // navigate, and a full page load must not restart the count at 0.
  let counter = 0;
  const nextSeq = () => Date.now() * 1000 + (counter++ % 1000);
  const state = { captures: [], bodies: [] };

  // Full answers of TikTok's own comment-list requests (the app reads your
  // comments from them when it opens videos in this tab).
  const BODY_URL = /\/api\/comment\/list\/(\?|$)/;
  const MAX_BODIES = 40;
  function keepBody(entry, text) {
    if (!text || !BODY_URL.test(entry.url)) return;
    state.bodies.push({ seq: entry.seq, url: entry.url, text });
    if (state.bodies.length > MAX_BODIES) state.bodies.splice(0, state.bodies.length - MAX_BODIES);
  }

  // Captures also survive page loads in this tab (sessionStorage), so a click
  // that navigates right after the request is not lost.
  const STORE_KEY = '__ttw_caps';
  const PERSIST_MAX = 150;
  try {
    const old = JSON.parse(sessionStorage.getItem(STORE_KEY) || '[]');
    if (Array.isArray(old)) state.captures = old;
  } catch (_) { /* storage unavailable */ }
  let persistTimer = null;
  function persist() {
    if (persistTimer) return;
    persistTimer = setTimeout(() => {
      persistTimer = null;
      try {
        const slim = state.captures.slice(-PERSIST_MAX).map((c) => Object.assign({}, c, {
          response_preview: c.response_preview ? c.response_preview.slice(0, 1500) : c.response_preview,
        }));
        sessionStorage.setItem(STORE_KEY, JSON.stringify(slim));
      } catch (_) { /* full or unavailable */ }
    }, 250);
  }

  const nativeFetch = window.fetch;
  const XHR = XMLHttpRequest.prototype;
  const nativeOpen = XHR.open;
  const nativeSend = XHR.send;
  const nativeSetHeader = XHR.setRequestHeader;

  function absUrl(u) {
    try { return new URL(String(u), location.href).href; } catch (_) { return String(u); }
  }

  function interesting(url) {
    try {
      const u = new URL(url, location.href);
      if (!TIKTOK_HOST.test(u.hostname)) return false;
      return !NOISE.test(u.pathname + u.search);
    } catch (_) { return false; }
  }

  function bodyToString(b) {
    if (b == null) return null;
    if (typeof b === 'string') return b;
    try {
      if (b instanceof URLSearchParams) return b.toString();
      if (typeof FormData !== 'undefined' && b instanceof FormData) {
        const p = new URLSearchParams();
        for (const [k, v] of b.entries()) if (typeof v === 'string') p.append(k, v);
        return p.toString();
      }
      if (b instanceof ArrayBuffer || ArrayBuffer.isView(b)) return new TextDecoder().decode(b);
      if (typeof Blob !== 'undefined' && b instanceof Blob) return '[blob body]';
    } catch (_) { /* fall through */ }
    return '[unsupported body]';
  }

  function headersToObject(h) {
    const out = {};
    if (!h) return out;
    try {
      if (typeof Headers !== 'undefined' && h instanceof Headers) {
        h.forEach((v, k) => { out[k.toLowerCase()] = v; });
      } else if (Array.isArray(h)) {
        for (const [k, v] of h) out[String(k).toLowerCase()] = String(v);
      } else if (typeof h === 'object') {
        for (const k of Object.keys(h)) out[k.toLowerCase()] = String(h[k]);
      }
    } catch (_) { /* ignore */ }
    return out;
  }

  function push(entry) {
    entry.seq = nextSeq();
    entry.ts = Date.now();
    entry.page_url = location.href;
    state.captures.push(entry);
    if (state.captures.length > MAX_CAPTURES) state.captures.splice(0, state.captures.length - MAX_CAPTURES);
    persist();
    return entry;
  }

  // ---- fetch hook -------------------------------------------------------
  window.fetch = function (input, init) {
    let url, method, headers, body, bodyPromise = null;
    try {
      const isReq = typeof Request !== 'undefined' && input instanceof Request;
      url = absUrl(isReq ? input.url : input);
      method = ((init && init.method) || (isReq ? input.method : 'GET') || 'GET').toUpperCase();
      headers = Object.assign({}, isReq ? headersToObject(input.headers) : {}, headersToObject(init && init.headers));
      body = bodyToString(init && init.body);
      if (body == null && isReq && method !== 'GET' && method !== 'HEAD') {
        bodyPromise = input.clone().text().catch(() => null);
      }
    } catch (_) { url = null; }

    const p = nativeFetch.apply(this, arguments);
    if (!url || !interesting(url)) return p;

    const entry = push({ transport: 'fetch', method, url, headers, body, status: null, response_preview: null });
    if (bodyPromise) bodyPromise.then((t) => { entry.body = t; });
    p.then((res) => {
      entry.status = res.status;
      res.clone().text().then((t) => { entry.response_preview = t.slice(0, PREVIEW_CHARS); keepBody(entry, t); persist(); }).catch(() => {});
    }).catch((e) => { entry.status = 0; entry.response_preview = 'network error: ' + e; });
    return p;
  };

  // ---- XMLHttpRequest hook ---------------------------------------------
  XHR.open = function (method, url) {
    try { this.__ttw = { method: String(method || 'GET').toUpperCase(), url: absUrl(url), headers: {} }; } catch (_) { /* ignore */ }
    return nativeOpen.apply(this, arguments);
  };
  XHR.setRequestHeader = function (k, v) {
    try { if (this.__ttw) this.__ttw.headers[String(k).toLowerCase()] = String(v); } catch (_) { /* ignore */ }
    return nativeSetHeader.apply(this, arguments);
  };
  XHR.send = function (body) {
    try {
      const m = this.__ttw;
      if (m && interesting(m.url)) {
        const entry = push({ transport: 'xhr', method: m.method, url: m.url, headers: m.headers, body: bodyToString(body), status: null, response_preview: null });
        this.addEventListener('loadend', () => {
          entry.status = this.status;
          try {
            const rt = this.responseType;
            const text = (rt === '' || rt === 'text') ? this.responseText : (rt === 'json' ? JSON.stringify(this.response) : '[' + rt + ' response]');
            entry.response_preview = String(text || '').slice(0, PREVIEW_CHARS);
            keepBody(entry, String(text || ''));
            persist();
          } catch (_) { /* ignore */ }
        });
      }
    } catch (_) { /* ignore */ }
    return nativeSend.apply(this, arguments);
  };

  // ---- helpers ----------------------------------------------------------
  function cookie(name) {
    let all = '';
    try { all = document.cookie; } catch (_) { return null; }
    const m = all.match(new RegExp('(?:^|; )' + name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '=([^;]*)'));
    return m ? decodeURIComponent(m[1]) : null;
  }

  function captchaVisible() {
    const sel = [
      '#captcha_container', '#captcha-verify-container-main-page', '.captcha_verify_container',
      '.captcha-verify-container', '[class*="captcha_verify"]', '[id*="captcha-verify"]',
      '[class*="CaptchaContainer"]', 'iframe[src*="verify"]'
    ].join(',');
    const el = document.querySelector(sel);
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }

  async function whoami() {
    // 1) Server-rendered app context (present on most full page loads).
    try {
      const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
      if (el) {
        const d = JSON.parse(el.textContent);
        const u = d && d.__DEFAULT_SCOPE__ && d.__DEFAULT_SCOPE__['webapp.app-context'] && d.__DEFAULT_SCOPE__['webapp.app-context'].user;
        if (u && u.uniqueId) {
          return { logged_in: true, unique_id: u.uniqueId, sec_uid: u.secUid || null, nickname: u.nickName || u.nickname || null, source: 'rehydration' };
        }
      }
    } catch (_) { /* try next */ }
    // 2) Account info endpoint (same one the web app uses).
    try {
      const r = await nativeFetch.call(window, '/passport/web/account/info/?aid=1988', { credentials: 'include' });
      const j = await r.json();
      const d = j && j.data;
      if (d && (d.username || d.user_id_str)) {
        return { logged_in: true, unique_id: d.username || null, sec_uid: d.sec_user_id || null, nickname: d.screen_name || null, source: 'passport' };
      }
    } catch (_) { /* try next */ }
    // 3) Profile link in the navigation bar.
    try {
      const a = document.querySelector('a[data-e2e="nav-profile"]');
      const m = a && a.getAttribute('href') && a.getAttribute('href').match(/\/@([^/?#]+)/);
      if (m) return { logged_in: true, unique_id: decodeURIComponent(m[1]), sec_uid: null, nickname: null, source: 'dom' };
    } catch (_) { /* ignore */ }
    return { logged_in: false, unique_id: null, sec_uid: null, nickname: null, source: 'none' };
  }

  // Send a request from page context. `req` = {transport, method, url, headers, body, max_text}.
  // Signature params were stripped by the app; TikTok's SDK (which wraps
  // fetch/XHR) adds fresh ones while the request goes out.
  async function send(req) {
    try { return await sendInner(req); } catch (e) { return { status: 0, text: '', error: 'page error: ' + e }; }
  }

  async function sendInner(req) {
    const url = new URL(req.url, location.href);
    const ms = cookie('msToken');
    if (ms && url.searchParams.has('msToken')) url.searchParams.set('msToken', ms);
    const headers = Object.assign({}, req.headers || {});
    const csrf = cookie('tt_csrf_token');
    if (csrf && Object.prototype.hasOwnProperty.call(headers, 'tt-csrf-token')) headers['tt-csrf-token'] = csrf;
    const max = req.max_text || 20000;
    const method = (req.method || 'GET').toUpperCase();
    const body = (method === 'GET' || method === 'HEAD') ? undefined : (req.body == null ? undefined : req.body);

    const once = (href) => {
      if (req.transport === 'xhr') {
        return new Promise((resolve) => {
          const x = new XMLHttpRequest();
          x.open(method, href, true);
          x.withCredentials = true;
          for (const k of Object.keys(headers)) { try { x.setRequestHeader(k, headers[k]); } catch (_) { /* forbidden header */ } }
          x.onloadend = () => resolve({ status: x.status, text: String(x.responseText || '').slice(0, max), error: x.status === 0 ? 'network error' : null });
          x.send(body);
        });
      }
      return window.fetch(href, { method, headers, body, credentials: 'include' })
        .then(async (res) => ({ status: res.status, text: (await res.text()).slice(0, max), error: null }))
        .catch((e) => ({ status: 0, text: '', error: String(e) }));
    };

    let r = await once(url.href);
    // Some endpoints (e.g. the comment list) are only answered when the
    // request carries a fresh signature from TikTok's own page code, which the
    // web app adds itself before sending. An empty 200 answer means it was
    // missing: ask the page's signer, exactly like the web app does, and retry.
    if (r.status === 200 && r.text === '' && !url.searchParams.has('X-Bogus')) {
      const signed = pageSign(url.href);
      if (signed) {
        r = await once(signed);
        r.signed = true;
        if (r.status === 200 && r.text === '') r.error = 'empty answer, even when signed by the page';
      } else {
        r.error = 'empty answer and no page signer found';
      }
    }
    return r;
  }

  // TikTok's own signing function on the page (if present). Returns the URL
  // with the signature parameters appended, or null.
  function pageSign(href) {
    try {
      const a = window.byted_acrawler;
      if (!a || typeof a.frontierSign !== 'function') return null;
      const out = a.frontierSign(href);
      const u = new URL(href);
      if (typeof out === 'string') u.searchParams.set('X-Bogus', out);
      else if (out && typeof out === 'object') {
        for (const k of Object.keys(out)) if (typeof out[k] === 'string') u.searchParams.set(k, out[k]);
      } else return null;
      return u.href;
    } catch (_) {
      return null;
    }
  }

  // ---- driving the tab (comment scan) -------------------------------------
  // While the app opens videos one after another, keep them silent.
  const QUIET_KEY = '__ttw_quiet_until';
  function quiet() {
    let until = 0;
    try { until = Number(sessionStorage.getItem(QUIET_KEY) || 0); } catch (_) { /* ignore */ }
    if (Date.now() > until) return;
    for (const v of document.querySelectorAll('video, audio')) { try { v.muted = true; v.pause(); } catch (_) { /* ignore */ } }
  }
  setInterval(quiet, 500);

  function goto(url) {
    try { sessionStorage.setItem(QUIET_KEY, String(Date.now() + 120000)); } catch (_) { /* ignore */ }
    setTimeout(() => { location.href = url; }, 30);
    return true;
  }

  function bodies(since) {
    return state.bodies.filter((b) => b.seq > since);
  }

  // Scroll the comment list (or the page) to the bottom so TikTok loads the next page.
  function scrollComments() {
    const all = Array.from(document.querySelectorAll('div, section, ul'));
    let best = null, bestScore = -1;
    for (const el of all) {
      if (el.scrollHeight <= el.clientHeight + 20 || el.clientHeight < 50) continue;
      const oy = getComputedStyle(el).overflowY;
      if (oy !== 'auto' && oy !== 'scroll') continue;
      const tag = ((el.getAttribute('data-e2e') || '') + ' ' + (el.className && el.className.baseVal === undefined ? el.className : '')).toLowerCase();
      let score = el.querySelector('[data-e2e*="comment"]') ? 2 : 0;
      if (tag.includes('comment')) score += 3;
      if (score > bestScore) { best = el; bestScore = score; }
    }
    if (best) {
      best.scrollTop = best.scrollHeight;
      best.dispatchEvent(new Event('scroll'));
      return 'list';
    }
    window.scrollTo(0, document.documentElement.scrollHeight);
    return 'page';
  }

  // If the comments are not shown yet, click the comments button.
  function openComments() {
    const el = document.querySelector('[data-e2e="comment-icon"], [data-e2e="browse-comment-icon"], [data-e2e*="comment-icon"], button[aria-label*="omment"]');
    if (el) { el.click(); return 'clicked'; }
    return 'none';
  }

  // What the tab shows right now (for the log when a video page shows no comments).
  function diag(since) {
    const api = state.captures.filter((c) => c.seq > since).map((c) => {
      let p = c.url; try { p = new URL(c.url).pathname; } catch (_) { /* keep */ }
      return c.method + ' ' + p + ' ' + (c.status == null ? '…' : c.status) + (c.response_preview === '' ? ' (empty)' : '');
    });
    const e2e = Array.from(new Set(Array.from(document.querySelectorAll('[data-e2e]')).map((e) => e.getAttribute('data-e2e')).filter((n) => /comment|error|unavailable|not-found|browse/i.test(n)))).slice(0, 15);
    return {
      href: location.href,
      title: document.title,
      visible: document.visibilityState,
      focused: document.hasFocus(),
      comment_elements: document.querySelectorAll('[data-e2e*="comment"]').length,
      e2e,
      requests: api.slice(-25),
      text: (document.body ? document.body.innerText : '').replace(/\s+/g, ' ').slice(0, 160),
    };
  }

  window.__TTW = Object.freeze({
    version: VERSION,
    seq: () => Date.now() * 1000 - 1,
    since: (seq) => state.captures.filter((c) => c.seq > seq),
    whoami,
    send,
    captcha: captchaVisible,
    location: () => location.href,
    goto,
    bodies,
    scrollComments,
    openComments,
    diag,
  });
})();
