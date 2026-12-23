# Run this optional sampler in a separate PowerShell process while testing tray mode.
[CmdletBinding()]
param(
    [ValidateRange(5, 86400)][int]$DurationSeconds = 120,
    [ValidateRange(1, 60)][int]$IntervalSeconds = 5,
    [ValidateRange(1, 2147483647)][int]$ProcessId,
    [string]$OutputPath = (Join-Path (Get-Location) ("overlay-resources-{0}.csv" -f (Get-Date -Format 'yyyyMMdd-HHmmss')))
)
$ErrorActionPreference = 'Stop'
$taskProcesses = @(Get-Process -Name AchievementLabs -ErrorAction SilentlyContinue)
if ($PSBoundParameters.ContainsKey('ProcessId')) {
    $taskProcesses = @($taskProcesses | Where-Object Id -EQ $ProcessId)
}
if ($taskProcesses.Count -ne 1) {
    throw "Expected one AchievementLabs process; found $($taskProcesses.Count). Start the dev build and pass -ProcessId if multiple copies are running."
}
$taskProcessId = $taskProcesses[0].Id
$taskOutput = [IO.Path]::GetFullPath($OutputPath)
$taskRows = [Collections.Generic.List[object]]::new()
$taskPrevious = $null
$taskStarted = [DateTimeOffset]::UtcNow
try {
    while (([DateTimeOffset]::UtcNow - $taskStarted).TotalSeconds -le $DurationSeconds) {
        $taskProcess = Get-Process -Id $taskProcessId -ErrorAction SilentlyContinue
        if ($null -eq $taskProcess) { break }
        $taskNow = [DateTimeOffset]::UtcNow
        $taskCpu = $taskProcess.TotalProcessorTime.TotalSeconds
        $taskPercent = if ($null -ne $taskPrevious) {
            $taskElapsed = ($taskNow - $taskPrevious.Time).TotalSeconds
            if ($taskElapsed -gt 0) { [Math]::Round(100 * ($taskCpu - $taskPrevious.Cpu) / $taskElapsed / [Environment]::ProcessorCount, 2) } else { $null }
        } else { $null }
        $taskRows.Add([pscustomobject]@{
            Utc = $taskNow.ToString('O')
            CpuPercent = $taskPercent
            WorkingSetMB = [Math]::Round($taskProcess.WorkingSet64 / 1MB, 1)
            PrivateMB = [Math]::Round($taskProcess.PrivateMemorySize64 / 1MB, 1)
        })
        $taskPrevious = @{ Time = $taskNow; Cpu = $taskCpu }
        Start-Sleep -Seconds $IntervalSeconds
    }
} finally {
    if ($taskRows.Count -gt 0) {
        $taskRows | Export-Csv -LiteralPath $taskOutput -NoTypeInformation
        Write-Output "Saved $($taskRows.Count) samples to $taskOutput"
    }
}
