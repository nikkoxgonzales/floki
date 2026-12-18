//! Setup: floki.exe installs and uninstalls itself, so the release's
//! `Floki-<version>-setup.exe` is a plain copy of floki.exe. No installer
//! framework, no embedded payload, no PE overlay: files with std::fs, the
//! registry with Reg*W, shortcuts with IShellLinkW + IPersistFile.
//!
//! Setup runs when the exe's file name contains "-setup" (also a browser's
//! "...-setup (1).exe") or the command line has /Setup or /Install.
//! Uninstall runs with /Uninstall. /Silent (/S, /VerySilent) runs with no
//! window; /CurrentUser or /AllUsers, /Dir=<folder>,
//! /Tasks=startmenu,desktopicon,addtopath and /NoLaunch set the choices.
//!
//! floki.exe comes from this exe. flokid.exe and flk.exe come from
//! `FLOKI_SETUP_OFFLINE_DIR`, else from the folder of this exe, else from the
//! release ZIP of this version (SHA-256 checked, see `release.rs`).
//!
//! Uninstall removes only the program files ([`PROGRAM_FILES`] and their
//! `.old`/`.new` leftovers) and then the folder if it is empty:
//! `%LOCALAPPDATA%\Floki` is also Floki's state folder (index.bin, mcp.json).
//!
//! Exit codes: 0 done, 1 failed, 2 cancelled (also a declined UAC prompt).
//!
//! Test hooks: `FLOKI_SETUP_ROOT` puts every registry write under
//! `HKCU\<root>\User` or `HKCU\<root>\Machine` (and skips elevation and the
//! indexer pipe). `FLOKI_SETUP_LINKS` puts the shortcuts under
//! `<dir>\Programs` and `<dir>\Desktop`. `FLOKI_SETUP_GHOST=1` shows the
//! Setup window see-through and inactive, for PrintWindow.
//! `FLOKI_SETUP_OFFLINE_DIR` gives the folder of flokid.exe and flk.exe.

use crate::release;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE,
    REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};

pub const APP_NAME: &str = "Floki";
const EXE: &str = "floki.exe";
/// `Software\<this>` under HKCU (Current User) or HKLM (All Users).
pub const UNINSTALL_KEY: &str = r"Microsoft\Windows\CurrentVersion\Uninstall\Floki";
const APP_PATHS_KEY: &str = r"Microsoft\Windows\CurrentVersion\App Paths\floki.exe";
const RUN_KEY: &str = r"Microsoft\Windows\CurrentVersion\Run";
const MACHINE_ENV_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
const DESCRIPTION: &str = "Instant file-name search for NTFS and ReFS drives";
const LICENSE: &str = include_str!("../../../LICENSE");
/// The programs Setup takes from a folder or the release ZIP.
pub const COMPANIONS: [&str; 2] = ["flokid.exe", "flk.exe"];
/// Every file an install, an update or install.ps1 puts in the folder.
/// Uninstall removes these and nothing else.
pub const PROGRAM_FILES: [&str; 6] = [
    "floki.exe",
    "flokid.exe",
    "flk.exe",
    "README.md",
    "LICENSE",
    "uninstall.ps1",
];
/// Internal: the elevated copy does the machine part only.
const ELEVATED_FLAG: &str = "/ELEVATEDCHILD";

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_CANCELLED: i32 = 2;

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- command line

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    CurrentUser,
    AllUsers,
}

/// "/x" and "-x" are the same switch.
fn switch(arg: &str) -> String {
    let a = arg.trim();
    match a.strip_prefix('-') {
        Some(rest) => format!("/{}", rest.trim_start_matches('-')),
        None => a.to_string(),
    }
}

/// What the command line asks for. `exe` is the path of this exe; `args`
/// excludes it.
pub fn action(exe: &str, args: &[String]) -> Option<Action> {
    let has = |flag: &str| args.iter().any(|a| switch(a).eq_ignore_ascii_case(flag));
    if has("/Uninstall") {
        return Some(Action::Uninstall);
    }
    if has("/Setup") || has("/Install") {
        return Some(Action::Install);
    }
    let name = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe)
        .to_ascii_lowercase();
    (name.ends_with(".exe") && name.contains("-setup")).then_some(Action::Install)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Options {
    pub silent: bool,
    pub suppress_msgboxes: bool,
    pub scope: Option<Scope>,
    pub dir: Option<String>,
    /// /TASKS: exactly these, the rest off.
    pub tasks: Option<Vec<String>>,
    /// /MERGETASKS: on top of the defaults ("!name" turns one off).
    pub merge: Vec<String>,
    pub no_launch: bool,
    /// Internal: where flokid.exe and flk.exe wait (the elevated copy).
    pub source_dir: Option<String>,
    pub elevated_child: bool,
}

impl Options {
    pub fn interactive(&self) -> bool {
        !self.silent
    }
}

fn task_list(v: &str) -> Vec<String> {
    v.trim()
        .trim_matches('"')
        .split(',')
        .filter_map(|t| {
            let t = t.trim().to_ascii_lowercase();
            let (neg, name) = match t.strip_prefix('!') {
                Some(n) => (true, n.trim_start_matches('*').to_string()),
                None => (false, t.trim_start_matches('*').to_string()),
            };
            (!name.is_empty()).then(|| if neg { format!("!{name}") } else { name })
        })
        .collect()
}

