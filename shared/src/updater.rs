//! Zero-dependency GitHub release update checker via Windows `winhttp.dll`.
//!
//! Checks `https://api.github.com/repos/99f9/PhoenixStereo/releases/latest`
//! (with redirect fallback on `github.com/.../releases/latest` if API rate-limited).

use core::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_OWNER: &str = "99f9";
pub const GITHUB_REPO: &str = "PhoenixStereo";
pub const GITHUB_REPO_URL: &str = "https://github.com/99f9/PhoenixStereo";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/99f9/PhoenixStereo/releases/latest";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateImportance {
    /// Mandatory update (`{critical}`): user must update to continue using Phoenix Stereo.
    Critical,
    /// Recommended update (`{recommended}`, default): shown in UI with option to continue.
    Recommended,
    /// Minor/early hotfix (`{hotfix}`): completely silent in UI; still available via `update.ps1` / `--check-update`.
    Hotfix,
}

impl UpdateImportance {
    pub fn label(self) -> &'static str {
        match self {
            Self::Critical => "CRITICAL",
            Self::Recommended => "RECOMMENDED",
            Self::Hotfix => "HOTFIX",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Currently running version (e.g. `"v1.1.1"`).
    pub current_version: String,
    /// Latest GitHub release tag (e.g. `"v1.2.0"`).
    pub latest_version: String,
    /// Direct URL to the GitHub release page.
    pub release_url: String,
    /// Optional short message extracted from `[...]` in the GitHub release description.
    pub message: Option<String>,
    /// Release importance extracted from `{critical}` / `{recommended}` / `{hotfix}`.
    pub importance: UpdateImportance,
    /// Direct `.zip` asset download URL for 1-click in-app auto-update.
    pub zip_download_url: Option<String>,
    /// Direct `phoenix-stereo.exe` asset download URL (when release publishes standalone binaries).
    pub exe_download_url: Option<String>,
    /// Direct `phoenix_stereo_hook.dll` asset download URL (when release publishes standalone binaries).
    pub dll_download_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate,
    UpdateAvailable(UpdateInfo),
    NoReleaseYet,
    Error(String),
}

/// Formats a version string consistently with a leading `v` (e.g. `"1.0.0"` -> `"v1.0.0"`).
pub fn format_tag(v: &str) -> String {
    let trimmed = v.trim();
    if trimmed.starts_with('v') || trimmed.starts_with('V') {
        format!("v{}", &trimmed[1..])
    } else {
        format!("v{trimmed}")
    }
}

/// Parses a semantic version string (`"v1.2.3"`, `"1.2"`, `"v1.2.3-rc1"`) into `(major, minor, patch)`.
pub fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let clean = s.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts
        .next()
        .map(|p| p.parse::<u32>().ok())
        .unwrap_or(Some(0))?;
    let patch = parts
        .next()
        .map(|p| p.parse::<u32>().ok())
        .unwrap_or(Some(0))?;
    Some((major, minor, patch))
}

/// Returns `true` if `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Extracts a top-level (or first) JSON string field value for `key` (minimal zero-dep parser).
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0usize;
    while let Some(rel) = json[search_from..].find(&needle) {
        let after_key = search_from + rel + needle.len();
        let rest = json[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val_part = after_colon.trim_start();
            if let Some(after_quote) = val_part.strip_prefix('"') {
                let mut out = String::new();
                let mut chars = after_quote.chars();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => return Some(out),
                        '\\' => {
                            if let Some(esc) = chars.next() {
                                match esc {
                                    '"' => out.push('"'),
                                    '\\' => out.push('\\'),
                                    '/' => out.push('/'),
                                    'n' => out.push('\n'),
                                    'r' => out.push('\r'),
                                    't' => out.push('\t'),
                                    other => out.push(other),
                                }
                            }
                        }
                        other => out.push(other),
                    }
                }
            }
        }
        search_from = after_key;
    }
    None
}

