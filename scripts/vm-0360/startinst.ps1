# Krunk 0.36.0 final check: (re)start the installed Krunk (normal profile), window 1280x760, optional -Url.
param([string]$Url = '')
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0360\shots'
Get-Process Krunk, GetHelp -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Start-Sleep 4; Get-Process Krunk, GetHelp -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
Remove-Item Env:KRUNK_DEVTOOLS_PORT -ErrorAction SilentlyContinue
$inst = Join-Path $env:LOCALAPPDATA 'Programs\Krunk'
Start-Process -FilePath "$inst\Krunk.exe" -WorkingDirectory $inst
for ($i = 0; $i -lt 80 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 500 }
$A = MainWindow; [U]::MoveWindow($A, 0, 0, 1280, 760, $true) | Out-Null; Start-Sleep 5
[U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [void][U]::SetForegroundWindow($A); [U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
if ($Url) { Go $Url 3000 }
Log "installed krunk $((Get-Item "$inst\Krunk.exe").VersionInfo.ProductVersion) started"
