# Builds gate_audio.exe (the G4 cable player and loopback recorder) on the Windows PC with
# Visual Studio's x64 compiler. usage: build_gate_audio.ps1 -Out <dir>
param([Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$src = Join-Path $PSScriptRoot 'gate_audio.cpp'
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'no Visual Studio with the x64 C++ tools' }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$cmd = "call `"$vcvars`" >nul && cd /d `"$Out`" && cl /nologo /std:c++17 /EHsc /O2 /W3 /D_CRT_SECURE_NO_WARNINGS `"$src`" ole32.lib /Fe:gate_audio.exe"
cmd /c $cmd
if ($LASTEXITCODE -ne 0) { throw "cl failed ($LASTEXITCODE)" }
Get-Item (Join-Path $Out 'gate_audio.exe') | Select-Object FullName, Length