/// Extracts the first short release announcement wrapped in `[...]` from a GitHub release `body`.
///
/// Automatically skips markdown links (`[text](url)`), markdown reference links (`[text][id]`),
/// and task-list checkboxes (`[ ]`, `[x]`, `[X]`). Whitespace is normalized and long messages
/// are truncated cleanly at 120 characters.
pub fn extract_release_message(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            // Skip image embeds `![alt](url)`
            let is_image = i > 0 && bytes[i - 1] == b'!';
            if let Some(rel_close) = body[i + 1..].find(']') {
                let close = i + 1 + rel_close;
                let next_byte = bytes.get(close + 1).copied();
                let is_md_link = matches!(next_byte, Some(b'(') | Some(b'['));
                let inner = &body[i + 1..close];
                let nested = inner.contains('[');
                let trimmed = inner.trim();
                let is_checkbox = trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("x")
                    || trimmed == "-";

                if !is_image && !is_md_link && !nested && !is_checkbox {
                    let collapsed: String =
                        trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
                    if collapsed.chars().count() >= 2 {
                        let clipped = if collapsed.chars().count() > 120 {
                            let mut s: String = collapsed.chars().take(117).collect();
                            s.push_str("...");
                            s
                        } else {
                            collapsed
                        };
                        return Some(clipped);
                    }
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Extracts the release importance level from `{critical}`, `{recommended}`, or `{hotfix}`
/// in a GitHub release `body` (case-insensitive; also accepts `{importance:...}` and `{recommanded}`).
/// Defaults to `UpdateImportance::Recommended` when no tag is specified.
pub fn extract_release_importance(body: &str) -> UpdateImportance {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel_close) = body[i + 1..].find('}') {
                let close = i + 1 + rel_close;
                let raw = body[i + 1..close].trim().to_ascii_lowercase();
                let token = raw
                    .strip_prefix("importance:")
                    .or_else(|| raw.strip_prefix("level:"))
                    .unwrap_or(&raw)
                    .trim();
                match token {
                    "critical" | "required" | "mandatory" => return UpdateImportance::Critical,
                    "recommended" | "recommanded" => return UpdateImportance::Recommended,
                    "hotfix" | "silent" | "minor" => return UpdateImportance::Hotfix,
                    _ => {}
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    UpdateImportance::Recommended
}

/// Extracts the first `.zip` asset `browser_download_url` from a GitHub release JSON response.
pub fn extract_zip_asset_url(json: &str) -> Option<String> {
    let needle = "\"browser_download_url\"";
    let mut from = 0usize;
    while let Some(rel) = json[from..].find(needle) {
        let after = from + rel + needle.len();
        if let Some(url) = extract_json_string(&json[from + rel..], "browser_download_url") {
            if url.starts_with("https://") && url.to_ascii_lowercase().ends_with(".zip") {
                return Some(url);
            }
        }
        from = after;
    }
    None
}

/// Extracts direct standalone `phoenix-stereo.exe` and `phoenix_stereo_hook.dll` asset URLs
/// from a GitHub release JSON response (for releases that publish binaries without a `.zip`).
pub fn extract_direct_asset_urls(json: &str) -> (Option<String>, Option<String>) {
    let needle = "\"browser_download_url\"";
    let mut from = 0usize;
    let mut exe_url = None;
    let mut dll_url = None;
    while let Some(rel) = json[from..].find(needle) {
        let after = from + rel + needle.len();
        if let Some(url) = extract_json_string(&json[from + rel..], "browser_download_url") {
            if url.starts_with("https://") {
                let lower = url.to_ascii_lowercase();
                if exe_url.is_none() && lower.ends_with("/phoenix-stereo.exe") {
                    exe_url = Some(url);
                } else if dll_url.is_none() && lower.ends_with("/phoenix_stereo_hook.dll") {
                    dll_url = Some(url);
                }
            }
        }
        from = after;
    }
    (exe_url, dll_url)
}

/// Parsed metadata and asset URLs from a GitHub `/releases/latest` JSON response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedGitHubRelease {
    pub tag: String,
    pub html_url: String,
    pub message: Option<String>,
    pub importance: UpdateImportance,
    pub zip_url: Option<String>,
    pub exe_url: Option<String>,
    pub dll_url: Option<String>,
}

/// Parses tag, release URL, optional `[message]`, `{importance}`, and asset download URLs
/// from a GitHub `/releases/latest` JSON response.
pub fn parse_github_release_json(json: &str) -> Option<ParsedGitHubRelease> {
    let tag = extract_json_string(json, "tag_name")?;
    if tag.trim().is_empty() {
        return None;
    }
    let html_url = extract_json_string(json, "html_url")
        .filter(|u| u.starts_with("https://github.com/"))
        .unwrap_or_else(|| GITHUB_RELEASES_URL.to_string());
    let body = extract_json_string(json, "body");
    let message = body.as_deref().and_then(extract_release_message);
    let importance = body
        .as_deref()
        .map(extract_release_importance)
        .unwrap_or(UpdateImportance::Recommended);
    let zip_url = extract_zip_asset_url(json);
    let (exe_url, dll_url) = extract_direct_asset_urls(json);
    Some(ParsedGitHubRelease {
        tag,
        html_url,
        message,
        importance,
        zip_url,
        exe_url,
        dll_url,
    })
}

/// Extracts the release tag from a `https://github.com/<owner>/<repo>/releases/tag/<TAG>` URL.
pub fn parse_tag_from_redirect_url(url: &str) -> Option<String> {
    let idx = url.find("/releases/tag/")?;
    let tail = &url[idx + "/releases/tag/".len()..];
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

// ---------------------------------------------------------------------------
// WinHTTP FFI (zero external crates; built into Windows)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod winhttp {
    use super::c_void;

    pub type HINTERNET = *mut c_void;
    pub type BOOL = i32;
    pub type DWORD = u32;
    pub type WORD = u16;

    pub const FALSE: BOOL = 0;
    pub const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: DWORD = 4;
    pub const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: DWORD = 0;
    pub const INTERNET_DEFAULT_HTTPS_PORT: WORD = 443;
    pub const WINHTTP_FLAG_SECURE: DWORD = 0x0080_0000;

    pub const WINHTTP_QUERY_STATUS_CODE: DWORD = 19;
    pub const WINHTTP_QUERY_LOCATION: DWORD = 33;
    pub const WINHTTP_QUERY_FLAG_NUMBER: DWORD = 0x2000_0000;

    pub const WINHTTP_OPTION_DISABLE_FEATURE: DWORD = 63;
    pub const WINHTTP_DISABLE_REDIRECTS: DWORD = 0x0000_0002;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetLastError() -> DWORD;
    }

    #[link(name = "winhttp")]
    unsafe extern "system" {
        pub fn WinHttpOpen(
            pszAgentW: *const u16,
            dwAccessType: DWORD,
            pszProxyW: *const u16,
            pszProxyBypassW: *const u16,
            dwFlags: DWORD,
        ) -> HINTERNET;
        pub fn WinHttpSetTimeouts(
            hInternet: HINTERNET,
            nResolveTimeout: i32,
            nConnectTimeout: i32,
            nSendTimeout: i32,
            nReceiveTimeout: i32,
        ) -> BOOL;
        pub fn WinHttpConnect(
            hSession: HINTERNET,
            pswzServerName: *const u16,
            nServerPort: WORD,
            dwReserved: DWORD,
        ) -> HINTERNET;
        pub fn WinHttpOpenRequest(
            hConnect: HINTERNET,
            pwszVerb: *const u16,
            pwszObjectName: *const u16,
            pwszVersion: *const u16,
            pwszReferrer: *const u16,
            ppwszAcceptTypes: *const *const u16,
            dwFlags: DWORD,
        ) -> HINTERNET;
        pub fn WinHttpSetOption(
            hInternet: HINTERNET,
            dwOption: DWORD,
            lpBuffer: *const c_void,
            dwBufferLength: DWORD,
        ) -> BOOL;
        pub fn WinHttpSendRequest(
            hRequest: HINTERNET,
            lpszHeaders: *const u16,
            dwHeadersLength: DWORD,
            lpOptional: *mut c_void,
            dwOptionalLength: DWORD,
            dwTotalLength: DWORD,
            dwContext: usize,
        ) -> BOOL;
        pub fn WinHttpReceiveResponse(hRequest: HINTERNET, lpReserved: *mut c_void) -> BOOL;
        pub fn WinHttpQueryHeaders(
            hRequest: HINTERNET,
            dwInfoLevel: DWORD,
            pwszName: *const u16,
            lpBuffer: *mut c_void,
            lpdwBufferLength: *mut DWORD,
            lpdwIndex: *mut DWORD,
        ) -> BOOL;
        pub fn WinHttpQueryDataAvailable(
            hRequest: HINTERNET,
            lpdwNumberOfBytesAvailable: *mut DWORD,
        ) -> BOOL;
        pub fn WinHttpReadData(
            hRequest: HINTERNET,
            lpBuffer: *mut c_void,
            dwNumberOfBytesToRead: DWORD,
            lpdwNumberOfBytesRead: *mut DWORD,
        ) -> BOOL;
        pub fn WinHttpCloseHandle(hInternet: HINTERNET) -> BOOL;
    }
}

#[cfg(windows)]
fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

#[cfg(windows)]
struct HttpResponse {
    status: u32,
    location: Option<String>,
    body: String,
}

#[cfg(windows)]
fn https_get(
    host: &str,
    path: &str,
    extra_headers: Option<&str>,
    follow_redirects: bool,
    read_body: bool,
) -> Result<HttpResponse, String> {
    use winhttp::*;

    let agent = wide_z(&format!("PhoenixStereo/{APP_VERSION}"));
    let mut session = unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            core::ptr::null(),
            core::ptr::null(),
            0,
        )
    };
    if session.is_null() {
        session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                core::ptr::null(),
                core::ptr::null(),
                0,
            )
        };
    }
    if session.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }

    unsafe {
        WinHttpSetTimeouts(session, 4000, 5000, 5000, 6000);
    }

    let host_w = wide_z(host);
    let conn = unsafe { WinHttpConnect(session, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
    if conn.is_null() {
        unsafe { WinHttpCloseHandle(session) };
        return Err(format!("WinHttpConnect({host}) failed"));
    }

    let verb = wide_z("GET");
    let path_w = wide_z(path);
    let req = unsafe {
        WinHttpOpenRequest(
            conn,
            verb.as_ptr(),
            path_w.as_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req.is_null() {
        unsafe {
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
        }
        return Err("WinHttpOpenRequest failed".to_string());
    }

    if !follow_redirects {
        let flag = WINHTTP_DISABLE_REDIRECTS;
        unsafe {
            WinHttpSetOption(
                req,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&flag as *const DWORD) as *const c_void,
                core::mem::size_of::<DWORD>() as DWORD,
            );
        }
    }

    let hdr_w = extra_headers.map(wide_z);
    let (hdr_ptr, hdr_len) = match &hdr_w {
        Some(v) => (v.as_ptr(), (v.len() - 1) as DWORD),
        None => (core::ptr::null(), 0),
    };

    let sent = unsafe {
        WinHttpSendRequest(
            req,
            hdr_ptr,
            hdr_len,
            core::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    if sent == FALSE {
        unsafe {
            WinHttpCloseHandle(req);
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
        }
        return Err("WinHttpSendRequest failed (offline or blocked)".to_string());
    }

    if unsafe { WinHttpReceiveResponse(req, core::ptr::null_mut()) } == FALSE {
        unsafe {
            WinHttpCloseHandle(req);
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
        }
        return Err("WinHttpReceiveResponse failed".to_string());
    }

    let mut status: DWORD = 0;
    let mut status_len = core::mem::size_of::<DWORD>() as DWORD;
    unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            core::ptr::null(),
            (&mut status as *mut DWORD) as *mut c_void,
            &mut status_len,
            core::ptr::null_mut(),
        );
    }

    // Optional Location header (for redirect fallback)
    let mut loc_buf = [0u16; 512];
    let mut loc_bytes = (loc_buf.len() * 2) as DWORD;
    let loc_ok = unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_LOCATION,
            core::ptr::null(),
            loc_buf.as_mut_ptr() as *mut c_void,
            &mut loc_bytes,
            core::ptr::null_mut(),
        )
    };
    let location = if loc_ok != FALSE && loc_bytes > 0 {
        let chars = (loc_bytes as usize) / 2;
        let s = String::from_utf16_lossy(&loc_buf[..chars.min(loc_buf.len())]);
        Some(s.trim_end_matches('\0').to_string())
    } else {
        None
    };

    let mut body_bytes = Vec::new();
    if read_body {
        // Cap response read at 256 KB to keep memory bounded
        while body_bytes.len() < 256 * 1024 {
            let mut avail: DWORD = 0;
            if unsafe { WinHttpQueryDataAvailable(req, &mut avail) } == FALSE || avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(16 * 1024);
            let mut chunk = vec![0u8; to_read];
            let mut read_n: DWORD = 0;
            if unsafe {
                WinHttpReadData(
                    req,
                    chunk.as_mut_ptr() as *mut c_void,
                    to_read as DWORD,
                    &mut read_n,
                )
            } == FALSE
                || read_n == 0
            {
                break;
            }
            body_bytes.extend_from_slice(&chunk[..read_n as usize]);
        }
    }

    unsafe {
        WinHttpCloseHandle(req);
        WinHttpCloseHandle(conn);
        WinHttpCloseHandle(session);
    }

    Ok(HttpResponse {
        status,
        location,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    })
}

