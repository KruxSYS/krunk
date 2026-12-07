# Krunk 0.32.0 chrome smoke (VM, run through the interactive task): a fresh profile for build -App
# (or -KeepProfile), optional settings (-Set "ai.enabled=true vpnrow"), then -Url. Pages are served
# from C:\pipeline\krunk\v0320 on port 18120. -Dev: KRUNK_DEVTOOLS_PORT=9222. -W/-H: window size.
param([string]$App = 'app320f', [string]$Prof = 't1', [string]$Url = 'about:blank', [switch]$Dev, [switch]$KeepProfile, [string]$Set = '', [int]$W = 1280, [int]$H = 760, [string]$EngineArgs = '')
. C:\pipeline\krunk\lib.ps1
$K = 'C:\pipeline\krunk'; $V = "$K\v0320"; $Py = 'C:\Program Files\Python312\python.exe'
$Shots = "$V\shots"; New-Item -ItemType Directory -Force $Shots | Out-Null
if (-not (Get-NetTCPConnection -LocalPort 18120 -State Listen -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $Py -ArgumentList '-m', 'http.server', '18120', '--bind', '127.0.0.1', '--directory', $V -WindowStyle Hidden
  Start-Sleep 2
}
# 0.31.1: wait until every Krunk process is gone (one left holding the profile makes the next
# start fail with "The browser engine failed to start (code 21)").
function StopAll {
  for ($i = 0; $i -lt 20 -and (Get-Process Krunk -ErrorAction SilentlyContinue); $i++) {
    Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue; Start-Sleep 1
  }
  Start-Sleep 1
}
Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Start-Sleep 3; StopAll
$P = "$K\p0320-$Prof"
function StartKrunk {
  $env:LOCALAPPDATA = $P
  if ($Dev) { $env:KRUNK_DEVTOOLS_PORT = '9222' } else { Remove-Item Env:KRUNK_DEVTOOLS_PORT -ErrorAction SilentlyContinue }
  if ($EngineArgs) { Start-Process -FilePath "$K\$App\Krunk.exe" -WorkingDirectory "$K\$App" -ArgumentList $EngineArgs.Split(' ') }
  else { Start-Process -FilePath "$K\$App\Krunk.exe" -WorkingDirectory "$K\$App" }
  for ($i = 0; $i -lt 80 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 500 }
  $A = MainWindow; [U]::MoveWindow($A, 0, 0, $W, $H, $true) | Out-Null; Start-Sleep 5
  [U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [void][U]::SetForegroundWindow($A)
  [U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 800
}
if (-not $KeepProfile) {
  Remove-Item -Recurse -Force $P -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $P | Out-Null
  StartKrunk
  for ($i = 0; $i -lt 60 -and -not (Test-Path "$P\Krunk\browser.db"); $i++) { Start-Sleep 1 }
  Start-Sleep 6
  Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
  Start-Sleep 4; StopAll
}
if ($Set) {
  $out = & $Py "$V\setprof.py" "$P\Krunk\browser.db" @($Set.Split(' ')) 2>&1
  Log "setprof $Set -> $out"
}
StartKrunk
Click 640 30 300
# A test build shows the Repair popup (its files differ from the published release): Later.
if ($Dev) { Start-Sleep 14; Click 1127 175 800; Click 640 30 300 }
if ($Url -ne 'about:blank') { Go $Url 2500 }
Log "krunk $App $Prof $Url set=[$Set] args=[$EngineArgs] ${W}x$H"
