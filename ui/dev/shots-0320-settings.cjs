// Krunk 0.32.0 design shots of Settings → Appearance (mock host; not a test).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/shots-0320-settings.cjs <out-dir>
'use strict';
const { chromium } = require('playwright');
const path = require('path');
const fs = require('fs');
const { openPage, settingsMockSource } = require('./lib-0320.cjs');
const OUT = process.argv[2] || '/tmp/shots-0320';
fs.mkdirSync(OUT, { recursive: true });

(async () => {
  const browser = await chromium.launch();
  for (const theme of ['light', 'dark']) {
    const { page, context, errors } = await openPage(browser, 'https://krunk.invalid/settings.html#appearance',
      { viewport: { width: 1100, height: 2200 }, colorScheme: theme, setupSource: settingsMockSource() });
    await page.waitForSelector('.preset-card');
    await page.waitForTimeout(400);
    await page.screenshot({ path: path.join(OUT, 'appearance-' + theme + '.png'), fullPage: true });
    // A style, then an edit: "Custom (based on Sunset)".
    await page.click('.preset-card[data-preset="sunset"]');
    await page.waitForFunction(() => window.__settings.settings.appearance.preset === 'sunset');
    await page.waitForTimeout(300);
    await page.screenshot({ path: path.join(OUT, 'appearance-sunset-' + theme + '.png'), clip: { x: 0, y: 0, width: 1100, height: 900 } });
    await page.click('.row:has([data-key="appearance.accent"]) .swatch[data-color="#16a34a"]');
    await page.waitForFunction(() => window.__settings.settings.appearance.accent === '#16a34a');
    await page.waitForTimeout(300);
    await page.screenshot({ path: path.join(OUT, 'appearance-custom-' + theme + '.png'), clip: { x: 0, y: 0, width: 1100, height: 1500 } });
    console.log(theme + ': status "' + await page.textContent('#look-status') + '", errors: ' + (errors.join(' | ') || 'none'));
    await context.close();
  }
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
