// Krunk 0.36.0 (bounce trackers, docs/TRACKING_PROTECTION.md): tells the browser about the
// document's first trusted pointer press (a user activation of the site) and whether the page
// wrote a cookie or web storage (the evidence of a stateful client bounce). Main frame of web
// pages only; each signal at most once per document; nothing on the page is changed (state is
// compared with what was there at the start, a few times in the first seconds and when the page
// is left); no global.
'use strict';
if (typeof __lbHost !== 'object' || !__lbHost) return;
if (window.top !== window) return;
if (location.protocol !== 'https:' && location.protocol !== 'http:') return;
if (/(^|\.)krunk\.invalid$/.test(location.hostname)) return;
var host = __lbHost;

function press(e) {
  if (!e.isTrusted) return;
  removeEventListener('pointerdown', press, true);
  host.postMessage({ lb: 'activated' });
}
addEventListener('pointerdown', press, true);

function cookies() { try { return document.cookie; } catch (e) { return ''; } }
function storageSize() {
  var n = 0;
  try { n += localStorage.length; } catch (e) { /* opaque origin or blocked */ }
  try { n += sessionStorage.length; } catch (e) { /* same */ }
  return n;
}
function databases(then) {
  try {
    if (indexedDB && indexedDB.databases) {
      indexedDB.databases().then(function (l) { then(l.length); }, function () { then(-1); });
      return;
    }
  } catch (e) { /* no IndexedDB */ }
  then(-1);
}

var startCookies = cookies(), startStorage = storageSize(), startDbs = -1;
var cookieSent = false, storageSent = false;
databases(function (n) { startDbs = n; });

function check() {
  if (!cookieSent && cookies() !== startCookies) {
    cookieSent = true;
    host.postMessage({ lb: 'stored', what: 'cookie' });
  }
  if (!storageSent && storageSize() !== startStorage) {
    storageSent = true;
    host.postMessage({ lb: 'stored', what: 'storage' });
  }
  if (!storageSent && startDbs >= 0) {
    databases(function (n) {
      if (!storageSent && n > startDbs) {
        storageSent = true;
        host.postMessage({ lb: 'stored', what: 'storage' });
      }
    });
  }
}
// A client bounce leaves within 10 s of its commit: look a few times in that window, and when
// the page is left.
[300, 1000, 2500, 5000, 9000].forEach(function (ms) { setTimeout(check, ms); });
addEventListener('pagehide', check, true);
addEventListener('beforeunload', check, true);
