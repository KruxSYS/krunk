# Krunk 0.36.0: one desktop action on the main window, in CSS px of its client area (d0310.mjs
# `rect` prints them): -Cx/-Cy click there (-Right: right-click, -Middle: middle-click), -Keys
# SendKeys tokens (space separated), then -Type a literal string and Enter, -Size "w,h" resizes the
# window, -Text types a literal string (no Enter), then a screenshot -Name (none when empty).
param([double]$Cx = -1, [double]$Cy = -1, [switch]$Right, [switch]$Middle, [string]$Keys = '', [string]$Text = '', [string]$Type = '', [string]$Size = '', [string]$Name = '', [int]$Wait = 900)
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0360\shots'
$A = MainWindow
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
if ($Text) { Start-Sleep -Milliseconds 300; Keys $Text 1200 }
if ($Type) { Start-Sleep -Milliseconds 1500; Keys $Type 300; Keys '{ENTER}' 3000 }
if ($Name) { Start-Sleep -Milliseconds 500; Shot $Name }
$fw = [U]::FindWindow([NullString]::Value, 'Windows Security')
Log "act cx=$Cx cy=$Cy right=$Right middle=$Middle keys=[$Keys] size=[$Size] shot=$Name client=$($c.Left),$($c.Top) scale=$($c.Scale) firewall=$($fw -ne [IntPtr]::Zero)"