/// Checks GitHub (`https://github.com/99f9/PhoenixStereo`) for a newer release than `current`.
#[cfg(windows)]
pub fn check_for_update_against(current: &str) -> UpdateCheckResult {
    let api_path = format!("/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");
    let headers = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n";

    let parsed = match https_get("api.github.com", &api_path, Some(headers), true, true) {
        Ok(resp) if resp.status == 200 => match parse_github_release_json(&resp.body) {
            Some(p) => p,
            None => return UpdateCheckResult::Error("unexpected GitHub release JSON".to_string()),
        },
        Ok(resp) if resp.status == 404 => return UpdateCheckResult::NoReleaseYet,
        Ok(_) | Err(_) => {
            // Fallback: check github.com /releases/latest 302 redirect (no API rate limits)
            let web_path = format!("/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");
            match https_get("github.com", &web_path, None, false, false) {
                Ok(resp) if (300..400).contains(&resp.status) => {
                    if let Some(loc) = resp.location {
                        if let Some(tag) = parse_tag_from_redirect_url(&loc) {
                            let ft = format_tag(&tag);
                            let guess_zip = format!(
                                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{ft}/PhoenixStereo-{ft}-win64.zip"
                            );
                            let guess_exe = format!(
                                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{ft}/phoenix-stereo.exe"
                            );
                            let guess_dll = format!(
                                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{ft}/phoenix_stereo_hook.dll"
                            );
                            ParsedGitHubRelease {
                                tag,
                                html_url: loc,
                                message: None,
                                importance: UpdateImportance::Recommended,
                                zip_url: Some(guess_zip),
                                exe_url: Some(guess_exe),
                                dll_url: Some(guess_dll),
                            }
                        } else {
                            return UpdateCheckResult::NoReleaseYet;
                        }
                    } else {
                        return UpdateCheckResult::NoReleaseYet;
                    }
                }
                Ok(resp) if resp.status == 404 => return UpdateCheckResult::NoReleaseYet,
                Ok(resp) => {
                    return UpdateCheckResult::Error(format!(
                        "GitHub returned HTTP {}",
                        resp.status
                    ))
                }
                Err(e) => return UpdateCheckResult::Error(e),
            }
        }
    };

    if is_newer_version(current, &parsed.tag) {
        let latest_version = format_tag(&parsed.tag);
        let exe_url = parsed.exe_url.or_else(|| {
            Some(format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{latest_version}/phoenix-stereo.exe"
            ))
        });
        let dll_url = parsed.dll_url.or_else(|| {
            Some(format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{latest_version}/phoenix_stereo_hook.dll"
            ))
        });
        UpdateCheckResult::UpdateAvailable(UpdateInfo {
            current_version: format_tag(current),
            latest_version,
            release_url: parsed.html_url,
            message: parsed.message,
            importance: parsed.importance,
            zip_download_url: parsed.zip_url,
            exe_download_url: exe_url,
            dll_download_url: dll_url,
        })
    } else {
        UpdateCheckResult::UpToDate
    }
}

