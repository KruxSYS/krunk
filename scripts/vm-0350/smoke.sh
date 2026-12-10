#!/bin/bash
# Krunk 0.35.0 smoke on the Windows VM (never Wine): the address bar's ranking, Switch to tab and
# @tabs, Shift+Delete, input history, HTTPS-First, Copy clean link and site password rules.
#   scripts/vm-0350/smoke.sh deploy [APP] [DIST]   copy DIST (default target/fast-dist: the pass needs
#                                     the DevTools port of a test build) to C:\pipeline\krunk\APP
#                                     (default app350f) and this folder to v0350
#   scripts/vm-0350/smoke.sh run [APP]  the pass, (a)–(g) of the 0.35.0 brief
#   scripts/vm-0350/smoke.sh release [APP]  the release build (deploy app350r dist first): start, by eye
# In-app update (separate, the installed copy with its real profile): update.ps1 through run.sh,
#   -Phase find / -Phase click -X -Y / -Phase wait (as in 0.31.0).
# Output: C:\pipeline\krunk\v0350\shots (pulled to .pipeline/evidence-0.35.0/vm), CDP state on stdout.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
ev=$root/../.pipeline/evidence-0.35.0/vm
mkdir -p "$ev"
R() { "$here/run.sh" "$@"; }
D() { node "$here/d0350.mjs" "$@"; }
A() { R act.ps1 "$@"; }
at() { local p; p=$(D rect "$1"); [ "$p" = none ] && { echo "!! $1 not visible"; return 1; }; echo "-Cx ${p% *} -Cy ${p#* }"; }
log() { echo "== $*"; }
# An http-only site with a public name (0.35.0, HTTPS-First): krunk-httponly-test.com is mapped to
# 127.0.0.1 in the VM's hosts file and served on port 80 only, so its https attempt is refused at
# once. (neverssl.com is no fixture any more: it answers over https, and its random http
# subdomains are then forced to https by the browser, as in Chrome.)
HO=krunk-httponly-test.com
fixture_up() {
  ssh windows "\$h='C:/Windows/System32/drivers/etc/hosts'; if (-not (Select-String -Path \$h -Pattern '$HO' -Quiet)) { Add-Content -Path \$h -Value \"\`r\`n127.0.0.1 $HO\" }; ipconfig /flushdns | Out-Null; 'hosts ok'"
}
fixture_down() {
  ssh windows "\$h='C:/Windows/System32/drivers/etc/hosts'; \$k = @(Get-Content \$h | Where-Object { \$_ -notmatch '$HO' }); Set-Content -Path \$h -Value \$k; Get-NetTCPConnection -LocalPort 80 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id \$_.OwningProcess -Force -ErrorAction SilentlyContinue }; 'fixture down'"
}
tunnel() {
  # Only real ssh processes (pgrep -f also matches the agent running this harness).
  for p in $(pgrep -x ssh || true); do
    tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q -- '-L 19870:127.0.0.1:9222' && kill "$p" 2>/dev/null
  done
  ssh -f -N -o ExitOnForwardFailure=yes -L 19870:127.0.0.1:9222 windows </dev/null >/dev/null 2>&1
  for _ in $(seq 40); do curl -s -m 2 http://127.0.0.1:19870/json/version >/dev/null && return 0; sleep 1; done
  echo "!! no CDP"
}
case "${1:-run}" in
deploy)
  app=${2:-app350f}; dist=${3:-$root/target/fast-dist}
  if [ ! -f "$dist/Krunk-win-x64.zip" ] || [ "$dist/Krunk-win-x64/Krunk.dll" -nt "$dist/Krunk-win-x64.zip" ]; then
    rm -f "$dist/Krunk-win-x64.zip"; (cd "$dist" && zip -qr Krunk-win-x64.zip Krunk-win-x64)
  fi
  ssh windows "Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "if (-not (Test-Path C:/pipeline/krunk/app300)) { exit 1 }; Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  ssh windows "New-Item -ItemType Directory -Force C:/pipeline/krunk/v0350 | Out-Null"
  for f in start.ps1 act.ps1 shot.ps1 update.ps1 setprof.py seed.py a.html b.html pw.html; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0350/$f"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0350/shots -ErrorAction SilentlyContinue; Get-ChildItem C:/pipeline/krunk/v0350 | Select-Object Name"
  ;;
