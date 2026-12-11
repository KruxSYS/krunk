# Krunk VM check: start the vm-0370 fixture servers (127.0.0.1 and 127.0.0.2, port 18117) in the desktop session.
$V = 'C:\pipeline\krunk\v0370'; $Py = 'C:\Program Files\Python312\python.exe'
foreach ($a in '127.0.0.1', '127.0.0.2') {
  if (-not (Get-NetTCPConnection -LocalAddress $a -LocalPort 18117 -State Listen -ErrorAction SilentlyContinue)) {
    Start-Process -FilePath $Py -ArgumentList "$V\serve.py", $V, $a -WindowStyle Hidden
  }
}
Start-Sleep 2
