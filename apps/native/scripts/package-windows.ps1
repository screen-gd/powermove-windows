<#
.SYNOPSIS
Builds Powermove for Windows and packages it: a staged app folder and an Inno
Setup installer. The Windows counterpart of packaging/release.sh build + app.

.DESCRIPTION
  powershell -File apps/native/scripts/package-windows.ps1 [-Version x.y.z] [-Profile dist|release]
             [-Features <cargo features>] [-SkipBuild] [-NoInstaller]

Steps:
  1. cargo builds powermove-native and the helpers the app
     starts by path: pm-store-helper (Store extensions, V8) and
     pm-glsl-compiler (effects), into $CARGO_TARGET_DIR\<profile>.
  2. Stages dist\windows\Powermove\: Powermove.exe and the helpers; FFmpeg's
     ffmpeg/ffprobe, DLLs and MSYS2 runtime DLLs (engine/third_party/ffmpeg/
     build-windows.sh); DXC's dxcompiler.dll and dxil.dll (engine/third_party/
     dxc/fetch-windows.ps1); the notification sound; transcribe\ from
     PM_TRANSCRIBE_RUNTIME or the engine cache; licenses\ and NOTICE.txt.
  3. Embeds packaging/windows/powermove.rc (icons, version, manifest) into
     Powermove.exe, until the app's build.rs does it at link time.
  4. Checks every staged exe and DLL loads only staged DLLs or Windows' own.
  5. Signs (only with PM_WINDOWS_SIGN set) and compiles packaging/windows/
     powermove.iss into dist\windows\Powermove-<version>-windows-x64-setup.exe.

Inputs (environment): CARGO_TARGET_DIR (default apps/native/target),
PM_FFMPEG_DIR and PM_ENGINE_CACHE (engine/env.ps1 defaults), PM_RELEASE_VERSION
(default: the workspace version), PM_TRANSCRIBE_RUNTIME (optional; default:
PM_ENGINE_CACHE\transcribe when present), PM_ISCC (ISCC.exe, else found from
the Inno Setup install).

Signing hook: set PM_WINDOWS_SIGN to a command line with $f where the file
path goes, for example
  signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a $f
Every staged .exe and .dll is signed with it, then the installer and its
uninstaller through Inno Setup's SignTool. Unset, nothing is signed.

Nothing here tags, uploads or publishes.
#>
param(
    [string]$Version = $env:PM_RELEASE_VERSION,
    [ValidateSet('dist', 'release')][string]$Profile = 'dist',
    [string]$Features = 'telemetry,pm-agents/require-core',
    [switch]$SkipBuild,
    [switch]$NoInstaller
)
$ErrorActionPreference = 'Stop'
$native = Split-Path $PSScriptRoot -Parent
$root = Split-Path (Split-Path $native -Parent) -Parent
$windows = Join-Path $native 'packaging\windows'
. (Join-Path $root 'engine\env.ps1')

function Fail([string]$message) { Write-Error "package-windows: $message"; exit 1 }
function Step([string]$message) { Write-Host "==> $message" }

