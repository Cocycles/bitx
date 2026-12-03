# bitx installer for Windows (x64; on Windows on Arm, the x64 build runs under Windows 11's x64 emulation).
#
#   irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1))) -Version 0.1.0 -ModifyPath
#
# Downloads the release archive, checks it against the release's SHA256SUMS, and puts bitx.exe in
# %LOCALAPPDATA%\bitx\bin. Running it again upgrades in place (a running bitx.exe is moved aside, not overwritten).
# It changes nothing else: the user PATH only with -ModifyPath, no prompts, no telemetry, and an npm install of bitx
# is left alone.
#
# Parameters (each has an environment variable, for `irm ... | iex`):
#   -Version V     a release, e.g. 0.1.0 (BITX_VERSION; default: the latest release)
#   -Dir DIR       where bitx.exe goes (BITX_INSTALL_DIR; default: %LOCALAPPDATA%\bitx\bin)
#   -ModifyPath    add DIR to the user PATH (BITX_MODIFY_PATH=1)
#   -Quiet         print errors and warnings only (BITX_QUIET=1)
# BITX_RELEASES_URL points at a mirror of https://github.com/Cocycles/bitx/releases (same layout; without GitHub's
# releases/latest redirect, the mirror's releases/latest is a file holding the version, as on https://get.bit.dev).
param(
  [string]$Version = $env:BITX_VERSION,
  [string]$Dir = $env:BITX_INSTALL_DIR,
  [switch]$ModifyPath = ($env:BITX_MODIFY_PATH -eq '1'),
  [switch]$Quiet = ($env:BITX_QUIET -eq '1')
)

