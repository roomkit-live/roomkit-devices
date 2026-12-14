@echo off
setlocal
cd /d "%~dp0.."
if not defined WIX_BIN set "WIX_BIN=%CD%\target\wix3"
if not exist "%WIX_BIN%\candle.exe" (
  echo Set WIX_BIN to the WiX 3.14.1 binaries directory. See packaging\README.md.
  exit /b 1
)
for /f "tokens=3" %%v in ('findstr /b "version" pyproject.toml') do set "VER=%%~v"
if not defined VER exit /b 1
call windows\build.cmd
if errorlevel 1 exit /b 1
if not exist target\installers mkdir target\installers
set "MSI=target\installers\RoomKit-Camera-%VER%-win-x64.msi"
if defined ROOMKIT_SIGN_THUMBPRINT call :sign "target\camera\RoomKitCamera.dll"
if errorlevel 1 exit /b 1
powershell.exe -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $text=(Get-Content -Raw LICENSE).Replace('\','\\').Replace('{','\{').Replace('}','\}'); Set-Content -Encoding ASCII target\installers\License.rtf ('{\rtf1\ansi\deff0{\fonttbl{\f0 Segoe UI;}}\f0\fs20 '+($text -replace '\r?\n','\par ')+'}')"
if errorlevel 1 exit /b 1
for /f "tokens=2 delims={}" %%c in ('findstr "RK_SOURCE" crates\roomkit-devices\src\windows\camera.h') do set "CAMERA_ID={%%c}"
if not defined CAMERA_ID exit /b 1
"%WIX_BIN%\candle.exe" -nologo -arch x64 -dVersion=%VER% -dCameraId=%CAMERA_ID% -out target\installers\Camera.wixobj packaging\windows\Camera.wxs
if errorlevel 1 exit /b 1
"%WIX_BIN%\light.exe" -nologo -ext WixUIExtension -cultures:en-us -out "%MSI%" target\installers\Camera.wixobj
if errorlevel 1 exit /b 1
if defined ROOMKIT_SIGN_THUMBPRINT call :sign "%MSI%"
if errorlevel 1 exit /b 1
echo Built %MSI%
exit /b 0

:sign
signtool.exe sign /sha1 "%ROOMKIT_SIGN_THUMBPRINT%" /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 "%~1"
if errorlevel 1 exit /b 1
signtool.exe verify /pa "%~1"
exit /b %errorlevel%
