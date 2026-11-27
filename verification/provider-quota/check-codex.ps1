[CmdletBinding()]
param(
    [ValidateRange(1, 60)]
    [int] $TimeoutSeconds = 20
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Send-Message($Child, [hashtable] $Message) {
    $Child.StandardInput.WriteLine(($Message | ConvertTo-Json -Compress -Depth 5))
    $Child.StandardInput.Flush()
}

function Receive-Response($Child, [int] $Id, [DateTimeOffset] $Deadline) {
    while ([DateTimeOffset]::UtcNow -lt $Deadline) {
        $remaining = $Deadline - [DateTimeOffset]::UtcNow
        $line = $Child.StandardOutput.ReadLineAsync().WaitAsync($remaining).GetAwaiter().GetResult()
        if ($null -eq $line) { throw 'protocol_stream_closed' }
        $message = ConvertFrom-Json -InputObject $line -AsHashtable
        if ($message.id -eq $Id -and !$message.Contains('method')) { return $message }
    }
    throw 'protocol_timeout'
}

function Describe-Window($Window) {
    if ($Window -isnot [System.Collections.IDictionary]) { return $null }

    $duration = $Window.windowDurationMins
    [ordered]@{
        windowDurationMins = if (($duration -is [long] -or $duration -is [int]) -and $duration -gt 0) { $duration }
        usedPercentPresent = ($Window.usedPercent -is [double] -or $Window.usedPercent -is [long] -or $Window.usedPercent -is [int])
        resetsAtPresent = ($Window.resetsAt -is [long] -or $Window.resetsAt -is [int])
    }
}

$summary = [ordered]@{ status = 'probe_failed' }
$exitCode = 1
$child = $null
$phase = 'launch'

try {
    $launcher = [Diagnostics.ProcessStartInfo]::new()
    $launcher.FileName = (Get-Process -Id $PID).Path
    foreach ($argument in @('-NoProfile', '-NonInteractive', '-Command', 'codex app-server --listen stdio://')) {
        $launcher.ArgumentList.Add($argument)
    }
    $launcher.UseShellExecute = $false
    $launcher.CreateNoWindow = $true
    $launcher.RedirectStandardInput = $true
    $launcher.RedirectStandardOutput = $true
    $launcher.RedirectStandardError = $true
    $child = [Diagnostics.Process]::Start($launcher)
    # Consume diagnostics without retaining or printing their contents.
    $null = $child.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
    $deadline = [DateTimeOffset]::UtcNow.AddSeconds($TimeoutSeconds)

    $phase = 'initialize'
    Send-Message $child @{
        id = 1
        method = 'initialize'
        params = @{ clientInfo = @{ name = 'agent_workspace_quota_probe'; version = '0.1.0' } }
    }
    $initialized = Receive-Response $child 1 $deadline
    if (!$initialized.Contains('result')) { throw 'initialization_rejected' }
    Send-Message $child @{ method = 'initialized'; params = @{} }

    $phase = 'rate_limits_read'
    Send-Message $child @{ id = 2; method = 'account/rateLimits/read' }
    $response = Receive-Response $child 2 $deadline
    if ($response.error) {
        $summary.status = 'rate_limits_read_rejected'
        $summary.rpcErrorCode = [int]$response.error.code
    } elseif ($response.result.rateLimits -is [System.Collections.IDictionary]) {
        $summary.status = 'rate_limits_read_succeeded'
        $legacy = $response.result.rateLimits
        $buckets = $response.result.rateLimitsByLimitId
        $summary.legacy = @{
            primary = Describe-Window $legacy.primary
            secondary = Describe-Window $legacy.secondary
        }
        $summary.multiBucketPresent = $buckets -is [System.Collections.IDictionary]
        if ($summary.multiBucketPresent) {
            $summary.bucketWindows = @(
                foreach ($bucket in $buckets.Values) {
                    @{
                        primary = Describe-Window $bucket.primary
                        secondary = Describe-Window $bucket.secondary
                    }
                }
            )
        }
        $exitCode = 0
    } else {
        $summary.status = 'unexpected_rate_limits_shape'
    }
} catch {
    # Exception messages may contain raw input or diagnostics.
    $summary.status = 'probe_failed'
    $summary.phase = $phase
    if ($_.Exception -is [TimeoutException] -or $_.Exception.InnerException -is [TimeoutException]) {
        $summary.status = 'probe_timeout'
    }
} finally {
    if ($null -ne $child) {
        try {
            try { $child.StandardInput.Close() } catch [IO.IOException] { }
            if (!$child.WaitForExit(2000)) {
                $child.Kill($true)
                if (!$child.WaitForExit(2000)) { throw 'process_exit_unconfirmed' }
                $summary.processExit = 'forced'
                $exitCode = 1
            } else {
                $summary.processExit = 'after_stdin_closed'
                if ($child.ExitCode -ne 0) { $exitCode = 1 }
            }
        } catch {
            $summary.processExit = 'unknown'
            $exitCode = 1
        } finally {
            $child.Dispose()
        }
    }
}

$summary | ConvertTo-Json -Compress -Depth 8
exit $exitCode
