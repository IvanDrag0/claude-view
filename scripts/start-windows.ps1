<#
.SYNOPSIS
  Builds claude-view and starts it on Windows.
.DESCRIPTION
  Installs packages when they are missing, builds the chat helper, the web app and the server,
  then runs the server until Ctrl+C. Needs Node, Bun, Rust and Git for Windows on PATH.
  Stop it with Ctrl+C: that also removes its hooks from ~/.claude/settings.json.
.PARAMETER NoBuild
  Start the last build without building again.
.PARAMETER BuildOnly
  Build, but do not start.
.EXAMPLE
  bun run start:windows
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/start-windows.ps1 -NoBuild
#>
param([switch]$NoBuild, [switch]$BuildOnly)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$server = Join-Path $root 'target\release\claude-view.exe'

function Invoke-Step([string]$Name, [scriptblock]$Command) {
    Write-Host "== $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (exit code $LASTEXITCODE)" }
}

Push-Location $root
try {
    if (-not $NoBuild) {
        foreach ($tool in 'git', 'node', 'bun', 'cargo') {
            if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "$tool is not on PATH" }
        }
        # A plain `bash` can be the WSL one, so use the one that belongs to Git.
        $gitRoot = (git --exec-path) -replace '[\\/](mingw|clangarm)\w+[\\/].*$', ''
        $bash = Join-Path $gitRoot 'bin\bash.exe'
        if (-not (Test-Path $bash)) { throw "Git Bash not found at $bash" }

        if (-not (Test-Path 'node_modules')) {
            Invoke-Step 'Install packages' { bun install --frozen-lockfile --ignore-scripts }
        }
        Invoke-Step 'Build the chat helper' { bun run build:sidecar }
        Invoke-Step 'Build the web app' { bunx turbo build --filter=@claude-view/web }
        Invoke-Step 'Build the server' { & $bash scripts/cq build --release -p claude-view-server }
    }
    if ($BuildOnly) { return }
    if (-not (Test-Path $server)) { throw 'No build found. Run this script without -NoBuild first.' }

    # Set inside a Claude Code session; they would make a chat's Claude process misbehave.
    Remove-Item Env:CLAUDECODE, Env:CLAUDE_CODE_SSE_PORT, Env:CLAUDE_CODE_ENTRYPOINT -ErrorAction SilentlyContinue
    & $server
}
finally {
    Pop-Location
}
