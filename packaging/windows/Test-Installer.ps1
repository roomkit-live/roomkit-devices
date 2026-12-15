# Exercise the real MSI only on a disposable Windows runner.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = "Stop"
$msi = (Resolve-Path -LiteralPath $Installer).Path
$id = "{06DE0B10-4B5A-4B5F-A70A-7AD34DCA3B12}"
$key = "HKLM:\SOFTWARE\Classes\CLSID\$id"
$server = "$key\InprocServer32"
$owner = "HKLM:\SOFTWARE\RoomKit\Devices"
$dll = Join-Path $env:ProgramFiles "RoomKit Devices\RoomKitCamera.dll"
$source = (Get-FileHash "target\camera\RoomKitCamera.dll").Hash
function Get-RoomKitProduct {
    Get-ItemPropertyValue $owner CameraProductCode -ErrorAction SilentlyContinue
}
if ((Test-Path $key) -or (Test-Path $dll) -or (Get-RoomKitProduct)) {
    throw "Run the MSI test on a clean machine."
}

function Invoke-RoomKitInstaller([string]$action, [string]$path, [int]$expected = 0) {
    $log = Join-Path $env:TEMP "roomkit-msi-$action.log"
    $arguments = "/$action ""$path"" /qn /norestart /l*v ""$log"""
    $job = Start-Process msiexec.exe -ArgumentList $arguments -Wait -PassThru
    if ($job.ExitCode -ne $expected) {
        Get-Content -LiteralPath $log -Tail 100
        throw "MSI $action returned $($job.ExitCode), expected $expected."
    }
}

function Assert-RoomKitCamera {
    if ((Get-FileHash $dll).Hash -ne $source) {
        throw "Installed DLL differs from the build."
    }
    $registration = Get-Item $server
    if ($registration.GetValue("") -ne $dll -or $registration.GetValue("ThreadingModel") -ne "Both") {
        throw "Unexpected camera registration."
    }
    if (!(Get-RoomKitProduct)) { throw "Missing MSI ownership marker." }
}

function Assert-RoomKitRemoved {
    if ((Test-Path $dll) -or (Test-Path $server) -or (Get-RoomKitProduct)) {
        throw "Uninstall left the camera registered."
    }
}

# Build a lower-version fixture from the same WiX source, in a separate
# directory so it cannot be mistaken for a distributable installer.
$wix = if ($env:WIX_BIN) { $env:WIX_BIN } else { "target\wix3" }
$fixtures = New-Item -ItemType Directory -Force -Path "target\msi-tests"
$older = Join-Path $fixtures.FullName "older.msi"
$rebuilt = Join-Path $fixtures.FullName "rebuilt.msi"
$obj = Join-Path $fixtures.FullName "older.wixobj"
& "$wix\candle.exe" -nologo -arch x64 "-dVersion=0.5.0" "-dCameraId=$id" -out $obj packaging\windows\Camera.wxs
if ($LASTEXITCODE) { throw "Could not compile MSI fixture." }
& "$wix\light.exe" -nologo -ext WixUIExtension -cultures:en-us -out $older $obj
if ($LASTEXITCODE) { throw "Could not link MSI fixture." }
& "$wix\light.exe" -nologo -ext WixUIExtension -cultures:en-us -out $rebuilt target\installers\Camera.wixobj
if ($LASTEXITCODE) { throw "Could not relink MSI fixture." }

Invoke-RoomKitInstaller i $older
$installed = $older
try {
    Assert-RoomKitCamera
    $previous = Get-RoomKitProduct
    Invoke-RoomKitInstaller i $msi
    $installed = $msi
    Assert-RoomKitCamera
    $current = Get-RoomKitProduct
    if ($previous -eq $current -or (Test-Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$previous")) {
        throw "Upgrade left the previous product installed."
    }
    # Windows Installer reports a failed launch condition as 1603.
    Invoke-RoomKitInstaller i $older 1603
    if ((Get-RoomKitProduct) -ne $current) { throw "Downgrade changed the registered product." }
    Assert-RoomKitCamera
    Remove-Item -LiteralPath $dll
    Invoke-RoomKitInstaller fa $msi
    Assert-RoomKitCamera
    Invoke-RoomKitInstaller i $rebuilt
    $installed = $rebuilt
    Assert-RoomKitCamera
    if ((Get-RoomKitProduct) -eq $current -or (Test-Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$current")) {
        throw "Same-version rebuild left two products installed."
    }
} finally {
    Invoke-RoomKitInstaller x $installed
}
Assert-RoomKitRemoved
Invoke-RoomKitInstaller i $msi
try {
    Assert-RoomKitCamera
} finally {
    Invoke-RoomKitInstaller x $msi
}
Assert-RoomKitRemoved
Write-Output "MSI upgrade, downgrade protection, repair, clean install and removal passed."
