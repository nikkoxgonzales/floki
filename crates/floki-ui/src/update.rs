//! Update check and the one-click in-app updater.
//!
//! The check resolves the latest release tag from the redirect of
//! `https://github.com/<repo>/releases/latest` (HEAD, then GET), which has no
//! rate limit, and falls back to the GitHub REST API. The automatic check
//! runs once per [`COOLDOWN_SECS`] on a background thread; inside the
//! cooldown it answers from the last result in `%LOCALAPPDATA%\\Floki\\update-check.txt`
//! with no network. `FLOKI_FORCE_UPDATE_VERSION=9.9.9` makes every check
//! report that version, for visual QA, with no network.
//!
//! "Update now" downloads `floki-v<ver>-windows-x64.zip`, checks it against
//! `SHA256SUMS.txt` (`release.rs`), puts the programs in a staging folder in
//! `%TEMP%`, and starts a PowerShell script (a `.cmd` script when no
//! PowerShell starts) that waits for this window to close, waits for
//! `flokid.exe` of the folder to stop, swaps the files in place (rolls back
//! on error), updates `DisplayVersion` of an install, and starts Floki again.
//! The same steps serve an install and a portable folder. A folder that this
//! user cannot write (an all-users install) runs the script elevated.

use crate::release::{self, bare, current};
use std::path::{Path, PathBuf};

/// The automatic check runs at most this often.
pub const COOLDOWN_SECS: u64 = 12 * 3600;
/// The automatic check waits this long after start (search comes first).
pub const AUTO_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// "0.2.0" (no "v").
    pub version: String,
    /// The release page (always a GitHub address of this repository).
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    Available(Release),
    Failed(String),
}

/// `FLOKI_FORCE_UPDATE_VERSION`, when it holds a valid version.
pub fn forced_version() -> Option<String> {
    let v = std::env::var("FLOKI_FORCE_UPDATE_VERSION").ok()?;
    let v = bare(&v);
    release::is_valid_tag(v).then(|| v.to_string())
}

/// Is release tag `latest` ("v1.2.3") newer than `current` ("1.2.0")?
/// A pre-release suffix counts as its base version.
pub fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        let core = bare(v).split(['-', '+']).next().unwrap_or("");
        core.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    let (mut a, mut b) = (parts(latest), parts(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

/// The tag in a `Location` header of `/<repo>/releases/latest`: an
/// absolute `https://github.com/...` URL or a `/<repo>/releases/tag/<tag>`
/// path. None for any other address.
pub fn parse_redirect_location(location: &str, repo: &str) -> Option<String> {
    let loc = location.trim();
    if loc
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | ' '))
    {
        return None;
    }
    let path = match loc.strip_prefix("https://github.com/") {
        Some(rest) => rest,
        None => {
            let rest = loc.strip_prefix('/')?;
            // "//host/..." is another host.
            if rest.starts_with('/') {
                return None;
            }
            rest
        }
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let (path_repo, tag) = path.split_once("/releases/tag/")?;
    (path_repo.eq_ignore_ascii_case(repo) && release::is_valid_tag(tag)).then(|| tag.to_string())
}

/// The first `"key": "value"` string of a JSON text (GitHub's release
/// object). Not a general JSON parser.
pub fn json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let rest = &json[json.find(&needle)? + needle.len()..];
    let rest = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(
                        char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{fffd}'),
                    );
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// The latest release tag of this repository.
#[cfg(windows)]
pub fn latest_tag() -> Result<String, String> {
    use release::http;
    let url = format!("{}/releases/latest", release::REPO_URL);
    for method in ["HEAD", "GET"] {
        if let Ok(r) = http::request(method, &url, false, None, 0) {
            if matches!(r.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(tag) = r
                    .location
                    .as_deref()
                    .and_then(|l| parse_redirect_location(l, release::REPO))
                {
                    return Ok(tag);
                }
            }
        }
    }
    let api = format!(
        "https://api.github.com/repos/{}/releases/latest",
        release::REPO
    );
    let r = http::request(
        "GET",
        &api,
        true,
        Some("application/vnd.github+json"),
        4 << 20,
    )?;
    match r.status {
        200 => json_string(&String::from_utf8_lossy(&r.body), "tag_name")
            .filter(|t| release::is_valid_tag(t))
            .ok_or_else(|| "GitHub's reply had no release version.".to_string()),
        404 => Err("No release has been published yet.".into()),
        403 | 429 => Err("GitHub is limiting requests right now. Try again later.".into()),
        s => Err(format!("GitHub answered HTTP {s}.")),
    }
}

/// `update-check.txt`: `<unix seconds of the last check>\n<latest tag>\n`.
pub fn parse_state(text: &str) -> Option<(u64, String)> {
    let mut lines = text.lines();
    let secs = lines.next()?.trim().parse().ok()?;
    let tag = lines.next().unwrap_or("").trim();
    Some((
        secs,
        if release::is_valid_tag(tag) {
            tag.to_string()
        } else {
            String::new()
        },
    ))
}

pub fn format_state(secs: u64, tag: &str) -> String {
    format!("{secs}\n{tag}\n")
}

/// Is an automatic check due? Also after a clock change backwards.
pub fn auto_check_due(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|l| now < l || now - l >= COOLDOWN_SECS)
}

