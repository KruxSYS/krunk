# Krunk 0.36.0 smoke (VM, run through the interactive task): a fresh profile for build -App (or
# -KeepProfile), then -Url. Pages are served from C:\pipeline\krunk\v0360 on port 18116.
# -Dev: KRUNK_DEVTOOLS_PORT=9222. -Crash: the running Krunk is killed (an unclean exit) instead of
# closed. -Extra: extra command-line switches (not -Args: that is PowerShell's automatic variable) (e.g. "--low-memory-test=20").
param([string]$App = 'app360f', [string]$Prof = 't1', [string]$Url = 'about:blank', [switch]$Dev, [switch]$KeepProfile,
  [switch]$Crash, [string]$Extra = '', [int]$W = 1280, [int]$H = 760)
. C:\pipeline\krunk\lib.ps1
$K = 'C:\pipeline\krunk'; $V = "$K\v0360"; $Py = 'C:\Program Files\Python312\python.exe'
$Shots = "$V\shots"; New-Item -ItemType Directory -Force $Shots | Out-Null
# serve.py: no-store, and every request in access.log (the lazy-restore check reads it).
if (-not (Get-NetTCPConnection -LocalPort 18116 -State Listen -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $Py -ArgumentList "$V\serve.py", $V -WindowStyle Hidden
}
# 127.0.0.2: a third site for the bounce checks (another registrable "domain" without DNS).
if (-not (Get-NetTCPConnection -LocalAddress 127.0.0.2 -LocalPort 18116 -State Listen -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $Py -ArgumentList "$V\serve.py", $V, '127.0.0.2' -WindowStyle Hidden
  Start-Sleep 2
}
if ($Crash) {
  Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 2
  Log "killed Krunk (unclean exit)"
} else {
  Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
  Start-Sleep 4; Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
}
$P = "$K\p0360-$Prof"
function StartKrunk([string]$a) {
  $env:LOCALAPPDATA = $P
  if ($Dev) { $env:KRUNK_DEVTOOLS_PORT = '9222' } else { Remove-Item Env:KRUNK_DEVTOOLS_PORT -ErrorAction SilentlyContinue }
  if ($a) { Start-Process -FilePath "$K\$App\Krunk.exe" -WorkingDirectory "$K\$App" -ArgumentList $a.Split(' ') }
  else { Start-Process -FilePath "$K\$App\Krunk.exe" -WorkingDirectory "$K\$App" }
  for ($i = 0; $i -lt 80 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 500 }
  $A = MainWindow; [U]::MoveWindow($A, 0, 0, $W, $H, $true) | Out-Null; Start-Sleep 5
  [U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [void][U]::SetForegroundWindow($A)
  [U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 800
}
if (-not $KeepProfile) {
  Remove-Item -Recurse -Force $P -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $P | Out-Null
  StartKrunk ''
  Start-Sleep 6
  Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
  Start-Sleep 4; Get-Process Krunk -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
}
StartKrunk $Extra
Click 640 30 300
# A test build shows the Repair popup (its files differ from the published release): Later.
if ($Dev) { Start-Sleep 14; Click 1127 175 800; Click 640 30 300 }
if ($Url -ne 'about:blank') { Go $Url 2500 }
Log "krunk $App $Prof $Url args=[$Extra] crash=$Crash keep=$KeepProfile ${W}x$H"
