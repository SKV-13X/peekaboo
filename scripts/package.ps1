# Builds Peekaboo.exe and its installer into dist\.
#   powershell -ExecutionPolicy Bypass -File scripts\package.ps1
# The installer needs NSIS: on PATH, where its own setup puts it, or the copy Tauri keeps in %LOCALAPPDATA%\tauri.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
cargo build --release
if ($LASTEXITCODE) { throw 'The build failed.' }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\peekaboo.exe dist\Peekaboo.exe -Force
Copy-Item target\release\prun.exe dist\prun.exe -Force
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$nsis = @((Get-Command makensis -ErrorAction SilentlyContinue).Source, "${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe") |
    Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if ($nsis) {
    $kb = [int]((Get-Item dist\Peekaboo.exe, dist\prun.exe | Measure-Object Length -Sum).Sum / 1KB)
    & $nsis /V2 "/DVERSION=$version" "/DSIZE=$kb" scripts\installer.nsi
    if ($LASTEXITCODE) { throw 'The installer failed.' }
} else { Write-Warning 'NSIS was not found, so only dist\Peekaboo.exe was made.' }
Get-ChildItem dist | Select-Object Name, @{ n = 'KB'; e = { [int]($_.Length / 1KB) } }
