Get-Process mimir -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Get-Process jarvis -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
for ($i = 0; $i -lt 20; $i++) {
    if (-not (Get-Process mimir -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 250
}
try { Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:9878/shutdown' -TimeoutSec 2 -ErrorAction SilentlyContinue | Out-Null } catch {}
# Mimir's own speech-to-text (Whisper on the GPU); Mimir starts it again
try { Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:9879/shutdown' -TimeoutSec 2 -ErrorAction SilentlyContinue | Out-Null } catch {}
Start-Sleep -Milliseconds 600
Get-CimInstance Win32_Process -Filter "Name='python.exe'" | Where-Object { $_.CommandLine -like '*mimir_tts_server.py*' -or $_.CommandLine -like '*mimir_stt_server.py*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Milliseconds 400

# Windows can hold the old program, or a virus scan the new one, for a moment (22 Dec): try for 10 seconds
$copied = $false
for ($i = 0; $i -lt 20 -and -not $copied; $i++) {
    try {
        Copy-Item "$PSScriptRoot\rust_mimir\target\release\mimir.exe" -Destination "$PSScriptRoot\mimir.exe" -Force -ErrorAction Stop
        $copied = $true
    } catch {
        $why = $_
        Start-Sleep -Milliseconds 500
    }
}
if (-not $copied) { Write-Output "The new version could not be put in place, so the OLD one starts: $why" }

$launchedAdmin = $false
$task = Get-ScheduledTask -TaskName 'MimirVoiceStartup' -ErrorAction SilentlyContinue
if ($task) {
    try {
        Start-ScheduledTask -TaskName 'MimirVoiceStartup' -ErrorAction Stop
        Start-Sleep -Milliseconds 700
        $p = Get-Process mimir -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($p) {
            Write-Output "Mimir launched as Administrator via Scheduled Task 'MimirVoiceStartup' (PID $($p.Id))."
            $launchedAdmin = $true
        }
    } catch {}
}

if (-not $launchedAdmin) {
    $wmi = [wmiclass]"Win32_Process"
    $res = $wmi.Create("$PSScriptRoot\mimir.exe", $PSScriptRoot, $null)
    if ($res.ReturnValue -eq 0) {
        Write-Output "Mimir launched with PID $($res.ProcessId) (run tools\install_admin_startup.ps1 once as Admin to elevate startup)."
    } else {
        Write-Error "Failed to launch Mimir: return value $($res.ReturnValue)"
    }
}
