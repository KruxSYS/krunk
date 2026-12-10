#!/bin/bash
# Krunk 0.36.0 smoke on the Windows VM (never Wine): session history (restart, unload, reopen closed
# tab and window), pinned tabs and Close duplicate tabs, the restore page after two crashes; low
# memory and bounce trackers are added by M10 (cases f, g).
#   scripts/vm-0360/smoke.sh deploy [APP] [DIST]  copy DIST (default target/fast-dist: the pass needs
#                                    the DevTools port of a test build) to C:\pipeline\krunk\APP
#                                    (default app360f) and this folder to v0360
#   scripts/vm-0360/smoke.sh run [APP]   the pass
#   scripts/vm-0360/smoke.sh release [APP]  the release build (deploy app360r dist first), by eye
# In-app update (the installed copy with its real profile): update.ps1 through run.sh, as in 0.35.0.
# Output: C:\pipeline\krunk\v0360\shots (pulled to .pipeline/evidence-0.36.0/vm), CDP state on stdout.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
ev=$root/../.pipeline/evidence-0.36.0/vm
mkdir -p "$ev"
R() { "$here/run.sh" "$@"; }
D() { node "$here/d0360.mjs" "$@"; }
A() { R act.ps1 "$@"; }
at() { local p; p=$(D "$@"); [ "$p" = none ] && { echo "!! $* not visible"; return 1; }; echo "-Cx ${p% *} -Cy ${p#* }"; }
log() { echo "== $*"; }
# A marker line in the fixture server's access log (serve.py writes it).
mark() { ssh windows "Invoke-WebRequest -UseBasicParsing -Uri 'http://127.0.0.1:18116/__mark?$1' | Out-Null; 'marked $1'"; }
tunnel() {
  # Only real ssh processes (pgrep -f also matches the agent running this harness).
  for p in $(pgrep -x ssh || true); do
    tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q -- '-L 19870:127.0.0.1:9222' && kill "$p" 2>/dev/null
  done
  ssh -f -N -o ExitOnForwardFailure=yes -L 19870:127.0.0.1:9222 windows </dev/null >/dev/null 2>&1
  for _ in $(seq 40); do curl -s -m 2 http://127.0.0.1:19870/json/version >/dev/null && return 0; sleep 1; done
  echo "!! no CDP"
}
# Right-click tab N and pick a menu item by its text.
tabmenu() {
  # shellcheck disable=SC2046
  A $(at tabrect "$1") -Right -Wait 1200
  D pclick "$2"
  sleep 2
}
case "${1:-run}" in
deploy)
  app=${2:-app360f}; dist=${3:-$root/target/fast-dist}
  if [ ! -f "$dist/Krunk-win-x64.zip" ] || [ "$dist/Krunk-win-x64/Krunk.dll" -nt "$dist/Krunk-win-x64.zip" ]; then
    rm -f "$dist/Krunk-win-x64.zip"; (cd "$dist" && zip -qr Krunk-win-x64.zip Krunk-win-x64)
  fi
  ssh windows "Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  ssh windows "Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "if (-not (Test-Path C:/pipeline/krunk/app300)) { exit 1 }; Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  # A fixture server from an older deploy has no access log: it goes.
  ssh windows "Get-NetTCPConnection -LocalPort 18116 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id \$_.OwningProcess -Force -ErrorAction SilentlyContinue }" || true
  ssh windows "New-Item -ItemType Directory -Force C:/pipeline/krunk/v0360 | Out-Null"
  for f in start.ps1 close.ps1 act.ps1 shot.ps1 update.ps1 setprof.py serve.py p1.html p2.html p3.html cb.html cba.html nb.html land.html audio.html tone.wav; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0360/$f"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0360/shots -ErrorAction SilentlyContinue; Get-ChildItem C:/pipeline/krunk/v0360 | Select-Object Name"
  ;;
