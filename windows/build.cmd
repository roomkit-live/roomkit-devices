@echo off
setlocal
cd /d "%~dp0.."
for /f "usebackq tokens=*" %%v in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%v"
if not defined VS exit /b 1
call "%VS%\Common7\Tools\VsDevCmd.bat" -arch=amd64 -host_arch=amd64 -no_logo
if errorlevel 1 exit /b 1
if not exist target\camera mkdir target\camera
cd target\camera
cl /nologo /std:c++17 /EHsc /MT /O2 /W3 /LD ..\..\windows\CameraSource.cpp /link /OUT:RoomKitCamera.dll /DEF:..\..\windows\CameraSource.def mfplat.lib mf.lib mfuuid.lib ole32.lib ksuser.lib
if errorlevel 1 exit /b 1
cl /nologo /std:c++17 /EHsc /MT /O2 /W3 ..\..\windows\VerifyCamera.cpp /link mfreadwrite.lib mfplat.lib mf.lib mfuuid.lib ole32.lib ksuser.lib
if errorlevel 1 exit /b 1
VerifyCamera.exe
