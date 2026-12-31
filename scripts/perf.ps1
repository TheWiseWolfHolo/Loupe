# 采集待机 CPU 占用和工作集。OCR 会话卸载后再开始采样。
# 用法（Loupe 在托盘常驻，采样期间不操作程序）：
#   pwsh -File scripts/perf.ps1
#   pwsh -File scripts/perf.ps1 -Seconds 10
param(
    [ValidateRange(1, 3600)]
    [int]$Seconds = 5
)

$ErrorActionPreference = "Stop"
$p = Get-Process loupe -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) {
    Write-Host '[loupe] 未找到运行中的 Loupe 进程。' -ForegroundColor Yellow
    exit 1
}

Write-Host "[loupe] PID $($p.Id)，采样 ${Seconds}s"
$elapsed = [Diagnostics.Stopwatch]::StartNew()
$t1 = $p.TotalProcessorTime
Start-Sleep -Seconds $Seconds
$p.Refresh()
$t2 = $p.TotalProcessorTime

$cpuMs = ($t2 - $t1).TotalMilliseconds
$cpuPct = $cpuMs / $elapsed.Elapsed.TotalMilliseconds / [Environment]::ProcessorCount * 100

# Private Working Set 需性能计数器；不可用时回退到工作集
$privateWs = $null
try {
    $counters = '\Process(loupe*)\ID Process', '\Process(loupe*)\Working Set - Private'
    $samples = (Get-Counter $counters).CounterSamples
    $instance = $samples | Where-Object {
        $_.Path.EndsWith('\id process') -and [int]$_.CookedValue -eq $p.Id
    } | Select-Object -First 1
    if ($instance) {
        $sample = $samples | Where-Object {
            $_.InstanceName -eq $instance.InstanceName -and $_.Path.EndsWith('\working set - private')
        } | Select-Object -First 1
        if ($sample) { $privateWs = [int64]$sample.CookedValue }
    }
} catch {
    Write-Host '[loupe] 私有工作集性能计数器不可用。' -ForegroundColor DarkGray
}

Write-Host ""
if ($null -ne $privateWs) {
    $memoryStatus = if ($privateWs -le 25MB) { '达标' } else { '超出目标' }
    Write-Host ("Private Working Set : {0,8:N1} MB   （目标 ≤ 25 MB）{1}" -f ($privateWs / 1MB), $memoryStatus)
} else {
    Write-Host 'Private Working Set : 无可用样本，待机内存目标未核验。'
}
Write-Host ("Working Set         : {0,8:N1} MB" -f ($p.WorkingSet64 / 1MB))
Write-Host ("Peak Working Set    : {0,8:N1} MB" -f ($p.PeakWorkingSet64 / 1MB))
Write-Host ("待机 CPU            : {0,8:N4} %    （目标 0%）" -f $cpuPct)
Write-Host ("CPU 时间增量        : {0,8:N1} ms / ${Seconds}s" -f $cpuMs)