fn folder_arg(v: &str) -> Option<String> {
    let v = v.trim().trim_matches('"').trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// The switches. Unknown ones (/NORESTART, /SP-, /LOG...) are ignored.
pub fn parse(args: &[String]) -> Options {
    let mut o = Options::default();
    for a in args {
        let a = switch(a);
        let (key, val) = match a.find('=') {
            Some(i) => (&a[..i], Some(&a[i + 1..])),
            None => (a.as_str(), None),
        };
        match (key.to_ascii_uppercase().as_str(), val) {
            ("/SILENT" | "/S" | "/VERYSILENT" | "/QUIET", None) => o.silent = true,
            ("/SUPPRESSMSGBOXES", None) => o.suppress_msgboxes = true,
            ("/CURRENTUSER", None) => o.scope = Some(Scope::CurrentUser),
            ("/ALLUSERS", None) => o.scope = Some(Scope::AllUsers),
            ("/DIR" | "/D", Some(v)) => o.dir = folder_arg(v),
            ("/TASKS", Some(v)) => o.tasks = Some(task_list(v)),
            ("/MERGETASKS", Some(v)) => o.merge.extend(task_list(v)),
            ("/NOLAUNCH", None) => o.no_launch = true,
            ("/SOURCEDIR", Some(v)) => o.source_dir = folder_arg(v),
            (k, None) if k == ELEVATED_FLAG => o.elevated_child = true,
            _ => {}
        }
    }
    o
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tasks {
    pub start_menu: bool,
    pub desktop: bool,
    /// The install folder on PATH, for flk.exe.
    pub path: bool,
}

impl Default for Tasks {
    fn default() -> Self {
        Tasks {
            start_menu: true,
            desktop: false,
            path: false,
        }
    }
}

/// /TASKS replaces the defaults, /MERGETASKS changes them.
pub fn resolve_tasks(defaults: Tasks, tasks: Option<&[String]>, merge: &[String]) -> Tasks {
    let mut t = if tasks.is_some() {
        Tasks {
            start_menu: false,
            desktop: false,
            path: false,
        }
    } else {
        defaults
    };
    for name in tasks.unwrap_or(&[]).iter().chain(merge) {
        let (on, n) = match name.strip_prefix('!') {
            Some(n) => (false, n),
            None => (true, name.as_str()),
        };
        match n {
            "startmenu" | "startmenuicon" => t.start_menu = on,
            "desktopicon" | "desktop" => t.desktop = on,
            "addtopath" | "path" => t.path = on,
            _ => {}
        }
    }
    t
}

/// The tasks as /TASKS takes them (also kept in the uninstall key).
pub fn task_string(t: &Tasks) -> String {
    [
        (t.start_menu, "startmenu"),
        (t.desktop, "desktopicon"),
        (t.path, "addtopath"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| *n)
    .collect::<Vec<_>>()
    .join(",")
}

/// One argument quoted for CommandLineToArgvW / the CRT.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                slashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Lowercase, no \\?\ prefix, no trailing backslash: for comparing folders.
pub fn norm(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Entry point from main.rs. None: run the search window.
pub fn dispatch() -> Option<i32> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let exe = std::env::current_exe().ok()?;
    match action(&exe.to_string_lossy(), &args)? {
        Action::Install => Some(run_install(&args)),
        Action::Uninstall => Some(run_uninstall(&args)),
    }
}

// ---------------------------------------------------------------- registry

fn wbytes(s: &str) -> Vec<u8> {
    wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()
}

fn reg_set(root: HKEY, key: &str, name: &str, kind: u32, data: &[u8]) -> Result<(), String> {
    let (k, n) = (wide(key), wide(name));
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated inputs; the key is closed once below.
    unsafe {
        let rc = RegCreateKeyExW(
            root,
            k.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!("{key} (error {rc})"));
        }
        let rc = RegSetValueExW(h, n.as_ptr(), 0, kind, data.as_ptr(), data.len() as u32);
        RegCloseKey(h);
        if rc != 0 {
            return Err(format!("{key}\\{name} (error {rc})"));
        }
    }
    Ok(())
}

fn set_sz(root: HKEY, key: &str, name: &str, v: &str) -> Result<(), String> {
    reg_set(root, key, name, REG_SZ, &wbytes(v))
}

fn set_dword(root: HKEY, key: &str, name: &str, v: u32) -> Result<(), String> {
    reg_set(root, key, name, REG_DWORD, &v.to_le_bytes())
}

/// A string value and its type (REG_SZ or REG_EXPAND_SZ, never expanded).
fn get_string(root: HKEY, key: &str, name: &str) -> Option<(String, u32)> {
    let (k, n) = (wide(key), wide(name));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut kind = 0u32;
    let mut bytes = 0u32;
    // SAFETY: size query first, then a buffer of that size (plus a NUL).
    unsafe {
        if RegGetValueW(
            root,
            k.as_ptr(),
            n.as_ptr(),
            flags,
            &mut kind,
            std::ptr::null_mut(),
            &mut bytes,
        ) != 0
        {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
        let mut cap = (buf.len() * 2) as u32;
        if RegGetValueW(
            root,
            k.as_ptr(),
            n.as_ptr(),
            flags,
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut cap,
        ) != 0
        {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some((String::from_utf16_lossy(&buf[..len]), kind))
    }
}

fn get_sz(root: HKEY, key: &str, name: &str) -> Option<String> {
    get_string(root, key, name).map(|(s, _)| s)
}

#[cfg(test)]
fn get_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::RRF_RT_REG_DWORD;
    let (k, n) = (wide(key), wide(name));
    let mut v = 0u32;
    let mut bytes = 4u32;
    // SAFETY: a 4-byte buffer for a DWORD.
    (unsafe {
        RegGetValueW(
            root,
            k.as_ptr(),
            n.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut v).cast(),
            &mut bytes,
        )
    } == 0)
        .then_some(v)
}

fn delete_tree(root: HKEY, key: &str) {
    let k = wide(key);
    // SAFETY: NUL-terminated key; a missing key is a no-op.
    unsafe {
        RegDeleteTreeW(root, k.as_ptr());
        RegDeleteKeyW(root, k.as_ptr());
    }
}

fn delete_value(root: HKEY, key: &str, name: &str) {
    let (k, n) = (wide(key), wide(name));
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated inputs; the key is closed once.
    unsafe {
        if RegOpenKeyExW(root, k.as_ptr(), 0, KEY_WRITE, &mut h) == 0 {
            RegDeleteValueW(h, n.as_ptr());
            RegCloseKey(h);
        }
    }
}

/// Where one scope's registry entries go.
struct Reg {
    root: HKEY,
    /// "Software", or the test root.
    prefix: String,
    scope: Scope,
    test: bool,
}

impl Reg {
    fn new(scope: Scope) -> Reg {
        match test_root() {
            Some(r) => {
                let leaf = if scope == Scope::AllUsers {
                    "Machine"
                } else {
                    "User"
                };
                Reg {
                    root: HKEY_CURRENT_USER,
                    prefix: format!(r"{r}\{leaf}"),
                    scope,
                    test: true,
                }
            }
            None => Reg {
                root: if scope == Scope::AllUsers {
                    HKEY_LOCAL_MACHINE
                } else {
                    HKEY_CURRENT_USER
                },
                prefix: "Software".into(),
                scope,
                test: false,
            },
        }
    }

    fn key(&self, rel: &str) -> String {
        format!(r"{}\{rel}", self.prefix)
    }

    /// The key that holds this scope's PATH (under `self.root`).
    fn env_key(&self) -> String {
        if self.test {
            self.key("Environment")
        } else if self.scope == Scope::AllUsers {
            MACHINE_ENV_KEY.into()
        } else {
            "Environment".into()
        }
    }

    /// The folder of an existing install of this scope.
    fn install_location(&self) -> Option<PathBuf> {
        let loc = get_sz(self.root, &self.key(UNINSTALL_KEY), "InstallLocation")?;
        let loc = loc.trim().trim_matches('"').trim_end_matches('\\');
        (!loc.is_empty()).then(|| PathBuf::from(loc))
    }

    /// The tasks the last install chose.
    fn previous_tasks(&self) -> Option<Vec<String>> {
        get_sz(self.root, &self.key(UNINSTALL_KEY), "SelectedTasks").map(|s| task_list(&s))
    }
}

fn test_root() -> Option<String> {
    std::env::var("FLOKI_SETUP_ROOT")
        .ok()
        .map(|r| r.trim().trim_matches('\\').to_string())
        .filter(|r| !r.is_empty())
}

/// The folder of the existing install of a scope.
pub fn installed_dir(scope: Scope) -> Option<PathBuf> {
    Reg::new(scope).install_location()
}

fn write_registry(reg: &Reg, dir: &Path, exe: &Path, tasks: &Tasks) -> Result<(), String> {
    let exe_s = exe.to_string_lossy();
    let root = reg.root;
    set_sz(root, &reg.key(APP_PATHS_KEY), "", &exe_s)?;
    set_sz(
        root,
        &reg.key(APP_PATHS_KEY),
        "Path",
        &dir.to_string_lossy(),
    )?;

    let un = reg.key(UNINSTALL_KEY);
    delete_tree(root, &un);
    let author = env!("CARGO_PKG_AUTHORS");
    let publisher = author.split('<').next().unwrap_or(author).trim();
    set_sz(root, &un, "DisplayName", APP_NAME)?;
    set_sz(root, &un, "DisplayVersion", release::current())?;
    set_sz(root, &un, "Publisher", publisher)?;
    set_sz(root, &un, "DisplayIcon", &format!("{exe_s},0"))?;
    set_sz(root, &un, "InstallLocation", &dir.to_string_lossy())?;
    set_sz(
        root,
        &un,
        "UninstallString",
        &format!("\"{exe_s}\" /Uninstall"),
    )?;
    set_sz(
        root,
        &un,
        "QuietUninstallString",
        &format!("\"{exe_s}\" /Uninstall /Silent"),
    )?;
    set_sz(root, &un, "URLInfoAbout", release::REPO_URL)?;
    set_sz(
        root,
        &un,
        "HelpLink",
        &format!("{}/issues", release::REPO_URL),
    )?;
    set_sz(
        root,
        &un,
        "URLUpdateInfo",
        &format!("{}/releases", release::REPO_URL),
    )?;
    set_sz(root, &un, "Comments", DESCRIPTION)?;
    set_sz(root, &un, "SelectedTasks", &task_string(tasks))?;
    set_dword(root, &un, "NoModify", 1)?;
    set_dword(root, &un, "NoRepair", 1)?;
    let bytes: u64 = std::iter::once(EXE)
        .chain(COMPANIONS)
        .filter_map(|f| std::fs::metadata(dir.join(f)).ok())
        .map(|m| m.len())
        .sum();
    set_dword(
        root,
        &un,
        "EstimatedSize",
        u32::try_from(bytes / 1024 + 1).unwrap_or(u32::MAX),
    )?;
    // SAFETY: GetLocalTime only fills the struct.
    let t = unsafe {
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    set_sz(
        root,
        &un,
        "InstallDate",
        &format!("{:04}{:02}{:02}", t.wYear, t.wMonth, t.wDay),
    )?;
    Ok(())
}

fn remove_registry(reg: &Reg) {
    delete_tree(reg.root, &reg.key(APP_PATHS_KEY));
    delete_tree(reg.root, &reg.key(UNINSTALL_KEY));
}

/// After an update: Add or Remove Programs shows this version when this exe
/// is the installed one. Best effort (HKLM needs administrator rights).
pub fn refresh_installed_version() {
    let Some(me) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return;
    };
    for scope in [Scope::CurrentUser, Scope::AllUsers] {
        let reg = Reg::new(scope);
        if reg
            .install_location()
            .is_some_and(|d| norm(&d) == norm(&me))
        {
            let un = reg.key(UNINSTALL_KEY);
            if get_sz(reg.root, &un, "DisplayVersion").as_deref() != Some(release::current()) {
                let _ = set_sz(reg.root, &un, "DisplayVersion", release::current());
            }
        }
    }
}

// ---------------------------------------------------------------- PATH

fn same_entry(entry: &str, dir: &str) -> bool {
    norm(Path::new(entry.trim().trim_matches('"'))) == norm(Path::new(dir))
}

/// `path` with `dir` added at the end. None: already there.
pub fn path_with(path: &str, dir: &str) -> Option<String> {
    if path.split(';').any(|p| same_entry(p, dir)) {
        return None;
    }
    let base = path.trim_end_matches(';');
    Some(if base.is_empty() {
        dir.to_string()
    } else {
        format!("{base};{dir}")
    })
}

/// `path` without `dir` (all its spellings). None: not there.
pub fn path_without(path: &str, dir: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(';').collect();
    let kept: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|p| p.trim().is_empty() || !same_entry(p, dir))
        .collect();
    (kept.len() != parts.len()).then(|| kept.join(";"))
}

/// Adds (`on`) or removes the install folder in this scope's PATH.
fn set_path_entry(reg: &Reg, dir: &Path, on: bool) -> Result<(), String> {
    let key = reg.env_key();
    let (cur, kind) = get_string(reg.root, &key, "Path").unwrap_or((String::new(), REG_EXPAND_SZ));
    let dir_s = dir.to_string_lossy();
    let new = if on {
        path_with(&cur, &dir_s)
    } else {
        path_without(&cur, &dir_s)
    };
    let Some(new) = new else { return Ok(()) };
    reg_set(reg.root, &key, "Path", kind, &wbytes(&new))?;
    if !reg.test {
        broadcast_environment();
    }
    Ok(())
}

/// Running Explorer and new consoles read the changed PATH.
fn broadcast_environment() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let env = wide("Environment");
    let mut result = 0usize;
    // SAFETY: the string outlives the synchronous (time-limited) call.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            3000,
            &mut result,
        );
    }
}

