<#
.SYNOPSIS
  Copy every git dependency the apps pin (craft-libs, winprint.rs, filmcraft/pdfcraft crates,
  winit fork, ...) into vendor/git/ and point Cargo at those copies, so building never needs the
  original GitHub repositories.

.DESCRIPTION
  For each app: `cargo vendor --locked` into a temp folder (D:\avt by default, short path), then
  keep only the crates whose Cargo.lock source is `git+...`. Each (repository, rev) gets its own
  directory source, vendor/git/<repo>-<rev12>/, because different apps pin different revs of the
  same crates (same name and version, different code).

  Writes .cargo/config.toml at the repo root. Cargo merges config files from parent directories,
  so this applies to every apps/<id>/ without touching any upstream file. crates.io packages are
  not vendored (crates.io is the shared Rust registry, not the app vendor).

  Run after an upstream sync that changes a pinned rev (scripts\upgrade.ps1 does this).
  Existing vendor/git/<dir> folders are kept; new ones are added.

.EXAMPLE
  scripts\vendor-git-deps.ps1
  scripts\vendor-git-deps.ps1 -Apps effectcraft
#>
param([string[]] $Apps, [string] $Temp = 'D:\avt')
. "$PSScriptRoot\lib\common.ps1"

$Apps = Split-AppList $Apps
if (-not $Apps) { $Apps = Get-AppIds }
if (-not (Test-Command cargo) -and (Test-Path "$env:USERPROFILE\.cargo\bin\cargo.exe")) { $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH" }
$vendorRoot = Join-Path $script:RepoRoot 'vendor\git'
New-Item -ItemType Directory -Force -Path $vendorRoot, $Temp | Out-Null
$configPath = Join-Path $script:RepoRoot '.cargo\config.toml'

# Existing entries survive (an app may not be re-vendored this run).
$sources = [ordered]@{}   # key: "git+URL?rev=X" -> @{ url; refKind; refValue; dir }
if (Test-Path $configPath) {
  $cur = $null
  foreach ($line in Get-Content $configPath) {
    if ($line -match '^\[source\."(git\+[^"]+)"\]') { $cur = @{ key = $Matches[1] } ; continue }
    if ($cur -and $line -match '^(git|rev|branch|tag) = "([^"]+)"') { if ($Matches[1] -eq 'git') { $cur.url = $Matches[2] } else { $cur.refKind = $Matches[1]; $cur.refValue = $Matches[2] } }
    if ($cur -and $line -match '^replace-with = "([^"]+)"') { $cur.name = $Matches[1] }
    if ($line -match '^directory = "vendor/git/([^"]+)"' -and $cur) { $cur.dir = $Matches[1]; $sources[$cur.key] = $cur; $cur = $null }
  }
}

function Get-Slug([string] $Url, [string] $Value) {
  $repo = ($Url.TrimEnd('/') -replace '\.git$', '').Split('/')[-1].ToLower() -replace '[^a-z0-9._-]', '-'
  $v = ($Value -replace '[^A-Za-z0-9]', '')
  if ($v.Length -gt 12) { $v = $v.Substring(0, 12) }
  return "$repo-$v"
}

foreach ($id in $Apps) {
  $a = Get-App $id
  $dir = Get-AppDir $a
  $tmp = Join-Path $Temp $a.id
  Write-Section "$($a.name): cargo vendor"
  if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
  $configBackup = "$configPath.vendoring-tmp"
  $hidConfig = $false
  if (Test-Path $configPath) {
    Move-Item -Force $configPath $configBackup
    $hidConfig = $true
  }
  $errLog = Join-Path $Temp "$($a.id).vendor.err"
  $usedPerSourceFallback = $false
  Push-Location $dir
  try {
    $env:CARGO_NET_GIT_FETCH_WITH_CLI = 'true'
    $out = & cmd /d /c "cargo vendor --locked --versioned-dirs `"$tmp`" 2>`"$errLog`""
    if ($LASTEXITCODE -ne 0) {
      $errText = if (Test-Path $errLog) { Get-Content -Raw $errLog } else { '' }
      if ($errText -match 'found duplicate version of package') {
        Write-Host "  (multiple git revs share a package version; vendoring each git source separately)" -ForegroundColor Yellow
        $usedPerSourceFallback = $true
      } else {
        if ($errText) { Write-Host $errText -ForegroundColor Red }
        throw "cargo vendor failed for $($a.id) (exit $LASTEXITCODE)"
      }
    }
  } finally {
    Pop-Location
    if ($hidConfig -and (Test-Path $configBackup)) { Move-Item -Force $configBackup $configPath }
    if (Test-Path $errLog) { Remove-Item -Force $errLog -ErrorAction SilentlyContinue }
  }

  # Cargo.lock: which packages come from which git source (source = "git+URL?rev=X#commit")
  $lock = Get-Content -Raw (Join-Path $dir 'Cargo.lock')
  $pkgs = [regex]::Matches($lock, '(?ms)^\[\[package\]\]\s*\nname = "([^"]+)"\s*\nversion = "([^"]+)"\s*\nsource = "(git\+[^"#]+)#[0-9a-f]+"')
  $unusedPatches = [regex]::Matches($lock, '(?ms)^\[\[patch\.unused\]\]\s*\nname = "([^"]+)"\s*\nversion = "([^"]+)"\s*\nsource = "(git\+[^"#]+)#[0-9a-f]+"')

  # git sources from cargo vendor's printed config (or directly from Cargo.lock in fallback mode)
  $gitSources = @()
  if (-not $usedPerSourceFallback) {
    $cur = $null
    foreach ($line in $out) {
      if ($line -match '^\[source\."(git\+[^"]+)"\]') { $cur = @{ key = $Matches[1] }; $gitSources += $cur; continue }
      if ($cur -and $line -match '^(git|rev|branch|tag) = "([^"]+)"') { if ($Matches[1] -eq 'git') { $cur.url = $Matches[2] } else { $cur.refKind = $Matches[1]; $cur.refValue = $Matches[2] } }
      if ($line -match '^\[source\.vendored-sources\]') { $cur = $null }
    }
  } else {
    $seenKeys = [ordered]@{}
    foreach ($m in (@($pkgs) + @($unusedPatches))) {
      $k = $m.Groups[3].Value
      if ($seenKeys.Contains($k)) { continue }
      if ($k -match '^git\+([^?]+)\?(rev|branch|tag)=(.+)$') {
        $seenKeys[$k] = @{ key = $k; url = $Matches[1]; refKind = $Matches[2]; refValue = $Matches[3] }
      }
    }
    $gitSources = @($seenKeys.Values)
  }
  if ($gitSources.Count -eq 0) { Write-Host '  no git dependencies'; if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }; continue }

  foreach ($g in $gitSources) {
    # Skip git repos whose build.rs compiles files outside the crate directory (e.g. storytold/harfbuzz -> ../../src).
    if ($g.url -match '/harfbuzz(\.git)?$') {
      Write-Host "  skipping $($g.url) (build.rs compiles ../../src outside crate root)" -ForegroundColor Yellow
      continue
    }
    $slug = Get-Slug $g.url $g.refValue
    $g.dir = $slug
    $g.name = "vg-$slug"
    $dest = Join-Path $vendorRoot $slug
    $count = 0
    $srcTmp = $tmp
    if ($usedPerSourceFallback) {
      $needed = @()
      foreach ($p in $pkgs) {
        if ($p.Groups[3].Value -ne $g.key) { continue }
        $crate = "$($p.Groups[1].Value)-$($p.Groups[2].Value)"
        $target = Join-Path $dest $crate
        if ((-not (Test-Path $target)) -or (Test-Path (Join-Path $target '.unused-patch-stub'))) {
          $needed += @{ name = $p.Groups[1].Value; crate = $crate }
        }
      }
      if ($needed.Count -gt 0) {
        $oneDir = Join-Path $Temp "_one_$slug"
        $oneVendor = Join-Path $Temp "_one_v_$slug"
        if (Test-Path $oneDir) { Remove-Item -Recurse -Force $oneDir }
        if (Test-Path $oneVendor) { Remove-Item -Recurse -Force $oneVendor }
        New-Item -ItemType Directory -Force -Path (Join-Path $oneDir 'src') | Out-Null
        $utf8NoBom = New-Object System.Text.UTF8Encoding $false
        $depLines = @('[package]', 'name = "vendor-helper"', 'version = "0.0.0"', 'edition = "2021"', '', '[dependencies]')
        foreach ($n in $needed) {
          $depLines += "$($n.name) = { git = `"$($g.url)`", $($g.refKind) = `"$($g.refValue)`", default-features = false }"
        }
        $appTomlLines = Get-Content (Join-Path $dir 'Cargo.toml')
        $inPatch = $false
        $patchLines = @()
        foreach ($tl in $appTomlLines) {
          if ($tl -match '^\[patch\.crates-io\]') { $inPatch = $true; continue }
          if ($inPatch -and $tl -match '^\[') { $inPatch = $false }
          if ($inPatch -and $tl -match [regex]::Escape($g.refValue) -and $tl -notmatch 'path\s*=') {
            $patchLines += $tl
          }
        }
        if ($patchLines.Count -gt 0) {
          $depLines += ''
          $depLines += '[patch.crates-io]'
          $depLines += $patchLines
        }
        [System.IO.File]::WriteAllText((Join-Path $oneDir 'Cargo.toml'), ($depLines -join "`n") + "`n", $utf8NoBom)
        [System.IO.File]::WriteAllText((Join-Path $oneDir 'src\lib.rs'), "", $utf8NoBom)
        $hid2 = $false
        if (Test-Path $configPath) { Move-Item -Force $configPath $configBackup; $hid2 = $true }
        Push-Location $oneDir
        try {
          $env:CARGO_NET_GIT_FETCH_WITH_CLI = 'true'
          $null = & cmd /d /c "cargo vendor --versioned-dirs `"$oneVendor`" 2>`"$errLog`""
          if ($LASTEXITCODE -ne 0) {
            if (Test-Path $errLog) { Get-Content $errLog | Write-Host -ForegroundColor Red }
            throw "per-source cargo vendor failed for $($g.key) (exit $LASTEXITCODE)"
          }
        } finally {
          Pop-Location
          if ($hid2 -and (Test-Path $configBackup)) { Move-Item -Force $configBackup $configPath }
          if (Test-Path $errLog) { Remove-Item -Force $errLog -ErrorAction SilentlyContinue }
        }
        $srcTmp = $oneVendor
      }
    }
    foreach ($p in $pkgs) {
      if ($p.Groups[3].Value -ne $g.key) { continue }
      $crate = "$($p.Groups[1].Value)-$($p.Groups[2].Value)"
      $target = Join-Path $dest $crate
      if ((Test-Path $target) -and (Test-Path (Join-Path $target '.unused-patch-stub'))) {
        Remove-Item -Recurse -Force $target
      }
      if (-not (Test-Path $target)) {
        New-Item -ItemType Directory -Force -Path $dest | Out-Null
        Copy-Item -Recurse (Join-Path $srcTmp $crate) $target
      }
      $count++
    }
    if ($usedPerSourceFallback -and $srcTmp -ne $tmp) {
      Remove-Item -Recurse -Force (Join-Path $Temp "_one_$slug"), $srcTmp -ErrorAction SilentlyContinue
    }
    foreach ($u in $unusedPatches) {
      if ($u.Groups[3].Value -ne $g.key) { continue }
      $pkgName = $u.Groups[1].Value
      $pkgVer = $u.Groups[2].Value
      $crate = "$pkgName-$pkgVer"
      $target = Join-Path $dest $crate
      if (-not (Test-Path $target)) {
        $srcDir = Join-Path $target 'src'
        New-Item -ItemType Directory -Force -Path $srcDir | Out-Null
        $utf8NoBom = New-Object System.Text.UTF8Encoding $false
        $stubToml = "[package]`nname = `"$pkgName`"`nversion = `"$pkgVer`"`nedition = `"2021`"`n"
        [System.IO.File]::WriteAllText((Join-Path $target 'Cargo.toml'), $stubToml, $utf8NoBom)
        [System.IO.File]::WriteAllText((Join-Path $srcDir 'lib.rs'), "// Unused [patch.crates-io] stub for vendored directory source.`n", $utf8NoBom)
        [System.IO.File]::WriteAllText((Join-Path $target '.cargo-checksum.json'), '{"files":{}}', $utf8NoBom)
        [System.IO.File]::WriteAllText((Join-Path $target '.unused-patch-stub'), "unused`n", $utf8NoBom)
        $count++
      }
    }
    if ($count -eq 0) { throw "no packages matched $($g.key) in $($a.id)/Cargo.lock" }
    $sources[$g.key] = $g
    Write-Host ("  {0,-48} {1} crate(s)" -f "vendor/git/$slug", $count)
  }
  if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
}

