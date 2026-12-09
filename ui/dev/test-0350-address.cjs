// Krunk 0.35.0: the address bar's new rows and modes. Hooked into test-ui.cjs
// (ONLY=AddressRows0350). The host is mocked (mock-host.js `host.suggest`).
// - the shell: `@tabs ` becomes a chip and is sent as the mode, Backspace at the start removes
//   it, Shift+Delete on a highlighted history row asks for its removal, Enter sends the row's
//   index (a "Switch to tab" row switches instead of loading);
// - the popup: "Switch to tab" and synced-tab badges, the history row's "×", the picked index;
// - the address-bar menu: "Copy clean link".
'use strict';

function suggestMock() {
  window.__host.suggest = {
    rows: (text) => [
      { url: 'https://duckduckgo.com/?q=' + encodeURIComponent(text), title: text, kind: 'search', fill: text },
      { url: 'https://news.example/old', title: 'Old news', kind: 'history', fill: 'https://news.example/old' },
      { url: 'https://news.example/today', title: "Today's news", kind: 'openTab', fill: 'https://news.example/today', tabId: 7 },
    ],
  };
}

module.exports = (h) => {
  const { openPage, check, lastSent, sent, emit, shot } = h;

  async function testAddressRows0350(browser) {
    console.log('address bar: switch-to-tab rows, modes, removal, clean link (0.35.0)');
    // ---- the shell ----
    const { page, errors } = await openPage(browser, 'https://shell.krunk.invalid/shell.html', { width: 1280, height: 76 }, 1, suggestMock);
    await page.waitForSelector('#address');
    await page.click('#address');
    await page.keyboard.press('Control+A');
    await page.keyboard.type('@tabs news');
    await page.waitForTimeout(120);
    const ask = await lastSent(page, 'addressSuggest');
    check(ask && ask.mode === 'tabs' && ask.text === 'news', '"@tabs news" asks in tabs mode for "news" (' + JSON.stringify(ask && { m: ask.mode, t: ask.text }) + ')');
    check(await page.locator('#address-chip').isVisible() && (await page.locator('#address-chip').textContent()) === 'Tabs', 'the chip shows "Tabs"');
    check(await page.locator('#address').inputValue() === 'news', 'the prefix left the field');
    // Enter in a mode with nothing highlighted takes the first row, with its index.
    await page.keyboard.press('Enter');
    await page.waitForTimeout(60);
    const pick = await lastSent(page, 'addressSuggestPick');
    check(pick && pick.index === 0, 'Enter in a mode picks the first row by index (' + JSON.stringify(pick) + ')');
    check(!(await page.locator('#address-chip').isVisible()), 'the chip goes after the pick');

    // Backspace at the start removes the chip.
    await page.click('#address');
    await page.keyboard.press('Control+A');
    await page.keyboard.type('@bookmarks x');
    await page.waitForTimeout(80);
    check(await page.locator('#address-chip').isVisible(), 'the bookmarks chip is shown');
    await page.keyboard.press('Home');
    await page.keyboard.press('Backspace');
    await page.waitForTimeout(80);
    check(!(await page.locator('#address-chip').isVisible()) && (await lastSent(page, 'addressSuggest')).mode == null, 'Backspace at the start removes the chip and asks again without a mode');

    // Shift+Delete on a highlighted history row.
    await page.keyboard.press('Control+A');
    await page.keyboard.type('news');
    await page.waitForTimeout(100);
    const removesBefore = (await sent(page)).filter((m) => m.cmd === 'addressSuggestRemove').length;
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Shift+Delete');
    await page.waitForTimeout(60);
    const rm = await lastSent(page, 'addressSuggestRemove');
    check((await sent(page)).filter((m) => m.cmd === 'addressSuggestRemove').length === removesBefore + 1 && rm.index === 1, 'Shift+Delete on the history row asks to remove row 1 (' + JSON.stringify(rm) + ')');
    check(await page.locator('#address').inputValue() === 'news', 'the bar goes back to the typed text');
    // Not on a row that is no history row (the open tab).
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Shift+Delete');
    await page.waitForTimeout(60);
    check((await sent(page)).filter((m) => m.cmd === 'addressSuggestRemove').length === removesBefore + 1, 'Shift+Delete does nothing on a "Switch to tab" row');
    check(errors.length === 0, 'shell: no errors (' + errors.join('; ') + ')');
    await page.context().close();

    // ---- the popup ----
    const rows = [
      { url: 'https://duckduckgo.com/?q=news', title: 'news', kind: 'search', fill: 'news' },
      { url: 'https://news.example/old', title: 'Old news', kind: 'history', fill: 'https://news.example/old' },
      { url: 'https://news.example/today', title: "Today's news", kind: 'openTab', fill: 'https://news.example/today', tabId: 7 },
      { url: 'https://news.example/phone', title: 'News on the phone', kind: 'syncedTab', fill: 'https://news.example/phone', device: 'Pixel' },
    ];
    const height = 8 + 38 * rows.length;
    for (const theme of ['light', 'dark']) {
      const pp = await openPage(browser, 'https://shell.krunk.invalid/popup.html', { width: 560, height: height }, 1);
      const p = pp.page;
      await p.evaluate(() => { window.__host.autoSimulate = false; });
      await emit(p, { event: 'theme', theme: theme });
      await emit(p, { event: 'popup', content: { kind: 'addressSuggest', selected: 1, entries: rows } });
      await p.waitForSelector('.suggest.addr');
      await p.waitForTimeout(60);
      await shot(p, 'address-rows-0350-' + theme + '.png');
      const tab = p.locator('.suggest.addr[data-kind="openTab"]');
      check(await tab.count() === 1 && (await tab.locator('.addr-badge').textContent()) === 'Switch to tab', theme + ': the open tab row has its "Switch to tab" badge');
      check(await tab.locator('.glyph use').getAttribute('href') === '#m-tab', theme + ': with the tab glyph');
      const synced = p.locator('.suggest.addr[data-kind="syncedTab"]');
      check(await synced.count() === 1 && (await synced.locator('.addr-badge').textContent()) === 'Pixel', theme + ': the synced tab row names its device');
      check(await p.locator('.addr-remove').count() === 1, theme + ': only the history row has a remove button');
      check(await p.locator('.suggest.addr.selected .addr-remove').isVisible(), theme + ': the remove button shows on the highlighted row');
      const last = await p.locator('.suggest.addr').nth(3).boundingBox();
      check(last && last.y + last.height <= height, theme + ': all rows fit the height');
      await p.locator('.suggest.addr.selected .addr-remove').click();
      const rm2 = await lastSent(p, 'addressSuggestRemove');
      check(rm2 && rm2.index === 1, theme + ': the "×" asks to remove row 1');
      check(!(await lastSent(p, 'addressSuggestPick')), theme + ': the "×" does not pick the row');
      await tab.click();
      const pk = await lastSent(p, 'addressSuggestPick');
      check(pk && pk.index === 2 && pk.url === 'https://news.example/today', theme + ': a click on the tab row sends its index');
      check(pp.errors.length === 0, theme + ': popup: no errors (' + pp.errors.join('; ') + ')');
      await pp.context.close();
    }

    // ---- the address-bar menu ----
    const mp = await openPage(browser, 'https://shell.krunk.invalid/popup.html', { width: 240, height: 300 }, 1);
    await mp.page.evaluate(() => { window.__host.autoSimulate = false; });
    await emit(mp.page, { event: 'popup', content: { kind: 'addressMenu', canUndo: false, canCut: false, canCopy: false, canPaste: false, pasteIsUrl: false, canDelete: false, canSelectAll: true, canCopyClean: true } });
    await mp.page.waitForTimeout(80);
    const item = mp.page.locator('button', { hasText: 'Copy clean link' });
    check(await item.count() === 1 && await item.isEnabled(), 'the address-bar menu offers "Copy clean link"');
    await item.click();
    const act = await lastSent(mp.page, 'addressMenuAction');
    check(act && act.action === 'copyCleanLink', 'it sends copyCleanLink');
    await emit(mp.page, { event: 'popup', content: { kind: 'addressMenu', canUndo: false, canCut: false, canCopy: false, canPaste: false, pasteIsUrl: false, canDelete: false, canSelectAll: true, canCopyClean: false } });
    await mp.page.waitForTimeout(80);
    check(await mp.page.locator('button', { hasText: 'Copy clean link' }).isDisabled(), 'disabled on a page without a web address');
    check(mp.errors.length === 0, 'menu: no errors (' + mp.errors.join('; ') + ')');
    await mp.context.close();
  }

  return { testAddressRows0350 };
};
