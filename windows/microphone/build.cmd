@echo off
setlocal
cd /d "%~dp0..\.."
for /f "usebackq tokens=*" %%v in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%v"
if not defined VS exit /b 1
call "%VS%\Common7\Tools\VsDevCmd.bat" -arch=amd64 -host_arch=amd64 -no_logo
if errorlevel 1 exit /b 1
if not defined WDK_ROOT set "WDK_ROOT=%CD%\target\wdk\c"
if not defined WDK_VERSION set "WDK_VERSION=10.0.26100.0"
set "INC=%WDK_ROOT%\Include\%WDK_VERSION%"
if not exist target\microphone mkdir target\microphone
cd target\microphone
set "SRC=..\..\windows\microphone"
cl /nologo /std:c++17 /W4 /WX /O2 /EHsc /MT "%SRC%\AudioBridge.cpp" "%SRC%\TestBridge.cpp" /Fe:TestBridge.exe
if errorlevel 1 exit /b 1
TestBridge.exe
if errorlevel 1 exit /b 1
if "%~1"=="test" exit /b 0
if not exist "%INC%\km\ntddk.h" (
  echo Set WDK_ROOT and WDK_VERSION or extract the matching WDK to target\wdk.
  exit /b 1
)
cl /nologo /std:c++17 /W4 /WX /O2 /kernel /Zl /GR- /D_AMD64_ /DAMD64 /D_WIN32_WINNT=0x0A00 /external:W0 /external:I"%INC%\km" /external:I"%INC%\shared" /c "%SRC%\AudioBridge.cpp" /Fo:KernelBridge.obj
if errorlevel 1 exit /b 1
lib /nologo /out:RoomKitAudioBridge.lib KernelBridge.obj
exit /b %errorlevel%
