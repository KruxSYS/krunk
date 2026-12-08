// Krunk 0.34.0: tab dragging and closing flow in the shell (mock host).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0340-tabs.cjs
// a  a dragged tab is opaque in every look (the tabs it passes never show through it)
// b  closing with the mouse: the closed tab shrinks away, nothing overlaps it, "+" and the next
//    tabs move smoothly; leaving the strip eases the widths (no jump)
// c  closing with the keyboard and opening a tab ease the widths; no row overflow meanwhile
// d  a drop still reorders; grabbing the dropped tab again is no double press (no duplicate)
'use strict';
const { chromium } = require('playwright');
const { openPage, setupShell, check, summary, LOOKS, DEFAULT_SETTINGS } = require('./lib-0320.cjs');

const SHELL = 'https://shell.krunk.invalid/shell.html';
const DEFAULT = { name: 'Default', appearance: DEFAULT_SETTINGS.appearance, colors: {} };
const PRESETS = LOOKS.filter((l) => l.appearance.preset && l.name.toLowerCase() === l.appearance.preset);
const tabs = (n) => Array.from({ length: n }, (_, i) => ({ id: i + 1, title: 'Tab number ' + (i + 1) + ' with a long title', url: 'https://t' + (i + 1) + '.example/',
  favicon: '/tab-icon?id=' + (i + 1) + '&v=1', loading: false, private: false, sleeping: false }));

async function shell(browser, o) {
  const { page, context, errors } = await openPage(browser, SHELL, { viewport: { width: o.width || 1100, height: 104 }, scale: 1, colorScheme: 'light' });
  const look = o.look || DEFAULT;
  await setupShell(page, { appearance: Object.assign({}, DEFAULT_SETTINGS.appearance, look.appearance), colors: look.colors || {}, tabs: o.tabs, active: o.active || 1 });
  return { page, context, errors };
}
// Per animation frame for `ms`: the tabs' rects (closing ones too) and "+".
function sampler(page, ms) {
  return page.evaluate((ms) => new Promise((done) => {
    const out = [];
    const t0 = performance.now();
    (function frame() {
      const box = document.getElementById('tabs');
      out.push({ t: performance.now() - t0, over: box.scrollWidth - box.clientWidth,
        tabs: Array.from(box.querySelectorAll('.tab')).map((n) => { const r = n.getBoundingClientRect(); return { id: n.dataset.id, closing: n.classList.contains('closing'), l: r.left, r: r.right, w: r.width }; }),
        plus: document.getElementById('newtab').getBoundingClientRect().left });
      if (performance.now() - t0 < ms) requestAnimationFrame(frame); else done(out);
    })();
  }), ms);
}
const mono = (xs, dir) => xs.every((x, i) => i === 0 || (dir < 0 ? x <= xs[i - 1] + 0.5 : x >= xs[i - 1] - 0.5));
const maxStep = (xs) => xs.reduce((m, x, i) => (i ? Math.max(m, Math.abs(x - xs[i - 1])) : m), 0);

async function testDragOpaque(browser) {
  console.log('a  dragged tab opaque in every look');
  const bad = [];
  for (const look of [DEFAULT].concat(PRESETS)) {
    const { page, context } = await shell(browser, { look, tabs: tabs(4), active: 2, width: 900 });
    const r = await page.evaluate(() => { const t = document.querySelectorAll('#tabs .tab')[1].getBoundingClientRect(); return { x: t.left + 60, y: t.top + t.height / 2, w: t.width }; });
    await page.mouse.move(r.x, r.y); await page.mouse.down();
    // Over the left half of the next tab: not past its centre, so it stays under the dragged one.
    for (let i = 1; i <= 6; i++) await page.mouse.move(r.x + i * r.w * 0.06, r.y);
    await page.waitForTimeout(250);
    const card = await page.evaluate(() => { const n = document.querySelector('#tabs .tab.dragging'); const b = n.getBoundingClientRect(); return { x: Math.ceil(b.left) + 4, y: Math.ceil(b.top) + 4, width: Math.floor(b.width) - 8, height: Math.floor(b.height) - 8 }; });
    const a = await page.screenshot({ clip: card });
    await page.evaluate(() => document.querySelectorAll('#tabs .tab:not(.dragging)').forEach((n) => { n.style.visibility = 'hidden'; }));
    const b = await page.screenshot({ clip: card });
    if (!a.equals(b)) bad.push(look.name);
    await page.mouse.up();
    await context.close();
  }
  check(bad.length === 0, 'the tabs under a dragged tab never show through it (' + (bad.join(', ') || 'all ' + (PRESETS.length + 1) + ' looks') + ')');
}

