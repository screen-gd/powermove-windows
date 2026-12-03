# Powermove notice: installs the pinned Zig for the Windows libfx build.
$ErrorActionPreference = 'Stop'

$pinPath = Join-Path $PSScriptRoot 'toolchain.toml'
$section = ''
$pin = @{}
foreach ($line in Get-Content -LiteralPath $pinPath) {
    if ($line -match '^\s*\[([^\]]+)\]\s*$') {
        $section = $Matches[1]
    } elseif ($line -match '^\s*(\w+)\s*=\s*"([^"]+)"\s*$') {
        $pin["$section.$($Matches[1])"] = $Matches[2]
    }
}
$target = 'x86_64-windows'
$version = $pin['zig.version']
$url = $pin["zig.$target.tarball"]
$sha = $pin["zig.$target.sha256"]
if (-not $version -or $url -notlike 'https://*' -or $sha -notmatch '^[0-9a-f]{64}$') {
    throw "Incomplete Zig pin in $pinPath"
}

$zigHome = $env:PM_ZIG_HOME
if (-not $zigHome) {
    $zigHome = Join-Path $env:LOCALAPPDATA 'powermove\zig'
}
$zigHome = (New-Item -ItemType Directory -Path $zigHome -Force).FullName
$installName = "zig-$target-$version"
$dest = Join-Path $zigHome $installName
$zig = Join-Path $dest 'zig.exe'
if ((Test-Path -LiteralPath $zig) -and (& $zig version) -eq $version -and $LASTEXITCODE -eq 0) {
    Write-Output "Zig $version is already installed at $dest"
    return
}

$work = (New-Item -ItemType Directory -Path (Join-Path $zigHome ".install.$([guid]::NewGuid())")).FullName
$previous = Join-Path $work 'previous'
$installed = $false
try {
    $archive = Join-Path $work 'zig.zip'
    Write-Output "Downloading $url"
    curl.exe --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 --silent --show-error --output $archive $url
    if ($LASTEXITCODE -ne 0) { throw "Could not download Zig $version" }
    $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
    if ($actual -ne $sha) { throw "SHA-256 mismatch: expected $sha, got $actual" }

    $unpacked = Join-Path $work 'unpacked'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($archive, $unpacked)
    $source = Join-Path $unpacked $installName
    $downloadedZig = Join-Path $source 'zig.exe'
    if (-not (Test-Path -LiteralPath $downloadedZig) -or (& $downloadedZig version) -ne $version -or $LASTEXITCODE -ne 0) {
        throw "Archive did not contain Zig $version"
    }
    if (Test-Path -LiteralPath $dest) {
        [IO.Directory]::Move($dest, $previous)
    }
    try {
        [IO.Directory]::Move($source, $dest)
    } catch {
        if ((Test-Path -LiteralPath $previous) -and -not (Test-Path -LiteralPath $dest)) {
            [IO.Directory]::Move($previous, $dest)
        }
        throw
    }
    $installed = $true
    Write-Output "Installed Zig $version at $dest"
} finally {
    if (($installed -or -not (Test-Path -LiteralPath $previous)) -and
        (Resolve-Path -LiteralPath $work).ProviderPath -eq $work -and
        (Split-Path -Parent $work) -eq $zigHome) {
        Remove-Item -LiteralPath $work -Recurse -Force
    }
}
