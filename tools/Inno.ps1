# Finds Inno Setup and the license texts, and builds the installer. Dot-sourced by
# Package.ps1 and Test-Installer.ps1.
$tools = if ($env:T1WINBRIDGE_TOOLS) { $env:T1WINBRIDGE_TOOLS } else { Join-Path $env:LOCALAPPDATA 'T1WinBridgeBuild' }
$version = [regex]::Match([IO.File]::ReadAllText("$project\service\Cargo.toml"), '(?m)^version = "([^"]+)"').Groups[1].Value

# The programs contain parts of the compilers' own libraries.
function Copy-Licenses {
    $llvm = Get-ChildItem -LiteralPath $tools -Directory -Filter 'llvm-mingw-*' | Select-Object -First 1
    $texts = [ordered]@{
        'THIRD-PARTY-NOTICES.txt' = Join-Path $project 'THIRD-PARTY-NOTICES.txt'
        'LLVM.txt'                = Join-Path $llvm.FullName 'LICENSE.TXT'
        'mingw-w64.txt'           = Join-Path $llvm.FullName 'x86_64-w64-mingw32\share\mingw32\COPYING.MinGW-w64-runtime.txt'
        'winpthreads.txt'         = Join-Path $llvm.FullName 'x86_64-w64-mingw32\share\mingw32\COPYING.winpthreads.txt'
        'Rust.html'               = Join-Path $tools 'rust\share\doc\rust\COPYRIGHT-library.html'
    }
    New-Item -ItemType Directory -Force -Path "$project\build\licenses" | Out-Null
    foreach ($name in $texts.Keys) { Copy-Item -LiteralPath $texts[$name] -Destination "$project\build\licenses\$name" }
}
function New-Installer([string]$Output, [string]$Name, [string[]]$Define) {
    $compiler = Join-Path $tools 'innosetup-7.1.1\ISCC.exe'
    if (-not (Test-Path -LiteralPath $compiler)) { throw 'Inno Setup is missing. Run tools\Get-Compiler.ps1 first.' }
    Copy-Licenses
    $options = @("--define=Version=$version", "--output-dir=$Output", '--quiet') + @($Define | Where-Object { $_ } | ForEach-Object { "--define=$_" })
    if ($Name) { $options += "--output-filename=$Name" }
    & $compiler @options "$project\installer\Setup.iss"
    if ($LASTEXITCODE -ne 0) { throw 'The installer could not be built.' }
}