async function testMouseClose(browser) {
  console.log('b  closing with the mouse, then leaving the strip');
  const { page, context, errors } = await shell(browser, { tabs: tabs(8), active: 3 });
  const x = await page.evaluate(() => { const c = document.querySelectorAll('#tabs .tab')[2].querySelector('.close').getBoundingClientRect(); return { x: c.left + c.width / 2, y: c.top + c.height / 2 }; });
  await page.mouse.move(x.x, x.y);
  const p = sampler(page, 420);
  await page.mouse.click(x.x, x.y);
  const f = await p;
  const closing = f.filter((s) => s.tabs.some((t) => t.closing));
  const next = f.map((s) => s.tabs.find((t) => t.id === '4')).filter(Boolean);
  check(closing.length >= 4, 'the closed tab shrinks over several frames (' + closing.length + ')');
  check(closing.every((s) => { const c = s.tabs.find((t) => t.closing), n = s.tabs.find((t) => t.id === '4'); return c.r <= n.l + 0.5; }), 'the next tab never overlaps the closing one');
  check(mono(next.map((t) => t.l), -1) && maxStep(next.map((t) => t.l)) < 80, 'the next tab slides left smoothly (largest step ' + maxStep(next.map((t) => t.l)).toFixed(1) + ' px)');
  check(mono(f.map((s) => s.plus), -1) && maxStep(f.map((s) => s.plus)) < 80, '"+" follows smoothly (largest step ' + maxStep(f.map((s) => s.plus)).toFixed(1) + ' px)');
  const end = f[f.length - 1];
  check(!end.tabs.some((t) => t.closing) && end.tabs.length === 7, 'the closed tab is gone at the end');
  check(Math.abs(end.tabs[0].w - f[0].tabs[0].w) < 0.5, 'the other tabs keep their widths while the pointer stays');
  const under = await page.evaluate((x) => { const e = document.elementFromPoint(x.x, x.y); return e && e.closest('.close') ? e.closest('.tab').dataset.id : null; }, x);
  check(under === '4', 'the next tab\'s close button is under the pointer (' + under + ')');
  // Leave the strip: the widths ease to their new size.
  const p2 = sampler(page, 400);
  await page.mouse.move(x.x, 100);
  const g = await p2;
  const w = g.map((s) => s.tabs[0].w);
  const mid = w.filter((v) => v > w[0] + 1 && v < w[w.length - 1] - 1).length;
  check(w[w.length - 1] > w[0] + 5 && mono(w, 1) && mid >= 3, 'leaving the strip eases the widths ' + w[0].toFixed(0) + ' -> ' + w[w.length - 1].toFixed(0) + ' (' + mid + ' frames between)');
  check(mono(g.map((s) => s.plus), 1) && maxStep(g.map((s) => s.plus)) < 80, '"+" moves with them');
  check(errors.length === 0, 'no page errors (' + errors.join(' | ') + ')');
  await context.close();
}

