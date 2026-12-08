// Krunk 0.34.0 probe: mid-drag shots of the tab strip per look (mock host; not a test).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/probe-0340-drag.cjs <out-dir> [look,...]
'use strict';
const { chromium } = require('playwright');
const path = require('path');
const { openPage, setupShell, LOOKS, DEFAULT_SETTINGS } = require('./lib-0320.cjs');
const OUT = process.argv[2] || '/tmp/probe-0340';
const WANT = (process.argv[3] || 'Default,Mono,Glass,Ocean').split(',');
(async () => {
  const browser = await chromium.launch();
  const looks = [{ name: 'Default', appearance: DEFAULT_SETTINGS.appearance, colors: {} }].concat(LOOKS);
  for (const name of WANT) {
    const l = looks.find((x) => x.name === name);
    const { page, context, errors } = await openPage(browser, 'https://shell.krunk.invalid/shell.html', { viewport: { width: 900, height: 104 }, scale: 1, colorScheme: 'light' });
    await setupShell(page, { appearance: Object.assign({}, DEFAULT_SETTINGS.appearance, l.appearance), colors: l.colors || {}, active: 2 });
    const r = await page.evaluate(() => { const t = document.querySelectorAll('#tabs .tab')[0].getBoundingClientRect(); return { x: t.left + 60, y: t.top + t.height / 2, w: t.width }; });
    await page.mouse.move(r.x, r.y); await page.mouse.down();
    for (let i = 1; i <= 10; i++) await page.mouse.move(r.x + i * r.w * 0.065, r.y);
    await page.waitForTimeout(250);
    await page.screenshot({ path: path.join(OUT, 'drag-' + name + '.png'), clip: { x: 0, y: 0, width: 900, height: 40 } });
    await page.mouse.up();
    if (errors.length) console.log(name, errors.join(' | '));
    await context.close();
  }
  await browser.close();
})();
