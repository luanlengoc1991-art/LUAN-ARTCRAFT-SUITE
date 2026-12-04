<#
.SYNOPSIS
  Print the version the next release of an app must carry (X.Y.Z, always higher than the last).

.DESCRIPTION
  source = [workspace.package] version in apps/<id>/Cargo.toml (pre-release suffix dropped)
  last   = highest published release matching `<id>-v<X.Y.Z>` in releaseRepo (or `v<X.Y.Z>` if
           pointing at a standalone repo), if any
  next   = source when source > last, else last with the patch number + 1

  The launcher compares the installed MSI version (X.Y.Z) with the latest release, so every
  release must be strictly higher. Upstream bumps (0.9.x -> 0.10.0) are followed automatically.
  Needs gh (GH_TOKEN in CI).

.EXAMPLE
  scripts\release-version.ps1 -App gridcraft      # e.g. 0.7.1
#>
param([Parameter(Mandatory = $true)] [string] $App)
. "$PSScriptRoot\lib\common.ps1"
$ErrorActionPreference = 'Continue'
$ghDir = 'C:\Program Files\GitHub CLI'
if (-not (Test-Command gh) -and (Test-Path "$ghDir\gh.exe")) { $env:PATH = "$ghDir;$env:PATH" }

$a = Get-App $App
$source = [version](((Get-AppVersion $a) -split '[-+]')[0])
$prefix = "$($a.id)-v"
$raw = & gh release list -R $a.releaseRepo --limit 200 --json tagName,isDraft 2>$null
if ($LASTEXITCODE -ne 0 -or -not $raw) { Write-Output $source.ToString(); exit 0 }

$releases = $raw | ConvertFrom-Json
$last = $null
foreach ($rel in @($releases)) {
  if ($rel.isDraft) { continue }
  $tag = [string]$rel.tagName
  if (-not $tag.StartsWith($prefix)) { continue }
  $core = ($tag.Substring($prefix.Length) -split '[-+]')[0]
  try {
    $v = [version]$core
    if ($null -eq $last -or $v -gt $last) { $last = $v }
  } catch { }
}
if ($null -eq $last) { Write-Output $source.ToString(); exit 0 }
if ($source -gt $last) { Write-Output $source.ToString() }
else { Write-Output ('{0}.{1}.{2}' -f $last.Major, $last.Minor, ($last.Build + 1)) }
