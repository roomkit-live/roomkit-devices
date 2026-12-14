# Keep the compiler local to this checkout.
$ErrorActionPreference = "Stop"
$archive = "target\wix314-binaries.zip"
New-Item -ItemType Directory -Path target -Force | Out-Null
Invoke-WebRequest "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip" -OutFile $archive
if ((Get-FileHash $archive).Hash -ne "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31") {
    throw "Unexpected WiX 3.14.1 download."
}
Expand-Archive $archive -DestinationPath target\wix3 -Force