// ---------------------------------------------------------------- folders and shortcuts

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: the shell allocates the string; it is read up to its NUL and freed once.
    unsafe {
        let hr = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p);
        let out = if hr == 0 && !p.is_null() {
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            Some(PathBuf::from(String::from_utf16_lossy(
                std::slice::from_raw_parts(p, n),
            )))
        } else {
            None
        };
        CoTaskMemFree(p as *const _);
        out
    }
}

/// %LOCALAPPDATA%\Floki or %ProgramFiles%\Floki.
pub fn default_dir(scope: Scope) -> PathBuf {
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramFiles};
    let base = match scope {
        Scope::CurrentUser => known_folder(&FOLDERID_LocalAppData)
            .or_else(dirs::data_local_dir)
            .unwrap_or_default(),
        Scope::AllUsers => known_folder(&FOLDERID_ProgramFiles)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files")),
    };
    base.join(APP_NAME)
}

/// (Start menu shortcut, desktop shortcut) of a scope.
fn link_paths(scope: Scope) -> (PathBuf, PathBuf) {
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
    };
    let lnk = format!("{APP_NAME}.lnk");
    if let Some(d) = std::env::var_os("FLOKI_SETUP_LINKS").filter(|d| !d.is_empty()) {
        let d = PathBuf::from(d);
        return (d.join("Programs").join(&lnk), d.join("Desktop").join(&lnk));
    }
    let (p, d) = match scope {
        Scope::CurrentUser => (&FOLDERID_Programs, &FOLDERID_Desktop),
        Scope::AllUsers => (&FOLDERID_CommonPrograms, &FOLDERID_PublicDesktop),
    };
    (
        known_folder(p).unwrap_or_default().join(&lnk),
        known_folder(d).unwrap_or_default().join(&lnk),
    )
}

/// IShellLinkW and IPersistFile, by hand: windows-sys has no COM interfaces.
/// The vtables list every method in declaration order; only the used ones
/// have types.
mod com {
    use std::ffi::c_void;
    use windows_sys::core::{BOOL, GUID, HRESULT, PCWSTR, PWSTR};

    pub const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    pub const IID_SHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    pub const IID_PERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

    #[repr(C)]
    pub struct Unknown {
        pub query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        pub release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    pub struct ShellLinkW {
        pub base: Unknown,
        pub get_path:
            unsafe extern "system" fn(*mut c_void, PWSTR, i32, *mut c_void, u32) -> HRESULT,
        get_id_list: usize,
        set_id_list: usize,
        get_description: usize,
        pub set_description: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        get_working_directory: usize,
        pub set_working_directory: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        get_arguments: usize,
        set_arguments: usize,
        get_hotkey: usize,
        set_hotkey: usize,
        get_show_cmd: usize,
        set_show_cmd: usize,
        get_icon_location: usize,
        pub set_icon_location: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT,
        set_relative_path: usize,
        resolve: usize,
        pub set_path: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    }

    #[repr(C)]
    pub struct PersistFile {
        pub base: Unknown,
        get_class_id: usize,
        is_dirty: usize,
        pub load: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HRESULT,
        pub save: unsafe extern "system" fn(*mut c_void, PCWSTR, BOOL) -> HRESULT,
        save_completed: usize,
        get_cur_file: usize,
    }

    /// An interface pointer, released on drop.
    pub struct Ptr<V>(*mut *const V);

