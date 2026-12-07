// A colour picker for Krunk's pages (0.7.0, R3). It wraps an existing text field (the value the
// page saves): every pick goes into that field and fires its `input` and `change` events, live
// while the colour dialog moves (at most every `liveMs`).
//
// 0.32.0, a chip: [swatch][hex field][×]. The swatch shows the colour, or a hatched disc while
// the field is empty (Auto: the theme decides); it opens a popover with swatches that suit the
// theme, "Custom…" (Windows' colour dialog) and "Auto". Esc closes it and the focus goes back to
// the swatch. `inline: true` also keeps a row of quick swatches next to the chip (the accent,
// the new tab page's own panel).
//
//   ColorPicker.attach(textInput, { presets: ['#2563eb', …] | { light: […], dark: […] }, label, inline, liveMs, resetLabel })
(function () {
  'use strict';
  const HEX = /^#[0-9a-fA-F]{6}$/;
  let open = null; // the picker whose popover is open

  function dark() {
    const root = document.documentElement;
    if (root.classList.contains('dark')) return true;
    if (root.classList.contains('light')) return false;
    return matchMedia('(prefers-color-scheme: dark)').matches;
  }

  function attach(input, options) {
    const opts = options || {};
    const el = LB.el;
    const name = opts.label || 'Colour';
    const presetsFor = function () {
      const p = opts.presets || [];
      return Array.isArray(p) ? p : (dark() ? p.dark : p.light) || [];
    };
    const wrap = el('span', { class: 'color-picker' + (opts.inline ? ' inline' : ' compact') });
    input.parentNode.insertBefore(wrap, input);
    if (!input.placeholder) input.placeholder = 'Auto';

    function swatchButton(c) {
      const b = el('button', { type: 'button', class: 'swatch' + (c ? '' : ' default'), title: c || 'Auto', 'aria-label': c || 'Auto', 'data-color': c });
      if (c) b.style.setProperty('--c', c);
      b.addEventListener('click', function () { set(c, true); if (b.closest('.cp-pop')) close(true); });
      return b;
    }
    // Quick swatches next to the chip (inline pickers).
    const quick = el('span', { class: 'swatches inline-swatches', role: 'group', 'aria-label': name + ' presets' });
    if (opts.inline) {
      presetsFor().forEach(function (c) { quick.appendChild(swatchButton(c)); });
      wrap.appendChild(quick);
    }
    const dot = el('button', { type: 'button', class: 'cp-swatch', 'aria-haspopup': 'dialog', 'aria-expanded': 'false',
      title: 'Choose a colour', 'aria-label': name + ': choose a colour' });
    const picker = el('input', { type: 'color', class: 'color-input', tabindex: '-1', 'aria-label': name + ': custom colour' });
    const custom = el('label', { class: 'btn small cp-custom' }, [picker, el('span', { text: 'Custom…' })]);
    const auto = el('button', { type: 'button', class: 'btn small cp-auto', text: 'Auto' });
    const popSwatches = el('span', { class: 'swatches', role: 'group', 'aria-label': name + ' swatches' });
    const pop = el('div', { class: 'cp-pop', role: 'dialog', 'aria-label': name, hidden: '' }, [popSwatches, el('div', { class: 'cp-pop-row' }, [custom, auto])]);
    const reset = el('button', { type: 'button', class: 'btn small reset-color', text: opts.inline && opts.resetLabel ? opts.resetLabel : '×',
      title: 'Back to Auto', 'aria-label': name + ': back to Auto' });
    wrap.appendChild(dot);
    wrap.appendChild(input);
    wrap.appendChild(reset);
    wrap.appendChild(pop);

    let timer = null, pending = null;
    function fire(final) {
      input.dispatchEvent(new Event('input', { bubbles: true }));
      if (final) input.dispatchEvent(new Event('change', { bubbles: true }));
    }
    function set(value, final) {
      input.value = value;
      sync();
      if (final) { clearTimeout(timer); timer = null; pending = null; fire(true); return; }
      pending = value;
      if (!timer) {
        timer = setTimeout(function () { timer = null; if (pending !== null) { pending = null; fire(true); } }, opts.liveMs || 120);
      }
    }
    function sync() {
      const v = input.value.trim().toLowerCase();
      if (HEX.test(v)) { picker.value = v; dot.style.setProperty('--cp', v); } else dot.style.removeProperty('--cp');
      wrap.classList.toggle('is-default', !v);
      wrap.querySelectorAll('.swatch').forEach(function (b) { b.classList.toggle('on', (b.dataset.color || '') === v); });
      reset.disabled = !v;
      auto.disabled = !v;
    }
    function openPop() {
      if (open && open !== api) open.close(false);
      popSwatches.textContent = '';
      presetsFor().filter(Boolean).forEach(function (c) { popSwatches.appendChild(swatchButton(c)); });
      sync();
      pop.hidden = false;
      dot.setAttribute('aria-expanded', 'true');
      open = api;
      const first = pop.querySelector('.swatch.on') || pop.querySelector('.swatch, .cp-custom');
      if (first) first.focus();
    }
    function close(refocus) {
      if (pop.hidden) return;
      pop.hidden = true;
      dot.setAttribute('aria-expanded', 'false');
      if (open === api) open = null;
      if (refocus) dot.focus();
    }
    dot.addEventListener('click', function () { if (pop.hidden) openPop(); else close(true); });
    pop.addEventListener('keydown', function (e) {
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(true); return; }
      // Arrow keys move between the swatches and the buttons.
      const list = Array.from(pop.querySelectorAll('.swatch, .cp-custom, .cp-auto:not(:disabled)'));
      const i = list.indexOf(document.activeElement);
      const d = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
      if (d && i >= 0) { e.preventDefault(); list[(i + d + list.length) % list.length].focus(); }
    });
    // "Custom…": the label opens the dialog; Enter or Space on it too.
    custom.tabIndex = 0;
    custom.addEventListener('keydown', function (e) { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); picker.click(); } });
    picker.addEventListener('input', function () { set(picker.value, false); });
    picker.addEventListener('change', function () { set(picker.value, true); });
    auto.addEventListener('click', function () { set('', true); close(true); });
    reset.addEventListener('click', function () { set('', true); });
    // A click or the focus elsewhere closes it.
    document.addEventListener('mousedown', function (e) { if (!pop.hidden && !wrap.contains(e.target)) close(false); });
    wrap.addEventListener('focusout', function (e) {
      if (!pop.hidden && e.relatedTarget && !wrap.contains(e.relatedTarget)) close(false);
    });
    input.addEventListener('input', sync);
    input.addEventListener('change', sync);
    const api = { sync: sync, wrap: wrap, close: close, open: openPop };
    sync();
    return api;
  }

  window.ColorPicker = { attach: attach };
})();
