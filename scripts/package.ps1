param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repo
try {
    if (-not $SkipBuild) {
        & .\build.cmd build --release --locked
        if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
    }
    $dist = Join-Path $repo 'dist'
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    $metadataText = & cargo metadata --format-version 1 --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed' }
    $metadata = $metadataText | ConvertFrom-Json -AsHashtable
    $notices = [System.Text.StringBuilder]::new()
    [void]$notices.AppendLine('Dependency license notices for pbcleaner 0.1.0. Includes resolved build/test and other-target dependencies for completeness.')
    foreach ($package in ($metadata.packages | Sort-Object name,version)) {
        if ($package.name -eq 'pbcleaner') { continue }
        [void]$notices.AppendLine("`n========================================================================`n$($package.name) $($package.version)`nLicense: $($package.license)`nRepository: $($package.repository)")
        $directory = Split-Path -Parent $package.manifest_path
        $licenseFiles = @(Get-ChildItem -LiteralPath $directory -File | Where-Object { $_.Name -match '^(LICENSE|COPYING|NOTICE|UNLICENSE|COPYRIGHT)' })
        if ($package.license_file) {
            $explicitLicense = Join-Path $directory $package.license_file
            if (Test-Path -LiteralPath $explicitLicense -PathType Leaf) { $licenseFiles += Get-Item -LiteralPath $explicitLicense }
        }
        foreach ($licenseFile in ($licenseFiles | Sort-Object FullName -Unique)) {
            [void]$notices.AppendLine("`n--- $($licenseFile.Name) ---")
            [void]$notices.AppendLine([System.IO.File]::ReadAllText($licenseFile.FullName))
        }
    }
    [System.IO.File]::WriteAllText((Join-Path $dist 'DEPENDENCY_LICENSES.txt'), $notices.ToString())
    Copy-Item -LiteralPath 'target/release/pbcleaner.exe' -Destination (Join-Path $dist 'pbcleaner-0.1.0.exe') -Force
    Copy-Item -LiteralPath 'THIRD_PARTY_NOTICES.md' -Destination $dist -Force
    Copy-Item -LiteralPath 'licenses/UPSTREAM_DEPENDENCY_LICENSES.txt' -Destination $dist -Force
    Copy-Item -LiteralPath 'docs/STAGE3.md' -Destination (Join-Path $dist 'RELEASE-NOTES.md') -Force
    Copy-Item -LiteralPath 'docs/VALIDATION-STAGE3.md' -Destination (Join-Path $dist 'VALIDATION.md') -Force
    [System.IO.File]::WriteAllText((Join-Path $dist 'README.txt'), "pbcleaner 0.1.0, Windows x64, read-only.`r`nОткройте pbcleaner-0.1.0.exe, выберите диски и нажмите Сканировать.`r`nУдаления нет. История и настройки: %LOCALAPPDATA%\pbcleaner.`r`nПолная глубина; пропуски видны в Области проверки. Бюджеты и сравнение: Рост и бюджеты.`r`nGit необязателен: без установленного Git его состояние будет неизвестным.`r`n")
    $digest = (Get-FileHash -LiteralPath (Join-Path $dist 'pbcleaner-0.1.0.exe') -Algorithm SHA256).Hash.ToLowerInvariant()
    [System.IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), "$digest  pbcleaner-0.1.0.exe`n")
    $names = @('pbcleaner-0.1.0.exe', 'README.txt', 'RELEASE-NOTES.md', 'VALIDATION.md', 'SHA256SUMS.txt', 'THIRD_PARTY_NOTICES.md', 'DEPENDENCY_LICENSES.txt', 'UPSTREAM_DEPENDENCY_LICENSES.txt')
    $paths = $names | ForEach-Object { Join-Path $dist $_ }
    Compress-Archive -LiteralPath $paths -DestinationPath (Join-Path $dist 'pbcleaner-0.1.0-windows-x64.zip') -Force
    Write-Output "EXE SHA256: $digest"
    Get-Item -LiteralPath (Join-Path $dist 'pbcleaner-0.1.0.exe'),(Join-Path $dist 'pbcleaner-0.1.0-windows-x64.zip') | Select-Object Name,Length
} finally { Pop-Location }