    impl<V> Ptr<V> {
        pub fn vt(&self) -> &V {
            // SAFETY: `Ptr` only holds live interface pointers of vtable `V`
            // (see `shell_link`).
            unsafe { &**self.0 }
        }
        pub fn raw(&self) -> *mut c_void {
            self.0.cast()
        }
    }

    impl<V> Drop for Ptr<V> {
        fn drop(&mut self) {
            // SAFETY: every vtable starts with IUnknown; released once.
            unsafe {
                let unknown = &**self.0.cast::<*const Unknown>();
                (unknown.release)(self.0.cast());
            }
        }
    }

    /// A new ShellLink object and its IPersistFile.
    pub fn shell_link() -> Result<(Ptr<ShellLinkW>, Ptr<PersistFile>), String> {
        use windows_sys::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        let mut link: *mut c_void = std::ptr::null_mut();
        // SAFETY: standard COM creation; each pointer goes into a Ptr guard.
        unsafe {
            let hr = CoCreateInstance(
                &CLSID_SHELL_LINK,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_SHELL_LINK_W,
                &mut link,
            );
            if hr < 0 || link.is_null() {
                return Err(format!("ShellLink (HRESULT {hr:#x})"));
            }
            let link = Ptr::<ShellLinkW>(link.cast());
            let mut file: *mut c_void = std::ptr::null_mut();
            let hr = (link.vt().base.query_interface)(link.raw(), &IID_PERSIST_FILE, &mut file);
            if hr < 0 || file.is_null() {
                return Err(format!("IPersistFile (HRESULT {hr:#x})"));
            }
            Ok((link, Ptr(file.cast())))
        }
    }
}

/// COM for this thread (Setup works on a background thread).
fn com_init() {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    // SAFETY: a second call on a thread only returns S_FALSE.
    unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }
}

