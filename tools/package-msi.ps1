param(
    [string]$StageDir = "dist/portable-stage",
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

$msiVersion = $Version.Split('-')[0].Split('+')[0]
if (-not (Test-Path (Join-Path $StageDir "Replayo.exe"))) {
    throw "Staging binary not found at $StageDir/Replayo.exe (run package-portable.ps1 first)"
}

if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    Write-Host "Installing WiX Toolset v5..."
    dotnet tool install --global wix --version 5.0.2
    $env:PATH = "$env:USERPROFILE\.dotnet\tools;$env:PATH"
}

$repoRoot = (Resolve-Path ".").Path
$absStage = (Resolve-Path $StageDir).Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$msiName = "Replayo-$Version-x64.msi"
$msiPath = Join-Path $OutDir $msiName

wix build `
    -arch x64 `
    -d "ProductVersion=$msiVersion" `
    -d "RepoRoot=$repoRoot" `
    -d "StageDir=$absStage" `
    -o $msiPath `
    installer/Replayo.wxs

$msiSha = (Get-FileHash -Path $msiPath -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText("$msiPath.sha256", "$msiSha  $msiName`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host "Packaged MSI installer: $msiPath (sha256=$msiSha)"
