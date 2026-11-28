[CmdletBinding()]
param(
    [string] $AgyPath = 'C:\Users\gogog\AppData\Local\agy\bin\agy.exe',
    [ValidateRange(30, 180)]
    [int] $TimeoutSeconds = 90
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if (-not (Test-Path -LiteralPath $AgyPath)) {
    Write-Output (@{ status = 'agy_missing'; agyPath = $AgyPath } | ConvertTo-Json -Compress)
    exit 1
}

$version = & $AgyPath --version 2>&1 | ForEach-Object { "$_" } | Select-Object -First 1
$startedUtc = [DateTimeOffset]::UtcNow

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $AgyPath
$psi.Arguments = "-p `"/usage`" --print-timeout ${TimeoutSeconds}s --output-format text"
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true

$child = [System.Diagnostics.Process]::Start($psi)
if (-not $child.WaitForExit($TimeoutSeconds * 1000 + 5000)) {
    try { $child.Kill($true) } catch { }
    Write-Output (@{ status = 'timeout'; version = $version; startedUtc = $startedUtc.ToString('o') } | ConvertTo-Json -Compress)
    exit 1
}

$stdout = $child.StandardOutput.ReadToEnd()
$stderr = $child.StandardError.ReadToEnd()
$exit = $child.ExitCode

$rows = @()
foreach ($line in ($stdout -split "`n")) {
    $line = $line.Trim()
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    $parts = $line -split "`t"
    if ($parts.Count -lt 4) { continue }
    $windowLabel = $parts[1]
    $kind = if ($windowLabel -match 'Five\s*Hour') { 'five_hour' } elseif ($windowLabel -match 'Weekly') { 'weekly' } else { 'other' }
    $resetRaw = $parts[3]
    $resetPlausible = $resetRaw -match '^\d{4}-\d{2}-\d{2}T' -and $resetRaw -notlike '1970-01-01*'
    $rows += [ordered]@{
        modelGroup = $parts[0]
        windowLabel = $windowLabel
        windowKind = $kind
        remainingPercent = $parts[2]
        resetAtUtc = $resetRaw
        resetPlausible = $resetPlausible
    }
}

$fiveHourGemini = @($rows | Where-Object { $_.windowKind -eq 'five_hour' -and $_.modelGroup -eq 'Gemini Models' -and $_.resetPlausible })
$weeklyGemini = @($rows | Where-Object { $_.windowKind -eq 'weekly' -and $_.modelGroup -eq 'Gemini Models' -and $_.resetPlausible })

$ok = ($exit -eq 0) -and ($fiveHourGemini.Count -ge 1) -and ($weeklyGemini.Count -ge 1)

$summary = [ordered]@{
    status = if ($ok) { 'observed_both_windows' } else { 'probe_incomplete' }
    version = $version
    startedUtc = $startedUtc.ToString('o')
    exitCode = $exit
    rowCount = $rows.Count
    geminiFiveHourObserved = ($fiveHourGemini.Count -ge 1)
    geminiWeeklyObserved = ($weeklyGemini.Count -ge 1)
    stderrLength = $stderr.Length
}

if ($ok) {
    $summary.fiveHour = [ordered]@{
        remainingPercent = $fiveHourGemini[0].remainingPercent
        resetAtUtc = $fiveHourGemini[0].resetAtUtc
    }
    $summary.weekly = [ordered]@{
        remainingPercent = $weeklyGemini[0].remainingPercent
        resetAtUtc = $weeklyGemini[0].resetAtUtc
    }
}

Write-Output ($summary | ConvertTo-Json -Compress -Depth 4)
exit $(if ($ok) { 0 } else { 1 })