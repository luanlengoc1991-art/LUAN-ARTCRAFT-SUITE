<#
.SYNOPSIS
  Install ArtCraft Thumbnails: Windows Explorer shows what is inside the files of all 13 ArtCraft
  apps, badged in the bottom-right corner with ONLY that Craft app's official icon.

.DESCRIPTION
  Downloads ArtCraft-Thumbs.dll from the fixed link
    https://github.com/luanlengoc1991-art/LUAN-ARTCRAFT-SUITE/releases/download/artcraft-thumbs/ArtCraft-Thumbs.dll
  to %LOCALAPPDATA%\Programs\ArtCraft Thumbnails\ and registers it for the current user (HKCU, no
  admin) via regsvr32 /s for all 13 ArtCraft apps:
    PhotoCraft   .pcraft .psd .psb .kra .ora
    VectorCraft  .vectorcraft .drawcraft .vctemplate .ai .ait
    FilmCraft    .fcproj
    EffectCraft  .ecproj
    PdfCraft     .pdf
    WordCraft    .docx .docm .dotx .dotm .odt
    GridCraft    .xlsx .xlsm .xltx .xltm .ods
    CADCraft     .dwg .dxf .dwt
    DeckCraft    .deckcraft .slidecraft .pptx .pptm .potx .potm .ppsx .odp
    DesignCraft  .designcraft .idml .indd
    FigCraft     .figcraft .fig .jam .sketch
    SoundCraft   .scraft .scraftz
    LightCraft   .dng .cr2 .cr3 .nef .nrw .arw .raf .orf .rw2 .pef .srw

  Every Craft app's official icon is embedded directly in the DLL, and Explorer's duplicate
  TypeOverlay badge is suppressed so ONLY that Craft app's icon appears in the bottom-right corner.
  ArtCraft Launcher also installs and keeps ArtCraft Thumbnails updated automatically.

  Standalone install:
    irm https://raw.githubusercontent.com/luanlengoc1991-art/LUAN-ARTCRAFT-SUITE/main/scripts/install-thumbs.ps1 | iex

.EXAMPLE
  scripts\install-thumbs.ps1
  scripts\install-thumbs.ps1 -Dll tools\artcraft-thumbs\target\release\artcraft_thumbs.dll   # local build
  scripts\install-thumbs.ps1 -Uninstall
#>
param(
  [string] $Dll,
  [switch] $Uninstall
)
$ErrorActionPreference = 'Stop'
$url = 'https://github.com/luanlengoc1991-art/LUAN-ARTCRAFT-SUITE/releases/download/artcraft-thumbs/ArtCraft-Thumbs.dll'
$clsid = '{DBC0383E-886F-4B5F-B407-AFEA2F1DF2E0}'
$classes = 'HKCU:\Software\Classes'
$appsKey = 'HKCU:\Software\ArtCraft\Thumbnails'
$approved = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Shell Extensions\Approved'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\ArtCraft Thumbnails'
$target = Join-Path $dir 'artcraft-thumbs.dll'

if ($Uninstall) {
  if (Test-Path -LiteralPath $target) {
    $p = Start-Process -FilePath 'regsvr32.exe' -ArgumentList @('/u', '/s', "`"$target`"") -Wait -PassThru -NoNewWindow
    if ($p.ExitCode -ne 0) { Write-Warning "regsvr32 /u exited with $($p.ExitCode)" }
  }
  if (Test-Path "$classes\CLSID\$clsid") { Remove-Item "$classes\CLSID\$clsid" -Recurse -Force -ErrorAction SilentlyContinue }
  if (Test-Path $approved) { Remove-ItemProperty -LiteralPath $approved -Name $clsid -ErrorAction SilentlyContinue }
  if (Test-Path $appsKey) { Remove-Item $appsKey -Recurse -Force -ErrorAction SilentlyContinue }
  Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
  Write-Host 'ArtCraft Thumbnails removed.'
  return
}

# --- 1. Install or swap the DLL (Explorer may hold a lock on an older copy) ---------------------
New-Item -ItemType Directory -Force $dir | Out-Null
$tmp = "$target.download"
if ($Dll) {
  Copy-Item (Resolve-Path $Dll) $tmp -Force
} else {
  Write-Host "Downloading $url"
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
  Invoke-WebRequest $url -OutFile $tmp -UseBasicParsing
}
if (Test-Path $target) {
  Get-ChildItem $dir -Filter 'artcraft-thumbs.dll.old*' | Remove-Item -Force -ErrorAction SilentlyContinue
  $old = "$target.old"
  if (Test-Path $old) { $old = "$target.old-$([DateTime]::Now.Ticks)" }
  Move-Item $target $old -Force
}
Move-Item $tmp $target -Force
Write-Host "Installed -> $target"

# --- 2. Register all 13 Craft apps' extensions in HKCU via DllRegisterServer (no admin) ---------
$p = Start-Process -FilePath 'regsvr32.exe' -ArgumentList @('/s', "`"$target`"") -Wait -PassThru -NoNewWindow
if ($p.ExitCode -ne 0) {
  throw "regsvr32 /s failed with exit code $($p.ExitCode)"
}
$ver = (Get-ItemProperty -LiteralPath $appsKey -ErrorAction SilentlyContinue).Version
Write-Host "Registered ArtCraft Thumbnails $ver for all 13 ArtCraft apps (per-user HKCU)."
Write-Host 'Tip: If Explorer cached old icons for existing files, run Disk Cleanup > Thumbnails or clear %LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db.'
