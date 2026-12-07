// Krunk 0.31.0: the toolbar's buttons in Krunk's pages: Settings → Appearance's switches for the
// VPN, AI agent and shield buttons (the VPN card's switch is the same setting), and
// krunk://extensions' "Show in toolbar" per extension.
// Hooked into test-ui.cjs (ONLY=ToolbarSettings,ExtPinSwitch).
//
// What the host does with them (the toolbar, the puzzle button's menu, appearance.extensionPins)
// is Windows-only and core has its unit tests (settings::toolbar_buttons_0310_migrate_to_shown,
// settings::extension_pins_0310).
'use strict';
const fs = require('fs');
const path = require('path');

module.exports = function ({ openPage, check, sent, lastSent, emit, shot }) {
  const ID1 = 'abcdefghijklmnopabcdefghijklmnop', ID2 = 'ponmlkjihgfedcbaponmlkjihgfedcba';
  const defaults = () => JSON.parse(fs.readFileSync(path.join(__dirname, 'default-settings.json'), 'utf8'));

  // The settings page with a host that keeps what is saved.
  function settingsMock(start) {
    const h = window.__host.handlers;
    const st = { settings: JSON.parse(JSON.stringify(start)), saves: 0 };
    window.__st = st;
    h.getSettings = () => ({ settings: st.settings, restartRequired: false, dnsPresets: [], wallpapers: [], userAgents: [], defaultUserAgent: 'Mozilla/5.0',
      about: { version: '0.31.0', cef: '156.0.15', chromium: '156.0.8078.80', dataDir: 'C:\\Users\\me\\AppData\\Local\\Krunk' } });
    h.saveSettings = (m) => { st.settings = m.settings; st.saves++; return { settings: st.settings, restartRequired: false }; };
    h.getAllowlist = () => [];
    h.bounceStatus = () => ({ watched: 0, cleanedTotal: 0, lastCleanupMs: 0 });
    h.permissionExceptions = () => [];
    h.importDetect = () => [];
    h.dnsStatus = () => ({ route: 'system' });
    h.getFilterStatus = () => ({ enabled: true, lastCheck: 0, lastError: null, busy: false, userRules: 0, lists: [] });
    h.getUpdateStatus = () => ({ checking: false, available: null, downloading: null });
    h.defaultBrowserStatus = () => ({ installed: true, isDefault: true });
    h.vpnState = () => ({ status: { state: 'stopped', error: null, sinceMs: 0, rxBytes: 0, txBytes: 0, tunnelIp: null, server: '' }, profiles: [], active: '', showButton: true });
  }

  async function testToolbarSettings(browser) {
    console.log('0.31.0: Settings → Appearance: the VPN, AI agent and shield buttons');
    const d = defaults();
    check(d.appearance.showVpnButton === true && d.appearance.showAgentButton === true && d.appearance.showShieldButton === true, 'defaults: all three buttons shown');
    // The agent's button off; a hidden extension the page must keep as it is.
    const start = JSON.parse(JSON.stringify(d));
    start.appearance.showAgentButton = false;
    start.appearance.extensionPins = { [ID1]: false };
    const { page, errors, external } = await openPage(browser, 'https://krunk.invalid/settings.html#appearance', { width: 1000, height: 1500 }, 1, settingsMock, start);
    await page.waitForSelector('#style-card');
    await page.waitForTimeout(150);
    const box = (k) => page.locator('.panel[data-tab=appearance] [data-key="appearance.' + k + '"]');
    const states = {};
    for (const k of ['showVpnButton', 'showAgentButton', 'showShieldButton']) states[k] = await box(k).isChecked();
    check(states.showVpnButton && !states.showAgentButton && states.showShieldButton, 'the three switches show the stored values (' + JSON.stringify(states) + ')');
    const label = (k) => page.textContent('.panel[data-tab=appearance] .row.setting:has([data-key="appearance.' + k + '"]) label');
    const desc = (k) => page.textContent('.panel[data-tab=appearance] .row.setting:has([data-key="appearance.' + k + '"]) .desc');
    // 0.32.0: the rows sit in Appearance → Toolbar buttons, named by their button.
    check(await label('showVpnButton') === 'VPN' && await desc('showVpnButton') === 'Once a VPN is added in Privacy & security → VPN.', 'VPN row: label and description');
    check(await label('showAgentButton') === 'AI agent' && await desc('showAgentButton') === 'While AI is on.', 'AI agent row: label and description');
    check(await label('showShieldButton') === 'Shield' && await desc('showShieldButton') === 'Ad and tracker blocking for the page.', 'shield row: label and description');
    check(await desc('showDownloadsButton') === 'Off: the button shows only while something downloads. Ctrl+J opens the downloads either way.', 'downloads row: the new description');
    check(await desc('showExtensionsButton') === 'The puzzle button lists hidden extensions and anything that doesn\'t fit.', 'extensions row: the new description');
    check(await page.evaluate(() => {
      const card = document.querySelector('.panel[data-tab=appearance] [data-key="appearance.showDownloadsButton"]').closest('.card');
      return ['showVpnButton', 'showAgentButton', 'showShieldButton'].every((k) => !!card.querySelector('#appearance\\.' + k + '[data-key="appearance.' + k + '"]'));
    }), 'they sit in the card with the other toolbar items');
    await shot(page.locator('.panel[data-tab=appearance] .card.group', { has: box('showShieldButton') }), '0310-settings-toolbar.png');

    // Each switch saves its key and nothing else changes; extensionPins goes back as it came.
    await box('showAgentButton').check();
    await page.waitForFunction(() => window.__st.saves === 1);
    let saved = await lastSent(page, 'saveSettings');
    check(saved && saved.settings.appearance.showAgentButton === true, 'turning the AI agent button on saves appearance.showAgentButton = true');
    check(saved && JSON.stringify(saved.settings.appearance.extensionPins) === JSON.stringify({ [ID1]: false }), 'appearance.extensionPins is passed through unchanged (' + JSON.stringify(saved && saved.settings.appearance.extensionPins) + ')');
    const same = await page.evaluate((s) => { const a = JSON.parse(JSON.stringify(window.__st.settings)); a.appearance.showAgentButton = false; return JSON.stringify(a) === JSON.stringify(s); }, start);
    check(same, 'nothing else in the settings changed');
    await box('showShieldButton').uncheck();
    await page.waitForFunction(() => window.__st.saves === 2);
    saved = await lastSent(page, 'saveSettings');
    check(saved && saved.settings.appearance.showShieldButton === false && saved.settings.appearance.showAgentButton === true, 'turning the shield button off saves appearance.showShieldButton = false');
    check(!(await page.locator('[data-key="appearance.extensionPins"], [data-key^="appearance.extensionPins."]').count()), 'the page has no field for appearance.extensionPins');

    // The VPN card's switch is the same setting: it follows the Appearance one and saves it;
    // vpn.showButton (kept for older versions) is never written.
    const card = page.locator('#vpn-card #vpn-show-button');
    check(await card.getAttribute('data-key') === 'appearance.showVpnButton' && await page.getAttribute('#vpn-card label[for="vpn-show-button"]', 'for') === 'vpn-show-button',
      'Privacy → VPN\'s switch is bound to appearance.showVpnButton');
    check(!(await page.locator('[data-key="vpn.showButton"]').count()), 'nothing is bound to vpn.showButton any more');
    await box('showVpnButton').uncheck();
    await page.waitForFunction(() => window.__st.saves === 3);
    saved = await lastSent(page, 'saveSettings');
    check(saved && saved.settings.appearance.showVpnButton === false && saved.settings.vpn.showButton === d.vpn.showButton, 'Appearance\'s VPN switch saves appearance.showVpnButton = false; vpn.showButton as it was');
    await page.click('#tabs a[data-tab="privacy"]');
    await page.waitForTimeout(40);
    check(!(await card.isChecked()), 'the VPN card shows it off too');
    await card.check();
    await page.waitForFunction(() => window.__st.saves === 4);
    saved = await lastSent(page, 'saveSettings');
    check(saved && saved.settings.appearance.showVpnButton === true && saved.settings.vpn.showButton === d.vpn.showButton, 'the VPN card\'s switch saves appearance.showVpnButton = true; vpn.showButton as it was');
    check(await box('showVpnButton').isChecked(), 'and Appearance\'s switch follows');

    // The settings search finds them.
    const visible = (sel) => page.evaluate((s) => Array.from(document.querySelectorAll(s)).filter((n) => { const r = n.closest('.row.setting'); return r && !r.hidden && r.offsetParent !== null; }).length, sel);
    for (const [q, keys] of [['vpn button', ['showVpnButton']], ['shield', ['showShieldButton']], ['agent button', ['showAgentButton']], ['adblock', ['showShieldButton']], ['toolbar items', ['showVpnButton', 'showAgentButton', 'showShieldButton', 'showDownloadsButton']]]) {
      await page.fill('#filter', q);
      await page.waitForTimeout(60);
      const found = [];
      for (const k of keys) if (await visible('.panel[data-tab=appearance] [data-key="appearance.' + k + '"]')) found.push(k);
      check(found.length === keys.length, 'searching "' + q + '" shows ' + keys.join(', ') + ' (' + found.join(', ') + ')');
      if (q === 'vpn button') check(await visible('#vpn-show-button') === 1, 'and "vpn button" shows the VPN card\'s switch too');
    }
    await page.fill('#filter', '');
    check(external.length === 0, 'no network requests');
    check(errors.length === 0, 'no errors (' + errors.join('; ') + ')');
    await page.context().close();
  }

  // krunk://extensions: "Show in toolbar" on every card.
  async function testExtPinSwitch(browser) {
    console.log('0.31.0: krunk://extensions: Show in toolbar');
    const ext = (id, name, extra) => Object.assign({ id: id, name: name, version: '1.0', description: 'Test extension', enabled: true, allowedInPrivate: false, source: 'webstore:' + id, installedAt: 1, updatedAt: 1,
      scope: [], apis: [], runtimeUnsupported: [], dnrTranslated: 0, dnrSkipped: 0, hasOptions: false, hasPopup: true, hasBackground: false, contentScripts: 0, icon: null, permissions: [] }, extra || {});
    const ID3 = 'a'.repeat(32), ID4 = 'b'.repeat(32);
    // Pinned, hidden, missing field (an older host: pinned), disabled.
    const exts = [ext(ID1, 'Pinned one', { pinned: true }), ext(ID2, 'Hidden one', { pinned: false }), ext(ID3, 'Old host'), ext(ID4, 'Off one', { enabled: false, pinned: true })];
    const mock = (list) => {
      window.__exts = list;
      const h = window.__host.handlers;
      h.extList = () => window.__exts;
      h.extSet = (m) => {
        window.__exts = window.__exts.map((e) => {
          if (e.id !== m.id) return e;
          const n = Object.assign({}, e);
          if (typeof m.pinned === 'boolean') n.pinned = m.pinned;
          if (typeof m.enabled === 'boolean') n.enabled = m.enabled;
          return n;
        });
        return window.__exts;
      };
    };
    const { page, errors, external } = await openPage(browser, 'https://krunk.invalid/extensions.html', { width: 900, height: 900 }, 1, mock, exts);
    await page.waitForSelector('.ext[data-id="' + ID4 + '"]');
    const sw = (id) => page.locator('.ext[data-id="' + id + '"] input[data-key="pinned"]');
    // (What a user clicks: the switch's track; the input under it is transparent.)
    const track = (id) => page.locator('.ext[data-id="' + id + '"] label.pin .track');
    const state = async (id) => ({ on: await sw(id).isChecked(), disabled: await sw(id).isDisabled() });
    check((await page.locator('.ext input[data-key="pinned"]').count()) === 4, 'every card has a "Show in toolbar" switch');
    check(await page.textContent('.ext[data-id="' + ID1 + '"] label.pin') === 'Show in toolbar' && await sw(ID1).getAttribute('role') === 'switch'
      && await page.locator('.ext[data-id="' + ID1 + '"] label.pin .pin-switch .track').count() === 1, 'labelled "Show in toolbar", the page\'s switch style');
    let s1 = await state(ID1), s2 = await state(ID2), s3 = await state(ID3), s4 = await state(ID4);
    check(s1.on && !s1.disabled, 'pinned: on (' + JSON.stringify(s1) + ')');
    check(!s2.on && !s2.disabled, 'hidden: off (' + JSON.stringify(s2) + ')');
    check(s3.on, 'no "pinned" field (an older host): on');
    check(s4.on && s4.disabled, 'a disabled extension: its switch is disabled (' + JSON.stringify(s4) + ')');
    await shot(page, '0310-extensions-pin.png');

    // Off: extSet {id, pinned:false}; the reply draws the card again.
    await page.evaluate(() => { window.__host.sent.length = 0; });
    await track(ID1).click();
    await page.waitForFunction((id) => !document.querySelector('.ext[data-id="' + id + '"] input[data-key="pinned"]').checked, ID1);
    const set = await lastSent(page, 'extSet');
    check(set && set.id === ID1 && set.pinned === false && !('enabled' in set) && !('private' in set), 'turning it off posts extSet {id, pinned:false} (' + JSON.stringify(set) + ')');
    check(!(await sw(ID1).isChecked()) && await page.evaluate((id) => window.__exts.find((e) => e.id === id).pinned === false, ID1), 'and the card shows the reply');
    await track(ID2).click();
    await page.waitForTimeout(60);
    const set2 = await lastSent(page, 'extSet');
    check(set2 && set2.id === ID2 && set2.pinned === true && await sw(ID2).isChecked(), 'turning a hidden one on posts extSet {id, pinned:true}');
    // Clicking a disabled one sends nothing.
    const before = (await sent(page)).filter((m) => m.cmd === 'extSet').length;
    await track(ID4).click({ force: true });
    await page.waitForTimeout(60);
    check((await sent(page)).filter((m) => m.cmd === 'extSet').length === before, 'the disabled extension\'s switch sends nothing');

    // extChanged (the toolbar menu's "Hide from toolbar"): the switch follows.
    await page.evaluate((id) => { window.__host.emit({ event: 'extChanged', extensions: window.__exts.map((e) => e.id === id ? Object.assign({}, e, { pinned: false }) : e) }); }, ID3);
    await page.waitForFunction((id) => !document.querySelector('.ext[data-id="' + id + '"] input[data-key="pinned"]').checked, ID3);
    check(!(await sw(ID3).isChecked()), 'an extChanged with pinned:false turns its switch off');
    // Turned on again, the disabled one's switch works.
    await page.locator('.ext[data-id="' + ID4 + '"] .top .switch .track').click();
    await page.waitForFunction((id) => !document.querySelector('.ext[data-id="' + id + '"] input[data-key="pinned"]').disabled, ID4);
    check(!(await sw(ID4).isDisabled()) && await sw(ID4).isChecked(), 'enabled again: its switch is usable');
    check(external.length === 0, 'no network requests');
    check(errors.length === 0, 'no errors (' + errors.join('; ') + ')');
    await page.context().close();
  }

  return { testToolbarSettings, testExtPinSwitch };
};