async function testKeyboardAndOpen(browser) {
  console.log('c  closing with the keyboard, opening a tab');
  const { page, context, errors } = await shell(browser, { tabs: tabs(9), active: 9 });
  let p = sampler(page, 400);
  await page.evaluate(() => LB.post('closeTab', { id: 9 }));
  let f = await p;
  let w = f.map((s) => s.tabs[0].w);
  check(w[w.length - 1] > w[0] + 5 && mono(w, 1) && w.filter((v) => v > w[0] + 1 && v < w[w.length - 1] - 1).length >= 3, 'a closed tab: the others grow smoothly ' + w[0].toFixed(0) + ' -> ' + w[w.length - 1].toFixed(0));
  check(f.every((s) => s.over <= 3), 'the row never overflows meanwhile (at most ' + Math.max(...f.map((s) => s.over)) + ' px)');
  p = sampler(page, 400);
  await page.evaluate(() => LB.post('newTab', {}));
  f = await p;
  w = f.map((s) => s.tabs[0].w);
  if (process.env.DEBUG) console.log(f.map((s) => s.t.toFixed(0) + ':' + s.over + '/' + s.tabs.map((t) => t.w.toFixed(0)).join(',')).join('\n'));
  const was = new Set(f[0].tabs.map((t) => t.id));
  const newId = (f[f.length - 1].tabs.find((t) => !was.has(t.id)) || {}).id;
  const fresh = f.map((s) => s.tabs.find((t) => t.id === newId)).filter(Boolean).map((t) => t.w);
  check(mono(w, -1) && w[w.length - 1] < w[0] - 5, 'a new tab: the others shrink smoothly ' + w[0].toFixed(0) + ' -> ' + w[w.length - 1].toFixed(0));
  check(fresh.length >= 4 && fresh[0] < fresh[fresh.length - 1] / 2 && mono(fresh, 1), 'the new tab grows in (' + fresh[0].toFixed(0) + ' -> ' + fresh[fresh.length - 1].toFixed(0) + ')');
  check(f.every((s) => s.over <= 3), 'the row never overflows meanwhile (at most ' + Math.max(...f.map((s) => s.over)) + ' px)');
  check(errors.length === 0, 'no page errors (' + errors.join(' | ') + ')');
  await context.close();
}

async function testDropAndRegrab(browser) {
  console.log('d  drop reorders; grabbing the dropped tab again duplicates nothing');
  const { page, context, errors } = await shell(browser, { tabs: tabs(4), active: 1, width: 900 });
  const r = await page.evaluate(() => { const t = document.querySelectorAll('#tabs .tab')[0].getBoundingClientRect(); return { x: t.left + 40, y: t.top + t.height / 2, w: t.width }; });
  await page.mouse.move(r.x, r.y); await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(r.x + i * r.w * 0.15, r.y);
  await page.mouse.up();
  await page.waitForTimeout(80);
  const x2 = r.x + 12 * r.w * 0.15;
  await page.mouse.move(x2, r.y); await page.mouse.down();
  for (let i = 1; i <= 4; i++) await page.mouse.move(x2 - i * 10, r.y);
  await page.mouse.up();
  await page.waitForTimeout(500);
  const sent = await page.evaluate(() => window.__host.sent.filter((m) => m.cmd !== 'hitMap').map((m) => m.cmd + (m.index !== undefined ? ':' + m.index : '')));
  if (process.env.DEBUG) console.log(sent.join(' '));
  const order = await page.evaluate(() => Array.from(document.querySelectorAll('#tabs .tab')).map((n) => n.dataset.id).join(','));
  check(order === '2,3,1,4', 'the dropped tab took its new place (' + order + ')');
  check(!sent.some((m) => /duplicateTab/.test(m)), 'no duplicate from grabbing it again (' + sent.filter((m) => /Tab/.test(m)).join(' ') + ')');
  check(errors.length === 0, 'no page errors (' + errors.join(' | ') + ')');
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  const ONLY = process.env.ONLY ? process.env.ONLY.split(',') : null;
  for (const [k, fn] of [['a', testDragOpaque], ['b', testMouseClose], ['c', testKeyboardAndOpen], ['d', testDropAndRegrab]]) {
    if (!ONLY || ONLY.includes(k)) await fn(browser);
  }
  await browser.close();
  process.exit(summary() ? 1 : 0);
})();