#[cfg(windows)]
fn state_path() -> Option<PathBuf> {
    Some(
        dirs::data_local_dir()?
            .join("Floki")
            .join("update-check.txt"),
    )
}

#[cfg(windows)]
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn outcome_for(tag: &str) -> Outcome {
    if is_newer(tag, current()) {
        Outcome::Available(Release {
            version: bare(tag).to_string(),
            url: release::release_page(tag),
        })
    } else {
        Outcome::UpToDate
    }
}

/// One check; blocks on the network, so call it on a background thread.
/// `manual`: the user asked, so the cooldown does not apply.
#[cfg(windows)]
pub fn check(manual: bool) -> Outcome {
    if let Some(v) = forced_version() {
        return Outcome::Available(Release {
            version: v,
            url: release::releases_page(),
        });
    }
    let now = unix_now();
    let path = state_path();
    let state = path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| parse_state(&t));
    if !manual && !auto_check_due(state.as_ref().map(|s| s.0), now) {
        return state.map_or(Outcome::UpToDate, |(_, tag)| outcome_for(&tag));
    }
    let result = latest_tag();
    // A failed check also waits for the cooldown: an offline PC does not
    // try again at each start. The last known tag stays.
    let tag = match &result {
        Ok(t) => t.clone(),
        Err(_) => state.map(|s| s.1).unwrap_or_default(),
    };
    if let Some(p) = &path {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, format_state(now, &tag));
    }
    match result {
        Ok(t) => outcome_for(&t),
        Err(e) => Outcome::Failed(e),
    }
}

#[cfg(not(windows))]
pub fn check(_manual: bool) -> Outcome {
    Outcome::Failed("Floki is Windows-only.".into())
}

// ---------------------------------------------------------------- updater

/// What the updater scripts need.
#[derive(Debug, Clone)]
pub struct UpdaterPlan {
    pub pid: u32,
    pub version: String,
    /// The folder of the running floki.exe (install or portable).
    pub target_dir: PathBuf,
    /// The running floki.exe (it can have another name in a portable folder).
    pub exe_path: PathBuf,
    /// The checked files, by their release names.
    pub staging_dir: PathBuf,
    pub files: Vec<String>,
    pub release_page: String,
    pub ps1_path: PathBuf,
    pub cmd_path: PathBuf,
}

/// A PowerShell single-quoted literal.
pub fn ps_quote(s: &str) -> String {
    format!(
        "'{}'",
        s.replace(['\r', '\n', '\0'], "").replace('\'', "''")
    )
}

