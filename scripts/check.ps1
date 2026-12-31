$ErrorActionPreference = 'Stop'

function Invoke-Cargo([string[]]$CargoArguments) {
    & cargo @CargoArguments
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $CargoArguments failed with exit code $LASTEXITCODE"
    }
}

Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    Invoke-Cargo @('fmt', '--check')
    Invoke-Cargo @('clippy', '--all-targets', '--', '-D', 'warnings')
    Invoke-Cargo @('test', '--', '--skip', 'capture::tests::capture_screen_works', '--skip', 'clipboard')
    if ((Get-Item -LiteralPath 'AGENTS.md').Length -ge 16384) {
        throw 'AGENTS.md must be smaller than 16384 bytes.'
    }
} finally {
    Pop-Location
}
