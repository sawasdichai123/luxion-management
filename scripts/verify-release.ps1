Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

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

    Invoke-Cargo fmt --check
    Invoke-Cargo clippy --locked --all-targets '--' '-D' warnings
    Invoke-Cargo test --locked
    Invoke-Cargo build --locked --release --target $targetTriple --bin luxion-management

    $metadata = Invoke-Cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    $package = $metadata.packages | Where-Object { $_.name -eq 'luxion-management' }
    $sourceDirectory = Join-Path (Join-Path $metadata.target_directory $targetTriple) 'release'
    $packageDirectory = Join-Path (Join-Path $metadata.target_directory 'uat') $package.version
    New-Item -ItemType Directory -Path $packageDirectory -Force | Out-Null

    $binaryName = 'luxion-management.exe'
    $binaryPath = Join-Path $packageDirectory $binaryName
    Copy-Item -LiteralPath (Join-Path $sourceDirectory $binaryName) -Destination $binaryPath
    $hash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $packageDirectory 'SHA256SUMS.txt') -Value "$hash  $binaryName" -Encoding ASCII

    [pscustomobject]@{
        Binary = $binaryPath
        Version = $package.version
        Target = $targetTriple
        SHA256 = $hash
        AutomatedChecks = 'Cargo tests passed using mock providers and readiness fixtures.'
        Pending = 'Manual Windows smoke on a machine without Rust. Confirm provider and capability readiness before any separately authorized live prompt.'
    }
}
finally {
    Pop-Location
}
