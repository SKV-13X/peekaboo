# Installs the newest build in dist\ for the current user, opens it, and checks the result.
$ErrorActionPreference = 'Stop'
$version = (Select-String -Path "$PSScriptRoot\..\Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$setup = (Resolve-Path "$PSScriptRoot\..\dist\Peekaboo-$version-setup.exe").Path
$app = "$env:LOCALAPPDATA\Programs\Peekaboo\Peekaboo.exe"
$p = Start-Process $setup '/S' -Wait -PassThru
if ($p.ExitCode) { throw "Setup ended with code $($p.ExitCode)." }
Start-Process $app
Start-Sleep 4
"Installed version : $((Get-Item $app).VersionInfo.FileVersion)"
"Files             : $((Get-ChildItem (Split-Path $app)).Name -join ', ')"
"Running           : $(@(Get-Process peekaboo -ErrorAction SilentlyContinue | ForEach-Object Path) -join ', ')"
"In Settings > Apps: $((Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Peekaboo').DisplayVersion)"
"peekaboo:// links   : $((Get-ItemProperty 'HKCU:\Software\Classes\peekaboo\shell\open\command').'(default)')"
"Start menu        : $(Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Peekaboo.lnk")"
'Done.'
