param(
    [string]$Binary = (Join-Path $PSScriptRoot '..\target\uat\0.2.0\luxion-management.exe'),
    [switch]$IsolatedHost
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$rustCommands = @(Get-Command cargo,rustc,rustup -ErrorAction SilentlyContinue)
$rustHomes = @(
    (Join-Path $env:USERPROFILE '.cargo\bin'),
    (Join-Path $env:USERPROFILE '.rustup\toolchains')
)
if ($env:CARGO_HOME) { $rustHomes += Join-Path $env:CARGO_HOME 'bin' }
if ($env:RUSTUP_HOME) { $rustHomes += Join-Path $env:RUSTUP_HOME 'toolchains' }
$rustFiles = @($rustHomes | Where-Object { Test-Path -LiteralPath $_ })
if (!$IsolatedHost -and ($rustCommands.Count -gt 0 -or $rustFiles.Count -gt 0)) {
    throw 'Rust was detected on this host. Use a Windows test environment without Rust, or use -IsolatedHost for a same-host smoke test.'
}

$binaryPath = (Resolve-Path -LiteralPath $Binary).Path
$checksum = Join-Path (Split-Path -Parent $binaryPath) 'SHA256SUMS.txt'
$expected = (Get-Content -Raw -LiteralPath $checksum).Trim().Split(' ')[0]
if ((Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash -ne $expected) {
    throw 'The executable does not match the release checksum.'
}

$tempRoot = (Resolve-Path -LiteralPath $env:TEMP).Path.TrimEnd('\')
$scratch = New-Item -ItemType Directory -Path (Join-Path $tempRoot ('luxion-uat-' + [guid]::NewGuid()))
if (!(($scratch.FullName).StartsWith($tempRoot + '\', [StringComparison]::OrdinalIgnoreCase))) {
    throw 'The test directory is outside the expected temporary folder.'
}

function New-IsolatedProcess {
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $binaryPath
    $start.WorkingDirectory = $scratch.FullName
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
    $start.EnvironmentVariables.Clear()
    $start.EnvironmentVariables['SystemRoot'] = $env:SystemRoot
    $start.EnvironmentVariables['PATH'] = (Join-Path $env:SystemRoot 'System32') + ';' + $env:SystemRoot
    foreach ($variable in @('USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TMP', 'TEMP')) {
        $start.EnvironmentVariables[$variable] = $scratch.FullName
    }
    $start
}

try {
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $prompt = [string]([char]0x0E17) + [char]0x0E14 + [char]0x0E2A + [char]0x0E2D + [char]0x0E1A + ' Luxion'
    foreach ($provider in @('gpt', 'antigravity')) {
        $start = New-IsolatedProcess
        $start.Arguments = "--mock-cli $provider"
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.StandardOutputEncoding = $utf8
        $process = [Diagnostics.Process]::Start($start)
        try {
            $outputTask = $process.StandardOutput.ReadToEndAsync()
            $request = @{
                id = 1; provider = $provider; kind = 'chat'; workspace = $scratch.FullName
                access = 'read_only'; prompt = $prompt; handoff = $null
            } | ConvertTo-Json -Compress
            $bytes = $utf8.GetBytes($request)
            $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
            $process.StandardInput.Close()
            if (!$process.WaitForExit(10000)) { throw "The $provider mock process did not finish." }
            $output = $outputTask.GetAwaiter().GetResult()
            if ($process.ExitCode -ne 0 -or !$output.Contains("[mock:$provider]") -or !$output.Contains($prompt)) {
                throw "The $provider mock stream did not contain the expected UTF-8 output."
            }
        }
        finally {
            if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
            $process.Dispose()
        }
    }
    $desktop = [Diagnostics.Process]::Start((New-IsolatedProcess))
    try {
        if (!$desktop.WaitForInputIdle(10000) -or $desktop.HasExited) {
            throw 'The desktop process did not reach its GUI message loop.'
        }
        if (!(Test-Path -LiteralPath (Join-Path $scratch.FullName 'Luxion\history.sqlite3'))) {
            throw 'The desktop process did not create its isolated SQLite store.'
        }
    }
    finally {
        if (!$desktop.HasExited) { $desktop.Kill(); $desktop.WaitForExit() }
        $desktop.Dispose()
    }
    [pscustomobject]@{
        Binary = $binaryPath
        Environment = $(if ($IsolatedHost) { 'Same host, Rust isolated from the child process' } else { 'Windows host with no Rust toolchain detected' })
        Result = 'SHA-256, both packaged mock CLI streams and desktop startup passed'
    }
}
finally {
    Remove-Item -LiteralPath $scratch.FullName -Recurse -Force
}
