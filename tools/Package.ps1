<#
Put the built programs into one Setup file for people who do not want to compile
anything. Run Build.cmd test first.

  .\Package.ps1        makes build\FingerprintSignIn-Setup-<version>.exe
#>
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'Inno.ps1')

foreach ($program in 't1login.exe', 'T1LoginService.exe', 'FingerprintSignIn.exe', 'T1LoginTile.dll') {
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
$setup = Join-Path $project "build\FingerprintSignIn-Setup-$version.exe"
Write-Host $setup
Write-Host "SHA-256: $((Get-FileHash -LiteralPath $setup).Hash.ToLower())"
