# Krunk 0.35.0 toolbar smoke (VM, run through the interactive task): a fresh profile for build -App
# (or -KeepProfile), optional settings (-Set "ai.enabled=true vpnrow"), then -Url. Pages are served
# from C:\pipeline\krunk\v0350 on port 18115. -Dev: KRUNK_DEVTOOLS_PORT=9222. -W/-H: window size.
param([string]$App = 'app350', [string]$Prof = 't1', [string]$Url = 'about:blank', [switch]$Dev, [switch]$KeepProfile, [string]$Set = '', [switch]$Seed, [switch]$HttpOnly, [int]$W = 1280, [int]$H = 760)
. C:\pipeline\krunk\lib.ps1
$K = 'C:\pipeline\krunk'; $V = "$K\v0350"; $Py = 'C:\Program Files\Python312\python.exe'
$Shots = "$V\shots"; New-Item -ItemType Directory -Force $Shots | Out-Null
# -HttpOnly (0.35.0, HTTPS-First): the same folder on port 80 only, for krunk-httponly-test.com
# (mapped to 127.0.0.1 in hosts by smoke.sh). Started here, in the desktop session: a server started
# over ssh ends with that ssh session.
if ($HttpOnly -and -not (Get-NetTCPConnection -LocalPort 80 -State Listen -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $Py -ArgumentList '-m', 'http.server', '80', '--bind', '127.0.0.1', '--directory', $V -WindowStyle Hidden
}
if (-not (Get-NetTCPConnection -LocalPort 18115 -State Listen -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $Py -ArgumentList '-m', 'http.server', '18115', '--bind', '127.0.0.1', '--directory', $V -WindowStyle Hidden
  Start-Sleep 2
}
Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Start-Sleep 3; Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
$P = "$K\p0350-$Prof"
function StartKrunk {
  $env:LOCALAPPDATA = $P
  if ($Dev) { $env:KRUNK_DEVTOOLS_PORT = '9222' } else { Remove-Item Env:KRUNK_DEVTOOLS_PORT -ErrorAction SilentlyContinue }
  Start-Process -FilePath "$K\$App\Krunk.exe" -WorkingDirectory "$K\$App"
  for ($i = 0; $i -lt 80 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 500 }
  $A = MainWindow; [U]::MoveWindow($A, 0, 0, $W, $H, $true) | Out-Null; Start-Sleep 5
  [U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [void][U]::SetForegroundWindow($A)
  [U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 800
}
if (-not $KeepProfile) {
  Remove-Item -Recurse -Force $P -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $P | Out-Null
  StartKrunk
  Start-Sleep 6
  Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
  Start-Sleep 4; Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
}
if ($Set) {
  $out = & $Py "$V\setprof.py" "$P\Krunk\browser.db" @($Set.Split(' ')) 2>&1
  Log "setprof $Set -> $out"
}
if ($Seed) {
  $out = & $Py "$V\seed.py" "$P\Krunk\browser.db" 2>&1
  Log "seed -> $out"
}
StartKrunk
Click 640 30 300
# A test build shows the Repair popup (its files differ from the published release): Later.
if ($Dev) { Start-Sleep 14; Click 1127 175 800; Click 640 30 300 }
if ($Url -ne 'about:blank') { Go $Url 2500 }
Log "krunk $App $Prof $Url set=[$Set] ${W}x$H"
