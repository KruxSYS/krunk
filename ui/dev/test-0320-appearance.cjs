// Krunk 0.32.0: Settings → Appearance, the one editor (mock host).
//   NODE_PATH=/usr/lib/node_modules/@playwright/mcp/node_modules node ui/dev/test-0320-appearance.cjs [shots-dir]
'use strict';
const { chromium } = require('playwright');
const path = require('path');
const { openPage, check, summary, settingsMockSource, DEFAULT_SETTINGS } = require('./lib-0320.cjs');

const SHOTS = process.argv[2] || null;
const URL = 'https://krunk.invalid/settings.html#appearance';
const clone = (x) => JSON.parse(JSON.stringify(x));

async function open(browser, o) {
  const s = clone(DEFAULT_SETTINGS);
  if (o && o.appearance) Object.assign(s.appearance, o.appearance);
  const r = await openPage(browser, URL, { viewport: { width: 1100, height: 1800 }, colorScheme: (o && o.scheme) || 'light', setupSource: settingsMockSource(s) });
  await r.page.waitForSelector('.preset-card');
  await r.page.waitForTimeout(200);
  return r;
}
const saved = (page) => page.evaluate(() => window.__settings.settings.appearance);
// The status line once the page has rendered the host's reply (the mock stores the save before
// the page handles the answer; reading at once raced it).
const status = (page, want) => page.waitForFunction((w) => document.getElementById('look-status').textContent === w, want, { timeout: 3000 })
  .then(() => true, () => false);
const waitSaved = (page, fn, arg) => page.waitForFunction(fn, arg, { timeout: 3000 }).then(() => true, () => false);

