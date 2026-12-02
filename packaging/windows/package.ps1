param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [ValidateSet("x64", "arm64")]
    [string]$Arch,

    [Parameter(Mandatory = $true)]
    [string]$ExePath,

    [string]$OutDir = "dist",

    [switch]$SkipInstaller
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$resolvedExe = (Resolve-Path $ExePath).Path

# 0. Verify Windows runtime/import compatibility before packaging
& (Join-Path $PSScriptRoot "verify-compat.ps1") -ExePath $resolvedExe
if ($LASTEXITCODE -ne 0) {
    throw "Windows PE compatibility check failed for $resolvedExe"
}
$resolvedOut = if ([System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir
} else {
    Join-Path $repoRoot $OutDir
}

New-Item -ItemType Directory -Force -Path $resolvedOut | Out-Null

# 1. Portable ZIP package (rtm.exe + README.md + LICENSE)
$stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rtm-portable-$Arch-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
try {
    Copy-Item $resolvedExe (Join-Path $stageDir "rtm.exe")
    Copy-Item (Join-Path $repoRoot "README.md") (Join-Path $stageDir "README.md")
    Copy-Item (Join-Path $repoRoot "LICENSE") (Join-Path $stageDir "LICENSE")

    $zipPath = Join-Path $resolvedOut "rtm-$Version-windows-$Arch-portable.zip"
    if (Test-Path $zipPath) {
        Remove-Item -Force $zipPath
    }
    Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
    Write-Host "Created portable package: $zipPath"
} finally {
    Remove-Item -Recurse -Force $stageDir -ErrorAction SilentlyContinue
}

# 2. Inno Setup installer (.exe)
if (-not $SkipInstaller) {
    $iscc = Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
    if (-not $iscc) {
        $candidates = @(
            "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
            "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
        )
        $iscc = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    }
    if (-not $iscc) {
        throw "ISCC.exe (Inno Setup 6) not found. Install Inno Setup or pass -SkipInstaller."
    }

    $issPath = Join-Path $PSScriptRoot "rtm.iss"
    & $iscc `
        "/DMyVersion=$Version" `
        "/DMyArch=$Arch" `
        "/DMyExePath=$resolvedExe" `
        "/DMyOutDir=$resolvedOut" `
        $issPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }
}
