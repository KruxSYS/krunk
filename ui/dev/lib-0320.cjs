// Krunk 0.32.0: helpers for the chrome/appearance tests and design shots (test-0320-*.cjs,
// shots-0320.cjs). The same set-up as test-ui.cjs: files served under the real internal origins
// with the host's CSP (core/src/assets.rs), the mock host (mock-host.js) installed first.
'use strict';
const fs = require('fs');
const path = require('path');

const UI = path.resolve(__dirname, '..');
const ROOT = path.resolve(UI, '..');
const CSPS = (() => {
  const src = fs.readFileSync(path.join(ROOT, 'core/src/assets.rs'), 'utf8');
  const arm = (name) => {
    const body = src.split('Host::' + name + ' => {')[1].split('\n        }')[0];
    return (body.match(/"((?:[^"\\]|\\\n)*)"/s)[1]).replace(/\\\n\s*/g, '');
  };
  return { shell: arm('Shell'), pages: arm('Pages') };
})();
const MIME = { html: 'text/html', css: 'text/css', js: 'text/javascript', svg: 'image/svg+xml', png: 'image/png', webp: 'image/webp', json: 'application/json' };

// A 16 px favicon: a coloured disc with a light centre, its hue from `seed`.
function faviconSvg(seed) {
  let h = 0;
  for (const ch of String(seed)) h = (h * 31 + ch.charCodeAt(0)) % 360;
  return '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="7.5" fill="hsl(' + h +
    ',70%,48%)"/><circle cx="8" cy="8" r="3" fill="#fff" opacity=".85"/></svg>';
}

