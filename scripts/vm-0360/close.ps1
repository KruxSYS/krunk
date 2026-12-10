# Krunk 0.36.0: closes Krunk cleanly (its window's close message; the last window ends Krunk and
# saves the session) and waits until the process is gone.
param([int]$Wait = 20)
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0360\shots'
Get-Process Krunk -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }
for ($i = 0; $i -lt $Wait * 2 -and (Get-Process Krunk -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 500 }
Log "close: krunk running=$([bool](Get-Process Krunk -ErrorAction SilentlyContinue))"
