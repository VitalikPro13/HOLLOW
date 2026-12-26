@echo off
rem Builds and runs linux\test\camera_filter_real_test.cc: the camera's
rem background blur through our libwebrtc.dll and hollow_core's real filter.
rem No window, no sound, no camera. Needs VS 2022. Exit 0 = passed.
rem   windows\test\camera_filter_real_test.cmd <hollow_core.dll> [build folder]
rem With "camera 200" behind the build folder it OPENS THE REAL CAMERA 200 times
rem instead, with blur on, and closes it under running pictures. By hand only.
setlocal
set "HERE=%~dp0"
set "PLUGIN=%HERE%..\.."
set "CORE=%~f1"
if not exist "%CORE%" (echo usage: camera_filter_real_test.cmd ^<hollow_core.dll^> [build folder] & exit /b 2)
set "OUT=%~2"
if "%OUT%"=="" set "OUT=%TEMP%\hollow_camera_filter_test"
if not exist "%OUT%" mkdir "%OUT%"
if "%VSCMD_VER%"=="" call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
cd /d "%OUT%" || exit /b 1
copy /y "%CORE%" hollow_core.dll >nul || exit /b 1
copy /y "%PLUGIN%\third_party\libwebrtc\lib\libwebrtc.dll" . >nul || exit /b 1
cl /nologo /std:c++20 /EHsc /MDd /Od /Zi /W3 /DNOMINMAX /DWIN32 /DWIN32_LEAN_AND_MEAN /DLIB_WEBRTC_API_DLL /DRTC_DESKTOP_DEVICE /I "%PLUGIN%\common\cpp\include" /I "%PLUGIN%\third_party\libwebrtc\include" ^
  "%PLUGIN%\linux\test\camera_filter_real_test.cc" "%PLUGIN%\common\cpp\src\flutter_camera_filter.cc" "%PLUGIN%\common\cpp\src\hollow_blur_binding.cc" "%PLUGIN%\third_party\libwebrtc\lib\libwebrtc.dll.lib" /Fe:camera_filter_real_test.exe >build.log 2>&1 || (type build.log & exit /b 1)
camera_filter_real_test.exe %3 %4
exit /b %errorlevel%
