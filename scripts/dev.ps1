# The Windows counterpart of the devbox scripts (devbox needs Nix, which
# Windows doesn't have):
#
#   .\scripts\dev.ps1 run       build and launch the app
#   .\scripts\dev.ps1 test      unit tests
#   .\scripts\dev.ps1 check     fmt, clippy, tests
#   .\scripts\dev.ps1 licenses  regenerate assets\licenses.json
#   .\scripts\dev.ps1 bundle    build target\bundle\Plakkard-<version>-windows-x64.zip
#                               (extra arguments go to bundle-windows.ps1)
#
# Toolchain: see "Windows" in README.md.

param(
    [Parameter(Mandatory)][ValidateSet('run', 'test', 'check', 'licenses', 'bundle')]
    [string]$Task,
    [Parameter(ValueFromRemainingArguments)]$Rest
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

function Invoke-Step {
    param([string]$Exe, [string[]]$Arguments)
    # cargo reports progress on stderr. Windows PowerShell turns stderr lines
    # into errors when output is redirected, and 'Stop' would end the script
    # at the first "Compiling"; the exit code says whether it worked.
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed" }
}

switch ($Task) {
    'run' { Invoke-Step cargo (@('run') + $Rest) }
    'test' { Invoke-Step cargo (@('test') + $Rest) }
    'check' {
        Invoke-Step cargo @('fmt', '--check')
        Invoke-Step cargo @('clippy', '--all-targets', '--', '-D', 'warnings')
        Invoke-Step cargo @('test')
    }
    'licenses' {
        $py = Get-Command py -ErrorAction SilentlyContinue
        if ($py) { Invoke-Step py @('-3', 'scripts\licenses.py') }
        else { Invoke-Step python @('scripts\licenses.py') }
    }
    'bundle' { & "$PSScriptRoot\bundle-windows.ps1" @Rest }
}
