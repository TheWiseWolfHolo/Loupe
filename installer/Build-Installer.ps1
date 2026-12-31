param(
    [string]$BinaryPath = '',
    [string]$OutputDir = '',
    [string]$IsccPath = '',
    [switch]$SkipBuild,
    [switch]$CleanTarget
)

$ErrorActionPreference = 'Stop'

$InstallerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $InstallerDir
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $RepoRoot 'dist'
}

function Write-Step([string]$Msg) {
    Write-Host "[loupe-installer] $Msg"
}

function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Resolve-IsccPath([string]$ExplicitPath) {
    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (Test-Path -LiteralPath $ExplicitPath -PathType Leaf) {
            return [IO.Path]::GetFullPath($ExplicitPath)
        }
        throw "Inno Setup compiler not found at: $ExplicitPath"
    }

    $cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source -and (Test-Path -LiteralPath $cmd.Source -PathType Leaf)) {
        return $cmd.Source
    }

    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    )
    foreach ($candidate in $candidates) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }
    throw 'Inno Setup 6 (ISCC.exe) not found. Install Inno Setup 6, add ISCC.exe to PATH, or pass -IsccPath.'
}

# 1. Version from Cargo.toml
$cargoToml = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw -Encoding UTF8
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw 'Failed to parse version from Cargo.toml'
}
$version = $Matches[1]
Write-Step "Target version: $version"

# 2. Discover ISCC.exe
$IsccPath = Resolve-IsccPath $IsccPath
Write-Step "Using ISCC: $IsccPath"

# 3. Build or resolve release binary
if ([string]::IsNullOrWhiteSpace($BinaryPath)) {
    if (-not $SkipBuild) {
        Write-Step 'Building release binary (cargo build --release) ...'
        Push-Location -LiteralPath $RepoRoot
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) { throw "cargo build --release exited with $LASTEXITCODE" }
        } finally {
            Pop-Location
        }
    }
    $BinaryPath = Join-Path $RepoRoot 'target\release\loupe.exe'
}
$BinaryPath = [IO.Path]::GetFullPath($BinaryPath)
if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "loupe.exe not found: $BinaryPath"
}
$exeInfo = Get-Item -LiteralPath $BinaryPath
$exeSha = Get-Sha256Hex $BinaryPath
Write-Step ("Binary OK: {0} ({1:N2} MB, sha256={2})" -f $BinaryPath, ($exeInfo.Length / 1MB), $exeSha.Substring(0, 12))

# 4. Ensure ChineseSimplified.isl has UTF-8 BOM for Inno Setup 6
$islPath = Join-Path $InstallerDir 'ChineseSimplified.isl'
$islText = [IO.File]::ReadAllText($islPath, [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText($islPath, $islText, [Text.UTF8Encoding]::new($true))

# 5. Refresh Achromatic Crystal artwork
Write-Step 'Generating light/dark high-DPI installer artwork ...'
& python (Join-Path $InstallerDir 'gen_artwork.py')
if ($LASTEXITCODE -ne 0) { throw 'gen_artwork.py failed' }

# 6. Compile Setup.exe
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
[void][IO.Directory]::CreateDirectory($OutputDir)
$issPath = Join-Path $InstallerDir 'Loupe.iss'
Write-Step 'Compiling Loupe Setup with Inno Setup 6 ...'
& $IsccPath `
    "/DAppVersion=$version" `
    "/DSourceExe=$BinaryPath" `
    "/DOutputDirectory=$OutputDir" `
    $issPath
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

$setupExe = Join-Path $OutputDir "Loupe-$version-Setup.exe"
if (-not (Test-Path -LiteralPath $setupExe -PathType Leaf)) {
    throw "Expected setup output missing: $setupExe"
}
$setupInfo = Get-Item -LiteralPath $setupExe
$setupSha = Get-Sha256Hex $setupExe
Write-Step ("Built setup: {0} ({1:N2} MB, sha256={2})" -f $setupExe, ($setupInfo.Length / 1MB), $setupSha.Substring(0, 12))

if ($CleanTarget) {
    $targetDir = Join-Path $RepoRoot 'target'
    if (Test-Path -LiteralPath $targetDir) {
        Write-Step "Cleaning local Cargo build cache: $targetDir ..."
        Remove-Item -LiteralPath $targetDir -Recurse -Force
    }
}
