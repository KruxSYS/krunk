// krunk://restore (0.36.0): after two unclean exits in a row the saved session is not opened by
// itself. Every window and tab is listed with a checkbox (all checked); "Restore selected" opens
// the checked ones, "Start fresh" none. Only this page may read and choose the session.
(function () {
  'use strict';
  const box = document.getElementById('windows');
  const restore = document.getElementById('restore');
  const fresh = document.getElementById('fresh');
  let windows = [];

  function render() {
    box.replaceChildren();
    windows.forEach(function (w, wi) {
      const all = LB.el('input', { type: 'checkbox', checked: true, 'data-window': String(wi) });
      const list = LB.el('ul', { class: 'tabs' });
      w.tabs.forEach(function (t, ti) {
        const cb = LB.el('input', { type: 'checkbox', checked: true, 'data-window': String(wi), 'data-tab': String(ti) });
        cb.addEventListener('change', function () { sync(wi); });
        list.appendChild(LB.el('li', {}, [LB.el('label', {}, [
          cb,
          LB.el('span', { class: 't', text: (t.pinned ? 'Pinned: ' : '') + (t.title || t.url || 'New tab') }),
          LB.el('span', { class: 'u', text: t.url || '' }),
        ])]));
      });
      all.addEventListener('change', function () {
        list.querySelectorAll('input').forEach(function (c) { c.checked = all.checked; });
        update();
      });
      const n = w.tabs.length;
      box.appendChild(LB.el('section', { class: 'window' }, [
        LB.el('label', {}, [all, LB.el('span', { text: 'Window ' + (wi + 1) + ' · ' + n + (n === 1 ? ' tab' : ' tabs') })]),
        list,
      ]));
    });
    update();
  }

  // A window's own box follows its tabs.
  function sync(wi) {
    const tabs = box.querySelectorAll('input[data-window="' + wi + '"][data-tab]');
    const head = box.querySelector('input[data-window="' + wi + '"]:not([data-tab])');
    const on = Array.prototype.filter.call(tabs, function (c) { return c.checked; }).length;
    head.checked = on === tabs.length;
    head.indeterminate = on > 0 && on < tabs.length;
    update();
  }

  function picks() {
    return windows.map(function (w, wi) {
      const out = [];
      box.querySelectorAll('input[data-window="' + wi + '"][data-tab]').forEach(function (c) {
        if (c.checked) out.push(Number(c.dataset.tab));
      });
      return out;
    });
  }

  function update() {
    restore.disabled = !picks().some(function (p) { return p.length > 0; });
  }

  function done() { restore.disabled = true; fresh.disabled = true; }

  restore.addEventListener('click', function () {
    done();
    LB.post('restoreSessionChoose', { picks: picks(), fresh: false });
  });
  fresh.addEventListener('click', function () {
    done();
    LB.post('restoreSessionChoose', { picks: [], fresh: true });
  });

  LB.post('ready');
  LB.request('restoreSessionInfo').then(function (info) {
    windows = (info && info.windows) || [];
    if (!windows.length) {
      box.textContent = 'There is nothing to restore.';
      done();
      return;
    }
    render();
    restore.focus();
  });
})();
