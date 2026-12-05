#!/bin/bash
# Krunk 0.31.1 agent-models smoke on the Windows VM (never Wine). The repro of the bug used the same
# tools on app310f (.pipeline/evidence-0.31.1/repro.md).
#   scripts/vm-0311/smoke.sh deploy [APP] [DIST]  DIST (default target/fast-dist: the pass needs the
#                                   DevTools port of a test build) -> C:\pipeline\krunk\APP (app311f),
#                                   this folder -> v0311, a firewall rule for the new exe
#   scripts/vm-0311/smoke.sh run [APP]   the pass: local mock server (mockai.py, 127.0.0.1:1234) and
#     1 Settings: add Custom http://localhost:1234/v1 (no key), Load models, pick one
#     2 the panel: header and dropdown          3 a prompt and the mock's reply
#     4 mock stopped, provider removed and added again: the dropdown's error and Retry
#     5 upgrade state (activeModel set, activeProvider ""), mock running: the dropdown lists models
# Shots: C:\pipeline\krunk\v0311\shots -> .pipeline/screenshots/0.31.1-*.png; state on stdout.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
shots=$root/../.pipeline/screenshots
R() { "$here/run.sh" "$@"; }
D() { node "$here/d0311.mjs" "$@"; }
S() { D ev settings "$1"; }
P() { D ev panel "$1"; }
shot() { R shot.ps1 -Name "$1" >/dev/null 2>&1; }
log() { echo "== $*"; }
# Opens krunk://settings through the shell's own navigate (the typed address can get lost while a
# fresh test build starts), then waits for its target.
goSettings() {
  D ev shell "(LB.post('navigate', { input: 'krunk://settings' }), 'go settings')"
  for _ in $(seq 20); do D targets | grep -q 'krunk.invalid/settings' && return 0; sleep 1; done
  echo "!! no settings page"
}
addCustom() {
  S "(() => { const k = document.getElementById('ai-kind'); k.value = 'custom'; k.dispatchEvent(new Event('change')); document.getElementById('ai-base-url').value = 'http://localhost:1234/v1'; document.getElementById('ai-add-save').click(); return 'added'; })()"
  sleep 2
}
case "${1:-run}" in
deploy)
  app=${2:-app311f}; dist=${3:-$root/target/fast-dist}
  if [ ! -f "$dist/Krunk-win-x64.zip" ] || [ "$dist/Krunk-win-x64/Krunk.dll" -nt "$dist/Krunk-win-x64.zip" ]; then
    rm -f "$dist/Krunk-win-x64.zip"; (cd "$dist" && zip -qr Krunk-win-x64.zip Krunk-win-x64)
  fi
  ssh windows "Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item -Recurse -Force -ErrorAction SilentlyContinue C:/pipeline/krunk/$app" || true
  ssh windows "Copy-Item -Recurse C:/pipeline/krunk/app300 C:/pipeline/krunk/$app"
  KRUNK_APP=$app KRUNK_DIST=$dist "$root/scripts/vm.sh" deploy
  ssh windows "if (-not (Get-NetFirewallRule -DisplayName 'Krunk test $app' -ErrorAction SilentlyContinue)) { New-NetFirewallRule -DisplayName 'Krunk test $app' -Direction Inbound -Program C:\\pipeline\\krunk\\$app\\Krunk.exe -Action Allow | Out-Null }; New-Item -ItemType Directory -Force C:/pipeline/krunk/v0311 | Out-Null"
  for f in start.ps1 act.ps1 shot.ps1 setprof.py mockai.py mock.ps1; do scp -q "$here/$f" "windows:C:/pipeline/krunk/v0311/$f"; done
  ssh windows "Remove-Item -Recurse -Force C:/pipeline/krunk/v0311/shots -ErrorAction SilentlyContinue; (Get-Item C:/pipeline/krunk/$app/Krunk.dll).LastWriteTime"
  ;;
