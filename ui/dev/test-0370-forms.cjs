// 0.37.0: the login script (ui/inject/login.js) against forms in open shadow roots, forms
// without a <form>, sign-up forms, address forms (autocomplete tokens and English/German
// names) and a page without forms. The script runs as the renderer runs it: before the page's
// own scripts, with a mock `__lbHost` that records what it would send to Krunk.
//
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0370-forms.cjs
'use strict';
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');

const LOGIN_JS = fs.readFileSync(path.resolve(__dirname, '../inject/login.js'), 'utf8');
const HOST = `(() => {
  const listeners = [];
  window.__sent = [];
  Object.defineProperty(window, '__lbHost', { value: {
    postMessage(m) { window.__sent.push(JSON.parse(JSON.stringify(m))); },
    addEventListener(t, f) { if (t === 'message') listeners.push(f); },
  } });
  window.__emit = (d) => listeners.forEach((f) => f({ data: d }));
  // Counts whole-document passes (the no-form page check).
  const orig = Document.prototype.getElementsByTagName;
  window.__scans = 0;
  Document.prototype.getElementsByTagName = function (t) { if (t === '*') window.__scans++; return orig.call(this, t); };
})();`;

let failed = 0, passed = 0;
function check(ok, what) {
  if (ok) { passed++; console.log('  ok   ' + what); } else { failed++; console.log('  FAIL ' + what); }
}

// A text field inside an open shadow root (like Reddit's faceplate-text-input), a button in
// another, enabled by the page only once both fields have values (through composed events).
const COMPONENTS = `
<script>
customElements.define('x-input', class extends HTMLElement {
  constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = '<label><span></span><input></label>'; }
  connectedCallback() {
    const r = this.shadowRoot, i = r.querySelector('input');
    r.querySelector('span').textContent = this.getAttribute('label') || '';
    for (const a of ['type', 'name', 'autocomplete', 'placeholder']) if (this.hasAttribute(a)) i.setAttribute(a, this.getAttribute(a));
  }
  get value() { return this.shadowRoot.querySelector('input').value; }
});
customElements.define('x-button', class extends HTMLElement {
  constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = '<button disabled>' + this.textContent + '</button>'; }
});
</script>`;

const PAGES = {
  '/shadow-login': `<!doctype html>${COMPONENTS}<body><div id="app"></div><script>
    // The dialog appears after the page loaded (rendered by script), without a <form>.
    setTimeout(() => {
      document.getElementById('app').innerHTML = '<div role="dialog"><h2>Log In</h2>' +
        '<x-input name="username" label="Username"></x-input><x-input type="password" name="password" label="Password"></x-input>' +
        '<x-button id="go">Log In</x-button></div>';
      const btn = () => document.getElementById('go').shadowRoot.querySelector('button');
      document.addEventListener('input', () => {
        const [u, p] = document.querySelectorAll('x-input');
        btn().disabled = !(u.value && p.value);
      });
      btn().addEventListener('click', () => { window.__posted = true; fetch('/api/login', { method: 'POST' }).catch(() => {}); });
    }, 300);
  </script></body>`,
  '/shadow-signup': `<!doctype html>${COMPONENTS}<body><div role="dialog"><h2>Sign Up</h2>
    <x-input type="email" name="email" label="Email"></x-input>
    <x-input type="password" name="password" autocomplete="new-password" label="Password"></x-input>
    <x-button id="go">Continue</x-button></div>
    <script>document.addEventListener('input', () => { document.getElementById('go').shadowRoot.querySelector('button').disabled = false; });</script></body>`,
  '/address': `<!doctype html><body>
    <form id="ac" onsubmit="event.preventDefault()">
      <input id="g" autocomplete="shipping given-name"><input id="f" autocomplete="shipping family-name">
      <input id="o" autocomplete="organization"><input id="l1" autocomplete="address-line1"><input id="l2" autocomplete="address-line2">
      <input id="c" autocomplete="address-level2"><input id="z" autocomplete="postal-code">
      <select id="co" autocomplete="country"><option value="">--</option><option value="DE">Germany</option><option value="US">United States</option></select>
      <input id="t" autocomplete="tel"><input id="e" autocomplete="email"><button>Order</button>
    </form>
    <form id="de" onsubmit="event.preventDefault()">
      <label for="vn">Vorname</label><input id="vn" name="vorname"><label for="nn">Nachname</label><input id="nn" name="nachname">
      <input name="strasse" placeholder="Straße und Hausnummer"><input name="plz" placeholder="PLZ"><input name="ort" placeholder="Ort">
      <select name="land"><option value="">Bitte wählen</option><option value="at">Österreich</option><option value="de">Deutschland</option></select>
      <input type="tel" name="telefon"><input type="search" name="q" placeholder="Suche"><button>Bestellen</button>
    </form>
    <form id="login" onsubmit="event.preventDefault()"><input name="email" type="email" autocomplete="username"><input type="password" name="pw"><button>Sign in</button></form>
    <form id="card" onsubmit="event.preventDefault()"><input autocomplete="cc-name"><input autocomplete="cc-number"></form>
  </body>`,
  '/plain': `<!doctype html><body><script>
    for (let i = 0; i < 3000; i++) document.body.appendChild(document.createElement('div')).textContent = 'row ' + i;
    let n = 0; const t = setInterval(() => { document.body.appendChild(document.createElement('p')).textContent = 'tick'; if (++n > 30) clearInterval(t); }, 100);
  </script></body>`,
};