run)
  APP=${2:-app360f}
  U=http://127.0.0.1:18116
  ssh windows "Get-Process firefox -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  log "(a) back/forward list, scroll and form contents across a clean restart"
  R start.ps1 -App "$APP" -Prof t1 -Dev -Url "$U/p1.html"
  tunnel
  R shot.ps1 -Name fw0 -Esc
  A -Keys '^l' -Type "$U/p2.html"
  A -Keys '^l' -Type "$U/p3.html"
  A -Keys "'%{LEFT}'" -Wait 2500
  D pval p2.html "(scrollTo(0, 1500), document.getElementById('note').value = 'kept text', 'set')"
  # A second tab left in the background: after the restart it must not load (lazy restore).
  A -Keys '^t' -Type "$U/p3.html?lazy=1"
  A -Keys '^1' -Wait 1500
  sleep 4
  echo "before: $(D nav p2.html)"
  R close.ps1
  mark restart
  R start.ps1 -App "$APP" -Prof t1 -Dev -KeepProfile
  tunnel
  sleep 4
  echo "after restart: $(D nav p2.html)"
  echo "state: $(D pval p2.html "scrollY + ' | ' + document.getElementById('note').value")"
  A -Name a1-after-restart
  A -Keys "'%{LEFT}'" -Wait 2500 -Name a2-back
  echo "after Back: $(D nav p1.html)"
  A -Keys "'%{RIGHT}'" -Wait 2500
  log "(a2) lazy restore: the background tab loads nothing until it is shown"
  sleep 10
  echo "targets before the click (no page for the background tab): $(D tabs)"
  mark click
  # shellcheck disable=SC2046
  A $(at tabrect 1) -Wait 3500 -Name a3-lazy-tab-shown
  echo "targets after the click: $(D tabs)"
  echo "lazy tab list: $(D nav lazy=1)"
  ssh windows "Get-Content C:/pipeline/krunk/v0360/access.log | Select-Object -Last 40" | tee "$ev/access-lazy.txt"
  log "(b) Unload tab keeps the list"
  A -Keys '^t' -Type "$U/p3.html"
  D strip
  tabmenu 0 'Unload tab'
  echo "strip: $(D strip)"
  echo "targets: $(D tabs)"
  # shellcheck disable=SC2046
  A $(at tabrect 0) -Wait 3500 -Name b1-reloaded
  echo "after unload: $(D nav p2.html)"
  log "(c) Ctrl+Shift+T and Reopen closed window bring the lists back"
  A -Keys '^w' -Wait 1500
  A -Keys '^+t' -Wait 3500 -Name c1-reopened-tab
  echo "reopened tab: $(D nav p2.html)"
  A -Keys '^n' -Wait 3000
  A -Keys '^l' -Type "$U/p3.html"
  A -Keys '^l' -Type "$U/p1.html#w"
  sleep 4
  echo "second window: $(D nav p1.html#w)"
  A -Keys "'%{F4}'" -Wait 3000
  echo "after closing it: $(D tabs)"
  # shellcheck disable=SC2046
  A $(at rect '#menu') -Wait 1200 -Name c2-menu
  D pclick 'Reopen closed window'
  sleep 5
  A -Name c3-window-back
  echo "window back: $(D nav p1.html#w)"
  A -Keys "'%{F4}'" -Wait 3000
  log "(d) Pin tab, Close duplicate tabs"
  tabmenu 0 'Pin tab'
  echo "pinned: $(D strip)"
  A -Keys '^t' -Type "$U/p3.html#dup"
  A -Keys '^t' -Type "$U/p3.html"
  echo "with duplicates: $(D strip)"
  tabmenu 2 'Close duplicate tabs'
  A -Name d1-pinned-no-duplicates
  echo "after close duplicates: $(D strip)"
  log "(e) two unclean exits in a row: krunk://restore"
  R start.ps1 -App "$APP" -Prof t1 -Dev -KeepProfile -Crash
  tunnel
  sleep 3
  A -Name e1-after-one-crash
  echo "one crash (restored as usual): $(D strip)"
  R start.ps1 -App "$APP" -Prof t1 -Dev -KeepProfile -Crash
  tunnel
  sleep 3
  A -Name e2-restore-page
  echo "two crashes: $(D tabs)"
  echo "picked: $(D restore-pick 0,1)"
  sleep 5
  A -Name e3-restored
  echo "restored: $(D strip)"
  echo "list after the page: $(D nav p2.html)"
  log "(f) a session written by 0.35.0 (app350f) opens in 0.36.0"
  # -Dev also dismisses a test build's Repair popup.
  R start.ps1 -App app350f -Prof s35 -Dev -Url "$U/p1.html"
  A -Keys '^l' -Type "$U/p2.html"
  A -Keys '^t' -Type "$U/p3.html?from=035"
  R close.ps1
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-s35/Krunk/krunk.log -Pattern 'Krunk 0\.3' | Select-Object -First 1 | ForEach-Object { \$_.Line }"
  R start.ps1 -App "$APP" -Prof s35 -Dev -KeepProfile
  tunnel
  sleep 3
  A -Name f1-session-from-0350
  echo "0.35.0 session in 0.36.0: $(D strip)"
  echo "its list (address only, 0.35.0 kept none): $(D nav p2.html)"
  log "krunk.log"
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-t1/Krunk/krunk.log -Pattern 'back/forward|session history|unclean|restore page|pinned|unloaded|duplicate|reopened|session:' | Select-Object -Last 40 | ForEach-Object { \$_.Line }" | tee "$ev/krunk-log-lines.txt"
  scp -q -r 'windows:C:/pipeline/krunk/v0360/shots/*' "$ev/"
  ls "$ev"
  ;;
