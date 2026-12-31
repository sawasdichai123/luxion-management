param(
    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+-preview\.[0-9]+$')]
    [string]$PreviewVersion
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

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
    $binarySum = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    $expectedSum = (Get-Content -Raw -LiteralPath (Join-Path $verifiedDirectory 'SHA256SUMS.txt')).Trim().Split(' ')[0]
    if ($binarySum -ne $expectedSum) { throw 'Run verify-release.ps1 to produce a checked executable first.' }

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
        Copy-Item -LiteralPath $binary, (Join-Path $verifiedDirectory 'SHA256SUMS.txt'), 'README.md', 'LICENSE', 'SECURITY.md' -Destination $stageRoot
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
        $rustNotices = New-Item -ItemType Directory -Path (Join-Path $notices.FullName 'rust')
        Copy-Item -LiteralPath (Join-Path $rustDocs 'COPYRIGHT-library.html'), (Join-Path $rustDocs 'licenses') -Destination $rustNotices.FullName -Recurse

        $zipName = "luxion-management-$PreviewVersion-windows-x64.zip"
        $zipPath = Join-Path $previewDir.FullName $zipName
        Compress-Archive -Path (Join-Path $stageRoot '*') -DestinationPath $zipPath -CompressionLevel Optimal -Force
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
