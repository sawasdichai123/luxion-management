Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-inputs.ps1')

function Invoke-Cargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($args -join ' ') failed with exit code $LASTEXITCODE."
    }
}

if ($env:OS -ne 'Windows_NT') {
    throw 'Run Windows release verification on Windows.'
}

Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
try {
    $rustVersion = & rustc -vV
    if ($LASTEXITCODE -ne 0) {
        throw "rustc -vV failed with exit code $LASTEXITCODE."
    }
    $hostLine = $rustVersion | Where-Object { $_ -like 'host: *' }
    $targetTriple = $hostLine -replace '^host: ', ''
    if ($targetTriple -notlike '*-windows-*') {
        throw 'A Windows Rust toolchain is required to verify the Windows release.'
    }

    $inputs = Get-LuxionReleaseInputs
    Invoke-Cargo fmt --check
    Invoke-Cargo clippy --locked --all-targets '--' '-D' warnings
    Invoke-Cargo test --locked
    Invoke-Cargo build --locked --release --target $targetTriple --bin luxion-management

    $metadata = Invoke-Cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    $package = $metadata.packages | Where-Object { $_.name -eq 'luxion-management' }
    $sourceDirectory = Join-Path (Join-Path $metadata.target_directory $targetTriple) 'release'
    $packageDirectory = Join-Path (Join-Path $metadata.target_directory 'uat') $package.version
    New-Item -ItemType Directory -Path $packageDirectory -Force | Out-Null
    $current = Get-LuxionReleaseInputs
    if ($inputs.Revision -ne $current.Revision -or $inputs.Snapshot -ne $current.Snapshot) {
        throw 'Release inputs changed during verification. Run verify-release.ps1 again.'
    }

    $binaryName = 'luxion-management.exe'
    $binaryPath = Join-Path $packageDirectory $binaryName
    Copy-Item -LiteralPath (Join-Path $sourceDirectory $binaryName) -Destination $binaryPath
    $hash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $packageDirectory 'SHA256SUMS.txt') -Value "$hash  $binaryName" -Encoding ASCII
    [pscustomobject]@{
        Version = $package.version
        Target = $targetTriple
        Revision = $inputs.Revision
        Snapshot = $inputs.Snapshot
        Toolchain = $rustVersion -join "`n"
        SHA256 = $hash
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $packageDirectory 'build-inputs.json') -Encoding UTF8

    [pscustomobject]@{
        Binary = $binaryPath
        Version = $package.version
        Target = $targetTriple
        SHA256 = $hash
        AutomatedChecks = 'Cargo tests passed using mock providers and readiness fixtures.'
        Pending = 'Packaged executable smoke on the agreed Windows host. Live prompts require verified subscription readiness.'
    }
}
finally {
    Pop-Location
}
