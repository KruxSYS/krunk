// Krunk 0.35.0 toolbar smoke driver (CDP on 127.0.0.1:19870 = the VM's 9222 through ssh -L).
//   node d0310.mjs rect <css selector>   centre of a shell element in CSS px ("x y"), or "none"
//   node d0310.mjs toolbar               the toolbar: shown buttons, overflowed ones, Back/Forward state
//   node d0310.mjs popup                 the open popup's kind and text
//   node d0310.mjs pclick <text>         click the popup item whose text starts with <text>
//   node d0310.mjs pclick-item <id>      click the overflow row [data-item=<id>]
//   node d0310.mjs ext-install           krunk://extensions: press "Install from file…"
//   node d0310.mjs ext-list              krunk://extensions: names, enabled, pinned
//   node d0310.mjs tabs                  the page targets (url, title)
//   node d0310.mjs hide                  close the popup
const base = 'http://127.0.0.1:19870';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function targets() { return (await (await fetch(base + '/json/list')).json()).filter((t) => t.type === 'page'); }
function session(t) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(t.webSocketDebuggerUrl); let n = 0; const wait = new Map();
    ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && wait.has(d.id)) { wait.get(d.id)(d); wait.delete(d.id); } };
    ws.onerror = reject;
    ws.onopen = () => resolve({ send: (method, params = {}) => new Promise((r) => { const id = ++n; wait.set(id, r); ws.send(JSON.stringify({ id, method, params })); }), close: () => ws.close() });
  });
}
// Krunk keeps a hidden spare window and tab: a shell with tabs wins (the spare's has none), then
// the focused, visible, largest target.
async function find(pred) {
  for (let i = 0; i < 40; i++) {
    const all = (await targets()).filter(pred);
    let best = null, score = -1;
    for (const t of all) {
      const s = await session(t);
      const r = await s.send('Runtime.evaluate', { expression: '(document.querySelector(".tab:not(.ghost)") ? 1e10 : 0) + (document.hasFocus() ? 1e9 : 0) + (document.visibilityState === "visible" ? 1e8 : 0) + innerWidth * innerHeight', returnByValue: true });
      s.close();
      const v = r.result?.result?.value ?? 0;
      if (v > score) { score = v; best = t; }
    }
    if (best) return best;
    await sleep(250);
  }
  throw new Error('no target');
}
async function evalIn(pred, expr) {
  const s = await session(await find(pred));
  const r = await s.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
  s.close();
  return r.result?.exceptionDetails ? 'EXC ' + (r.result.exceptionDetails.exception?.description || r.result.exceptionDetails.text) : r.result?.result?.value;
}
const isShell = (t) => /shell\.krunk\.invalid\/shell/.test(t.url);
const isPopup = (t) => /shell\.krunk\.invalid\/popup/.test(t.url);
const isExtPage = (t) => /^krunk:\/\/extensions|extensions\.html/.test(t.url);
const [step, arg] = process.argv.slice(2);
// No step may hang the pass.
setTimeout(() => { console.log('TIMEOUT ' + step); process.exit(2); }, 30000);
const popupState = `JSON.stringify({ kind: document.getElementById('root').dataset.kind || null, text: document.getElementById('root').innerText.slice(0, 600) })`;
if (step === 'rect') {
  console.log(await evalIn(isShell, `(() => { const e = document.querySelector(${JSON.stringify(arg)}); if (!e || !e.offsetParent) return 'none'; const r = e.getBoundingClientRect(); return Math.round(r.x + r.width / 2) + ' ' + Math.round(r.y + r.height / 2); })()`));
} else if (step === 'toolbar') {
  console.log(await evalIn(isShell, `JSON.stringify((() => {
    const name = (b) => b.dataset.ext ? 'ext:' + b.title : b.id;
    const all = [...document.querySelectorAll('#toolbar button.tb, button.tb')].filter((b, i, a) => a.indexOf(b) === i);
    return {
      width: innerWidth, dpr: devicePixelRatio,
      shown: all.filter((b) => b.offsetParent && !b.classList.contains('ovf')).map(name),
      overflowed: all.filter((b) => b.classList.contains('ovf')).map(name),
      hiddenAttr: all.filter((b) => b.hidden).map(name),
      back: document.getElementById('back').disabled ? 'disabled' : 'enabled',
      forward: document.getElementById('forward').disabled ? 'disabled' : 'enabled',
      omnibox: !!(document.getElementById('address') || document.querySelector('input'))?.offsetParent,
      tabs: [...document.querySelectorAll('.tab')].map((t) => (t.classList.contains('active') ? '*' : '') + (t.title || t.textContent).trim().slice(0, 40)),
    };
  })())`));
} else if (step === 'popup') {
  console.log(await evalIn(isPopup, popupState));
} else if (step === 'pclick') {
  // 0.35.0: a substring of the text (rows start with an icon glyph).
  console.log(await evalIn(isPopup, `(() => { const b = [...document.querySelectorAll('button')].find((x) => x.textContent.includes(${JSON.stringify(arg)})); if (!b) return 'missing'; b.click(); return 'clicked ' + b.textContent.trim().slice(0, 80); })()`));
} else if (step === 'pclick-item') {
  console.log(await evalIn(isPopup, `(() => { const b = document.querySelector('[data-item=${JSON.stringify(arg)}]'); if (!b) return 'missing'; b.click(); return 'clicked'; })()`));
} else if (step === 'ext-install') {
  // Deferred: the host opens the (modal) file dialog while the call is still pending, and the
  // evaluate would not return until the dialog closes.
  console.log(await evalIn(isExtPage, `(setTimeout(() => document.getElementById('install-file').click(), 300), 'clicking')`));
} else if (step === 'ext-list') {
  console.log(await evalIn(isExtPage, `LB.request('extList').then((r) => JSON.stringify((r.extensions || r).map((x) => ({ id: x.id, name: x.name, enabled: x.enabled, pinned: x.pinned }))))`));
} else if (step === 'tabs') {
  console.log(JSON.stringify((await targets()).filter((t) => !/shell\.krunk\.invalid/.test(t.url)).map((t) => t.url + ' | ' + t.title)));
} else if (step === 'rows') {
  // 0.35.0: the address-bar popup's rows: kind, title, badge.
  console.log(await evalIn(isPopup, `JSON.stringify([...document.querySelectorAll('.suggest.addr')].map((b) => (b.dataset.kind || '?') + ': ' + (b.querySelector('.title') || b).textContent.trim().slice(0, 50) + (b.querySelector('.addr-badge') ? ' [' + b.querySelector('.addr-badge').textContent + ']' : '')))`));
} else if (step === 'address') {
  console.log(await evalIn(isShell, `JSON.stringify({ value: document.getElementById('address').value, chip: document.getElementById('address-chip').hidden ? null : document.getElementById('address-chip').textContent, site: document.getElementById('site-icon').textContent.trim() })`));
} else if (step === 'pval') {
  // A value in the page tab (the non-shell, non-popup target whose URL contains `arg`).
  const sel = process.argv[4];
  console.log(await evalIn((t) => !/shell\.krunk\.invalid/.test(t.url) && t.url.includes(arg), sel));
} else if (step === 'shellh') {
  // The shell's height in CSS px (toolbar, plus the bookmarks bar when shown): where pages start.
  console.log(await evalIn(isShell, `String(innerHeight)`));
} else if (step === 'hide') {
  console.log(await evalIn(isPopup, `(LB.post('hidePopup'), 'ok')`));
} else {
  console.log('unknown step');
}
process.exit(0);
