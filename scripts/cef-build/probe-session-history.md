# Probe: `chromium-session-history.patch` (0.36.0)

Two DevTools commands on a page target (Krunk's own CDP client, the same session as
`Page.krunkCloneNavigationFrom`). `probe-session-history.mjs` runs the probe against a test build
with its DevTools port (`KRUNK_DEVTOOLS_PORT`); on the VM: `scripts/vm-0350/smoke.sh deploy app360h`,
`run.sh start.ps1 -App app360h -Prof m8 -Dev`, `ssh -L 19870:127.0.0.1:9222 windows`, then
`node scripts/cef-build/probe-session-history.mjs http://127.0.0.1:19870 http://127.0.0.1:18115 <outdir>`.

## `Page.krunkGetNavigationState`

```json
{"id": 1, "method": "Page.krunkGetNavigationState"}
```

Answer (tab with a.html, b.html, pw.html, then Back once):

```json
{"id": 1, "result": {
  "currentIndex": 1,
  "entries": [
    {"url": "http://127.0.0.1:18115/a.html", "title": "Page A", "referrerUrl": "",
     "referrerPolicy": 7, "transitionType": 1, "timestamp": 1765346400123.456,
     "originalRequestUrl": "http://127.0.0.1:18115/a.html", "hasPostData": false,
     "pageState": "<base64 of NavigationEntry::GetPageState().ToEncodedData()>"},
    {"url": "http://127.0.0.1:18115/b.html", "...": "..."},
    {"url": "http://127.0.0.1:18115/pw.html", "...": "..."}
  ]}}
```

- `referrerPolicy`: `network::mojom::ReferrerPolicy` as an integer (7 = kStrictOriginWhenCrossOrigin,
  Chromium's default).
- `transitionType`: the raw `ui::PageTransition` (core type in the low byte, qualifiers such as
  `0x01000000` FROM_ADDRESS_BAR, `0x20000000` CHAIN_START, `0x40000000` CHAIN_END, `0x00800000`
  FORWARD_BACK in the high bits).
- `timestamp`: ms since the Unix epoch (0 = unknown).
- `pageState` is left out when `hasPostData` is true or the encoded state is over 256 KiB.
- A tab that has loaded nothing (only its initial entry) answers `{"currentIndex": -1, "entries": []}`.
- An entry whose URL the client may not navigate to (`CheckNavigationAllowed`, as
  `getNavigationHistory` redacts) keeps its place but has empty `url`, `title`, `referrerUrl`,
  `originalRequestUrl` and no `pageState`. Krunk's own client is never restricted; a caller should drop
  such entries before a restore (it would be refused).

## `Page.krunkRestoreNavigation`

On a fresh tab (only its initial entry, or one committed `about:blank`, nothing pending):

```json
{"id": 2, "method": "Page.krunkRestoreNavigation",
 "params": {"currentIndex": 1, "entries": [ /* KrunkNavigationEntry objects as above */ ]}}
```

Answer `{"id": 2, "result": {}}`; the tab then loads `entries[currentIndex]` (a restore load: from
the cache where possible, scroll position and form contents from `pageState`), and Back/Forward
walk the restored list. A committed `about:blank` the tab was created with is removed from the list
(`NavigationController::Restore` only drops an *initial* entry; the command restores behind the
blank and removes it, so `currentIndex` is exact).

Errors:

| Case | Error |
|---|---|
| the tab has more than one entry, a pending one, or a committed non-`about:blank` page | `-32000` "This page has a history of its own" |
| 0 or more than 50 entries | `-32602` "entries must hold 1 to 50 entries" |
| `currentIndex` outside `entries` | `-32602` "currentIndex is out of range" |
| an invalid URL | `-32602` "Invalid URL in entries" |
| a URL failing `CheckNavigationAllowed` | `-32602` "Navigating to an entry's URL is not allowed" |
| a `transitionType` that is not a valid `ui::PageTransition` | `-32602` "Invalid transitionType in entries" |
| `pageState` not base64 / over 256 KiB | `-32602` "pageState is not base64" / "pageState is over 256 KiB" |
| the URL inside `pageState` is invalid or not allowed | `-32602` "pageState names a URL that is not allowed" |

Every entry is restored with `hasPostData` false (a POST entry reloads as a GET, never resubmits).
A `pageState` that references local files (a file input's selection) is dropped for that entry
(URL, title and referrer only): restoring it would grant the page read access to those files.
