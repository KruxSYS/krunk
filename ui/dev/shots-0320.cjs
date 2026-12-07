// Krunk 0.32.0 design shots of the new chrome (mock host; not a test).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/shots-0320.cjs <out-dir> [which,...]
// which: light, dark, private, sunset, compact, states, presets (default: all).
'use strict';
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const { openPage, setupShell, look, LOOKS, DEFAULT_SETTINGS } = require('./lib-0320.cjs');

const OUT = process.argv[2] || '/tmp/shots-0320';
const ONLY = process.argv[3] ? process.argv[3].split(',') : null;
const want = (k) => !ONLY || ONLY.includes(k);
fs.mkdirSync(OUT, { recursive: true });
const SHELL = 'https://shell.krunk.invalid/shell.html';
const W = 1100;

async function shellShot(browser, name, o) {
  const h = (o.compact ? 68 + 26 : 76 + 28);
  const { page, context, errors } = await openPage(browser, SHELL, { viewport: { width: o.width || W, height: h }, scale: o.scale || 1, colorScheme: o.theme === 'dark' ? 'dark' : 'light' });
  const a = Object.assign({}, DEFAULT_SETTINGS.appearance, o.appearance || {}, o.compact ? { density: 'compact' } : {});
  const { act, ...plain } = o;
  await setupShell(page, Object.assign({}, plain, { appearance: a, colors: o.colors || {} }));
  if (act) await act(page);
  const file = path.join(OUT, name + '.png');
  await page.screenshot({ path: file });
  if (errors.length) console.log(name + ' errors: ' + errors.join(' | '));
  await context.close();
  console.log('shot ' + file);
  return file;
}

(async () => {
  const browser = await chromium.launch();
  if (want('light')) await shellShot(browser, 'chrome-light', { theme: 'light' });
  if (want('dark')) await shellShot(browser, 'chrome-dark', { theme: 'dark' });
  if (want('private')) {
    for (const theme of ['light', 'dark']) {
      await shellShot(browser, 'chrome-private-' + theme, { theme, active: 5, privateNav: true, url: 'https://private.example/account',
        tabs: [
          { id: 1, title: 'Inbox – Mail', url: 'https://mail.example/', favicon: '/tab-icon?id=1&v=1', loading: false, private: false, sleeping: false },
          { id: 2, title: 'Krunk – a fast, private browser', url: 'https://kruxsys.com/', favicon: '/tab-icon?id=2&v=1', loading: false, private: false, sleeping: false },
          { id: 4, title: 'Private search', url: 'https://search.example/', favicon: '/tab-icon?id=4&v=1', loading: false, private: true, sleeping: false },
          { id: 5, title: 'Private account page', url: 'https://private.example/account', favicon: '/tab-icon?id=5&v=1', loading: false, private: true, sleeping: false },
        ], colors: look('Classic').colors });
    }
  }
  if (want('sunset')) {
    const l = look('sunset');
    for (const theme of ['light', 'dark']) await shellShot(browser, 'chrome-sunset-' + theme, { theme, appearance: l.appearance, colors: l.colors });
  }
  if (want('compact')) {
    await shellShot(browser, 'chrome-compact-light', { theme: 'light', compact: true });
    await shellShot(browser, 'chrome-compact-dark', { theme: 'dark', compact: true });
  }
  if (want('states')) {
    // Hover on an inactive tab, the address field focused, the window in the background.
    await shellShot(browser, 'chrome-states-light', { theme: 'light', zoom: 1.25, act: async (page) => {
      await page.hover('.tab[data-index="0"]');
      await page.focus('#address');
      await page.waitForTimeout(300);
    } });
    await shellShot(browser, 'chrome-inactive-dark', { theme: 'dark', windowActive: false });
    await shellShot(browser, 'chrome-narrow-light', { theme: 'light', width: 520 });
  }
  if (want('glass')) {
    const l = look('glass');
    for (const theme of ['light', 'dark']) await shellShot(browser, 'chrome-glass-' + theme, { theme, appearance: l.appearance, colors: l.colors });
  }
  if (want('shapes')) {
    // Tab shape x active highlight (and the glow), light theme.
    const files = [];
    for (const shape of ['rounded', 'square', 'pill']) {
      for (const hl of ['fill', 'underline', 'outline', 'none']) {
        for (const glow of [false, true]) {
          files.push(await shellShot(browser, 's-' + shape + '-' + hl + (glow ? '-glow' : ''), { theme: 'light', width: 620, bar: false,
            appearance: { tabShape: shape, activeHighlight: hl, accentGlow: glow } }));
        }
      }
    }
    const rows = [];
    for (let i = 0; i < files.length; i += 2) {
      const f = path.join(OUT, 'row-' + i + '.png');
      execFileSync('convert', [files[i], files[i + 1], '+append', f]);
      rows.push(f);
    }
    execFileSync('convert', rows.concat(['-append', path.join(OUT, 'chrome-shapes-highlights-sheet.png')]));
    files.concat(rows).forEach((f) => fs.unlinkSync(f));
    console.log('shot ' + path.join(OUT, 'chrome-shapes-highlights-sheet.png') + ' (rows: rounded, square, pill x fill, underline, outline, none; right column with glow)');
  }
  if (want('presets')) {
    const files = [];
    for (const theme of ['light', 'dark']) {
      for (const l of LOOKS.filter((x) => x.appearance.preset && x.name.toLowerCase() === x.appearance.preset)) {
        files.push(await shellShot(browser, 'p-' + theme + '-' + l.appearance.preset, { theme, appearance: l.appearance, colors: l.colors, width: 760 }));
      }
    }
    const half = files.length / 2;
    const col = (fs_) => { const f = path.join(OUT, 'col-' + files.indexOf(fs_[0]) + '.png'); execFileSync('convert', fs_.concat(['-append', f])); return f; };
    const left = col(files.slice(0, half)), right = col(files.slice(half));
    execFileSync('convert', [left, right, '+append', '-resize', '1400x', path.join(OUT, 'chrome-presets-sheet.png')]);
    files.concat([left, right]).forEach((f) => fs.unlinkSync(f));
    console.log('shot ' + path.join(OUT, 'chrome-presets-sheet.png'));
  }
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
