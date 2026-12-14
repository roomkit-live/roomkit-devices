# Run in a 64-bit developer PowerShell. Installation requires elevation.
param([Parameter(Mandatory)][ValidateSet("build", "install", "uninstall", "verify")] [string]$Action)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$folder = Join-Path $env:ProgramFiles "RoomKit Devices"
$dll = Join-Path $folder "RoomKitCamera.dll"
$key = "HKLM:\SOFTWARE\Classes\CLSID\{06DE0B10-4B5A-4B5F-A70A-7AD34DCA3B12}"
$server = "$key\InprocServer32"
if ($Action -eq "build") {
    & "$root\windows\build.cmd"
    if ($LASTEXITCODE) { throw "Camera build or self-test failed" }
    return
}
if ($Action -eq "verify") {
    & "$root\target\camera\VerifyCamera.exe" --live
    if ($LASTEXITCODE) { throw "No alternating red and blue RoomKit frames" }
    return
}
$identity = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (![Environment]::Is64BitProcess -or !$identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Use a 64-bit PowerShell running as Administrator."
}
if (Get-ItemPropertyValue 'HKLM:\SOFTWARE\RoomKit\Devices' CameraProductCode -ErrorAction SilentlyContinue) {
    throw "RoomKit Camera is managed by Windows Installer. Use Installed apps to remove it."
}
if ((Test-Path $key) -and (!(Test-Path $server) -or (Get-Item $server).GetValue("") -ne $dll)) {
    throw "The camera CLSID is already in use by another component."
}
if ($Action -eq "install") {
    if (!(Test-Path $folder)) { New-Item -ItemType Directory -Path $folder | Out-Null }
    if ((Get-Item $folder).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected install folder" }
    if ((Test-Path $dll) -and !(Test-Path $server)) { throw "Camera file already exists without registration." }
    Copy-Item -LiteralPath "$root\target\camera\RoomKitCamera.dll" -Destination $dll -Force
    New-Item -Path $server -Force | Out-Null
    Set-Item -Path $server -Value $dll
    New-ItemProperty -Path $server -Name ThreadingModel -Value Both -PropertyType String -Force | Out-Null
    Write-Host "Registered RoomKit Camera. Start a writer to publish the camera."
} elseif (Test-Path $server) {
    if (Test-Path $dll) { Remove-Item -LiteralPath $dll }
    Remove-Item -LiteralPath $server
    if (!(Get-ChildItem $key)) { Remove-Item -LiteralPath $key }
    if (!(Get-ChildItem $folder -Force)) { Remove-Item -LiteralPath $folder }
}
