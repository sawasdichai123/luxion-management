param(
    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+-preview\.[0-9]+$')]
    [string]$PreviewVersion
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-inputs.ps1')

Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
try {
    $targetTriple = 'x86_64-pc-windows-msvc'
    $metadataJson = cargo metadata --locked --filter-platform $targetTriple --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Cargo dependency metadata is unavailable.' }
    $metadata = $metadataJson | ConvertFrom-Json
    $package = $metadata.packages | Where-Object id -EQ $metadata.resolve.root
    if (!$PreviewVersion.StartsWith("$($package.version)-preview.")) {
        throw "The preview version must correspond to Cargo version $($package.version)."
    }

    $binaryName = 'luxion-management.exe'
    $verifiedDirectory = Join-Path $metadata.target_directory "uat/$($package.version)"
    $binary = Join-Path $verifiedDirectory $binaryName
    $manifestPath = Join-Path $verifiedDirectory 'build-inputs.json'
    if (!(Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw 'The build manifest is missing. Run verify-release.ps1 before packaging.'
    }
    $verified = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    $inputs = Get-LuxionReleaseInputs
    $rustVersion = rustc -vV
    if ($LASTEXITCODE -ne 0) { throw 'The Rust toolchain version is unavailable.' }
    if ($verified.Version -ne $package.version -or $verified.Target -ne $targetTriple -or
        $verified.Revision -ne $inputs.Revision -or $verified.Snapshot -ne $inputs.Snapshot -or
        $verified.Toolchain -ne ($rustVersion -join "`n")) {
        throw 'The verified executable was built from different release inputs. Run verify-release.ps1 again.'
    }
    $binarySum = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($binarySum -ne $verified.SHA256) { throw 'Run verify-release.ps1 to produce a checked executable first.' }

    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($binary))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw 'Expected a Windows executable.' }
        $reader.BaseStream.Position = 0x3C
        $reader.BaseStream.Position = $reader.ReadInt32()
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'Expected a Windows x64 executable.'
        }
    }
    finally { $reader.Dispose() }

    $previewDir = New-Item -ItemType Directory -Path (Join-Path $metadata.target_directory "preview/$PreviewVersion") -Force
    $stage = New-Item -ItemType Directory -Path (Join-Path $previewDir.FullName ([guid]::NewGuid().ToString('N')))
    $stageRoot = (Resolve-Path -LiteralPath $stage.FullName).Path
    if (!(($stageRoot).StartsWith($previewDir.FullName + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase))) {
        throw 'The staging directory is outside the preview output directory.'
    }

    try {
        Copy-Item -LiteralPath $binary, 'README.md', 'LICENSE', 'SECURITY.md' -Destination $stageRoot
        $stagedBinary = Join-Path $stageRoot $binaryName
        if ((Get-FileHash -LiteralPath $stagedBinary -Algorithm SHA256).Hash -ne $binarySum) {
            throw 'The verified executable changed while packaging. Run verify-release.ps1 again.'
        }
        Set-Content -LiteralPath (Join-Path $stageRoot 'SHA256SUMS.txt') -Value "$binarySum  $binaryName" -Encoding ASCII
        $assets = New-Item -ItemType Directory -Path (Join-Path $stageRoot 'assets')
        Copy-Item -LiteralPath 'assets/LOGO-LICENSE.md' -Destination $assets.FullName

        $notices = New-Item -ItemType Directory -Path (Join-Path $stageRoot 'third-party')
        $tree = cargo tree --locked --target $targetTriple --edges normal --prefix none --format '{p}'
        if ($LASTEXITCODE -ne 0) { throw 'The Windows runtime dependency tree is unavailable.' }
        $active = [System.Collections.Generic.HashSet[string]]::new()
        foreach ($entry in $tree) {
            if ($entry -match '^([a-z0-9_-]+) v(\S+)') {
                [void]$active.Add("$($Matches[1])-$($Matches[2])")
            }
        }

        $supplements = @{
            'clipboard-win-5.5.1' = 'clipboard-win-5.5.1'
            'profiling-1.0.18' = 'profiling-1.0.18'
        }
        foreach ($crate in @('ecolor', 'eframe', 'egui', 'egui-winit', 'egui_glow', 'emath', 'epaint', 'epaint_default_fonts')) {
            $supplements["$crate-0.31.1"] = 'egui-0.31.1'
        }

        $index = @('Third-party components in the Windows x64 preview', '')
        foreach ($dependency in ($metadata.packages | Where-Object id -NE $package.id | Sort-Object name,version)) {
            $source = Split-Path -Parent $dependency.manifest_path
            $label = "$($dependency.name)-$($dependency.version)"
            if (!$active.Contains($label)) { continue }
            $noticeFiles = @(Get-ChildItem -LiteralPath $source -Recurse -File | Where-Object {
                $_.Name -match '^(licen[cs]e|copying|notice|copyright|ofl|ufl)([-._]|$)'
            })
            if ($dependency.license_file) {
                $noticeFiles += Get-Item -LiteralPath (Join-Path $source $dependency.license_file)
            }
            if ($noticeFiles.Count -eq 0 -and !$supplements.ContainsKey($label)) {
                throw "No packaged license notice found for $label ($($dependency.license))."
            }
            $index += "$label | $($dependency.license) | third-party/$label/"
            foreach ($notice in ($noticeFiles | Sort-Object FullName -Unique)) {
                $relative = $notice.FullName.Substring($source.Length + 1)
                $destination = Join-Path $notices.FullName "$label/$relative"
                New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
                Copy-Item -LiteralPath $notice.FullName -Destination $destination
            }
            if ($supplements.ContainsKey($label)) {
                $upstream = Join-Path 'licenses/upstream' $supplements[$label]
                $upstreamNotices = @(Get-ChildItem -LiteralPath $upstream -File)
                if ($upstreamNotices.Count -eq 0) { throw "Missing upstream license supplement for $label." }
                $destination = New-Item -ItemType Directory -Path (Join-Path $notices.FullName "$label/upstream") -Force
                Copy-Item -LiteralPath $upstreamNotices.FullName -Destination $destination.FullName
            }
        }
        $index += ''
        $index += 'Rust standard-library notices are in third-party/rust/.'
        $index += 'The bundled SQLite engine is in the public domain. https://www.sqlite.org/copyright.html'
        $index | Set-Content -LiteralPath (Join-Path $stageRoot 'THIRD-PARTY-NOTICES.txt') -Encoding utf8

        $rustSysroot = rustc --print sysroot
        if ($LASTEXITCODE -ne 0) { throw 'Rust standard-library notices are unavailable.' }
        $rustDocs = Join-Path $rustSysroot 'share/doc/rust'
        $rustCopyright = Join-Path $rustDocs 'COPYRIGHT-library.html'
        $rustLicenses = Join-Path $rustDocs 'licenses'
        if (!(Test-Path -LiteralPath $rustCopyright -PathType Leaf) -or !(Test-Path -LiteralPath $rustLicenses -PathType Container)) {
            throw 'Rust standard-library notices are missing. Install the rust-docs component for the active toolchain.'
        }
        $rustNotices = New-Item -ItemType Directory -Path (Join-Path $notices.FullName 'rust')
        Copy-Item -LiteralPath $rustCopyright, $rustLicenses -Destination $rustNotices.FullName -Recurse

        $current = Get-LuxionReleaseInputs
        if ($inputs.Revision -ne $current.Revision -or $inputs.Snapshot -ne $current.Snapshot) {
            throw 'Release inputs changed during packaging. Run verify-release.ps1 again.'
        }

        $zipName = "luxion-management-$PreviewVersion-windows-x64.zip"
        $zipPath = Join-Path $previewDir.FullName $zipName
        if (Test-Path -LiteralPath $zipPath) {
            Remove-Item -LiteralPath $zipPath -Force
        }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::CreateFromDirectory(
            $stageRoot,
            $zipPath,
            [IO.Compression.CompressionLevel]::Optimal,
            $false
        )
        $zipSum = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $sumsPath = Join-Path $previewDir.FullName 'SHA256SUMS.txt'
        Set-Content -LiteralPath $sumsPath -Value "$zipSum  $zipName" -Encoding ascii
        [pscustomobject]@{ Archive = $zipPath; Checksum = $sumsPath; SHA256 = $zipSum }
    }
    finally {
        Remove-Item -LiteralPath $stageRoot -Recurse -Force
    }
}
finally {
    Pop-Location
}
