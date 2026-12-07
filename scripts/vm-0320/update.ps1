# Krunk 0.32.0: the installed copy (0.31.1 on the VM, normal profile) finds and installs the live 0.32.0 (copied from vm-0310).
#   -Phase find     start the installed Krunk, wait for "<Want> is available" in krunk.log, open ⋮, shot
#   -Phase click -X -Y   click at screen X,Y (the menu's update item, then the prompt's button), shot
#   -Phase wait     wait until the installed version is -Want and Krunk runs again, shot + log lines
param([string]$Phase = 'find', [string]$Want = '0.32.0', [int]$X = -1, [int]$Y = -1, [string]$Name = 'u-click')
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0320\shots'
$inst = Join-Path $env:LOCALAPPDATA 'Programs\Krunk'
$data = Join-Path $env:LOCALAPPDATA 'Krunk'
function Version { (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Krunk' -EA SilentlyContinue).DisplayVersion }
function Crashes([datetime]$since) { @(Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Id = 1000; StartTime = $since } -ErrorAction SilentlyContinue | Where-Object { $_.Message -like '*Krunk.exe*' }).Count }
if ($Phase -eq 'find') {
  Get-Process Krunk, firefox -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
  Remove-Item Env:KRUNK_DEVTOOLS_PORT -ErrorAction SilentlyContinue
  Log "[update] installed $(Version), exe $((Get-Item "$inst\Krunk.exe").VersionInfo.ProductVersion)"
  Start-Process -FilePath "$inst\Krunk.exe" -WorkingDirectory $inst
  for ($i = 0; $i -lt 80 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 500 }
  $A = MainWindow; [U]::MoveWindow($A, 0, 0, 1280, 760, $true) | Out-Null
  for ($i = 0; $i -lt 90 -and -not (Select-String -Path "$data\krunk.log" -Pattern "$([regex]::Escape($Want)) is available" -Quiet -EA SilentlyContinue); $i++) { Start-Sleep 1 }
  Log "[update] found after ~$i s: $((Select-String -Path "$data\krunk.log" -Pattern 'update' -EA SilentlyContinue | Select-Object -Last 4 | ForEach-Object { $_.Line }) -join ' | ')"
  [U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [void][U]::SetForegroundWindow($A); [U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
  Start-Sleep 1
  Shot 'u1-dot'
  Click 1260 56 1500
  Shot 'u2-menu'
} elseif ($Phase -eq 'click') {
  Click $X $Y 2500
  Shot $Name
} else {
  $t0 = Get-Date
  for ($i = 0; $i -lt 240 -and (Version) -ne $Want; $i++) { Start-Sleep 1 }
  for ($i = 0; $i -lt 60 -and (MainWindow) -eq [IntPtr]::Zero; $i++) { Start-Sleep 1 }
  Start-Sleep 8
  $A = MainWindow; if ($A -ne [IntPtr]::Zero) { [U]::MoveWindow($A, 0, 0, 1280, 760, $true) | Out-Null; Start-Sleep 2 }
  Shot 'u4-after-update'
  Log "[update] version $(Version) after $([int]((Get-Date) - $t0).TotalSeconds) s; exe $((Get-Item "$inst\Krunk.exe").VersionInfo.ProductVersion); Krunk.dll $((Get-FileHash "$inst\Krunk.dll").Hash.Substring(0,16)); running $(@(Get-Process Krunk -EA SilentlyContinue).Count) procs; crash events in the last 10 min: $(Crashes ((Get-Date).AddMinutes(-10)))"
  Log "[update] log: $((Select-String -Path "$data\krunk.log" -Pattern 'starting|update|WARN|ERROR' -EA SilentlyContinue | Select-Object -Last 6 | ForEach-Object { $_.Line }) -join ' | ')"
}