run)
  APP=${2:-app350f}
  U=http://127.0.0.1:18115
  ssh windows "Get-Process firefox -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  log "(a) seeded history: a site visited daily this week vs an old one with 200 visits"
  R start.ps1 -App "$APP" -Prof t1 -Dev -Seed
  tunnel
  # A new exe path gets Windows Firewall's prompt once; it covers the window (cancel it).
  R shot.ps1 -Name fw0 -Esc
  A -Keys '^l' -Text "'site'" -Name a-ranking
  D rows
  A -Keys "'{ESC} {ESC}'"
  log "(b) Switch to tab, and @tabs"
  A -Keys '^l' -Type "$U/a.html"
  A -Keys '^t' -Text "'Page A'" -Wait 1500 -Name b1-switch-to-tab
  D rows
  A -Keys "'{ESC} ^a'" -Text "'@tabs page'" -Name b2-tabs-mode
  D address; D rows
  A -Keys "'{ESC} {ESC} {ESC}'"
  log "(c) Shift+Delete removes a history row"
  A -Keys '^l' -Text "'dailysite'" -Name c0-before
  D rows; D address
  A -Keys "'+{DEL}'" -Wait 1500 -Name c1-after-shift-delete
  D rows
  A -Keys "'{ESC} {ESC}'"
  log "(d) input history: the pick for a prefix ranks first next time"
  A -Keys '^l' -Type "$U/b.html"
  A -Keys '^l' -Type "$U/a.html"
  A -Keys '^l' -Text "'127'" -Name d0-first-time
  D rows; D address
  D pclick 'Page B'; sleep 3
  A -Keys '^t' -Text "'127'" -Wait 1500 -Name d1-next-time
  D rows; D address
  A -Keys "'{ESC} {ESC}'"
  log "(e) HTTPS-First: neverssl.com falls back to http, http://example.com loads over https"
  A -Keys '^l' -Type 'neverssl.com' -Wait 6000 -Name e1-neverssl
  D address; D tabs
  A -Keys '^l' -Type 'http://example.com' -Wait 4000 -Name e2-example
  D address; D tabs
  log "(f) Copy clean link"
  A -Keys '^l' -Type "'$U/a.html?ymid=123&id=1'" -Wait 2000
  D address
  # shellcheck disable=SC2046
  A $(at '#address') -Right -Wait 1200 -Name f0-menu
  D popup; D pclick 'Copy clean link'; sleep 1
  A -Keys "'^l ^v'" -Name f1-pasted
  D address
  A -Keys "'{ESC} {ESC}'"
  log "(g) a generated password on a page with passwordrules and maxlength"
  A -Keys "'{ESC}'"; A -Keys '^l' -Type "$U/pw.html" -Wait 5000
  D pval pw.html "(document.getElementById('pw').focus(), 'focused')"; sleep 2
  A -Name g0-offer
  D popup; D pclick 'Use a strong password'; sleep 2
  A -Name g1-filled
  D pval pw.html "document.getElementById('check').textContent + ' | value ' + document.getElementById('pw').value.replace(/./g, (c) => /[0-9]/.test(c) ? '9' : /[-!]/.test(c) ? c : 'a')"
  log "(h) related site: a login saved for envato.com is offered on themeforest.net (Apple's shared list)"
  A -Keys '^l' -Type 'krunk://passwords' -Wait 3000
  D pval passwords.html "LB.request('vaultSetup', { password: 'vm-Test-Passw0rd-35' }).catch(() => 'exists').then(() => LB.request('vaultSave', { entry: { id: null, origin: 'https://envato.com', username: 'related-user@example.test', password: 'Rel4ted-Secret!' } })).then(() => 'seeded', (e) => 'ERR ' + ((e && e.message) || e))"
  A -Keys '^l' -Type 'https://themeforest.net/' -Wait 8000 -Name h0-themeforest
  R shot.ps1 -Name fw1 -Esc
  p=$(D pval themeforest "(() => { const f = document.createElement('form'); f.innerHTML = '<input id=krunk-ru name=username autocomplete=username placeholder=email><input type=password name=password>'; f.style.cssText = 'position:fixed;top:40px;left:40px;z-index:2147483647;background:#fff;padding:24px;border:2px solid #333'; document.body.appendChild(f); const r = document.getElementById('krunk-ru').getBoundingClientRect(); return Math.round(r.x + r.width / 2) + ' ' + Math.round(r.y + r.height / 2); })()")
  sh=$(D shellh); echo "field at $p, shell height $sh"
  # The page starts under the shell (and the bookmarks bar): click the injected field like a user.
  A -Cx "${p% *}" -Cy "$(( ${p#* } + sh ))" -Wait 2500 -Name h1-related-row
  D popup
  log "krunk.log"
  ssh windows "Select-String -Path C:/pipeline/krunk/p0350-t1/Krunk/krunk.log -Pattern 'https-first|address bar|clean link|password gen|passgen|rules' | Select-Object -Last 30 | ForEach-Object { \$_.Line }" | tee "$ev/krunk-log-lines.txt"
  scp -q -r 'windows:C:/pipeline/krunk/v0350/shots/*' "$ev/"
  ls "$ev"
  ;;
