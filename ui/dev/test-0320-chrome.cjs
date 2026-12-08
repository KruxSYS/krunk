// Krunk 0.32.0: the restyled chrome (shell) in the mock host.
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0320-chrome.cjs [shots-dir]
// OLD_UI=<dir with 0.31.2's ui/> also measures the tab-switch cost there and compares.
'use strict';
const { chromium } = require('playwright');
const path = require('path');
const { openPage, setupShell, check, summary, LOOKS, DEFAULT_SETTINGS, LAYOUT } = require('./lib-0320.cjs');

const SHELL = 'https://shell.krunk.invalid/shell.html';
const SHOTS = process.argv[2] || null;
const ONLY = process.env.ONLY ? process.env.ONLY.split(',') : null;
const run = (name) => !ONLY || ONLY.includes(name);
const PRESET_LOOKS = LOOKS.filter((l) => l.appearance.preset && l.name.toLowerCase() === l.appearance.preset);
const DEFAULT = { name: 'Default', appearance: DEFAULT_SETTINGS.appearance, colors: {} };

// Pixels of the page as [r,g,b] rows: a screenshot decoded by the page itself.
async function pixels(page, clip) {
  const png = (await page.screenshot(clip ? { clip } : {})).toString('base64');
  return page.evaluate(async (b64) => {
    const img = new Image();
    img.src = 'data:image/png;base64,' + b64;
    await img.decode();
    const c = document.createElement('canvas');
    c.width = img.width; c.height = img.height;
    const g = c.getContext('2d');
    g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, img.width, img.height).data;
    return { w: img.width, h: img.height, d: Array.from(d) };
  }, png);
}
const at = (px, x, y) => { const i = (Math.round(y) * px.w + Math.round(x)) * 4; return [px.d[i], px.d[i + 1], px.d[i + 2]]; };
const lum = (c) => { const f = (v) => { v /= 255; return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); }; return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]); };
const contrast = (a, b) => { const x = lum(a), y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
const parseRgba = (s) => { const m = /rgba?\(([\d.]+),\s*([\d.]+),\s*([\d.]+)(?:,\s*([\d.]+))?/.exec(s) || /color\(srgb ([\d.]+) ([\d.]+) ([\d.]+)(?: \/ ([\d.]+))?/.exec(s);
  if (!m) return null; const k = s.startsWith('color(') ? 255 : 1; return [m[1] * k, m[2] * k, m[3] * k, m[4] === undefined ? 1 : Number(m[4])]; };
const over = (fg, bg) => [0, 1, 2].map((i) => fg[i] * fg[3] + bg[i] * (1 - fg[3]));

async function shell(browser, o) {
  const { page, context, errors } = await openPage(browser, SHELL, { viewport: o.viewport || { width: 1100, height: o.compact ? 94 : 104 },
    scale: o.scale || 1, colorScheme: o.theme === 'dark' ? 'dark' : 'light', reducedMotion: o.reducedMotion });
  const look = o.look || DEFAULT;
  const appearance = Object.assign({}, look.appearance, o.compact ? { density: 'compact' } : {}, o.appearance || {});
  await setupShell(page, Object.assign({}, o, { appearance, colors: look.colors, look: undefined }));
  return { page, context, errors };
}

async function testActiveNeverFades(browser) {
  console.log('active tab never fades (every look, light and dark, window focused and not, the active tab marked asleep)');
  let bad = [];
  for (const theme of ['light', 'dark']) {
    for (const look of [DEFAULT].concat(PRESET_LOOKS)) {
      for (const windowActive of [true, false]) {
        const tabs = [1, 2, 3, 4].map((id) => ({ id, title: 'Tab ' + id + ' title', url: 'https://t' + id + '.example/', favicon: '/tab-icon?id=' + id + '&v=1', loading: false, private: false, sleeping: true }));
        const { page, context } = await shell(browser, { theme, look, windowActive, tabs, active: 2 });
        const r = await page.evaluate(() => {
          const a = document.querySelector('.tab.active');
          const o = (n) => Number(getComputedStyle(n).opacity);
          const other = document.querySelector('.tab:not(.active)');
          return { cls: a.className, title: o(a.querySelector('.title')), fav: o(a.querySelector('.favicon')), tab: o(a), color: getComputedStyle(a.querySelector('.title')).color,
            otherTitle: o(other.querySelector('.title')) };
        });
        const alpha = (parseRgba(r.color) || [0, 0, 0, 0])[3];
        if (r.title !== 1 || r.fav !== 1 || r.tab !== 1 || alpha !== 1 || /sleeping/.test(r.cls) || Math.abs(r.otherTitle - 0.55) > 0.01) {
          bad.push(theme + '/' + look.name + '/' + (windowActive ? 'focused' : 'background') + ' ' + JSON.stringify(r));
        }
        await context.close();
      }
    }
  }
  check(bad.length === 0, 'the active tab\'s title and favicon stay at opacity 1 in an opaque colour, never .sleeping; asleep background tabs at .55 (' +
    (2 * 2 * (PRESET_LOOKS.length + 1)) + ' cases)' + (bad.length ? ': ' + bad.slice(0, 3).join(' | ') : ''));
}

// The other tabs' titles and the toolbar's icons against what is really drawn behind them.
async function testContrast(browser) {
  console.log('contrast: inactive tab titles and toolbar icons on every look');
  const fails = [];
  for (const theme of ['light', 'dark']) {
    for (const look of [DEFAULT].concat(PRESET_LOOKS)) {
      const styled = ['gradient', 'glass', 'ombre'].includes(look.appearance.tabStyle);
      for (const windowActive of styled ? [true, false] : [true]) {
        const { page, context } = await shell(browser, { theme, look, windowActive });
        await page.mouse.move(1090, 100);
        await page.waitForTimeout(80);
        const geo = await page.evaluate(() => {
          const rect = (n) => { const r = n.getBoundingClientRect(); return { x: r.left, y: r.top, w: r.width, h: r.height }; };
          const t = document.querySelector('.tab:not(.active):not(.sleeping)');
          const reload = document.getElementById('reload');
          return { tab: rect(t), title: getComputedStyle(t.querySelector('.title')).color, close: rect(t.querySelector('.close')),
            reload: rect(reload), icon: getComputedStyle(reload).color };
        });
        const px = await pixels(page);
        // Behind the title: the tab's left padding and its (hidden) close button's place.
        const bgs = [at(px, geo.tab.x + 4, geo.tab.y + geo.tab.h / 2), at(px, geo.close.x + geo.close.w / 2, geo.close.y + geo.close.h / 2)];
        const t = parseRgba(geo.title);
        const ratio = Math.min.apply(null, bgs.map((b) => contrast(over(t, b), b)));
        const need = windowActive ? 4.5 : 3;
        if (ratio < need) fails.push(theme + '/' + look.name + (windowActive ? '' : ' (window in the background)') + ': tab title ' + ratio.toFixed(2));
        const ib = at(px, geo.reload.x + 2, geo.reload.y + 2);
        const ir = contrast(over(parseRgba(geo.icon), ib), ib);
        if (ir < 3) fails.push(theme + '/' + look.name + ': toolbar icon ' + ir.toFixed(2));
        await context.close();
      }
    }
  }
  check(fails.length === 0, 'inactive tab titles reach 4.5:1 (3:1 in a background window), toolbar icons 3:1, on every look in both themes' + (fails.length ? ': ' + fails.join('; ') : ''));
}

async function testSizes(browser) {
  console.log('sizes: Normal and Compact, UI font 12-16, match core/src/layout.rs');
  for (const compact of [false, true]) {
    for (const font of [12, 13, 16]) {
      const { page, context } = await shell(browser, { theme: 'light', compact, appearance: { uiFontPx: font } });
      const m = await page.evaluate(() => {
        const h = (id) => document.getElementById(id).getBoundingClientRect().height;
        const r = (n) => n.getBoundingClientRect();
        const tbs = Array.from(document.querySelectorAll('#toolbar > .tb, #ext-actions .tb')).filter((n) => n.offsetParent && !n.classList.contains('small'))
          .map((n) => [Math.round(r(n).width), Math.round(r(n).height), getComputedStyle(n).borderRadius]);
        const tab = document.querySelector('.tab.active');
        const inside = (child, box) => { const c = r(child), b = r(box); return c.top >= b.top - 0.5 && c.bottom <= b.bottom + 0.5; };
        const titleFits = Array.from(document.querySelectorAll('.tab .title')).every((t) => inside(t, t.closest('.tab')) && t.scrollHeight <= t.clientHeight + 1);
        const addr = document.getElementById('address');
        const bm = Array.from(document.querySelectorAll('.bm:not(.overflowed)'));
        return { strip: h('tabstrip'), bar: h('toolbar'), bm: h('bookmarks-bar'), tab: r(tab).height, omni: h('omnibox'), tbs,
          fav: r(tab.querySelector('.favicon')).width, close: Math.round(r(tab.querySelector('.close')).width),
          titleFits, addrFits: inside(addr, document.getElementById('omnibox')) && addr.scrollHeight <= addr.clientHeight + 1,
          bmFits: bm.every((n) => inside(n, document.getElementById('bookmarks-bar')) && Array.from(n.querySelectorAll('span')).every((s) => inside(s, n))) };
      });
      const want = compact ? { strip: 32, bar: 36, bm: LAYOUT.barCompact, tab: 28, omni: 28, btn: 28, close: 18 } : { strip: 36, bar: 40, bm: LAYOUT.bar, tab: 32, omni: 32, btn: 32, close: 20 };
      const name = (compact ? 'Compact' : 'Normal') + ' ' + font + ' px';
      check(m.strip + m.bar === (compact ? LAYOUT.shellCompact : LAYOUT.shell) && m.bm === want.bm && m.strip === want.strip && m.tab === want.tab && m.omni === want.omni,
        name + ': strip ' + m.strip + ' + toolbar ' + m.bar + ' = layout.rs, bookmarks bar ' + m.bm + ', tab ' + m.tab + ', address field ' + m.omni);
      check(m.tbs.length >= 5 && m.tbs.every((b) => b[1] === want.btn && b[0] >= want.btn && b[2] === want.btn / 2 + 'px'),
        name + ': every toolbar button ' + want.btn + ' px, round (' + JSON.stringify(m.tbs) + ')');
      check(m.fav === 16 && m.close === want.close, name + ': favicon 16, close button ' + want.close);
      check(m.titleFits && m.addrFits && m.bmFits, name + ': nothing clipped (tab titles, address, bookmark chips)');
      if (SHOTS && compact && font === 16) await page.screenshot({ path: path.join(SHOTS, 'chrome-compact-16px.png') });
      await context.close();
    }
  }
}

async function testTabStates(browser) {
  console.log('tab states: close button, separators, hover');
  const { page, context } = await shell(browser, { theme: 'light', tabs: [1, 2, 3, 4, 5].map((id) => ({ id, title: 'Tab ' + id, url: 'https://t' + id + '.example/', favicon: '/tab-icon?id=' + id + '&v=1', loading: false, private: false, sleeping: false })), active: 2 });
  await page.mouse.move(1090, 100);
  await page.waitForTimeout(200);
  const st = () => page.evaluate(() => Array.from(document.querySelectorAll('.tab')).map((t) => ({
    close: Number(getComputedStyle(t.querySelector('.close')).opacity), sep: Number(getComputedStyle(t, '::before').opacity) })));
  let s = await st();
  check(s[1].close === 1 && s[0].close === 0 && s[3].close === 0, 'the close button shows on the active tab only (' + s.map((x) => x.close).join(',') + ')');
  check(s[0].sep === 0 && s[1].sep === 0 && s[2].sep === 0 && s[3].sep === 1 && s[4].sep === 1, 'no separator at the first tab, at the active tab or right after it (' + s.map((x) => x.sep).join(',') + ')');
  await page.hover('.tab[data-index="3"]');
  await page.waitForTimeout(250);
  s = await st();
  check(s[3].close === 1 && s[3].sep === 0 && s[4].sep === 0, 'hovered: its close button shows, no separator on either side');
  await context.close();
}

async function testMotion(browser) {
  console.log('motion: transform, opacity and widths only; reduced motion');
  const { page, context } = await shell(browser, { theme: 'light' });
  const props = await page.evaluate(() => {
    const t = document.querySelector('.tab');
    return [getComputedStyle(t).transitionProperty, getComputedStyle(t, '::after').transitionProperty, getComputedStyle(t.querySelector('.close')).transitionProperty];
  });
  // 0.34.0: and the tabs' widths (flex-basis, padding): the row eases them (shell.js rowAnimate).
  check(props.every((p) => p.split(',').map((x) => x.trim()).every((x) => ['opacity', 'transform', 'flex-basis', 'padding'].includes(x))), 'tabs animate only opacity, transform and their widths (' + props.join(' | ') + ')');
  const dur = await page.evaluate(() => getComputedStyle(document.querySelector('.tab')).transitionDuration);
  check(dur.split(',').every((d) => { const ms = parseFloat(d) * 1000; return ms >= 120 && ms <= 180; }), 'durations 120-180 ms (' + dur + ')');
  // A new tab: the others slide (inline transform during the slide), then nothing is left over.
  const before = (await page.evaluate(() => window.__host.sent.filter((m) => m.cmd === 'hitMap').length));
  await page.click('#newtab');
  await page.waitForSelector('.tab.opening', { state: 'detached', timeout: 2000 });
  await page.waitForTimeout(300);
  const after = await page.evaluate(() => ({ n: document.querySelectorAll('.tab').length, left: Array.from(document.querySelectorAll('.tab')).filter((t) => t.style.transform).length,
    maps: window.__host.sent.filter((m) => m.cmd === 'hitMap').length }));
  check(after.n === 5 && after.left === 0, 'a new tab opens; no transform left on any tab after the slide');
  check(after.maps > before, 'the host gets a new hit map after a tab opens');
  await page.click('.tab.active .close');
  await page.waitForTimeout(400);
  const closed = await page.evaluate(() => ({ n: document.querySelectorAll('.tab').length, closing: document.querySelectorAll('.tab.closing').length,
    maps: window.__host.sent.filter((m) => m.cmd === 'hitMap').length }));
  check(closed.n === 4 && closed.closing === 0, 'a closed tab fades out and is gone');
  check(closed.maps > after.maps, 'the host gets a new hit map after a tab closes');
  await page.setViewportSize({ width: 700, height: 104 });
  await page.waitForTimeout(200);
  check((await page.evaluate(() => window.__host.sent.filter((m) => m.cmd === 'hitMap').length)) > closed.maps, 'the host gets a new hit map after a resize');
  // The address field's focus ring in the accent colour.
  await page.focus('#address');
  await page.waitForTimeout(250);
  const ring = await page.evaluate(() => ({ shadow: getComputedStyle(document.getElementById('omnibox')).boxShadow, accent: getComputedStyle(document.documentElement).getPropertyValue('--accent').trim() }));
  check(/rgb\(37, 99, 235\) 0px 0px 0px 2px/.test(ring.shadow), 'focused address field: a 2 px ring in the accent colour (' + ring.shadow + ')');
  await context.close();
  const rm = await shell(browser, { theme: 'light', reducedMotion: 'reduce' });
  const rmd = await rm.page.evaluate(() => [getComputedStyle(document.querySelector('.tab')).transitionDuration, getComputedStyle(document.querySelector('.tab'), '::after').transitionDuration]);
  check(rmd.every((d) => d.split(',').every((x) => parseFloat(x) === 0)), 'prefers-reduced-motion: no tab transitions (' + rmd.join(' | ') + ')');
  await rm.context.close();
}

async function testBookmarks(browser) {
  console.log('bookmarks bar: chips, folder chevrons, » overflow');
  const { page, context } = await shell(browser, { theme: 'light', viewport: { width: 640, height: 104 }, extraBookmarks: 6 });
  await page.waitForTimeout(200);
  const m = await page.evaluate(() => ({
    h: Array.from(document.querySelectorAll('.bm:not(.overflowed)')).map((n) => n.getBoundingClientRect().height),
    chev: document.querySelectorAll('.bm.folder .chev').length, folders: document.querySelectorAll('.bm.folder').length,
    more: !document.getElementById('bm-more').hidden, moreIcon: !!document.querySelector('#bm-more svg use[href="#i-chevrons-right"]'),
    moreH: document.getElementById('bm-more').getBoundingClientRect().height, radius: getComputedStyle(document.querySelector('.bm')).borderRadius }));
  check(m.h.every((x) => x === 24) && m.radius === '6px', 'bookmark chips are 24 px high, 6 px corners');
  check(m.folders === 2 && m.chev === 2, 'folders show a chevron');
  check(m.more && m.moreIcon && m.moreH === 24, 'what does not fit goes behind a 24 px » chip');
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, 'chrome-bookmarks-overflow.png') });
  await context.close();
}

