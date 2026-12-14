# Exercise the real MSI only on a disposable Windows runner.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = "Stop"
$msi = (Resolve-Path -LiteralPath $Installer).Path
$key = "HKLM:\SOFTWARE\Classes\CLSID\{06DE0B10-4B5A-4B5F-A70A-7AD34DCA3B12}"
$server = "$key\InprocServer32"
$dll = Join-Path $env:ProgramFiles "RoomKit Devices\RoomKitCamera.dll"
if ((Test-Path $key) -or (Test-Path $dll)) {
    throw "Run the MSI test on a clean machine."
}

function Invoke-RoomKitInstaller([string]$action) {
    $log = Join-Path $env:TEMP "roomkit-msi-$action.log"
    $arguments = "/$action ""$msi"" /qn /norestart /l*v ""$log"""
    $job = Start-Process msiexec.exe -ArgumentList $arguments -Wait -PassThru
    if ($job.ExitCode -ne 0) {
        Get-Content -LiteralPath $log -Tail 100
        throw "MSI $action failed with code $($job.ExitCode)"
    }
}

Invoke-RoomKitInstaller i
try {
    if ((Get-FileHash $dll).Hash -ne (Get-FileHash "target\camera\RoomKitCamera.dll").Hash) {
        throw "Installed DLL differs from the build."
    }
    $registration = Get-Item $server
    if ($registration.GetValue("") -ne $dll -or $registration.GetValue("ThreadingModel") -ne "Both") {
        throw "Unexpected camera registration."
    }
    if (!(Get-ItemPropertyValue "HKLM:\SOFTWARE\RoomKit\Devices" CameraProductCode)) {
        throw "Missing MSI ownership marker."
    }
    Invoke-RoomKitInstaller fa
} finally {
    Invoke-RoomKitInstaller x
}
if ((Test-Path $dll) -or (Test-Path $server) -or
    (Get-ItemPropertyValue "HKLM:\SOFTWARE\RoomKit\Devices" CameraProductCode -ErrorAction SilentlyContinue)) {
    throw "Uninstall left the camera registered."
}
Write-Output "MSI install, repair and uninstall passed."
