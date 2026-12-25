@echo off
rem Builds and runs linux\test\helper_pipe_test.cc against the Windows HelperPipe
rem (hollow_helper_pipe_win.cc, hollow_spawn.cc) with a real helper process.
rem No window, no sound, no libwebrtc. Needs VS 2022. Exit 0 = passed.
rem   windows\test\helper_pipe_test.cmd [build folder]
setlocal
set "HERE=%~dp0"
set "PLUGIN=%HERE%..\.."
set "OUT=%~1"
if "%OUT%"=="" set "OUT=%TEMP%\hollow_helper_pipe_test"
if not exist "%OUT%" mkdir "%OUT%"
if "%VSCMD_VER%"=="" call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
cd /d "%OUT%" || exit /b 1
cl /nologo /std:c++20 /EHsc /MD /O1 /W3 /DNOMINMAX "%PLUGIN%\linux\test\share_helper_stub.cc" /Fe:helper.exe >build.log 2>&1 || (type build.log & exit /b 1)
cl /nologo /std:c++20 /EHsc /MD /O1 /W3 /DNOMINMAX /DWIN32 /DWIN32_LEAN_AND_MEAN /I "%PLUGIN%\common\cpp\include" /I "%PLUGIN%\third_party\libwebrtc\include" /I "%PLUGIN%\windows" ^
  "%PLUGIN%\linux\test\helper_pipe_test.cc" "%PLUGIN%\common\cpp\src\hollow_helper_pipe.cc" "%PLUGIN%\common\cpp\src\hollow_share_feed.cc" "%PLUGIN%\windows\hollow_helper_pipe_win.cc" "%PLUGIN%\windows\hollow_spawn.cc" /Fe:helper_pipe_test.exe >build.log 2>&1 || (type build.log & exit /b 1)
helper_pipe_test.exe "%OUT%\helper.exe"
exit /b %errorlevel%