$sb = New-Object System.Text.StringBuilder
[void]$sb.AppendLine('# GENERATED by scripts/vendor-git-deps.ps1. Do not edit by hand.')
[void]$sb.AppendLine('# Every git dependency the apps pin is built from vendor/git/ in this repo instead of being')
[void]$sb.AppendLine('# fetched from its original GitHub repository. Cargo merges this file with apps/<id>/.cargo/.')
foreach ($k in $sources.Keys) {
  $s = $sources[$k]
  [void]$sb.AppendLine('')
  [void]$sb.AppendLine("[source.`"$k`"]")
  [void]$sb.AppendLine("git = `"$($s.url)`"")
  [void]$sb.AppendLine("$($s.refKind) = `"$($s.refValue)`"")
  [void]$sb.AppendLine("replace-with = `"$($s.name)`"")
  [void]$sb.AppendLine('')
  [void]$sb.AppendLine("[source.`"$($s.name)`"]")
  [void]$sb.AppendLine("directory = `"vendor/git/$($s.dir)`"")
}
New-Item -ItemType Directory -Force -Path (Split-Path $configPath) | Out-Null
[System.IO.File]::WriteAllText($configPath, ($sb.ToString() -replace "`r`n", "`n"), (New-Object System.Text.UTF8Encoding $false))
Write-Section "Wrote .cargo/config.toml ($($sources.Count) git sources)"
