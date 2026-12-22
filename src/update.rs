//! Native Windows update checker and self-updater matching LightPad's release channel pattern.
//!
//! Fetches `latest.json` over HTTPS via WinHTTP (using the system proxy and Windows TLS trust store),
//! compares semantic versions across Stable and optional Preview channels, verifies SHA-256 via
//! Windows CNG (`BCrypt`), atomically swaps the executable, and relaunches.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::ffi::{OsString, c_void};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::thread;
use windows::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData, BCryptOpenAlgorithmProvider,
};
use windows::core::{PCWSTR, PWSTR, w};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const STABLE_UPDATE_ENDPOINT: &str =
    "https://github.com/nushydude/lightcommander/releases/latest/download/latest.json";
pub const PREVIEW_UPDATE_ENDPOINT: &str =
    "https://github.com/nushydude/lightcommander/releases/download/app-preview-channel/latest.json";
pub const INITIAL_CHECK_DELAY_MS: u64 = 8_000;

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_API_BYTES: usize = 512 * 1024;
const MAX_BINARY_BYTES: usize = 64 * 1024 * 1024;
const USER_AGENT: &str = concat!("LightCommander/", env!("CARGO_PKG_VERSION"));
const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/nushydude/lightcommander/releases?per_page=20";
const GITHUB_COMPARE_BASE: &str = "https://github.com/nushydude/lightcommander/compare";
const GITHUB_COMPARE_API_BASE: &str =
    "https://api.github.com/repos/nushydude/lightcommander/compare";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Preview,
}