# (no `exit` anywhere: under `irm | iex` it would close the user's shell; a failure throws)
function Install-Bitx {
  param([string]$Version, [string]$Dir, [bool]$ModifyPath, [bool]$Quiet)
  $ErrorActionPreference = 'Stop'
  # Windows PowerShell 5.1's progress bar slows downloads tenfold
  $ProgressPreference = 'SilentlyContinue'
  if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
  }
  function Say([string]$m) { if (-not $Quiet) { Write-Host $m } }

  $releases = if ($env:BITX_RELEASES_URL) { $env:BITX_RELEASES_URL.TrimEnd('/') } else { 'https://github.com/Cocycles/bitx/releases' }

  # --- platform -------------------------------------------------------------------------------------------------
  if ($PSVersionTable.PSVersion.Major -ge 6 -and -not $IsWindows) {
    throw 'this installer is for Windows; on macOS and Linux: curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh'
  }
  $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
  switch ($arch) {
    'AMD64' { $target = 'x86_64-pc-windows-msvc' }
    'ARM64' {
      $target = 'x86_64-pc-windows-msvc'
      Say 'Windows on Arm: installing the x64 build (it runs under Windows 11''s x64 emulation)'
    }
    default { throw "bitx has no build for Windows on $arch (builds: x64)" }
  }

  # --- version --------------------------------------------------------------------------------------------------
  $Version = "$Version".Trim()
  if ($Version.StartsWith('v')) { $Version = $Version.Substring(1) }
  if (-not $Version) {
    $landed = $null
    try {
      $r = Invoke-WebRequest -Uri "$releases/latest" -Method Head -UseBasicParsing
      # (the URL the redirect landed on: PowerShell 7 and Windows PowerShell 5.1 keep it in different places)
      if ($r.BaseResponse.PSObject.Properties['ResponseUri']) { $landed = $r.BaseResponse.ResponseUri.AbsoluteUri }
      elseif ($r.BaseResponse.PSObject.Properties['RequestMessage']) { $landed = $r.BaseResponse.RequestMessage.RequestUri.AbsoluteUri }
    } catch { $landed = $null }
    if ($landed -match '/tag/v?([^/]+)$') { $Version = $Matches[1] }
    else {
      # no redirect: a mirror (get.bit.dev), whose releases/latest is a file holding the version
      try { $Version = "$((Invoke-WebRequest -Uri "$releases/latest" -UseBasicParsing).Content)".Trim() } catch { $Version = '' }
      if ($Version -notmatch '^[0-9]+\.[0-9]') {
        throw "couldn't find the latest bitx release at $releases/latest (pre-releases are never ""latest""): pass -Version; versions: $releases"
      }
    }
  }
  if ($Version -notmatch '^[A-Za-z0-9.+-]+$') { throw "not a version: $Version" }

  if (-not $Dir) {
    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA isn''t set: pass -Dir' }
    $Dir = Join-Path $env:LOCALAPPDATA 'bitx\bin'
  }
  $Dir = [IO.Path]::GetFullPath($Dir)

  # --- download and verify --------------------------------------------------------------------------------------
  $archive = "bitx-$Version-$target.zip"
  $base = "$releases/download/v$Version"
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("bitx-install." + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    Say "installing bitx $Version ($target) into $Dir"
    try { Invoke-WebRequest -Uri "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS" -UseBasicParsing }
    catch { throw "couldn't download $base/SHA256SUMS (is $Version a bitx release? $releases)" }
    $expected = $null
    foreach ($line in Get-Content "$tmp\SHA256SUMS") {
      $parts = $line -split '\s+', 2
      if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $archive) { $expected = $parts[0].ToLowerInvariant(); break }
    }
    if (-not $expected) { throw "release $Version has no $archive (builds for this platform start with the release that ships install.ps1)" }
    try { Invoke-WebRequest -Uri "$base/$archive" -OutFile "$tmp\$archive" -UseBasicParsing }
    catch { throw "couldn't download $base/$archive" }
    $actual = (Get-FileHash -Algorithm SHA256 -Path "$tmp\$archive").Hash.ToLowerInvariant()
    if ($actual -ne $expected) { throw "checksum mismatch for ${archive}: expected $expected, got $actual (nothing installed)" }

    Expand-Archive -Path "$tmp\$archive" -DestinationPath "$tmp\x" -Force
    $new = Join-Path $tmp 'x\bitx.exe'
    if (-not (Test-Path $new)) { throw "$archive has no bitx.exe" }
    & $new --version *> $null
    if ($LASTEXITCODE -ne 0) { throw "the downloaded bitx.exe doesn't run on this machine ($arch)" }

    # --- install: a running bitx.exe can't be overwritten, but it can be renamed --------------------------------
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    $exe = Join-Path $Dir 'bitx.exe'
    Get-ChildItem -Path $Dir -Filter 'bitx.exe.old-*' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
    $previous = $null
    if (Test-Path $exe) { $previous = (& $exe --version 2>$null) }
    # the release installed before (the marker this script writes), to tell a reinstall from an upgrade
    $previousRelease = $null
    $marker = Join-Path $Dir '.bitx-install'
    if (Test-Path $marker) { $previousRelease = (Get-Content $marker | Where-Object { $_ -like 'version=*' } | Select-Object -First 1) -replace '^version=', '' }
    $staged = Join-Path $Dir "bitx.exe.tmp-$PID"
    Copy-Item -Path $new -Destination $staged -Force
    if (Test-Path $exe) {
      $old = Join-Path $Dir ("bitx.exe.old-" + [Guid]::NewGuid().ToString('N'))
      Move-Item -Path $exe -Destination $old -Force
      Remove-Item -Path $old -Force -ErrorAction SilentlyContinue
    }
    Move-Item -Path $staged -Destination $exe -Force
    # the install method, for `bitx version --verbose` (how to upgrade this copy)
    Set-Content -Path (Join-Path $Dir '.bitx-install') -Encoding ascii -Value @("method=installer", "version=$Version", "target=$target", "source=$releases")
    $now = (& $exe --version 2>$null)
    if ($previous -and $previousRelease -eq $Version -and $previous -eq $now) { Say "already up to date: $now" } elseif ($previous) { Say "upgraded: $previous -> $now" } else { Say "installed: $now" }
  } finally {
    Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
  }

  # --- PATH -----------------------------------------------------------------------------------------------------
  $norm = { param($p) "$p".Trim().TrimEnd('\').ToLowerInvariant() }
  $key = 'HKCU:\Environment'
  $userPath = (Get-Item -Path $key).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
  $inUser = @("$userPath" -split ';' | Where-Object { (& $norm ([Environment]::ExpandEnvironmentVariables($_))) -eq (& $norm $Dir) }).Count -gt 0
  $inProcess = @($env:Path -split ';' | Where-Object { (& $norm $_) -eq (& $norm $Dir) }).Count -gt 0
  if (-not $inUser) {
    if ($ModifyPath) {
      $value = if ($userPath) { "$Dir;$userPath" } else { $Dir }
      Set-ItemProperty -Path $key -Name 'Path' -Value $value -Type ExpandString
      # (setting a variable through .NET broadcasts the change: new terminals see the PATH)
      [Environment]::SetEnvironmentVariable('BITX_INSTALLER_REFRESH', '1', 'User')
      [Environment]::SetEnvironmentVariable('BITX_INSTALLER_REFRESH', $null, 'User')
      if (-not $inProcess) { $env:Path = "$Dir;$env:Path"; $inProcess = $true }
      Say "added $Dir to the user PATH: new terminals will find bitx"
    } elseif (-not $inProcess) {
      # (always printed, even with -Quiet: without it the install isn't usable)
      Write-Host "to use bitx, add $Dir to your user PATH (or rerun the installer with -ModifyPath)"
    }
  }

  # --- an npm install of bitx is left as it is; say which one a shell runs --------------------------------------
  $isNpm = {
    param($f)
    if ($f -like '*.exe') { return $false }
    try { return [bool](Select-String -Path $f -Pattern 'node_modules[\\/]@cocycles[\\/]bitx[\\/]' -Quiet) } catch { return $false }
  }
  $found = @()
  foreach ($d in ($env:Path -split ';')) {
    if (-not $d) { continue }
    foreach ($n in @('bitx.exe', 'bitx.cmd', 'bitx.ps1')) {
      $f = Join-Path $d $n
      if (Test-Path -LiteralPath $f -PathType Leaf) { $found += $f; break }
    }
  }
  $mine = Join-Path $Dir 'bitx.exe'
  if ($found.Count -gt 0) {
    $first = $found[0]
    if ((& $norm $first) -ne (& $norm $mine) -and (& $isNpm $first)) {
      Write-Warning "bitx from npm ($first) comes first on PATH and runs instead of $mine; remove it with ``npm uninstall -g @cocycles/bitx``, or put $Dir before it in PATH"
    } elseif ((& $norm $first) -eq (& $norm $mine)) {
      $npm = $found | Where-Object { (& $norm $_) -ne (& $norm $mine) -and (& $isNpm $_) } | Select-Object -First 1
      if ($npm) { Write-Warning "bitx from npm is installed too ($npm); $mine comes first on PATH and is the one that runs" }
    }
  }
}

Install-Bitx -Version $Version -Dir $Dir -ModifyPath ([bool]$ModifyPath) -Quiet ([bool]$Quiet)
