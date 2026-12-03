$ErrorActionPreference = 'Stop'
$src = Join-Path $PSScriptRoot 'victory-mod-menu\target\release\victory_mod_menu.dll'
$dir = Join-Path $env:LOCALAPPDATA 'victory\mods'
$dest = Join-Path $dir 'victory_mod_menu.dll'
$staged = Join-Path $dir 'victory_mod_menu.next.dll'

if (-not (Test-Path $src)) {
    Write-Host 'Build the DLL first: cargo build --release --locked (in victory-mod-menu)'
    exit 1
}
New-Item -ItemType Directory -Force -Path $dir | Out-Null
if (Test-Path $dest) {
    # A backup of a locked DLL cannot be taken; that is not a reason to stop.
    try { Copy-Item $dest (Join-Path $dir 'victory_mod_menu.dll.prev') -Force } catch { }
}
try {
    Copy-Item $src $dest -Force
} catch {
    if ($_.Exception -isnot [System.IO.IOException] -and $_.Exception -isnot [System.UnauthorizedAccessException]) {
        throw
    }
    Copy-Item $src $staged -Force
    Write-Host 'The game is holding the installed DLL.'
    Write-Host 'Staged the new build as victory_mod_menu.next.dll.'
    Write-Host 'Close the game, then rename it over victory_mod_menu.dll.'
    exit 2
}
Write-Host "Installed $src to $dest"
exit 0
