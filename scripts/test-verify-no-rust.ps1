param(
    [string]$RealBinary
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-ThrowsLike {
    param(
        [Parameter(Mandatory)][scriptblock]$Action,
        [Parameter(Mandatory)][string]$Pattern,
        [Parameter(Mandatory)][string]$Case
    )
    try {
        & $Action | Out-Null
    }
    catch {
        if ($_.Exception.Message -like $Pattern) {
            return
        }
        throw "[$Case] Unexpected error: $($_.Exception.Message)"
    }
    throw "[$Case] Expected failure matching '$Pattern', but succeeded."
}

function Test-ChildOfDirectory {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )
    $base = Get-Item -LiteralPath $Parent -Force
    $child = Get-Item -LiteralPath $Candidate -Force
    $child.PSIsContainer -and $null -ne $child.Parent -and
        !($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
        [string]::Equals($child.Parent.FullName, $base.FullName, [StringComparison]::OrdinalIgnoreCase)
}

$tempBase = (Get-Item -LiteralPath $env:TEMP -Force).FullName
$root = New-Item -ItemType Directory -Path (Join-Path $tempBase ('luxion-verify-script-test-' + [guid]::NewGuid()))
$distRoot = New-Item -ItemType Directory -Path (Join-Path $tempBase ('luxion-verify-dist-test-' + [guid]::NewGuid()))
$resolvedRoot = $root.FullName
$resolvedDistRoot = $distRoot.FullName
if (!(Test-ChildOfDirectory -Candidate $resolvedRoot -Parent $tempBase) -or
    !(Test-ChildOfDirectory -Candidate $resolvedDistRoot -Parent $tempBase)) {
    throw 'Fixture directory resolved outside the temporary folder.'
}
try {
    $scriptsDir = New-Item -ItemType Directory -Path (Join-Path $root.FullName 'scripts')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'verify-no-rust.ps1'), (Join-Path $PSScriptRoot 'release-inputs.ps1') -Destination $scriptsDir.FullName
    $verifyScript = Join-Path $scriptsDir.FullName 'verify-no-rust.ps1'

    $version = '0.2.1'
    Set-Content -LiteralPath (Join-Path $root.FullName 'Cargo.toml') -Value "[package]`nname = `"luxion-management`"`nversion = `"$version`"`n" -Encoding UTF8
    $tracked = Join-Path $root.FullName 'tracked.txt'
    Set-Content -LiteralPath $tracked -Value 'baseline' -Encoding UTF8
    Set-Content -LiteralPath (Join-Path $root.FullName '.gitignore') -Value "target/`n" -Encoding UTF8

    Push-Location -LiteralPath $root.FullName
    try {
        git init -q | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'git init failed.' }
        git config user.name 'Luxion Test'
        git config user.email 'luxion@example.invalid'
        git add Cargo.toml tracked.txt .gitignore scripts/verify-no-rust.ps1 scripts/release-inputs.ps1
        if ($LASTEXITCODE -ne 0) { throw 'git add failed.' }
        git commit -q -m 'fixture'
        if ($LASTEXITCODE -ne 0) { throw 'git commit failed.' }

        . (Join-Path $scriptsDir.FullName 'release-inputs.ps1')
        $inputs = Get-LuxionReleaseInputs
    }
    finally {
        Pop-Location
    }

    $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITEW6432')
    if (!$arch) { $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE') }
    $targetTriple = switch ($arch) {
        'AMD64' { 'x86_64-pc-windows-msvc' }
        'ARM64' { 'aarch64-pc-windows-msvc' }
        'x86'   { 'i686-pc-windows-msvc' }
        default { throw "Unsupported Windows architecture '$arch'." }
    }

    $uatDir = New-Item -ItemType Directory -Path (Join-Path $root.FullName "target\uat\$version") -Force
    $binaryPath = Join-Path $uatDir.FullName 'luxion-management.exe'
    [IO.File]::WriteAllBytes($binaryPath, [byte[]]@(0x4D, 0x5A, 0x00, 0x00))
    $hash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $sumsPath = Join-Path $uatDir.FullName 'SHA256SUMS.txt'
    $manifestPath = Join-Path $uatDir.FullName 'build-inputs.json'

    function Write-ValidMetadata {
        Set-Content -LiteralPath $sumsPath -Value "$hash  luxion-management.exe" -Encoding ASCII
        [pscustomobject]@{
            Version = $version
            Target = $targetTriple
            Revision = $inputs.Revision
            Snapshot = $inputs.Snapshot
            Toolchain = 'fixture'
            SHA256 = $hash
        } | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    }

    # 1. Wrong filename in SHA256SUMS.txt is rejected.
    Write-ValidMetadata
    Set-Content -LiteralPath $sumsPath -Value "$hash  other.exe" -Encoding ASCII
    Assert-ThrowsLike -Case 'checksum filename mismatch' -Pattern '*exactly one entry for luxion-management.exe*' -Action {
        & $verifyScript -IsolatedHost
    }

    # 2. Missing build-inputs.json is rejected when -Binary is omitted.
    Write-ValidMetadata
    Remove-Item -LiteralPath $manifestPath -Force
    Assert-ThrowsLike -Case 'missing manifest' -Pattern '*build manifest is missing*' -Action {
        & $verifyScript -IsolatedHost
    }

    # 3. Wrong Version, Target, SHA256, and Revision are rejected.
    Write-ValidMetadata
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    $manifest.Version = '9.9.9'
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    Assert-ThrowsLike -Case 'version mismatch' -Pattern '*version does not match*' -Action {
        & $verifyScript -IsolatedHost
    }

    Write-ValidMetadata
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    $manifest.Target = 'unknown-pc-windows-msvc'
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    Assert-ThrowsLike -Case 'target mismatch' -Pattern '*target does not match*' -Action {
        & $verifyScript -IsolatedHost
    }

    Write-ValidMetadata
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    $manifest.SHA256 = ('0' * 64)
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    Assert-ThrowsLike -Case 'manifest sha256 mismatch' -Pattern '*build manifest SHA-256*' -Action {
        & $verifyScript -IsolatedHost
    }

    Write-ValidMetadata
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    $manifest.Revision = ('a' * 40)
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    Assert-ThrowsLike -Case 'revision mismatch' -Pattern '*different release inputs*' -Action {
        & $verifyScript -IsolatedHost
    }

    # 4. Modifying a tracked file invalidates the snapshot check.
    Write-ValidMetadata
    Set-Content -LiteralPath $tracked -Value 'modified' -Encoding UTF8
    Assert-ThrowsLike -Case 'stale tracked file' -Pattern '*different release inputs*' -Action {
        & $verifyScript -IsolatedHost
    }
    Set-Content -LiteralPath $tracked -Value 'baseline' -Encoding UTF8

    # 5. Explicit -Binary works outside Git/without release-inputs.ps1 or build-inputs.json (and without Git on PATH).
    $standaloneScript = Join-Path $distRoot.FullName 'verify-no-rust.ps1'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'verify-no-rust.ps1') -Destination $standaloneScript
    $distDir = New-Item -ItemType Directory -Path (Join-Path $distRoot.FullName 'dist')
    $distExe = Join-Path $distDir.FullName 'luxion-management.exe'
    if ($RealBinary) {
        Copy-Item -LiteralPath $RealBinary -Destination $distExe
    } else {
        Copy-Item -LiteralPath $binaryPath -Destination $distExe
    }
    $distHash = (Get-FileHash -LiteralPath $distExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $distSums = Join-Path $distDir.FullName 'SHA256SUMS.txt'
    Set-Content -LiteralPath $distSums -Value "$distHash  luxion-management.exe" -Encoding ASCII

    $originalPath = $env:PATH
    try {
        $env:PATH = ''
        if ($RealBinary) {
            $result = & $standaloneScript -IsolatedHost -Binary $distExe
            if (!$result -or $result.Binary -ne $distExe) {
                throw '[explicit -Binary real] Expected smoke result.'
            }
        } else {
            # Without a real PE, reaching Process::Start proves checksum passed and Git/manifest were skipped.
            Assert-ThrowsLike -Case 'explicit -Binary skips git and manifest' -Pattern '*Exception calling "Start"*' -Action {
                & $standaloneScript -IsolatedHost -Binary $distExe
            }
        }

        Set-Content -LiteralPath $distSums -Value "$distHash  wrong-name.exe" -Encoding ASCII
        Assert-ThrowsLike -Case 'explicit -Binary rejects wrong checksum filename' -Pattern '*exactly one entry for luxion-management.exe*' -Action {
            & $standaloneScript -IsolatedHost -Binary $distExe
        }
    }
    finally {
        $env:PATH = $originalPath
    }

    # 6. CARGO_TARGET_DIR redirects the default managed binary lookup.
    $originalTargetDir = $env:CARGO_TARGET_DIR
    try {
        $customTarget = New-Item -ItemType Directory -Path (Join-Path $root.FullName "custom-target\uat\$version") -Force
        Copy-Item -LiteralPath $binaryPath, $sumsPath, $manifestPath -Destination $customTarget.FullName
        $env:CARGO_TARGET_DIR = 'custom-target'
        Set-Content -LiteralPath $tracked -Value 'stale-custom-target' -Encoding UTF8
        Assert-ThrowsLike -Case 'CARGO_TARGET_DIR lookup validates manifest' -Pattern '*different release inputs*' -Action {
            & $verifyScript -IsolatedHost
        }
    }
    finally {
        Set-Content -LiteralPath $tracked -Value 'baseline' -Encoding UTF8
        if ($null -eq $originalTargetDir) {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        } else {
            $env:CARGO_TARGET_DIR = $originalTargetDir
        }
    }

    [pscustomobject]@{
        Result = 'All verify-no-rust.ps1 manifest and checksum regression checks passed.'
        RealBinaryTested = [bool]$RealBinary
    }
}
finally {
    foreach ($dir in @($resolvedRoot, $resolvedDistRoot)) {
        if ($dir -and (Test-Path -LiteralPath $dir -PathType Container) -and
            (Test-ChildOfDirectory -Candidate $dir -Parent $tempBase)) {
            Remove-Item -LiteralPath $dir -Recurse -Force
        }
    }
}