impl UpdateChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Preview => "Preview",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub changelog: String,
    pub compare_url: String,
    pub url: String,
    pub sha256: String,
    pub channel: UpdateChannel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Text(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Num(_)) => Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreIdent>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre_part) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts
            .next()
            .and_then(|p| p.parse::<u64>().ok())
            .ok_or_else(|| format!("Invalid version '{raw}'"))?;
        let minor = parts
            .next()
            .and_then(|p| p.parse::<u64>().ok())
            .ok_or_else(|| format!("Invalid version '{raw}'"))?;
        let patch = parts
            .next()
            .and_then(|p| p.parse::<u64>().ok())
            .ok_or_else(|| format!("Invalid version '{raw}'"))?;
        if parts.next().is_some() {
            return Err(format!("Invalid version '{raw}'"));
        }
        let mut pre = Vec::new();
        if let Some(pre_str) = pre_part {
            if pre_str.is_empty() {
                return Err(format!("Invalid prerelease in '{raw}'"));
            }
            for ident in pre_str.split('.') {
                if ident.is_empty() {
                    return Err(format!("Invalid prerelease in '{raw}'"));
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    let num = ident
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid prerelease number in '{raw}'"))?;
                    pre.push(PreIdent::Num(num));
                } else {
                    pre.push(PreIdent::Text(ident.to_owned()));
                }
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn cmp_precedence(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

fn select_newest_update<T>(
    current_version: &str,
    candidates: impl IntoIterator<Item = (String, T)>,
) -> Result<Option<T>, String> {
    let current = SemVer::parse(current_version)?;
    let mut newest: Option<(SemVer, T)> = None;
    for (version_str, candidate) in candidates {
        let version = SemVer::parse(&version_str)?;
        if version.cmp_precedence(&current) != Ordering::Greater {
            continue;
        }
        let is_newer = newest
            .as_ref()
            .is_none_or(|(best, _)| version.cmp_precedence(best) == Ordering::Greater);
        if is_newer {
            newest = Some((version, candidate));
        }
    }
    Ok(newest.map(|(_, candidate)| candidate))
}

fn combine_preview_candidates<T>(
    current_version: &str,
    stable: Result<Option<(String, T)>, String>,
    preview: Result<Option<(String, T)>, String>,
) -> Result<Option<T>, String> {
    let (stable, stable_err) = match stable {
        Ok(v) => (v, None),
        Err(e) => (None, Some(format!("stable feed: {e}"))),
    };
    let (preview, preview_err) = match preview {
        Ok(v) => (v, None),
        Err(e) => (None, Some(format!("preview feed: {e}"))),
    };
    let errors: Vec<_> = [stable_err, preview_err].into_iter().flatten().collect();
    if errors.len() == 2 {
        return Err(format!(
            "Failed to check stable and preview feeds: {}",
            errors.join("; ")
        ));
    }
    select_newest_update(current_version, [stable, preview].into_iter().flatten())
}

fn validate_download_url(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Update URL must use HTTPS".to_owned())?;
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| "Update URL is missing path".to_owned())?;
    let path_only = path.split(&['?', '#'][..]).next().unwrap_or(path);
    let path_lower = path_only.to_ascii_lowercase();
    if path_only.contains('\\')
        || path_lower.contains("%2e")
        || path_lower.contains("%2f")
        || path_lower.contains("%5c")
        || path_only.split('/').any(|seg| seg == "." || seg == "..")
    {
        return Err("Untrusted update download path".to_owned());
    }
    let host_lower = host.to_ascii_lowercase();
    let allowed = if host_lower == "github.com" {
        path_only.starts_with("nushydude/lightcommander/releases/")
    } else {
        host_lower == "objects.githubusercontent.com"
            || host_lower == "release-assets.githubusercontent.com"
    };
    if !allowed {
        return Err(format!("Untrusted update download host: {host}"));
    }
    Ok(())
}

fn parse_manifest(bytes: &[u8], channel: UpdateChannel) -> Result<UpdateInfo, String> {
    let raw_text =
        std::str::from_utf8(bytes).map_err(|e| format!("Invalid update manifest encoding: {e}"))?;
    let clean_text = raw_text.trim_start_matches('\u{FEFF}');
    let value: serde_json::Value =
        serde_json::from_str(clean_text).map_err(|e| format!("Invalid update manifest: {e}"))?;
    let version = value
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Update manifest is missing version".to_owned())?;
    let version = version.strip_prefix('v').unwrap_or(version).to_owned();
    SemVer::parse(&version)?;
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Update manifest is missing download URL".to_owned())?
        .to_owned();
    validate_download_url(&url)?;
    let sha256 = value
        .get("sha256")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "Update manifest is missing valid SHA-256 checksum".to_owned())?;
    let notes = value
        .get("notes")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    let changelog = {
        let formatted = format_markdown_notes(&notes);
        if formatted.is_empty() {
            "No release notes available for this version.".to_owned()
        } else {
            formatted
        }
    };
    let compare_url = compare_web_url(CURRENT_VERSION, &version);
    Ok(UpdateInfo {
        version,
        notes,
        changelog,
        compare_url,
        url,
        sha256,
        channel,
    })
}

fn compare_web_url(from_version: &str, to_version: &str) -> String {
    let from = from_version
        .trim()
        .strip_prefix('v')
        .unwrap_or(from_version.trim());
    let to = to_version
        .trim()
        .strip_prefix('v')
        .unwrap_or(to_version.trim());
    format!("{GITHUB_COMPARE_BASE}/v{from}...v{to}")
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_bracket) = rest.find('[') {
        let after_bracket = &rest[open_bracket + 1..];
        let Some(mid) = after_bracket.find("](") else {
            out.push_str(&rest[..open_bracket + 1]);
            rest = after_bracket;
            continue;
        };
        let label = &after_bracket[..mid];
        let after_mid = &after_bracket[mid + 2..];
        let Some(close_paren) = after_mid.find(')') else {
            out.push_str(&rest[..open_bracket + 1]);
            rest = after_bracket;
            continue;
        };
        out.push_str(&rest[..open_bracket]);
        out.push_str(label);
        rest = &after_mid[close_paren + 1..];
    }
    out.push_str(rest);
    out
}

fn strip_paired_marker(input: &str, marker: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(marker) {
        let after_start = &rest[start + marker.len()..];
        let Some(end) = after_start.find(marker) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..start]);
        out.push_str(&after_start[..end]);
        rest = &after_start[end + marker.len()..];
    }
    out.push_str(rest);
    out
}

