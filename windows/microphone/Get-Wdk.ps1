# Extract the WDK for this build without installing drivers or modifying Visual Studio.
$ErrorActionPreference = "Stop"
$version = "10.0.26100.6584"
$sha512 = "jhddaBnhMDqt3GVr32RVTtaR0KHmZDjY0JCTMn10OQpk4+AShXCK9QA09vBazp8ni1Mju84qM5SGXfIfnyOJ+g=="
$target = Join-Path $PSScriptRoot "..\..\target"
$archive = Join-Path $target "wdk-$version.zip"
$folder = Join-Path $target "wdk"
New-Item -ItemType Directory -Path $folder -Force | Out-Null
if (-not (Test-Path $archive)) {
    $url = "https://api.nuget.org/v3-flatcontainer/microsoft.windows.wdk.x64/$version/microsoft.windows.wdk.x64.$version.nupkg"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $archive
}
$expected = [BitConverter]::ToString([Convert]::FromBase64String($sha512)).Replace("-", "")
if ((Get-FileHash -Algorithm SHA512 $archive).Hash -ne $expected) {
    throw "Unexpected WDK archive. Remove $archive and retry."
}
tar.exe -xf $archive -C $folder
if ($LASTEXITCODE -ne 0) { throw "Could not unpack the WDK." }
