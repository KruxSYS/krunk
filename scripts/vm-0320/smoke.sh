#!/bin/bash
# Krunk 0.32.0 chrome + Appearance smoke on the Windows VM (never Wine; no host builds while it runs).
#   scripts/vm-0320/smoke.sh deploy [APP] [DIST]  DIST (default target/fast-dist: the pass needs the
#                                   DevTools port of a test build) -> C:\pipeline\krunk\APP (app320f),
#                                   this folder -> v0320, a firewall rule for the new exe
#   scripts/vm-0320/smoke.sh run [APP]   the pass (brief 0.32.0, acceptance 4):
#     a  new chrome light/dark at 100 %         b  active tab lit: window unfocused, after minimize, after sleep
#     c  krunk://settings keeps the theme background with Sunset + a window colour, light and dark
#     d  editor: style, customise ("Custom (based on X)"), group reset, reset all
#     e  bookmarks bar folder and » overflow    f  settings kept after a restart
#     a  light/dark at 150 % (display 1920x1080 @ 150 %, restored after)
# Shots: C:\pipeline\krunk\v0320\shots -> .pipeline/evidence-0.32.0/vm/; state on stdout.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
out=$root/../.pipeline/evidence-0.32.0/vm
R() { "$here/run.sh" "$@"; }
D() { node "$here/d0320.mjs" "$@"; }
SH() { D ev shell "$1"; }
ST() { D ev settings "$1"; }
SHOTS=()
shot() { R shot.ps1 -Name "$1" >/dev/null 2>&1; SHOTS+=("$1"); }
log() { echo "== $*"; }
go() { SH "(LB.post('navigate', { input: '$1' }), 'go $1')"; sleep 3; }
newtab() { SH "(LB.post('newTab', {}), 'new tab')"; sleep 2; }
activate() { SH "(LB.post('activateTab', { id: Number(document.querySelectorAll('#tabs .tab')[$1].dataset.id) }), 'tab $1')"; sleep 2; }
# krunk://settings#appearance in a new tab (the web tabs stay).
goSettings() {
  newtab; go 'krunk://settings#appearance'
  for _ in $(seq 20); do D targets | grep -q 'krunk.invalid/settings' && { sleep 2; return 0; }; sleep 1; done
  echo "!! no settings page"
}
scrollTo() { ST "(document.querySelector('$1').scrollIntoView({ block: 'start' }), window.scrollBy(0, -12), 'scrolled')"; sleep 1; }
look() { ST "LB.request('getSettings').then((r) => { const a = r.settings.appearance; return JSON.stringify({ theme: r.settings.theme, preset: a.preset, base: a.presetBase, accent: a.accent, window: a.backgroundColor, tab: a.tabStyle, status: document.getElementById('look-status').textContent, pageBg: getComputedStyle(document.body).backgroundColor }); })"; }
fetchShots() {
  mkdir -p "$out"
  for f in "${SHOTS[@]}"; do scp -q "windows:C:/pipeline/krunk/v0320/shots/$f.png" "$out/$f.png" && echo "shot $out/$f.png"; done
}
case "${1:-run}" in
deploy)
  app=${2:-app320f}; dist=${3:-$root/target/fast-dist}
  if [ ! -f "$dist/Krunk-win-x64.zip" ] || [ "$dist/Krunk-win-x64/Krunk.dll" -nt "$dist/Krunk-win-x64.zip" ]; then
    rm -f "$dist/Krunk-win-x64.zip"; (cd "$dist" && zip -qr Krunk-win-x64.zip Krunk-win-x64)
  fi
  ssh windows "Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  ssh windows "if (-not (Get-NetFirewallRule -DisplayName 'Krunk test $app' -ErrorAction SilentlyContinue)) { New-NetFirewallRule -DisplayName 'Krunk test $app' -Direction Inbound -Program C:\\pipeline\\krunk\\$app\\Krunk.exe -Action Allow | Out-Null }; New-Item -ItemType Directory -Force C:/pipeline/krunk/v0320 | Out-Null"
  for f in start.ps1 act.ps1 shot.ps1 setprof.py a.html b.html c.html ../vm-display.ps1; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0320/$(basename "$f")"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0320/shots -ErrorAction SilentlyContinue; (Get-Item C:/pipeline/krunk/$app/Krunk.dll).LastWriteTime"
  ;;