/// Checks GitHub for a newer release than the compiled `APP_VERSION`.
#[cfg(windows)]
pub fn check_for_update() -> UpdateCheckResult {
    check_for_update_against(APP_VERSION)
}

// ---------------------------------------------------------------------------
// 1-Click In-App Auto-Updater (Download, Stage & Apply)
// ---------------------------------------------------------------------------

/// Splits an `https://host/path` URL into `(host, path)`.
pub fn split_https_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        None
    } else {
        Some((host, path))
    }
}

#[cfg(windows)]
fn https_download_bytes(initial_url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    use winhttp::*;

    let mut cur_url = initial_url.to_string();
    for _ in 0..8 {
        let (host, path) = split_https_url(&cur_url)
            .ok_or_else(|| format!("Invalid HTTPS URL: {cur_url}"))?;

        let agent = wide_z(&format!("PhoenixStereo/{APP_VERSION}"));
        let mut session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                core::ptr::null(),
                core::ptr::null(),
                0,
            )
        };
        if session.is_null() {
            session = unsafe {
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    core::ptr::null(),
                    core::ptr::null(),
                    0,
                )
            };
        }
        if session.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("WinHttpOpen failed (err={err})"));
        }
        unsafe { WinHttpSetTimeouts(session, 5000, 10000, 15000, 45000) };

        let host_w = wide_z(host);
        let conn =
            unsafe { WinHttpConnect(session, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
        if conn.is_null() {
            let err = unsafe { GetLastError() };
            unsafe { WinHttpCloseHandle(session) };
            return Err(format!("WinHttpConnect({host}) failed (err={err})"));
        }

        let verb = wide_z("GET");
        let path_w = wide_z(path);
        let req = unsafe {
            WinHttpOpenRequest(
                conn,
                verb.as_ptr(),
                path_w.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if req.is_null() {
            let err = unsafe { GetLastError() };
            unsafe {
                WinHttpCloseHandle(conn);
                WinHttpCloseHandle(session);
            }
            return Err(format!("WinHttpOpenRequest failed (err={err})"));
        }

        let flag = WINHTTP_DISABLE_REDIRECTS;
        unsafe {
            WinHttpSetOption(
                req,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&flag as *const DWORD) as *const c_void,
                core::mem::size_of::<DWORD>() as DWORD,
            );
        }

        let sent = unsafe {
            WinHttpSendRequest(
                req,
                core::ptr::null(),
                0,
                core::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        if sent == FALSE || unsafe { WinHttpReceiveResponse(req, core::ptr::null_mut()) } == FALSE {
            let err = unsafe { GetLastError() };
            unsafe {
                WinHttpCloseHandle(req);
                WinHttpCloseHandle(conn);
                WinHttpCloseHandle(session);
            }
            return Err(format!("Network download failed (WinHTTP err={err})"));
        }

        let mut status: DWORD = 0;
        let mut status_len = core::mem::size_of::<DWORD>() as DWORD;
        unsafe {
            WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                core::ptr::null(),
                (&mut status as *mut DWORD) as *mut c_void,
                &mut status_len,
                core::ptr::null_mut(),
            );
        }

        if (300..400).contains(&status) {
            let mut loc_buf = vec![0u16; 4096];
            let mut loc_bytes = (loc_buf.len() * 2) as DWORD;
            let ok = unsafe {
                WinHttpQueryHeaders(
                    req,
                    WINHTTP_QUERY_LOCATION,
                    core::ptr::null(),
                    loc_buf.as_mut_ptr() as *mut c_void,
                    &mut loc_bytes,
                    core::ptr::null_mut(),
                )
            };
            unsafe {
                WinHttpCloseHandle(req);
                WinHttpCloseHandle(conn);
                WinHttpCloseHandle(session);
            }
            if ok != FALSE && loc_bytes > 0 {
                let chars = (loc_bytes as usize) / 2;
                let loc = String::from_utf16_lossy(&loc_buf[..chars.min(loc_buf.len())])
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if loc.starts_with('/') {
                    cur_url = format!("https://{host}{loc}");
                } else {
                    cur_url = loc;
                }
                continue;
            }
            return Err("Redirect missing Location header".into());
        }

        if status != 200 {
            unsafe {
                WinHttpCloseHandle(req);
                WinHttpCloseHandle(conn);
                WinHttpCloseHandle(session);
            }
            return Err(format!("Download returned HTTP {status}"));
        }

        let mut out = Vec::new();
        while out.len() < max_bytes {
            let mut avail: DWORD = 0;
            if unsafe { WinHttpQueryDataAvailable(req, &mut avail) } == FALSE || avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(64 * 1024).min(max_bytes - out.len());
            let mut chunk = vec![0u8; to_read];
            let mut read_n: DWORD = 0;
            if unsafe {
                WinHttpReadData(
                    req,
                    chunk.as_mut_ptr() as *mut c_void,
                    to_read as DWORD,
                    &mut read_n,
                )
            } == FALSE
                || read_n == 0
            {
                break;
            }
            out.extend_from_slice(&chunk[..read_n as usize]);
        }

        unsafe {
            WinHttpCloseHandle(req);
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
        }
        return Ok(out);
    }

    Err("Too many HTTPS redirects".into())
}

fn find_file_recursive(dir: &Path, filename: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(filename))
            {
                return Some(p);
            }
        } else if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, filename) {
                return Some(found);
            }
        }
    }
    None
}

