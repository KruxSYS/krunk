// CDP probe of chromium-session-history.patch (Page.krunkGetNavigationState / krunkRestoreNavigation)
// against a Krunk test build with its DevTools port, e.g. the VM's 9222 through
// `ssh -L 19870:127.0.0.1:9222 windows` (see probe-session-history.md).
//   node probe-session-history.mjs [base=http://127.0.0.1:19870] [pages=http://127.0.0.1:18115] [outdir=.] [names=a.html,b.html,pw.html]
// Writes get.json, restore-in.json, restore-out.json, after.json and probe.json (the verdict) to outdir.
import { writeFileSync, mkdirSync } from 'node:fs';
const [base = 'http://127.0.0.1:19870', pages = 'http://127.0.0.1:18115', out = '.', names = 'a.html,b.html,pw.html'] = process.argv.slice(2);
mkdirSync(out, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const save = (name, v) => writeFileSync(`${out}/${name}`, JSON.stringify(v, null, 2) + '\n');
setTimeout(() => { console.log('TIMEOUT'); process.exit(2); }, 120000);
const list = async () => (await (await fetch(base + '/json/list')).json()).filter((t) => t.type === 'page');
function connect(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url); let n = 0; const wait = new Map();
    ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && wait.has(d.id)) { wait.get(d.id)(d); wait.delete(d.id); } };
    ws.onerror = reject;
    ws.onopen = () => resolve({
      send: (method, params = {}) => new Promise((r) => { const id = ++n; wait.set(id, r); ws.send(JSON.stringify({ id, method, params })); }),
      close: () => ws.close(),
    });
  });
}
const href = async (s) => (await s.send('Runtime.evaluate', { expression: 'location.href', returnByValue: true })).result?.result?.value;
async function loaded(s, url) {
  for (let i = 0; i < 40; i++) { if ((await href(s)) === url) { await sleep(400); return true; } await sleep(250); }
  return false;
}
const isContent = (t) => !/shell\.krunk\.invalid/.test(t.url) && !/^devtools:/.test(t.url);

// Tab 1: three pages, then a scroll on the last one (lands in its PageState).
const before = await list();
let tab1 = before.find((t) => isContent(t) && /^http/.test(t.url)) || before.find(isContent);
if (!tab1) throw new Error('no content tab');
const s1 = await connect(tab1.webSocketDebuggerUrl);
const urls = names.split(',').map((n) => `${pages}/${n}`);
for (const u of urls) { await s1.send('Page.navigate', { url: u }); await loaded(s1, u); }
await s1.send('Runtime.evaluate', { expression: 'document.body.style.minHeight = "4000px"; scrollTo(0, 1234); scrollY' });
await sleep(600);
// Navigating back once more makes the current entry not the last one.
await s1.send('Runtime.evaluate', { expression: 'history.back()' });
await loaded(s1, urls[1]);
const got = await s1.send('Page.krunkGetNavigationState');
save('get.json', got);
const state = got.result;
if (!state) throw new Error('krunkGetNavigationState failed: ' + JSON.stringify(got.error));

// A fresh tab at about:blank: Target.createTarget, else a popup of tab 1.
const browser = await connect((await (await fetch(base + '/json/version')).json()).webSocketDebuggerUrl);
let created = await browser.send('Target.createTarget', { url: 'about:blank' });
let how = 'Target.createTarget';
if (!created.result) {
  how = 'window.open (Target.createTarget: ' + JSON.stringify(created.error) + ')';
  await s1.send('Runtime.evaluate', { expression: 'window.open("about:blank", "_blank"), 1', userGesture: true });
}
let tab2 = null;
for (let i = 0; i < 40 && !tab2; i++) {
  await sleep(250);
  tab2 = (await list()).find((t) => (created.result ? t.id === created.result.targetId : t.url === 'about:blank' && !before.some((b) => b.id === t.id)));
}
if (!tab2) throw new Error('no fresh tab (' + how + ')');
const s2 = await connect(tab2.webSocketDebuggerUrl);
const fresh = await s2.send('Page.getNavigationHistory');
const params = { entries: state.entries, currentIndex: state.currentIndex };
save('restore-in.json', { method: 'Page.krunkRestoreNavigation', params, freshTabHistory: fresh.result || fresh.error, how });
const restored = await s2.send('Page.krunkRestoreNavigation', params);
const target = state.entries[state.currentIndex].url;
const landed = await loaded(s2, target);
const after = await s2.send('Page.krunkGetNavigationState');
const scroll = (await s2.send('Runtime.evaluate', { expression: 'scrollY', returnByValue: true })).result?.result?.value;
// The page's own view of the restored list.
const historyLength = (await s2.send('Runtime.evaluate', { expression: 'history.length', returnByValue: true })).result?.result?.value;
// Back in the restored tab: must reach the entry before the current one.
await s2.send('Runtime.evaluate', { expression: 'history.back()' });
const backOk = await loaded(s2, state.entries[state.currentIndex - 1]?.url);
// Forward twice: the last entry, with its scroll position from the PageState.
await s2.send('Runtime.evaluate', { expression: 'history.go(2)' });
const fwdOk = await loaded(s2, state.entries[state.entries.length - 1].url);
await sleep(800);
const fwdScroll = (await s2.send('Runtime.evaluate', { expression: 'scrollY', returnByValue: true })).result?.result?.value;
// Guard: the tab has a history of its own now; bad params.
const again = await s2.send('Page.krunkRestoreNavigation', params);
const bad = await s2.send('Page.krunkRestoreNavigation', { entries: state.entries, currentIndex: state.entries.length });
// Go back to the restored current entry for the screenshot.
await s2.send('Runtime.evaluate', { expression: 'history.go(-1)' });
await loaded(s2, target);
await s2.send('Page.bringToFront');
save('restore-out.json', restored);
save('after.json', { getAfterRestore: after, historyAfterRestore: (await s2.send('Page.getNavigationHistory')).result });
const sameUrls = JSON.stringify(after.result?.entries.map((e) => e.url)) === JSON.stringify(state.entries.map((e) => e.url));
const verdict = {
  how,
  getEntries: state.entries.map((e) => ({ url: e.url, transitionType: e.transitionType, pageStateBytes: e.pageState ? e.pageState.length : 0 })),
  getCurrentIndex: state.currentIndex,
  restoreResult: restored.error || 'ok',
  landedOnCurrent: landed,
  currentIndexAfter: after.result?.currentIndex,
  currentIndexMatches: after.result?.currentIndex === state.currentIndex,
  sameUrls,
  noAboutBlankLeft: !after.result?.entries.some((e) => e.url === 'about:blank'),
  scrollAtCurrent: scroll,
  historyLength,
  historyLengthMatches: historyLength === state.entries.length,
  backWorks: backOk,
  forwardToLast: fwdOk,
  scrollRestoredOnLast: fwdScroll,
  secondRestore: again.error || again.result,
  outOfRange: bad.error || bad.result,
};
save('probe.json', verdict);
console.log(JSON.stringify(verdict, null, 2));
s1.close(); s2.close(); browser.close();
process.exit(0);