rerun)
  # The steps that failed in the first full pass (fixes in 0.35.0): (b) @tabs without engine
  # suggestions, (c) Shift+Delete, (e) the neverssl.com fallback and its exception.
  APP=${2:-app350f}
  U=http://127.0.0.1:18115
  ssh windows "Get-Process firefox -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  R start.ps1 -App "$APP" -Prof t2 -Dev -Seed
  tunnel
  R shot.ps1 -Name fw2 -Esc
  log "(b) @tabs lists open tabs only"
  A -Keys '^l' -Type "$U/a.html"
  A -Keys '^t' -Text "'@tabs page'" -Wait 2500 -Name rb2-tabs-mode
  D address; D rows
  A -Keys "'{ESC} {ESC} {ESC}'"
  log "(c) Shift+Delete removes a history row"
  A -Keys '^l' -Text "'dailysite'" -Name rc0-before
  D rows; D address
  A -Keys "'+{DEL}'" -Wait 1500 -Name rc1-after-shift-delete
  D rows
  A -Keys "'{ESC} {ESC}'"
  A -Keys '^l' -Text "'dailysite'" -Wait 1500 -Name rc2-typed-again
  D rows
  A -Keys "'{ESC} {ESC}'"
  log "(e) an http-only site falls back to http and is kept as an exception; example.com upgrades"
  fixture_up
  A -Keys "'^t'" -Text "'$HO/a.html'" -Wait 800
  A -Keys "'{ENTER}'" -Wait 6000 -Name re1-httponly
  D address; D tabs
  A -Keys '^l' -Type 'http://example.com' -Wait 5000 -Name re2-example
  D address
  A -Keys '^l' -Type "http://$HO/b.html" -Wait 4000 -Name re3-httponly-again
  D address
  fixture_down
  log "(g) a generated password on a page with passwordrules and maxlength"
  A -Keys "'{ESC}'"; A -Keys '^t' -Type "$U/pw.html" -Wait 5000
  D pval pw.html "(document.getElementById('pw').focus(), 'focused')"; sleep 2
  A -Name rg0-offer
  D popup; D pclick 'Use a strong password'; sleep 2
  A -Name rg1-filled
  D pval pw.html "document.getElementById('check').textContent + ' | value ' + document.getElementById('pw').value.replace(/./g, (c) => /[0-9]/.test(c) ? '9' : /[-!]/.test(c) ? c : 'a')"
  log "(h) related site: a login saved for envato.com is offered on themeforest.net (Apple's shared list)"
  A -Keys '^l' -Type 'krunk://passwords' -Wait 3000
  D pval passwords.html "LB.request('vaultSetup', { password: 'vm-Test-Passw0rd-35' }).catch(() => 'exists').then(() => LB.request('vaultSave', { entry: { id: null, origin: 'https://envato.com', username: 'related-user@example.test', password: 'Rel4ted-Secret!' } })).then(() => 'seeded', (e) => 'ERR ' + ((e && e.message) || e))"
  A -Keys '^l' -Type 'https://themeforest.net/' -Wait 8000 -Name rh0-themeforest
  R shot.ps1 -Name fw3 -Esc
  p=$(D pval themeforest "(() => { const f = document.createElement('form'); f.innerHTML = '<input id=krunk-ru name=username autocomplete=username placeholder=email><input type=password name=password>'; f.style.cssText = 'position:fixed;top:40px;left:40px;z-index:2147483647;background:#fff;padding:24px;border:2px solid #333'; document.body.appendChild(f); const r = document.getElementById('krunk-ru').getBoundingClientRect(); return Math.round(r.x + r.width / 2) + ' ' + Math.round(r.y + r.height / 2); })()")
  sh=$(D shellh); echo "field at $p, shell height $sh"
  # The page starts under the shell (and the bookmarks bar): click the injected field like a user.
  A -Cx "${p% *}" -Cy "$(( ${p#* } + sh ))" -Wait 2500 -Name rh1-related-row
  D popup
  ssh windows "Select-String -Path C:/pipeline/krunk/p0350-t2/Krunk/krunk.log -Pattern 'https-first|address bar: removed' | ForEach-Object { \$_.Line }" | tee "$ev/krunk-log-rerun.txt"
  scp -q -r 'windows:C:/pipeline/krunk/v0350/shots/*' "$ev/"
  ;;
