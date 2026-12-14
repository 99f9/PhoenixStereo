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

/// Parses `(tag_name, html_url, optional_bracketed_message, importance, zip_download_url)` from a GitHub `/releases/latest` JSON response.
pub fn parse_github_release_json(
    json: &str,
) -> Option<(
    String,
    String,
    Option<String>,
    UpdateImportance,
    Option<String>,
)> {
    let tag = extract_json_string(json, "tag_name")?;
    if tag.trim().is_empty() {
        return None;
    }
    let url = extract_json_string(json, "html_url")
        .filter(|u| u.starts_with("https://github.com/"))
        .unwrap_or_else(|| GITHUB_RELEASES_URL.to_string());
    let body = extract_json_string(json, "body");
    let message = body.as_deref().and_then(extract_release_message);
    let importance = body
        .as_deref()
        .map(extract_release_importance)
        .unwrap_or(UpdateImportance::Recommended);
    let zip_url = extract_zip_asset_url(json);
    Some((tag, url, message, importance, zip_url))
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

    let (tag, url, message, importance, zip_download_url) =
        match https_get("api.github.com", &api_path, Some(headers), true, true) {
            Ok(resp) if resp.status == 200 => match parse_github_release_json(&resp.body) {
                Some(five) => five,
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
                                (tag, loc, None, UpdateImportance::Recommended, Some(guess_zip))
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

    if is_newer_version(current, &tag) {
        let latest_version = format_tag(&tag);
        let zip_url = zip_download_url.or_else(|| {
            Some(format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{latest_version}/PhoenixStereo-{latest_version}-win64.zip"
            ))
        });
        UpdateCheckResult::UpdateAvailable(UpdateInfo {
            current_version: format_tag(current),
            latest_version,
            release_url: url,
            message,
            importance,
            zip_download_url: zip_url,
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
    for _ in 0..6 {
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
            return Err("WinHttpOpen failed".into());
        }
        unsafe { WinHttpSetTimeouts(session, 5000, 8000, 10000, 30000) };

        let host_w = wide_z(host);
        let conn =
            unsafe { WinHttpConnect(session, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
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
            return Err("WinHttpOpenRequest failed".into());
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
            unsafe {
                WinHttpCloseHandle(req);
                WinHttpCloseHandle(conn);
                WinHttpCloseHandle(session);
            }
            return Err("Network download failed".into());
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
            let mut loc_buf = [0u16; 2048];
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
                cur_url = String::from_utf16_lossy(&loc_buf[..chars.min(loc_buf.len())])
                    .trim_end_matches('\0')
                    .to_string();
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

    let ps_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip_path.display().to_string().replace('\'', "''"),
        extract_dir.display().to_string().replace('\'', "''"),
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Failed launching PowerShell Expand-Archive: {e}"))?;
    if !status.success() {
        return Err("Expand-Archive failed".into());
    }

    let exe_src = find_file_recursive(&extract_dir, "phoenix-stereo.exe")
        .ok_or_else(|| "Release zip missing phoenix-stereo.exe".to_string())?;
    let dll_src = find_file_recursive(&extract_dir, "phoenix_stereo_hook.dll")
        .ok_or_else(|| "Release zip missing phoenix_stereo_hook.dll".to_string())?;

    fs::copy(&exe_src, pdir.join("phoenix-stereo.exe"))
        .map_err(|e| format!("Stage copy exe failed: {e}"))?;
    fs::copy(&dll_src, pdir.join("phoenix_stereo_hook.dll"))
        .map_err(|e| format!("Stage copy dll failed: {e}"))?;
    let _ = fs::write(pdir.join("version.txt"), format_tag(latest_version));
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&zip_path);

    Ok(pdir)
}

/// Spawns a detached hidden PowerShell helper that stops the old watcher, swaps staged
/// binaries into `<install_dir>` (preserving `phoenix_stereo.ini`), and relaunches `phoenix-stereo.exe`.
#[cfg(windows)]
pub fn launch_staged_update_installer(install_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let pdir = install_dir.join("pending_update");
    if !pdir.join("phoenix-stereo.exe").exists() || !pdir.join("phoenix_stereo_hook.dll").exists() {
        return Err("No staged update found".into());
    }

    let dir_s = install_dir.display().to_string().replace('\'', "''");
    let pdir_s = pdir.display().to_string().replace('\'', "''");
    let script = format!(
        "Start-Sleep -Milliseconds 600; \
         Get-Process -Name 'phoenix-stereo' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue; \
         Start-Sleep -Milliseconds 400; \
         Copy-Item -LiteralPath '{pdir_s}\\phoenix-stereo.exe' -Destination '{dir_s}\\phoenix-stereo.exe' -Force -ErrorAction SilentlyContinue; \
         $dllDst = '{dir_s}\\phoenix_stereo_hook.dll'; \
         $dllOld = '{dir_s}\\phoenix_stereo_hook.dll.old'; \
         if (Test-Path $dllOld) {{ Remove-Item -LiteralPath $dllOld -Force -ErrorAction SilentlyContinue }}; \
         try {{ Move-Item -LiteralPath $dllDst -Destination $dllOld -Force -ErrorAction Stop }} catch {{}}; \
         Copy-Item -LiteralPath '{pdir_s}\\phoenix_stereo_hook.dll' -Destination $dllDst -Force -ErrorAction SilentlyContinue; \
         Remove-Item -LiteralPath '{pdir_s}' -Recurse -Force -ErrorAction SilentlyContinue; \
         Start-Process -FilePath '{dir_s}\\phoenix-stereo.exe' -WorkingDirectory '{dir_s}'"
    );

    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .map_err(|e| format!("Failed launching update swapper: {e}"))?;
    Ok(())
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
                { "browser_download_url": "https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/PhoenixStereo-v1.3.0-win64.zip" }
            ]
        }"#;
        let (tag, url, msg, importance, zip_url) = parse_github_release_json(sample).unwrap();
        assert_eq!(tag, "v1.3.0");
        assert_eq!(
            url,
            "https://github.com/99f9/PhoenixStereo/releases/tag/v1.3.0"
        );
        assert_eq!(
            msg.as_deref(),
            Some("Discord Phoenix 2.0 + DSP suite & auto-updater!")
        );
        assert_eq!(importance, UpdateImportance::Critical);
        assert_eq!(
            zip_url.as_deref(),
            Some("https://github.com/99f9/PhoenixStereo/releases/download/v1.3.0/PhoenixStereo-v1.3.0-win64.zip")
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
}
