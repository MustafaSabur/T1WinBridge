<#
Runs the real Setup and Uninstall against a stand-in t1winbridge.exe in a temporary folder.
Needs no administrator rights, and changes nothing outside that folder.
#>
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'Inno.ps1')
$folder = Join-Path ([IO.Path]::GetTempPath()) ('T1WinBridge-' + [guid]::NewGuid().ToString('N'))
$programs = Join-Path $folder 'programs'
$app = Join-Path $folder 'installed'
New-Item -ItemType Directory -Path $programs | Out-Null
function Assert([bool]$Condition, [string]$What) { if (-not $Condition) { throw "FAIL  installer: $What" } }

# The stand-in writes down each command, and fails when a file tells it to.
$env:T1WINBRIDGE_SIM = $folder
Add-Type -OutputType ConsoleApplication -OutputAssembly "$programs\t1winbridge.exe" -TypeDefinition @"
using System; using System.IO;
static class Tool {
    static int Main(string[] a) {
        string at = Environment.GetEnvironmentVariable("T1WINBRIDGE_SIM");
        File.AppendAllText(Path.Combine(at, "calls"), a[1] + " ");
        if (a[1] == "check" && File.Exists(Path.Combine(at, "experimental"))) {
            Console.Error.WriteLine("This model is untested.");
            return 0;
        }
        Console.WriteLine("This is not shown.");
        if (!File.Exists(Path.Combine(at, "fail-" + a[1]))) return 0;
        Console.Error.WriteLine("simulated failure");
        return 1;
    }
}
"@
function Set-Program([string]$Text) {
    foreach ($name in 'T1WinBridgeService.exe', 'T1WinBridgeApp.exe', 'T1WinBridgeTile.dll') {
        [IO.File]::WriteAllText((Join-Path $programs $name), $Text)
    }
    New-Installer -Output $folder -Name 'setup' -Define "Programs=$programs", "Test=$app"
}
function Invoke-Wizard([string]$Program, [string]$Fail) {
    Remove-Item "$folder\calls", "$folder\fail-*" -ErrorAction SilentlyContinue
    if ($Fail) { New-Item -ItemType File "$folder\fail-$Fail" | Out-Null }
    $run = Start-Process $Program -PassThru -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$folder\log.txt"
    $calls = if (Test-Path "$folder\calls") { [IO.File]::ReadAllText("$folder\calls").Trim() }
    return "$($run.ExitCode): $calls"
}
function Assert-Run([string]$Program, [string]$Fail, [string]$Expected, [string]$What) {
    $got = Invoke-Wizard $Program $Fail
    Assert ($got -match "^($Expected)$") "$What. Expected $Expected, got $got"
}
function Assert-Uninstaller {
    $files = (Get-ChildItem $app -File | Where-Object Name -Match '^unins' | Sort-Object Name | ForEach-Object Name) -join ', '
    Assert ($files -eq 'Uninstall T1WinBridge.dat, Uninstall T1WinBridge.exe') "the uninstaller is $files"
}
function Read-Installed { return [IO.File]::ReadAllText("$app\T1WinBridgeService.exe") }

try {
    # Setup waits for the open app only if it knows the name the app uses.
    $source = [IO.File]::ReadAllText("$project\installer\Setup.iss")
    $known = [regex]::Match($source, '#define AppMutex "([^"]+)"').Groups[1].Value -split ','
    $used = Get-ChildItem "$project\service\src" -Recurse -Filter *.rs |
        Select-String -Pattern '"((?:Global\\+)?T1WinBridge\.App)"' -AllMatches |
        ForEach-Object { $_.Matches } | ForEach-Object { $_.Groups[1].Value -replace '\\+', '\' }
    Assert ([bool]$used) 'the app has no name that Setup could wait for'
    foreach ($name in $used) { Assert ($known -contains $name) "Setup does not know the app as $name" }

    $setup = "$folder\setup.exe"
    $remove = "$app\Uninstall T1WinBridge.exe"
    Set-Program 'first'
    # Both stop before the first step, and each says what to do.
    $legacy = [ordered]@{ installed = 'then shut down fully before installing'; unfinished = 'Run the old Setup once more' }
    foreach ($state in $legacy.Keys) {
        $env:T1WINBRIDGE_SIM_LEGACY = $state
        try { Assert-Run $setup '' '1: ' "an older version is $state" } finally { $env:T1WINBRIDGE_SIM_LEGACY = $null }
        Assert ([IO.File]::ReadAllText("$folder\log.txt").Contains($legacy[$state])) "the advice when an older version is $state"
    }
    Assert-Run $setup 'check' '1: check' 'the wrong Mac'
    New-Item -ItemType File "$folder\experimental" | Out-Null
    Assert-Run $setup '' '1: check' 'silent setup on an untested T1 Mac'
    Remove-Item "$folder\experimental"
    Assert-Run $setup 'prepare' '7: check prepare' 'no copy of the T1 files'
    Assert (-not (Test-Path $app)) 'a stopped Setup left files'
    Assert-Run $setup '' '0: check prepare install' 'a new installation'
    foreach ($name in 't1winbridge.exe', 'T1WinBridgeService.exe', 'T1WinBridgeApp.exe', 'T1WinBridgeTile.dll', 'Recovery.md', 'licenses\LICENSE', 'licenses\THIRD-PARTY-NOTICES.txt') {
        Assert (Test-Path "$app\$name") "$name was not installed"
    }
    Assert-Uninstaller

    # Test builds put the Start menu shortcut in the isolated application folder.
    $shortcut = "$app\T1WinBridge.lnk"
    Assert (Test-Path $shortcut) 'the Start menu shortcut is missing'
    Set-Program 'second'
    Assert-Run $setup 'prepare' '7: check prepare start' 'an update that cannot start'
    Assert ((Read-Installed) -eq 'first') 'a stopped update changed files'
    # A file that another program holds open.
    $held = [IO.File]::Open("$app\T1WinBridgeService.exe", 'Open', 'Read', 'None')
    try { Assert-Run $setup '' '[45]: check prepare start' 'an update that is interrupted' } finally { $held.Dispose() }
    Assert-Uninstaller
    Assert-Run $setup 'install' '10: check prepare install' 'an update that cannot start the service'
    Assert (Test-Path $shortcut) 'a failed service update removed the shortcut'
    # A file that the new version no longer has.
    [IO.File]::WriteAllText("$app\licenses\old.txt", 'old')
    Assert-Run $setup '' '0: check prepare install' 'an update'
    Assert ((Read-Installed) -eq 'second') 'the update kept the old program'
    Assert (Test-Path $shortcut) 'an update did not install the new shortcut'
    Assert-Uninstaller

    Assert-Run $remove 'remove' '[1-9]\d*: remove' 'a removal that cannot go on'
    Assert ((Test-Path "$app\t1winbridge.exe") -and (Test-Path $remove)) 'a stopped removal deleted files'
    Assert-Run $remove '' '0: remove' 'a removal'
    # The uninstaller deletes itself a moment later.
    for ($i = 0; $i -lt 50 -and (Test-Path $app); $i++) { Start-Sleep -Milliseconds 200 }
    Assert (-not (Test-Path $app)) 'the removal left files'
} finally {
    $env:T1WINBRIDGE_SIM = $null
    Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host 'PASS  installer: new, update, removal, the wrong Mac, and what happens when a step fails'
