# Krunk 0.37.0 smoke: type an address into address-form.html (screen coordinates of the first
# form at 1280x800 with the window at 0,0), choose the country, optionally press Place order.
param([switch]$Submit)
. C:\pipeline\krunk\lib.ps1
$Shots = 'C:\pipeline\krunk\v0370\shots'; New-Item -ItemType Directory -Force $Shots | Out-Null
$fields = @(
  @(186, 'Ann'), @(213, 'Smith'), @(240, 'ACME'), @(267, '1 Main St'), @(294, 'Flat 2'),
  @(321, 'Springfield'), @(348, 'IL'), @(375, '62701'), @(428, '{+}1 555 0100'), @(455, 'ann@example.com'))
foreach ($f in $fields) { Click 331 $f[0] 250; Keys '^a' 100; Keys '{DEL}' 100; Keys $f[1] 200 }
# The country <select>: focus it and type the start of the option.
Click 331 402 400; Keys 'United S' 300; Keys '{ENTER}' 300
if ($Submit) { Click 331 482 1500 }
Log "fill-address submit=$Submit"
