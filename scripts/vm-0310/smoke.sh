#!/bin/bash
# Krunk 0.31.0 toolbar smoke on the Windows VM (never Wine). Needs dist/Krunk-win-x64 (release).
#   scripts/vm-0310/smoke.sh deploy   copy the build to C:\pipeline\krunk\app310 and this folder to v0310
#   scripts/vm-0310/smoke.sh run      the pass: (a) fresh start, (b) menus, (c) hide + overflow,
#                                     (d) narrow window, middle-click Back, (e) restart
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
  for p in $(pgrep -f 'ssh.*19870:127.0.0.1:9222' || true); do kill "$p" 2>/dev/null; done
  ssh -f -N -o ExitOnForwardFailure=yes -L 19870:127.0.0.1:9222 windows
  for _ in $(seq 40); do curl -s -m 2 http://127.0.0.1:19870/json/version >/dev/null && return 0; sleep 1; done
  echo "!! no CDP"
}
case "${1:-run}" in
deploy)
  KRUNK_APP=app310 "$root/scripts/vm.sh" deploy
  ssh windows "New-Item -ItemType Directory -Force C:/pipeline/krunk/v0310 | Out-Null"
  for f in start.ps1 act.ps1 shot.ps1 setprof.py a.html b.html; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0310/$f"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0310/shots -ErrorAction SilentlyContinue; Get-ChildItem C:/pipeline/krunk/v0310 | Select-Object Name"
  ;;
run)
  U=http://127.0.0.1:18113
  log "(a) fresh profile, AI on, a VPN profile, the fixture extension installed"
  R start.ps1 -App app310 -Prof t1 -Dev -Set '"ai.enabled=true vpnrow"'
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
  id=$(D ext-list | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())[0]["id"])' 2>/dev/null || echo '')
  A -Keys '^l' -Type "$U/a.html"
  # shellcheck disable=SC2046
  A $(at '#overflow') -Wait 1200
  D pclick-item "$id"; sleep 2; A -Name c2-ext-popup-from-overflow
  A -Keys "'{ESC}'"
  log "(d) a 600 px window"
  A -Size 600,700 -Name d-narrow; D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name d-narrow-overflow; D popup; A -Keys "'{ESC}'"
  A -Size 1280,760
  log "middle-click Back"
  A -Keys '^l' -Type "$U/a.html"; A -Keys '^l' -Type "$U/b.html"
  # shellcheck disable=SC2046
  A $(at '#back') -Middle -Wait 2000 -Name m1-middle-back; D toolbar; D tabs
  A -Keys "'^{TAB}'" -Wait 1500 -Name m2-new-tab; D toolbar
  log "(e) restart with the same profile"
  R start.ps1 -App app310 -Prof t1 -Dev -KeepProfile
  tunnel
  A -Name e-restart; D toolbar
  # shellcheck disable=SC2046
  A $(at '#overflow') -Name e-overflow; D popup; A -Keys "'{ESC}'"
  scp -q -r 'windows:C:/pipeline/krunk/v0310/shots/*' "$ev/"
  ls "$ev"
  ;;
esac
