# Fetches Microsoft's DirectX Shader Compiler (dxcompiler.dll, dxil.dll) for
# Windows x64 from a pinned, checksummed release. wgpu's Direct3D 12 backend
# loads it from the executable's folder or PATH (its `Auto` compiler) instead
# of FXC, which is old and rejects some of the shaders naga writes.
#
#   powershell -File engine/third_party/dxc/fetch-windows.ps1
#
# Output: %PM_ENGINE_CACHE%\dxc\ (dxcompiler.dll, dxil.dll, LICENSE-*.txt);
# engine/env.ps1 puts it on PATH. Release builds ship both DLLs beside the app.
$ErrorActionPreference = 'Stop'
$version = 'v1.9.2609'
$url = "https://github.com/microsoft/DirectXShaderCompiler/releases/download/$version/dxc_2026_09_29.zip"
$sha256 = 'ad31b1fc8443175d204f77a611fdb3ef2ec42759bdc2f1167368de24a4a7e7f1'
$cache = if ($env:PM_ENGINE_CACHE) { $env:PM_ENGINE_CACHE } else { "$env:LOCALAPPDATA\powermove-engine" }
$out = Join-Path $cache 'dxc'
if (Test-Path (Join-Path $out "$version.stamp")) { Write-Host "up to date: $out"; exit 0 }
$zip = Join-Path $env:TEMP "dxc-$version.zip"
Invoke-WebRequest $url -OutFile $zip
$actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $sha256) { Remove-Item $zip; throw "checksum mismatch for DXC: expected $sha256, got $actual" }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    New-Item -ItemType Directory -Force $out | Out-Null
    foreach ($entry in $archive.Entries) {
        if ($entry.FullName -in 'bin\x64\dxcompiler.dll', 'bin\x64\dxil.dll', 'LICENSE-LLVM.txt', 'LICENSE-MS.txt') {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $out $entry.Name), $true)
        }
    }
} finally { $archive.Dispose() }
Remove-Item $zip
New-Item -ItemType File -Force (Join-Path $out "$version.stamp") | Out-Null
Write-Host "done: $out"
