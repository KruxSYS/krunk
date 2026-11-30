// Krunk 0.31.0: the toolbar. The downloads button from the start, the overflow (puzzle) menu
// instead of silently hidden buttons, hidden (unpinned) extensions, and the context menus of the
// VPN, AI agent and shield buttons. Shell and popup against the mock host.
const fs = require('fs');
const path = require('path');

module.exports = (h) => {
  const { openPage, check, sent, lastSent, emit, shot } = h;
  const appearance = () => JSON.parse(fs.readFileSync(path.join(__dirname, 'default-settings.json'), 'utf8')).appearance;
  const A = 'a'.repeat(32), B = 'b'.repeat(32), C = 'c'.repeat(32);
  // A built-in button the D5 order may move, in that order.
  const D5 = ['home', 'star', 'zoom', 'agent', 'vpn', 'cast', 'shield', 'downloads'];

  async function shell(browser, width, scale, extra) {
    const p = await openPage(browser, 'https://shell.krunk.invalid/shell.html', { width: width, height: 76 }, scale || 1);
    await p.page.evaluate(() => { window.__host.autoSimulate = false; });
    if (extra !== null) await emit(p.page, { event: 'shellConfig', theme: 'light', appearance: Object.assign(appearance(), extra || {}) });
    await p.page.waitForTimeout(40);
    return p;
  }
  const visible = (page, sel) => page.evaluate((s) => { const n = document.querySelector(s); return !!n && n.offsetParent !== null; }, sel);
  const ovfIds = (page) => page.evaluate(() => Array.from(document.querySelectorAll('#toolbar .ovf')).map((n) => n.dataset.ext || 'builtin:' + n.id));
  const exts = (pins) => ({ event: 'extActions', actions: [A, B, C].map((id, i) => ({ id: id, title: 'Ext ' + i, icon: null, badge: i === 0 ? '3' : '', badgeColor: '', hasPopup: true, pinned: pins ? pins[i] : true })) });
  const vpnOn = { event: 'vpn', status: { state: 'stopped' }, profiles: [{ id: 'p1', name: 'Home', kind: 'wireGuard', server: 'x', needsCredentials: false, hasCredentials: false }], active: 'p1', showButton: true, scope: 'everywhere' };

  async function testToolbarDownloads(browser) {
    console.log('shell: toolbar 0.31.0, downloads');
    // Before any setting and with the default: visible, no download needed.
    let { page, errors } = await shell(browser, 1280, 1, null);
    check(await visible(page, '#downloads'), 'downloads visible at startup before the settings arrive');
    await emit(page, { event: 'shellConfig', theme: 'light', appearance: appearance() });
    await page.waitForTimeout(60);
    check(await visible(page, '#downloads'), 'downloads visible with the default setting and no downloads');
    const map = (await sent(page)).filter((m) => m.cmd === 'hitMap').pop();
    check(map && map.map.downloads.width > 0, 'the hit map gives the flight its rect');
    check(!(await visible(page, '#downloads-count')), 'no badge without downloads');
    await page.context().close();
    // Off: hidden, shown while something downloads (D4), hidden again.
    ({ page, errors } = await shell(browser, 1280, 1, { showDownloadsButton: false }));
    check(!(await visible(page, '#downloads')), 'the setting hides it');
    await emit(page, { event: 'downloadsChanged', active: 1 });
    await page.waitForTimeout(40);
    check(await visible(page, '#downloads'), 'off: shown while a download runs');
    await emit(page, { event: 'downloadsChanged', active: 0 });
    await page.waitForTimeout(40);
    check(!(await visible(page, '#downloads')), 'off: hidden again when none runs');
    check(errors.length === 0, 'no console errors (' + errors.join(' | ') + ')');
    await page.context().close();
  }

  async function testToolbarOverflow(browser) {
    console.log('shell: toolbar 0.31.0, overflow');
    for (const scale of [1, 2.5]) {
      const tag = 'DPR ' + scale + ': ';
      const { page, errors } = await shell(browser, 1280, scale, {});
      await emit(page, exts());
      await emit(page, vpnOn);
      await emit(page, { event: 'agentButton', visible: true, open: false, hasConversation: false });
      await page.waitForTimeout(80);
      check((await ovfIds(page)).length === 0, tag + 'wide: nothing in the overflow');
      check(await visible(page, '#overflow'), tag + 'the overflow button shows once extensions are installed');
      const wide = await page.evaluate((d) => d.filter((id) => { const n = document.getElementById(id); return n && n.offsetParent !== null; }), D5);
      for (const w of [520, 420]) {
        await page.setViewportSize({ width: w, height: 76 });
        await page.waitForTimeout(120);
        const ids = await ovfIds(page);
        const builtins = ids.filter((x) => x.startsWith('builtin:')).map((x) => x.slice(8)).sort((x, y) => D5.indexOf(x) - D5.indexOf(y));
        const extIds = ids.filter((x) => !x.startsWith('builtin:'));
        check(ids.length > 0, tag + w + ' px: something moved to the overflow (' + ids.join(',') + ')');
        check(builtins.length === 0 || extIds.length === 3, tag + w + ' px: extensions go before any built-in');
        check(JSON.stringify(builtins) === JSON.stringify(wide.slice(0, builtins.length)), tag + w + ' px: built-ins in the D5 order (' + builtins.join(',') + ')');
        const stay = await Promise.all(['#back', '#forward', '#reload', '#omnibox', '#menu', '#overflow'].map((s) => visible(page, s)));
        check(stay.every(Boolean), tag + w + ' px: Back, Forward, Reload, omnibox, ⋮ and the overflow button stay');
        const nothingLost = await page.evaluate((d) => d.every((id) => { const n = document.getElementById(id); return !n || n.hidden || n.classList.contains('off') || n.offsetParent !== null || n.classList.contains('ovf') || n.closest('#omnibox') && !n.classList.contains('ovf') && n.offsetParent === null; }), D5);
        check(nothingLost, tag + w + ' px: no available button is hidden other than by the overflow');
        await page.click('#overflow');
        await page.waitForTimeout(40);
        const ask = await lastSent(page, 'showToolbarOverflow');
        const dom = await page.evaluate(() => Array.from(document.querySelectorAll('#toolbar .ovf')).map((n) => n.dataset.ext || 'builtin:' + n.id));
        check(ask && JSON.stringify([...ask.overflowed].sort()) === JSON.stringify([...dom].sort()) && ask.rect.width > 0, tag + w + ' px: the overflow menu gets exactly what has no room');
        await page.click('#overflow');   // closes it again
        await page.waitForTimeout(30);
        if (scale === 1 && w === 420) await shot(page, 'toolbar-overflow-420.png');
      }
      check(errors.length === 0, tag + 'no console errors (' + errors.join(' | ') + ')');
      await page.context().close();
    }
  }

  async function testToolbarPins(browser) {
    console.log('shell: toolbar 0.31.0, hidden extensions');
    const { page, errors } = await shell(browser, 1280, 1, {});
    await emit(page, exts([true, false, true]));
    await page.waitForTimeout(60);
    const shown = await page.evaluate(() => Array.from(document.querySelectorAll('#ext-actions .ext-action')).map((b) => b.dataset.ext));
    check(shown.length === 2 && !shown.includes(B), 'a hidden extension is not on the toolbar');
    check(await visible(page, '#overflow'), 'the overflow button lists it');
    // The host keeps the pin (settings); after a reload it sends the same list.
    await page.reload();
    await page.evaluate(() => { window.__host.autoSimulate = false; });
    await emit(page, { event: 'shellConfig', theme: 'light', appearance: Object.assign(appearance(), { extensionPins: { [B]: false } }) });
    await emit(page, exts([true, false, true]));
    await page.waitForTimeout(60);
    check(!(await page.evaluate((b) => !!document.querySelector('#ext-actions [data-ext="' + b + '"]'), B)), 'still hidden after a reload');
    // Hidden built-ins: in the overflow (the button shows even without extensions).
    await emit(page, { event: 'extActions', actions: [] });
    await emit(page, { event: 'shellConfig', theme: 'light', appearance: Object.assign(appearance(), { showShieldButton: false, showExtensionsButton: false }) });
    await page.waitForTimeout(60);
    check(!(await visible(page, '#shield')) && await visible(page, '#overflow'), 'a hidden shield is not on the toolbar; the overflow button stays');
    await emit(page, { event: 'shellConfig', theme: 'light', appearance: Object.assign(appearance(), { showExtensionsButton: false }) });
    await page.waitForTimeout(60);
    check(!(await visible(page, '#overflow')), 'empty and showExtensionsButton off: no overflow button');
    check(errors.length === 0, 'no console errors (' + errors.join(' | ') + ')');
    await page.context().close();
  }

  async function testToolbarContextMenus(browser) {
    console.log('shell: toolbar 0.31.0, context menus');
    const { page, errors } = await shell(browser, 1280, 1, {});
    await emit(page, vpnOn);
    await emit(page, { event: 'agentButton', visible: true, open: false, hasConversation: true });
    await page.waitForTimeout(60);
    for (const id of ['vpn', 'agent', 'shield']) {
      const b = await page.locator('#' + id).boundingBox();
      await page.click('#' + id, { button: 'right', position: { x: 5, y: 6 } });
      await page.waitForTimeout(30);
      const m = await lastSent(page, 'showToolbarMenu');
      check(m && m.button === id && Math.abs(m.rect.x - (b.x + 5)) < 2 && Math.abs(m.rect.y - (b.y + 6)) < 2, id + ': right-click asks for its menu at the click');
    }
    // Left-click is what it was.
    await page.click('#agent');
    await page.waitForTimeout(30);
    check((await lastSent(page, 'toggleAgent')) !== undefined, 'agent: a click still toggles the panel');
    await page.click('#shield');
    await page.waitForTimeout(30);
    check(((await lastSent(page, 'showPopup')) || {}).popup === 'shield', 'shield: a click still opens its panel');
    check(errors.length === 0, 'shell: no console errors (' + errors.join(' | ') + ')');
    await page.context().close();

    // The popup side.
    const p = await openPage(browser, 'https://shell.krunk.invalid/popup.html', { width: 260, height: 260 }, 1);
    await p.page.evaluate(() => { window.__host.autoSimulate = false; });
    const show = (menu) => emit(p.page, { event: 'popup', content: { kind: 'toolbarMenu', menu: menu } });
    const pick = async (label) => { await p.page.click('button.item:has-text("' + label + '")'); await p.page.waitForTimeout(30); return lastSent(p.page, 'toolbarMenuAction'); };
    await show({ button: 'vpn', state: 'connected', location: 'Home · vpn.example:51820', canConnect: true });
    await p.page.waitForTimeout(30);
    check((await p.page.textContent('#root')).includes('Home · vpn.example:51820'), 'vpn: the location is shown');
    await shot(p.page, 'toolbar-menu-vpn.png');
    for (const [label, action] of [['Disconnect', 'vpnDisconnect'], ['Change location…', 'vpnChangeLocation'], ['VPN settings', 'vpnSettings'], ['Hide from toolbar', 'hide']]) {
      await show({ button: 'vpn', state: 'connected', location: null, canConnect: true });
      const r = await pick(label);
      check(r && r.button === 'vpn' && r.action === action, 'vpn: ' + label + ' posts ' + action);
    }
    await show({ button: 'vpn', state: 'stopped', location: null, canConnect: true });
    check((await pick('Connect')).action === 'vpnConnect', 'vpn: Connect when stopped');
    for (const [label, action] of [['Open panel', 'agentToggle'], ['New conversation', 'agentNew'], ['Agent settings', 'agentSettings'], ['Hide from toolbar', 'hide']]) {
      await show({ button: 'agent', open: false, hasConversation: true });
      const r = await pick(label);
      check(r && r.button === 'agent' && r.action === action, 'agent: ' + label + ' posts ' + action);
    }
    await show({ button: 'agent', open: true, hasConversation: false });
    await p.page.waitForTimeout(30);
    const agentText = await p.page.textContent('#root');
    check(agentText.includes('Close panel') && !agentText.includes('New conversation'), 'agent: Close panel; no New conversation without one');
    for (const [label, action] of [['Pause on a.example', 'shieldToggleSite'], ['Adblock settings', 'adblockSettings'], ['Hide from toolbar', 'hide']]) {
      await show({ button: 'shield', host: 'a.example', blocked: 12, allowed: false, enabled: true });
      const r = await pick(label);
      check(r && r.button === 'shield' && r.action === action, 'shield: ' + label + ' posts ' + action);
    }
    await show({ button: 'shield', host: 'a.example', blocked: 12, allowed: true, enabled: true });
    await p.page.waitForTimeout(30);
    check((await p.page.textContent('#root')).includes('12 requests blocked on this page') && (await p.page.textContent('#root')).includes('Resume on a.example'), 'shield: the count and Resume');
    await shot(p.page, 'toolbar-menu-shield.png');
    // Keyboard: the first item has the focus; arrows move; Esc closes.
    const focused = () => p.page.evaluate(() => document.activeElement && document.activeElement.textContent);
    const first = await focused();
    await p.page.keyboard.press('ArrowDown');
    const second = await focused();
    check(first && second && first !== second, 'arrows move between the items (' + first + ' → ' + second + ')');
    await p.page.keyboard.press('Escape');
    await p.page.waitForTimeout(30);
    check((await lastSent(p.page, 'hidePopup')) !== undefined, 'Esc closes the menu');
    // The extension menu's Hide from toolbar.
    await emit(p.page, { event: 'popup', content: { kind: 'extMenu', id: A, name: 'Ext 0', hasOptions: false, enabled: true } });
    await p.page.waitForTimeout(30);
    await p.page.click('button.item:has-text("Hide from toolbar")');
    await p.page.waitForTimeout(30);
    const hide = await lastSent(p.page, 'extMenuAction');
    check(hide && hide.id === A && hide.action === 'hide', 'extension menu: Hide from toolbar posts extMenuAction hide');
    check(p.errors.length === 0, 'popup: no console errors (' + p.errors.join(' | ') + ')');
    await p.page.context().close();
  }

  async function testToolbarOverflowPopup(browser) {
    console.log('popup: toolbar 0.31.0, overflow menu');
    const p = await openPage(browser, 'https://shell.krunk.invalid/popup.html', { width: 300, height: 260 }, 1);
    await p.page.evaluate(() => { window.__host.autoSimulate = false; });
    const items = [
      { id: B, name: 'Ext 1', icon: null, badge: '7', badgeColor: '', pinned: false, canPin: true },
      { id: 'builtin:vpn', name: 'VPN', icon: null, badge: '', badgeColor: '', pinned: false, canPin: true },
      { id: 'builtin:downloads', name: 'Downloads', icon: null, badge: '', badgeColor: '', pinned: true, canPin: false },
    ];
    await emit(p.page, { event: 'popup', content: { kind: 'toolbarOverflow', items: items } });
    await p.page.waitForTimeout(40);
    check(await p.page.locator('.ovf-row').count() === 3, 'one row per item');
    check((await p.page.locator('.ovf-row').first().textContent()).includes('7'), 'an extension row shows its badge');
    check(await p.page.locator('.ovf-row [data-pin]').count() === 2, 'a pin switch where pinning means something');
    await shot(p.page, 'toolbar-overflow-popup.png');
    await p.page.click('[data-pin="' + B + '"]');
    await p.page.waitForTimeout(30);
    const pin = await lastSent(p.page, 'toolbarPin');
    check(pin && pin.item === B && pin.pinned === true, 'the switch pins a hidden extension (toolbarPin)');
    await p.page.click('[data-item="' + B + '"]');
    await p.page.waitForTimeout(30);
    check(((await lastSent(p.page, 'overflowAction')) || {}).item === B, 'a row runs the extension (overflowAction)');
    await p.page.click('button.item:has-text("Manage extensions")');
    await p.page.waitForTimeout(30);
    check(((await lastSent(p.page, 'openPage')) || {}).page === 'extensions', 'Manage extensions opens krunk://extensions');
    check(p.errors.length === 0, 'no console errors (' + p.errors.join(' | ') + ')');
    await p.page.context().close();
  }

  return { testToolbarDownloads, testToolbarOverflow, testToolbarPins, testToolbarContextMenus, testToolbarOverflowPopup };
};