fn strip_inline_markdown(input: &str) -> String {
    let no_links = strip_markdown_links(input);
    let no_bold_star = strip_paired_marker(&no_links, "**");
    let no_bold_under = strip_paired_marker(&no_bold_star, "__");
    strip_paired_marker(&no_bold_under, "`")
}

/// Converts GitHub release-note Markdown into clean, readable plain text for the
/// native update dialog while dropping redundant `Full Changelog` footer links.
pub fn format_markdown_notes(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    let mut prev_blank = true;

    for raw_line in normalized.lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }

        let lower_plain = strip_inline_markdown(trimmed).to_ascii_lowercase();
        if lower_plain.starts_with("full changelog:") {
            continue;
        }

        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with([' ', '\t']) {
            let heading = strip_inline_markdown(trimmed[hashes..].trim());
            if heading.is_empty() || heading.eq_ignore_ascii_case("What's Changed") {
                continue;
            }
            if !lines.is_empty() && !prev_blank {
                lines.push(String::new());
            }
            lines.push(heading);
            prev_blank = false;
            continue;
        }

        let indent = &trimmed_end[..trimmed_end.len() - trimmed.len()];
        let formatted_line = if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let item = strip_inline_markdown(rest.trim());
            if item.is_empty() {
                continue;
            }
            format!("{indent}• {item}")
        } else {
            let plain = strip_inline_markdown(trimmed);
            if plain.is_empty() {
                continue;
            }
            format!("{indent}{plain}")
        };
        lines.push(formatted_line);
        prev_blank = false;
    }

    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

fn capitalize_first(input: &str) -> String {
    let mut chars = input.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().collect();
    out.push_str(chars.as_str());
    out
}

fn strip_trailing_version_tag(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(open) = trimmed.rfind(" (v")
        && trimmed.ends_with(')')
    {
        let inner = &trimmed[open + 2..trimmed.len() - 1];
        if SemVer::parse(inner).is_ok() {
            return trimmed[..open].trim_end();
        }
    }
    trimmed
}

fn format_commit_subject(subject: &str) -> Option<String> {
    let first_line = subject.lines().next().unwrap_or("").trim();
    if first_line.is_empty()
        || first_line.starts_with("Merge pull request")
        || first_line.starts_with("Merge branch")
    {
        return None;
    }
    let clean = strip_trailing_version_tag(first_line);
    if let Some((prefix, rest)) = clean.split_once(':') {
        let prefix = prefix.trim().strip_suffix('!').unwrap_or(prefix.trim());
        let (kind, scope) = match prefix.split_once('(') {
            Some((k, s)) if s.ends_with(')') => (k.trim(), Some(s[..s.len() - 1].trim())),
            _ => (prefix, None),
        };
        if !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_alphabetic()) {
            let desc = capitalize_first(rest.trim());
            if desc.is_empty() {
                return None;
            }
            return Some(match scope {
                Some(s) if !s.is_empty() => format!("• {s}: {desc}"),
                _ => format!("• {desc}"),
            });
        }
    }
    let desc = capitalize_first(clean);
    (!desc.is_empty()).then(|| format!("• {desc}"))
}

fn parse_compare_commits(compare_json: &[u8]) -> Vec<String> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(compare_json) else {
        return Vec::new();
    };
    let Some(commits) = val.get("commits").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    commits
        .iter()
        .rev()
        .filter_map(|entry| entry.pointer("/commit/message").and_then(|v| v.as_str()))
        .filter_map(format_commit_subject)
        .collect()
}

