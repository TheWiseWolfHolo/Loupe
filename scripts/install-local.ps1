param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Loupe'),
    [string]$DataDir = (Join-Path $env:APPDATA 'loupe'),
    [string]$BinaryPath = '',
    [switch]$SkipBuild,
    [switch]$NoStartMenu,
    [switch]$NoDesktop,
    [switch]$CleanTarget,
    [switch]$Uninstall
)

# PowerShell 5.1+ 兼容的 Loupe 当前用户安装脚本
$ErrorActionPreference = 'Stop'

function Resolve-FullPath([string]$PathValue) {
    $full = [IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($PathValue))
    $root = [IO.Path]::GetPathRoot($full)
    if ($full.Length -gt $root.Length) {
        return $full.TrimEnd('\', '/')
    }
    return $full
}

function Normalize-PathKey([string]$PathValue) {
    if ([string]::IsNullOrWhiteSpace($PathValue)) { return '' }
    $clean = $PathValue -replace '^\\\\\?\\UNC\\', '\\' -replace '^\\\\\?\\', ''
    return ([IO.Path]::GetFullPath($clean)).TrimEnd('\').ToLowerInvariant()
}

function Test-PathOverlap([string]$Parent, [string]$Child) {
    $p = Normalize-PathKey $Parent
    $c = Normalize-PathKey $Child
    if ([string]::IsNullOrWhiteSpace($p) -or [string]::IsNullOrWhiteSpace($c)) { return $false }
    if ($p -eq $c) { return $true }
    $prefix = if ($p.EndsWith('\')) { $p } else { "$p\" }
    return $c.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

function Get-Sha256Hex([string]$FilePath) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [IO.File]::OpenRead($FilePath)
        try {
            return ([BitConverter]::ToString($sha.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
        } finally {
            $stream.Dispose()
        }
    } finally {
        $sha.Dispose()
    }
}

function Assert-Pe64Binary([string]$FilePath) {
    $bytes = [IO.File]::ReadAllBytes($FilePath)
    if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "Invalid PE header (missing MZ): $FilePath"
    }
    $peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($peOffset -lt 0 -or ($peOffset + 24) -gt $bytes.Length) {
        throw "Invalid PE header offset: $FilePath"
    }
    if ($bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or $bytes[$peOffset + 2] -ne 0 -or $bytes[$peOffset + 3] -ne 0) {
        throw "Invalid PE signature: $FilePath"
    }
    $machine = [BitConverter]::ToUInt16($bytes, $peOffset + 4)
    if ($machine -ne 0x8664) {
        throw ("Unexpected PE machine 0x{0:X4} (expected 0x8664 x64): {1}" -f $machine, $FilePath)
    }
    return 'PE32+ x64'
}

function Write-Step([string]$Message) {
    Write-Host "[loupe] $Message"
}

$RepoRoot = Resolve-FullPath (Split-Path -Parent $PSScriptRoot)
$InstallDir = Resolve-FullPath $InstallDir
$DataDir = Resolve-FullPath $DataDir
$ExePath = Join-Path $InstallDir 'loupe.exe'
$ReceiptPath = Join-Path $InstallDir 'installation.json'
$RoamingDir = Resolve-FullPath (Join-Path $env:APPDATA 'loupe')
$StartMenuShortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Loupe.lnk'
$DesktopDir = [Environment]::GetFolderPath('Desktop')
$DesktopShortcut = if (-not [string]::IsNullOrWhiteSpace($DesktopDir)) { Join-Path $DesktopDir 'Loupe.lnk' } else { '' }

function Stop-InstalledLoupe {
    $procs = @(Get-CimInstance -ClassName Win32_Process -Filter "Name = 'loupe.exe'" -ErrorAction SilentlyContinue | Where-Object {
        $_.ExecutablePath -and (Normalize-PathKey $_.ExecutablePath) -eq (Normalize-PathKey $ExePath)
    })
    if ($procs.Count -eq 0) { return }
    foreach ($p in $procs) {
        Write-Step "Stopping running installed loupe.exe (PID $($p.ProcessId)) ..."
        $procObj = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
        if ($procObj) {
            try { [void]$procObj.CloseMainWindow() } catch {}
            if (-not $procObj.WaitForExit(3000)) {
                Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
                [void]$procObj.WaitForExit(3000)
            }
        }
    }
}

function Ensure-DataDir {
    # Default path (%APPDATA%\loupe) requires no NTFS junction.
    if ((Normalize-PathKey $DataDir) -eq (Normalize-PathKey $RoamingDir)) {
        [void][IO.Directory]::CreateDirectory($DataDir)
        Write-Step "Data directory OK: $DataDir"
        return $null
    }

    if ((Test-PathOverlap $RoamingDir $DataDir) -or (Test-PathOverlap $DataDir $RoamingDir)) {
        throw "Custom -DataDir ('$DataDir') and roaming directory ('$RoamingDir') cannot be nested inside each other."
    }

    [void][IO.Directory]::CreateDirectory($DataDir)

    # Custom -DataDir: link %APPDATA%\loupe -> $DataDir via NTFS directory junction.
    $roamingItem = Get-Item -LiteralPath $RoamingDir -Force -ErrorAction SilentlyContinue
    if ($null -ne $roamingItem) {
        $isReparse = (($roamingItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)
        if ($isReparse) {
            $rawTarget = if ($roamingItem.PSObject.Properties.Name -contains 'Target' -and $roamingItem.Target) {
                [string](@($roamingItem.Target)[0])
            } else { '' }
            if ((Normalize-PathKey $rawTarget) -eq (Normalize-PathKey $DataDir)) {
                Write-Step "Junction OK: $RoamingDir -> $DataDir"
                return "$RoamingDir -> $DataDir"
            }
            throw "Roaming path $RoamingDir is already a reparse point targeting '$rawTarget' (expected '$DataDir')."
        }

        Write-Step "Migrating existing data from $RoamingDir -> $DataDir ..."
        $srcDirs = @(Get-ChildItem -LiteralPath $RoamingDir -Recurse -Directory -Force)
        $srcFiles = @(Get-ChildItem -LiteralPath $RoamingDir -Recurse -File -Force)
        $conflicts = @()
        foreach ($sd in $srcDirs) {
            $rel = $sd.FullName.Substring($RoamingDir.Length).TrimStart('\')
            $dst = Join-Path $DataDir $rel
            if (Test-Path -LiteralPath $dst -PathType Leaf) {
                $conflicts += "$rel (directory vs file)"
            }
        }
        foreach ($sf in $srcFiles) {
            $rel = $sf.FullName.Substring($RoamingDir.Length).TrimStart('\')
            $dst = Join-Path $DataDir $rel
            if (Test-Path -LiteralPath $dst -PathType Leaf) {
                $srcHash = Get-Sha256Hex $sf.FullName
                $dstHash = Get-Sha256Hex $dst
                if ($srcHash -ne $dstHash) {
                    $conflicts += $rel
                }
            } elseif (Test-Path -LiteralPath $dst) {
                $conflicts += "$rel (file vs directory)"
            }
        }
        if ($conflicts.Count -gt 0) {
            $listed = ($conflicts | Select-Object -First 10) -join ', '
            throw "Migration aborted to prevent data loss: $($conflicts.Count) conflict(s) exist between '$RoamingDir' and '$DataDir' ($listed). Merge or back them up manually before retrying."
        }

        foreach ($sd in $srcDirs) {
            $rel = $sd.FullName.Substring($RoamingDir.Length).TrimStart('\')
            $dst = Join-Path $DataDir $rel
            [void][IO.Directory]::CreateDirectory($dst)
        }
        foreach ($sf in $srcFiles) {
            $rel = $sf.FullName.Substring($RoamingDir.Length).TrimStart('\')
            $dst = Join-Path $DataDir $rel
            if (-not (Test-Path -LiteralPath $dst -PathType Leaf)) {
                $dstParent = Split-Path -Parent $dst
                [void][IO.Directory]::CreateDirectory($dstParent)
                [IO.File]::Copy($sf.FullName, $dst, $false)
            }
        }
        $liveSrcFiles = @(Get-ChildItem -LiteralPath $RoamingDir -Recurse -File -Force)
        foreach ($sf in $liveSrcFiles) {
            $rel = $sf.FullName.Substring($RoamingDir.Length).TrimStart('\')
            $dst = Join-Path $DataDir $rel
            if (-not (Test-Path -LiteralPath $dst -PathType Leaf)) {
                throw "Migration verification failed: missing $dst (source changed during migration)"
            }
            $liveSrcHash = Get-Sha256Hex $sf.FullName
            $dstHash = Get-Sha256Hex $dst
            if ($dstHash -ne $liveSrcHash) {
                throw "Migration verification failed: live SHA-256 mismatch for $rel (source may have been modified during migration)"
            }
        }

        $backupDir = "$RoamingDir.migrated-$(Get-Date -Format 'yyyyMMddHHmmss')"
        [IO.Directory]::Move($RoamingDir, $backupDir)
        try {
            $mk = & cmd.exe /c "mklink /J `"$RoamingDir`" `"$DataDir`"" 2>&1
            if ($LASTEXITCODE -ne 0) {
                throw "mklink /J failed: $($mk -join ' ')"
            }
            $check = Get-Item -LiteralPath $RoamingDir -Force
            if (($check.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                throw "Created path is not a reparse point: $RoamingDir"
            }
            Remove-Item -LiteralPath $backupDir -Recurse -Force
            Write-Step "Migrated $($srcFiles.Count) file(s) and linked $RoamingDir -> $DataDir"
            return "$RoamingDir -> $DataDir"
        } catch {
            if (-not (Test-Path -LiteralPath $RoamingDir) -and (Test-Path -LiteralPath $backupDir)) {
                [IO.Directory]::Move($backupDir, $RoamingDir)
            }
            throw
        }
    } else {
        $parent = Split-Path -Parent $RoamingDir
        [void][IO.Directory]::CreateDirectory($parent)
        $mk = & cmd.exe /c "mklink /J `"$RoamingDir`" `"$DataDir`"" 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw "mklink /J failed: $($mk -join ' ')"
        }
        Write-Step "Created junction: $RoamingDir -> $DataDir"
        return "$RoamingDir -> $DataDir"
    }
}

function Resolve-ShortcutIconLocation {
    $srcIco = Join-Path $RepoRoot 'assets\icons\app.ico'
    if (Test-Path -LiteralPath $srcIco -PathType Leaf) {
        $icoHash = (Get-Sha256Hex $srcIco).Substring(0, 8)
        $dstIco = Join-Path $DataDir "loupe-icon-$icoHash.ico"
        Get-ChildItem -LiteralPath $DataDir -Filter 'loupe-icon-*.ico' -File -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -ne $dstIco } |
            Remove-Item -Force -ErrorAction SilentlyContinue
        if (-not (Test-Path -LiteralPath $dstIco -PathType Leaf)) {
            [IO.File]::Copy($srcIco, $dstIco, $true)
        }
        return "$dstIco,0"
    }
    return "$ExePath,0"
}

function Notify-ShellIconChange([string[]]$Paths) {
    try {
        if (-not ('LoupeShellNotify' -as [type])) {
            Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LoupeShellNotify {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern void SHChangeNotify(int wEventId, uint uFlags, string dwItem1, string dwItem2);
}
"@
        }
        foreach ($p in $Paths) {
            if (-not [string]::IsNullOrWhiteSpace($p) -and (Test-Path -LiteralPath $p)) {
                [LoupeShellNotify]::SHChangeNotify(0x2000, 0x1005, $p, $null)
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($DesktopDir) -and (Test-Path -LiteralPath $DesktopDir)) {
            [LoupeShellNotify]::SHChangeNotify(0x1000, 0x1005, $DesktopDir, $null)
        }
    } catch {}
}

function Set-ShortcutFile([string]$ShortcutPath, [string]$Label, [string]$IconLocation) {
    if ([string]::IsNullOrWhiteSpace($ShortcutPath)) { return }
    $parent = Split-Path -Parent $ShortcutPath
    [void][IO.Directory]::CreateDirectory($parent)
    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($ShortcutPath)
    $sc.TargetPath = $ExePath
    $sc.WorkingDirectory = $InstallDir
    $sc.IconLocation = $IconLocation
    $sc.Description = 'Loupe'
    $sc.Save()
    Write-Step "$Label shortcut -> $ShortcutPath"
}

if ($Uninstall) {
    Stop-InstalledLoupe
    foreach ($f in @($ExePath, $ReceiptPath, $StartMenuShortcut, $DesktopShortcut)) {
        if (-not [string]::IsNullOrWhiteSpace($f) -and (Test-Path -LiteralPath $f)) {
            Remove-Item -LiteralPath $f -Force
            Write-Step "Removed $f"
        }
    }
    if ((Test-Path -LiteralPath $InstallDir -PathType Container) -and
        -not (Get-ChildItem -LiteralPath $InstallDir -Force | Select-Object -First 1)) {
        [IO.Directory]::Delete($InstallDir)
    }
    Write-Step "Uninstalled Loupe (data preserved at $DataDir)."
    return
}

# 1. Resolve or build release binary
if ([string]::IsNullOrWhiteSpace($BinaryPath)) {
    if (-not $SkipBuild) {
        Write-Step 'Building release binary (cargo build --release) ...'
        Push-Location -LiteralPath $RepoRoot
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build --release failed with exit code $LASTEXITCODE"
            }
        } finally {
            Pop-Location
        }
    }
    $BinaryPath = Join-Path $RepoRoot 'target\release\loupe.exe'
}
$BinaryPath = Resolve-FullPath $BinaryPath
if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "Release binary not found: $BinaryPath"
}

$peArch = Assert-Pe64Binary $BinaryPath
$srcSha = Get-Sha256Hex $BinaryPath
$srcSize = (Get-Item -LiteralPath $BinaryPath).Length
Write-Step ("Verified source binary: {0} ({1:N2} MB, sha256={2})" -f $peArch, ($srcSize / 1MB), $srcSha.Substring(0, 12))

# 2. Parse metadata from Cargo.toml & git
$cargoToml = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw -Encoding UTF8
$version = if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') { $Matches[1] } else { 'unknown' }
$gitCommit = $null
$gitBranch = $null
Push-Location -LiteralPath $RepoRoot
try {
    $c = (& git rev-parse HEAD 2>$null)
    if ($LASTEXITCODE -eq 0 -and $c) { $gitCommit = $c.Trim() }
    $b = (& git rev-parse --abbrev-ref HEAD 2>$null)
    if ($LASTEXITCODE -eq 0 -and $b) { $gitBranch = $b.Trim() }
} finally {
    Pop-Location
}

# 3. Stop running installed binary before touching data directory or executable
Stop-InstalledLoupe

# 4. Ensure data directory (creates junction only when custom -DataDir differs from %APPDATA%\loupe)
$junctionInfo = Ensure-DataDir

# 5. Stage & swap installed binary atomically
[void][IO.Directory]::CreateDirectory($InstallDir)

Get-ChildItem -LiteralPath $InstallDir -Filter 'loupe.exe.old.*' -File -ErrorAction SilentlyContinue | ForEach-Object {
    try { [IO.File]::Delete($_.FullName) } catch {}
}

$tx = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$stagedExe = Join-Path $InstallDir "loupe.exe.new.$tx"
$backupExe = Join-Path $InstallDir "loupe.exe.old.$tx"
[IO.File]::Copy($BinaryPath, $stagedExe, $true)
try {
    if (Test-Path -LiteralPath $ExePath) {
        [IO.File]::Move($ExePath, $backupExe)
    }
    [IO.File]::Move($stagedExe, $ExePath)
    if (Test-Path -LiteralPath $backupExe) {
        try {
            [IO.File]::Delete($backupExe)
        } catch {
            Write-Step "Replaced live binary; old copy kept as $(Split-Path -Leaf $backupExe) until running Loupe exits."
        }
    }
} catch {
    if ((Test-Path -LiteralPath $backupExe) -and -not (Test-Path -LiteralPath $ExePath)) {
        try { [IO.File]::Move($backupExe, $ExePath) } catch {}
    }
    if (Test-Path -LiteralPath $stagedExe) {
        try { [IO.File]::Delete($stagedExe) } catch {}
    }
    throw
}

$installedSha = Get-Sha256Hex $ExePath
if ($installedSha -ne $srcSha) {
    throw "Installed SHA-256 mismatch: expected $srcSha, got $installedSha"
}

# 5. Start Menu & Desktop shortcuts
$shortcutIcon = Resolve-ShortcutIconLocation
$shortcutWritten = $null
if (-not $NoStartMenu) {
    Set-ShortcutFile -ShortcutPath $StartMenuShortcut -Label 'Start Menu' -IconLocation $shortcutIcon
    $shortcutWritten = $StartMenuShortcut
}
$desktopShortcutWritten = $null
if (-not $NoDesktop -and -not [string]::IsNullOrWhiteSpace($DesktopShortcut)) {
    Set-ShortcutFile -ShortcutPath $DesktopShortcut -Label 'Desktop' -IconLocation $shortcutIcon
    $desktopShortcutWritten = $DesktopShortcut
}
Notify-ShellIconChange @($shortcutWritten, $desktopShortcutWritten)

# 6. Inventory local OCR models in <DataDir>\models
$modelsDir = Join-Path $DataDir 'models'
$modelFiles = @()
if (Test-Path -LiteralPath $modelsDir -PathType Container) {
    $modelFiles = @(Get-ChildItem -LiteralPath $modelsDir -File | Sort-Object Name | ForEach-Object {
        [ordered]@{
            name       = $_.Name
            size_bytes = $_.Length
        }
    })
}

# 7. Write installation.json receipt
$receipt = [ordered]@{
    installed_at           = (Get-Date).ToString('o')
    version                = $version
    source_repo            = $RepoRoot
    branch                 = $gitBranch
    commit                 = $gitCommit
    installed_path         = $ExePath
    size_bytes             = $srcSize
    sha256                 = $installedSha
    pe_arch                = $peArch
    data_dir               = $DataDir
    junction               = $junctionInfo
    models_dir             = $modelsDir
    models_present         = $modelFiles
    start_menu_shortcut    = $shortcutWritten
    desktop_shortcut       = $desktopShortcutWritten
    launched_after_install = $false
}
[IO.File]::WriteAllText($ReceiptPath, ($receipt | ConvertTo-Json -Depth 6), (New-Object Text.UTF8Encoding($false)))
Write-Step "Installed Loupe $version -> $ExePath"
Write-Step "Receipt written -> $ReceiptPath"

# 8. Optional target/ cleanup
if ($CleanTarget) {
    $targetDir = Join-Path $RepoRoot 'target'
    if (Test-Path -LiteralPath $targetDir -PathType Container) {
        Write-Step "Cleaning local Cargo build cache: $targetDir ..."
        Remove-Item -LiteralPath $targetDir -Recurse -Force
        Write-Step "Cleaned $targetDir"
    }
}