async function route(context, external) {
  await context.route('**/*', (r) => { external.push(r.request().url()); return r.abort(); });
  const handler = (dir) => async (r) => {
    const url = new URL(r.request().url());
    if (url.pathname === '/favicon' || url.pathname === '/tab-icon') {
      return r.fulfill({ status: 200, headers: { 'content-type': 'image/svg+xml' }, body: faviconSvg(url.search) });
    }
    const p = url.pathname.replace(/^\//, '');
    const file = p.startsWith('shared/') ? path.join(UI, p) : path.join(UI, dir, p);
    if (!file.startsWith(UI) || !fs.existsSync(file)) return r.fulfill({ status: 404, body: 'not found' });
    await r.fulfill({
      status: 200,
      headers: { 'content-type': MIME[file.split('.').pop()] || 'application/octet-stream', 'content-security-policy': dir === 'pages' ? CSPS.pages : CSPS.shell },
      body: fs.readFileSync(file),
    });
  };
  await context.route('https://shell.krunk.invalid/**', handler('shell'));
  await context.route('https://krunk.invalid/**', handler('pages'));
}

async function openPage(browser, url, opts) {
  const o = opts || {};
  const context = await browser.newContext({ viewport: o.viewport || { width: 1100, height: 800 }, deviceScaleFactor: o.scale || 1,
    colorScheme: o.colorScheme || 'light', reducedMotion: o.reducedMotion || 'no-preference' });
  const external = [];
  await route(context, external);
  await context.addInitScript({ path: path.join(__dirname, 'mock-host.js') });
  if (o.setup) await context.addInitScript(o.setup, o.setupArg === undefined ? null : o.setupArg);
  if (o.setupSource) await context.addInitScript({ content: o.setupSource });
  const page = await context.newPage();
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  await page.goto(url);
  return { page, context, errors, external };
}

let failures = 0, passes = 0;
function check(cond, name) {
  if (cond) { passes++; console.log('  ok   ' + name); } else { failures++; console.log('  FAIL ' + name); }
}
function summary() {
  console.log('\n' + passes + ' passed, ' + failures + ' failed');
  return failures;
}

// The host's colours for each preset and custom look (core/src/color.rs writes them).
const LOOKS = JSON.parse(fs.readFileSync(path.join(__dirname, 'private-tab-colors.json'), 'utf8'));
const DEFAULT_SETTINGS = JSON.parse(fs.readFileSync(path.join(__dirname, 'default-settings.json'), 'utf8'));
const look = (name) => LOOKS.find((l) => l.name.toLowerCase() === name.toLowerCase() || l.appearance.preset === name);

// The layout heights the host gives the shell (core/src/layout.rs).
const LAYOUT = (() => {
  const src = fs.readFileSync(path.join(ROOT, 'core/src/layout.rs'), 'utf8');
  const c = (n) => Number(src.match(new RegExp('pub const ' + n + ': f64 = ([\\d.]+);'))[1]);
  return { shell: c('SHELL_HEIGHT_DIP'), bar: c('BOOKMARKS_BAR_DIP'), shellCompact: c('SHELL_HEIGHT_COMPACT_DIP'), barCompact: c('BOOKMARKS_BAR_COMPACT_DIP') };
})();

// A shell with a few tabs, a page loaded, a bookmarks bar with a folder; `appearance`/`colors`
// as the host would send them; `theme` light|dark|system.
async function setupShell(page, o) {
  const opt = Object.assign({ theme: 'light', tabs: null, active: 2, bar: true, url: 'https://kruxsys.com/projects/krunk/' }, o || {});
  await page.waitForFunction(() => window.__host && document.getElementById('tabs'));
  await page.evaluate((x) => {
    const h = window.__host;
    h.state.tabs = x.tabs || [
      { id: 1, title: 'Inbox – Mail', url: 'https://mail.example/', favicon: '/tab-icon?id=1&v=1', loading: false, private: false, sleeping: false },
      { id: 2, title: 'Krunk – a fast, private browser', url: x.url, favicon: '/tab-icon?id=2&v=1', loading: false, private: false, sleeping: false },
      { id: 3, title: 'Release notes', url: 'https://krunk.kruxsys.com/changelog', favicon: '/tab-icon?id=3&v=1', loading: false, private: false, sleeping: false },
      { id: 4, title: 'Docs and guides', url: 'https://docs.example/', favicon: null, loading: true, private: false, sleeping: true },
    ];
    h.state.active = x.active;
    h.emit({ event: 'shellConfig', theme: x.theme, appearance: x.appearance, colors: x.colors, searchName: 'DuckDuckGo' });
    h.tabsEvent();
    h.navEvent(x.nav || {});
    h.emit({ event: 'nav', state: Object.assign({ tabId: x.active, url: x.url, canGoBack: true, canGoForward: false, loading: false,
      secure: x.url.startsWith('https://'), bookmarked: true, blocked: 12, siteAllowed: false, zoom: x.zoom || 1, private: !!x.privateNav,
      bookmarksBar: x.bar }, x.nav || {}) });
    if (x.bar) {
      h.emit({ event: 'bookmarksBar', items: [
        { id: 10, title: 'News', url: 'https://news.example/', favicon: '/favicon?host=news.example', isFolder: false },
        { id: 11, title: 'Work', isFolder: true },
        { id: 12, title: 'KruxSYS', url: 'https://kruxsys.com/', favicon: '/favicon?host=kruxsys.com', isFolder: false },
        { id: 13, title: 'Maps', url: 'https://maps.example/', favicon: '/favicon?host=maps.example', isFolder: false },
        { id: 14, title: 'Recipes', isFolder: true },
        { id: 15, title: 'Weather', url: 'https://weather.example/', favicon: '/favicon?host=weather.example', isFolder: false },
      ].concat(Array.from({ length: x.extraBookmarks || 0 }, (_, i) => ({ id: 100 + i, title: 'Saved page ' + (i + 1), url: 'https://s' + i + '.example/', favicon: '/favicon?host=s' + i, isFolder: false }))) });
    }
    h.emit({ event: 'windowState', maximized: true, active: x.windowActive !== false, fullscreen: false });
  }, Object.assign({ appearance: DEFAULT_SETTINGS.appearance, colors: {} }, opt));
  await page.waitForFunction(() => !document.querySelector('.tab.opening, .tab.closing'));
  await page.waitForTimeout(250);
}

// The settings page's mock host: test-ui.cjs settingsMock (one source of truth), plus the host's
// chromeColors (0.32.0) for the preview: a preset's own from the fixture, else an approximation.
function settingsMockSource(defaults) {
  const src = fs.readFileSync(path.join(__dirname, 'test-ui.cjs'), 'utf8');
  const a = src.indexOf('function settingsMock(defaults) {');
  const b = src.indexOf('\n}\n', a) + 2;
  const fn = src.slice(a, b);
  const looks = LOOKS.filter((l) => l.appearance.preset).map((l) => ({ preset: l.appearance.preset, colors: l.colors }));
  return '(' + fn + ')(' + JSON.stringify(defaults || DEFAULT_SETTINGS) + ');\n(' + function (looks) {
    const h = window.__host.handlers;
    const lum = (hex) => { const n = parseInt(hex.slice(1), 16); const f = (v) => { v /= 255; return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
      return 0.2126 * f(n >> 16) + 0.7152 * f((n >> 8) & 255) + 0.0722 * f(n & 255); };
    const fg = (hexes) => (hexes.reduce((s, x) => s + lum(x), 0) / hexes.length > 0.35 ? '#111827' : '#ffffff');
    window.__chromeColors = function (a) {
      const own = looks.find((l) => l.preset === a.preset);
      if (own) return own.colors;
      const stops = [a.gradientFrom, a.gradientVia, a.gradientTo].filter(Boolean);
      const acc = a.accent || '#2563eb';
      const g = stops.length > 1 ? stops : [acc, a.gradientTo || '#7c3aed'];
      const c = { accent: a.accent || '', accentFg: a.accent ? fg([a.accent]) : '' };
      if (a.toolbarColor) { c.toolbar = a.toolbarColor; c.toolbarFg = fg([a.toolbarColor]); }
      if (a.stripColor) { c.strip = a.stripColor; c.stripFg = fg([a.stripColor]); }
      if (a.backgroundColor) { c.background = a.backgroundColor; c.backgroundFg = fg([a.backgroundColor]); }
      if (['gradient', 'ombre'].includes(a.tabStyle) || ['gradient', 'ombre'].includes(a.toolbarStyle)) c.gradient = { stops: g, fg: fg(g), ombreFg: '#ffffff' };
      return c;
    };
    const wrap = (name) => { const f = h[name]; h[name] = function (m) { const r = f.call(h, m); if (r && r.settings) r.chromeColors = window.__chromeColors(r.settings.appearance); return r; }; };
    wrap('getSettings');
    wrap('saveSettings');
  }.toString() + ')(' + JSON.stringify(looks) + ');';
}

module.exports = { UI, ROOT, route, openPage, check, summary, LOOKS, look, DEFAULT_SETTINGS, LAYOUT, setupShell, settingsMockSource };
