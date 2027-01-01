param(
    [string]$Binary,
    [switch]$IsolatedHost,
    [switch]$MockOnly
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

function Get-ExpectedChecksum {
    param(
        [Parameter(Mandatory)][string]$ChecksumPath,
        [Parameter(Mandatory)][string]$BinaryName
    )
    if (!(Test-Path -LiteralPath $ChecksumPath -PathType Leaf)) {
        throw 'The release checksum file is missing.'
    }
    $entries = @()
    foreach ($line in (Get-Content -LiteralPath $ChecksumPath)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        if ($line -match '^(?<hash>[0-9a-fA-F]{64}) [ *](?<name>.+)$') {
            if ($Matches['name'] -ceq $BinaryName) {
                $entries += $Matches['hash'].ToLowerInvariant()
            }
        }
    }
    if ($entries.Count -ne 1) {
        throw "The release checksum file must contain exactly one entry for $BinaryName."
    }
    $entries[0]
}

function Assert-ReleaseInputs {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$BinaryDir,
        [Parameter(Mandatory)][string]$ExpectedVersion,
        [Parameter(Mandatory)][string]$ActualHash
    )
    $manifestPath = Join-Path $BinaryDir 'build-inputs.json'
    if (!(Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw 'The build manifest is missing. Run verify-release.ps1 before running without -Binary.'
    }
    $verified = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    foreach ($field in @('Version', 'Target', 'Revision', 'Snapshot', 'SHA256')) {
        if ($null -eq $verified.PSObject.Properties[$field] -or [string]::IsNullOrWhiteSpace([string]$verified.$field)) {
            throw "The build manifest is missing required field '$field'. Run verify-release.ps1 again."
        }
    }
    $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITEW6432')
    if (!$arch) { $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE') }
    $expectedTarget = switch ($arch) {
        'AMD64' { 'x86_64-pc-windows-msvc' }
        'ARM64' { 'aarch64-pc-windows-msvc' }
        'x86'   { 'i686-pc-windows-msvc' }
        default { throw "Unsupported Windows architecture '$arch' for release verification." }
    }
    if ($verified.Version -cne $ExpectedVersion) {
        throw 'The verified executable version does not match Cargo.toml. Run verify-release.ps1 again.'
    }
    if ($verified.Target -cne $expectedTarget) {
        throw 'The verified executable target does not match this host architecture. Run verify-release.ps1 again.'
    }
    if ($ActualHash -cne ([string]$verified.SHA256).ToLowerInvariant()) {
        throw 'The executable does not match the build manifest SHA-256.'
    }
    . (Join-Path $PSScriptRoot 'release-inputs.ps1')
    Push-Location -LiteralPath $RepoRoot
    try {
        $inputs = Get-LuxionReleaseInputs
    }
    finally {
        Pop-Location
    }
    if ($verified.Revision -cne $inputs.Revision -or $verified.Snapshot -cne $inputs.Snapshot) {
        throw 'The verified executable was built from different release inputs. Run verify-release.ps1 again.'
    }
}

$verifyManifest = !$Binary
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$expectedVersion = $null
if ($verifyManifest) {
    $manifest = Get-Content -LiteralPath (Join-Path $repoRoot 'Cargo.toml') -Raw
    $expectedVersion = [regex]::Match($manifest, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    if (!$expectedVersion) { throw 'Pass -Binary with the path to the verified executable.' }
    $targetDir = if ($env:CARGO_TARGET_DIR) {
        if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
            $env:CARGO_TARGET_DIR
        } else {
            Join-Path $repoRoot $env:CARGO_TARGET_DIR
        }
    } else {
        Join-Path $repoRoot 'target'
    }
    $Binary = Join-Path $targetDir "uat\$expectedVersion\luxion-management.exe"
}
$binaryPath = (Resolve-Path -LiteralPath $Binary).Path
$binaryDir = Split-Path -Parent $binaryPath
$binaryName = [IO.Path]::GetFileName($binaryPath)
$actualHash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
$expectedChecksum = Get-ExpectedChecksum -ChecksumPath (Join-Path $binaryDir 'SHA256SUMS.txt') -BinaryName $binaryName
if ($actualHash -cne $expectedChecksum) {
    throw 'The executable does not match the release checksum.'
}
if ($verifyManifest) {
    Assert-ReleaseInputs -RepoRoot $repoRoot -BinaryDir $binaryDir -ExpectedVersion $expectedVersion -ActualHash $actualHash
}

$tempRoot = Get-Item -LiteralPath $env:TEMP -Force
$scratch = New-Item -ItemType Directory -Path (Join-Path $tempRoot.FullName ('luxion-uat-' + [guid]::NewGuid()))
function Test-SmokeDirectory($directory) {
    $directory.PSIsContainer -and $null -ne $directory.Parent -and
        !($directory.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
        [string]::Equals($directory.Parent.FullName, $tempRoot.FullName, [StringComparison]::OrdinalIgnoreCase)
}

if (!(Test-SmokeDirectory $scratch)) {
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
    $start.EnvironmentVariables['WINDIR'] = $env:SystemRoot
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
    if (!$MockOnly) {
        $start = New-IsolatedProcess
        $start.Arguments = '--smoke-test'
        $desktop = [Diagnostics.Process]::Start($start)
        try {
            $marker = Join-Path $scratch.FullName 'Luxion\desktop-ready'
            $timer = [Diagnostics.Stopwatch]::StartNew()
            $rendered = $false
            do {
                if ($desktop.HasExited) { throw "The desktop process exited before rendering (exit $($desktop.ExitCode))." }
                $rendered = (Test-Path -LiteralPath $marker) -and
                    (([string](Get-Content -Raw -LiteralPath $marker)).Trim() -eq 'desktop-frame-rendered')
                if (!$rendered) { Start-Sleep -Milliseconds 100 }
            } while (!$rendered -and $timer.Elapsed.TotalSeconds -lt 15)
            if (!$rendered) {
                throw 'The main Luxion window did not report a rendered frame.'
            }
            if (!(Test-Path -LiteralPath (Join-Path $scratch.FullName 'Luxion\history.sqlite3'))) {
                throw 'The desktop process did not create its isolated SQLite store.'
            }
        }
        finally {
            if (!$desktop.HasExited) { $desktop.Kill(); $desktop.WaitForExit() }
            $desktop.Dispose()
        }
    }
    [pscustomobject]@{
        Binary = $binaryPath
        Environment = $(if ($IsolatedHost) { 'Same host, Rust isolated from the child process' } else { 'Windows host with no Rust toolchain detected' })
        Result = $(if ($MockOnly) { 'SHA-256 and both packaged mock CLI streams passed (GUI smoke skipped)' } else { 'SHA-256, both packaged mock CLI streams and desktop startup passed' })
    }
}
finally {
    $current = Get-Item -LiteralPath $scratch.FullName -Force -ErrorAction SilentlyContinue
    if ($current -and (Test-SmokeDirectory $current)) {
        Remove-Item -LiteralPath $current.FullName -Recurse -Force
    }
}
