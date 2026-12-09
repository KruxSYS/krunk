// Krunk 0.35.0: related sites' logins in the login dropdown (mock host).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0350-passwords.cjs
// A related site's login (Apple's shared-credentials list; the host marks it `related`) is its
// own labelled row, "Saved for <host> · related site", after the site's own rows; picking it
// sends the usual suggestPick (the host fills it only then). Core has the matching rules.
'use strict';
const { chromium } = require('playwright');
const { openPage, check, summary } = require('./lib-0320.cjs');

const POPUP = 'https://shell.krunk.invalid/popup.html';

async function testRelatedRow(browser) {
  console.log('0.35.0: a related site\'s login in the dropdown');
  const { page, context, errors } = await openPage(browser, POPUP, { viewport: { width: 340, height: 236 } });
  await page.waitForFunction(() => window.__host);
  await page.evaluate(() => window.__host.emit({ event: 'popup', content: { kind: 'suggest', tabId: 9, frameId: 'frame-7', origin: 'https://themeforest.net', locked: false, entries: [
    { id: 'e1', username: 'forum-user', host: 'forum.themeforest.net' },
    { id: 'e2', username: 'env-user', host: 'envato.com', related: true },
  ] } }));
  await page.waitForSelector('.suggest');
  const rows = await page.$$eval('.suggest', (ns) => ns.map((n) => ({ cls: n.className, user: n.querySelector('.user').textContent, host: (n.querySelector('.host') || {}).textContent })));
  check(rows.length === 2, 'two rows (' + rows.length + ')');
  check(rows[0].host === 'forum.themeforest.net' && !/related/.test(rows[0].cls), 'the site\'s own domain row shows its host only (' + JSON.stringify(rows[0]) + ')');
  check(rows[1].user === 'env-user' && rows[1].host === 'Saved for envato.com · related site' && /\brelated\b/.test(rows[1].cls),
    'the related row: user name and "Saved for envato.com · related site" (' + JSON.stringify(rows[1]) + ')');
  // The host sizes the dropdown (app/src/browser/suggest.rs list_height): two-line rows (a host,
  // a related site, a generated password) are ROW2_CSS high, one-line rows ROW_CSS. Found on the
  // VM (0.35.0): with every row counted as one line, the second line was cut off.
  const sizes = await page.evaluate(() => ({
    rows: [...document.querySelectorAll('.suggest')].map((n) => n.getBoundingClientRect().height),
    content: document.getElementById('root').scrollHeight,
  }));
  console.log('  row heights ' + JSON.stringify(sizes));
  const hostHeight = 2 * 48 + 56; // two two-line rows + the foot (ROW2_CSS, FOOT_CSS)
  check(sizes.rows.every((h) => h <= 48) && sizes.content + 2 <= hostHeight, 'both two-line rows fit the height the host gives (' + (sizes.content + 2) + ' <= ' + hostHeight + ')');
  await page.locator('.suggest.related').click();
  const pick = await page.evaluate(() => window.__host.sent.filter((m) => m.cmd === 'suggestPick').pop());
  check(pick && pick.entryId === 'e2' && pick.tabId === 9 && pick.frameId === 'frame-7', 'picking it sends suggestPick{entryId:"e2"} (' + JSON.stringify(pick) + ')');
  check(errors.length === 0, 'no page errors (' + errors.join(' | ') + ')');
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  await testRelatedRow(browser);
  await browser.close();
  process.exit(summary() ? 1 : 0);
})();