/// A value for `set "VAR=..."` in a .cmd script.
pub fn cmd_value(s: &str) -> String {
    s.replace(['\r', '\n', '\0', '"'], "").replace('%', "%%")
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The self-contained PowerShell updater.
pub fn build_ps1_script(plan: &UpdaterPlan) -> String {
    let files = plan
        .files
        .iter()
        .map(|f| ps_quote(f))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"# Floki updater: replaces the programs in one folder, then starts Floki.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$TargetPid   = {pid}
$Version     = {ver}
$TargetDir   = {dir}
$ExePath     = {exe}
$Staging     = {staging}
$ReleasePage = {page}
$CmdScript   = {cmd}
$Files       = @({files})

$Host.UI.RawUI.WindowTitle = "Floki updater v$Version"
function Say([string]$Msg) {{ Write-Host "[Floki] $Msg" -ForegroundColor Cyan }}

$replaced = New-Object System.Collections.ArrayList
$code = 0
try {{
  Say "Updating Floki in $TargetDir to v$Version..."
  Say "Waiting for Floki (PID $TargetPid) to close..."
  $deadline = (Get-Date).AddSeconds(30)
  while ((Get-Process -Id $TargetPid -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) {{
    Start-Sleep -Milliseconds 250
  }}
  if (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue) {{
    throw "Floki (PID $TargetPid) did not close."
  }}

  # Floki asked the indexer to stop. Give it 10 s, then stop it.
  $flokid = Join-Path $TargetDir 'flokid.exe'
  $deadline = (Get-Date).AddSeconds(10)
  while ((Get-Date) -lt $deadline) {{
    $running = @(Get-Process -Name flokid -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -and ($_.Path -ieq $flokid) }})
    if ($running.Count -eq 0) {{ break }}
    Start-Sleep -Milliseconds 250
  }}
  Get-Process -Name flokid -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -and ($_.Path -ieq $flokid) }} | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 300

  foreach ($name in $Files) {{
    $src = Join-Path $Staging $name
    $dst = if ($name -ieq 'floki.exe') {{ $ExePath }} else {{ Join-Path $TargetDir $name }}
    $old = "$dst.old"
    for ($i = 1; $i -le 20; $i++) {{
      try {{
        if (Test-Path -LiteralPath $old) {{ Remove-Item -LiteralPath $old -Force }}
        if (Test-Path -LiteralPath $dst) {{
          Move-Item -LiteralPath $dst -Destination $old -Force
          [void]$replaced.Add(@($dst, $old))
        }}
        break
      }} catch {{
        if ($i -eq 20) {{ throw "Could not replace ${{dst}}: $($_.Exception.Message)" }}
        Start-Sleep -Milliseconds 300
      }}
    }}
    Copy-Item -LiteralPath $src -Destination $dst -Force
    Say "Updated $name"
  }}
  foreach ($r in $replaced) {{ Remove-Item -LiteralPath $r[1] -Force -ErrorAction SilentlyContinue }}

  # Add or Remove Programs shows the new version.
  foreach ($root in @('HKCU:', 'HKLM:')) {{
    $key = "$root\Software\Microsoft\Windows\CurrentVersion\Uninstall\Floki"
    try {{
      $loc = (Get-ItemProperty -LiteralPath $key -Name InstallLocation -ErrorAction Stop).InstallLocation
      if ($loc.TrimEnd('\') -ieq $TargetDir.TrimEnd('\')) {{
        Set-ItemProperty -LiteralPath $key -Name DisplayVersion -Value $Version -ErrorAction Stop
      }}
    }} catch {{}}
  }}

  Say "Floki v$Version is ready. Starting Floki..."
  # Through Explorer: Floki starts without the rights of an elevated updater.
  Start-Process -FilePath (Join-Path $env:WINDIR 'explorer.exe') -ArgumentList ('"' + $ExePath + '"')
}} catch {{
  Write-Host "[Floki] ERROR: $($_.Exception.Message)" -ForegroundColor Red
  foreach ($r in $replaced) {{
    if (Test-Path -LiteralPath $r[1]) {{
      try {{
        if (Test-Path -LiteralPath $r[0]) {{ Remove-Item -LiteralPath $r[0] -Force }}
        Move-Item -LiteralPath $r[1] -Destination $r[0] -Force
      }} catch {{}}
    }}
  }}
  Write-Host "[Floki] The previous version stays. Opening the releases page..." -ForegroundColor Yellow
  try {{ Start-Process -FilePath $ReleasePage }} catch {{}}
  Start-Sleep -Seconds 8
  $code = 1
}} finally {{
  Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $CmdScript -Force -ErrorAction SilentlyContinue
  if ($PSCommandPath) {{ Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue }}
}}
exit $code
"#,
        pid = plan.pid,
        ver = ps_quote(&plan.version),
        dir = ps_quote(&lossy(&plan.target_dir)),
        exe = ps_quote(&lossy(&plan.exe_path)),
        staging = ps_quote(&lossy(&plan.staging_dir)),
        page = ps_quote(&plan.release_page),
        cmd = ps_quote(&lossy(&plan.cmd_path)),
    )
}

