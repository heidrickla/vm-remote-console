# check.ps1 <package> <newer package>: on a clean Windows machine, elevated: install, start, upgrade,
# start, remove. Works in Windows PowerShell 5.1 and PowerShell 7.
param([Parameter(Mandatory)][string]$Old, [Parameter(Mandatory)][string]$New)
$ErrorActionPreference = 'Stop'
$folder = Join-Path $env:ProgramFiles 'VM Remote Console'
$app = Join-Path $folder 'vm-remote-console.exe'
$link = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\VM Remote Console.lnk'
$settings = Join-Path $env:APPDATA 'vm-remote-console'

function Invoke-Msi([string]$Verb, [string]$Msi) {
    Write-Host "msiexec $Verb $(Split-Path -Leaf $Msi)"
    $log = Join-Path ([IO.Path]::GetTempPath()) "vm-remote-console$Verb.log"
    $p = Start-Process msiexec.exe -ArgumentList $Verb.Replace('-', '/'), "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$log`"" -Wait -PassThru
    if ($p.ExitCode) { Get-Content $log -Tail 30; throw "msiexec $Verb ended with $($p.ExitCode)" }
}
function Get-Installed {
    Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*' |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'VM Remote Console' }
}
function Test-Installed {
    $found = @(Get-Installed)
    if ($found.Count -ne 1) { throw "$($found.Count) copies are listed as installed" }
    foreach ($f in $app, (Join-Path $folder 'vmrc-native-device-helper.exe'), (Join-Path $folder 'LICENSES.txt'), $link) {
        if (-not (Test-Path -LiteralPath $f)) { throw "missing: $f" }
    }
    # The program needs nothing that a clean Windows does not have, such as the Visual C++ runtime.
    foreach ($f in Get-ChildItem $folder -Filter *.exe) {
        if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($f.FullName)) -match '(?i)(vcruntime|msvcp)\d+\.dll') { throw "$($f.Name) needs $($Matches[0])" }
    }
    $p = Start-Process $app -PassThru
    $deadline = (Get-Date).AddSeconds(60)
    do { Start-Sleep -Milliseconds 500; Test-Size $p } until ($p.HasExited -or $p.MainWindowTitle -or (Get-Date) -gt $deadline)
    foreach ($half in 1..10) { Start-Sleep -Milliseconds 500; Test-Size $p }
    if ($p.HasExited) { throw "the program ended with $($p.ExitCode)" }
    $title, $size = $p.MainWindowTitle, $p.PrivateMemorySize64
    $p.Kill(); $p.WaitForExit()
    if ($title -ne 'VM Remote Console') { throw "no window (title '$title')" }
    Write-Host "started: $($found[0].DisplayVersion), $([int]($size / 1MB)) MB"
}

# A program that takes all the memory takes the machine with it, and the reason with that.
function Test-Size($Program) {
    $Program.Refresh()
    if (-not $Program.HasExited -and $Program.PrivateMemorySize64 -gt 1GB) {
        $size, $cpu = [int]($Program.PrivateMemorySize64 / 1MB), $Program.CPU
        $Program.Kill()
        throw "the program took $size MB (processor time $cpu s)"
    }
}

$Old = (Resolve-Path $Old).Path; $New = (Resolve-Path $New).Path
Invoke-Msi '-i' $Old; Test-Installed
New-Item -ItemType Directory -Force $settings | Out-Null
Set-Content (Join-Path $settings 'kept') 'kept'
Invoke-Msi '-i' $New; Test-Installed
Invoke-Msi '-x' $New
if (@(Get-Installed).Count) { throw 'still listed as installed' }
foreach ($f in $folder, $link) { if (Test-Path -LiteralPath $f) { throw "left behind: $f" } }
if (-not (Test-Path (Join-Path $settings 'kept'))) { throw 'the settings were removed' }
'OK: installed, started, upgraded, started and removed; the settings stayed'
