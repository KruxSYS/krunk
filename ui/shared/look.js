// Krunk 0.32.0: Settings → Appearance applied to a piece of browser chrome (ui/shared/chrome.css):
// colours as CSS variables, density, shape, styles and highlights as classes. Used by the shell
// (on <html>) and by the live preview on the settings page (on its .kc box).
//
//   KrunkLook.apply(rootElement, appearance, colors)
//
// `colors` are the host's readable colours for the appearance (core::color ThemeColors::for_shell:
// text on the custom colours, the gradient's stops and text, the private tabs' title colours).
(function () {
  'use strict';
  const STYLES = ['solid', 'gradient', 'ombre', 'glass'];
  const SHAPES = ['rounded', 'square', 'pill'];
  const HIGHLIGHTS = ['fill', 'underline', 'outline', 'none'];

  function apply(root, a, colors) {
    if (!root || !a) return;
    const set = (name, v) => { if (v) root.style.setProperty(name, v); else root.style.removeProperty(name); };
    const c = colors || {};
    set('--accent', a.accent);
    set('--accent-fg', c.accentFg);
    set('--toolbar-bg', a.toolbarColor);
    set('--toolbar-fg', c.toolbarFg);
    set('--strip-bg', a.stripColor);
    set('--strip-fg', c.stripFg);
    // The window's own colour (behind the tabs): the chrome's only, never a page's (0.32.0).
    set('--k-window', a.backgroundColor);
    set('--bg-fg', c.backgroundFg);
    root.classList.toggle('custom-strip', !!(c.stripFg || c.backgroundFg));
    root.classList.toggle('compact', a.density === 'compact');
    // 0.15.0 styles; `roundedTabs` alone is what 0.14 and earlier send.
    const tabStyle = a.tabStyle || 'solid', barStyle = a.toolbarStyle || 'solid';
    STYLES.forEach(function (s) {
      root.classList.toggle('tabs-' + s, tabStyle === s);
      root.classList.toggle('bar-' + s, barStyle === s && s !== 'ombre');
    });
    const g = c.gradient || {};
    const stops = Array.isArray(g.stops) ? g.stops : [];
    const angle = Number.isFinite(a.gradientAngle) ? a.gradientAngle : 90;
    set('--grad', stops.length > 1 ? 'linear-gradient(' + angle + 'deg, ' + stops.join(', ') + ')' : '');
    set('--grad-fg', g.fg);
    set('--ombre-fg', g.ombreFg);
    // 0.32.0: the veil under that text (darker where light text needs it; half while hovered).
    const veil = Number.isFinite(g.ombreVeil) ? g.ombreVeil / 100 : 0;
    set('--ombre-veil', veil ? 'rgba(0, 0, 0, ' + veil + ')' : '');
    set('--ombre-veil-hover', veil ? 'rgba(0, 0, 0, ' + veil / 2 + ')' : '');
    const shape = a.tabShape || (a.roundedTabs === false ? 'square' : 'rounded');
    SHAPES.forEach(function (s) { root.classList.toggle('shape-' + s, shape === s); });
    root.classList.toggle('square-tabs', shape === 'square');
    set('--tab-radius', shape === 'rounded' && Number.isFinite(a.tabRadius) ? a.tabRadius + 'px' : '');
    const hl = a.activeHighlight || 'fill';
    HIGHLIGHTS.forEach(function (s) { root.classList.toggle('hl-' + s, hl === s); });
    root.classList.toggle('accent-glow', !!a.accentGlow);
    root.classList.toggle('no-bar-borders', a.barBorders === false);
    set('--outline-c', a.activeOutlineColor);
    set('--outline-w', Number.isFinite(a.activeOutlineWidth) ? a.activeOutlineWidth + 'px' : '');
    set('--tab-text', a.tabTextColor);
    set('--active-tab-text', a.activeTabTextColor);
    root.classList.toggle('tab-text', !!a.tabTextColor);
    // 0.16.0: the private tabs' title colours for both themes.
    const pv = c.private || {};
    [['light', 'l'], ['dark', 'd']].forEach(function (t) {
      const p = pv[t[0]] || {}, v = '--private-' + t[1] + '-';
      set(v + 'fg', p.fg);
      set(v + 'hover-fg', p.hoverFg);
      set(v + 'hover-bg', p.hoverBg);
      set(v + 'active-fg', p.activeFg);
      set(v + 'ghost-fg', p.ghostFg);
    });
    // The UI font size (13 px is the design size).
    root.style.fontSize = a.uiFontPx && a.uiFontPx !== 13 ? a.uiFontPx + 'px' : '';
  }

  // The window-wide gradient inside a box that is not the window (the preview): each gradient
  // surface paints the box-sized gradient from its own offset (chrome.css --k-gpos/--k-gsize;
  // the shell paints it fixed to the window instead).
  function placeGradient(root) {
    const box = root.getBoundingClientRect();
    root.style.setProperty('--k-gatt', 'scroll');
    root.style.setProperty('--k-gsize', box.width + 'px ' + box.height + 'px');
    root.querySelectorAll('.k-strip, .k-bar, .k-bmbar, .tab').forEach(function (n) {
      const r = n.getBoundingClientRect();
      n.style.setProperty('--k-gpos', (box.left - r.left) + 'px ' + (box.top - r.top) + 'px');
      if (n.classList.contains('tab')) {
        const flare = parseFloat(getComputedStyle(n, '::after').left) || 0;
        n.style.setProperty('--k-gpos-a', (box.left - r.left - flare) + 'px ' + (box.top - r.top) + 'px');
      }
    });
  }

  window.KrunkLook = { apply: apply, placeGradient: placeGradient };
})();
