// Krunk 0.36.0: pinned tabs, the tab menu's new items, "Reopen closed window" and the
// krunk://restore page. Hooked into test-ui.cjs (ONLY=Tabs0360, ONLY=RestorePage0360). The host
// is mocked (mock-host.js).
'use strict';

module.exports = (h) => {
  const { openPage, check, lastSent, emit, shot } = h;

  async function testTabs0360(browser) {
    console.log('tabs: pin, unload, close duplicates, reopen closed window (0.36.0)');
    // ---- the tab menu ----
    const mp = await openPage(browser, 'https://shell.krunk.invalid/popup.html', { width: 240, height: 376 }, 1);
    const p = mp.page;
    await p.evaluate(() => { window.__host.autoSimulate = false; });
    const menu = (extra) => ({ kind: 'tabMenu', tabId: 4, canMove: true, canCloseRight: true, mutedSite: false, hasSite: true, ...extra });
    await emit(p, { event: 'popup', content: menu({ pinned: false, canUnload: true, hasDuplicates: true }) });
    await p.waitForTimeout(80);
    const btn = (t) => p.locator('button', { hasText: new RegExp('^' + t + '$') });
    check(await btn('Pin tab').count() === 1 && await btn('Unload tab').isEnabled() && await btn('Close duplicate tabs').isEnabled(),
      'the menu offers Pin tab, Unload tab and Close duplicate tabs');
    const box = await p.locator('#root').boundingBox();
    check(box && box.height <= 376, 'the menu fits its 376 px (' + (box && box.height) + ')');
    await shot(p, 'tab-menu-0360.png');
    for (const [label, action] of [['Pin tab', 'pin'], ['Unload tab', 'unload'], ['Close duplicate tabs', 'closeDuplicates']]) {
      await emit(p, { event: 'popup', content: menu({ pinned: false, canUnload: true, hasDuplicates: true }) });
      await p.waitForTimeout(40);
      await btn(label).click();
      const a = await lastSent(p, 'tabMenuAction');
      check(a && a.id === 4 && a.action === action, '"' + label + '" sends ' + action + ' (' + JSON.stringify(a) + ')');
    }
    await emit(p, { event: 'popup', content: menu({ pinned: true, canUnload: false, hasDuplicates: false }) });
    await p.waitForTimeout(60);
    check(await btn('Unpin tab').count() === 1 && await btn('Pin tab').count() === 0, 'a pinned tab offers "Unpin tab"');
    check(await btn('Unload tab').isDisabled() && await btn('Close duplicate tabs').isDisabled(), 'Unload and Close duplicates are disabled when they do nothing');
    await btn('Unpin tab').click();
    check((await lastSent(p, 'tabMenuAction')).action === 'unpin', '"Unpin tab" sends unpin');

    // ---- the ⋮ menu and the caption menu ----
    for (const [content, name] of [
      [{ kind: 'menu', zoom: 1, canReopen: true, canReopenWindow: true }, '⋮ menu'],
      [{ kind: 'captionMenu', maximized: false, canReopen: true, canBookmarkAll: true, canReopenWindow: true }, 'caption menu'],
    ]) {
      await emit(p, { event: 'popup', content: content });
      await p.waitForTimeout(60);
      const item = btn('Reopen closed window');
      check(await item.count() === 1 && await item.isEnabled(), name + ': "Reopen closed window"');
      await item.click();
      check(!!(await lastSent(p, 'reopenClosedWindow')), name + ': it sends reopenClosedWindow');
      await emit(p, { event: 'popup', content: { ...content, canReopenWindow: false } });
      await p.waitForTimeout(60);
      check(await btn('Reopen closed window').isDisabled(), name + ': disabled without a closed window');
    }
    check(mp.errors.length === 0, 'menus: no errors (' + mp.errors.join('; ') + ')');
    await mp.context.close();

    // ---- pinned tabs in the strip ----
    const sp = await openPage(browser, 'https://shell.krunk.invalid/shell.html', { width: 1280, height: 76 }, 1);
    const s = sp.page;
    await s.waitForSelector('#tabs');
    const tab = (id, title, pinned) => ({ id, title, url: 'https://' + title + '.example/', favicon: null, loading: false, private: false, sleeping: false, pinned });
    await emit(s, { event: 'tabs', tabs: [tab(1, 'mail', true), tab(2, 'chat', true), tab(3, 'news', false), tab(4, 'docs', false)], active: 3 });
    await s.waitForTimeout(500);
    const widths = await s.$$eval('#tabs .tab', (l) => l.map((n) => ({ w: Math.round(n.getBoundingClientRect().width), pinned: n.classList.contains('pinned'), title: getComputedStyle(n.querySelector('.title')).display })));
    check(widths[0].pinned && widths[1].pinned && !widths[2].pinned, 'pinned tabs get the pinned class (' + JSON.stringify(widths) + ')');
    check(widths[0].w === 40 && widths[1].w === 40, 'pinned tabs are 40 px wide');
    check(widths[0].title === 'none' && widths[2].title !== 'none', 'a pinned tab shows its icon only');
    check(widths[2].w > 200, 'unpinned tabs keep their width');
    await emit(s, { event: 'tabs', tabs: [tab(1, 'mail', true), tab(2, 'chat', true), tab(3, 'news', false), tab(4, 'docs', false)], active: 1 });
    await s.waitForTimeout(400);
    check(Math.round(await s.$eval('#tabs .tab.active', (n) => n.getBoundingClientRect().width)) === 40, 'the active pinned tab stays compact');
    await shot(s, 'pinned-tabs-0360.png');
    // Many tabs: the strip goes narrow, pinned tabs stay 40 px.
    const many = [tab(1, 'mail', true)].concat(Array.from({ length: 30 }, (_, i) => tab(10 + i, 'site' + i, false)));
    await emit(s, { event: 'tabs', tabs: many, active: 12 });
    await s.waitForTimeout(500);
    const narrow = await s.evaluate(() => ({ narrow: document.getElementById('tabs').classList.contains('narrow'), w: Math.round(document.querySelector('#tabs .tab.pinned').getBoundingClientRect().width) }));
    check(narrow.narrow && narrow.w === 40, 'with 31 tabs the strip is narrow and the pinned tab still 40 px (' + JSON.stringify(narrow) + ')');
    check(sp.errors.length === 0, 'shell: no errors (' + sp.errors.join('; ') + ')');
    await sp.context.close();
  }

  async function testRestorePage0360(browser) {
    console.log('krunk://restore (0.36.0)');
    const info = { windows: [
      { active: 1, tabs: [{ title: 'Mail', url: 'https://mail.example/', pinned: true }, { title: 'Crashy page', url: 'https://crash.example/' }] },
      { active: 0, tabs: [{ title: 'Docs', url: 'https://docs.example/' }] },
    ] };
    for (const theme of ['light', 'dark']) {
      const { page, errors } = await openPage(browser, 'https://krunk.invalid/restore.html', { width: 900, height: 600 }, 1,
        (i) => { window.__host.handlers.restoreSessionInfo = () => i; }, info);
      await emit(page, { event: 'theme', theme: theme });
      await page.waitForSelector('.window');
      check(await page.locator('.window').count() === 2 && await page.locator('input[data-tab]').count() === 3, theme + ': two windows, three tabs listed');
      check(await page.locator('input[data-tab]:checked').count() === 3, theme + ': all checked at first');
      await shot(page, 'restore-0360-' + theme + '.png');
      // Uncheck the crashing tab: its window is partly checked.
      await page.locator('input[data-window="0"][data-tab="1"]').uncheck();
      check(await page.$eval('input[data-window="0"]:not([data-tab])', (c) => c.indeterminate), theme + ': the window box shows a partial choice');
      // Uncheck the second window as a whole.
      await page.locator('input[data-window="1"]:not([data-tab])').uncheck();
      check(await page.locator('input[data-window="1"][data-tab]:checked').count() === 0, theme + ': the window box unchecks its tabs');
      await page.click('#restore');
      const c = await lastSent(page, 'restoreSessionChoose');
      check(c && !c.fresh && JSON.stringify(c.picks) === '[[0],[]]', theme + ': Restore selected sends the picks (' + JSON.stringify(c) + ')');
      check(await page.locator('#restore').isDisabled(), theme + ': the buttons are done after a choice');
      check(errors.length === 0, theme + ': no errors (' + errors.join('; ') + ')');
      await page.context().close();
    }
    // Start fresh; nothing checked disables Restore.
    const { page, errors } = await openPage(browser, 'https://krunk.invalid/restore.html', { width: 900, height: 600 }, 1,
      (i) => { window.__host.handlers.restoreSessionInfo = () => i; }, info);
    await page.waitForSelector('.window');
    for (const w of ['0', '1']) await page.locator('input[data-window="' + w + '"]:not([data-tab])').uncheck();
    check(await page.locator('#restore').isDisabled(), 'nothing checked: Restore selected is disabled');
    await page.click('#fresh');
    const f = await lastSent(page, 'restoreSessionChoose');
    check(f && f.fresh === true, 'Start fresh sends fresh');
    check(errors.length === 0, 'no errors (' + errors.join('; ') + ')');
    await page.context().close();
    // Nothing to restore (opened by hand later).
    const empty = await openPage(browser, 'https://krunk.invalid/restore.html', { width: 900, height: 600 }, 1,
      () => { window.__host.handlers.restoreSessionInfo = () => ({ windows: [] }); });
    await empty.page.waitForFunction(() => document.getElementById('windows').textContent.includes('nothing'));
    check(await empty.page.locator('#restore').isDisabled() && await empty.page.locator('#fresh').isDisabled(), 'an empty offer: both buttons disabled');
    await empty.context.close();
  }

  return { testTabs0360, testRestorePage0360 };
};
