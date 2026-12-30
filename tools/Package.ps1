<#
Package the installer and the standalone diagnostics download.
Run Build.cmd test first.

  .\Package.ps1        writes both files to build
#>
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'Inno.ps1')

foreach ($program in 't1winbridge.exe', 'T1WinBridgeService.exe', 'T1WinBridgeApp.exe', 'T1WinBridgeTile.dll') {
    $file = Join-Path $project "build\target\release\$program"
    if ((Get-Item -LiteralPath $file).VersionInfo.FileVersion -ne $version) { throw "$program is not version $version." }
    # A local build in a folder with spaces can contain the account name.
    foreach ($encoding in [Text.Encoding]::ASCII, [Text.Encoding]::Unicode) {
        $text = $encoding.GetString([IO.File]::ReadAllBytes($file))
        if ($text.IndexOf($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "$program contains the path of your user folder. Put this project and the compilers in folders without spaces, and build again. The top of tools\Get-Compiler.ps1 says how."
        }
    }
}
New-Installer -Output (Join-Path $project 'build')
$setup = Join-Path $project "build\T1WinBridge-Setup-$version.exe"
$diagnostics = Join-Path $project "build\T1WinBridge-Diagnostics-$version.zip"
$files = @(
    "$project\tools\Check-T1.cmd"
    "$project\build\target\release\t1winbridge.exe"
    "$project\LICENSE"
    "$project\build\licenses"
)
Compress-Archive -LiteralPath $files -DestinationPath $diagnostics -Force
foreach ($package in $setup, $diagnostics) {
    Write-Host $package
    Write-Host "SHA-256: $((Get-FileHash -LiteralPath $package).Hash.ToLower())"
}