/// Where a release file goes in the .cmd script.
fn cmd_target(file: &str) -> String {
    if file.eq_ignore_ascii_case("floki.exe") {
        "%EXE_PATH%".to_string()
    } else {
        format!("%TARGET_DIR%\\{}", cmd_value(file))
    }
}

/// The `cmd.exe` fallback: the same steps without PowerShell.
pub fn build_cmd_script(plan: &UpdaterPlan) -> String {
    let swaps: String = plan
        .files
        .iter()
        .map(|f| {
            format!(
                "call :swap \"%STAGING%\\{}\" \"{}\" || goto :fail\r\n",
                cmd_value(f),
                cmd_target(f)
            )
        })
        .collect();
    let olds: String = plan
        .files
        .iter()
        .map(|f| {
            format!(
                "if exist \"{0}.old\" del /f /q \"{0}.old\" >nul 2>&1\r\n",
                cmd_target(f)
            )
        })
        .collect();
    format!(
        "@echo off\r\n\
setlocal EnableExtensions\r\n\
title Floki updater v{ver}\r\n\
set \"TARGET_PID={pid}\"\r\n\
set \"TARGET_DIR={dir}\"\r\n\
set \"EXE_PATH={exe}\"\r\n\
set \"STAGING={staging}\"\r\n\
set \"RELEASE_PAGE={page}\"\r\n\
set \"PS1_PATH={ps1}\"\r\n\
set \"RC=0\"\r\n\
echo [Floki] Updating Floki in %TARGET_DIR% to v{ver}...\r\n\
set /a TRIES=0\r\n\
:wait\r\n\
tasklist /FI \"PID eq %TARGET_PID%\" 2>nul | findstr /R /C:\" %TARGET_PID% \" >nul\r\n\
if errorlevel 1 goto :waited\r\n\
set /a TRIES+=1\r\n\
if %TRIES% GEQ 30 goto :fail\r\n\
timeout /t 1 /nobreak >nul\r\n\
goto :wait\r\n\
:waited\r\n\
timeout /t 2 /nobreak >nul\r\n\
{swaps}\
{olds}\
echo [Floki] Floki v{ver} is ready. Starting Floki...\r\n\
start \"\" \"%WINDIR%\\explorer.exe\" \"%EXE_PATH%\"\r\n\
goto :cleanup\r\n\
\r\n\
:swap\r\n\
set /a SWAP_TRIES=0\r\n\
:swap_retry\r\n\
if exist \"%~2.old\" del /f /q \"%~2.old\" >nul 2>&1\r\n\
if not exist \"%~2\" goto :swap_copy\r\n\
move /y \"%~2\" \"%~2.old\" >nul 2>&1 && goto :swap_copy\r\n\
set /a SWAP_TRIES+=1\r\n\
if %SWAP_TRIES% GEQ 20 exit /b 1\r\n\
timeout /t 1 /nobreak >nul\r\n\
goto :swap_retry\r\n\
:swap_copy\r\n\
copy /y \"%~1\" \"%~2\" >nul 2>&1 && exit /b 0\r\n\
if exist \"%~2.old\" move /y \"%~2.old\" \"%~2\" >nul 2>&1\r\n\
exit /b 1\r\n\
\r\n\
:fail\r\n\
echo [Floki] ERROR: the update failed. The previous version stays. Opening the releases page...\r\n\
start \"\" \"%RELEASE_PAGE%\"\r\n\
timeout /t 8 /nobreak >nul\r\n\
set \"RC=1\"\r\n\
:cleanup\r\n\
if exist \"%STAGING%\" rmdir /s /q \"%STAGING%\" >nul 2>&1\r\n\
if exist \"%PS1_PATH%\" del /f /q \"%PS1_PATH%\" >nul 2>&1\r\n\
(goto) 2>nul & del /f /q \"%~f0\" >nul 2>&1 & exit /b %RC%\r\n",
        ver = cmd_value(&plan.version),
        pid = plan.pid,
        dir = cmd_value(&lossy(&plan.target_dir)),
        exe = cmd_value(&lossy(&plan.exe_path)),
        staging = cmd_value(&lossy(&plan.staging_dir)),
        page = cmd_value(&plan.release_page),
        ps1 = cmd_value(&lossy(&plan.ps1_path)),
    )
}

