// W-1 (audit 2026-11): a Krunk's website sign-in link shows whose account it is and waits for
// Continue. Staging only (PUBLIC_BASE_URL=https://krunk.test).
//   NODE_PATH=... node server/e2e/websignin-prompt.cjs http://dind:10017 <seed state.json> <shots dir>
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const [UPSTREAM, STATE, OUT] = process.argv.slice(2);
const BASE = 'https://krunk.test';
let fails = 0;
const ok = (c, what) => { console.log((c ? 'ok   ' : 'FAIL ') + what); if (!c) fails++; };
async function dev(p, body, bearer) {
  const r = await fetch(`${UPSTREAM}/api/v1/${p}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'user-agent': 'Krunk/0.30.2 (e2e)', ...(bearer ? { authorization: `Bearer ${bearer}` } : {}) },
    body: JSON.stringify(body),
  });
  return { status: r.status, body: await r.json().catch(() => null) };
}
(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const st = JSON.parse(fs.readFileSync(STATE, 'utf8'));
  const rf = await dev('token/refresh', { refresh_token: st.refresh_kept });
  ok(rf.status === 200, `device refresh (${rf.status})`);
  st.refresh_kept = rf.body.refresh_token;
  fs.writeFileSync(STATE, JSON.stringify(st));
  const c = await dev('device/web-sign-in', {}, rf.body.access_token);
  ok(c.status === 200 && c.body.code, 'device/web-sign-in gives a code');
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ viewport: { width: 1000, height: 800 } });
  await ctx.route(`${BASE}/**`, async (route) => {
    const u = new URL(route.request().url());
    await route.fulfill({ response: await route.fetch({ url: UPSTREAM + u.pathname + u.search, maxRedirects: 0 }) });
  });
  const page = await ctx.newPage();
  await page.goto(`${BASE}/account/login?auto=${c.body.code}`);
  await page.waitForSelector('#auto:not([hidden])');
  ok((await page.textContent('#auto-email')) === st.email, 'the prompt names the account');
  ok(!page.url().includes('auto='), 'the code left the address bar');
  ok((await ctx.cookies()).every((k) => k.name !== '__Host-krunk_session'), 'not signed in before Continue');
  await page.screenshot({ path: path.join(OUT, '01-websignin-prompt.png'), fullPage: true });
  await page.click('#auto-go');
  await page.waitForURL(/\/account\/$/);
  await page.waitForSelector('#overview:not([hidden])');
  ok((await page.textContent('#me-email')) === st.email, 'Continue signs in to that account');
  await page.screenshot({ path: path.join(OUT, '02-websignin-signed-in.png'), fullPage: true });
  // "Use another account" leaves the browser signed out with the form.
  const c2 = await dev('device/web-sign-in', {}, rf.body.access_token);
  const p2 = await (await browser.newContext()).newPage();
  await p2.context().route(`${BASE}/**`, async (route) => {
    const u = new URL(route.request().url());
    await route.fulfill({ response: await route.fetch({ url: UPSTREAM + u.pathname + u.search, maxRedirects: 0 }) });
  });
  await p2.goto(`${BASE}/account/login?auto=${c2.body.code}`);
  await p2.waitForSelector('#auto:not([hidden])');
  await p2.click('#auto-no');
  await p2.waitForSelector('#form:not([hidden])');
  ok((await p2.context().cookies()).every((k) => k.name !== '__Host-krunk_session'), '"Use another account": still signed out, form shown');
  await browser.close();
  console.log(fails ? `${fails} problem(s)` : 'all ok');
  process.exit(fails ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
