# Runs build-windows.sh in MSYS2's UCRT64 shell with MSVC's tools (lib.exe) on PATH.
#   powershell -File engine/third_party/ffmpeg/build-windows.ps1 [script]
# The optional argument names another script to run the same way (pm-media's native build).
param([string]$Script = "$PSScriptRoot\build-windows.sh")
$ErrorActionPreference = 'Stop'
$vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath
if (-not $vs) { throw 'Visual Studio Build Tools with the C++ workload are required' }
# Import vcvars64's environment into this process.
cmd /c "`"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2]) }
}
$env:MSYSTEM = 'UCRT64'
$env:CHERE_INVOKING = '1'
$env:MSYS2_PATH_TYPE = 'inherit'
$msys = if ($env:PM_MSYS2) { $env:PM_MSYS2 } else { 'C:\msys64' }
& "$msys\usr\bin\bash.exe" -lc "exec bash '$(& "$msys\usr\bin\cygpath.exe" -u $Script)'"
exit $LASTEXITCODE