https)
  # (e) only (0.35.0): 1 the first http-only visit falls back and commits http; 2 a second visit
  # in the session goes straight to http (no upgrade line); 3 example.com still upgrades; 4 after
  # Clear browsing data (cookies and site data) the host is upgraded again.
  APP=${2:-app350f}
  fixture_up
  ssh windows "Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item -Recurse -Force C:/pipeline/krunk/p0350-t5 -ErrorAction SilentlyContinue"
  R start.ps1 -App "$APP" -Prof t5 -Dev -HttpOnly
  tunnel
  R shot.ps1 -Name fw6 -Esc
  log "1 first visit"
  A -Keys '^l' -Text "'$HO/a.html'"
  A -Keys "'{ENTER}'" -Wait 6000 -Name https1-first-visit
  D address
  log "2 second visit, same session"
  A -Keys '^l' -Type "http://$HO/b.html" -Wait 4000 -Name https2-second-visit
  D address
  log "3 example.com"
  A -Keys '^l' -Type 'http://example.com' -Wait 5000 -Name https3-example
  D address
  log "4 after Clear browsing data (cookies and site data)"
  A -Keys '^l' -Type 'krunk://history' -Wait 3000
  D pval history.html "LB.request('clearBrowsingData', { data: { history: false, cookies: true, cache: false, siteData: true, downloads: false, since: null } }).then(() => 'cleared', (e) => 'ERR ' + ((e && e.message) || e))"
  A -Keys '^l' -Type "http://$HO/a.html" -Wait 6000 -Name https4-after-clear
  D address
  ssh windows "Select-String -Path C:/pipeline/krunk/p0350-t5/Krunk/krunk.log -Pattern 'https-first|clear' | ForEach-Object { \$_.Line }" | tee "$ev/https-first.log"
  ssh windows "Get-NetTCPConnection -LocalPort 80 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id \$_.OwningProcess -Force -ErrorAction SilentlyContinue }"
  fixture_down
  scp -q -r 'windows:C:/pipeline/krunk/v0350/shots/https*' "$ev/"
  ;;
release)
  R start.ps1 -App "${2:-app350r}" -Prof r1 -Url http://127.0.0.1:18115/a.html
  A -Name r-fresh
  scp -q -r 'windows:C:/pipeline/krunk/v0350/shots/*' "$ev/"
  ;;
esac
