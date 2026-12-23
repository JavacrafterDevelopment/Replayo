param(
    [string]$StageDir = "dist/portable-stage",
    [string]$UninstallerPath = "target/x86_64-pc-windows-msvc/release/Replayo-Uninstaller.exe",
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
$replayoExe = Join-Path $StageDir "Replayo.exe"
if (-not (Test-Path $replayoExe)) {
    throw "Staging binary not found at $replayoExe (run package-portable.ps1 first)"
}
if (-not (Test-Path $UninstallerPath)) {
    throw "Uninstaller binary not found at $UninstallerPath (build replayo-uninstaller first)"
}

if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    Write-Host "Installing WiX Toolset v5..."
    dotnet tool install --global wix --version 5.0.2
    $env:PATH = "$env:USERPROFILE\.dotnet\tools;$env:PATH"
}

$repoRoot = (Resolve-Path ".").Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Stage MSI-only files in a dedicated folder so portable-stage stays clean and portable.
$msiStage = Join-Path $OutDir "msi-stage"
if (Test-Path $msiStage) {
    Remove-Item -Recurse -Force $msiStage
}
New-Item -ItemType Directory -Force -Path $msiStage | Out-Null

Copy-Item $replayoExe (Join-Path $msiStage "Replayo.exe")
Copy-Item $UninstallerPath (Join-Path $msiStage "Replayo-Uninstaller.exe")
[System.IO.File]::WriteAllText(
    (Join-Path $msiStage "msi-install.marker"),
    "version=$Version`nmode=msi`n",
    (New-Object System.Text.UTF8Encoding($false))
)

$absMsiStage = (Resolve-Path $msiStage).Path
$msiName = "Replayo-$Version-x64.msi"
$msiPath = Join-Path $OutDir $msiName

wix build `
    -arch x64 `
    -d "ProductVersion=$msiVersion" `
    -d "RepoRoot=$repoRoot" `
    -d "StageDir=$absMsiStage" `
    -o $msiPath `
    installer/Replayo.wxs

$msiSha = (Get-FileHash -Path $msiPath -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText("$msiPath.sha256", "$msiSha  $msiName`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host "Packaged MSI installer: $msiPath (sha256=$msiSha)"