/// True when this process can create files in `dir`.
#[cfg(windows)]
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".floki-write-test-{}", std::process::id()));
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Downloads and checks the release, stages it, writes the scripts and
/// starts the updater. Ok: the updater runs and waits for this process, so
/// the caller must close Floki now. Blocks on the network.
#[cfg(windows)]
pub fn start_update(release: &Release) -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let target_dir = exe_path
        .parent()
        .ok_or("Floki's folder is unknown.")?
        .to_path_buf();
    let files = release::fetch(&release.version, &release::BINARIES, &release::DOCS)?;
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = std::env::temp_dir();
    let staging_dir = temp.join(format!("floki-update-{pid}-{nanos:x}"));
    std::fs::create_dir_all(&staging_dir).map_err(|e| format!("{}: {e}", staging_dir.display()))?;
    for (name, bytes) in &files {
        let p = staging_dir.join(name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let plan = UpdaterPlan {
        pid,
        version: bare(&release.version).to_string(),
        target_dir: target_dir.clone(),
        exe_path,
        staging_dir: staging_dir.clone(),
        files: files.into_iter().map(|(n, _)| n).collect(),
        release_page: if release::is_trusted_url(&release.url) {
            release.url.clone()
        } else {
            release::releases_page()
        },
        ps1_path: temp.join(format!("floki-update-{pid}.ps1")),
        cmd_path: temp.join(format!("floki-update-{pid}.cmd")),
    };
    // The BOM makes Windows PowerShell 5 read a non-ASCII path right.
    let wrote_ps1 = std::fs::write(
        &plan.ps1_path,
        format!("\u{FEFF}{}", build_ps1_script(&plan)),
    )
    .is_ok();
    let wrote_cmd = std::fs::write(&plan.cmd_path, build_cmd_script(&plan)).is_ok();
    let started = launch(&plan, wrote_ps1, wrote_cmd, !writable(&target_dir));
    match &started {
        // flokid.exe of this folder must stop before the swap; the new
        // window starts it again.
        Ok(()) => crate::setup::shutdown_indexer_in(&target_dir),
        Err(_) => {
            let _ = std::fs::remove_dir_all(&staging_dir);
            let _ = std::fs::remove_file(&plan.ps1_path);
            let _ = std::fs::remove_file(&plan.cmd_path);
        }
    }
    started
}

#[cfg(not(windows))]
pub fn start_update(_release: &Release) -> Result<(), String> {
    Err("Floki is Windows-only.".into())
}

/// pwsh, then Windows PowerShell, then cmd. `elevate`: through the UAC
/// prompt (the folder needs administrator rights).
#[cfg(windows)]
fn launch(plan: &UpdaterPlan, ps1: bool, cmd: bool, elevate: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    const DECLINED: &str = "Administrator permission was declined. Nothing was changed.";
    let ps1_path = lossy(&plan.ps1_path);
    let cmd_path = lossy(&plan.cmd_path);
    let ps_args = [
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        ps1_path.as_str(),
    ];
    if elevate {
        let quoted = |args: &[&str]| {
            args.iter()
                .map(|a| crate::setup::quote_arg(a))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut last = String::from("No updater script could be written.");
        let tries = [
            (ps1, "powershell.exe", quoted(&ps_args)),
            (cmd, "cmd.exe", quoted(&["/c", cmd_path.as_str()])),
        ];
        for (written, program, args) in tries {
            if !written {
                continue;
            }
            match crate::setup::shell_runas(program, &args) {
                Ok(()) => return Ok(()),
                Err(e) if e.raw_os_error() == Some(1223) => return Err(DECLINED.into()),
                Err(e) => last = e.to_string(),
            }
        }
        return Err(format!("The updater did not start: {last}"));
    }
    let spawn = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .is_ok()
    };
    if ps1 && (spawn("pwsh.exe", &ps_args) || spawn("powershell.exe", &ps_args)) {
        return Ok(());
    }
    if cmd && spawn("cmd.exe", &["/c", cmd_path.as_str()]) {
        return Ok(());
    }
    Err("The updater did not start (no PowerShell and no cmd.exe).".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions_compare_numerically() {
        assert!(is_newer("v0.2.0", "0.1.5"));
        assert!(is_newer("v0.10.0", "0.9.0"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.1.5", "0.1.5"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("v0.1.4", "0.1.5"));
        assert!(!is_newer("v0.1.5-beta", "0.1.5"));
    }

    #[test]
    fn redirect_location_gives_only_our_tags() {
        let repo = release::REPO;
        assert_eq!(
            parse_redirect_location(
                "https://github.com/nikkoxgonzales/floki/releases/tag/v0.2.0",
                repo
            )
            .as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(
            parse_redirect_location("/NikkoXGonzales/Floki/releases/tag/v1.2.3?x=1#y", repo)
                .as_deref(),
            Some("v1.2.3")
        );
        for bad in [
            "",
            "https://github.com/nikkoxgonzales/floki/releases",
            "https://github.com/nikkoxgonzales/floki/releases/tag/",
            "https://github.com.evil.example/nikkoxgonzales/floki/releases/tag/v1.0.0",
            "//evil.example/nikkoxgonzales/floki/releases/tag/v1.0.0",
            "https://github.com/other/floki/releases/tag/v1.0.0",
            "https://github.com/nikkoxgonzales/floki/releases/tag/v1.0.0;calc",
            "https://github.com/nikkoxgonzales/floki/releases/tag/..",
        ] {
            assert_eq!(parse_redirect_location(bad, repo), None, "{bad}");
        }
    }

    #[test]
    fn json_string_reads_the_release_object() {
        let j = r#"{"html_url":"https://github.com/a/b/releases/tag/v1.2.0","tag_name" : "v1.2.0","name":"Say \"hi\"\u00e9"}"#;
        assert_eq!(json_string(j, "tag_name").as_deref(), Some("v1.2.0"));
        assert_eq!(json_string(j, "name").as_deref(), Some("Say \"hi\"\u{e9}"));
        assert_eq!(json_string(j, "missing"), None);
    }

    #[test]
    fn cooldown_spaces_automatic_checks() {
        assert!(auto_check_due(None, 100));
        assert!(!auto_check_due(Some(1000), 1000 + COOLDOWN_SECS - 1));
        assert!(auto_check_due(Some(1000), 1000 + COOLDOWN_SECS));
        // A clock set back does not stop checks forever.
        assert!(auto_check_due(Some(5000), 4000));
    }

    #[test]
    fn state_file_round_trips_and_drops_a_bad_tag() {
        assert_eq!(
            parse_state(&format_state(42, "v0.2.0")),
            Some((42, "v0.2.0".to_string()))
        );
        assert_eq!(
            parse_state(&format_state(42, "")),
            Some((42, String::new()))
        );
        assert_eq!(parse_state("42\nv1;calc\n"), Some((42, String::new())));
        assert_eq!(parse_state("garbage"), None);
    }

    #[test]
    fn a_cached_newer_tag_is_an_available_release() {
        assert_eq!(
            outcome_for("v999.0.0"),
            Outcome::Available(Release {
                version: "999.0.0".into(),
                url: release::release_page("v999.0.0")
            })
        );
        assert_eq!(outcome_for(""), Outcome::UpToDate);
        assert_eq!(outcome_for(&format!("v{}", current())), Outcome::UpToDate);
    }

    fn tricky_plan() -> UpdaterPlan {
        let dir = PathBuf::from(r"D:\My Tools (v2)\Bob's $App & 100%");
        UpdaterPlan {
            pid: 4242,
            version: "0.2.0".into(),
            exe_path: dir.join("floki.exe"),
            target_dir: dir,
            staging_dir: PathBuf::from(r"D:\Temp\floki-update-4242-1"),
            files: vec![
                "floki.exe".into(),
                "flokid.exe".into(),
                "flk.exe".into(),
                "LICENSE".into(),
            ],
            release_page: "https://github.com/nikkoxgonzales/floki/releases/tag/v0.2.0".into(),
            ps1_path: PathBuf::from(r"D:\Temp\floki-update-4242.ps1"),
            cmd_path: PathBuf::from(r"D:\Temp\floki-update-4242.cmd"),
        }
    }

    #[test]
    fn powershell_script_quotes_paths_and_keeps_rollback() {
        assert_eq!(ps_quote("Bob's $App"), "'Bob''s $App'");
        let ps1 = build_ps1_script(&tricky_plan());
        assert!(ps1.contains(r"$TargetDir   = 'D:\My Tools (v2)\Bob''s $App & 100%'"));
        assert!(ps1.contains("$TargetPid   = 4242"));
        assert!(ps1.contains("$Files       = @('floki.exe', 'flokid.exe', 'flk.exe', 'LICENSE')"));
        assert!(ps1.contains("Move-Item -LiteralPath $r[1] -Destination $r[0] -Force"));
        assert!(ps1.contains(r"Uninstall\Floki"));
        assert!(ps1.contains("explorer.exe"));
    }

    #[test]
    fn cmd_script_escapes_percent_and_swaps_every_file() {
        assert_eq!(cmd_value("100% \"ok\""), "100%% ok");
        let cmd = build_cmd_script(&tricky_plan());
        assert!(cmd.contains(r#"set "TARGET_DIR=D:\My Tools (v2)\Bob's $App & 100%%""#));
        assert!(cmd.contains(r#"call :swap "%STAGING%\floki.exe" "%EXE_PATH%" || goto :fail"#));
        assert!(cmd.contains(
            r#"call :swap "%STAGING%\flokid.exe" "%TARGET_DIR%\flokid.exe" || goto :fail"#
        ));
        assert!(cmd.contains(r#"start "" "%RELEASE_PAGE%""#));
        assert!(!cmd.contains("EnableDelayedExpansion"));
    }

    #[test]
    fn forced_version_is_validated() {
        // One test owns the variable: tests run in parallel.
        unsafe { std::env::set_var("FLOKI_FORCE_UPDATE_VERSION", "v9.9.9") };
        assert_eq!(forced_version().as_deref(), Some("9.9.9"));
        #[cfg(windows)]
        assert!(matches!(check(false), Outcome::Available(r) if r.version == "9.9.9"));
        unsafe { std::env::set_var("FLOKI_FORCE_UPDATE_VERSION", "9.9;calc") };
        assert_eq!(forced_version(), None);
        unsafe { std::env::remove_var("FLOKI_FORCE_UPDATE_VERSION") };
    }

    /// Network: `cargo test -p floki-ui -- --ignored latest_tag`.
    #[cfg(windows)]
    #[test]
    #[ignore = "network"]
    fn latest_tag_reaches_github() {
        // Before the first release GitHub answers 404: that still proves
        // the request reached it.
        match latest_tag() {
            Ok(tag) => assert!(release::is_valid_tag(&tag), "{tag}"),
            Err(e) => assert!(e.starts_with("No release"), "{e}"),
        }
    }
}
