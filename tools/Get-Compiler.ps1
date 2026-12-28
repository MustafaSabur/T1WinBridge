<#
Download the compilers and libraries that Build.cmd uses, about 360 MB, and check
them against the checksums below. Everything goes into one folder. Nothing is
installed and no administrator rights are needed. To undo it, delete the folder.

  .\Get-Compiler.ps1                     into %LOCALAPPDATA%\T1WinBridgeBuild
  .\Get-Compiler.ps1 -Folder D:\T1Tools  elsewhere. Set T1WINBRIDGE_TOOLS to that
                                         folder before you run Build.cmd

A folder name without spaces keeps your Windows account name out of the programs.
#>
param([string]$Folder)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
if (-not $Folder) {
    $Folder = if ($env:T1WINBRIDGE_TOOLS) { $env:T1WINBRIDGE_TOOLS } else { Join-Path $env:LOCALAPPDATA 'T1WinBridgeBuild' }
}

$llvm = 'llvm-mingw-20261215-ucrt-x86_64'
$rust = 'https://static.rust-lang.org/dist/2026-11-27'
$target = '1.100.1-x86_64-pc-windows-gnu.tar.xz'
$downloads = [ordered]@{
    "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/$llvm.zip" = '3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797'
    "$rust/rustc-$target"      = 'd22d212fae56034ed225dc690816add8c5c66e79ef9b1bf2099487abec7a7e35'
    "$rust/cargo-$target"      = 'bd14749fe374b07fec634468ca97030abe0fbe881ac5bbee4b526ece1a17d09c'
    "$rust/rust-std-$target"   = '3a0f58898d137dd68c8cfc3533989914420d7f4135cde62fbefec2d9a83058d6'
    "$rust/rust-mingw-$target" = '57952de9d26e918229a67875aac81729e18932592af6c21a2de1224594da63a6'
    "$rust/rustfmt-$target"    = 'afd648c7ae9855adf942804d8ad41ff31b0d9636e9347c26ea45ea0211400fa2'
    "$rust/clippy-$target"     = 'ddb7236296386ef5ce56a45e0620d8a70ababc35827dd85d5821bd62b3bcf784'
    'https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x64.exe' = '8a5a6711c3766a6e5fb74f280ba0e3551e719ce94538d901fdbd1f8f9920b3f0'
}
$files = Join-Path $Folder 'downloads'
New-Item -ItemType Directory -Force -Path $files, (Join-Path $Folder 'rust') | Out-Null
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'

foreach ($address in $downloads.Keys) {
    $name = $address.Substring($address.LastIndexOf('/') + 1)
    $file = Join-Path $files $name
    $right = { (Test-Path -LiteralPath $file) -and (Get-FileHash -LiteralPath $file).Hash -eq $downloads[$address] }
    if (-not (& $right)) {
        Write-Host "Downloading $name"
        Invoke-WebRequest -UseBasicParsing -Uri $address -OutFile $file
        if (-not (& $right)) {
            Remove-Item -LiteralPath $file
            throw "$name does not have the expected checksum. It was deleted."
        }
    }
    Write-Host "Unpacking $name"
    if ($name -like 'llvm-mingw*') {
        & $tar -xf $file -C $Folder
        $code = $LASTEXITCODE
    } elseif ($name -like 'innosetup*') {
        # Portable: files in one folder, and nothing in Windows' list of programs.
        $to = Join-Path $Folder 'innosetup-7.1.1'
        $code = (Start-Process $file -Wait -PassThru -ArgumentList '/VERYSILENT', '/CURRENTUSER', '/PORTABLE=1', "/DIR=`"$to`"").ExitCode
    } else {
        # Each Rust part has its files two folders deep.
        & $tar -xf $file -C (Join-Path $Folder 'rust') --strip-components=2
        $code = $LASTEXITCODE
    }
    if ($code -ne 0) { throw "$name could not be unpacked." }
}

# The few Rust libraries. Cargo checks them against the lock files.
$env:CARGO_HOME = Join-Path $Folder 'cargo'
$env:CARGO_NET_OFFLINE = 'false'
$cargo = Join-Path $Folder 'rust\bin\cargo.exe'
foreach ($part in 'engine', 'service') {
    Write-Host "Downloading the libraries for $part"
    & $cargo fetch --locked --manifest-path (Join-Path (Split-Path -Parent $PSScriptRoot) "$part\Cargo.toml")
    if ($LASTEXITCODE -ne 0) { throw "The libraries for $part could not be downloaded." }
}
Write-Host "Ready in $Folder. Next: tools\Build.cmd test"