run)
  APP=${2:-app320f}
  ARGS="-EngineArgs '--sleep-test-seconds=3'"
  ssh windows "Get-Process firefox,notepad -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  log "a/e: fresh profile, light, three tabs, bookmarks bar with folders and 20 items"
  R start.ps1 -App "$APP" -Prof s1 -Dev -Set '"theme=light tabSleepMinutes=1 bmseed"' "$ARGS" -Url about:blank >/dev/null 2>&1
  "$here/tunnel.sh" || exit 1
  go 'http://127.0.0.1:18120/a.html'
  newtab; go 'http://127.0.0.1:18120/b.html'
  newtab; go 'http://127.0.0.1:18120/c.html'
  activate 1
  D chrome
  shot a-light-100
  SH "(document.querySelector('.bm.folder').click(), 'folder')"; sleep 2
  shot e-folder
  SH "(LB.post('hidePopup'), 'closed')"; sleep 1
  SH "(document.getElementById('bm-more').hidden ? 'no »' : (document.getElementById('bm-more').click(), '» open'))"; sleep 2
  shot e-overflow
  SH "(LB.post('hidePopup'), 'closed')"; sleep 1
  log "b: background tabs asleep; the window unfocused; minimized 12 s and back"
  sleep 8
  D chrome
  R act.ps1 -Other >/dev/null 2>&1
  D chrome
  shot b-unfocused
  ssh windows "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  R act.ps1 -Minimize 12 >/dev/null 2>&1
  D chrome
  shot b-after-minimize
  activate 0
  D chrome
  shot b-slept-tab-activated
  log "a: dark at 100 %"
  goSettings
  ST "(document.querySelector('input[name=theme][value=dark]').click(), 'dark')"; sleep 2
  activate 1
  D chrome
  shot a-dark-100
  log "c: Sunset and a window colour; krunk://settings keeps the theme background (dark, then light)"
  activate 3
  ST "(document.querySelector('.preset-card[data-preset=sunset]').click(), 'sunset')"; sleep 2
  ST "(() => { const i = document.getElementById('appearance.backgroundColor'); i.value = '#7c2d12'; i.dispatchEvent(new Event('change', { bubbles: true })); return 'window colour'; })()"; sleep 2
  scrollTo '#look-theme-card'
  look
  shot c-settings-dark
  ST "(document.querySelector('input[name=theme][value=light]').click(), 'light')"; sleep 2
  look
  shot c-settings-light
  log "d: editor: a style, a change (Custom (based on …)), a group reset, reset all"
  scrollTo '#style-card'
  ST "(document.querySelector('.preset-card[data-preset=ocean]').click(), 'ocean')"; sleep 2
  look
  shot d1-style
  ST "(document.querySelector('.inline-swatches .swatch[data-color=\"#16a34a\"]').click(), 'accent')"; sleep 2
  look
  shot d2-custom
  scrollTo '#group-strip'
  ST "(document.querySelector('.reset-group[data-group=strip]').click(), 'strip reset')"; sleep 2
  look
  shot d3-group-reset
  scrollTo '#look-buttons'
  ST "(document.getElementById('reset-appearance').click(), document.getElementById('reset-appearance').textContent)"; sleep 1
  ST "(document.getElementById('reset-appearance').click(), 'reset all')"; sleep 2
  look
  shot d4-reset-all
  log "f: a custom look, then a restart: kept"
  scrollTo '#style-card'
  ST "(document.querySelector('.preset-card[data-preset=sunset]').click(), 'sunset')"; sleep 2
  ST "(document.querySelector('.inline-swatches .swatch[data-color=\"#7c3aed\"]').click(), 'accent')"; sleep 2
  ST "(() => { const i = document.getElementById('appearance.backgroundColor'); i.value = '#1e1b4b'; i.dispatchEvent(new Event('change', { bubbles: true })); return 'window colour'; })()"; sleep 2
  look
  R start.ps1 -App "$APP" -Prof s1 -Dev -KeepProfile "$ARGS" -Url about:blank >/dev/null 2>&1
  "$here/tunnel.sh" || exit 1
  goSettings
  scrollTo '#look-theme-card'
  look
  D chrome
  shot f-after-restart
  log "a: 150 % (1920x1080), Krunk's default look, light and dark"
  ST "(() => { const b = document.getElementById('reset-appearance'); b.click(); b.click(); return 'reset all'; })()"; sleep 2
  R vm-display.ps1 -Width 1920 -Height 1080 -Percent 150
  R start.ps1 -App "$APP" -Prof s1 -Dev -KeepProfile "$ARGS" -W 1600 -H 900 -Url about:blank >/dev/null 2>&1
  "$here/tunnel.sh" || { R vm-display.ps1 -Restore; exit 1; }
  activate 1
  D chrome
  shot a-light-150
  goSettings
  ST "(document.querySelector('input[name=theme][value=dark]').click(), 'dark')"; sleep 2
  activate 1
  D chrome
  shot a-dark-150
  R vm-display.ps1 -Restore
  fetchShots
  ;;
esac
