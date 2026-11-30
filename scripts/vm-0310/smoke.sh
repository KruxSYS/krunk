#!/bin/bash
# Krunk 0.31.0 toolbar smoke on the Windows VM (never Wine). Needs dist/Krunk-win-x64 (release).
#   scripts/vm-0310/smoke.sh deploy [APP] [DIST]   copy DIST (default target/fast-dist: the pass needs
#                                     the DevTools port of a test build) to C:\pipeline\krunk\APP
#                                     (default app310f) and this folder to v0310
#   scripts/vm-0310/smoke.sh run [APP]  the pass: (a) fresh start, (b) menus, (c) hide + overflow,
#                                     (d) narrow window, middle-click Back, (e) restart
#   scripts/vm-0310/smoke.sh release [APP]  the release build (deploy app310r dist first): start, 600 px
# In-app update check (separate, the installed copy with its real profile): update.ps1 through run.sh,
#   -Phase find (start, wait for "0.31.0 is available", open ⋮), -Phase click -X -Y (the update item,
#   then Update now; read the positions off the shots), -Phase wait (version, hash, crash events).
# Output: C:\pipeline\krunk\v0310\shots (pulled to .pipeline/evidence-0.31.0/vm), CDP state on stdout.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
ev=$root/../.pipeline/evidence-0.31.0/vm
mkdir -p "$ev"
R() { "$here/run.sh" "$@"; }
D() { node "$here/d0310.mjs" "$@"; }
A() { R act.ps1 "$@"; }
at() { local p; p=$(D rect "$1"); [ "$p" = none ] && { echo "!! $1 not visible"; return 1; }; echo "-Cx ${p% *} -Cy ${p#* }"; }
log() { echo "== $*"; }
tunnel() {
  # Only real ssh processes (pgrep -f also matches other programs whose arguments quote this
  # command line, e.g. the agent running the harness: killing that ends the session).
  for p in $(pgrep -x ssh || true); do
    tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q -- '-L 19870:127.0.0.1:9222' && kill "$p" 2>/dev/null
  done
  ssh -f -N -o ExitOnForwardFailure=yes -L 19870:127.0.0.1:9222 windows </dev/null >/dev/null 2>&1
  for _ in $(seq 40); do curl -s -m 2 http://127.0.0.1:19870/json/version >/dev/null && return 0; sleep 1; done
  echo "!! no CDP"
}
case "${1:-run}" in
deploy)
  app=${2:-app310f}; dist=${3:-$root/target/fast-dist}
  # --fast makes no zip: vm.sh deploy would keep an old copy without one.
  if [ ! -f "$dist/Krunk-win-x64.zip" ] || [ "$dist/Krunk-win-x64/Krunk.dll" -nt "$dist/Krunk-win-x64.zip" ]; then
    rm -f "$dist/Krunk-win-x64.zip"; (cd "$dist" && zip -qr Krunk-win-x64.zip Krunk-win-x64)
  fi
  ssh windows "Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "if (-not (Test-Path C:/pipeline/krunk/app300)) { exit 1 }; Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  ssh windows "New-Item -ItemType Directory -Force C:/pipeline/krunk/v0310 | Out-Null"
  for f in start.ps1 act.ps1 shot.ps1 setprof.py a.html b.html; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0310/$f"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0310/shots -ErrorAction SilentlyContinue; Get-ChildItem C:/pipeline/krunk/v0310 | Select-Object Name"
  ;;
run)
  APP=${2:-app310f}
  U=http://127.0.0.1:18113
  # Other programs on the shared VM steal the focus (a Firefox session-restore window did).
  ssh windows "Get-Process firefox -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  log "(a) fresh profile, AI on, a VPN profile, the fixture extension installed"
  R start.ps1 -App $APP -Prof t1 -Dev -Set '"ai.enabled=true vpnrow"'
  tunnel
  A -Keys '^l' -Type krunk://extensions
  D ext-install
  A -Type 'C:\pipeline\krunk\vm-ext\krunk-fixture.zip' -Name a0-confirm
  A -Keys "'{ENTER}'" -Wait 3000
  D ext-list
  A -Keys '^l' -Type "$U/a.html" -Name a-fresh
  D toolbar
  log "(b) the VPN, AI agent and shield menus"
  for b in vpn agent shield; do
    # shellcheck disable=SC2046
    A $(at "#$b") -Right -Name "b-$b"; D popup
    [ $b = shield ] || A -Keys "'{ESC}'"
  done
  D pclick Pause; sleep 2; A -Name b-shield-paused; D toolbar
  A -Keys "'{F5}'"
  log "(c) hide the extension, run it from the overflow"
  # shellcheck disable=SC2046
  A $(at '.ext-action') -Right -Name c0-ext-menu; D popup; D pclick 'Hide from toolbar'; sleep 1
  D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name c1-overflow; D popup
  id=pbjhgalngnghegmojbiidgmjhfibfjhn   # the fixture (krunk-fixture.zip) id; krunk://extensions is no longer open here
  A -Keys '^l' -Type "$U/a.html"
  # shellcheck disable=SC2046
  A $(at '#overflow') -Wait 1200
  D pclick-item "$id"; sleep 2; A -Name c2-ext-popup-from-overflow
  A -Keys "'{ESC}'"
  log "(d) a 600 px window"
  A -Size "'600,700'" -Name d-narrow; D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name d-narrow-overflow; D popup; A -Keys "'{ESC}'"
  A -Size "'420,700'" -Name d2-420; D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name d2-420-overflow; D popup; A -Keys "'{ESC}'"
  A -Size "'1280,760'"
  log "middle-click Back"
  A -Keys '^l' -Type "$U/a.html"; A -Keys '^l' -Type "$U/b.html"
  # shellcheck disable=SC2046
  A $(at '#back') -Middle -Wait 2000 -Name m1-middle-back; D toolbar; D tabs
  # shellcheck disable=SC2046
  A $(at '.tab:not(.active)') -Wait 1500 -Name m2-new-tab; D toolbar
  log "(e) restart with the same profile"
  R start.ps1 -App $APP -Prof t1 -Dev -KeepProfile
  tunnel
  A -Name e-restart; D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name e-overflow; D popup; A -Keys "'{ESC}'"
  scp -q -r 'windows:C:/pipeline/krunk/v0310/shots/*' "$ev/"
  ls "$ev"
  ;;
release)
  # The published build itself (no DevTools port): a fresh start and a 600 px window, by eye.
  R start.ps1 -App "${2:-app310r}" -Prof r1 -Url http://127.0.0.1:18113/a.html
  A -Name r-fresh
  A -Size "'420,700'" -Name r-narrow
  A -Size "'1280,760'"
  scp -q -r 'windows:C:/pipeline/krunk/v0310/shots/*' "$ev/"
  ;;
esac
