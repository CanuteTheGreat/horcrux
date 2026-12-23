/* ui-kit/kit.js v0.1: shared behaviour for Horcrux and Patronus server-rendered pages.
 * Plain JS, no build step, no network, no dependencies. One global: PK. The stable interface is in README.md;
 * do not rename anything listed there. Markup contract = the class names in kit.css.
 * Owner: patronus-ui2-foundation. Edit here (Horcrux repo, ui-kit/), then re-vendor and re-pin in Patronus. */
(function (root) {
  'use strict';
  var PK = { version: '0.1' };
  var IC = {home:'<path d="M3 11l9-8 9 8v9a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z"/>',shield:'<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/>',net:'<circle cx="12" cy="5" r="2.5"/><circle cx="5" cy="19" r="2.5"/><circle cx="19" cy="19" r="2.5"/><path d="M12 7.5v4M12 11.5H5.5v5M12 11.5h6.5v5"/>',lock:'<rect x="4" y="11" width="16" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',laptop:'<rect x="4" y="5" width="16" height="11" rx="1.5"/><path d="M2 20h20"/>',chart:'<path d="M4 20V10M10 20V4M16 20v-8M22 20H2"/>',gear:'<circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M5 5l2 2M17 17l2 2M19 5l-2 2M7 17l-2 2"/>',search:'<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>',plus:'<path d="M12 5v14M5 12h14"/>',sun:'<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5L19 19M19 5l-1.5 1.5M6.5 17.5L5 19"/>',moon:'<path d="M20 14.5A8 8 0 0 1 9.5 4 8 8 0 1 0 20 14.5z"/>',help:'<circle cx="12" cy="12" r="9"/><path d="M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.7.4-1 .9-1 1.7M12 17h.01"/>',user:'<circle cx="12" cy="8" r="4"/><path d="M4 21c0-4 4-6 8-6s8 2 8 6"/>',chev:'<path d="M6 9l6 6 6-6"/>',more:'<circle cx="5" cy="12" r="1.2"/><circle cx="12" cy="12" r="1.2"/><circle cx="19" cy="12" r="1.2"/>',check:'<path d="M5 12.5l4.5 4.5L19 7.5"/>',x:'<path d="M6 6l12 12M18 6L6 18"/>',alert:'<path d="M12 3l10 18H2z"/><path d="M12 10v5M12 18h.01"/>',copy:'<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',trash:'<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/>',edit:'<path d="M4 20h4L19 9l-4-4L4 16z"/>',arrow:'<path d="M5 12h14M13 6l6 6-6 6"/>',clock:'<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',wifi:'<path d="M2 9a15 15 0 0 1 20 0M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5h.01"/>',phone:'<rect x="7" y="2" width="10" height="20" rx="2"/><path d="M11 18h2"/>',server:'<rect x="3" y="3" width="18" height="7" rx="1.5"/><rect x="3" y="14" width="18" height="7" rx="1.5"/><path d="M7 6.5h.01M7 17.5h.01"/>',ap:'<circle cx="12" cy="14" r="2"/><path d="M7.5 9.5a6.4 6.4 0 0 1 9 0M4.5 6.5a10.6 10.6 0 0 1 15 0M12 16v5"/>',unk:'<circle cx="12" cy="12" r="9"/><path d="M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.7.4-1 .9-1 1.7M12 17h.01"/>',refresh:'<path d="M20 11A8 8 0 0 0 5 8M4 4v4h4M4 13a8 8 0 0 0 15 3M20 20v-4h-4"/>',download:'<path d="M12 4v11M7 11l5 5 5-5M5 20h14"/>',upload:'<path d="M12 20V9M7 13l5-5 5 5M5 4h14"/>',eye:'<path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>',tree:'<path d="M3 6h18M3 12h18M3 18h18"/>',globe:'<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"/>',log:'<path d="M4 6h16M4 10h16M4 14h10M4 18h7"/>',undo:'<path d="M9 14L4 9l5-5M4 9h10a6 6 0 0 1 0 12h-3"/>',key:'<circle cx="8" cy="15" r="4"/><path d="M11 12l9-9M16 7l3 3"/>',cert:'<rect x="3" y="4" width="18" height="13" rx="2"/><circle cx="12" cy="10" r="2.5"/><path d="M8 21l4-3 4 3"/>',bell:'<path d="M6 16V11a6 6 0 0 1 12 0v5l2 2H4zM10 21h4"/>',qr:'<rect x="3" y="3" width="7" height="7"/><rect x="14" y="3" width="7" height="7"/><rect x="3" y="14" width="7" height="7"/><path d="M14 14h3v3M21 14v.01M14 21h7M17 17v4"/>',filter:'<path d="M3 5h18l-7 8v6l-4 2v-8z"/>',ext:'<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>',ban:'<circle cx="12" cy="12" r="9"/><path d="M5.6 5.6l12.8 12.8"/>',diff:'<path d="M12 4v10M7 9h10M7 19h10"/>',pulse:'<path d="M2 12h5l3-8 4 16 3-8h5"/>',route:'<circle cx="6" cy="19" r="2.5"/><circle cx="18" cy="5" r="2.5"/><path d="M8.5 19H16a3 3 0 0 0 0-6H8a3 3 0 0 1 0-6h7.5"/>',flame:'<path d="M12 22c4 0 7-3 7-7 0-3-2-5-3-7-1 2-2 3-3 3 0-3-1-6-4-9 0 4-4 6-4 12 0 4 3 8 7 8z"/>',list:'<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>',bolt:'<path d="M13 2L4 14h7l-1 8 9-12h-7z"/>',link:'<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',people:'<circle cx="9" cy="8" r="3.5"/><path d="M2 20c0-3.5 3-5.5 7-5.5s7 2 7 5.5M17 4.5a3.5 3.5 0 0 1 0 7M19 14.5c2 .7 3 2.4 3 5.5"/>',star:'<path d="M12 3l2.7 5.6 6.1.9-4.4 4.3 1 6.1L12 17l-5.4 2.9 1-6.1L3.2 9.5l6.1-.9z"/>',sched:'<rect x="3" y="5" width="18" height="16" rx="2"/><path d="M3 10h18M8 3v4M16 3v4"/>',play:'<path d="M7 4l13 8-13 8z"/>',pause:'<path d="M8 5v14M16 5v14"/>',up:'<path d="M12 19V5M6 11l6-6 6 6"/>',down:'<path d="M12 5v14M6 13l6 6 6-6"/>'};
  PK.icons = IC;
  PK.ic = function (n, c) { return '<svg class="i ' + (c || '') + '" viewBox="0 0 24 24" aria-hidden="true">' + (IC[n] || IC.unk) + '</svg>'; };
  var $ = function (s, r) { return (r || document).querySelector(s); };
  var $$ = function (s, r) { return Array.prototype.slice.call((r || document).querySelectorAll(s)); };
  PK.$ = $; PK.$$ = $$;
  var ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  PK.esc = function (s) { return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) { return ESC[c]; }); };
  var esc = PK.esc, ic = PK.ic;
  var store = { get: function (k) { try { return localStorage.getItem(k); } catch (e) { return null; } }, set: function (k, v) { try { localStorage.setItem(k, v); } catch (e) {} } };
  PK.store = store;

  /* ---- html builders (same markup as the Leptos side) ---- */
  PK.pill = function (kind, text, icon) { return '<span class="st ' + esc(kind || '') + '">' + (icon ? ic(icon, 'sm') : '') + esc(text) + '</span>'; };
  PK.pageHead = function (title, sub, actsHtml) { return '<div class="ph"><div><h1>' + esc(title) + '</h1>' + (sub ? '<div class="sub">' + esc(sub) + '</div>' : '') + '</div><div class="acts">' + (actsHtml || '') + '</div></div>'; };
  PK.tabs = function (items, cur) { return '<nav class="tabs" role="tablist">' + items.map(function (i) { return '<a href="' + esc(i.href) + '" role="tab" class="' + (i.key === cur ? 'act' : '') + '" aria-selected="' + (i.key === cur) + '">' + esc(i.label) + (i.n != null ? '<span class="n">' + esc(i.n) + '</span>' : '') + '</a>'; }).join('') + '</nav>'; };
  PK.empty = function (icon, title, body, actionHtml) { return '<div class="empty">' + ic(icon || 'search', 'xl') + '<h3>' + esc(title) + '</h3><div>' + esc(body || '') + '</div>' + (actionHtml ? '<div style="margin-top:14px">' + actionHtml + '</div>' : '') + '</div>'; };
  PK.errorState = function (title, body, actionHtml) { return '<div class="errbox" role="alert"><b>' + esc(title) + '</b>' + (body ? '<div>' + esc(body) + '</div>' : '') + (actionHtml ? '<div style="margin-top:8px">' + actionHtml + '</div>' : '') + '</div>'; };
  PK.banner = function (kind, html) { return '<div class="banner ' + esc(kind || '') + '" role="' + (kind === 'bad' ? 'alert' : 'status') + '">' + html + '</div>'; };
  PK.kv = function (rows) { return '<dl class="kv">' + rows.map(function (r) { return '<dt>' + esc(r[0]) + '</dt><dd>' + (r[2] === 'html' ? r[1] : esc(r[1])) + '</dd>'; }).join('') + '</dl>'; };
  PK.bar = function (pct, color) { var p = Math.max(0, Math.min(100, +pct || 0)); return '<div class="bar" role="progressbar" aria-valuenow="' + Math.round(p) + '" aria-valuemin="0" aria-valuemax="100"><i style="width:' + p + '%' + (color ? ';background:' + color : '') + '"></i></div>'; };
  PK.toggle = function (on, label) { return '<button type="button" class="toggle' + (on ? ' on' : '') + '" role="switch" aria-checked="' + !!on + '" aria-label="' + esc(label || '') + '"></button>'; };

  /* ---- theme: explicit choice wins, else follow the system; both themes always available ---- */
  PK.theme = {
    get: function () { return document.documentElement.dataset.theme || 'dark'; },
    set: function (t, keep) { document.documentElement.dataset.theme = t; if (keep !== false) store.set('pk-theme', t); document.dispatchEvent(new CustomEvent('pk:theme', { detail: t })); },
    toggle: function () { PK.theme.set(PK.theme.get() === 'dark' ? 'light' : 'dark'); },
    init: function () {
      var s = store.get('pk-theme'), q = new URLSearchParams(location.search).get('theme');
      var t = q || s || ((root.matchMedia && matchMedia('(prefers-color-scheme: light)').matches) ? 'light' : 'dark');
      document.documentElement.dataset.theme = t;
      if (!s && root.matchMedia) matchMedia('(prefers-color-scheme: light)').addEventListener('change', function (e) { if (!store.get('pk-theme')) PK.theme.set(e.matches ? 'light' : 'dark', false); });
    }
  };
  /* compact density on short screens (1366x768 and lower) */
  PK.density = function () { var c = innerHeight <= 800 && innerWidth > 900; document.documentElement.dataset.density = c ? 'compact' : 'normal'; };

  /* ---- toast ---- */
  PK.toast = function (msg, o) {
    o = o || {}; var box = $('#toasts'); if (!box) { box = document.createElement('div'); box.id = 'toasts'; box.setAttribute('aria-live', 'polite'); document.body.appendChild(box); }
    var t = document.createElement('div'); t.className = 'toast' + (o.kind === 'bad' ? ' bad' : ''); t.setAttribute('role', o.kind === 'bad' ? 'alert' : 'status');
    if (o.kind === 'bad') t.style.borderLeftColor = 'var(--crit)';
    t.innerHTML = ic(o.kind === 'bad' ? 'alert' : 'check', 'sm') + '<span>' + (o.html ? msg : esc(msg)) + '</span>';
    if (o.undo) { var b = document.createElement('button'); b.className = 'btn sm ghost'; b.textContent = 'Undo'; b.onclick = function () { o.undo(); t.remove(); }; t.appendChild(b); }
    box.appendChild(t); setTimeout(function () { t.remove(); }, o.ms || (o.undo ? 7000 : o.kind === 'bad' ? 8000 : 3800)); return t;
  };

  /* ---- menu ---- */
  PK.closeMenu = function () { var m = $('#pk-menu'); if (m) m.remove(); };
  PK.menu = function (items, anchor) {
    PK.closeMenu(); var m = document.createElement('div'); m.className = 'menu'; m.id = 'pk-menu'; m.setAttribute('role', 'menu');
    items.forEach(function (i) {
      if (i === '-') { m.appendChild(document.createElement('hr')); return; }
      var a = document.createElement(i.href ? 'a' : 'button'); a.setAttribute('role', 'menuitem'); if (i.href) a.href = i.href; if (i.testid) a.dataset.testid = i.testid;
      a.style.cssText = 'width:100%;text-align:left'; a.innerHTML = ic(i.icon || 'chev', 'sm') + '<span>' + esc(i.title) + '</span>' + (i.key ? '<span class="faint" style="margin-left:auto">' + esc(i.key) + '</span>' : '');
      a.addEventListener('click', function () { PK.closeMenu(); if (i.run) i.run(); }); m.appendChild(a);
    });
    document.body.appendChild(m); var r = anchor.getBoundingClientRect(), x = Math.max(8, Math.min(r.left, innerWidth - m.offsetWidth - 8)), y = r.bottom + 4;
    if (y + m.offsetHeight > innerHeight - 8) y = Math.max(8, r.top - m.offsetHeight - 4); m.style.left = x + 'px'; m.style.top = y + 'px';
    var f = $('a,button', m); f && f.focus();
    m.addEventListener('keydown', function (e) { var l = $$('a,button', m), i = l.indexOf(document.activeElement); if (e.key === 'ArrowDown') { e.preventDefault(); l[(i + 1) % l.length].focus(); } else if (e.key === 'ArrowUp') { e.preventDefault(); l[(i - 1 + l.length) % l.length].focus(); } else if (e.key === 'Escape') { PK.closeMenu(); anchor.focus && anchor.focus(); } });
    setTimeout(function () { document.addEventListener('click', PK.closeMenu, { once: true }); }, 0); return m;
  };

  /* ---- modal / drawer / confirm dialog: focus is trapped, Escape closes, focus returns ---- */
  var modalStack = [];
  PK.modal = function (html, o) {
    o = o || {}; var back = document.activeElement, s = document.createElement('div'); s.className = 'scrim ' + (o.drawer ? '' : 'center'); s.dataset.testid = o.testid || 'modal';
    var cls = o.drawer ? 'drawer' : (o.pal ? '' : 'modal'); s.innerHTML = '<div class="' + cls + '" role="dialog" aria-modal="true" aria-label="' + esc(o.label || '') + '"' + (o.wide ? ' style="width:min(760px,94vw)"' : '') + '>' + html + '</div>';
    var h = { el: s, sticky: !!o.sticky, close: function (v) { var i = modalStack.indexOf(h); if (i >= 0) modalStack.splice(i, 1); s.remove(); if (back && back.focus) back.focus(); if (o.onclose) o.onclose(v); } };
    s.addEventListener('mousedown', function (e) { if (e.target === s && !o.sticky) h.close(); });
    s.addEventListener('keydown', function (e) { if (e.key !== 'Tab') return; var f = $$('a[href],button:not([disabled]),input:not([disabled]),select,textarea,[tabindex="0"]', s).filter(function (x) { return x.offsetParent; }); if (!f.length) return; var a = f[0], z = f[f.length - 1]; if (e.shiftKey && document.activeElement === a) { e.preventDefault(); z.focus(); } else if (!e.shiftKey && document.activeElement === z) { e.preventDefault(); a.focus(); } });
    $$('[data-close]', s).forEach(function (b) { b.addEventListener('click', function () { h.close(); }); });
    document.body.appendChild(s); modalStack.push(h); var f = $('[autofocus],input,button.pri', s) || $('button', s); f && f.focus(); return h;
  };
  PK.closeModal = function () { var h = modalStack[modalStack.length - 1]; if (h) h.close(); };
  PK.confirm = function (o) {
    return new Promise(function (res) {
      var h = PK.modal('<div class="dh">' + ic(o.danger ? 'alert' : 'help') + '<h2>' + esc(o.title) + '</h2></div><div class="db">' + (o.html || '<p>' + esc(o.body || '') + '</p>') + '</div><div class="df"><button class="btn" data-no>' + esc(o.cancel || 'Cancel') + '</button><button class="btn ' + (o.danger ? 'danger' : 'pri') + '" data-yes>' + esc(o.ok || 'OK') + '</button></div>', { label: o.title, testid: 'confirm', onclose: function (v) { res(!!v); } });
      $('[data-yes]', h.el).addEventListener('click', function () { h.close(true); }); $('[data-no]', h.el).addEventListener('click', function () { h.close(false); });
    });
  };

  /* ---- shortcuts ("g then letter" lists are per product; registered by the page) ---- */
  var keys = [], gmap = {}, gpending = 0;
  PK.shortcuts = {
    add: function (keyLabel, text, fn, o) { keys.push({ k: keyLabel, t: text, g: (o && o.group) || 'General' }); if (fn && o && o.g) gmap[o.g] = fn; },
    go: function (letter, text, href) { PK.shortcuts.add('g then ' + letter, 'Go to ' + text, function () { location.href = href; }, { g: letter, group: 'Go to' }); },
    sheet: function () {
      var gs = {}; keys.forEach(function (k) { (gs[k.g] = gs[k.g] || []).push(k); });
      var body = Object.keys(gs).map(function (g) { return '<h3 class="faint" style="font-size:11px;text-transform:uppercase;letter-spacing:.6px;margin:10px 0 4px">' + esc(g) + '</h3><dl class="kv">' + gs[g].map(function (k) { return '<dt>' + k.k.split(' ').map(function (p) { return /^(then|or)$/.test(p) ? ' ' + p + ' ' : '<kbd>' + esc(p) + '</kbd>'; }).join('') + '</dt><dd>' + esc(k.t) + '</dd>'; }).join('') + '</dl>'; }).join('');
      PK.modal('<div class="dh"><h2>Keyboard shortcuts</h2><span class="sp"></span><button class="btn ghost icon" data-close aria-label="Close">' + ic('x') + '</button></div><div class="db">' + body + '</div>', { label: 'Keyboard shortcuts', testid: 'shortcuts' });
    }
  };

  /* ---- command palette: every action registers itself; providers add objects (devices, rules...) ---- */
  var entries = [], providers = [], palSel = 0, palItems = [], palGen = 0;
  PK.palette = {
    /** register({group,title,sub,icon,href|run,words}) one or many; "Actions" are verbs, "Pages" are places */
    register: function (e) { (Array.isArray(e) ? e : [e]).forEach(function (x) { entries.push(x); }); },
    /** provider(query) -> entries[] | Promise<entries[]>; called for non-empty queries only (objects) */
    provider: function (fn) { providers.push(fn); },
    clear: function () { entries = []; providers = []; },
    entries: function () { return entries.slice(); },
    search: function (q) {
      q = (q || '').trim().toLowerCase(); var toks = q.split(/\s+/).filter(Boolean);
      var hit = function (e) { var h = (e.title + ' ' + (e.sub || '') + ' ' + (e.words || '')).toLowerCase(); return toks.every(function (t) { return h.indexOf(t) >= 0; }); };
      var out = entries.filter(function (e) { return !q || hit(e); });
      var rank = { Actions: 0, Pages: 1 }; out.sort(function (a, b) { return (rank[a.group] == null ? 2 : rank[a.group]) - (rank[b.group] == null ? 2 : rank[b.group]); });
      return out.slice(0, 60);
    },
    open: function () {
      var h = PK.modal('<div class="pal"><div class="pi">' + ic('search') + '<input id="pk-palq" placeholder="Search pages and actions, or type a name" autocomplete="off" role="combobox" aria-expanded="true" aria-controls="pk-pall" aria-label="Search or run a command"><kbd>Esc</kbd></div><div class="pl" id="pk-pall" role="listbox"></div><div class="pf"><span><kbd>↑</kbd> <kbd>↓</kbd> move</span><span><kbd>Enter</kbd> open</span></div></div>', { pal: true, label: 'Search', testid: 'palette' });
      var inp = $('#pk-palq', h.el), list = $('#pk-pall', h.el);
      var draw = function (items) {
        palItems = items; palSel = 0; var g = '', out = '';
        items.forEach(function (p, i) { if (p.group !== g) { g = p.group; out += '<div class="ph2">' + esc(g || '') + '</div>'; } out += '<div class="pr' + (i === 0 ? ' sel' : '') + '" role="option" id="pk-pr' + i + '" aria-selected="' + (i === 0) + '" data-i="' + i + '">' + ic(p.icon || 'chev', 'sm') + '<span class="trunc">' + esc(p.title) + '</span><span class="k trunc">' + esc(p.sub || '') + '</span></div>'; });
        list.innerHTML = out || '<div class="empty" style="padding:24px">Nothing found. Try the name of a page, a setting or an action.</div>';
      };
      var run = function () {
        var q = inp.value, base = PK.palette.search(q), gen = ++palGen; draw(base);
        if (!q.trim()) return;
        providers.forEach(function (p) { Promise.resolve().then(function () { return p(q); }).then(function (more) { if (gen !== palGen || !more || !more.length) return; draw(base.concat(more).slice(0, 80)); }).catch(function () {}); });
      };
      inp.addEventListener('input', run); run();
      inp.addEventListener('keydown', function (e) {
        var rows = $$('.pr', list); if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); if (!rows.length) return; palSel = (palSel + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length; rows.forEach(function (r, i) { r.classList.toggle('sel', i === palSel); r.setAttribute('aria-selected', i === palSel); }); inp.setAttribute('aria-activedescendant', 'pk-pr' + palSel); rows[palSel].scrollIntoView({ block: 'nearest' }); }
        if (e.key === 'Enter') { e.preventDefault(); pick(palSel); }
      });
      list.addEventListener('click', function (e) { var r = e.target.closest('.pr'); if (r) pick(+r.dataset.i); });
      function pick(i) { var p = palItems[i]; if (!p) return; h.close(); if (p.run) p.run(); else if (p.href) location.href = p.href; }
      return h;
    }
  };

  /* ---- charts: inline SVG, no library ---- */
  PK.spark = function (vals, col, w, h) {
    w = w || 84; h = h || 22; if (!vals || vals.length < 2) return ''; var mx = Math.max.apply(0, vals) || 1, mn = Math.min.apply(0, vals);
    var X = function (i) { return i * (w - 2) / (vals.length - 1) + 1; }, Y = function (v) { return h - 3 - (h - 6) * ((v - mn) / ((mx - mn) || 1)); };
    return '<svg width="' + w + '" height="' + h + '" viewBox="0 0 ' + w + ' ' + h + '" aria-hidden="true"><path d="M' + vals.map(function (v, i) { return X(i).toFixed(1) + ',' + Y(v).toFixed(1); }).join('L') + '" fill="none" stroke="' + (col || 'var(--accent)') + '" stroke-width="1.6"/></svg>';
  };
  function hover(el, W, P, n, fn) {
    var c = $('.chart', el), svg = $('svg', c), tip = $('.tip', c), cx = $('.cx', svg);
    c.addEventListener('mousemove', function (e) { var r = svg.getBoundingClientRect(), x = (e.clientX - r.left) / r.width * W, i = Math.max(0, Math.min(n - 1, Math.round((x - P.l) / (W - P.l - P.r) * (n - 1)))), px = P.l + (W - P.l - P.r) * i / (n - 1); cx.setAttribute('x1', px); cx.setAttribute('x2', px); cx.style.display = ''; tip.style.display = 'block'; tip.innerHTML = fn(i); var tx = px / W * r.width; tip.style.left = (tx > r.width / 2 ? tx - tip.offsetWidth - 10 : tx + 10) + 'px'; tip.style.top = '6px'; });
    c.addEventListener('mouseleave', function () { cx.style.display = 'none'; tip.style.display = 'none'; });
  }
  /** chart(el,{kind:'area'|'line', series:[{name,col,vals}], labels:[...], unit, aria, w,h, when(i,n)}) -- real samples only */
  PK.chart = function (el, o) {
    var s = o.series, n = s[0].vals.length, W = o.w || Math.round(el.clientWidth) || 600, H = o.h || 150, P = { l: 40, r: 8, t: 8, b: 20 };
    if (n < 2) { el.innerHTML = PK.empty('chart', 'Not enough samples yet', 'The chart fills in as the router collects data.'); return; }
    var tot = []; for (var i = 0; i < n; i++) tot.push(s.reduce(function (a, x) { return a + x.vals[i]; }, 0));
    var area = o.kind !== 'line', mx = niceMax(area ? Math.max.apply(0, tot) : Math.max.apply(0, s.map(function (x) { return Math.max.apply(0, x.vals); })));
    var X = function (k) { return P.l + (W - P.l - P.r) * k / (n - 1); }, Y = function (v) { return P.t + (H - P.t - P.b) * (1 - v / mx); }, grid = '', body = '';
    for (var g = 0; g <= 3; g++) { var v = mx * g / 3; grid += '<line x1="' + P.l + '" x2="' + (W - P.r) + '" y1="' + Y(v) + '" y2="' + Y(v) + '" stroke="var(--line)"/><text x="' + (P.l - 6) + '" y="' + (Y(v) + 3) + '" text-anchor="end">' + fmt(v) + '</text>'; }
    if (area) { var cum = []; for (i = 0; i < n; i++) cum.push(0); s.forEach(function (se) { var top = se.vals.map(function (v2, k) { return cum[k] + v2; }), bot = cum.slice(); body += '<path d="M' + top.map(function (v2, k) { return X(k).toFixed(1) + ',' + Y(v2).toFixed(1); }).join('L') + 'L' + bot.map(function (v2, k) { var j = n - 1 - k; return X(j).toFixed(1) + ',' + Y(bot[j]).toFixed(1); }).join('L') + 'Z" fill="' + se.col + '" fill-opacity=".85" stroke="var(--panel)" stroke-width="1.2"/>'; cum = top; }); }
    else s.forEach(function (se) { body += '<path d="M' + se.vals.map(function (v2, k) { return X(k).toFixed(1) + ',' + Y(v2).toFixed(1); }).join('L') + '" fill="none" stroke="' + se.col + '" stroke-width="2" stroke-linejoin="round"' + (se.dash ? ' stroke-dasharray="4 3"' : '') + '/>'; });
    var lab = o.labels || ['', 'now'], xl = lab.map(function (t, k) { return '<text x="' + (P.l + (W - P.l - P.r) * k / (lab.length - 1)) + '" y="' + (H - 5) + '" text-anchor="' + (k === 0 ? 'start' : k === lab.length - 1 ? 'end' : 'middle') + '">' + esc(t) + '</text>'; }).join('');
    el.innerHTML = '<div class="chart"><svg viewBox="0 0 ' + W + ' ' + H + '" width="100%" height="' + H + '" preserveAspectRatio="none" role="img" aria-label="' + esc(o.aria || 'Chart') + '">' + grid + body + xl + '<line class="cx" y1="' + P.t + '" y2="' + (H - P.b) + '" stroke="var(--muted)" style="display:none"/></svg><div class="tip"></div></div>';
    var unit = o.unit || '';
    hover(el, W, P, n, function (k) { return '<b>' + esc(o.when ? o.when(k, n) : '') + '</b><br>' + s.map(function (se) { return '<span class="sw" style="display:inline-block;background:' + se.col + '"></span> ' + esc(se.name) + ' <b>' + fmt(se.vals[k]) + ' ' + esc(unit) + '</b>'; }).join('<br>') + (area && s.length > 1 ? '<br>Total <b>' + fmt(tot[k]) + ' ' + esc(unit) + '</b>' : ''); });
  };
  function niceMax(v) { if (!(v > 0)) return 1; var p = Math.pow(10, Math.floor(Math.log10(v))), f = v / p; return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * p; }
  function fmt(v) { return v >= 100 ? String(Math.round(v)) : v >= 10 ? v.toFixed(1).replace(/\.0$/, '') : v.toFixed(2).replace(/0+$/, '').replace(/\.$/, ''); }
  PK.fmt = fmt;
  PK.bytes = function (n) { var u = ['B', 'KB', 'MB', 'GB', 'TB'], i = 0; n = +n || 0; while (n >= 1024 && i < 4) { n /= 1024; i++; } return (i ? n.toFixed(n >= 100 ? 0 : 1) : n) + ' ' + u[i]; };
  PK.ago = function (ms) { var s = Math.max(0, Math.round(ms / 1000)); return s < 60 ? s + ' s' : s < 3600 ? Math.round(s / 60) + ' min' : s < 86400 ? Math.round(s / 3600) + ' h' : Math.round(s / 86400) + ' d'; };

  /* ---- tables: stacked cards on phones use the head row's text as column labels ---- */
  PK.table = {
    label: function (root2) { $$('table.stack', root2).forEach(function (t) { if (!t.tHead) return; var h = [].map.call(t.tHead.rows[0].cells, function (c) { return c.textContent.trim(); }); [].forEach.call(t.querySelectorAll('tbody tr'), function (tr) { [].forEach.call(tr.cells, function (td, i) { if (h[i] && !td.dataset.l) td.dataset.l = h[i]; }); }); }); },
    /** selectable(table, bar): checkbox column + bulk bar; calls onchange(selectedRows) */
    selectable: function (t, bar, onchange) { var all = $('thead input[type=checkbox]', t), rows = function () { return $$('tbody input[type=checkbox]', t); }; var upd = function () { var sel = rows().filter(function (c) { return c.checked; }); rows().forEach(function (c) { c.closest('tr').classList.toggle('sel', c.checked); }); if (bar) { bar.hidden = !sel.length; var n = $('[data-count]', bar); if (n) n.textContent = sel.length; } if (all) all.checked = sel.length && sel.length === rows().length; if (onchange) onchange(sel.map(function (c) { return c.closest('tr'); })); }; t.addEventListener('change', function (e) { if (e.target === all) rows().forEach(function (c) { c.checked = all.checked; }); upd(); }); upd(); }
  };

  /* ---- tree (left list): groups of rows with a filter box and chips ---- */
  /** PK.tree.render(el,{groups:[{key,title,rows:[{href,name,right,dot,swatch,icon,active,id}]}], chips:[{key,label,n}], chip, filter}) */
  PK.tree = {
    state: { shut: {}, chip: 'all', q: '' },
    render: function (el, o) {
      var st = PK.tree.state, q = st.q.trim().toLowerCase(), keep = $('#pk-treeq') && document.activeElement === $('#pk-treeq');
      var row = function (r) { return '<a class="ti ' + (r.active ? 'act' : '') + '" href="' + esc(r.href) + '"' + (r.active ? ' aria-current="page"' : '') + ' data-testid="tree-row">' + (r.dot ? '<i class="dot ' + esc(r.dot) + '"></i>' : '') + (r.swatch ? '<i class="sw" style="background:' + esc(r.swatch) + '"></i>' : '') + (r.icon ? ic(r.icon, 'sm') : '') + '<span class="nm trunc">' + esc(r.name) + '</span><span class="id">' + esc(r.right || '') + '</span></a>'; };
      var groups = (o.groups || []).map(function (g) { var rows = g.rows.filter(function (r) { return !q || (r.name + ' ' + (r.words || '') + ' ' + (r.right || '')).toLowerCase().indexOf(q) >= 0; }); return '<div class="tg ' + (st.shut[g.key] ? 'shut' : '') + '"><button class="tg-h" data-k="' + esc(g.key) + '" aria-expanded="' + !st.shut[g.key] + '">' + ic('chev', 'sm') + esc(g.title) + '<span class="n">' + rows.length + '</span></button><div class="tg-b">' + (rows.map(row).join('') || '<div class="faint" style="padding:4px 10px">' + (q ? 'Nothing matches' : esc(g.empty || 'None')) + '</div>') + '</div></div>'; }).join('');
      var chips = (o.chips || []).length ? '<div class="chips">' + o.chips.map(function (c) { return '<button class="chip ' + (st.chip === c.key ? 'on' : '') + '" data-chip="' + esc(c.key) + '" aria-pressed="' + (st.chip === c.key) + '">' + esc(c.label) + (c.n != null ? '<span class="n">' + esc(c.n) + '</span>' : '') + '</button>'; }).join('') + '</div>' : '';
      el.innerHTML = '<div class="tree-head"><label class="field">' + ic('search', 'sm') + '<input id="pk-treeq" placeholder="' + esc(o.placeholder || 'Filter by name or address…') + '" value="' + esc(st.q) + '" aria-label="Filter the list"></label>' + chips + '</div><div id="treebody">' + groups + '</div>';
      if (keep) { var i = $('#pk-treeq'); i.focus(); i.setSelectionRange(i.value.length, i.value.length); }
      if (!el._pk) { el._pk = 1; el.addEventListener('click', function (e) { var h = e.target.closest('.tg-h'); if (h) { st.shut[h.dataset.k] = !st.shut[h.dataset.k]; PK.tree.render(el, el._pko); } var c = e.target.closest('[data-chip]'); if (c) { st.chip = c.dataset.chip; if (el._pko.onchip) el._pko.onchip(st.chip); PK.tree.render(el, el._pko); } }); el.addEventListener('input', function (e) { if (e.target.id === 'pk-treeq') { st.q = e.target.value; PK.tree.render(el, el._pko); } }); }
      el._pko = o;
    }
  };

  /* ---- live: poll a JSON url; drives the Live dot and the offline banner honestly ---- */
  PK.live = {
    ok: true, last: 0, _t: null, _fail: 0,
    /** start({url,every,onData,onLost,onBack}) : the dot says Live only while the last answer was good */
    start: function (o) {
      var every = (o.every || 5) * 1000;
      var tick = function () {
        if (document.hidden) { PK.live._t = setTimeout(tick, every); return; }
        var ctl = root.AbortController ? new AbortController() : null, to = setTimeout(function () { ctl && ctl.abort(); }, Math.min(every, 8000));
        fetch(o.url, { credentials: 'same-origin', cache: 'no-store', signal: ctl && ctl.signal }).then(function (r) {
          clearTimeout(to);
          if (r.status === 401) { location.href = '/login?next=' + encodeURIComponent(location.pathname); return null; }
          if (!r.ok) throw new Error('HTTP ' + r.status); return r.json();
        }).then(function (d) { if (d == null) return; var was = PK.live.ok; PK.live.ok = true; PK.live._fail = 0; PK.live.last = Date.now(); PK.live.paint(); if (!was && o.onBack) o.onBack(); if (o.onData) o.onData(d); }).catch(function () { clearTimeout(to); PK.live._fail++; if (PK.live._fail >= 2 && PK.live.ok) { PK.live.ok = false; PK.live.paint(); if (o.onLost) o.onLost(); } }).then(function () { PK.live._t = setTimeout(tick, PK.live.ok ? every : Math.min(every * 2, 15000)); });
      };
      clearTimeout(PK.live._t); tick();
    },
    stop: function () { clearTimeout(PK.live._t); },
    paint: function () {
      var d = $('.livedot'), ok = PK.live.ok; if (d) { d.classList.toggle('lost', !ok); var t = $('span', d); if (t) t.textContent = ok ? 'Live' : 'No answer'; d.title = ok ? 'Live: updated ' + new Date(PK.live.last).toLocaleTimeString() : 'The router did not answer. Last answer ' + (PK.live.last ? new Date(PK.live.last).toLocaleTimeString() : 'never') + '. Retrying.'; }
      var b = $('#pk-offline'); if (b) { b.classList.toggle('show', !ok); if (!ok) b.innerHTML = ic('alert', 'sm') + '<span><b>No answer from the router</b> since ' + (PK.live.last ? new Date(PK.live.last).toLocaleTimeString() : 'this page loaded') + '. What you see may be out of date. Retrying every few seconds.</span>'; }
    }
  };

  /* ---- pending-changes bar + review: ONE shared component for Horcrux and Patronus ----
   * Hidden until an adapter is mounted AND its status() answers. Adapter interface (stable; Patronus implements it
   * over the staged-apply API, Horcrux over its own):
   *   status()  -> Promise<{staged:[{id,title,detail,risky,reason,lines:[{op:'+'|'-'|' ',text}]}],
   *                         confirm:null|{deadline:epoch_ms,total_secs,items:[title],checks:[{name,ok:true|false|null}]},
   *                         last:{when,what,href}|null, safety_secs:number}>
   *   discard(id|null) -> Promise ; apply({safety:boolean}) -> Promise<status> ; keep() -> Promise ; rollback() -> Promise
   * Elements: #dock (bar), any element with [data-pk-review] gets the Review page rendered into it. */
  var pend = { api: null, st: null, timer: null };
  PK.pending = {
    mount: function (api, o) { pend.api = api; pend.o = o || {}; PK.pending.refresh(); },
    unmount: function () { pend.api = null; pend.st = null; clearInterval(pend.timer); var d = $('#dock'); if (d) d.hidden = true; },
    available: function () { return !!pend.st; },
    refresh: function () { if (!pend.api) return Promise.resolve(null); return Promise.resolve().then(function () { return pend.api.status({ detail: !!$('[data-pk-review]') }); }).then(function (s) { pend.st = s; PK.pending.paint(); return s; }).catch(function () { pend.st = null; PK.pending.paint(); return null; }); },
    paint: function () {
      var d = $('#dock'), s = pend.st; if (!d) return; if (!s) { d.hidden = true; document.body.classList.remove('has-dock'); return; } d.hidden = false;
      var n = s.staged.length, link = (pend.o && pend.o.reviewHref) || '/review';
      d.innerHTML = (n ? '<div class="pend" data-testid="pending-bar">' + ic('diff', 'sm') + '<span>' + n + ' change' + (n > 1 ? 's' : '') + ' staged<span class="hidephone">, not live yet</span></span><a class="btn sm pri" href="' + esc(link) + '" data-testid="review-link">Review &amp; apply</a><button class="btn sm ghost" data-pk-discard title="Discard all staged changes">Discard</button></div>' : '<div class="pend none">' + ic('check', 'sm') + 'No staged changes · everything shown is live</div>') + (s.last ? '<span class="tick"><b>' + esc(s.last.when) + '</b> · ' + esc(s.last.what) + (s.last.href ? ' <a style="color:var(--accent-text)" href="' + esc(s.last.href) + '">History</a>' : '') + '</span>' : '') + '<span class="sp"></span>' + (s.safety_secs ? '<span class="faint hidephone">Safety net: back out by itself after ' + Math.round(s.safety_secs / 60 * 10) / 10 + ' min unless confirmed</span>' : '');
      var b = $('[data-pk-discard]', d); if (b) b.onclick = function () { pend.api.discard(null).then(function () { PK.toast('Discarded all staged changes'); return PK.pending.refresh(); }).then(function () { PK.review.render(); }).catch(function (e) { PK.toast(String(e && e.message || e), { kind: 'bad' }); }); };
      if (s.confirm) PK.review.keepDialog(s.confirm);
    }
  };
  /** PK.stage(url,{method,body,label,group}) -> Promise<{ok,status,data,staged}>. Sends the page's normal save with X-Stage when the
   * staged-apply API answers on this router (the change waits in the bar until Review & apply); otherwise it applies at once,
   * as before. The toast says which of the two happened, so a page never claims a change is live when it is not. */
  PK.stage = function (url, o) {
    o = o || {}; var on = PK.pending.available(), h = { 'Content-Type': 'application/json' };
    if (on) { h['X-Stage'] = '1'; if (o.label) h['X-Stage-Label'] = encodeURIComponent(o.label); if (o.group) h['X-Stage-Group'] = o.group; }
    return fetch(url, { method: o.method || 'POST', credentials: 'same-origin', cache: 'no-store', headers: h, body: o.body === undefined ? undefined : JSON.stringify(o.body) }).then(function (r) { return r.text().then(function (t) { var d = null; try { d = t ? JSON.parse(t) : null; } catch (e) { d = { error: t.slice(0, 200) }; } var staged = r.status === 202 && d && d.staged === true; if (r.ok && staged) { var id = d.item && d.item.id; PK.toast('Staged: ' + (o.label || 'change') + ' \u00b7 not live yet', { undo: id != null && pend.api && pend.api.discard ? function () { pend.api.discard(id).then(PK.pending.refresh); } : null }); PK.pending.refresh(); } else if (r.ok && !o.quiet) PK.toast(o.done || 'Saved'); return { ok: r.ok, status: r.status, data: d, staged: staged }; }); }, function () { return { ok: false, status: 0, network: true, data: null, staged: false }; });
  };
  PK.review = {
    /** render into [data-pk-review]; lists each staged change with its diff, risk and the safety checks */
    render: function () {
      var el = $('[data-pk-review]'), s = pend.st; if (!el) return; if (!s) { el.innerHTML = PK.empty('diff', 'Staged changes are not available', 'This router does not offer staged changes yet. Changes you make apply at once.'); return; }
      if (!s.staged.length) { el.innerHTML = PK.empty('check', 'Nothing is staged', 'Everything you see is live. Changes you stage will be listed here with the exact difference before anything happens.', '<a class="btn" href="/">Back to overview</a>'); return; }
      var risky = s.staged.some(function (x) { return x.risky; }) || !!(s.risk && s.risk.level && s.risk.level !== 'no');
      el.innerHTML = '<div class="ph"><div><h1>Review &amp; apply</h1><div class="sub">' + s.staged.length + ' staged change' + (s.staged.length > 1 ? 's' : '') + '. Nothing is live until you apply.</div></div></div>' + s.staged.map(function (x) { return '<div class="review-item" data-testid="staged-item" data-id="' + esc(x.id) + '"><div class="rh"><b>' + esc(x.title) + '</b>' + (x.risky ? '<span class="st risk">' + ic('alert', 'sm') + 'could affect your connection</span>' : '') + '<span class="muted grow trunc">' + esc(x.detail || '') + '</span><button class="btn sm ghost" data-discard="' + esc(x.id) + '">Discard</button></div>' + (x.reason ? '<div class="hint" style="padding:0 14px 6px">' + esc(x.reason) + '</div>' : '') + (x.lines && x.lines.length ? '<div class="diffbox" style="margin:0 14px 12px">' + x.lines.map(function (l) { return '<div class="diffl ' + (l.op === '+' ? 'add' : l.op === '-' ? 'del' : '') + '">' + esc((l.op || ' ') + ' ' + l.text) + '</div>'; }).join('') + '</div>' : '') + '</div>'; }).join('') +
        '<div class="banner ' + (risky ? 'flame' : 'info') + '">' + ic('clock', 'sm') + '<span>' + (risky ? 'This could cut your connection' + (s.risk && s.risk.reasons && s.risk.reasons.length ? ': ' + esc(s.risk.reasons.join('; ')) : '') + '. ' : '') + 'After applying, you have ' + (s.safety_secs ? Math.round(s.safety_secs / 60 * 10) / 10 + ' min' : 'a short time') + ' to confirm. If you do nothing, the router puts the old configuration back by itself.</span></div><div class="row"><span class="sp"></span><button class="btn pri" data-pk-apply data-testid="apply">Apply with safety net</button></div>';
      $$('[data-discard]', el).forEach(function (b) { b.onclick = function () { pend.api.discard(b.dataset.discard).then(function () { return PK.pending.refresh(); }).then(function () { PK.review.render(); }).catch(function (e) { PK.toast(String(e && e.message || e), { kind: 'bad' }); }); }; });
      $('[data-pk-apply]', el).onclick = function (e) { var b = e.currentTarget; b.classList.add('busy'); pend.api.apply({ safety: true }).then(function () { return PK.pending.refresh(); }).then(function () { PK.review.render(); }).catch(function (er) { b.classList.remove('busy'); PK.toast('Could not apply: ' + String(er && er.message || er), { kind: 'bad' }); }); };
    },
    /** the Keep / Roll back dialog with the countdown; shown whenever status().confirm is set (also after a reload) */
    keepDialog: function (c) {
      if ($('[data-testid=keep-dialog]')) return;
      var h = PK.modal('<div class="dh">' + ic('clock') + '<h2>Applied. Still connected?</h2></div><div class="db"><p>' + (c.items || []).length + ' change' + ((c.items || []).length === 1 ? ' is' : 's are') + ' live now. If you can read this, the router still answers you. <b>Keep them</b> to confirm. If you do nothing, the router puts the old configuration back in <b id="pk-rbleft"></b>, even if you are locked out.</p><div class="bar" style="margin-top:12px"><i id="pk-rbbar"></i></div><div class="hint">Checks: ' + (c.checks || []).map(function (k) { return '<span class="st ' + (k.ok === true ? 'ok' : k.ok === false ? 'bad' : '') + '">' + ic(k.ok === false ? 'x' : 'check', 'sm') + esc(k.name) + '</span>'; }).join(' ') + '</div></div><div class="df"><button class="btn danger" data-rb>' + ic('undo', 'sm') + 'Roll back now</button><button class="btn pri" data-keep>Keep these changes</button></div>', { label: 'Keep or roll back', testid: 'keep-dialog', sticky: true });
      var tot = c.total_secs || 120, tick = function () { var left = Math.max(0, Math.round((c.deadline - Date.now()) / 1000)), l = $('#pk-rbleft', h.el); if (!l) { clearInterval(pend.timer); return; } l.textContent = Math.floor(left / 60) + ':' + String(left % 60).padStart(2, '0'); $('#pk-rbbar', h.el).style.width = Math.min(100, left / tot * 100) + '%'; if (left <= 0) { clearInterval(pend.timer); h.close(); setTimeout(PK.pending.refresh, 1500); } };
      clearInterval(pend.timer); pend.timer = setInterval(tick, 1000); tick();
      $('[data-keep]', h.el).onclick = function () { pend.api.keep().then(function () { clearInterval(pend.timer); h.close(); PK.toast('Changes confirmed and kept'); return PK.pending.refresh(); }).catch(function (e) { PK.toast(String(e && e.message || e), { kind: 'bad' }); }); };
      $('[data-rb]', h.el).onclick = function () { pend.api.rollback().then(function () { clearInterval(pend.timer); h.close(); PK.toast('Rolled back. Your changes are staged again.'); return PK.pending.refresh(); }).then(function () { PK.review.render(); }).catch(function (e) { PK.toast(String(e && e.message || e), { kind: 'bad' }); }); };
    }
  };

  /* ---- forms: one place that turns a failed request into a sentence that says what to do ---- */
  PK.api = {
    /** json(url,{method,body}) -> {ok,status,data}; never throws for HTTP errors; network failure -> {ok:false,status:0,network:true} */
    json: function (url, o) {
      o = o || {}; var init = { method: o.method || 'GET', credentials: 'same-origin', cache: 'no-store', headers: {} };
      if (o.body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(o.body); }
      return fetch(url, init).then(function (r) { return r.text().then(function (t) { var d = null; try { d = t ? JSON.parse(t) : null; } catch (e) { d = { error: t.slice(0, 200) }; } return { ok: r.ok, status: r.status, data: d, retry: +r.headers.get('retry-after') || 0 }; }); }, function () { return { ok: false, status: 0, network: true, data: null }; });
    }
  };

  /* ---- shell wiring (the server renders the markup; this only adds behaviour) ---- */
  PK.shell = {
    init: function (o) {
      o = o || {}; PK.theme.init(); PK.density(); addEventListener('resize', PK.density);
      document.addEventListener('click', function (e) {
        var a = e.target.closest('[data-pk]'); if (!a) return; var act = a.dataset.pk;
        var A = { palette: PK.palette.open, help: PK.shortcuts.sheet, theme: function () { PK.theme.toggle(); },
          toggletree: function () { if (innerWidth <= 900) document.body.classList.toggle('nav-open'); else { var app = $('#app'); app.classList.toggle('notree'); store.set('pk-notree', app.classList.contains('notree') ? '1' : ''); } },
          menu: function () { var j = []; try { j = JSON.parse(a.dataset.items || '[]'); } catch (x) {} PK.menu(j.map(function (i) { return i === '-' ? i : { title: i.t, icon: i.i, href: i.h, key: i.k, run: i.post ? function () { PK.api.json(i.post, { method: 'POST' }).then(function (r) { if (i.then && r.ok) location.href = i.then; else if (!r.ok) PK.toast('That did not work (' + r.status + ')', { kind: 'bad' }); }); } : undefined }; }), a); } };
        if (A[act]) { e.preventDefault(); A[act](); }
      });
      document.addEventListener('keydown', function (e) {
        var t = e.target, typing = /INPUT|TEXTAREA|SELECT/.test(t.tagName) || t.isContentEditable;
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); if (!modalStack.length) PK.palette.open(); return; }
        if (e.key === 'Escape') { if (modalStack.length) { var m = modalStack[modalStack.length - 1]; if (!m.sticky) m.close(); } PK.closeMenu(); return; }
        if (typing || e.ctrlKey || e.metaKey || e.altKey || modalStack.length) return;
        if (e.key === '?') { PK.shortcuts.sheet(); return; }
        if (e.key === '/') { var f = $('#main input.q,#main input[type=search]'); if (f) { e.preventDefault(); f.focus(); } return; }
        if (e.key === '[') { e.preventDefault(); var app = $('#app'); if (app) app.classList.toggle('notree'); return; }
        if (gpending) { var fn = gmap[e.key]; gpending = 0; if (fn) { e.preventDefault(); fn(); } return; }
        if (e.key === 'g') { gpending = 1; setTimeout(function () { gpending = 0; }, 900); }
      });
      PK.shortcuts.add('Ctrl K', 'Search pages, settings and actions', null); PK.shortcuts.add('?', 'This list', null); PK.shortcuts.add('/', 'Filter the list on this page', null); PK.shortcuts.add('[', 'Hide or show the side list', null); PK.shortcuts.add('Esc', 'Close a dialog or menu', null);
      if (store.get('pk-notree') && $('#app')) $('#app').classList.add('notree');
      document.addEventListener('visibilitychange', function () { if (!document.hidden && PK.pending.available()) PK.pending.refresh(); });
      PK.table.label(document);
    }
  };
  if (typeof module !== 'undefined' && module.exports) module.exports = PK; else root.PK = PK;
})(typeof window !== 'undefined' ? window : this);
