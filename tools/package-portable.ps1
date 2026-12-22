param(
    [string]$BinaryPath = "target/x86_64-pc-windows-msvc/release/Replayo.exe",
    [string]$OutDir = "dist",
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoLine = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $cargoLine) {
        throw "Could not read workspace version from Cargo.toml"
    }
    $Version = $cargoLine.Matches[0].Groups[1].Value
}

if (-not (Test-Path $BinaryPath)) {
    throw "Built binary not found at $BinaryPath"
}

$stageDir = Join-Path $OutDir "portable-stage"
if (Test-Path $stageDir) {
    Remove-Item -Recurse -Force $stageDir
}
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Copy-Item $BinaryPath (Join-Path $stageDir "Replayo.exe")
Copy-Item "vendor/filmcraft/LICENSE-MIT" (Join-Path $stageDir "LICENSE-MIT")
Copy-Item "vendor/filmcraft/LICENSE-APACHE" (Join-Path $stageDir "LICENSE-APACHE")
Copy-Item "vendor/filmcraft/ATTRIBUTION.md" (Join-Path $stageDir "ATTRIBUTION.md")
Copy-Item "vendor/filmcraft/NOTICE" (Join-Path $stageDir "NOTICE")

$manifestFiles = @()
Get-ChildItem -Path $stageDir -File | Sort-Object Name | ForEach-Object {
    $hash = (Get-FileHash -Path $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifestFiles += [ordered]@{
        path   = $_.Name
        size   = $_.Length
        sha256 = $hash
    }
}

$manifest = [ordered]@{
    version = $Version
    exe     = "Replayo.exe"
    files   = $manifestFiles
}

$manifestJson = $manifest | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText((Join-Path $stageDir "launcher-manifest.json"), $manifestJson, (New-Object System.Text.UTF8Encoding($false)))

$zipName = "Replayo-windows-x64.zip"
$zipPath = Join-Path $OutDir $zipName
if (Test-Path $zipPath) {
    Remove-Item -Force $zipPath
}

Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
$zipSha = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText("$zipPath.sha256", "$zipSha  $zipName`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host "Packaged portable zip: $zipPath (sha256=$zipSha)"