fn create_shortcut(lnk: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    com_init();
    let (link, file) = com::shell_link()?;
    let t = wide(&target.to_string_lossy());
    let d = wide(
        &target
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let desc = wide(DESCRIPTION);
    let l = wide(&lnk.to_string_lossy());
    let v = link.vt();
    // SAFETY: live interface pointers; NUL-terminated strings outlive each call.
    let hr = unsafe {
        let mut hr = (v.set_path)(link.raw(), t.as_ptr());
        if hr >= 0 {
            hr = (v.set_working_directory)(link.raw(), d.as_ptr());
        }
        if hr >= 0 {
            hr = (v.set_icon_location)(link.raw(), t.as_ptr(), 0);
        }
        if hr >= 0 {
            hr = (v.set_description)(link.raw(), desc.as_ptr());
        }
        if hr >= 0 {
            hr = (file.vt().save)(file.raw(), l.as_ptr(), 1);
        }
        hr
    };
    if hr < 0 {
        return Err(format!("{}: HRESULT {hr:#x}", lnk.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------- files

/// Deletes a file, also a running exe (this one or another process's).
/// A running image cannot be deleted, but on NTFS its data stream can be
/// renamed to an alternate stream, and then the file can be deleted (POSIX
/// semantics remove the name at once). Else: delete at the next restart,
/// which needs admin. False: the file stays.
pub fn remove_file_any(path: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
    if std::fs::symlink_metadata(path).is_err() || std::fs::remove_file(path).is_ok() {
        return true;
    }
    let w = wide(&path.to_string_lossy());
    if unlink_mapped(&w) && std::fs::symlink_metadata(path).is_err() {
        return true;
    }
    // SAFETY: NUL-terminated path; a null target means delete.
    unsafe { MoveFileExW(w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) != 0 }
}

/// Renames the data stream of `path` (NUL-terminated) away, then deletes
/// the name with POSIX semantics.
fn unlink_mapped(path: &[u16]) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileDispositionInfo, FileDispositionInfoEx, FileRenameInfo,
        SetFileInformationByHandle, DELETE, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, SYNCHRONIZE,
    };
    // SAFETY: `path` is NUL-terminated; the caller closes the handle.
    let open = || unsafe {
        CreateFileW(
            path.as_ptr(),
            DELETE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let h: HANDLE = open();
    if h == INVALID_HANDLE_VALUE {
        return false;
    }
    let stream: Vec<u16> = format!(":Floki.{}", std::process::id())
        .encode_utf16()
        .collect();
    let off = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = off + (stream.len() + 1) * 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is large enough and 8-byte aligned for the struct plus the name.
    unsafe {
        (*info).FileNameLength = (stream.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            stream.as_ptr(),
            buf.as_mut_ptr().cast::<u8>().add(off).cast::<u16>(),
            stream.len(),
        );
        SetFileInformationByHandle(h, FileRenameInfo, info as *const _, size as u32);
        CloseHandle(h);
    }
    let h = open();
    if h == INVALID_HANDLE_VALUE {
        return false;
    }
    let flags: u32 = 0x1 | 0x2; // FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
                                // SAFETY: a valid handle and correctly sized info structs.
    unsafe {
        let mut ok =
            SetFileInformationByHandle(h, FileDispositionInfoEx, (&raw const flags).cast(), 4) != 0;
        if !ok {
            let delete: u8 = 1; // FILE_DISPOSITION_INFO { DeleteFile: TRUE }
            ok = SetFileInformationByHandle(h, FileDispositionInfo, (&raw const delete).cast(), 1)
                != 0;
        }
        CloseHandle(h);
        ok
    }
}

/// Is `name` a `.old`/`.new` copy of a program file (a replace or an
/// update left it)?
fn is_leftover(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    PROGRAM_FILES.iter().any(|f| {
        let f = f.to_ascii_lowercase();
        name == format!("{f}.new") || name.starts_with(&format!("{f}.old"))
    })
}

fn remove_leftovers(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if is_leftover(&e.file_name().to_string_lossy()) {
            remove_file_any(&e.path());
        }
    }
}

/// Writes `dst` through `write` (which fills a temp path). A running `dst`
/// cannot be overwritten, but it can be moved aside: the running copy keeps
/// working, the next start gets the new one.
fn place(dst: &Path, write: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<(), String> {
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new = dst.with_file_name(format!("{name}.new"));
    write(&new).map_err(|e| err(&new, e))?;
    if std::fs::rename(&new, dst).is_ok() {
        return Ok(());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let old = dst.with_file_name(format!("{name}.old-{nanos:x}"));
    if let Err(e) = std::fs::rename(dst, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(err(dst, e));
    }
    if let Err(e) = std::fs::rename(&new, dst) {
        let _ = std::fs::rename(&old, dst);
        let _ = std::fs::remove_file(&new);
        return Err(err(dst, e));
    }
    remove_file_any(&old);
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => norm(&a) == norm(&b),
        _ => false,
    }
}

/// Copies `src` to `dst` (nothing to do when they are the same file).
fn place_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if same_file(src, dst) {
        return Ok(());
    }
    place(dst, |tmp| std::fs::copy(src, tmp).map(|_| ()))
}

/// Where flokid.exe and flk.exe come from.
pub enum Source {
    /// A folder that has both.
    Dir(PathBuf),
    /// Downloaded and checked into this temp folder (deleted on drop).
    Downloaded(PathBuf),
}

impl Source {
    pub fn dir(&self) -> &Path {
        match self {
            Source::Dir(d) | Source::Downloaded(d) => d,
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Source::Downloaded(d) = self {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn has_companions(dir: &Path) -> bool {
    COMPANIONS.iter().all(|f| dir.join(f).is_file())
}

/// The folder of flokid.exe and flk.exe when it needs no network:
/// /SOURCEDIR, `FLOKI_SETUP_OFFLINE_DIR`, then the folder of this exe.
pub fn local_source(o: &Options) -> Option<Result<PathBuf, String>> {
    let given = o.source_dir.clone().map(PathBuf::from).or_else(|| {
        std::env::var_os("FLOKI_SETUP_OFFLINE_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
    });
    if let Some(d) = given {
        return Some(if has_companions(&d) {
            Ok(d)
        } else {
            Err(format!(
                "{} does not have {} and {}.",
                d.display(),
                COMPANIONS[0],
                COMPANIONS[1]
            ))
        });
    }
    let me = std::env::current_exe().ok()?;
    let dir = me.parent()?;
    has_companions(dir).then(|| Ok(dir.to_path_buf()))
}

/// flokid.exe and flk.exe: a local folder, else this version's release ZIP.
pub fn resolve_source(o: &Options) -> Result<Source, String> {
    if let Some(local) = local_source(o) {
        return local.map(Source::Dir);
    }
    let files = release::fetch(release::current(), &COMPANIONS, &[])?;
    let dir = std::env::temp_dir().join(format!("floki-setup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let src = Source::Downloaded(dir);
    for (name, bytes) in files {
        let p = src.dir().join(&name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(src)
}

// ---------------------------------------------------------------- processes

/// Running programs whose exe is in `dir` (not this process): (pid, name).
fn processes_in(dir: &Path) -> Vec<(u32, String)> {
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut pids = vec![0u32; 4096];
    let mut got = 0u32;
    // SAFETY: the buffer size in bytes matches the buffer.
    if unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut got) } == 0 {
        return Vec::new();
    }
    pids.truncate(got as usize / 4);
    let me = std::process::id();
    let want = norm(dir);
    let mut out = Vec::new();
    for pid in pids.into_iter().filter(|&p| p != 0 && p != me) {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the handle is closed once; the name buffer length is passed.
        let ok = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                continue;
            }
            let ok =
                QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok
        };
        if !ok {
            continue;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if path.parent().is_some_and(|p| norm(p) == want)
            && release::BINARIES.contains(&name.as_str())
        {
            out.push((pid, name));
        }
    }
    out
}

/// When the flokid.exe of `dir` runs: asks it over its pipe to stop (it can
/// run elevated, out of reach of TerminateProcess) and waits up to 5 s.
pub fn shutdown_indexer_in(dir: &Path) {
    let indexer_runs = || processes_in(dir).iter().any(|(_, n)| n == "flokid.exe");
    if test_root().is_some() || !indexer_runs() {
        return;
    }
    if let Ok(mut c) = floki_proto::Client::connect() {
        let _ = c.call(&floki_proto::Request::Shutdown {});
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && indexer_runs() {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Stops floki.exe, flokid.exe and flk.exe of `dir`. The indexer first,
/// over its pipe: it can run elevated, out of reach of TerminateProcess.
fn stop_running(dir: &Path) {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    if processes_in(dir).is_empty() {
        return;
    }
    shutdown_indexer_in(dir);
    for (pid, _) in processes_in(dir) {
        // SAFETY: the handle is closed once.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                WaitForSingleObject(h, 3000);
                CloseHandle(h);
            }
        }
    }
}

/// A command with no console window: (success, stdout).
fn hidden(program: &str, args: &[&str]) -> Option<(bool, Vec<u8>)> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    Some((out.status.success(), out.stdout))
}

/// The sign-in task (`flokid install`) when it starts the flokid.exe of
/// `dir`. Needs administrator rights; a failure leaves the task.
fn remove_sign_in_task(dir: &Path) {
    let task = crate::actions::INDEXER_TASK;
    let Some((true, xml)) = hidden("schtasks", &["/Query", "/TN", task, "/XML"]) else {
        return;
    };
    // schtasks writes the XML in the console code page or as UTF-16.
    let text = if xml.starts_with(&[0xFF, 0xFE]) {
        String::from_utf16_lossy(
            &xml[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(&xml).into_owned()
    };
    if text.to_lowercase().contains(&norm(&dir.join("flokid.exe"))) {
        let _ = hidden("schtasks", &["/Delete", "/TN", task, "/F"]);
    }
}

// ---------------------------------------------------------------- elevation

pub fn is_elevated() -> bool {
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the token handle is closed once; the info buffer size is passed.
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            (&raw mut e).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

/// ShellExecuteExW "runas" with no wait (the updater). Check
/// `raw_os_error() == Some(1223)` for a declined prompt.
pub fn shell_runas(file: &str, params: &str) -> std::io::Result<()> {
    run_as_admin(file, params, false).map(|_| ())
}

/// Starts `file` elevated; with `wait`, waits and returns its exit code.
fn run_as_admin(file: &str, params: &str, wait: bool) -> std::io::Result<u32> {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    com_init();
    let (verb, file_w, params_w) = (wide("runas"), wide(file), wide(params));
    // SAFETY: zeroed struct with NUL-terminated inputs that outlive the call;
    // the process handle is closed once.
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC | if wait { SEE_MASK_NOCLOSEPROCESS } else { 0 };
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file_w.as_ptr();
        sei.lpParameters = params_w.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut sei) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if !wait {
            return Ok(0);
        }
        if sei.hProcess.is_null() {
            return Err(std::io::Error::other("no process handle"));
        }
        WaitForSingleObject(sei.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(sei.hProcess, &mut code);
        CloseHandle(sei.hProcess);
        Ok(code)
    }
}

/// Why an install or uninstall did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    /// The UAC prompt was declined.
    Cancelled,
    Failed(String),
}

/// This exe again, elevated, with `args`; waits for it.
fn elevated_child(args: &[String]) -> Result<(), SetupError> {
    let exe = std::env::current_exe().map_err(|e| SetupError::Failed(e.to_string()))?;
    let params: Vec<String> = args.iter().map(|a| quote_arg(a)).collect();
    match run_as_admin(&exe.to_string_lossy(), &params.join(" "), true) {
        Ok(0) => Ok(()),
        Ok(2) => Err(SetupError::Cancelled),
        Ok(code) => Err(SetupError::Failed(format!(
            "The administrator part of Setup failed (exit code {code})."
        ))),
        Err(e) if e.raw_os_error() == Some(1223) => Err(SetupError::Cancelled),
        Err(e) => Err(SetupError::Failed(e.to_string())),
    }
}

/// All users, not elevated, not a test: the machine part needs a UAC prompt.
pub fn needs_elevation(scope: Scope, o: &Options) -> bool {
    scope == Scope::AllUsers && !o.elevated_child && test_root().is_none() && !is_elevated()
}

// ---------------------------------------------------------------- install

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub scope: Scope,
    pub dir: PathBuf,
    pub tasks: Tasks,
    pub launch: bool,
}

/// The choices before the window: the command line, else the existing
/// install, else the defaults.
pub fn initial_plan(o: &Options) -> Plan {
    let cu = installed_dir(Scope::CurrentUser);
    let au = installed_dir(Scope::AllUsers);
    let scope = o.scope.unwrap_or(if cu.is_none() && au.is_some() {
        Scope::AllUsers
    } else {
        Scope::CurrentUser
    });
    let existing = if scope == Scope::AllUsers { au } else { cu };
    let dir = o
        .dir
        .as_ref()
        .map(PathBuf::from)
        .or(existing)
        .unwrap_or_else(|| default_dir(scope));
    let defaults = match Reg::new(scope).previous_tasks() {
        Some(prev) => resolve_tasks(Tasks::default(), Some(&prev), &[]),
        None => Tasks::default(),
    };
    Plan {
        scope,
        dir,
        tasks: resolve_tasks(defaults, o.tasks.as_deref(), &o.merge),
        launch: !o.no_launch && o.interactive(),
    }
}

/// The machine part: files, registry, shortcuts, PATH. Runs elevated for
/// all users.
pub fn install(plan: &Plan, source: &Path) -> Result<(), String> {
    let dir = &plan.dir;
    if !dir.is_absolute() {
        return Err(format!("{}: not a full path.", dir.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    remove_leftovers(dir);
    let exe = dir.join(EXE);
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    place_copy(&me, &exe)?;
    for f in COMPANIONS {
        place_copy(&source.join(f), &dir.join(f))?;
    }
    let license = dir.join("LICENSE");
    std::fs::write(&license, LICENSE).map_err(|e| format!("{}: {e}", license.display()))?;
    let reg = Reg::new(plan.scope);
    write_registry(&reg, dir, &exe, &plan.tasks)?;
    let (programs, desktop) = link_paths(plan.scope);
    for (on, lnk) in [
        (plan.tasks.start_menu, &programs),
        (plan.tasks.desktop, &desktop),
    ] {
        if on {
            create_shortcut(lnk, &exe)?;
        } else {
            remove_file_any(lnk);
        }
    }
    set_path_entry(&reg, dir, plan.tasks.path)
}

/// Everything Setup does after the window: sources the programs, elevates
/// for all users, installs. `status` names each step for the window.
pub fn execute_install(plan: &Plan, o: &Options, status: &dyn Fn(&str)) -> Result<(), SetupError> {
    if local_source(o).is_none() {
        status(&format!(
            "Downloading Floki {} from GitHub…",
            release::current()
        ));
    }
    let source = resolve_source(o).map_err(SetupError::Failed)?;
    if needs_elevation(plan.scope, o) {
        status("Waiting for administrator permission…");
        let child = vec![
            "/Install".to_string(),
            "/ALLUSERS".into(),
            "/SILENT".into(),
            "/SUPPRESSMSGBOXES".into(),
            format!("/DIR={}", plan.dir.to_string_lossy().trim_end_matches('\\')),
            format!("/TASKS={}", task_string(&plan.tasks)),
            format!(
                "/SOURCEDIR={}",
                source.dir().to_string_lossy().trim_end_matches('\\')
            ),
            ELEVATED_FLAG.into(),
        ];
        elevated_child(&child)
    } else {
        status("Copying files…");
        install(plan, source.dir()).map_err(SetupError::Failed)
    }
}

pub fn shell_open(target: &Path) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (verb, t) = (wide("open"), wide(&target.to_string_lossy()));
    let d = target.parent().map(|d| wide(&d.to_string_lossy()));
    // SAFETY: NUL-terminated inputs for the synchronous call.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            t.as_ptr(),
            std::ptr::null(),
            d.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        );
    }
}

/// A plain message box, for silent runs that fail.
fn message(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let (t, c) = (wide(text), wide("Floki Setup"));
    // SAFETY: NUL-terminated inputs.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn exit_code(r: Result<(), SetupError>, o: &Options) -> i32 {
    match r {
        Ok(()) => EXIT_OK,
        Err(SetupError::Cancelled) => EXIT_CANCELLED,
        Err(SetupError::Failed(e)) => {
            if !o.suppress_msgboxes && !o.elevated_child {
                message(&format!("Setup could not finish.\n\n{e}"));
            }
            EXIT_FAILED
        }
    }
}

pub fn run_install(args: &[String]) -> i32 {
    let o = parse(args);
    let plan = initial_plan(&o);
    if o.interactive() && !o.elevated_child {
        return crate::setup_ui::run_install(o, plan);
    }
    let r = if o.elevated_child {
        // The parent sourced the programs: never download as administrator.
        match local_source(&o) {
            Some(Ok(src)) => install(&plan, &src).map_err(SetupError::Failed),
            Some(Err(e)) => Err(SetupError::Failed(e)),
            None => Err(SetupError::Failed(
                "No folder with flokid.exe and flk.exe was given.".into(),
            )),
        }
    } else {
        execute_install(&plan, &o, &|_| {})
    };
    exit_code(r, &o)
}

// ---------------------------------------------------------------- uninstall

/// The install to remove: the scope asked for, else the one this exe runs
/// from, else the per-user one, else the all-users one.
pub fn find_install(scope: Option<Scope>) -> Option<(Scope, PathBuf)> {
    let me_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let cu = installed_dir(Scope::CurrentUser).map(|d| (Scope::CurrentUser, d));
    let au = installed_dir(Scope::AllUsers).map(|d| (Scope::AllUsers, d));
    match scope {
        Some(Scope::CurrentUser) => cu,
        Some(Scope::AllUsers) => au,
        None => {
            let here = |x: &Option<(Scope, PathBuf)>| {
                x.as_ref().is_some_and(|(_, d)| norm(d) == norm(&me_dir))
            };
            if here(&cu) {
                cu
            } else if here(&au) {
                au
            } else {
                cu.or(au)
            }
        }
    }
}

/// The machine part of an uninstall: only [`PROGRAM_FILES`] and their
/// leftovers go, then the folder if it is empty. Index and settings stay.
pub fn uninstall(scope: Scope, dir: &Path) -> Result<(), String> {
    stop_running(dir);
    if test_root().is_none() {
        remove_sign_in_task(dir);
    }
    let reg = Reg::new(scope);
    let _ = set_path_entry(&reg, dir, false);
    remove_registry(&reg);
    let (programs, desktop) = link_paths(scope);
    remove_file_any(&programs);
    remove_file_any(&desktop);
    // Not the folder that is being removed.
    let _ = std::env::set_current_dir(std::env::temp_dir());
    for f in PROGRAM_FILES.iter().filter(|f| **f != EXE) {
        remove_file_any(&dir.join(f));
    }
    remove_leftovers(dir);
    let exe = dir.join(EXE);
    if !remove_file_any(&exe) {
        return Err(format!("{} could not be deleted.", exe.display()));
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

/// The per-user part: "Open Floki at sign-in" of a removed install.
fn after_uninstall(dir: &Path) {
    let reg = Reg::new(Scope::CurrentUser);
    let run = reg.key(RUN_KEY);
    if let Some(cmd) = get_sz(reg.root, &run, APP_NAME) {
        if cmd.to_lowercase().contains(&norm(&dir.join(EXE))) {
            delete_value(reg.root, &run, APP_NAME);
        }
    }
}

/// Everything an uninstall does after the window.
pub fn execute_uninstall(scope: Scope, dir: &Path, o: &Options) -> Result<(), SetupError> {
    let r = if needs_elevation(scope, o) {
        elevated_child(&[
            "/Uninstall".into(),
            "/ALLUSERS".into(),
            "/SILENT".into(),
            "/SUPPRESSMSGBOXES".into(),
            ELEVATED_FLAG.into(),
        ])
    } else {
        uninstall(scope, dir).map_err(SetupError::Failed)
    };
    if r.is_ok() && !o.elevated_child {
        after_uninstall(dir);
    }
    r
}

pub fn run_uninstall(args: &[String]) -> i32 {
    let o = parse(args);
    let Some((scope, dir)) = find_install(o.scope) else {
        if !o.silent && !o.suppress_msgboxes {
            message("Floki is not installed.");
        }
        return EXIT_FAILED;
    };
    if o.interactive() && !o.elevated_child {
        return crate::setup_ui::run_uninstall(o, scope, dir);
    }
    let r = execute_uninstall(scope, &dir, &o);
    exit_code(r, &o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The tests that set FLOKI_SETUP_* take this lock (tests run in parallel).
    static ENV: Mutex<()> = Mutex::new(());

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn action_from_name_and_switches() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            action(r"D:\Downloads\Floki-0.2.0-setup.exe", &none),
            Some(Action::Install)
        );
        assert_eq!(
            action(r"C:\dl\FLOKI-0.2.0-SETUP.EXE", &none),
            Some(Action::Install)
        );
        assert_eq!(
            action(r"C:\dl\Floki-0.2.0-setup (1).exe", &none),
            Some(Action::Install)
        );
        assert_eq!(action(r"C:\Program Files\Floki\floki.exe", &none), None);
        assert_eq!(action(r"C:\x\floki.exe", &args(&["--minimized"])), None);
        assert_eq!(
            action(r"C:\x\floki.exe", &args(&["/install"])),
            Some(Action::Install)
        );
        assert_eq!(
            action(r"C:\x\floki.exe", &args(&["/SETUP"])),
            Some(Action::Install)
        );
        assert_eq!(
            action(r"C:\x\floki.exe", &args(&["-Setup"])),
            Some(Action::Install)
        );
        assert_eq!(
            action(r"C:\x\floki.exe", &args(&["/Uninstall", "/S"])),
            Some(Action::Uninstall)
        );
        // Uninstall wins over a setup name.
        assert_eq!(
            action(r"C:\x\Floki-1.0.0-setup.exe", &args(&["/uninstall"])),
            Some(Action::Uninstall)
        );
        assert_eq!(
            action(r"C:\x\floki.exe", &args(&["--search=/install"])),
            None
        );
    }

    #[test]
    fn parse_silent_scope_folder_and_tasks() {
        for s in ["/S", "/s", "/Silent", "/VERYSILENT", "-S"] {
            assert!(!parse(&args(&[s])).interactive(), "{s}");
        }
        let o = parse(&args(&[
            "/AllUsers",
            r"/DIR=C:\Program Files\Floki",
            "/SuppressMsgBoxes",
            "/NoLaunch",
        ]));
        assert_eq!(o.scope, Some(Scope::AllUsers));
        assert_eq!(o.dir.as_deref(), Some(r"C:\Program Files\Floki"));
        assert!(o.suppress_msgboxes && o.no_launch && o.interactive());
        assert_eq!(
            parse(&args(&[r#"/D="D:\Apps\My Floki""#])).dir.as_deref(),
            Some(r"D:\Apps\My Floki")
        );
        assert_eq!(parse(&args(&["/DIR="])).dir, None);
        assert_eq!(
            parse(&args(&["/CurrentUser"])).scope,
            Some(Scope::CurrentUser)
        );
        assert!(parse(&args(&[ELEVATED_FLAG])).elevated_child);
        assert!(!parse(&args(&["/ELEVATED"])).elevated_child);
        assert_eq!(
            parse(&args(&[r"/SOURCEDIR=C:\t\src"]))
                .source_dir
                .as_deref(),
            Some(r"C:\t\src")
        );
    }

    #[test]
    fn tasks_replace_or_merge_the_defaults() {
        let d = Tasks::default();
        assert_eq!(
            d,
            Tasks {
                start_menu: true,
                desktop: false,
                path: false
            }
        );
        assert_eq!(resolve_tasks(d, None, &[]), d);
        assert_eq!(
            resolve_tasks(d, Some(&task_list("desktopicon,AddToPath")), &[]),
            Tasks {
                start_menu: false,
                desktop: true,
                path: true
            }
        );
        assert_eq!(
            resolve_tasks(d, None, &task_list("!startmenu,*desktopicon")),
            Tasks {
                start_menu: false,
                desktop: true,
                path: false
            }
        );
        assert_eq!(
            resolve_tasks(d, Some(&[]), &[]),
            Tasks {
                start_menu: false,
                desktop: false,
                path: false
            }
        );
        let all = Tasks {
            start_menu: true,
            desktop: true,
            path: true,
        };
        assert_eq!(task_string(&all), "startmenu,desktopicon,addtopath");
        assert_eq!(
            resolve_tasks(d, Some(&task_list(&task_string(&all))), &[]),
            all
        );
    }

    #[test]
    fn quoted_args_survive_the_command_line() {
        assert_eq!(quote_arg("/SILENT"), "/SILENT");
        assert_eq!(
            quote_arg(r"/DIR=C:\Program Files\Floki"),
            r#""/DIR=C:\Program Files\Floki""#
        );
        assert_eq!(quote_arg(r"/DIR=C:\a b\"), r#""/DIR=C:\a b\\""#);
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(""), r#""""#);
    }

    #[test]
    fn path_entry_is_added_once_and_removed_in_every_spelling() {
        let dir = r"C:\Users\x\AppData\Local\Floki";
        assert_eq!(path_with("", dir).as_deref(), Some(dir));
        assert_eq!(
            path_with(r"C:\a;C:\b;", dir).as_deref(),
            Some(r"C:\a;C:\b;C:\Users\x\AppData\Local\Floki")
        );
        assert_eq!(
            path_with(r"C:\a;c:\users\x\appdata\local\floki\", dir),
            None
        );
        assert_eq!(
            path_without(r"C:\a;C:\Users\x\AppData\Local\Floki;C:\b", dir).as_deref(),
            Some(r"C:\a;C:\b")
        );
        assert_eq!(
            path_without(r#"C:\a;"c:\users\x\appdata\local\FLOKI\";C:\b"#, dir).as_deref(),
            Some(r"C:\a;C:\b")
        );
        assert_eq!(path_without(r"C:\a;C:\b", dir), None);
    }

    #[test]
    fn only_program_file_copies_are_leftovers() {
        for name in [
            "floki.exe.old",
            "flokid.exe.old-1a2b",
            "FLK.EXE.new",
            "LICENSE.old",
            "uninstall.ps1.old",
        ] {
            assert!(is_leftover(name), "{name}");
        }
        for name in [
            "index.bin",
            "mcp.json",
            "notes.old",
            "floki.exe",
            "flokid.log.old",
        ] {
            assert!(!is_leftover(name), "{name}");
        }
    }

    #[test]
    fn norm_compares_folders() {
        assert_eq!(
            norm(Path::new(r"\\?\D:\Apps\Floki\")),
            norm(Path::new(r"d:/apps/floki"))
        );
    }

    #[test]
    fn license_is_embedded() {
        assert!(LICENSE.contains("MIT License"));
    }

    /// The registry part in an isolated HKCU test root: the uninstall key,
    /// App Paths and PATH, then their removal keeps the other PATH entries.
    #[test]
    fn registry_round_trip_in_test_root() {
        let _g = ENV.lock().unwrap();
        let root = format!(r"Software\Floki.Test.Setup.{}", std::process::id());
        unsafe { std::env::set_var("FLOKI_SETUP_ROOT", &root) };
        let reg = Reg::new(Scope::CurrentUser);
        assert_eq!(reg.prefix, format!(r"{root}\User"));
        let h = HKEY_CURRENT_USER;
        set_sz(h, &reg.env_key(), "Path", r"C:\Other").unwrap();
        let dir = PathBuf::from(r"C:\Test Apps\Floki");
        let exe = dir.join(EXE);
        let tasks = Tasks {
            start_menu: true,
            desktop: true,
            path: true,
        };
        write_registry(&reg, &dir, &exe, &tasks).unwrap();
        set_path_entry(&reg, &dir, true).unwrap();
        set_path_entry(&reg, &dir, true).unwrap();
        let un = reg.key(UNINSTALL_KEY);
        assert_eq!(get_sz(h, &un, "DisplayName").as_deref(), Some("Floki"));
        assert_eq!(
            get_sz(h, &un, "DisplayVersion").as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            get_sz(h, &un, "Publisher").as_deref(),
            Some("Nikko Gonzales")
        );
        assert_eq!(
            get_sz(h, &un, "InstallLocation").as_deref(),
            Some(r"C:\Test Apps\Floki")
        );
        assert_eq!(
            get_sz(h, &un, "UninstallString").as_deref(),
            Some(r#""C:\Test Apps\Floki\floki.exe" /Uninstall"#)
        );
        assert_eq!(
            get_sz(h, &un, "QuietUninstallString").as_deref(),
            Some(r#""C:\Test Apps\Floki\floki.exe" /Uninstall /Silent"#)
        );
        assert_eq!(
            get_sz(h, &un, "DisplayIcon").as_deref(),
            Some(r"C:\Test Apps\Floki\floki.exe,0")
        );
        assert!(get_dword(h, &un, "EstimatedSize").is_some());
        assert_eq!(get_dword(h, &un, "NoModify"), Some(1));
        assert_eq!(reg.install_location(), Some(dir.clone()));
        assert_eq!(installed_dir(Scope::CurrentUser), Some(dir.clone()));
        assert_eq!(installed_dir(Scope::AllUsers), None);
        assert_eq!(
            reg.previous_tasks(),
            Some(task_list("startmenu,desktopicon,addtopath"))
        );
        assert_eq!(
            get_sz(h, &reg.key(APP_PATHS_KEY), "").as_deref(),
            Some(r"C:\Test Apps\Floki\floki.exe")
        );
        assert_eq!(
            get_string(h, &reg.env_key(), "Path"),
            Some((r"C:\Other;C:\Test Apps\Floki".to_string(), REG_SZ))
        );

        set_path_entry(&reg, &dir, false).unwrap();
        remove_registry(&reg);
        assert_eq!(
            get_sz(h, &reg.env_key(), "Path").as_deref(),
            Some(r"C:\Other")
        );
        assert!(get_sz(h, &un, "DisplayName").is_none());
        assert!(get_sz(h, &reg.key(APP_PATHS_KEY), "").is_none());
        unsafe { std::env::remove_var("FLOKI_SETUP_ROOT") };
        delete_tree(HKEY_CURRENT_USER, &root);
    }

    #[test]
    fn shortcut_points_at_the_target() {
        let dir = std::env::temp_dir().join(format!("floki-setup-lnk-{}", std::process::id()));
        let lnk = dir.join("sub").join("Floki.lnk");
        let target = std::env::current_exe().unwrap();
        create_shortcut(&lnk, &target).unwrap();
        let (link, file) = com::shell_link().unwrap();
        let l = wide(&lnk.to_string_lossy());
        let mut buf = [0u16; 1024];
        // SAFETY: live interface pointers; the buffer length is passed.
        let (loaded, got) = unsafe {
            (
                (file.vt().load)(file.raw(), l.as_ptr(), 0),
                (link.vt().get_path)(
                    link.raw(),
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    std::ptr::null_mut(),
                    0,
                ),
            )
        };
        assert!(loaded >= 0 && got >= 0);
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        assert_eq!(
            norm(Path::new(&String::from_utf16_lossy(&buf[..n]))),
            norm(&target)
        );
        drop((link, file));
        assert!(remove_file_any(&lnk));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn place_replaces_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("floki-setup-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.bin");
        std::fs::write(&src, b"new").unwrap();
        let dst = dir.join("flk.exe");
        std::fs::write(&dst, b"old").unwrap();
        place_copy(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        assert!(!dir.join("flk.exe.new").exists());
        // The same file: nothing to do.
        place_copy(&dst, &dst).unwrap();
        std::fs::write(dir.join("flk.exe.old-1"), b"x").unwrap();
        std::fs::write(dir.join("notes.old"), b"x").unwrap();
        remove_leftovers(&dir);
        assert!(!dir.join("flk.exe.old-1").exists());
        assert!(dir.join("notes.old").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Install, reinstall and uninstall end to end into a temp folder, with
    /// the registry, the shortcuts and the programs' source redirected.
    #[test]
    fn install_and_uninstall_end_to_end_in_isolation() {
        let _g = ENV.lock().unwrap();
        let base = std::env::temp_dir().join(format!("floki-setup-e2e-{}", std::process::id()));
        let (src, dir, links) = (
            base.join("src"),
            base.join("Program Floki"),
            base.join("links"),
        );
        std::fs::create_dir_all(&src).unwrap();
        for f in COMPANIONS {
            std::fs::write(src.join(f), format!("{f} bytes")).unwrap();
        }
        let root = format!(r"Software\Floki.Test.E2E.{}", std::process::id());
        unsafe {
            std::env::set_var("FLOKI_SETUP_ROOT", &root);
            std::env::set_var("FLOKI_SETUP_LINKS", &links);
            std::env::set_var("FLOKI_SETUP_OFFLINE_DIR", &src);
        }
        let o = parse(&args(&[
            "/S",
            &format!("/DIR={}", dir.display()),
            "/TASKS=startmenu,desktopicon,addtopath",
        ]));
        let plan = initial_plan(&o);
        assert_eq!(plan.scope, Scope::CurrentUser);
        assert!(!plan.launch);
        execute_install(&plan, &o, &|_| {}).unwrap();
        assert!(dir.join(EXE).is_file());
        assert_eq!(
            std::fs::read_to_string(dir.join("flokid.exe")).unwrap(),
            "flokid.exe bytes"
        );
        assert!(dir.join("flk.exe").is_file() && dir.join("LICENSE").is_file());
        assert!(links.join("Programs").join("Floki.lnk").is_file());
        assert!(links.join("Desktop").join("Floki.lnk").is_file());
        assert_eq!(
            find_install(None).map(|(s, d)| (s, norm(&d))),
            Some((Scope::CurrentUser, norm(&dir)))
        );
        // A reinstall without the desktop shortcut removes it.
        let o2 = parse(&args(&["/S", "/TASKS=startmenu"]));
        let plan2 = initial_plan(&o2);
        assert_eq!(norm(&plan2.dir), norm(&dir));
        execute_install(&plan2, &o2, &|_| {}).unwrap();
        assert!(!links.join("Desktop").join("Floki.lnk").exists());

        // User state in the folder survives the uninstall.
        std::fs::write(dir.join("index.bin"), b"state").unwrap();
        std::fs::write(dir.join("README.md"), b"doc").unwrap();
        execute_uninstall(Scope::CurrentUser, &dir, &o2).unwrap();
        assert!(!links.join("Programs").join("Floki.lnk").exists());
        assert_eq!(find_install(None), None);
        for f in PROGRAM_FILES {
            assert!(!dir.join(f).exists(), "{f} left");
        }
        assert_eq!(std::fs::read(dir.join("index.bin")).unwrap(), b"state");
        // With the state gone, the empty folder goes too.
        std::fs::remove_file(dir.join("index.bin")).unwrap();
        uninstall(Scope::CurrentUser, &dir).unwrap();
        assert!(!dir.exists(), "the empty folder goes");
        unsafe {
            std::env::remove_var("FLOKI_SETUP_ROOT");
            std::env::remove_var("FLOKI_SETUP_LINKS");
            std::env::remove_var("FLOKI_SETUP_OFFLINE_DIR");
        }
        delete_tree(HKEY_CURRENT_USER, &root);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_offline_dir_without_the_programs_is_an_error() {
        let o = Options {
            source_dir: Some(
                std::env::temp_dir()
                    .join("floki-no-such-dir")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..Options::default()
        };
        assert!(matches!(local_source(&o), Some(Err(_))));
    }
}