(async () => {
  const browser = await chromium.launch();
  let { page, context, errors } = await open(browser, { appearance: { extensionPins: { abcdefghijklmnopabcdefghijklmnop: false } } });

  console.log('gallery and "Custom (based on …)"');
  check(await page.locator('.preset-card').count() === 21, 'the gallery has Default and the 20 styles');
  check(await status(page, 'Default') && await page.getAttribute('.preset-card[data-preset="default"]', 'aria-checked') === 'true', 'a fresh profile shows Default');
  await page.click('.preset-card[data-preset="sunset"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.preset === 'sunset'), 'a card saves its style');
  let a = await saved(page);
  check(a.presetBase === 'sunset' && a.tabStyle === 'ombre' && a.toolbarStyle === 'gradient' && a.gradientFrom === '#f97316' && a.accentGlow === true, 'with its values and the base (' + JSON.stringify({ base: a.presetBase, tab: a.tabStyle }) + ')');
  check(await status(page, 'Style: Sunset') && await page.getAttribute('.preset-card[data-preset="sunset"]', 'aria-checked') === 'true', 'status "Style: Sunset", its card checked');
  check(await page.evaluate(() => { const p = document.getElementById('look-preview'); return p.classList.contains('tabs-ombre') && p.classList.contains('bar-gradient') && !!p.style.getPropertyValue('--grad'); }), 'the preview takes the style (ombre strip, gradient toolbar)');
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, 'appearance-test-sunset.png'), clip: { x: 0, y: 0, width: 1100, height: 900 } });
  await page.click('.row:has([data-key="appearance.accent"]) .inline-swatches .swatch[data-color="#16a34a"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.accent === '#16a34a'), 'an accent swatch saves the accent');
  a = await saved(page);
  check(a.preset === '' && a.presetBase === 'sunset' && a.tabStyle === 'ombre', 'an edit after picking a style keeps its values and remembers the base');
  check(await status(page, 'Custom (based on Sunset)') && await page.locator('.preset-card.base[data-preset="sunset"]').count() === 1, 'status "Custom (based on Sunset)", the base card marked');

  console.log('colour chip: popover, swatches, Auto, Esc');
  const chip = '.row:has([data-key="appearance.backgroundColor"])';
  await page.click(chip + ' .cp-swatch');
  check(await page.locator(chip + ' .cp-pop').isVisible() && await page.getAttribute(chip + ' .cp-swatch', 'aria-expanded') === 'true', 'the swatch opens the popover');
  check(await page.locator(chip + ' .cp-pop .swatch[data-color="#e0e7ff"]').count() === 1 && await page.locator(chip + ' .cp-pop .cp-custom input[type=color]').count() === 1 &&
    await page.locator(chip + ' .cp-pop .cp-auto').count() === 1, 'with light-theme swatches, Custom… (the colour dialog) and Auto');
  await page.click(chip + ' .cp-pop .swatch[data-color="#e0e7ff"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.backgroundColor === '#e0e7ff'), 'a popover swatch saves the colour');
  check(await page.locator(chip + ' .cp-pop').isHidden() && await page.evaluate((c) => document.activeElement === document.querySelector(c + ' .cp-swatch'), chip), 'and closes it, the focus back on the swatch');
  await page.keyboard.press('Enter');
  check(await page.locator(chip + ' .cp-pop').isVisible(), 'Enter on the swatch opens it again');
  await page.keyboard.press('Escape');
  check(await page.locator(chip + ' .cp-pop').isHidden() && await page.evaluate((c) => document.activeElement === document.querySelector(c + ' .cp-swatch'), chip), 'Esc closes it, the focus back on the swatch');
  await page.click(chip + ' .cp-swatch');
  await page.click(chip + ' .cp-pop .cp-auto');
  check(await waitSaved(page, () => window.__settings.settings.appearance.backgroundColor === ''), 'Auto empties the colour');
  check(await page.locator(chip + ' .color-picker.is-default').count() === 1 && await page.getAttribute(chip + ' [data-key]', 'placeholder') === 'Auto', 'an empty colour shows as Auto');

  console.log('segmented controls and the rows that follow them');
  await page.click('[data-key="appearance.tabStyle"] button[data-value="solid"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.tabStyle === 'solid'), 'Tab strip → Solid saves tabStyle');
  await page.click('[data-key="appearance.toolbarStyle"] button[data-value="solid"]');
  await waitSaved(page, () => window.__settings.settings.appearance.toolbarStyle === 'solid');
  check(await page.locator('#gradient-colors-row').isHidden() && await page.locator('#strip-color-row').isVisible() && await page.locator('#toolbar-color-row').isVisible(), 'no gradient: no gradient colours; both bar colours shown');
  await page.click('[data-key="appearance.toolbarStyle"] button[data-value="gradient"]');
  await waitSaved(page, () => window.__settings.settings.appearance.toolbarStyle === 'gradient');
  check(await page.locator('#group-toolbar #gradient-colors-row').isVisible() && await page.locator('#toolbar-color-row').isHidden(), 'a gradient toolbar: the gradient editor in the toolbar group, no toolbar colour');
  await page.click('[data-key="appearance.tabStyle"] button[data-value="gradient"]');
  await waitSaved(page, () => window.__settings.settings.appearance.tabStyle === 'gradient');
  check(await page.locator('#group-strip #gradient-colors-row').isVisible() && await page.locator('#strip-color-row').isHidden(), 'and a gradient strip: the editor moves to the tab strip group (shown once)');
  check(await page.locator('#outline-row').isHidden(), 'the outline row only with the outline highlight');
  await page.click('[data-key="appearance.activeHighlight"] button[data-value="outline"]');
  await waitSaved(page, () => window.__settings.settings.appearance.activeHighlight === 'outline');
  check(await page.locator('#outline-row').isVisible(), 'Outline shows its colour and thickness');
  await page.focus('[data-key="appearance.density"] button[aria-checked="true"]');
  await page.keyboard.press('ArrowRight');
  check(await waitSaved(page, () => window.__settings.settings.appearance.density === 'compact'), 'arrow keys move a segmented control (density → compact)');
  await page.click('[data-key="appearance.tabShape"] button[data-value="pill"]');
  await waitSaved(page, () => window.__settings.settings.appearance.tabShape === 'pill');
  check(await page.locator('#tab-radius-row').isHidden() && (await saved(page)).roundedTabs === true, 'Pill: no roundness slider; roundedTabs mirrors the shape for older versions');
  if (SHOTS) {
    await page.focus('[data-key="appearance.tabShape"] button[aria-checked="true"]');
    await page.screenshot({ path: path.join(SHOTS, 'appearance-focus-segmented.png'), clip: await page.locator('#look-layout').boundingBox() });
  }

  console.log('resets');
  a = await saved(page);
  await page.click('.reset-group[data-group="strip"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.tabStyle === 'solid'), 'Tab strip → Reset');
  let b = await saved(page);
  check(b.stripColor === '' && b.backgroundColor === '' && b.accent === a.accent && b.toolbarStyle === a.toolbarStyle && b.density === a.density, 'resets only the strip\'s keys');
  await page.click('.reset-group[data-group="buttons"]');
  const reset = page.locator('#reset-appearance');
  await reset.click();
  check(await reset.textContent() === 'Click again to reset all' && (await saved(page)).accent === '#16a34a', 'Reset all: the first click asks again, nothing changes yet');
  await page.locator('#filter').focus();
  check(await reset.textContent() === 'Reset all appearance', 'leaving the button disarms it');
  await reset.focus();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  check(await waitSaved(page, () => window.__settings.settings.appearance.accent === '' && window.__settings.settings.appearance.density === 'normal'), 'Enter, Enter: everything back to the defaults');
  b = await saved(page);
  const def = clone(DEFAULT_SETTINGS.appearance);
  const diff = Object.keys(def).filter((k) => k !== 'extensionPins' && JSON.stringify(b[k]) !== JSON.stringify(def[k]));
  check(diff.length === 0, 'every appearance key equals Krunk\'s default (core Appearance::default) ' + (diff.length ? diff.join(',') : ''));
  check(JSON.stringify(b.extensionPins) === '{"abcdefghijklmnopabcdefghijklmnop":false}' && (await page.evaluate(() => window.__settings.settings.theme)) === 'system', 'the extension pins and the theme stay');
  await page.waitForFunction(() => document.getElementById('reset-appearance-note').textContent && document.getElementById('look-status').textContent === 'Default', null, { timeout: 3000 }).catch(() => {});
  check((await page.textContent('#reset-appearance-note')).startsWith('Appearance reset') && await page.getAttribute('#reset-appearance-note', 'aria-live') === 'polite', 'a live note says it is done');
  check(await status(page, 'Default'), 'and the status is Default again');

  console.log('keyboard: the gallery');
  await page.focus('.preset-card[data-preset="default"]');
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  check(await page.evaluate(() => document.activeElement.dataset.preset) === 'sunset', 'arrow keys move between the cards');
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, 'appearance-focus-gallery.png'), clip: await page.locator('#style-card').boundingBox() });
  await page.keyboard.press('Enter');
  check(await waitSaved(page, () => window.__settings.settings.appearance.preset === 'sunset'), 'Enter picks the focused style');

  console.log('search');
  const words = ['accent', 'gradient', 'ombre', 'glass', 'preset', 'style', 'background', 'window colour', 'strip', 'toolbar colour', 'outline', 'glow',
    'title colour', 'density', 'compact', 'font size', 'tab shape', 'pill', 'roundness', 'lines under', 'home button', 'downloads button', 'zoom indicator',
    'extensions button', 'vpn button', 'shield', 'agent button', 'theme', 'dark', 'sunset'];
  const missing = [];
  for (const w of words) {
    await page.fill('#filter', w);
    const n = await page.evaluate(() => Array.from(document.querySelectorAll('[data-tab="appearance"] .row.setting')).filter((r) => r.offsetParent !== null).length);
    if (!n) missing.push(w);
  }
  await page.fill('#filter', '');
  check(missing.length === 0, 'searching finds a control for each of ' + words.length + ' words' + (missing.length ? ' (none for: ' + missing.join(', ') + ')' : ''));
  check(errors.length === 0, 'no console errors (' + errors.join(' | ') + ')');
  await context.close();

  console.log('an older profile with its own colours');
  ({ page, context, errors } = await open(browser, { scheme: 'dark', appearance: { accent: '#db2777', toolbarColor: '#1e1b4b', stripColor: '#0f172a', backgroundColor: '#111827',
    tabStyle: 'ombre', toolbarStyle: 'glass', gradientFrom: '#f97316', gradientVia: '#ec4899', gradientTo: '#8b5cf6', gradientAngle: 135, tabShape: 'square',
    activeHighlight: 'outline', accentGlow: true, barBorders: false, activeOutlineColor: '#22d3ee', activeOutlineWidth: 3, tabTextColor: '#e5e7eb', activeTabTextColor: '#ffffff', preset: '' } }));
  const shown = await page.evaluate(() => {
    const v = (k) => document.querySelector('[data-key="appearance.' + k + '"]').value;
    return { accent: v('accent'), toolbar: v('toolbarColor'), window: v('backgroundColor'), tab: v('tabStyle'), bar: v('toolbarStyle'), from: v('gradientFrom'), hl: v('activeHighlight'),
      shape: v('tabShape'), outline: v('activeOutlineColor'), text: v('tabTextColor'), status: document.getElementById('look-status').textContent };
  });
  check(shown.accent === '#db2777' && shown.toolbar === '#1e1b4b' && shown.window === '#111827' && shown.tab === 'ombre' && shown.bar === 'glass' && shown.from === '#f97316' &&
    shown.hl === 'outline' && shown.shape === 'square' && shown.outline === '#22d3ee' && shown.text === '#e5e7eb', 'every value of a 0.31 look shows in the editor (' + JSON.stringify(shown) + ')');
  check(shown.status === 'Custom', 'its status: Custom (no style to name)');
  await page.click('[data-key="appearance.gradientAngle"]');
  check(await waitSaved(page, () => window.__settings.settings.appearance.gradientAngle !== 135), 'an edit (the gradient angle) saves');
  a = await saved(page);
  check(a.toolbarColor === '#1e1b4b' && a.tabTextColor === '#e5e7eb' && a.activeOutlineWidth === 3 && a.barBorders === false, 'the other colours and options are still there after a save');
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, 'appearance-old-profile-dark.png'), clip: { x: 0, y: 0, width: 1100, height: 1500 } });
  check(errors.length === 0, 'no console errors (' + errors.join(' | ') + ')');
  await context.close();

  await browser.close();
  process.exit(summary() ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