if (-not $Version) {
    $Version = (Select-String -Path (Join-Path $native 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
}
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { Fail "version must be x.y.z, not '$Version'" }
$major, $minor, $patch = $Matches[1], $Matches[2], $Matches[3]

$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $native 'target' }
$out = Join-Path $target $Profile

# --- 1. Build ---
if (-not $SkipBuild) {
    # rusty_v8's build script expects <target>\<profile>\gn_root to point at
    # its own source; a junction stands in for the symlink it cannot make.
    $gnRoot = Join-Path $out 'gn_root'
    if (-not (Test-Path $gnRoot)) {
        $v8 = Get-ChildItem "$env:USERPROFILE\.cargo\registry\src\*\v8-152.2.0" -Directory | Select-Object -First 1
        if (-not $v8) { Fail 'the v8-152.2.0 crate source is missing; run cargo fetch in apps/native first' }
        New-Item -ItemType Directory -Force $out | Out-Null
        New-Item -ItemType Junction -Path $gnRoot -Target $v8.FullName | Out-Null
    }
    if (-not $env:PM_BUILD_COMMIT) { $env:PM_BUILD_COMMIT = (git -C $root rev-parse --short=10 HEAD) }
    # Match release.sh: shipped Windows builds carry telemetry and fail rather
    # than ship a stub Aero core. Callers can override either with -Features.
    $app = @('-p', 'pm-native-app', '--bin', 'powermove-native')
    if ($Features) { $app += '--features', $Features }
    $builds = @(
        $app,
        @('-p', 'pm-runtime-v8', '--bin', 'pm-store-helper'),
        @('-p', 'pm-glsl', '--bin', 'pm-glsl-compiler')
    )
    Push-Location $native
    try {
        foreach ($build in $builds) {
            Step "cargo build --profile $Profile $($build -join ' ')"
            & cargo +1.96.1 build --locked --profile $Profile @build
            if ($LASTEXITCODE) { Fail "cargo build $($build -join ' ') failed" }
        }
    } finally { Pop-Location }
}

# --- 2. Stage ---
$distDir = Join-Path $root 'dist\windows'
$stage = Join-Path $distDir 'Powermove'
Step "stage $stage"
# The stage is this script's own output; rebuild it from scratch each run.
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage, "$stage\licenses" | Out-Null

function Need([string]$path, [string]$hint) {
    if (-not (Test-Path $path -PathType Leaf)) { Fail "$path is missing ($hint)" }
    $path
}
# The shipped executable is Powermove.exe, as the macOS bundle's is Powermove.
Copy-Item (Need "$out\powermove-native.exe" 'build the app') "$stage\Powermove.exe"
foreach ($helper in 'pm-store-helper', 'pm-glsl-compiler') {
    Copy-Item (Need "$out\$helper.exe" "build $helper") $stage
}

$ffmpeg = if ($env:PM_FFMPEG_DIR) { $env:PM_FFMPEG_DIR } else { "$env:LOCALAPPDATA\powermove-engine\ffmpeg\out" }
$ffmpegHint = 'run engine/third_party/ffmpeg/build-windows.ps1'
# ffmpeg/ffprobe (proxies, software export) and every DLL build-windows.sh
# assembled: FFmpeg's own and the MSYS2 runtime DLLs they need.
foreach ($tool in 'ffmpeg.exe', 'ffprobe.exe') { Copy-Item (Need "$ffmpeg\bin\$tool" $ffmpegHint) $stage }
$ffmpegDlls = Get-ChildItem "$ffmpeg\bin\*.dll"
if (-not ($ffmpegDlls | Where-Object Name -like 'avcodec-*.dll')) { Fail "no FFmpeg DLLs in $ffmpeg\bin ($ffmpegHint)" }
$ffmpegDlls | Copy-Item -Destination $stage

$cache = if ($env:PM_ENGINE_CACHE) { $env:PM_ENGINE_CACHE } else { "$env:LOCALAPPDATA\powermove-engine" }
$dxc = Join-Path $cache 'dxc'
foreach ($dll in 'dxcompiler.dll', 'dxil.dll') {
    Copy-Item (Need "$dxc\$dll" 'run engine/third_party/dxc/fetch-windows.ps1') $stage
}

# Resources the app reads by name (package.py RESOURCES); on Windows they sit
# beside the executable. Credits.rtf is the macOS About panel's; its notices
# are in NOTICE.txt here.
Copy-Item "$native\bundle\little-victory-deep.wav" $stage
Copy-Item "$windows\powermove.ico", "$windows\document.ico" $stage
$transcribe = if ($env:PM_TRANSCRIBE_RUNTIME) { $env:PM_TRANSCRIBE_RUNTIME } else { Join-Path $cache 'transcribe' }
if (Test-Path "$transcribe\contract.json") {
    $contract = Get-Content -Raw "$transcribe\contract.json" | ConvertFrom-Json
    if ($contract.version -ne '0.6.0' -or $contract.header_hash -cne 'bbf5386cbd965136') { Fail 'Expected transcribe.cpp 0.6.0 (bbf5386cbd965136); run apps/native/scripts/fetch-transcribe-windows.ps1' }
    New-Item -ItemType Directory "$stage\transcribe" | Out-Null
    Copy-Item "$transcribe\contract.json" "$stage\transcribe"
    $transcribeDlls = Get-ChildItem "$transcribe\*.dll"
    if (-not ($transcribeDlls | Where-Object { $_.Name -ieq 'transcribe.dll' })) {
        Fail "$transcribe has contract.json but no transcribe.dll; run apps/native/scripts/fetch-transcribe-windows.ps1"
    }
    $transcribeDlls | Copy-Item -Destination "$stage\transcribe"
} else {
    Write-Warning "no transcribe runtime at $transcribe; Generate Captions will say its runtime is missing."
}

# Licenses: the app's AGPL, FFmpeg and the libraries built into it (with the
# MSYS2 runtime's), DXC, and the icon and wave assets the app draws.
Copy-Item "$root\LICENSE" "$stage\licenses\Powermove-AGPL-3.0.txt"
Copy-Item -Recurse (Need "$ffmpeg\share\licenses\ffmpeg\COPYING.LGPLv2.1" $ffmpegHint | Split-Path | Split-Path) "$stage\licenses\ffmpeg"
New-Item -ItemType Directory "$stage\licenses\dxc" | Out-Null
Copy-Item (Need "$dxc\LICENSE-MS.txt" 'DXC license'), (Need "$dxc\LICENSE-LLVM.txt" 'DXC license') "$stage\licenses\dxc"
Copy-Item "$native\crates\shell\icons\pierre\LICENSE" "$stage\licenses\Pierre Icons License.txt"
Copy-Item "$native\bundle\Distortion Waves License.txt" "$stage\licenses"

# NOTICE.txt: the LGPL notice with the exact FFmpeg source (sources.lock), as
# engine/third_party/ffmpeg/package.sh writes it for the macOS app.
$lock = Get-Content "$root\engine\third_party\ffmpeg\sources.lock"
$shipped = @()
foreach ($line in $lock) {
    if ($line -match '^# Build tool only') { break }
    if ($line -match '^\s*#' -or -not $line.Trim()) { continue }
    $f = $line -split '\s+'
    $shipped += [pscustomobject]@{ Name = $f[0]; Version = $f[1]; Sha = $f[2]; License = $f[4]; Url = $f[6] }
}
$ff = $shipped | Where-Object Name -eq 'ffmpeg'
$msys = @()
foreach ($dll in $ffmpegDlls.Name) {
    $package = @{ 'libwinpthread-1.dll' = 'winpthreads'; 'libstdc++-6.dll' = 'gcc-libs'; 'libgcc_s_seh-1.dll' = 'gcc-libs';
        'libbz2-1.dll' = 'bzip2'; 'libiconv-2.dll' = 'libiconv'; 'libcharset-1.dll' = 'libiconv' }[$dll]
    if ($package) { $msys += "  $dll  (MSYS2 mingw-w64-ucrt-x86_64-$package, https://packages.msys2.org/base/mingw-w64-$package; license in licenses\ffmpeg\$package)" }
}
$notice = @(
    "Powermove $Version for Windows",
    'Copyright the Powermove authors. Licensed under the GNU Affero General Public License,',
    'version 3 or later (licenses\Powermove-AGPL-3.0.txt). Source code:',
    'https://github.com/iterative-computer/powermove',
    '',
    "FFmpeg: Powermove uses FFmpeg $($ff.Version) (https://ffmpeg.org) under the GNU Lesser General",
    'Public License, version 2.1 or later (licenses\ffmpeg\ffmpeg). The FFmpeg DLLs beside',
    'Powermove.exe (av*.dll, sw*.dll) are dynamically linked and can be replaced.',
    "FFmpeg source: $($ff.Url)",
    "SHA-256: $($ff.Sha)",
    'Build script and configuration:',
    'https://github.com/iterative-computer/powermove/tree/main/engine/third_party/ffmpeg',
    '(build-windows.sh; sources.lock pins every source below).',
    '',
    'Components built into the FFmpeg DLLs (license texts and patent grants in licenses\ffmpeg\):',
    ''
)
foreach ($s in $shipped) {
    $notice += "  $($s.Name) $($s.Version)  $($s.License)", "    $($s.Url)", "    SHA-256 $($s.Sha)"
}
$notice += '', 'MSYS2 runtime DLLs the FFmpeg DLLs load:', ''
$notice += $msys
$notice += @(
    '',
    'DirectX Shader Compiler (dxcompiler.dll, dxil.dll), Microsoft, from',
    'https://github.com/microsoft/DirectXShaderCompiler (licenses\dxc).',
    '',
    'msvcp140.dll and vcruntime140*.dll are the Microsoft Visual C++ runtime, redistributed',
    'with the app under the Visual Studio redistribution terms.',
    '',
    "Icons from Pierre's icon set (https://github.com/pierrecomputer/icons), Apache License 2.0",
    "(licenses\Pierre Icons License.txt). Some icons are drawn for Powermove in the same style.",
    'Distortion waves by Jakub Antalik (distortion-waves 0.1.0, libraries.dev/waves), MIT License',
    '(licenses\Distortion Waves License.txt).',
    '',
    'pm-store-helper.exe embeds V8 (https://v8.dev, BSD-3-Clause) through rusty_v8 (MIT).'
)
Set-Content -Encoding UTF8 "$stage\NOTICE.txt" $notice

# --- 3. Icons, version and manifest ---
$kit = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\rc.exe" | Sort-Object FullName | Select-Object -Last 1
if (-not $kit) { Fail 'rc.exe (Windows SDK) is missing' }
Step "embed powermove.rc ($Version)"
$res = Join-Path $env:TEMP "powermove-$PID.res"
& $kit.FullName /nologo /d "PM_VERSION_MAJOR=$major" /d "PM_VERSION_MINOR=$minor" /d "PM_VERSION_PATCH=$patch" `
    /fo $res "$windows\powermove.rc"
if ($LASTEXITCODE) { Fail 'rc.exe failed' }
Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
// Copies every resource of a compiled .res file into an executable. An
// existing resource with the same type, name and language is replaced.
public static class PmResources {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr BeginUpdateResource(string file, bool deleteExisting);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool UpdateResource(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, uint size);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool EndUpdateResource(IntPtr update, bool discard);
    static IntPtr Id(byte[] b, ref int at) {
        if (BitConverter.ToUInt16(b, at) == 0xFFFF) { IntPtr id = (IntPtr)BitConverter.ToUInt16(b, at + 2); at += 4; return id; }
        var name = new StringBuilder();
        for (; BitConverter.ToUInt16(b, at) != 0; at += 2) name.Append((char)BitConverter.ToUInt16(b, at));
        at += 2;
        return Marshal.StringToHGlobalUni(name.ToString());
    }
    public static int Embed(string res, string exe) {
        byte[] b = File.ReadAllBytes(res);
        IntPtr update = BeginUpdateResource(exe, false);
        if (update == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
        int count = 0;
        for (int at = 0; at + 8 <= b.Length;) {
            int dataSize = BitConverter.ToInt32(b, at), headerSize = BitConverter.ToInt32(b, at + 4);
            int field = at + 8;
            IntPtr type = Id(b, ref field), name = Id(b, ref field);
            field = (field + 3) & ~3;
            ushort language = BitConverter.ToUInt16(b, field + 6);
            if (dataSize > 0) {
                byte[] data = new byte[dataSize];
                Array.Copy(b, at + headerSize, data, 0, dataSize);
                if (!UpdateResource(update, type, name, language, data, (uint)dataSize)) {
                    EndUpdateResource(update, true);
                    throw new System.ComponentModel.Win32Exception();
                }
                count++;
            }
            at = (at + headerSize + dataSize + 3) & ~3;
        }
        if (!EndUpdateResource(update, false)) throw new System.ComponentModel.Win32Exception();
        return count;
    }
}
'@
$count = [PmResources]::Embed($res, "$stage\Powermove.exe")
Remove-Item $res
Write-Host "    $count resources"

# --- 4. Every DLL a staged binary loads is staged or Windows' own ---
$readobj = Get-Command llvm-readobj -ErrorAction SilentlyContinue
if (-not $readobj) { Fail 'llvm-readobj (LLVM) is missing; engine/env.ps1 puts it on PATH' }
function Imports($binary) {
    & $readobj.Source --coff-imports $binary | Select-String '^\s*Name: (.+\.dll)$' |
        ForEach-Object { $_.Matches[0].Groups[1].Value.ToLower() } | Sort-Object -Unique
}
# The Visual C++ runtime (msvcp140, vcruntime140...) is not part of Windows:
# ship the DLLs the binaries import app-local, from the Build Tools' redist.
$vcRuntime = '^(msvcp|vcruntime|concrt|vccorlib|vcomp)\d'
$vcNeeded = Get-ChildItem $stage -Recurse -Include *.dll, *.exe | ForEach-Object { Imports $_.FullName } |
    Where-Object { $_ -match $vcRuntime } | Sort-Object -Unique
if ($vcNeeded) {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $vs = & $vswhere -latest -products * -property installationPath
    $crt = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory | Sort-Object FullName | Select-Object -Last 1
    if (-not $crt) { Fail 'the Visual C++ redistributable DLLs are missing from the Build Tools (VC\Redist\MSVC)' }
    Step "bundle the Visual C++ runtime ($(Split-Path (Split-Path (Split-Path $crt.FullName)) -Leaf))"
    foreach ($dll in $vcNeeded) { Copy-Item (Need (Join-Path $crt.FullName $dll) 'Visual C++ redistributable') $stage }
}

Step 'check DLL dependencies'
$staged = @{}
Get-ChildItem $stage -Recurse -Include *.dll, *.exe | ForEach-Object { $staged[$_.Name.ToLower()] = $true }
$system = "$env:SystemRoot\System32"
$missing = @()
foreach ($binary in Get-ChildItem $stage -Recurse -Include *.dll, *.exe) {
    foreach ($name in Imports $binary.FullName) {
        if ($staged[$name]) { continue }
        # A build machine has the VC++ runtime in System32; a clean one may not.
        $windowsOwn = $name -like 'api-ms-win-*' -or $name -like 'ext-ms-*' -or (Test-Path "$system\$name")
        if ($windowsOwn -and $name -notmatch $vcRuntime) { continue }
        $missing += "$($binary.Name) -> $name"
    }
}
if ($missing) { Fail ("missing DLLs:`n  " + ($missing -join "`n  ")) }

# --- 5. Sign (optional) and build the installer ---
function Sign([string]$file) {
    $command = $env:PM_WINDOWS_SIGN.Replace('$f', "`"$file`"")
    & cmd /c $command
    if ($LASTEXITCODE) { Fail "signing $file failed" }
}
if ($env:PM_WINDOWS_SIGN) {
    Step 'sign staged binaries'
    Get-ChildItem $stage -Recurse -Include *.exe, *.dll | ForEach-Object { Sign $_.FullName }
}

