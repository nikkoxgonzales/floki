//! Release assets on GitHub: names, HTTPS requests (WinHTTP), SHA-256
//! (BCrypt), `SHA256SUMS.txt` and ZIP extraction. Setup (`setup.rs`) and
//! the updater (`update.rs`) share it.
//!
//! A release `v<ver>` carries `floki-v<ver>-windows-x64.zip` (floki.exe,
//! flokid.exe, flk.exe, README.md, LICENSE), `Floki-<ver>-setup.exe` (a plain
//! copy of floki.exe) and `SHA256SUMS.txt`. Downloads go only to this
//! repository's release URLs and are checked against `SHA256SUMS.txt` before
//! any byte reaches the disk.

pub const REPO: &str = "nikkoxgonzales/floki";
pub const REPO_URL: &str = "https://github.com/nikkoxgonzales/floki";
/// Every download URL starts with this.
const TRUSTED_PREFIX: &str = "https://github.com/nikkoxgonzales/floki/releases/";
pub const SUMS_ASSET: &str = "SHA256SUMS.txt";
/// The programs of a release and of an install, `floki.exe` first.
pub const BINARIES: [&str; 3] = ["floki.exe", "flokid.exe", "flk.exe"];
/// Documents the ZIP also carries (optional: an install works without them).
pub const DOCS: [&str; 2] = ["README.md", "LICENSE"];
/// A release ZIP is a few MB; this cap only stops a runaway reply.
const MAX_DOWNLOAD: usize = 256 << 20;

/// This build's version.
pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// "v1.2.3" and " 1.2.3 " give "1.2.3".
pub fn bare(version: &str) -> &str {
    version.trim().trim_start_matches(['v', 'V'])
}

pub fn zip_asset(version: &str) -> String {
    format!("floki-v{}-windows-x64.zip", bare(version))
}

pub fn releases_page() -> String {
    format!("{REPO_URL}/releases/latest")
}

pub fn release_page(tag: &str) -> String {
    if is_valid_tag(tag) {
        format!("{REPO_URL}/releases/tag/{tag}")
    } else {
        releases_page()
    }
}

/// A tag or version that is safe in a URL path, a script and a file name.
pub fn is_valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && !tag.contains("..")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

/// Downloads and the browser fallback only go to this repository's releases.
pub fn is_trusted_url(url: &str) -> bool {
    url.starts_with(TRUSTED_PREFIX)
        && !url.contains("..")
        && !url.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '"' | '\'' | ' ' | '`' | ';' | '|' | '&' | '%' | '<' | '>'
                )
        })
}

/// `https://github.com/<repo>/releases/download/v<ver>/<asset>`.
pub fn download_url(version: &str, asset: &str) -> Result<String, String> {
    let v = bare(version);
    if !is_valid_tag(v) {
        return Err(format!("{version:?} is not a release version."));
    }
    let url = format!("{REPO_URL}/releases/download/v{v}/{asset}");
    if is_trusted_url(&url) {
        Ok(url)
    } else {
        Err(format!("{url} is not a Floki release address."))
    }
}

/// The SHA-256 (lowercase hex) that a `SHA256SUMS.txt` lists for `name`.
/// Accepts the `sha256sum` text and binary forms (`<hash>  name`,
/// `<hash> *name`) and a folder before the name.
pub fn expected_sha256(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
        (hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && file.eq_ignore_ascii_case(name))
        .then(|| hash.to_ascii_lowercase())
    })
}

