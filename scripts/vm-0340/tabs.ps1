# Krunk 0.34.0 tab drag/close smoke (VM, through the interactive task, after vm-0320/start.ps1 with a
# 1280x760 window at 0,0): four tabs; tab 1 dragged by its favicon, shot mid-drag (the dragged tab
# must be a solid card), dropped; then tab 2's close button and a shot after the shrink.
param([string]$Name = 't')
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0320\shots'
$U = 'http://127.0.0.1:18120/'
Go "${U}a.html" 1500
foreach ($p in 'b.html', 'c.html', 'a.html?four') { Keys '^t' 700; Go "$U$p" 1500 }
Start-Sleep 1; Shot "$Name-1-tabs"
# Tab 1's favicon (the client starts at x 8: window border; tabs at +8, favicon +12; 256 wide).
AbsMove 36 20; [U]::SetCursorPos(36, 20) | Out-Null; Start-Sleep -Milliseconds 200
[SI]::Mouse(2, 0, 0) | Out-Null; Start-Sleep -Milliseconds 300
# 108 px: over tab 2's icon and title, not yet past its centre.
for ($i = 1; $i -le 12; $i++) { AbsMove (36 + 9 * $i) 20; Start-Sleep -Milliseconds 25 }
Start-Sleep -Milliseconds 400; Shot "$Name-2-drag-mid"
for ($i = 1; $i -le 16; $i++) { AbsMove (144 + 12 * $i) 20; Start-Sleep -Milliseconds 25 }
Start-Sleep -Milliseconds 200; [SI]::Mouse(4, 0, 0) | Out-Null; Start-Sleep -Milliseconds 900
Shot "$Name-3-dropped"
# Tab 2's close button (right end of the second tab), then the pointer stays on the strip.
Click 514 20 700; Shot "$Name-4-closed"
AbsMove 640 300; Start-Sleep -Milliseconds 700; Shot "$Name-5-left-strip"
Log "tabs smoke $Name done"