lazy)
  # (a) and (a2) only: restart, then the background tab must make no request until shown.
  APP=${2:-app360f}
  U=http://127.0.0.1:18116
  R start.ps1 -App "$APP" -Prof lz -Dev -Url "$U/p1.html"
  tunnel
  R shot.ps1 -Name lz-fw -Esc
  A -Keys '^l' -Type "$U/p2.html"
  A -Keys '^t' -Type "$U/p3.html?lazy=2"
  A -Keys '^1' -Wait 1500
  sleep 4
  R close.ps1
  mark restart
  R start.ps1 -App "$APP" -Prof lz -Dev -KeepProfile
  tunnel
  sleep 12
  echo "targets before the click: $(D tabs)"
  echo "strip: $(D strip)"
  mark click
  # shellcheck disable=SC2046
  A $(at tabrect 1) -Wait 3500 -Name lz-tab-shown
  echo "targets after the click: $(D tabs)"
  echo "lazy tab list: $(D nav lazy=2)"
  ssh windows "Get-Content C:/pipeline/krunk/v0360/access.log" | awk '/^--- restart ---$/ {buf=""} {buf=buf $0 "\n"} END {printf "%s", buf}' | tee "$ev/access-lazy.txt"
  scp -q 'windows:C:/pipeline/krunk/v0360/shots/lz-*' "$ev/"
  ;;
m10)
  # M10: low-memory unload and bounce trackers, with their test switches.
  APP=${2:-app360f}
  U=http://127.0.0.1:18116
  log "(g) low memory (--low-memory-test=20): LRU order, pinned / audio / active skipped"
  R start.ps1 -App "$APP" -Prof lm -Dev -Extra "--low-memory-test=20" -Url "$U/p1.html?lm=pinned"
  tunnel
  R shot.ps1 -Name m10-fw -Esc
  tabmenu 0 'Pin tab'
  A -Keys '^t' -Type "$U/audio.html"
  A -Cx 640 -Cy 400 -Wait 2000
  A -Keys '^t' -Type "$U/p2.html?lm=older"
  A -Keys '^t' -Type "$U/p3.html?lm=newer"
  A -Keys '^t' -Type "$U/p1.html?lm=active"
  echo "strip at the start: $(D strip)"
  sleep 80
  A -Name g1-low-memory
  echo "strip after 80 s: $(D strip)"
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-lm/Krunk/krunk.log -Pattern 'low-memory|discarded|media playing' | ForEach-Object { \$_.Line }" | tee "$ev/low-memory-log.txt"
  log "(g2) the discarded tab comes back with its back/forward list"
  # shellcheck disable=SC2046
  A $(at tabrect 2) -Wait 3500 -Name g2-discarded-tab-back
  echo "its list: $(D nav lm=older)"
  log "(g3) setting off: nothing is unloaded"
  R start.ps1 -App "$APP" -Prof lm2
  R close.ps1
  ssh windows "& 'C:\Program Files\Python312\python.exe' C:/pipeline/krunk/v0360/setprof.py C:/pipeline/krunk/p0360-lm2/Krunk/browser.db unloadOnLowMemory=false"
  R start.ps1 -App "$APP" -Prof lm2 -Dev -KeepProfile -Extra "--low-memory-test=20" -Url "$U/p2.html?lm2=a"
  tunnel
  A -Keys '^t' -Type "$U/p3.html?lm2=b"
  A -Keys '^t' -Type "$U/p1.html?lm2=active"
  sleep 70
  A -Name g3-setting-off
  echo "strip with the setting off: $(D strip)"
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-lm2/Krunk/krunk.log -Pattern 'low-memory|discarded' | ForEach-Object { \$_.Line }" | tee "$ev/low-memory-off-log.txt"
  log "(h) bounce trackers (--bounce-test-seconds=20): a cookie bounce is classified and purged, a plain one is not"
  R start.ps1 -App "$APP" -Prof bt -Dev -Extra "--bounce-test-seconds=20"
  tunnel
  R shot.ps1 -Name m10-fw2 -Esc
  # The first cleanup tick seeds activation from the history (empty here): bounce after it.
  sleep 30
  # A site the user clicked on (activation) that then bounces with a cookie: exempt.
  A -Keys '^l' -Type "http://127.0.0.2:18116/land.html?act=1"
  A -Cx 640 -Cy 400 -Wait 1500
  A -Keys '^l' -Type "http://127.0.0.2:18116/cba.html"
  sleep 5
  A -Keys '^l' -Type "$U/cb.html"
  sleep 5
  A -Keys '^t' -Type "http://localhost:18116/nb.html"
  sleep 5
  A -Name h1-bounced
  echo "cookie on 127.0.0.1 before the purge: $(D pval 'land.html?from=plain' 'document.cookie')"
  sleep 75
  A -Keys '^t' -Type "$U/land.html?after=purge"
  echo "cookie on 127.0.0.1 after the purge: $(D pval 'land.html?after=purge' 'document.cookie')"
  A -Name h2-after-purge
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-bt/Krunk/krunk.log -Pattern 'bounce' | ForEach-Object { \$_.Line }" | tee "$ev/bounce-log.txt"
  A -Keys '^t' -Type "http://127.0.0.2:18116/land.html?check=1"
  echo "cookie on the activated site after the purge: $(D pval 'land.html?check=1' 'document.cookie')"
  A -Name h3-activated-site-kept
  scp -q 'windows:C:/pipeline/krunk/v0360/shots/[gh]*' "$ev/"
  ;;