$size = (Get-ChildItem $stage -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ("    staged {0:N0} MB in {1}" -f ($size / 1MB), $stage)
if ($NoInstaller) { exit 0 }

$iscc = $env:PM_ISCC
if (-not $iscc) {
    $uninstall = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Inno Setup 6_is1'
    foreach ($key in "HKCU:\$uninstall", "HKLM:\$uninstall", "HKLM:\Software\WOW6432Node\$uninstall") {
        $location = (Get-ItemProperty $key -ErrorAction SilentlyContinue).InstallLocation
        if ($location -and (Test-Path (Join-Path $location 'ISCC.exe'))) { $iscc = Join-Path $location 'ISCC.exe'; break }
    }
}
if (-not $iscc) { Fail 'Inno Setup 6 is missing: winget install --id JRSoftware.InnoSetup -e' }
Step "installer ($iscc)"
$defines = @("/DAppVersion=$Version", "/DStageDir=$stage", "/DOutputDir=$distDir", '/Q')
if ($env:PM_WINDOWS_SIGN) { $defines += '/DSign', "/Spm=$($env:PM_WINDOWS_SIGN)" }
& $iscc @defines "$windows\powermove.iss"
if ($LASTEXITCODE) { Fail 'ISCC failed' }
$installer = Join-Path $distDir "Powermove-$Version-windows-x64-setup.exe"
Write-Host ("    {0} ({1:N0} MB)" -f $installer, ((Get-Item $installer).Length / 1MB))
