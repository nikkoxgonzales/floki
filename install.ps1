<#
.SYNOPSIS
  Installs, updates or removes Floki (Windows 10/11, x64).
.DESCRIPTION
  Finds the latest GitHub release without the REST API (no 60/hour rate
  limit), downloads the portable ZIP and SHA256SUMS.txt, checks the SHA-256,
  and installs floki.exe, flokid.exe and flk.exe for the current user.
  An existing install is updated in place and skipped when already current.

  PowerShell:
    irm https://raw.githubusercontent.com/nikkoxgonzales/floki/main/install.ps1 | iex

  With options:
    .\install.ps1 [-Version <ver>] [-Dir <dir>] [-Force] [-NoPath] [-NoLaunch]
                  [-Portable] [-ZipPath <zip>] [-Uninstall] [-WhatIf]

  Under "irm | iex" set options through environment variables instead:
  FLOKI_VERSION, FLOKI_INSTALL_DIR, FLOKI_FORCE=1, FLOKI_NO_PATH=1,
  FLOKI_NO_LAUNCH=1, FLOKI_PORTABLE=1, FLOKI_UNINSTALL=1.
.PARAMETER Version
  Install this release (for example 0.2.0) instead of the latest one.
.PARAMETER Dir
  Install folder. Default: the folder of an existing install, else %LOCALAPPDATA%\Floki.
.PARAMETER Force
  Install even when the same or a newer version is already there.
.PARAMETER NoPath
  Do not add the install folder (for flk.exe) to the user PATH.
.PARAMETER NoLaunch
  Do not start Floki after the install.
.PARAMETER Portable
  Copy the files only: no Start menu entry, no PATH change, no uninstall entry.
.PARAMETER ZipPath
  Install from a local floki-<tag>-windows-x64.zip instead of a download. A
  SHA256SUMS.txt next to it is checked when present.
