# Krunk 0.31.1 harness (VM): start (or -Stop) the local OpenAI-compatible mock (mockai.py) on
# 127.0.0.1:$Port. -Ollama: the {"models": [...]} list shape. Its requests go to mock.log.
param([int]$Port = 1234, [switch]$Stop, [switch]$Ollama)
. C:\pipeline\krunk\lib.ps1
$V = 'C:\pipeline\krunk\v0311'; $Py = 'C:\Program Files\Python312\python.exe'
Get-CimInstance Win32_Process -Filter "Name='python.exe'" | Where-Object { $_.CommandLine -match 'v0311\\[m]ockai\.py' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
if ($Stop) { Log "mock stopped"; return }
$a = @('-u', "$V\mockai.py", "$Port"); if ($Ollama) { $a += '--ollama' }
Start-Process -FilePath $Py -ArgumentList $a -WindowStyle Hidden -RedirectStandardOutput "$V\mock.log" -RedirectStandardError "$V\mock.err"
Start-Sleep 2
Log "mock on $Port listening=$([bool](Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue))"