act)
  # (h3) an activated site's stateful bounce: recorded, but never classified or purged.
  APP=${2:-app360f}
  R start.ps1 -App "$APP" -Prof bt2 -Dev -Extra "--bounce-test-seconds=20"
  tunnel
  R shot.ps1 -Name h3-fw -Esc
  sleep 30
  A -Keys '^l' -Type "http://127.0.0.2:18116/land.html?act=1"
  A -Cx 640 -Cy 400 -Wait 1500
  # A new tab: a fresh page, so the bounce is a hop of its own.
  A -Keys '^t' -Type "http://127.0.0.2:18116/cba.html"
  sleep 5
  A -Keys '^t' -Type "http://127.0.0.2:18116/land.html?pre=1"
  echo "cookie on 127.0.0.2 before the purge window: $(D pval 'land.html?pre=1' 'document.cookie')"
  sleep 75
  A -Keys '^t' -Type "http://127.0.0.2:18116/land.html?post=1"
  echo "cookie on 127.0.0.2 after the purge window: $(D pval 'land.html?post=1' 'document.cookie')"
  A -Name h3-activated-site-kept
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-bt2/Krunk/krunk.log -Pattern 'bounce' | ForEach-Object { \$_.Line }" | tee "$ev/bounce-activated-log.txt"
  scp -q 'windows:C:/pipeline/krunk/v0360/shots/h3*' "$ev/"
  ;;
act2)
  # Does purging 127.0.0.1 leave another site's (127.0.0.2, activated) cookie alone?
  APP=${2:-app360f}
  R start.ps1 -App "$APP" -Prof bt3 -Dev -Extra "--bounce-test-seconds=20"
  tunnel
  R shot.ps1 -Name h4-fw -Esc
  sleep 30
  A -Keys '^l' -Type "http://127.0.0.2:18116/land.html?act=1"
  A -Cx 640 -Cy 400 -Wait 1500
  A -Keys '^t' -Type "http://127.0.0.2:18116/cba.html"
  sleep 4
  A -Keys '^t' -Type "http://127.0.0.1:18116/cb.html"
  sleep 4
  A -Keys '^t' -Type "http://127.0.0.2:18116/land.html?pre=1"
  echo "127.0.0.2 before: $(D pval 'land.html?pre=1' 'document.cookie')"
  sleep 75
  A -Keys '^t' -Type "http://127.0.0.2:18116/land.html?post=1"
  echo "127.0.0.2 after: $(D pval 'land.html?post=1' 'document.cookie')"
  A -Keys '^t' -Type "http://127.0.0.1:18116/land.html?post=1"
  echo "127.0.0.1 after: $(D pval '127.0.0.1:18116/land.html?post=1' 'document.cookie')"
  A -Name h4-both-sites
  ssh windows "Select-String -Path C:/pipeline/krunk/p0360-bt3/Krunk/krunk.log -Pattern 'bounce' | ForEach-Object { \$_.Line }" | tee "$ev/bounce-two-sites-log.txt"
  scp -q 'windows:C:/pipeline/krunk/v0360/shots/h4*' "$ev/"
  ;;
release)
  R start.ps1 -App "${2:-app360r}" -Prof r1 -Url http://127.0.0.1:18116/p1.html
  A -Name r-fresh
  scp -q -r 'windows:C:/pipeline/krunk/v0360/shots/*' "$ev/"
  ;;
esac