run)
  APP=${2:-app311f}
  ssh windows "Get-Process firefox -ErrorAction SilentlyContinue | Stop-Process -Force" || true
  log "1 fresh profile, AI on, Custom provider without a key, Load models, pick one"
  R mock.ps1 -Port 1234 >/dev/null 2>&1
  R start.ps1 -App "$APP" -Prof s1 -Dev -Set '"ai.enabled=true"' -Url krunk://settings >/dev/null 2>&1
  "$here/tunnel.sh" || exit 1
  goSettings; sleep 2
  addCustom
  S "(() => { document.getElementById('ai-load-models').click(); return 'loading'; })()"; sleep 3
  S "document.getElementById('ai-models-status').textContent + ' | ' + [...document.querySelectorAll('#ai-models .ai-model')].map(b => b.dataset.id).join(',')"
  S "(() => { document.querySelectorAll('#ai-models .ai-model')[1].click(); return 'picked'; })()"; sleep 2
  S "(document.getElementById('ai-model-row').scrollIntoView({ block: 'center' }), 'scrolled')"; sleep 1
  shot 1-settings-models
  D ai
  log "2 the panel: header and the dropdown"
  D ev shell "(document.getElementById('agent').click(), 'open')"; sleep 4
  D cfg
  D models
  shot 2-panel-models
  log "3 a prompt and the mock's reply"
  P "(document.getElementById('model').click(), document.getElementById('input').value = 'Say hello', document.getElementById('input').dispatchEvent(new Event('input')), document.getElementById('send').click(), 'sent')"
  sleep 8
  P "JSON.stringify([...document.querySelectorAll('.msg')].map(m => m.className + ': ' + m.textContent.trim().slice(0, 120)))"
  shot 3-reply
  log "4 the server stopped, the provider removed and added again: error and Retry"
  R mock.ps1 -Stop >/dev/null 2>&1
  S "(() => { Page.confirm = () => Promise.resolve(true); document.querySelector('.ai-provider .ai-remove').click(); return 'removed'; })()"; sleep 2
  addCustom
  D ai
  sleep 3
  D models
  shot 4-panel-error
  P "(document.querySelector('#models .mretry') ? (document.querySelector('#models .mretry').click(), 'retry clicked') : 'no retry')"; sleep 1
  P "document.getElementById('models').innerText"; sleep 3
  P "document.getElementById('models').innerText"
  log "5 upgrade state: activeModel set, activeProvider empty (as 0.31.0 could leave it)"
  R mock.ps1 -Port 1234 >/dev/null 2>&1
  R start.ps1 -App "$APP" -Prof s1 -Dev -KeepProfile -Set '"ai.activeProvider= ai.activeModel=local-qwen2.5-7b"' -Url krunk://settings >/dev/null 2>&1
  ssh windows "& 'C:\\Program Files\\Python312\\python.exe' C:/pipeline/krunk/v0311/setprof.py C:/pipeline/krunk/p0311-s1/Krunk/browser.db show ai" 2>/dev/null | tr -d '\r' | sed 's/^/stored before start (after the run): /' | cut -c1-400
  "$here/tunnel.sh" || exit 1
  goSettings; sleep 2
  D ev shell "(document.getElementById('agent').click(), 'open')"; sleep 5
  D cfg
  D models
  shot 5-upgrade-models
  D ai
  mkdir -p "$shots"
  for f in 1-settings-models 2-panel-models 3-reply 4-panel-error 5-upgrade-models; do
    scp -q "windows:C:/pipeline/krunk/v0311/shots/$f.png" "$shots/0.31.1-$f.png" && echo "shot $shots/0.31.1-$f.png"
  done
  ssh windows "Get-Content C:/pipeline/krunk/p0311-s1/Krunk/krunk.log | Select-String 'ai provider|agent' | Select-Object -Last 14 | ForEach-Object { \$_.Line }" | cut -c1-200
  ;;
esac