fn build_combined_changelog(
    current_version: &str,
    target: &UpdateInfo,
    releases_json: Option<&[u8]>,
    compare_json: Option<&[u8]>,
) -> (String, bool) {
    let cur = SemVer::parse(current_version).ok();
    let tgt = SemVer::parse(&target.version).ok();

    let mut matched: Vec<(SemVer, String, String)> = Vec::new();
    let mut has_empty_release = false;

    if let (Some(cur), Some(tgt), Some(bytes)) = (cur, tgt, releases_json)
        && let Ok(serde_json::Value::Array(items)) =
            serde_json::from_slice::<serde_json::Value>(bytes)
    {
        for item in items {
            if item.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let is_pre = item
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if target.channel == UpdateChannel::Stable && is_pre {
                continue;
            }
            let Some(tag) = item.get("tag_name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Ok(ver) = SemVer::parse(tag) else {
                continue;
            };
            if ver.cmp_precedence(&cur) == Ordering::Greater
                && ver.cmp_precedence(&tgt) != Ordering::Greater
            {
                let ver_label = tag
                    .trim()
                    .strip_prefix('v')
                    .unwrap_or(tag.trim())
                    .to_owned();
                let body = item.get("body").and_then(|v| v.as_str()).unwrap_or("");
                let formatted = format_markdown_notes(body);
                if formatted.is_empty() {
                    has_empty_release = true;
                }
                matched.push((ver, ver_label, formatted));
            }
        }
    }

    matched.sort_by(|a, b| b.0.cmp_precedence(&a.0));

    let non_empty: Vec<&(SemVer, String, String)> = matched
        .iter()
        .filter(|(_, _, body)| !body.is_empty())
        .collect();

    if matched.is_empty() || has_empty_release {
        let commits = compare_json.map(parse_compare_commits).unwrap_or_default();
        if !commits.is_empty() {
            if non_empty.is_empty() {
                return (commits.join("\n"), has_empty_release);
            }
            let mut parts: Vec<String> = non_empty
                .iter()
                .map(|(_, ver, body)| format!("v{ver}\n{body}"))
                .collect();
            parts.push(format!(
                "Changes since v{current_version}\n{}",
                commits.join("\n")
            ));
            return (parts.join("\n\n"), has_empty_release);
        }
    }

    if !non_empty.is_empty() {
        let rendered = if non_empty.len() == 1 {
            non_empty[0].2.clone()
        } else {
            non_empty
                .iter()
                .map(|(_, ver, body)| format!("v{ver}\n{body}"))
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        return (rendered, has_empty_release);
    }

    let fallback = format_markdown_notes(&target.notes);
    let text = if fallback.is_empty() {
        "No release notes available for this version.".to_owned()
    } else {
        fallback
    };
    (text, has_empty_release)
}

fn enrich_update_changelog(info: &mut UpdateInfo) {
    info.compare_url = compare_web_url(CURRENT_VERSION, &info.version);
    let releases = http_get_with_accept(
        GITHUB_RELEASES_API,
        MAX_API_BYTES,
        Some("Accept: application/vnd.github+json\r\n"),
    )
    .ok();
    let (_, needs_compare) =
        build_combined_changelog(CURRENT_VERSION, info, releases.as_deref(), None);
    let compare = if releases.is_none() || needs_compare {
        let url = format!(
            "{GITHUB_COMPARE_API_BASE}/v{}...v{}",
            CURRENT_VERSION
                .trim()
                .strip_prefix('v')
                .unwrap_or(CURRENT_VERSION.trim()),
            info.version
                .trim()
                .strip_prefix('v')
                .unwrap_or(info.version.trim())
        );
        http_get_with_accept(
            &url,
            MAX_API_BYTES,
            Some("Accept: application/vnd.github+json\r\n"),
        )
        .ok()
    } else {
        None
    };
    let (changelog, _) = build_combined_changelog(
        CURRENT_VERSION,
        info,
        releases.as_deref(),
        compare.as_deref(),
    );
    info.changelog = changelog;
}

fn fetch_manifest(
    endpoint: &str,
    channel: UpdateChannel,
) -> Result<Option<(String, UpdateInfo)>, String> {
    let bytes = http_get(endpoint, MAX_MANIFEST_BYTES)?;
    let info = parse_manifest(&bytes, channel)?;
    Ok(Some((info.version.clone(), info)))
}

/// Never panics: the window allows no new check until this one has answered.
pub fn check_for_update(channel: UpdateChannel) -> Result<Option<UpdateInfo>, String> {
    crate::crash::catch(|| find_update(channel))
        .unwrap_or_else(|| Err("The update check stopped after an unexpected error".into()))
}

fn find_update(channel: UpdateChannel) -> Result<Option<UpdateInfo>, String> {
    let mut found = match channel {
        UpdateChannel::Stable => {
            let stable = fetch_manifest(STABLE_UPDATE_ENDPOINT, UpdateChannel::Stable)?;
            select_newest_update(CURRENT_VERSION, stable)?
        }
        UpdateChannel::Preview => {
            let preview_handle =
                thread::spawn(|| fetch_manifest(PREVIEW_UPDATE_ENDPOINT, UpdateChannel::Preview));
            let stable = fetch_manifest(STABLE_UPDATE_ENDPOINT, UpdateChannel::Stable);
            let preview = preview_handle
                .join()
                .unwrap_or_else(|_| Err("Preview feed thread panicked".into()));
            combine_preview_candidates(CURRENT_VERSION, stable, preview)?
        }
    };
    if let Some(info) = found.as_mut() {
        enrich_update_changelog(info);
    }
    Ok(found)
}

/// Never panics: the window allows no new attempt until this one has answered.
pub fn install_update(info: &UpdateInfo) -> Result<PathBuf, String> {
    crate::crash::catch(|| download_and_install(info)).unwrap_or_else(|| {
        Err("The update stopped after an unexpected error and may not be installed".into())
    })
}

fn download_and_install(info: &UpdateInfo) -> Result<PathBuf, String> {
    validate_download_url(&info.url)?;
    let bytes = http_get(&info.url, MAX_BINARY_BYTES)?;
    let actual_hash = sha256_hex(&bytes)?;
    if actual_hash != info.sha256 {
        return Err(format!(
            "Downloaded update failed SHA-256 verification (expected {}, got {actual_hash})",
            info.sha256
        ));
    }
    let current_exe =
        std::env::current_exe().map_err(|e| format!("Couldn't locate current executable: {e}"))?;
    let parent = current_exe
        .parent()
        .ok_or_else(|| "Couldn't resolve executable directory".to_owned())?;
    let staged = parent.join(format!("lightcommander-update-{}.tmp", std::process::id()));
    let backup = backup_path(&current_exe);

    {
        let mut file = fs::File::create(&staged)
            .map_err(|e| format!("Couldn't stage update file in {}: {e}", parent.display()))?;
        file.write_all(&bytes)
            .map_err(|e| format!("Couldn't write staged update: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Couldn't flush staged update: {e}"))?;
    }

    let _ = fs::remove_file(&backup);
    if let Err(error) = fs::rename(&current_exe, &backup) {
        let _ = fs::remove_file(&staged);
        return Err(format!("Couldn't prepare executable swap: {error}"));
    }
    if let Err(error) = fs::rename(&staged, &current_exe) {
        let _ = fs::rename(&backup, &current_exe);
        let _ = fs::remove_file(&staged);
        return Err(format!("Couldn't install new executable: {error}"));
    }
    Ok(current_exe)
}

/// Windows takes at most 32767 characters. The rest is for the path of the exe.
const MAX_RELAUNCH_ARGS_CHARS: usize = 30_000;

/// Arguments that make the new version open `tabs`. Installed versions pass them to newer ones, so
/// newer versions must keep understanding them. The tabs are not stored in the settings, because
/// the user may have turned off reopening them. Tabs that do not fit are left out, the active one
/// last. A session with a settings file of its own passes that on, to stay off the real one.
pub fn relaunch_args(
    tabs: &[String],
    active: usize,
    settings_override: Option<&Path>,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("--relaunch")];
    if let Some(path) = settings_override {
        args.push("--test-settings".into());
        args.push(path.into());
    }
    // Two spaces, two quotes and a doubled backslash at the end.
    let chars = |tab: &String| "--relaunch-active-tab".len() + tab.encode_utf16().count() + 5;
    let mut left = MAX_RELAUNCH_ARGS_CHARS.saturating_sub(tabs.get(active).map_or(0, chars));
    for (i, tab) in tabs.iter().enumerate() {
        if i == active {
            args.push("--relaunch-active-tab".into());
        } else if let Some(rest) = left.checked_sub(chars(tab)) {
            left = rest;
            args.push("--relaunch-tab".into());
        } else {
            continue;
        }
        args.push(tab.into());
    }
    args
}