fn has_pe_header(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    use std::io::Read;
    f.read_exact(&mut magic).is_ok() && &magic == b"MZ"
}

/// Removes unlocked `phoenix_stereo_hook.dll.old*` and `phoenix-stereo.exe.old*` backups.
pub fn cleanup_old_backups(install_dir: &Path) {
    let Ok(entries) = fs::read_dir(install_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("phoenix_stereo_hook.dll.old")
            || lower.starts_with("phoenix-stereo.exe.old")
        {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Returns the staged version tag if `pending_update\` contains a ready update payload.
pub fn staged_update_version(install_dir: &Path) -> Option<String> {
    let pdir = install_dir.join("pending_update");
    if !pdir.join("phoenix-stereo.exe").exists() || !pdir.join("phoenix_stereo_hook.dll").exists() {
        return None;
    }
    fs::read_to_string(pdir.join("version.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Downloads and stages a release zip into `<install_dir>\pending_update\`.
#[cfg(windows)]
pub fn download_and_stage_update(
    zip_url: &str,
    latest_version: &str,
    install_dir: &Path,
) -> Result<PathBuf, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let bytes = https_download_bytes(zip_url, 32 * 1024 * 1024)?;
    if bytes.len() < 4 || &bytes[0..2] != b"PK" {
        return Err("Downloaded file is not a valid ZIP archive".into());
    }

    let pdir = install_dir.join("pending_update");
    let extract_dir = pdir.join("extracted");
    let _ = fs::remove_dir_all(&pdir);
    fs::create_dir_all(&extract_dir).map_err(|e| format!("Failed creating staging dir: {e}"))?;

    let zip_path = pdir.join("release.zip");
    fs::write(&zip_path, &bytes).map_err(|e| format!("Failed writing release zip: {e}"))?;

    let zip_s = zip_path.display().to_string().replace('\'', "''");
    let ext_s = extract_dir.display().to_string().replace('\'', "''");
    let ps_cmd = format!(
        "$ErrorActionPreference='Stop'; \
         try {{ \
           Add-Type -AssemblyName System.IO.Compression.FileSystem; \
           [System.IO.Compression.ZipFile]::ExtractToDirectory('{zip_s}', '{ext_s}') \
         }} catch {{ \
           Expand-Archive -LiteralPath '{zip_s}' -DestinationPath '{ext_s}' -Force \
         }}"
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed launching PowerShell extractor: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit {}", output.status)
        } else {
            stderr.lines().next().unwrap_or("extract error").to_string()
        };
        return Err(format!("ZIP extraction failed: {detail}"));
    }

    let exe_src = find_file_recursive(&extract_dir, "phoenix-stereo.exe")
        .ok_or_else(|| "Release zip missing phoenix-stereo.exe".to_string())?;
    let dll_src = find_file_recursive(&extract_dir, "phoenix_stereo_hook.dll")
        .ok_or_else(|| "Release zip missing phoenix_stereo_hook.dll".to_string())?;

    if !has_pe_header(&exe_src) || !has_pe_header(&dll_src) {
        return Err("Extracted release binaries are corrupted (invalid PE header)".into());
    }

    fs::copy(&exe_src, pdir.join("phoenix-stereo.exe"))
        .map_err(|e| format!("Stage copy exe failed: {e}"))?;
    fs::copy(&dll_src, pdir.join("phoenix_stereo_hook.dll"))
        .map_err(|e| format!("Stage copy dll failed: {e}"))?;
    // Optionally stage helper scripts if bundled in the release zip
    for extra in ["update.ps1", "update.bat"] {
        if let Some(src) = find_file_recursive(&extract_dir, extra) {
            let _ = fs::copy(&src, pdir.join(extra));
        }
    }
    fs::write(pdir.join("version.txt"), format_tag(latest_version))
        .map_err(|e| format!("Failed writing version.txt: {e}"))?;
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&zip_path);

    Ok(pdir)
}

/// Downloads standalone `phoenix-stereo.exe` and `phoenix_stereo_hook.dll` assets directly
/// and stages them into `<install_dir>\pending_update\`. Used when a GitHub Release publishes
/// direct binaries without a `.zip` archive (or as fallback if `.zip` download fails).
#[cfg(windows)]
pub fn download_and_stage_direct_update(
    exe_url: &str,
    dll_url: &str,
    latest_version: &str,
    install_dir: &Path,
) -> Result<PathBuf, String> {
    let exe_bytes = https_download_bytes(exe_url, 16 * 1024 * 1024)?;
    if exe_bytes.len() <= 256 || &exe_bytes[0..2] != b"MZ" {
        return Err("Downloaded phoenix-stereo.exe is not a valid PE binary".into());
    }
    let dll_bytes = https_download_bytes(dll_url, 16 * 1024 * 1024)?;
    if dll_bytes.len() <= 256 || &dll_bytes[0..2] != b"MZ" {
        return Err("Downloaded phoenix_stereo_hook.dll is not a valid PE binary".into());
    }

    let pdir = install_dir.join("pending_update");
    let _ = fs::remove_dir_all(&pdir);
    fs::create_dir_all(&pdir).map_err(|e| format!("Failed creating staging dir: {e}"))?;

    fs::write(pdir.join("phoenix-stereo.exe"), &exe_bytes)
        .map_err(|e| format!("Stage write exe failed: {e}"))?;
    fs::write(pdir.join("phoenix_stereo_hook.dll"), &dll_bytes)
        .map_err(|e| format!("Stage write dll failed: {e}"))?;
    fs::write(pdir.join("version.txt"), format_tag(latest_version))
        .map_err(|e| format!("Failed writing version.txt: {e}"))?;

    Ok(pdir)
}

/// Atomically replaces a potentially running/loaded Windows PE binary by renaming the
/// existing file to a unique `.old.<ts>` backup before copying the new binary into place.
fn replace_binary_safely(src: &Path, dst: &Path, unique_id: u128) -> Result<u64, String> {
    let expected_len = fs::metadata(src)
        .map_err(|e| format!("Missing staged file {}: {e}", src.display()))?
        .len();
    if expected_len == 0 || !has_pe_header(src) {
        return Err(format!("Invalid staged PE binary: {}", src.display()));
    }

    let mut moved_backup: Option<PathBuf> = None;
    if dst.exists() {
        let file_name = dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("binary");
        let parent = dst.parent().unwrap_or_else(|| Path::new("."));
        let mut candidate = parent.join(format!("{file_name}.old.{unique_id}"));
        let mut attempt = 0u32;
        while candidate.exists() && attempt < 32 {
            attempt += 1;
            candidate = parent.join(format!("{file_name}.old.{unique_id}_{attempt}"));
        }
        fs::rename(dst, &candidate).map_err(|e| {
            format!(
                "Cannot move locked {} (close Discord or re-run PhoenixStereoSetup.exe): {e}",
                file_name
            )
        })?;
        moved_backup = Some(candidate);
    }

    match fs::copy(src, dst) {
        Ok(copied) if copied == expected_len => Ok(copied),
        Ok(copied) => {
            let _ = fs::remove_file(dst);
            if let Some(bak) = moved_backup {
                let _ = fs::rename(&bak, dst);
            }
            Err(format!(
                "Incomplete copy for {} ({copied}/{expected_len} bytes)",
                dst.display()
            ))
        }
        Err(e) => {
            if let Some(bak) = moved_backup {
                let _ = fs::rename(&bak, dst);
            }
            Err(format!("Failed writing {}: {e}", dst.display()))
        }
    }
}

/// Outcome of applying a staged 1-click update directly in pure Rust.
#[derive(Clone, Debug)]
pub struct ApplyUpdateReport {
    pub version: String,
    pub exe_bytes: u64,
    pub dll_bytes: u64,
    pub watcher_restarted: bool,
}

/// Applies `<install_dir>\pending_update\` directly in pure Rust (zero PowerShell needed
/// for file replacement), preserving `phoenix_stereo.ini`.
///
/// Works even while `phoenix_stereo_hook.dll` is loaded in one or more Discord instances
/// and while `phoenix-stereo.exe` is running (even elevated), by renaming active images
/// to unique `.old.<ts>` names before copying the new binaries and verifying their sizes.
#[cfg(windows)]
pub fn apply_staged_update(
    install_dir: &Path,
    restart_watcher: bool,
) -> Result<ApplyUpdateReport, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let pdir = install_dir.join("pending_update");
    let staged_exe = pdir.join("phoenix-stereo.exe");
    let staged_dll = pdir.join("phoenix_stereo_hook.dll");
    if !staged_exe.is_file() || !staged_dll.is_file() {
        return Err("No staged update found".into());
    }

    let version = fs::read_to_string(pdir.join("version.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "latest".to_string());

    let unique_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(1);

    // 1. Replace hook DLL first (verified size + PE header)
    let dll_dst = install_dir.join("phoenix_stereo_hook.dll");
    let dll_bytes = replace_binary_safely(&staged_dll, &dll_dst, unique_id)?;

    // 2. Replace watcher EXE (verified size + PE header)
    let exe_dst = install_dir.join("phoenix-stereo.exe");
    let exe_bytes = replace_binary_safely(&staged_exe, &exe_dst, unique_id)?;

    // 3. Best-effort refresh of helper scripts (never touches phoenix_stereo.ini)
    for extra in ["update.ps1", "update.bat"] {
        let src = pdir.join(extra);
        if src.is_file() {
            let _ = fs::copy(&src, install_dir.join(extra));
        }
    }

    // 4. Both core binaries verified on disk -> clean up staging & unlocked old backups
    let _ = fs::remove_dir_all(&pdir);
    cleanup_old_backups(install_dir);

    let mut watcher_restarted = false;
    if restart_watcher {
        // Ask a running v1.4.2+ watcher to self-restart cleanly (preserving its elevation!)
        let flag = install_dir.join("restart_watcher.flag");
        let _ = fs::write(&flag, &version);

        for _ in 0..14 {
            std::thread::sleep(Duration::from_millis(150));
            if !flag.exists() {
                watcher_restarted = true;
                break;
            }
        }

        if !watcher_restarted {
            // No watcher running, or an older pre-flag watcher is running:
            // clean up flag, best-effort stop any non-elevated old watcher, and launch the new exe.
            let _ = fs::remove_file(&flag);
            let _ = Command::new("taskkill.exe")
                .args(["/F", "/IM", "phoenix-stereo.exe"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            std::thread::sleep(Duration::from_millis(200));
            let mut cmd = Command::new(&exe_dst);
            cmd.current_dir(install_dir).creation_flags(CREATE_NO_WINDOW);
            if let Ok(saved_csv) = fs::read_to_string(install_dir.join("phoenix_stereo_channels.txt"))
            {
                let trimmed = saved_csv.trim();
                if !trimmed.is_empty() {
                    cmd.arg("--channels").arg(trimmed);
                }
            }
            if cmd.spawn().is_ok() {
                watcher_restarted = true;
            }
        }
    }

    Ok(ApplyUpdateReport {
        version,
        exe_bytes,
        dll_bytes,
        watcher_restarted,
    })
}

/// Backwards-compatible entry point that applies the staged update and restarts the watcher.
#[cfg(windows)]
pub fn launch_staged_update_installer(install_dir: &Path) -> Result<(), String> {
    apply_staged_update(install_dir, true).map(|_| ())
}

// ---------------------------------------------------------------------------
// Remote Dynamic Announcements (Zero-VPS GitHub Gist JSON, 1h poll)
// ---------------------------------------------------------------------------

pub const ANNOUNCEMENT_GIST_HOST: &str = "gist.githubusercontent.com";
pub const ANNOUNCEMENT_GIST_PATH: &str =
    "/99f9/088bb6dd97f826abacafb9503e18d285/raw/announcement.json";
pub const ANNOUNCEMENT_POLL_INTERVAL_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnouncementLevel {
    Info,
    Promo,
    Warn,
    Critical,
}

impl AnnouncementLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Promo => "promo",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnouncementDisplay {
    /// Compact 30 px strip at the bottom of the overlay UI (`"banner"`, default).
    Banner,
    /// Full-window non-skippable announcement screen taking over the entire overlay UI (`"fullscreen"`).
    Fullscreen,
}

impl AnnouncementDisplay {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Fullscreen => "fullscreen",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementInfo {
    pub id: String,
    pub display: AnnouncementDisplay,
    pub level: AnnouncementLevel,
    pub title: Option<String>,
    pub text: String,
    pub cta: Option<String>,
    pub url: Option<String>,
    pub dismissible: bool,
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0usize;
    while let Some(rel) = json[search_from..].find(&needle) {
        let after_key = search_from + rel + needle.len();
        let rest = json[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(tail) = val.strip_prefix("true") {
                if tail
                    .chars()
                    .next()
                    .map(|c| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(true)
                {
                    return Some(true);
                }
            } else if let Some(tail) = val.strip_prefix("false") {
                if tail
                    .chars()
                    .next()
                    .map(|c| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(true)
                {
                    return Some(false);
                }
            }
        }
        search_from = after_key;
    }
    None
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max_chars {
        let mut s: String = collapsed.chars().take(max_chars.saturating_sub(3)).collect();
        s.push_str("...");
        s
    } else {
        collapsed
    }
}

fn edition_matches(edition_field: Option<&str>, current_edition: &str) -> bool {
    let Some(raw) = edition_field else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return true;
    }
    trimmed.split([',', '|', ' ']).any(|tok| {
        let t = tok.trim();
        !t.is_empty() && (t.eq_ignore_ascii_case("all") || t.eq_ignore_ascii_case(current_edition))
    })
}

/// Parses a remote `announcement.json` payload for `current_edition` (`"standard"` or `"gate"`).
/// Returns `None` when disabled, targeting another edition, or missing required `id`/`text`.
pub fn parse_announcement_json(json: &str, current_edition: &str) -> Option<AnnouncementInfo> {
    if !extract_json_bool(json, "enabled").unwrap_or(false) {
        return None;
    }
    let edition = extract_json_string(json, "edition");
    if !edition_matches(edition.as_deref(), current_edition) {
        return None;
    }
    let id = sanitize_single_line(&extract_json_string(json, "id")?, 64);
    if id.is_empty() {
        return None;
    }
    let display = match extract_json_string(json, "display")
        .as_deref()
        .unwrap_or("banner")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "fullscreen" | "full" | "screen" | "modal" | "blocking" => AnnouncementDisplay::Fullscreen,
        _ => AnnouncementDisplay::Banner,
    };
    let title = extract_json_string(json, "title")
        .map(|s| sanitize_single_line(&s, 48))
        .filter(|s| !s.is_empty());
    let text = sanitize_single_line(&extract_json_string(json, "text")?, 280);
    if text.is_empty() {
        return None;
    }
    let level = match extract_json_string(json, "level")
        .as_deref()
        .unwrap_or("info")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "promo" | "gold" | "ad" => AnnouncementLevel::Promo,
        "warn" | "warning" => AnnouncementLevel::Warn,
        "critical" | "alert" | "error" => AnnouncementLevel::Critical,
        _ => AnnouncementLevel::Info,
    };
    let cta = extract_json_string(json, "cta")
        .map(|s| sanitize_single_line(&s, 28))
        .filter(|s| !s.is_empty());
    let url = extract_json_string(json, "url")
        .map(|s| s.trim().to_string())
        .filter(|u| {
            u.starts_with("https://")
                && u.len() <= 256
                && !u.chars().any(|c| c.is_control() || c.is_whitespace())
        });
    // Defaults to non-skippable for Fullscreen or Critical unless JSON explicitly sets `dismissible`.
    let dismissible = extract_json_bool(json, "dismissible")
        .unwrap_or(display != AnnouncementDisplay::Fullscreen && level != AnnouncementLevel::Critical);

    Some(AnnouncementInfo {
        id,
        display,
        level,
        title,
        text,
        cta,
        url,
        dismissible,
    })
}

/// Fetches and parses the remote Gist `announcement.json` over HTTPS via WinHTTP.
#[cfg(windows)]
pub fn fetch_announcement(current_edition: &str) -> Result<Option<AnnouncementInfo>, String> {
    let resp = https_get(
        ANNOUNCEMENT_GIST_HOST,
        ANNOUNCEMENT_GIST_PATH,
        Some("Accept: application/json\r\nCache-Control: no-cache\r\n"),
        true,
        true,
    )?;
    if resp.status != 200 {
        return Err(format!("Announcement HTTP {}", resp.status));
    }
    Ok(parse_announcement_json(&resp.body, current_edition))
}

#[cfg(not(windows))]
pub fn fetch_announcement(_current_edition: &str) -> Result<Option<AnnouncementInfo>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison() {
        assert!(is_newer_version("1.0.0", "v1.0.1"));
        assert!(is_newer_version("v1.0.0", "1.1.0"));
        assert!(is_newer_version("1.2.9", "v1.10.0"));
        assert!(is_newer_version("1.0.0", "v2.0.0-beta.1"));
        assert!(!is_newer_version("1.0.0", "v1.0.0"));
        assert!(!is_newer_version("v1.2.0", "v1.1.9"));
        assert!(!is_newer_version("1.0.0", "not-a-version"));
    }

    #[test]
    fn github_json_parsing() {
        let sample = r#"{
            "url": "https://api.github.com/repos/99f9/PhoenixStereo/releases/123",
            "html_url": "https://github.com/99f9/PhoenixStereo/releases/tag/v1.3.0",
            "tag_name": "v1.3.0",
            "name": "Phoenix Stereo v1.3.0",
            "body": "{critical}\r\n[Discord Phoenix 2.0 + DSP suite & auto-updater!]\r\n\r\n- [x] Fixed Canary\r\n- See [docs](https://github.com/99f9/PhoenixStereo)",
            "assets": [
                { "browser_download_url": "https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/PhoenixStereo-v1.3.0-win64.zip" },
                { "browser_download_url": "https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/phoenix-stereo.exe" },
                { "browser_download_url": "https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/phoenix_stereo_hook.dll" }
            ]
        }"#;
        let parsed = parse_github_release_json(sample).unwrap();
        assert_eq!(parsed.tag, "v1.3.0");
        assert_eq!(
            parsed.html_url,
            "https://github.com/99f9/PhoenixStereo/releases/tag/v1.3.0"
        );
        assert_eq!(
            parsed.message.as_deref(),
            Some("Discord Phoenix 2.0 + DSP suite & auto-updater!")
        );
        assert_eq!(parsed.importance, UpdateImportance::Critical);
        assert_eq!(
            parsed.zip_url.as_deref(),
            Some("https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/PhoenixStereo-v1.3.0-win64.zip")
        );
        assert_eq!(
            parsed.exe_url.as_deref(),
            Some("https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/phoenix-stereo.exe")
        );
        assert_eq!(
            parsed.dll_url.as_deref(),
            Some("https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/phoenix_stereo_hook.dll")
        );
    }

    #[test]
    fn release_importance_levels() {
        assert_eq!(
            extract_release_importance("{critical}\n[Must update]"),
            UpdateImportance::Critical
        );
        assert_eq!(
            extract_release_importance("{CRITICAL}"),
            UpdateImportance::Critical
        );
        assert_eq!(
            extract_release_importance("{recommended} [Perf boost]"),
            UpdateImportance::Recommended
        );
        assert_eq!(
            extract_release_importance("{Recommanded} [Typo tolerant]"),
            UpdateImportance::Recommended
        );
        assert_eq!(
            extract_release_importance("{hotfix} [Small tweak]"),
            UpdateImportance::Hotfix
        );
        assert_eq!(
            extract_release_importance("{level:hotfix}"),
            UpdateImportance::Hotfix
        );
        assert_eq!(
            extract_release_importance("No tag specified in release notes"),
            UpdateImportance::Recommended
        );
    }

    #[test]
    fn release_message_pattern_filtering() {
        // Skips checkboxes and markdown links to find the real [message]
        let body = "- [x] Done\n- [ ] Todo\nSee [website](https://example.com) and ![img](a.png)\n[Lock-free audio & Phoenix 2.0 support]";
        assert_eq!(
            extract_release_message(body).as_deref(),
            Some("Lock-free audio & Phoenix 2.0 support")
        );

        // No bracketed message -> None
        let plain = "Just normal release notes with [a link](https://example.com) and [x] task.";
        assert_eq!(extract_release_message(plain), None);

        // Long message truncates cleanly to <= 120 chars
        let long = format!("[{}]", "A".repeat(150));
        let extracted = extract_release_message(&long).unwrap();
        assert_eq!(extracted.len(), 120);
        assert!(extracted.ends_with("..."));
    }

    #[test]
    fn redirect_url_parsing() {
        let loc = "https://github.com/99f9/PhoenixStereo/releases/tag/v1.3.4";
        assert_eq!(parse_tag_from_redirect_url(loc).as_deref(), Some("v1.3.4"));
        assert_eq!(
            parse_tag_from_redirect_url("https://github.com/99f9/PhoenixStereo/releases"),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn apply_staged_update_swaps_binaries_and_preserves_ini() {
        let root = std::env::temp_dir().join(format!(
            "phoenix_stereo_upd_unit_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let pdir = root.join("pending_update");
        fs::create_dir_all(&pdir).unwrap();

        fs::write(root.join("phoenix-stereo.exe"), b"MZ_OLD_EXE_1").unwrap();
        fs::write(root.join("phoenix_stereo_hook.dll"), b"MZ_OLD_DLL_1").unwrap();
        fs::write(root.join("phoenix_stereo.ini"), b"gain_db=9\n").unwrap();
        fs::write(pdir.join("phoenix-stereo.exe"), b"MZ_NEW_EXE_V2").unwrap();
        fs::write(pdir.join("phoenix_stereo_hook.dll"), b"MZ_NEW_DLL_V2_LONGER").unwrap();
        fs::write(pdir.join("version.txt"), b"v1.4.2").unwrap();

        let report = apply_staged_update(&root, false).unwrap();
        assert_eq!(report.version, "v1.4.2");
        assert_eq!(report.exe_bytes, b"MZ_NEW_EXE_V2".len() as u64);
        assert_eq!(report.dll_bytes, b"MZ_NEW_DLL_V2_LONGER".len() as u64);
        assert_eq!(fs::read(root.join("phoenix-stereo.exe")).unwrap(), b"MZ_NEW_EXE_V2");
        assert_eq!(
            fs::read(root.join("phoenix_stereo_hook.dll")).unwrap(),
            b"MZ_NEW_DLL_V2_LONGER"
        );
        assert_eq!(fs::read(root.join("phoenix_stereo.ini")).unwrap(), b"gain_db=9\n");
        assert!(!pdir.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn announcement_json_parsing_and_filtering() {
        let live_sample = r#"{
            "id": "2026-12-24-01",
            "enabled": true,
            "edition": "all",
            "level": "promo",
            "text": "Wanna be the LOUDEST on dc ?",
            "cta": "Join .gg/vno",
            "url": "https://discord.gg/vno",
            "dismissible": true
        }"#;
        let ann = parse_announcement_json(live_sample, "standard").unwrap();
        assert_eq!(ann.id, "2026-12-24-01");
        assert_eq!(ann.display, AnnouncementDisplay::Banner);
        assert_eq!(ann.level, AnnouncementLevel::Promo);
        assert_eq!(ann.title, None);
        assert_eq!(ann.text, "Wanna be the LOUDEST on dc ?");
        assert_eq!(ann.cta.as_deref(), Some("Join .gg/vno"));
        assert_eq!(ann.url.as_deref(), Some("https://discord.gg/vno"));
        assert!(ann.dismissible);

        // Fullscreen mode defaults to non-skippable when `dismissible` is omitted, and honors explicit `dismissible: true`
        let fs_locked = r#"{"id":"fs1","enabled":true,"display":"fullscreen","level":"critical","title":"MAINTENANCE","text":"Please join discord.gg/vno for the new build.","cta":"Join .gg/vno","url":"https://discord.gg/vno"}"#;
        let fs_ann = parse_announcement_json(fs_locked, "standard").unwrap();
        assert_eq!(fs_ann.display, AnnouncementDisplay::Fullscreen);
        assert_eq!(fs_ann.title.as_deref(), Some("MAINTENANCE"));
        assert!(!fs_ann.dismissible);

        let fs_skip = r#"{"id":"fs2","enabled":true,"display":"fullscreen","level":"ad","text":"need the LOUDEST configs ?","cta":"Join .gg/ux","url":"https://discord.gg/ux","dismissible":true}"#;
        let fs_skip_ann = parse_announcement_json(fs_skip, "gate").unwrap();
        assert_eq!(fs_skip_ann.display, AnnouncementDisplay::Fullscreen);
        assert_eq!(fs_skip_ann.level, AnnouncementLevel::Promo);
        assert!(fs_skip_ann.dismissible);

        // Edition filtering
        let gate_only = r#"{"id":"g1","enabled":true,"edition":"gate","level":"warn","text":"Gate tip","url":"javascript:alert(1)"}"#;
        assert!(parse_announcement_json(gate_only, "standard").is_none());
        let g = parse_announcement_json(gate_only, "gate").unwrap();
        assert_eq!(g.level, AnnouncementLevel::Warn);
        assert_eq!(g.url, None); // Non-HTTPS rejected

        // Disabled returns None
        let off = r#"{"id":"x1","enabled":false,"text":"Hidden"}"#;
        assert!(parse_announcement_json(off, "standard").is_none());
    }
}