// No seam between the active tab and the toolbar at fractional scales (the masked feet).
async function testSeams(browser) {
  console.log('seams: the active tab joins the toolbar at 125, 150 and 250 %');
  for (const scale of [1.25, 1.5, 2.5]) {
    for (const theme of ['light', 'dark']) {
      const { page, context } = await shell(browser, { theme, scale });
      const g = await page.evaluate(() => { const r = document.querySelector('.tab.active').getBoundingClientRect(), b = document.getElementById('toolbar').getBoundingClientRect();
        return { x: r.left, w: r.width, bottom: r.bottom, barTop: b.top }; });
      const px = await pixels(page);
      const s = scale;
      const want = at(px, (g.x + 20) * s, (g.barTop + 3) * s);
      const rows = [];
      for (let dy = -3; dy <= 3; dy++) {
        const y = g.bottom * s + dy;
        for (const x of [g.x + 4, g.x + g.w / 2, g.x + g.w - 4]) rows.push(at(px, x * s, y));
      }
      const worst = Math.max.apply(null, rows.map((c) => Math.max(Math.abs(c[0] - want[0]), Math.abs(c[1] - want[1]), Math.abs(c[2] - want[2]))));
      check(worst <= 3, Math.round(s * 100) + ' % ' + theme + ': no line between the active tab and the toolbar (max difference ' + worst + ')');
      if (SHOTS && theme === 'light' && (s === 1.5 || s === 2.5)) await page.screenshot({ path: path.join(SHOTS, 'chrome-dsf-' + s + '.png') });
      await context.close();
    }
  }
}

