# 安装 models.lock.json 指定的离线 OCR 模型和 Windows x64 推理运行库（支持主源与 fallbackUrls 顺序回退及 SHA-256 校验）。
# 传入 -WithInpaint 时额外下载并校验 MI-GAN 离线 AI 擦除模型（migan_pipeline_v2.onnx）。
param(
    [string]$ModelsDir = (Join-Path $env:APPDATA 'loupe\models'),
    [switch]$WithInpaint
)

$ErrorActionPreference = 'Stop'
$lockPath = Join-Path $PSScriptRoot 'models.lock.json'
if (-not (Test-Path -LiteralPath $lockPath -PathType Leaf)) {
    $lockPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'models.lock.json'
}
if (-not (Test-Path -LiteralPath $lockPath -PathType Leaf)) {
    throw "未找到 models.lock.json（已检查脚本同目录及上级目录）"
}

$lock = Get-Content -LiteralPath $lockPath -Raw -Encoding UTF8 | ConvertFrom-Json
$ModelsDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ModelsDir)

function Assert-FileHash([string]$PathName, [string]$Expected) {
    $actual = (Get-FileHash -LiteralPath $PathName -Algorithm SHA256).Hash
    if ($actual -ne $Expected) {
        throw "SHA-256 不匹配：$PathName（预期 $Expected，实测 $actual）"
    }
}

function Get-AssetCandidateUrls($Asset) {
    $candidates = @()
    if (-not [string]::IsNullOrWhiteSpace($Asset.url)) {
        $candidates += [string]$Asset.url
    }
    if ($null -ne $Asset.PSObject.Properties['fallbackUrls'] -and $null -ne $Asset.fallbackUrls) {
        foreach ($fallback in @($Asset.fallbackUrls)) {
            if (-not [string]::IsNullOrWhiteSpace($fallback)) {
                $candidates += [string]$fallback
            }
        }
    }
    return $candidates
}

function Receive-AssetFromUrl([string]$Url, $Asset, [string]$Destination) {
    if (-not $Asset.archiveEntry) {
        Invoke-WebRequest -Uri $Url -UseBasicParsing -OutFile $Destination -TimeoutSec 300
        return
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $package = [IO.Path]::GetTempFileName()
    try {
        Invoke-WebRequest -Uri $Url -UseBasicParsing -OutFile $package -TimeoutSec 300
        $archive = [IO.Compression.ZipFile]::OpenRead($package)
        try {
            $entry = $archive.GetEntry($Asset.archiveEntry)
            if (-not $entry) { throw "下载包缺少 $($Asset.archiveEntry)" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $Destination, $true)
        } finally {
            $archive.Dispose()
        }
    } finally {
        if ([IO.File]::Exists($package)) { [IO.File]::Delete($package) }
    }
}

$assets = @($lock.files)
if ($WithInpaint) {
    $assets += [pscustomobject]@{
        name         = 'migan_pipeline_v2.onnx'
        sha256       = '6f1f3530a1a2324b19752018ce756088b07973cda8d7d890034ace5c8a48c40b'
        url          = 'https://huggingface.co/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx'
        fallbackUrls = @(
            'https://hf-mirror.com/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx'
        )
        archiveEntry = $null
    }
}

$missing = @(foreach ($asset in $assets) {
    $path = Join-Path $ModelsDir $asset.name
    if (Test-Path -LiteralPath $path) {
        Assert-FileHash $path $asset.sha256
        Write-Host "[loupe] 已校验 $($asset.name)"
    } else {
        $asset
    }
})

if ($missing.Count -eq 0) { return }

[void][IO.Directory]::CreateDirectory($ModelsDir)
foreach ($asset in $missing) {
    $path = Join-Path $ModelsDir $asset.name
    $candidates = @(Get-AssetCandidateUrls $asset)
    if ($candidates.Count -eq 0) {
        throw "资产 $($asset.name) 缺少可用下载地址"
    }
    $staged = "$path.$([Guid]::NewGuid().ToString('N')).download"
    $lastError = $null
    $installed = $false
    try {
        for ($i = 0; $i -lt $candidates.Count; $i++) {
            $candidateUrl = $candidates[$i]
            if ([IO.File]::Exists($staged)) { [IO.File]::Delete($staged) }
            try {
                Write-Host "[loupe] 下载 $($asset.name)（来源 $($i + 1)/$($candidates.Count)）"
                Receive-AssetFromUrl $candidateUrl $asset $staged
                Assert-FileHash $staged $asset.sha256
                [IO.File]::Move($staged, $path)
                Write-Host "[loupe] 已安装并校验 $($asset.name)"
                $installed = $true
                break
            } catch {
                $lastError = $_
                if ([IO.File]::Exists($staged)) { [IO.File]::Delete($staged) }
                if ($i + 1 -lt $candidates.Count) {
                    Write-Warning "[loupe] 下载或校验 $($asset.name) 失败（$candidateUrl）：$($_.Exception.Message)，尝试下一个备用源"
                }
            }
        }
        if (-not $installed) {
            throw "下载 $($asset.name) 失败，所有来源均不可用：$($lastError.Exception.Message)"
        }
    } finally {
        if ([IO.File]::Exists($staged)) { [IO.File]::Delete($staged) }
    }
}
