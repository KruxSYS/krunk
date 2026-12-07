// Krunk 0.32.0: Krunk's own pages keep the theme's background (Default/Light/Dark) whatever the
// browser chrome looks like: a custom background colour, a preset, a gradient. Only the accent
// reaches them. (The host sends pages ThemeColors::for_pages, core/src/color.rs, tested there;
// this checks the pages themselves ignore a background even if one arrives.)
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0320-pages-bg.cjs
'use strict';
const { chromium } = require('playwright');
const { openPage, check, summary, look, settingsMockSource } = require('./lib-0320.cjs');

const PAGES = ['settings', 'history', 'downloads', 'newtab', 'cert-error', 'extensions', 'about', 'bookmarks'];
const BG = { light: 'rgb(243, 244, 246)', dark: 'rgb(31, 32, 35)' };
const sunset = look('sunset');
// What a 0.31 host sent pages: the chrome's colours, the custom background among them.
const CHROME_LOOKS = [
  { name: 'custom background', accent: '#db2777', colors: { accent: '#db2777', accentFg: '#ffffff', background: '#ff0000', backgroundFg: '#ffffff', toolbar: '#0f172a', toolbarFg: '#ffffff', strip: '#7c2d12', stripFg: '#ffffff' } },
  { name: 'Sunset preset with a background', accent: '', colors: Object.assign({}, sunset.colors, { background: '#0b1220', backgroundFg: '#ffffff' }) },
  { name: 'gradient', accent: '#16a34a', colors: { accent: '#16a34a', accentFg: '#ffffff', background: '#111827', backgroundFg: '#ffffff', gradient: { stops: ['#ff0000', '#0000ff'], fg: '#ffffff', ombreFg: '#ffffff', ombreVeil: 22 } } },
];

(async () => {
  const browser = await chromium.launch();
  for (const name of PAGES) {
    console.log('krunk://' + name);
    for (const scheme of ['light', 'dark']) {
      const { page, context } = await openPage(browser, 'https://krunk.invalid/' + name + '.html', { viewport: { width: 900, height: 600 }, colorScheme: scheme,
        setupSource: name === 'settings' ? settingsMockSource() : undefined });
      await page.waitForLoadState('load');
      // The page's own background: the body's, or the canvas (html) where the body is transparent
      // (the new tab page paints its own picture or colour over it, an NTP setting).
      const bg = () => page.evaluate(() => { const b = getComputedStyle(document.body).backgroundColor;
        return b === 'rgba(0, 0, 0, 0)' ? getComputedStyle(document.documentElement).backgroundColor : b; });
      const results = [];
      for (const theme of ['light', 'dark', 'system']) {
        for (const l of CHROME_LOOKS) {
          await page.evaluate((m) => window.__host.emit(m), { event: 'theme', theme, accent: l.accent, uiFontPx: 13, colors: l.colors });
          await page.waitForTimeout(40);
          const want = theme === 'system' ? BG[scheme] : BG[theme];
          const got = await bg();
          const accent = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim());
          results.push({ ok: got === want && (!l.colors.accent || accent === l.colors.accent), theme, look: l.name, got, accent });
        }
      }
      const bad = results.filter((r) => !r.ok);
      check(bad.length === 0, name + ' (system ' + scheme + '): the background follows Light/Dark/Default only, the accent comes through' +
        (bad.length ? ' — ' + bad.map((r) => r.theme + '/' + r.look + ': ' + r.got + ' accent ' + r.accent).join('; ') : ''));
      await context.close();
    }
  }
  await browser.close();
  process.exit(summary() ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
