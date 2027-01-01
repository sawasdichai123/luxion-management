function Get-LuxionReleaseInputs {
    $revision = git rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0) { throw 'The current Git revision is unavailable.' }
    $listed = @(git ls-files -z --cached --others --exclude-standard)
    if ($LASTEXITCODE -ne 0) { throw 'The release input files could not be listed.' }
    $paths = ($listed -join "`n").Split([char]0, [StringSplitOptions]::RemoveEmptyEntries)
    $entries = foreach ($path in ($paths | Sort-Object -CaseSensitive -Unique)) {
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            $sha = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
            "$sha $path"
        } else {
            "missing $path"
        }
    }
    $digest = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($entries -join "`n")
        $snapshot = [BitConverter]::ToString($digest.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant()
        [pscustomobject]@{ Revision = $revision; Snapshot = $snapshot }
    }
    finally {
        $digest.Dispose()
    }
}