// Tab switch cost: 100 tabs, 40 activations (the host's `tabs` message), main-thread time.
async function switchCost(browser, uiRoot) {
  const lib = require('./lib-0320.cjs');
  const { page, context } = await (async () => {
    if (!uiRoot) return shell(browser, { theme: 'light' });
    const context = await browser.newContext({ viewport: { width: 1100, height: 104 } });
    const fs = require('fs');
    await context.route('**/*', (r) => r.abort());
    await context.route('https://shell.krunk.invalid/**', async (r) => {
      const p = new URL(r.request().url()).pathname.replace(/^\//, '');
      const file = p.startsWith('shared/') ? path.join(uiRoot, p) : path.join(uiRoot, 'shell', p);
      if (!fs.existsSync(file)) return r.fulfill({ status: 404, body: '' });
      await r.fulfill({ status: 200, headers: { 'content-type': { html: 'text/html', css: 'text/css', js: 'text/javascript' }[file.split('.').pop()] || 'image/svg+xml' }, body: fs.readFileSync(file) });
    });
    await context.addInitScript({ path: path.join(__dirname, 'mock-host.js') });
    const page = await context.newPage();
    await page.goto(SHELL);
    await lib.setupShell(page, { theme: 'light', bar: false });
    return { page, context };
  })();
  const ms = await page.evaluate(async () => {
    const h = window.__host;
    h.state.tabs = Array.from({ length: 100 }, (_, i) => ({ id: i + 1, title: 'A page title of ordinary length ' + i, url: 'https://s' + i + '.example/', favicon: '/tab-icon?id=' + (i + 1) + '&v=1', loading: false, private: false, sleeping: false }));
    h.state.active = 1; h.tabsEvent();
    await new Promise((r) => setTimeout(r, 500));
    let total = 0;
    for (let k = 0; k < 40; k++) {
      h.state.active = 1 + ((k * 7) % 100);
      const t0 = performance.now();
      await new Promise((r) => { h.tabsEvent(); setTimeout(r, 0); });
      await new Promise((r) => setTimeout(r, 0));
      await new Promise((r) => requestAnimationFrame(() => r()));
      total += performance.now() - t0;
    }
    return total / 40;
  });
  await context.close();
  return ms;
}
async function testSwitchCost(browser) {
  console.log('tab switch cost with 100 tabs');
  const now = await switchCost(browser, null);
  if (!process.env.OLD_UI) { check(now < 50, 'a tab switch renders in ' + now.toFixed(1) + ' ms (no 0.31.2 baseline given)'); return; }
  const old = await switchCost(browser, process.env.OLD_UI);
  check(now <= old * 1.25 + 2, 'a tab switch costs no more than in 0.31.2 (' + now.toFixed(1) + ' ms, was ' + old.toFixed(1) + ' ms)');
}

(async () => {
  const browser = await chromium.launch();
  if (run('active')) await testActiveNeverFades(browser);
  if (run('contrast')) await testContrast(browser);
  if (run('sizes')) await testSizes(browser);
  if (run('states')) await testTabStates(browser);
  if (run('motion')) await testMotion(browser);
  if (run('bookmarks')) await testBookmarks(browser);
  if (run('seams')) await testSeams(browser);
  if (run('switch')) await testSwitchCost(browser);
  await browser.close();
  process.exit(summary() ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