/// The files of a ZIP archive whose base names are in `wanted`
/// (case-insensitive), as `(name from wanted, bytes)`. Stored and deflated
/// entries; no ZIP64 (a release ZIP is far below 4 GB). Only the base name
/// is used, so an entry path can never leave the target folder.
pub fn unzip(zip: &[u8], wanted: &[&str]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let u16_at = |o: usize| {
        zip.get(o..o + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    let u32_at = |o: usize| {
        zip.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let bad = || "The release archive is damaged.".to_string();
    if zip.len() < 22 {
        return Err(bad());
    }
    let first = zip.len().saturating_sub(22 + 0xFFFF);
    let eocd = (first..=zip.len() - 22)
        .rev()
        .find(|&i| u32_at(i) == Some(0x0605_4b50))
        .ok_or_else(bad)?;
    let count = u16_at(eocd + 10).ok_or_else(bad)?;
    let mut at = u32_at(eocd + 16).ok_or_else(bad)?;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for _ in 0..count {
        if u32_at(at) != Some(0x0201_4b50) {
            return Err(bad());
        }
        let field = |o: usize| u32_at(at + o).ok_or_else(bad);
        let short = |o: usize| u16_at(at + o).ok_or_else(bad);
        let (method, packed, size) = (short(10)?, field(20)?, field(24)?);
        let (name_len, extra_len, comment_len, local) =
            (short(28)?, short(30)?, short(32)?, field(42)?);
        let name = zip.get(at + 46..at + 46 + name_len).ok_or_else(bad)?;
        let name = String::from_utf8_lossy(name).into_owned();
        at += 46 + name_len + extra_len + comment_len;
        let base = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        let Some(want) = wanted.iter().find(|w| w.eq_ignore_ascii_case(base)) else {
            continue;
        };
        if out.iter().any(|(n, _)| n == want) {
            continue;
        }
        if u32_at(local) != Some(0x0403_4b50) {
            return Err(bad());
        }
        let start = local
            + 30
            + u16_at(local + 26).ok_or_else(bad)?
            + u16_at(local + 28).ok_or_else(bad)?;
        let data = zip.get(start..start + packed).ok_or_else(bad)?;
        let bytes = match method {
            0 => data.to_vec(),
            8 => {
                miniz_oxide::inflate::decompress_to_vec_with_limit(data, size).map_err(|_| bad())?
            }
            m => return Err(format!("{base}: compression method {m} is not supported.")),
        };
        if bytes.len() != size {
            return Err(bad());
        }
        out.push(((*want).to_string(), bytes));
    }
    Ok(out)
}

/// SHA-256 of `data`, lowercase hex.
#[cfg(windows)]
pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let len =
        u32::try_from(data.len()).map_err(|_| "The file is too large to check.".to_string())?;
    let mut out = [0u8; 32];
    // SAFETY: the SHA-256 pseudo-handle needs no open; the input and output
    // lengths are the lengths of the buffers.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            data.as_ptr(),
            len,
            out.as_mut_ptr(),
            32,
        )
    };
    if status < 0 {
        return Err(format!("SHA-256 failed (status {status:#x})."));
    }
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads the release ZIP of `version`, checks its SHA-256 against the
/// release's `SHA256SUMS.txt` and returns the files of `required` (an
/// error when one is missing) and of `optional`.
#[cfg(windows)]
pub fn fetch(
    version: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let zip_name = zip_asset(version);
    let sums = http::get(&download_url(version, SUMS_ASSET)?, 1 << 20)?;
    let sums = String::from_utf8_lossy(&sums);
    let expected = expected_sha256(&sums, &zip_name)
        .ok_or_else(|| format!("{SUMS_ASSET} does not list {zip_name}."))?;
    let zip = http::get(&download_url(version, &zip_name)?, MAX_DOWNLOAD)?;
    if sha256_hex(&zip)? != expected {
        return Err(format!(
            "{zip_name} failed the SHA-256 check. Nothing was changed."
        ));
    }
    let wanted: Vec<&str> = required.iter().chain(optional).copied().collect();
    let files = unzip(&zip, &wanted)?;
    if let Some(missing) = required
        .iter()
        .find(|r| !files.iter().any(|(n, _)| n == *r))
    {
        return Err(format!("{zip_name} has no {missing}."));
    }
    Ok(files)
}

/// HTTPS requests through WinHTTP (the system proxy, TLS and certificate
/// store; no extra crate).
#[cfg(windows)]
pub mod http {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Closes a WinHTTP handle when dropped.
    struct Handle(*mut core::ffi::c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle from WinHttpOpen/Connect/OpenRequest, closed once.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    /// One reply: status, `Location` header and (up to the cap) the body.
    pub struct Reply {
        pub status: u32,
        pub location: Option<String>,
        pub body: Vec<u8>,
    }

    /// `https://host/path` → (host, path).
    pub fn split_https(url: &str) -> Result<(&str, &str), String> {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| format!("{url} is not an https:// address."))?;
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if host.is_empty() || host.contains(['@', ':', ' ']) {
            return Err(format!("{url} has no valid host."));
        }
        Ok((host, if path.is_empty() { "/" } else { path }))
    }

    fn fail(what: &str) -> String {
        // SAFETY: no preconditions.
        format!("{what} failed (error {}).", unsafe { GetLastError() })
    }

    /// One HTTPS request. `follow`: WinHTTP follows redirects (never
    /// https→http). `max`: the body cap; 0 reads no body.
    pub fn request(
        method: &str,
        url: &str,
        follow: bool,
        accept: Option<&str>,
        max: usize,
    ) -> Result<Reply, String> {
        let (host, path) = split_https(url)?;
        let agent = wide(&format!("Floki/{}", super::current()));
        // SAFETY: every pointer is a NUL-terminated buffer that outlives the
        // call; each handle is closed by its guard, children before parents
        // (reverse declaration order).
        unsafe {
            let session = Handle(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            ));
            if session.0.is_null() {
                return Err(fail("Starting WinHTTP"));
            }
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
            let host_w = wide(host);
            let conn = Handle(WinHttpConnect(
                session.0,
                host_w.as_ptr(),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            ));
            if conn.0.is_null() {
                return Err(fail(&format!("Connecting to {host}")));
            }
            let (verb, path_w) = (wide(method), wide(path));
            let req = Handle(WinHttpOpenRequest(
                conn.0,
                verb.as_ptr(),
                path_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ));
            if req.0.is_null() {
                return Err(fail("Opening the request"));
            }
            if !follow {
                let off = WINHTTP_DISABLE_REDIRECTS;
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&raw const off).cast(),
                    4,
                );
            }
            if let Some(a) = accept {
                let h = wide(&format!("Accept: {a}\r\n"));
                WinHttpAddRequestHeaders(req.0, h.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD);
            }
            if WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0
            {
                return Err(fail(&format!("Reaching {host}")));
            }
            let mut status = 0u32;
            let mut size = 4u32;
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&raw mut status).cast(),
                &mut size,
                std::ptr::null_mut(),
            );
            let mut location = None;
            let mut bytes = 0u32;
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_LOCATION,
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut bytes,
                std::ptr::null_mut(),
            );
            if bytes >= 2 {
                let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
                if WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    std::ptr::null(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                    std::ptr::null_mut(),
                ) != 0
                {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    location = Some(String::from_utf16_lossy(&buf[..len]));
                }
            }
            let mut body = Vec::new();
            let mut chunk = [0u8; 16384];
            while max > body.len() {
                let mut got = 0u32;
                if WinHttpReadData(
                    req.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as u32,
                    &mut got,
                ) == 0
                {
                    return Err(fail("Reading the reply"));
                }
                if got == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..got as usize]);
                if body.len() > max {
                    return Err(format!("The reply from {host} is too large."));
                }
            }
            Ok(Reply {
                status,
                location,
                body,
            })
        }
    }

    /// GET that follows redirects and wants 200.
    pub fn get(url: &str, max: usize) -> Result<Vec<u8>, String> {
        let r = request("GET", url, true, None, max)?;
        match r.status {
            200 => Ok(r.body),
            404 => Err(format!("{url} was not found (HTTP 404).")),
            403 | 429 => Err("GitHub is limiting requests right now. Try again later.".into()),
            s => Err(format!("GitHub answered HTTP {s} for {url}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_follow_the_release_contract() {
        assert_eq!(zip_asset("v0.2.0"), "floki-v0.2.0-windows-x64.zip");
        assert_eq!(zip_asset("0.2.0"), "floki-v0.2.0-windows-x64.zip");
        assert_eq!(
            download_url("0.2.0", SUMS_ASSET).unwrap(),
            "https://github.com/nikkoxgonzales/floki/releases/download/v0.2.0/SHA256SUMS.txt"
        );
        assert_eq!(
            release_page("v0.2.0"),
            "https://github.com/nikkoxgonzales/floki/releases/tag/v0.2.0"
        );
    }

    #[test]
    fn hostile_versions_never_reach_a_url() {
        for v in [
            "0.2.0;calc",
            "../x",
            "0.2 0",
            "",
            "v",
            "0.2.0/../../x",
            "0.2.0&x",
        ] {
            assert!(download_url(v, SUMS_ASSET).is_err(), "{v}");
        }
        assert_eq!(release_page("v1;calc"), releases_page());
    }

    #[test]
    fn only_this_repository_is_trusted() {
        assert!(is_trusted_url(
            "https://github.com/nikkoxgonzales/floki/releases/download/v0.2.0/SHA256SUMS.txt"
        ));
        assert!(!is_trusted_url(
            "https://github.com/other/floki/releases/download/v0.2.0/x.zip"
        ));
        assert!(!is_trusted_url(
            "https://github.com.evil.example/nikkoxgonzales/floki/releases/x"
        ));
        assert!(!is_trusted_url(
            "https://github.com/nikkoxgonzales/floki/releases/download/v0.2.0/../x"
        ));
        assert!(!is_trusted_url(
            "http://github.com/nikkoxgonzales/floki/releases/x"
        ));
    }

    #[test]
    fn sums_file_lists_the_zip_hash() {
        let h = "AB".repeat(32);
        let sums = format!(
            "{}  Floki-0.2.0-setup.exe\n{h} *floki-v0.2.0-windows-x64.zip\r\nnot a line\n",
            "cd".repeat(32)
        );
        assert_eq!(
            expected_sha256(&sums, "floki-v0.2.0-windows-x64.zip"),
            Some("ab".repeat(32))
        );
        assert_eq!(
            expected_sha256(&sums, "FLOKI-0.2.0-SETUP.EXE"),
            Some("cd".repeat(32))
        );
        assert_eq!(
            expected_sha256(&format!("{h}  ./dist/x.zip"), "x.zip"),
            Some("ab".repeat(32))
        );
        assert_eq!(expected_sha256(&sums, "missing.zip"), None);
        assert_eq!(expected_sha256("abc  x.zip", "x.zip"), None);
    }

    /// A ZIP with one stored and one deflated entry, in a folder.
    fn sample_zip() -> Vec<u8> {
        let entries: [(&str, u16, Vec<u8>); 3] = [
            ("floki-v0.2.0/flk.exe", 0, b"flk bytes".to_vec()),
            ("floki-v0.2.0/flokid.exe", 8, b"flokid ".repeat(50)),
            ("floki-v0.2.0/", 0, Vec::new()),
        ];
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, method, data) in &entries {
            let packed = if *method == 8 {
                miniz_oxide::deflate::compress_to_vec(data, 6)
            } else {
                data.clone()
            };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0u8; 8]); // time, date, crc
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&packed);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20, 0, 20, 0, 0, 0]);
            central.extend(method.to_le_bytes());
            central.extend([0u8; 8]);
            central.extend((packed.len() as u32).to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0u8; 12]); // extra, comment, disk, attrs
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let cd_at = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_at.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    #[test]
    fn unzip_reads_stored_and_deflated_entries_by_base_name() {
        let files = unzip(&sample_zip(), &["FLOKID.EXE", "flk.exe", "README.md"]).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.contains(&("flk.exe".to_string(), b"flk bytes".to_vec())));
        assert!(files.contains(&("FLOKID.EXE".to_string(), b"flokid ".repeat(50))));
    }

    #[test]
    fn unzip_refuses_a_damaged_archive() {
        let mut zip = sample_zip();
        assert!(unzip(&zip[..zip.len() - 30], &["flk.exe"]).is_err());
        assert!(unzip(b"PK", &["flk.exe"]).is_err());
        // A size that does not match the inflated data.
        let at = zip.len()
            - 22
            - 46 * 3
            - "floki-v0.2.0/flk.exe".len()
            - "floki-v0.2.0/flokid.exe".len()
            - "floki-v0.2.0/".len();
        zip[at + 24] ^= 1;
        assert!(unzip(&zip, &["flk.exe"]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn sha256_matches_the_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[cfg(windows)]
    #[test]
    fn https_urls_split_into_host_and_path() {
        assert_eq!(
            http::split_https("https://github.com/a/b").unwrap(),
            ("github.com", "/a/b")
        );
        assert_eq!(
            http::split_https("https://github.com").unwrap(),
            ("github.com", "/")
        );
        assert!(http::split_https("http://github.com/a").is_err());
        assert!(http::split_https("https://user@github.com/a").is_err());
    }
}
