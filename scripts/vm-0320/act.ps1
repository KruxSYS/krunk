# Krunk 0.32.0: one desktop action on the main window, in CSS px of its client area (d0310.mjs
# `rect` prints them): -Cx/-Cy click there (-Right: right-click, -Middle: middle-click), -Keys
# SendKeys tokens (space separated), then -Type a literal string and Enter, -Size "w,h" resizes the
# window, then a screenshot -Name (none when empty).
param([double]$Cx = -1, [double]$Cy = -1, [switch]$Right, [switch]$Middle, [string]$Keys = '', [string]$Type = '', [string]$Size = '', [string]$Name = '', [int]$Wait = 900, [int]$Minimize = 0, [switch]$Other)
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0320\shots'
$A = MainWindow
# 0.32.0: minimized for -Minimize seconds, then restored (ShowWindow 6 / 9); -Other: Notepad in front.
if ($Minimize -gt 0) { [U]::ShowWindow($A, 6) | Out-Null; Start-Sleep $Minimize; [U]::ShowWindow($A, 9) | Out-Null; [void][U]::SetForegroundWindow($A); Start-Sleep 2 }
if ($Other) { Start-Process notepad.exe; Start-Sleep 3 }
if ($Size) { $s = $Size.Split(','); [U]::MoveWindow($A, 0, 0, [int]$s[0], [int]$s[1], $true) | Out-Null; Start-Sleep 2 }
$c = ClientRect $A
if ($Cx -ge 0) {
  $x = [int]($c.Left + $Cx * $c.Scale); $y = [int]($c.Top + $Cy * $c.Scale)
  if ($Right) { RightClick $x $y $Wait }
  elseif ($Middle) {
    AbsMove $x $y; Start-Sleep -Milliseconds 100
    [SI]::Mouse(0x20, 0, 0) | Out-Null; Start-Sleep -Milliseconds 60
    [SI]::Mouse(0x40, 0, 0) | Out-Null; Start-Sleep -Milliseconds $Wait
  } else { Click $x $y $Wait }
}
if ($Keys) { foreach ($k in $Keys.Split(' ')) { Keys $k 400 }; Start-Sleep -Milliseconds 600 }
if ($Type) { Start-Sleep -Milliseconds 1500; Keys $Type 300; Keys '{ENTER}' 3000 }
if ($Name) { Start-Sleep -Milliseconds 500; Shot $Name }
$fw = [U]::FindWindow([NullString]::Value, 'Windows Security')
Log "act cx=$Cx cy=$Cy right=$Right middle=$Middle keys=[$Keys] size=[$Size] shot=$Name client=$($c.Left),$($c.Top) scale=$($c.Scale) firewall=$($fw -ne [IntPtr]::Zero)"