const sent = (page) => page.evaluate(() => window.__sent);
const last = async (page, lb) => (await sent(page)).filter((m) => m.lb === lb).pop();
const shadowInput = (name) => `document.querySelector('x-input[name="${name}"]').shadowRoot.querySelector('input')`;

(async () => {
  const browser = await chromium.launch();
  const ctx = await browser.newContext();
  await ctx.addInitScript({ content: HOST + '\n' + LOGIN_JS });
  await ctx.route('https://forms.test/**', (route) => {
    const p = new URL(route.request().url()).pathname;
    if (PAGES[p]) return route.fulfill({ status: 200, contentType: 'text/html', body: PAGES[p] });
    return route.fulfill({ status: 401, contentType: 'application/json', body: '{"error":"bad login"}' });
  });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(String(e)));

  console.log('shadow-DOM login dialog (no <form>, added after load)');
  await page.goto('https://forms.test/shadow-login');
  await page.waitForTimeout(1500);
  check(!!(await last(page, 'loginForm')), 'the login form inside shadow roots is announced');
  await page.evaluate(`${shadowInput('username')}.focus()`);
  await page.waitForTimeout(50);
  let focus = await last(page, 'fieldFocus');
  check(focus && focus.field === 'username' && focus.rect.width > 0, 'focusing the username field reports a username field (' + JSON.stringify(focus) + ')');
  await page.evaluate(() => window.__emit({ lbFill: { username: 'dummy_user', password: 'dummy-pass-1' } }));
  await page.waitForTimeout(50);
  const filled = await page.evaluate(`[${shadowInput('username')}.value, ${shadowInput('password')}.value, document.getElementById('go').shadowRoot.querySelector('button').disabled]`);
  check(filled[0] === 'dummy_user' && filled[1] === 'dummy-pass-1', 'the fill reaches both fields inside shadow roots (' + JSON.stringify(filled) + ')');
  check(filled[2] === false, 'the page saw the input events: its Log In button is enabled');
  await page.evaluate(`${shadowInput('password')}.focus()`);
  await page.waitForTimeout(1100);
  await page.evaluate(`${shadowInput('password')}.blur(); ${shadowInput('password')}.focus()`);
  await page.waitForTimeout(50);
  focus = await last(page, 'fieldFocus');
  check(focus && focus.field === 'password', 'focusing the password field reports a password field');
  // New credentials typed, Log In clicked: the page sends them by fetch, no navigation.
  await page.evaluate(`${shadowInput('username')}.value = ''; ${shadowInput('password')}.value = ''`);
  await page.locator('x-input[name="username"] input').fill('new_dummy');
  await page.locator('x-input[name="password"] input').fill('another-pass-2');
  await page.locator('#go button').click();
  await page.waitForTimeout(50);
  let sub = await last(page, 'submit');
  check(sub && sub.username === 'new_dummy' && sub.password === 'another-pass-2', 'Log In (fetch, no form) sends the login for the save offer (' + JSON.stringify(sub) + ')');
  // Enter in the password field works the same way.
  await page.locator('x-input[name="password"] input').fill('third-pass-3');
  await page.locator('x-input[name="password"] input').press('Enter');
  await page.waitForTimeout(50);
  sub = await last(page, 'submit');
  check(sub && sub.password === 'third-pass-3', 'Enter in a shadow password field sends the login too');

  console.log('shadow-DOM sign-up');
  await page.goto('https://forms.test/shadow-signup');
  await page.waitForTimeout(200);
  await page.evaluate(`${shadowInput('password')}.focus()`);
  await page.waitForTimeout(50);
  focus = await last(page, 'fieldFocus');
  check(focus && focus.field === 'newPassword' && focus.autocomplete === 'new-password', 'a sign-up password field asks for a generated password (' + JSON.stringify(focus && focus.field) + ')');
  check(focus && /Sign Up/.test(focus.formText), 'with the dialog text for the sign-up check');
  await page.evaluate(() => window.__emit({ lbFill: { password: 'Gen-Erated-Pass-77', generated: true } }));
  await page.waitForTimeout(50);
  await page.locator('x-input[name="email"] input').fill('dummy@example.com');
  await page.locator('#go button').click();
  await page.waitForTimeout(50);
  sub = await last(page, 'submit');
  check(sub && sub.username === 'dummy@example.com' && sub.password === 'Gen-Erated-Pass-77', 'the sign-up sends the e-mail and the generated password (' + JSON.stringify(sub) + ')');

  console.log('address forms');
  await page.goto('https://forms.test/address');
  await page.waitForTimeout(100);
  const kindOf = async (sel) => {
    const before = (await sent(page)).length;
    await page.evaluate((s) => { document.activeElement && document.activeElement.blur(); document.querySelector(s).focus(); }, sel);
    await page.waitForTimeout(1050);
    const m = (await sent(page)).slice(before).filter((x) => x.lb === 'fieldFocus').pop();
    return m ? m.field + ':' + (m.autocomplete || '') : 'none';
  };
  const expect = {
    '#g': 'address:givenName', '#f': 'address:familyName', '#l1': 'address:line1', '#z': 'address:postalCode', '#co': 'address:country',
    '#t': 'address:phone', '#e': 'address:email', '#vn': 'address:givenName', '#nn': 'address:familyName',
    '#de [name=strasse]': 'address:line1', '#de [name=plz]': 'address:postalCode', '#de [name=ort]': 'address:city',
    '#de [name=land]': 'address:country', '#de [name=telefon]': 'address:phone', '#de [name=q]': 'none',
    '#login [name=email]': 'username:', '#login [name=pw]': 'password:', '#card [autocomplete=cc-name]': 'card:cc-name',
  };
  for (const [sel, want] of Object.entries(expect)) {
    const got = await kindOf(sel);
    check(got === want, `${sel} is ${want} (${got})`);
  }
  // Fill from a saved address: every field of the focused form, the country <select> too.
  // (A press on Krunk's dropdown blurs the field before the fill arrives, as on the VM.)
  await page.evaluate(() => { document.activeElement.blur(); document.getElementById('g').focus(); });
  await page.waitForTimeout(1050);
  await page.evaluate(() => document.getElementById('g').blur());
  await page.waitForTimeout(50);
  const ann = { givenName: 'Ann', familyName: 'Smith', organization: 'ACME', street: '1 Main St\nFlat 2', city: 'Springfield', postalCode: '62701', country: 'US', countryName: 'United States', phone: '+1 555 0100', email: 'ann@example.com' };
  await page.evaluate((a) => window.__emit({ lbFill: { address: a } }), ann);
  await page.waitForTimeout(50);
  const v = await page.evaluate(() => ['g', 'f', 'o', 'l1', 'l2', 'c', 'z', 'co', 't', 'e'].map((id) => document.getElementById(id).value));
  check(JSON.stringify(v) === JSON.stringify(['Ann', 'Smith', 'ACME', '1 Main St', 'Flat 2', 'Springfield', '62701', 'US', '+1 555 0100', 'ann@example.com']), 'the fill sets every field of the form (' + JSON.stringify(v) + ')');
  // The German form: the country by name, the street on one line.
  await page.evaluate(() => { document.activeElement.blur(); document.getElementById('vn').focus(); });
  await page.waitForTimeout(1050);
  await page.evaluate(() => window.__emit({ lbFill: { address: { givenName: 'Jörg', familyName: 'Müller', street: 'Hauptstraße 5', city: 'Wien', postalCode: '1010', country: 'AT', countryName: 'Austria', phone: '+43 1 234' } } }));
  await page.waitForTimeout(50);
  const de = await page.evaluate(() => ['vorname', 'nachname', 'strasse', 'plz', 'ort', 'land', 'telefon', 'q'].map((n) => document.querySelector('#de [name=' + n + ']').value));
  check(JSON.stringify(de) === JSON.stringify(['Jörg', 'Müller', 'Hauptstraße 5', '1010', 'Wien', 'at', '+43 1 234', '']), 'German field names and a country <select> by code (' + JSON.stringify(de) + ')');
  check(await page.evaluate(() => document.getElementById('g').value) === 'Ann', 'the other form is left alone');
  check(await page.evaluate(() => document.querySelector('#de [name=vorname]').value) === 'Jörg', 'and the first fill left the German form alone');
  // Submitting: the address goes to Krunk for "Save address?".
  await page.evaluate(() => { document.getElementById('l2').value = ''; document.getElementById('co').value = 'DE'; });
  await page.locator('#ac button').click();
  await page.waitForTimeout(50);
  const as = await last(page, 'addressSubmit');
  check(as && as.fields.givenName === 'Ann' && as.fields.street === '1 Main St' && as.fields.country === 'DE' && as.fields.countryName === 'Germany' && as.fields.email === 'ann@example.com', 'submitting sends the address (' + JSON.stringify(as) + ')');
  // A login form never sends an address.
  const before = (await sent(page)).filter((m) => m.lb === 'addressSubmit').length;
  await page.fill('#login [name=email]', 'x@example.com');
  await page.fill('#login [name=pw]', 'pw-12345');
  await page.locator('#login button').click();
  await page.waitForTimeout(50);
  check((await sent(page)).filter((m) => m.lb === 'addressSubmit').length === before, 'a login form is not an address');

  console.log('a page without forms');
  await page.goto('https://forms.test/plain');
  await page.waitForTimeout(3500);
  const scans = await page.evaluate(() => window.__scans);
  check(scans <= 5, 'whole-document passes stay rare while the page changes (' + scans + ' in 3.5 s)');
  check(!(await last(page, 'loginForm')), 'no login form announced');

  check(errors.length === 0, 'no page errors (' + errors.join(' | ') + ')');
  await browser.close();
  console.log(`${passed} passed, ${failed} failed`);
  process.exit(failed ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
