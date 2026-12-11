#!/bin/bash
# Krunk 0.37.0 release smoke on the Windows VM (never Wine). One pass on the release build:
#   scripts/vm-0370/smoke.sh deploy [APP]   dist/Krunk-win-x64 to C:\pipeline\krunk\APP (default
#                                           app370) and this folder to C:\pipeline\krunk\v0370
#   scripts/vm-0370/run.sh start.ps1 -App app370 -Prof s1 -Url http://127.0.0.1:18117/address-form.html
#   scripts/vm-0370/run.sh act.ps1 -Cx X -Cy Y [-Right] [-Type text] -Name shot
#   scripts/vm-0370/smoke.sh clip           the VM clipboard (Cut check)
#   scripts/vm-0370/smoke.sh pull           shots to .pipeline/evidence-0.37.0/vm
# Checks (screenshots): address bar Cut/Delete; save an address from address-form.html, the entry
# on the passwords page, fill after reload (country <select> too); a reddit.com dummy login
# suggested and filled (Log In enabled) and the save offer for new dummy credentials; the same on
# shadow-login.html if Reddit blocks the VM.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
case "${1:-}" in
deploy)
  app=${2:-app370}; dist=$root/dist
  ssh windows "Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  ssh windows "Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "if (-not (Test-Path C:/pipeline/krunk/app300)) { exit 1 }; Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  ssh windows "Get-NetTCPConnection -LocalPort 18117 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id \$_.OwningProcess -Force -ErrorAction SilentlyContinue }" || true
  ssh windows "New-Item -ItemType Directory -Force C:/pipeline/krunk/v0370 | Out-Null"
  for f in start.ps1 close.ps1 act.ps1 shot.ps1 srv.ps1 serve.py address-form.html shadow-login.html; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0370/$f"; done
  ;;
clip) ssh windows 'Get-Clipboard' ;;
pull)
  ev=$root/../.pipeline/evidence-0.37.0/vm; mkdir -p "$ev"
  scp -q -r "windows:C:/pipeline/krunk/v0370/shots/*" "$ev/" && ls "$ev"
  ;;
*) sed -n 2,14p "$0"; exit 2 ;;
esac