.PARAMETER Uninstall
  Remove Floki: the program files, the Start menu entry, the PATH entry and
  the uninstall entry. The index and settings in %LOCALAPPDATA%\Floki stay.
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
  [string]$Version = $env:FLOKI_VERSION,
  [string]$Dir = $env:FLOKI_INSTALL_DIR,
  [switch]$Force,
  [switch]$NoPath,
  [switch]$NoLaunch,
  [switch]$Portable,
  [string]$ZipPath,
  [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if ($env:FLOKI_FORCE -eq '1') { $Force = $true }
if ($env:FLOKI_NO_PATH -eq '1') { $NoPath = $true }
if ($env:FLOKI_NO_LAUNCH -eq '1') { $NoLaunch = $true }
if ($env:FLOKI_PORTABLE -eq '1') { $Portable = $true }
if ($env:FLOKI_UNINSTALL -eq '1') { $Uninstall = $true }

$Repo = 'nikkoxgonzales/floki'
$UninstallSubKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Floki'
$DefaultDir = Join-Path $env:LOCALAPPDATA 'Floki'
$Binaries = @('floki.exe', 'flokid.exe', 'flk.exe')
$ShortcutPath = Join-Path ([Environment]::GetFolderPath('Programs')) 'Floki.lnk'
$DryRun = [bool]$WhatIfPreference

# Windows PowerShell 5.1 may default to TLS 1.0.
try {
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

function Write-Info([string]$Msg) { Write-Host "[Floki] $Msg" -ForegroundColor Cyan }
function Write-Ok([string]$Msg)   { Write-Host "[Floki] $Msg" -ForegroundColor Green }
function Write-Warn([string]$Msg) { Write-Host "[Floki] $Msg" -ForegroundColor Yellow }

# True when the step must run; under -WhatIf it prints the step and returns false.
function Confirm-Step([string]$Target, [string]$Action) {
  if ($DryRun) {
    Write-Host "What if: $Action -> $Target"
    return $false
  }
  return $true
}

# The uninstall logic is kept as text so that the install can also write it
# into the install folder as uninstall.ps1, which the uninstall entry runs.
$UninstallScript = @'
param([Parameter(Mandatory = $true)][string]$Dir, [switch]$DryRun)
$ErrorActionPreference = 'Stop'
$subKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Floki'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Floki.lnk'
$norm = $Dir.TrimEnd('\')
function Step([string]$What) {
  if ($DryRun) { Write-Host "What if: $What" }
  return -not $DryRun
}
Write-Host "[Floki] Removing Floki from $norm" -ForegroundColor Cyan
$ui = Get-Process -Name 'floki' -ErrorAction SilentlyContinue | Where-Object {
  try { $_.Path -and ((Split-Path $_.Path -Parent) -ieq $norm) } catch { $false }
}
if ($ui -and (Step "stop floki.exe ($($ui.Id -join ', '))")) { $ui | Stop-Process -Force; Start-Sleep -Milliseconds 500 }
foreach ($f in @('floki.exe', 'flokid.exe', 'flk.exe', 'floki.exe.old', 'flokid.exe.old', 'flk.exe.old', 'README.md', 'LICENSE', 'uninstall.ps1')) {
  $p = Join-Path $norm $f
  if ((Test-Path -LiteralPath $p) -and (Step "delete $p")) {
    try { Remove-Item -LiteralPath $p -Force }
    catch { Write-Host "[Floki] Could not delete $p (still running?): $($_.Exception.Message)" -ForegroundColor Yellow }
  }
}
if ((Test-Path -LiteralPath $shortcut) -and (Step "delete $shortcut")) { Remove-Item -LiteralPath $shortcut -Force }
# Raw registry value, so that entries like %USERPROFILE%\bin stay unexpanded.
$envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
$userPath = [string]$envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
$parts = @($userPath -split ';' | Where-Object { $_.Trim() -ne '' })
$kept = @($parts | Where-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ine $norm })
if ($kept.Count -ne $parts.Count -and (Step "remove $norm from the user PATH")) {
  $envKey.SetValue('Path', ($kept -join ';'), $envKey.GetValueKind('Path'))
  # A set through .NET broadcasts WM_SETTINGCHANGE, so new terminals see the change.
  [Environment]::SetEnvironmentVariable('FLOKI_INSTALL_REFRESH', '1', 'User')
  [Environment]::SetEnvironmentVariable('FLOKI_INSTALL_REFRESH', $null, 'User')
}
$envKey.Close()
foreach ($root in @('HKCU:', 'HKLM:')) {
  $key = "$root\$subKey"
  if (-not (Test-Path $key)) { continue }
  $loc = (Get-ItemProperty -Path $key -ErrorAction SilentlyContinue).InstallLocation
  if ($loc -and ($loc.TrimEnd('\') -ine $norm)) { continue }
  if (Step "delete $key") {
    try { Remove-Item -Path $key -Recurse -Force }
    catch { Write-Host "[Floki] Could not delete $key (run as administrator): $($_.Exception.Message)" -ForegroundColor Yellow }
  }
}
if ((Test-Path -LiteralPath $norm) -and -not (Get-ChildItem -LiteralPath $norm -Force | Select-Object -First 1) -and (Step "delete empty folder $norm")) {
  Remove-Item -LiteralPath $norm -Force
}
if (Test-Path -LiteralPath (Join-Path $norm 'index.bin')) {
  Write-Host "[Floki] Kept the index and settings in $norm. Delete that folder to remove them." -ForegroundColor Yellow
}
$pf = Join-Path $env:ProgramFiles 'Floki\flokid.exe'
if (Test-Path -LiteralPath $pf) {
  Write-Host "[Floki] The sign-in indexer is still installed in $(Split-Path $pf -Parent). To remove it, run 'flokid uninstall' from an elevated shell, then delete that folder." -ForegroundColor Yellow
}
if (-not $DryRun) { Write-Host '[Floki] Floki is uninstalled.' -ForegroundColor Green }
'@

function Parse-SemVer([string]$Raw) {
  if (-not $Raw) { return $null }
  $clean = $Raw.Trim().TrimStart('v', 'V')
  if ($clean -match '^(\d+)\.(\d+)\.(\d+)') {
    return [version]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
  }
  return $null
}

# The existing install: -Dir when given, else the uninstall entry (HKCU, then
# HKLM), else the default folder. Returns $null when floki.exe is not there.
function Find-ExistingInstall([string]$PreferredDir) {
  $candidates = New-Object System.Collections.Generic.List[object]
  if ($PreferredDir) {
    $candidates.Add([pscustomobject]@{ Dir = $PreferredDir.TrimEnd('\'); Root = $null })
  } else {
    foreach ($root in @('HKCU:', 'HKLM:')) {
      $key = "$root\$UninstallSubKey"
      if (Test-Path $key) {
        $loc = (Get-ItemProperty -Path $key -ErrorAction SilentlyContinue).InstallLocation
        if ($loc) { $candidates.Add([pscustomobject]@{ Dir = $loc.TrimEnd('\'); Root = $root }) }
      }
    }
    $candidates.Add([pscustomobject]@{ Dir = $DefaultDir; Root = $null })
  }
  foreach ($c in $candidates) {
    $exe = Join-Path $c.Dir 'floki.exe'
    if (Test-Path -LiteralPath $exe) {
      $vi = (Get-Item -LiteralPath $exe).VersionInfo
      $raw = if ($vi.ProductVersion) { $vi.ProductVersion } else { $vi.FileVersion }
      return [pscustomobject]@{ Dir = $c.Dir; Root = $c.Root; Version = (Parse-SemVer $raw) }
    }
  }
  return $null
}

function Resolve-TargetTag([string]$RequestedVersion) {
  if ($RequestedVersion) {
    return 'v' + $RequestedVersion.Trim().TrimStart('v', 'V')
  }
  # Read the tag from the /releases/latest redirect. The REST API would cost
  # one of the 60 requests per hour that GitHub gives each IP address.
  $latestUrl = "https://github.com/$Repo/releases/latest"
  $req = [System.Net.HttpWebRequest]::Create($latestUrl)
  $req.Method = 'HEAD'
  $req.AllowAutoRedirect = $false
  $req.UserAgent = 'Floki-Installer/1.0'
  $resp = $null
  $loc = $null
  try {
    $resp = $req.GetResponse()
    $loc = $resp.Headers['Location']
  } catch [System.Net.WebException] {
    if ($_.Exception.Response) { $loc = $_.Exception.Response.Headers['Location'] } else { throw }
  } finally {
    if ($resp) { $resp.Close() }
  }
  if ($loc -and $loc -match '/releases/tag/([^/?#]+)') {
    return [Uri]::UnescapeDataString($Matches[1])
  }
  throw "Could not find the latest release at $latestUrl. Is a release published?"
}

function Get-ExpectedHash([string]$SumsPath, [string]$AssetName) {
  foreach ($line in (Get-Content -LiteralPath $SumsPath)) {
    if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
      if ((Split-Path $Matches[2].Trim() -Leaf) -ieq $AssetName) {
        return $Matches[1].ToUpperInvariant()
      }
    }
  }
  return $null
}

function Test-IsAdmin {
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  return ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# ---------------------------------------------------------------- uninstall
if ($Uninstall) {
  $existing = Find-ExistingInstall $Dir
  $target = if ($existing) { $existing.Dir } elseif ($Dir) { $Dir.TrimEnd('\') } else { $null }
  if (-not $target) {
    Write-Warn 'No Floki install found. Pass -Dir <folder> to name it.'
    return
  }
  & ([ScriptBlock]::Create($UninstallScript)) -Dir $target -DryRun:$DryRun
  return
}

# ------------------------------------------------------------------ install
$existing = Find-ExistingInstall $Dir

if ($ZipPath) {
  $ZipPath = (Resolve-Path -LiteralPath $ZipPath).Path
  $assetName = Split-Path $ZipPath -Leaf
  if ($assetName -notmatch '^floki-(v.+)-windows-x64\.zip$') {
    throw "The ZIP name must be floki-<tag>-windows-x64.zip (got $assetName)."
  }
  $tag = $Matches[1]
} else {
  Write-Info 'Checking the latest release...'
  $tag = Resolve-TargetTag $Version
  $assetName = "floki-$tag-windows-x64.zip"
}
$targetVer = Parse-SemVer $tag
if (-not $targetVer) { throw "Could not read a version from the tag '$tag'." }

if ($existing -and $existing.Version -and -not $Force) {
  if ($existing.Version -ge $targetVer) {
    Write-Ok "Floki v$($existing.Version) is already up to date in $($existing.Dir). Use -Force to install again."
    return
  }
  Write-Info "Updating Floki v$($existing.Version) -> v$targetVer..."
} elseif ($existing) {
  Write-Info "Reinstalling Floki v$targetVer..."
} else {
  Write-Info "Installing Floki v$targetVer..."
}

$targetDir = if ($Dir) { $Dir.TrimEnd('\') } elseif ($existing) { $existing.Dir } else { $DefaultDir }
# An install that an administrator registered for all users must be updated by an administrator.
$regRoot = if ($existing -and $existing.Root -eq 'HKLM:') { 'HKLM:' } else { 'HKCU:' }
if ($regRoot -eq 'HKLM:' -and -not $Portable -and -not (Test-IsAdmin)) {
  throw "Floki is installed for all users in $targetDir. Run this installer from an elevated shell to update it."
}

$tmpDir = Join-Path ([IO.Path]::GetTempPath()) ('floki-install-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $tmpDir -Force -WhatIf:$false | Out-Null

try {
  # ---- download and verify
  if ($ZipPath) {
    $zip = $ZipPath
    $sums = Join-Path (Split-Path $ZipPath -Parent) 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $sums)) { $sums = $null }
  } else {
    $baseUrl = "https://github.com/$Repo/releases/download/$tag"
    $zip = Join-Path $tmpDir $assetName
    Write-Info "Downloading $assetName..."
    Invoke-WebRequest -Uri "$baseUrl/$assetName" -OutFile $zip -UseBasicParsing
    $sums = Join-Path $tmpDir 'SHA256SUMS.txt'
    Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sums -UseBasicParsing
  }
  if ($sums) {
    $expected = Get-ExpectedHash $sums $assetName
    if (-not $expected) { throw "SHA256SUMS.txt has no entry for $assetName." }
    # .NET, not Get-FileHash: in Windows PowerShell 5.1 that is a script
    # function that obeys -WhatIf and then returns nothing.
    $stream = [IO.File]::OpenRead((Resolve-Path -LiteralPath $zip).ProviderPath)
    try { $actual = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($stream)) -replace '-', '' }
    finally { $stream.Dispose() }
    if ($actual -ne $expected) { throw "SHA-256 mismatch for $assetName (expected $expected, got $actual)." }
    Write-Info 'SHA-256 verified.'
  } else {
    Write-Warn "No SHA256SUMS.txt next to $assetName; the checksum is not verified."
  }

  $extract = Join-Path $tmpDir 'extract'
  Expand-Archive -LiteralPath $zip -DestinationPath $extract -Force -WhatIf:$false
  $src = @{}
  foreach ($b in ($Binaries + @('README.md', 'LICENSE'))) {
    $f = Get-ChildItem -LiteralPath $extract -Filter $b -Recurse -File | Select-Object -First 1
    if ($f) { $src[$b] = $f.FullName }
    elseif ($Binaries -contains $b) { throw "$b is missing from $assetName." }
  }

  # ---- stop the window of the old version
  $relaunch = $false
  $running = Get-Process -Name 'floki' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -and ((Split-Path $_.Path -Parent) -ieq $targetDir) } catch { $false }
  }
  if ($running -and (Confirm-Step $targetDir "stop the running floki.exe ($($running.Id -join ', '))")) {
    Write-Info 'Closing the running Floki window...'
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 500
    $relaunch = $true
  }
  $daemonHere = Get-Process -Name 'flokid' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -and ((Split-Path $_.Path -Parent) -ieq $targetDir) } catch { $false }
  }
  if ($daemonHere -and (Confirm-Step $targetDir 'stop the indexer that runs from the install folder')) {
    Write-Info 'Stopping the indexer (it saves the index first)...'
    $flk = Join-Path $targetDir 'flk.exe'
    if (Test-Path -LiteralPath $flk) { & $flk shutdown 2>$null | Out-Null }
    Start-Sleep -Seconds 2
    $daemonHere | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue
  }

  # ---- copy the files
  if (Confirm-Step $targetDir "install $($src.Keys -join ', ')") {
    New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
    foreach ($name in $src.Keys) {
      $dst = Join-Path $targetDir $name
      $old = "$dst.old"
      Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
      if (Test-Path -LiteralPath $dst) {
        # Windows lets a running EXE be renamed but not replaced. The rename
        # covers an elevated indexer that this shell cannot stop.
        try { Remove-Item -LiteralPath $dst -Force } catch { Rename-Item -LiteralPath $dst -NewName (Split-Path $old -Leaf) -Force }
      }
      Copy-Item -LiteralPath $src[$name] -Destination $dst -Force
    }
  }

  if (-not $Portable) {
    # ---- uninstall script, Start menu, PATH, Apps & features
    $uninstallPs1 = Join-Path $targetDir 'uninstall.ps1'
    if (Confirm-Step $uninstallPs1 'write the uninstall script') {
      Set-Content -LiteralPath $uninstallPs1 -Value $UninstallScript -Encoding UTF8
    }

    $floki = Join-Path $targetDir 'floki.exe'
    if (Confirm-Step $ShortcutPath 'create the Start menu shortcut') {
      $shell = New-Object -ComObject WScript.Shell
      $lnk = $shell.CreateShortcut($ShortcutPath)
      $lnk.TargetPath = $floki
      $lnk.WorkingDirectory = $targetDir
      $lnk.IconLocation = "$floki,0"
      $lnk.Description = 'Instant file-name search'
      $lnk.Save()
    }

    if (-not $NoPath) {
      # Raw registry value, so that entries like %USERPROFILE%\bin stay unexpanded.
      $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
      $userPath = [string]$envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
      $parts = @($userPath -split ';' | Where-Object { $_.Trim() -ne '' })
      $present = @($parts | Where-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ieq $targetDir }).Count -gt 0
      if (-not $present -and (Confirm-Step 'user PATH' "add $targetDir")) {
        $kind = if ($userPath) { $envKey.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        $envKey.SetValue('Path', ((@($parts) + $targetDir) -join ';'), $kind)
        # A set through .NET broadcasts WM_SETTINGCHANGE, so new terminals see the change.
        [Environment]::SetEnvironmentVariable('FLOKI_INSTALL_REFRESH', '1', 'User')
        [Environment]::SetEnvironmentVariable('FLOKI_INSTALL_REFRESH', $null, 'User')
        $env:Path = "$env:Path;$targetDir"
        Write-Info "Added $targetDir to the user PATH (open a new terminal to use flk)."
      }
      $envKey.Close()
    }

    $key = "$regRoot\$UninstallSubKey"
    if (Confirm-Step $key 'write the uninstall entry') {
      $sizeKb = [int]((Get-ChildItem -LiteralPath $targetDir -File | Where-Object { $Binaries -contains $_.Name } | Measure-Object Length -Sum).Sum / 1KB)
      $psExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
      $cmd = '"{0}" -NoProfile -ExecutionPolicy Bypass -File "{1}" -Dir "{2}"' -f $psExe, $uninstallPs1, $targetDir
      New-Item -Path $key -Force | Out-Null
      $values = @{
        DisplayName          = 'Floki'
        DisplayVersion       = $targetVer.ToString()
        DisplayIcon          = "$floki,0"
        Publisher            = 'Nikko Gonzales'
        URLInfoAbout         = "https://github.com/$Repo"
        InstallLocation      = $targetDir
        UninstallString      = $cmd
        QuietUninstallString = $cmd
      }
      foreach ($k in $values.Keys) { New-ItemProperty -Path $key -Name $k -Value $values[$k] -PropertyType String -Force | Out-Null }
      foreach ($k in @('NoModify', 'NoRepair')) { New-ItemProperty -Path $key -Name $k -Value 1 -PropertyType DWord -Force | Out-Null }
      New-ItemProperty -Path $key -Name 'EstimatedSize' -Value $sizeKb -PropertyType DWord -Force | Out-Null
    }
  }

  # A copy that "flokid install" put in Program Files does not change here.
  $pf = Join-Path $env:ProgramFiles 'Floki\flokid.exe'
  if ((Test-Path -LiteralPath $pf) -and ($pf -ine (Join-Path $targetDir 'flokid.exe'))) {
    $pfVer = Parse-SemVer ((Get-Item -LiteralPath $pf).VersionInfo.ProductVersion)
    if (-not $pfVer -or $pfVer -lt $targetVer) {
      Write-Warn "The sign-in indexer in $(Split-Path $pf -Parent) is older. To update it, run '$(Join-Path $targetDir 'flokid.exe') install' from an elevated shell."
    }
  }

  if ($DryRun) { Write-Info 'Dry run: nothing changed.'; return }
  Write-Ok "Floki v$targetVer is installed in $targetDir."
  if (-not $NoLaunch) {
    Start-Process -FilePath (Join-Path $targetDir 'floki.exe') -WorkingDirectory $targetDir
    if ($relaunch) { Write-Info 'Restarted Floki.' } else { Write-Info 'Started Floki. Press Ctrl+Alt+Space to search.' }
  }
} finally {
  Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue -WhatIf:$false
}