pub fn relaunch(exe: &Path, args: &[OsString]) -> Result<(), String> {
    Command::new(exe)
        .args(args)
        .spawn()
        .map_err(|e| format!("Update installed, but couldn't relaunch LightCommander: {e}"))?;
    Ok(())
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let backup = backup_path(&exe);
        if backup.exists() && fs::remove_file(&backup).is_err() {
            // Avoid blocking startup for up to 400 ms if the previous instance is still exiting.
            let _ = thread::Builder::new()
                .name("lc-old-bin-cleanup".into())
                .spawn(move || {
                    for _ in 0..5 {
                        thread::sleep(std::time::Duration::from_millis(80));
                        if fs::remove_file(&backup).is_ok() {
                            break;
                        }
                    }
                });
        }
    }
}

fn backup_path(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

struct InternetHandle(*mut c_void);

impl Drop for InternetHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

const INTERNET_SCHEME_HTTPS: WINHTTP_INTERNET_SCHEME = WINHTTP_INTERNET_SCHEME(2);

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn http_get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    http_get_with_accept(url, max_bytes, None)
}

fn http_get_with_accept(
    url: &str,
    max_bytes: usize,
    accept_header: Option<&str>,
) -> Result<Vec<u8>, String> {
    let url_u16: Vec<u16> = url.encode_utf16().collect();
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut extra_buf = vec![0u16; 1024];
    let mut parts: URL_COMPONENTS = unsafe { std::mem::zeroed() };
    parts.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
    parts.lpszHostName = PWSTR(host_buf.as_mut_ptr());
    parts.dwHostNameLength = host_buf.len() as u32;
    parts.lpszUrlPath = PWSTR(path_buf.as_mut_ptr());
    parts.dwUrlPathLength = path_buf.len() as u32;
    parts.lpszExtraInfo = PWSTR(extra_buf.as_mut_ptr());
    parts.dwExtraInfoLength = extra_buf.len() as u32;

    if unsafe { WinHttpCrackUrl(&url_u16, 0, &mut parts) }.is_err() {
        return Err("Invalid update URL".into());
    }
    if parts.nScheme != INTERNET_SCHEME_HTTPS {
        return Err("Update endpoint must use HTTPS".into());
    }

    let host: Vec<u16> = host_buf[..parts.dwHostNameLength as usize]
        .iter()
        .copied()
        .chain(Some(0))
        .collect();
    let mut full_path: Vec<u16> = path_buf[..parts.dwUrlPathLength as usize].to_vec();
    full_path.extend_from_slice(&extra_buf[..parts.dwExtraInfoLength as usize]);
    if full_path.is_empty() {
        full_path.push(b'/' as u16);
    }
    full_path.push(0);

    let agent = wide_z(USER_AGENT);
    let session = InternetHandle(unsafe {
        WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        )
    });
    if session.0.is_null() {
        return Err("Couldn't initialize Windows HTTP session".into());
    }
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
    }

    let connection =
        InternetHandle(unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parts.nPort, 0) });
    if connection.0.is_null() {
        return Err("Couldn't connect to update server".into());
    }

    let request = InternetHandle(unsafe {
        WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(full_path.as_ptr()),
            None,
            None,
            null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if request.0.is_null() {
        return Err("Couldn't open HTTPS request".into());
    }

    let header_u16: Option<Vec<u16>> = accept_header.map(|h| h.encode_utf16().collect());
    if unsafe { WinHttpSendRequest(request.0, header_u16.as_deref(), None, 0, 0, 0) }.is_err() {
        return Err("Couldn't reach GitHub releases".into());
    }
    if unsafe { WinHttpReceiveResponse(request.0, null_mut()) }.is_err() {
        return Err("No response from update server".into());
    }

    let mut status: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            null_mut(),
        )
    }
    .is_err()
    {
        return Err("Couldn't read HTTP status code".into());
    }
    if status != 200 {
        return Err(format!("Update server returned HTTP {status}"));
    }

    let mut output = Vec::new();
    let mut chunk = vec![0u8; 32 * 1024];
    loop {
        let mut available: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) }.is_err() {
            return Err("Error reading update response".into());
        }
        if available == 0 {
            break;
        }
        let to_read = (available as usize).min(chunk.len()) as u32;
        let mut read: u32 = 0;
        if unsafe {
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read,
            )
        }
        .is_err()
        {
            return Err("Error downloading update data".into());
        }
        if read == 0 {
            break;
        }
        if output.len().saturating_add(read as usize) > max_bytes {
            return Err("Update payload exceeded size limit".into());
        }
        output.extend_from_slice(&chunk[..read as usize]);
    }
    Ok(output)
}

pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    struct AlgHandle(BCRYPT_ALG_HANDLE);
    impl Drop for AlgHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
    }
    struct HashHandle(BCRYPT_HASH_HANDLE);
    impl Drop for HashHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = BCryptDestroyHash(self.0);
                }
            }
        }
    }

    let mut alg_raw = BCRYPT_ALG_HANDLE(null_mut());
    let status = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut alg_raw,
            BCRYPT_SHA256_ALGORITHM,
            None,
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if status.0 < 0 {
        return Err(format!(
            "BCryptOpenAlgorithmProvider failed ({:#x})",
            status.0
        ));
    }
    let alg = AlgHandle(alg_raw);

    let mut hash_raw = BCRYPT_HASH_HANDLE(null_mut());
    let status = unsafe { BCryptCreateHash(alg.0, &mut hash_raw, None, None, 0) };
    if status.0 < 0 {
        return Err(format!("BCryptCreateHash failed ({:#x})", status.0));
    }
    let hash = HashHandle(hash_raw);

    for chunk in data.chunks(1024 * 1024) {
        let status = unsafe { BCryptHashData(hash.0, chunk, 0) };
        if status.0 < 0 {
            return Err(format!("BCryptHashData failed ({:#x})", status.0));
        }
    }

    let mut digest = [0u8; 32];
    let status = unsafe { BCryptFinishHash(hash.0, &mut digest, 0) };
    if status.0 < 0 {
        return Err(format!("BCryptFinishHash failed ({:#x})", status.0));
    }

    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(version: &str, source: &str) -> Option<(String, String)> {
        Some((version.to_owned(), source.to_owned()))
    }

    #[test]
    fn selects_highest_semver_across_stable_and_preview_feeds() {
        assert_eq!(
            combine_preview_candidates(
                "0.1.0",
                Ok(candidate("0.2.0", "stable")),
                Ok(candidate("0.3.0-beta.1", "preview")),
            )
            .unwrap()
            .as_deref(),
            Some("preview")
        );
        assert_eq!(
            combine_preview_candidates(
                "0.1.0",
                Ok(candidate("0.3.0", "stable")),
                Ok(candidate("0.3.0-beta.1", "preview")),
            )
            .unwrap()
            .as_deref(),
            Some("stable")
        );
        assert_eq!(
            combine_preview_candidates(
                "0.3.0-beta.2",
                Ok(candidate("0.2.0", "stable")),
                Ok(candidate("0.3.0-beta.10", "preview")),
            )
            .unwrap()
            .as_deref(),
            Some("preview")
        );
        assert_eq!(
            combine_preview_candidates(
                "0.3.0",
                Ok(candidate("0.3.0", "stable")),
                Ok(candidate("0.3.0-beta.1", "preview")),
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn failed_feed_does_not_hide_working_feed() {
        assert_eq!(
            combine_preview_candidates(
                "0.1.0",
                Err("offline".into()),
                Ok(candidate("0.2.0-beta.1", "preview")),
            )
            .unwrap()
            .as_deref(),
            Some("preview")
        );
        assert!(
            combine_preview_candidates::<String>("0.1.0", Err("a".into()), Err("b".into()),)
                .is_err()
        );
    }

    #[test]
    fn sha256_matches_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn validates_manifest_and_download_urls() {
        let valid = br#"{
            "version": "0.2.0",
            "notes": "Bug fixes",
            "url": "https://github.com/nushydude/lightcommander/releases/download/v0.2.0/lightcommander-windows-x64.exe",
            "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        }"#;
        let parsed = parse_manifest(valid, UpdateChannel::Stable).unwrap();
        assert_eq!(parsed.version, "0.2.0");
        assert_eq!(parsed.notes, "Bug fixes");

        assert!(
            validate_download_url("http://github.com/nushydude/lightcommander/releases/x").is_err()
        );
        assert!(validate_download_url("https://evil.example/lightcommander.exe").is_err());
        assert!(validate_download_url("https://github.com/other/repo/releases/x").is_err());
    }

    #[test]
    fn formats_markdown_notes_into_clean_text() {
        let md = "## What's Changed\r\n\r\n### Features\r\n- **tabs:** Add `Ctrl+W` exit ([abc](https://github.com/nushydude/lightcommander/pull/1))\r\n* __Bold__ item\r\n\r\n**Full Changelog**: https://github.com/nushydude/lightcommander/compare/v0.1.0...v0.2.0\r\n";
        let formatted = format_markdown_notes(md);
        assert_eq!(
            formatted,
            "Features\n• tabs: Add Ctrl+W exit (abc)\n• Bold item"
        );
    }

    #[test]
    fn combines_multi_version_releases_and_falls_back_to_compare_commits() {
        let target = UpdateInfo {
            version: "0.8.3".into(),
            notes: "**Full Changelog**: https://github.com/nushydude/lightcommander/compare/v0.8.2...v0.8.3".into(),
            changelog: String::new(),
            compare_url: String::new(),
            url: "https://github.com/nushydude/lightcommander/releases/download/v0.8.3/lightcommander-windows-x64.exe".into(),
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            channel: UpdateChannel::Stable,
        };

        let releases = br####"[
            { "tag_name": "v0.8.4-rc.1", "draft": false, "prerelease": true, "body": "### Features\n- Preview only" },
            { "tag_name": "v0.8.3", "draft": false, "prerelease": false, "body": "### Features\n- Update dialog" },
            { "tag_name": "v0.8.2", "draft": false, "prerelease": false, "body": "### Improvements\n- Native properties" },
            { "tag_name": "v0.8.1", "draft": false, "prerelease": false, "body": "### Bug Fixes\n- Live filter" },
            { "tag_name": "v0.8.0", "draft": false, "prerelease": false, "body": "### Features\n- Initial release" },
            { "tag_name": "v0.8.3", "draft": true, "prerelease": false, "body": "### Draft\n- Should ignore" }
        ]"####;
        let (combined, has_empty) =
            build_combined_changelog("0.8.0", &target, Some(releases), None);
        assert!(!has_empty);
        assert!(combined.contains("v0.8.3\nFeatures\n• Update dialog"));
        assert!(combined.contains("v0.8.2\nImprovements\n• Native properties"));
        assert!(combined.contains("v0.8.1\nBug Fixes\n• Live filter"));
        assert!(!combined.contains("Initial release"));
        assert!(!combined.contains("Preview only"));
        assert!(!combined.contains("Should ignore"));

        let sparse_releases = br#"[
            { "tag_name": "v0.8.2", "draft": false, "prerelease": false, "body": "**Full Changelog**: https://github.com/nushydude/lightcommander/compare/v0.8.1...v0.8.2" },
            { "tag_name": "v0.8.1", "draft": false, "prerelease": false, "body": "**Full Changelog**: https://github.com/nushydude/lightcommander/compare/v0.8.0...v0.8.1" }
        ]"#;
        let compare = br#"{
            "commits": [
                { "commit": { "message": "feat(ux): add live filter (v0.8.1)" } },
                { "commit": { "message": "feat(tabs): close app on last tab (v0.8.2)\n\nExtra details" } }
            ]
        }"#;
        let (fallback_text, had_empty) =
            build_combined_changelog("0.8.0", &target, Some(sparse_releases), Some(compare));
        assert!(had_empty);
        assert_eq!(
            fallback_text,
            "• tabs: Close app on last tab\n• ux: Add live filter"
        );
    }
}
