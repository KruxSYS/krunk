// Krunk 0.32.0 chrome smoke driver (CDP on 127.0.0.1:19870 = the VM's 9222 through ssh -L).
//   node d0320.mjs ev <shell|settings|popup> <js>   evaluate (promises awaited), print the value
//   node d0320.mjs chrome     the shell: active tab opacity/colour, classes, bar heights, scale
//   node d0320.mjs targets    the page targets (url, title)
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
// The hidden spare window has a shell too: the one with tabs, focused, visible, largest wins.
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
const KINDS = {
  shell: (t) => /shell\.krunk\.invalid\/shell/.test(t.url),
  popup: (t) => /shell\.krunk\.invalid\/popup/.test(t.url),
  settings: (t) => /settings/.test(t.url) && !/shell\.krunk\.invalid/.test(t.url),
};
const [step, a1, a2] = process.argv.slice(2);
setTimeout(() => { console.log('TIMEOUT ' + step); process.exit(2); }, 30000);
const show = (v) => console.log(typeof v === 'string' ? v : JSON.stringify(v));
if (step === 'ev') {
  show(await evalIn(KINDS[a1], a2));
} else if (step === 'chrome') {
  show(await evalIn(KINDS.shell, `(() => {
    const a = document.querySelector('.tab.active');
    const cs = (n, p) => n ? getComputedStyle(n)[p] : null;
    const h = (id) => document.getElementById(id).getBoundingClientRect().height;
    return { root: document.documentElement.className, dpr: devicePixelRatio, activeCls: a && a.className, title: a && a.querySelector('.title').textContent,
      titleOpacity: cs(a && a.querySelector('.title'), 'opacity'), favOpacity: cs(a && a.querySelector('.favicon, .spinner'), 'opacity'), titleColor: cs(a && a.querySelector('.title'), 'color'),
      sleeping: [...document.querySelectorAll('.tab.sleeping')].map((t) => t.dataset.id + (t.classList.contains('active') ? '(active)' : '')),
      strip: h('tabstrip'), toolbar: h('toolbar'), bookmarks: h('bookmarks-bar'), tabs: document.querySelectorAll('.tab').length };
  })()`));
} else if (step === 'targets') {
  show((await targets()).map((t) => t.url + ' | ' + t.title));
} else {
  console.log('unknown step');
}
process.exit(0);
