<#
.SYNOPSIS
Fetches the pinned Windows transcribe.cpp runtime into a new or empty folder.

.DESCRIPTION
  powershell -File apps/native/scripts/fetch-transcribe-windows.ps1 <new-folder>

The folder becomes PM_TRANSCRIBE_RUNTIME for package-windows.ps1: contract.json,
transcribe.dll and its sibling ggml/Vulkan DLLs. The npm archive is checked
against its pinned SHA-512 before it is unpacked. Nothing downloaded here is
installed, run or committed.
#>
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$OutDir
)
$ErrorActionPreference = 'Stop'

function Fail([string]$message) { Write-Error "fetch-transcribe-windows: $message"; exit 1 }

$spec = '@transcribe-cpp/win32-x64-cpu-vulkan@0.6.0'
$integrity = 'sha512-G9em/adZI7z/vvYcU1253b3qe2QaXvbKC9qqJCrAtXMFAEtAY/PFRdA64jIkiMETWamQ69FDDjhf9bfb9fQ51g=='

if (Test-Path $OutDir) {
    if (-not (Test-Path $OutDir -PathType Container)) { Fail "$OutDir is not a folder" }
    if ((Get-ChildItem -Force $OutDir | Measure-Object).Count -ne 0) { Fail "$OutDir is not empty; choose a new or empty folder" }
} else {
    New-Item -ItemType Directory -Force $OutDir | Out-Null
}
$out = (Resolve-Path $OutDir).Path
$temp = Join-Path ([IO.Path]::GetTempPath()) "pm-transcribe-fetch-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory $temp | Out-Null

try {
    Push-Location $temp
    try {
        $packed = & npm pack --silent --ignore-scripts $spec | Select-Object -Last 1
        if ($LASTEXITCODE -ne 0) { Fail "npm pack $spec failed" }
        $tgz = Join-Path $temp $packed.Trim()
        if (-not (Test-Path $tgz -PathType Leaf)) { Fail "npm pack did not write $($packed.Trim())" }

        $sha = [System.Security.Cryptography.SHA512]::Create()
        $stream = [System.IO.File]::OpenRead($tgz)
        try {
            $actual = 'sha512-' + [Convert]::ToBase64String($sha.ComputeHash($stream))
        } finally {
            $stream.Dispose()
            $sha.Dispose()
        }
        if ($actual -cne $integrity) { Fail "$spec does not match its pinned digest" }

        & tar -xzf $tgz -C $temp
        if ($LASTEXITCODE -ne 0) { Fail 'the transcribe runtime archive did not unpack' }
        $package = Join-Path $temp 'package'
        $contractPath = Join-Path $package 'contract.json'
        if (-not (Test-Path $contractPath -PathType Leaf)) { Fail 'the transcribe runtime has no contract.json' }
        $contract = Get-Content -Raw $contractPath | ConvertFrom-Json
        if ($contract.version -ne '0.6.0' -or $contract.header_hash -cne 'bbf5386cbd965136') { Fail 'Expected transcribe.cpp 0.6.0 (bbf5386cbd965136); run apps/native/scripts/fetch-transcribe-windows.ps1' }
        if (-not (Test-Path (Join-Path $package 'transcribe.dll') -PathType Leaf)) {
            Fail 'the transcribe runtime has no transcribe.dll'
        }

        Copy-Item $contractPath $out
        Get-ChildItem (Join-Path $package '*.dll') | Copy-Item -Destination $out
    } finally {
        Pop-Location
    }
} finally {
    Remove-Item -Recurse -Force $temp -ErrorAction SilentlyContinue
}

Write-Output "PM_TRANSCRIBE_RUNTIME=$out"
