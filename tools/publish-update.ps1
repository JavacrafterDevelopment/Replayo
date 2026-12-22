param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Tag,
    [Parameter(Mandatory = $true)][string]$Repo,
    [Parameter(Mandatory = $true)][string]$ZipPath,
    [string]$MsiPath = "",
    [ValidateSet("stable", "beta")][string]$Channel = "stable",
    [string]$Notes = "",
    [string]$OutPath = "dist/update.json",
    [string]$ExistingUpdateJson = ""
)

$ErrorActionPreference = "Stop"

$zipSha = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$zipName = Split-Path -Leaf $ZipPath
$zipUrl = "https://github.com/$Repo/releases/download/$Tag/$zipName"

$entry = [ordered]@{
    version      = $Version
    tag          = $Tag
    notes        = $Notes
    published_at = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    asset_name   = $zipName
    asset_url    = $zipUrl
    sha256       = $zipSha
}

if (-not [string]::IsNullOrWhiteSpace($MsiPath) -and (Test-Path $MsiPath)) {
    $msiSha = (Get-FileHash -Path $MsiPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $msiName = Split-Path -Leaf $MsiPath
    $entry["msi_name"] = $msiName
    $entry["msi_url"] = "https://github.com/$Repo/releases/download/$Tag/$msiName"
    $entry["msi_sha256"] = $msiSha
}

$manifest = @{
    schema   = 1
    channels = @{}
}

if (-not [string]::IsNullOrWhiteSpace($ExistingUpdateJson) -and (Test-Path $ExistingUpdateJson)) {
    try {
        $existing = Get-Content -Raw -Path $ExistingUpdateJson | ConvertFrom-Json -AsHashtable
        if ($existing -and $existing.ContainsKey("channels") -and $existing["channels"]) {
            $manifest["channels"] = $existing["channels"]
        }
    } catch {
        Write-Warning "Could not parse existing update.json; starting fresh."
    }
}

$manifest["channels"][$Channel] = $entry
if ($Channel -eq "stable") {
    $manifest["channels"]["beta"] = $entry
}

$jsonOut = $manifest | ConvertTo-Json -Depth 6
[System.IO.File]::WriteAllText($OutPath, $jsonOut, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Wrote update manifest to $OutPath for channel=$Channel version=$Version"
