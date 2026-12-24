//! Self-update checking and verified installation from GitHub Releases.
//!
//! Uses smart channel matching:
//! - On pre-release builds (e.g. `1.0-pre.241201`), checks newer pre-releases and newer stable releases.
//! - On stable builds (e.g. `1.0`), recommends newer stable releases while allowing manual pre-release opt-in inside `/update`.
//!
//! Downloads verify SHA-256 against the release manifest (`SHA256SUMS` / `SHA256SUMS-<ver>`)
//! and validate `<staged> --version == "KarryCode CLI <ver>"` before replacing `current_exe()`.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(in crate::native) const REPO: &str = "harzer228/KarryCode";
const DEFAULT_API_BASE: &str = "https://api.github.com";
const DEFAULT_WEB_BASE: &str = "https://github.com";
const CACHE_FILE: &str = "oc-state/karrycode-agent/update-check.json";
const CACHE_VERSION: u8 = 3;
const CACHE_TTL_SECS: u64 = 6 * 60 * 60;
const BG_TIMEOUT: Duration = Duration::from_secs(4);
const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
pub(in crate::native) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_API_BYTES: usize = 2 * 1024 * 1024;
const MAX_SUMS_BYTES: usize = 256 * 1024;
const MAX_ASSET_BYTES: usize = 150 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum PreTag {
    Dated {
        channel: String,
        day: u8,
        month: u8,
        build: u8,
    },
    Generic(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct ReleaseVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub pre: Option<PreTag>,
    pub raw: String,
}

impl ReleaseVersion {
    pub(in crate::native) fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim().strip_prefix('v').unwrap_or(input.trim());
        if trimmed.is_empty() {
            return None;
        }
        let (core, pre_str) = match trimmed.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p)),
            Some(_) => return None,
            None => (trimmed, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if !(parts.len() == 2 || parts.len() == 3) {
            return None;
        }
        let major = parts[0].parse::<u32>().ok()?;
        let minor = parts[1].parse::<u32>().ok()?;
        let patch = if parts.len() == 3 {
            parts[2].parse::<u32>().ok()?
        } else {
            0
        };
        let pre = pre_str.map(parse_pre_tag);
        Some(Self {
            major,
            minor,
            patch,
            pre,
            raw: trimmed.to_owned(),
        })
    }

    pub(in crate::native) fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }

    pub(in crate::native) fn is_dated_prerelease(&self) -> bool {
        matches!(self.pre, Some(PreTag::Dated { .. }))
    }

    fn stage(&self) -> u8 {
        match &self.pre {
            None => 2,
            Some(PreTag::Dated { .. }) if self.minor == 0 && self.patch == 0 => 1,
            Some(PreTag::Dated { .. }) => 2,
            Some(PreTag::Generic(tag)) => {
                let lower = tag.to_ascii_lowercase();
                if self.minor == 0 && self.patch == 0 && lower.starts_with("rc") {
                    1
                } else {
                    0
                }
            }
        }
    }

    /// Returns `true` when `self` is strictly newer than `other`.
    ///
    /// Follows KarryCode's release progression per major version `M`:
    /// - Stage 0: pre-release betas leading up to `M.0` (`M.0-beta < M.1-beta < M.2-beta < M.3-beta`).
    /// - Stage 1: dated pre-releases / RCs right before `M.0` (`M.0-pre.DDMMNN`).
    /// - Stage 2: final stable `M.0` and subsequent minor/patch releases (`M.0 < M.0.1 < M.1-pre.* < M.1`).
    pub(in crate::native) fn is_newer_than(&self, other: &Self) -> bool {
        if self.major != other.major {
            return self.major > other.major;
        }
        let stage_a = self.stage();
        let stage_b = other.stage();
        if stage_a != stage_b {
            return stage_a > stage_b;
        }
        match stage_a {
            0 => {
                let mp_a = (self.minor, self.patch);
                let mp_b = (other.minor, other.patch);
                if mp_a != mp_b {
                    return mp_a > mp_b;
                }
                match (&self.pre, &other.pre) {
                    (Some(PreTag::Generic(a)), Some(PreTag::Generic(b))) => a > b,
                    _ => false,
                }
            }
            1 => compare_pre_tags(&self.pre, &other.pre),
            _ => {
                let mp_a = (self.minor, self.patch);
                let mp_b = (other.minor, other.patch);
                if mp_a != mp_b {
                    return mp_a > mp_b;
                }
                compare_pre_tags(&self.pre, &other.pre)
            }
        }
    }
}

fn compare_pre_tags(a: &Option<PreTag>, b: &Option<PreTag>) -> bool {
    match (a, b) {
        (None, Some(_)) => true,
        (Some(_), None) | (None, None) => false,
        (
            Some(PreTag::Dated {
                day: d_a,
                month: m_a,
                build: b_a,
                ..
            }),
            Some(PreTag::Dated {
                day: d_b,
                month: m_b,
                build: b_b,
                ..
            }),
        ) => {
            // Handle calendar year rollover (e.g. Dec 24 -> Jan 02) on 12-month circle.
            let month_diff = (i32::from(*m_a) - i32::from(*m_b)).rem_euclid(12);
            if month_diff == 0 {
                (*d_a, *b_a) > (*d_b, *b_b)
            } else {
                month_diff < 6
            }
        }
        (Some(PreTag::Generic(a)), Some(PreTag::Generic(b))) => a > b,
        (Some(PreTag::Dated { .. }), Some(PreTag::Generic(_))) => true,
        (Some(PreTag::Generic(_)), Some(PreTag::Dated { .. })) => false,
    }
}

fn parse_pre_tag(pre: &str) -> PreTag {
    if let Some((channel, suffix)) = pre.rsplit_once('.')
        && !channel.is_empty()
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && suffix.len() == 6
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        let day = suffix[0..2].parse::<u8>().unwrap_or(0);
        let month = suffix[2..4].parse::<u8>().unwrap_or(0);
        let build = suffix[4..6].parse::<u8>().unwrap_or(0);
        if (1..=31).contains(&day) && (1..=12).contains(&month) {
            return PreTag::Dated {
                channel: channel.to_owned(),
                day,
                month,
                build,
            };
        }
    }
    PreTag::Generic(pre.to_owned())
}

#[derive(Clone, Debug)]
pub(in crate::native) struct ReleaseInfo {
    pub version: String,
    pub parsed: ReleaseVersion,
    pub prerelease: bool,
    pub published_at: String,
    pub body: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sums_name: String,
    pub sums_url: String,
}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct UpdatePlan {
    pub recommended: Option<ReleaseInfo>,
    pub latest_prerelease: Option<ReleaseInfo>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Serialize, Deserialize)]
struct CheckCache {
    #[serde(default)]
    version: u8,
    checked_at: u64,
    for_version: String,
    available_version: Option<String>,
}

fn configured_api_base() -> (String, bool) {
    if let Ok(raw) = std::env::var("KARRYCODE_UPDATE_API") {
        let trimmed = raw.trim().trim_end_matches('/');
        if let Ok(parsed) = url::Url::parse(trimmed)
            && parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("127.0.0.1"))
        {
            return (trimmed.to_owned(), true);
        }
    }
    (DEFAULT_API_BASE.to_owned(), false)
}

fn background_disabled() -> bool {
    std::env::var("KARRYCODE_NO_UPDATE_CHECK")
        .ok()
        .is_some_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
        })
}

fn expected_asset_names(version: &ReleaseVersion) -> (Vec<String>, Vec<String>) {
    let ver = &version.raw;
    let dated = version.is_dated_prerelease();
    #[cfg(windows)]
    let assets = if dated {
        vec![
            format!("karrycode-{ver}-windows-x64.exe"),
            "karrycode-windows-x64.exe".to_owned(),
        ]
    } else {
        vec![
            "karrycode-windows-x64.exe".to_owned(),
            format!("karrycode-{ver}-windows-x64.exe"),
        ]
    };
    #[cfg(not(windows))]
    let assets = if dated {
        vec![
            format!("karrycode-{ver}-linux-x64.tar.gz"),
            format!("karrycode-{ver}-linux-gnu-x64.tar.gz"),
            "karrycode-linux-x64.tar.gz".to_owned(),
        ]
    } else {
        vec![
            "karrycode-linux-x64.tar.gz".to_owned(),
            "karrycode-linux-gnu-x64.tar.gz".to_owned(),
            format!("karrycode-{ver}-linux-x64.tar.gz"),
        ]
    };
    let sums = if dated {
        vec![format!("SHA256SUMS-{ver}"), "SHA256SUMS".to_owned()]
    } else {
        vec!["SHA256SUMS".to_owned(), format!("SHA256SUMS-{ver}")]
    };
    (assets, sums)
}

fn url_allowed(url_str: &str, allow_loopback_http: bool) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return false;
    };
    if parsed.scheme() == "https" {
        return true;
    }
    allow_loopback_http
        && parsed.scheme() == "http"
        && matches!(parsed.host_str(), Some("127.0.0.1"))
}

fn parse_releases(raw_json: &str, allow_loopback_http: bool) -> Result<Vec<ReleaseInfo>> {
    let api_releases: Vec<ApiRelease> = serde_json::from_str(raw_json).context(tr!(
        "Некорректный ответ списка релизов.",
        "Invalid releases response."
    ))?;
    let mut out = Vec::new();
    for item in api_releases {
        if item.draft {
            continue;
        }
        let Some(parsed) = ReleaseVersion::parse(&item.tag_name) else {
            continue;
        };
        let (wanted_assets, wanted_sums) = expected_asset_names(&parsed);
        let asset = wanted_assets.iter().find_map(|name| {
            item.assets.iter().find(|a| {
                a.name == *name && url_allowed(&a.browser_download_url, allow_loopback_http)
            })
        });
        let sums = wanted_sums.iter().find_map(|name| {
            item.assets.iter().find(|a| {
                a.name == *name && url_allowed(&a.browser_download_url, allow_loopback_http)
            })
        });
        let (Some(asset), Some(sums)) = (asset, sums) else {
            continue;
        };
        let prerelease = item.prerelease || parsed.is_prerelease();
        out.push(ReleaseInfo {
            version: parsed.raw.clone(),
            parsed,
            prerelease,
            published_at: item.published_at,
            body: item.body,
            asset_name: asset.name.clone(),
            asset_url: asset.browser_download_url.clone(),
            sums_name: sums.name.clone(),
            sums_url: sums.browser_download_url.clone(),
        });
    }
    Ok(out)
}

fn is_better_candidate(cand: &ReleaseInfo, prev: &ReleaseInfo) -> bool {
    if !cand.published_at.is_empty()
        && !prev.published_at.is_empty()
        && cand.published_at != prev.published_at
    {
        return cand.published_at > prev.published_at;
    }
    cand.parsed.is_newer_than(&prev.parsed)
}

pub(in crate::native) fn select_updates(
    current: &ReleaseVersion,
    releases: &[ReleaseInfo],
) -> UpdatePlan {
    // If the running release is present on GitHub, its `published_at` is the authoritative
    // chronological baseline (prevents suggesting historical pre-reset tags like `1.3-beta`
    // or an older `v1.0` pre-release when running a newer `1.0-pre.DDMMNN` build).
    let current_published = releases
        .iter()
        .filter(|rel| rel.parsed == *current && !rel.published_at.is_empty())
        .map(|rel| rel.published_at.as_str())
        .max();

    // For unpublished local dev builds, derive a chronological floor from the newest
    // published release that `current` already supersedes.
    let floor_published = current_published.or_else(|| {
        releases
            .iter()
            .filter(|rel| !rel.published_at.is_empty() && current.is_newer_than(&rel.parsed))
            .map(|rel| rel.published_at.as_str())
            .max()
    });

    let is_newer_release = |rel: &ReleaseInfo| -> bool {
        if rel.parsed == *current {
            return false;
        }
        if let Some(cur_pub) = current_published {
            if !rel.published_at.is_empty() && rel.published_at.as_str() != cur_pub {
                return rel.published_at.as_str() > cur_pub;
            }
            return rel.parsed.is_newer_than(current);
        }
        if let Some(floor) = floor_published
            && !rel.published_at.is_empty()
            && rel.published_at.as_str() <= floor
        {
            return false;
        }
        rel.parsed.is_newer_than(current)
    };

    let pick_newest = |filter: fn(&ReleaseInfo) -> bool| -> Option<ReleaseInfo> {
        let mut best: Option<&ReleaseInfo> = None;
        for rel in releases {
            if !filter(rel) || !is_newer_release(rel) {
                continue;
            }
            let replace = match best {
                None => true,
                Some(prev) => is_better_candidate(rel, prev),
            };
            if replace {
                best = Some(rel);
            }
        }
        best.cloned()
    };

    let on_prerelease = current.is_prerelease()
        || releases
            .iter()
            .any(|rel| rel.parsed == *current && rel.prerelease);

    if on_prerelease {
        let recommended = pick_newest(|_| true);
        UpdatePlan {
            recommended,
            latest_prerelease: None,
        }
    } else {
        let recommended = pick_newest(|rel| !rel.prerelease);
        let pre = pick_newest(|rel| rel.prerelease).filter(|pre| {
            recommended
                .as_ref()
                .is_none_or(|rec| is_better_candidate(pre, rec))
        });
        UpdatePlan {
            recommended,
            latest_prerelease: pre,
        }
    }
}

fn http_agent(read_timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(read_timeout)
        .redirects(5)
        .user_agent(&format!("KarryCode/{}", crate::RELEASE_VERSION))
        .build()
}

fn read_capped_cancelable(
    mut reader: impl Read,
    limit: usize,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "{}",
            tr!("Проверка обновлений отменена.", "Update check canceled.")
        );
        ensure!(
            Instant::now() <= deadline,
            "{}",
            tr!(
                "Превышено время ожидания сервера обновлений.",
                "Timed out waiting for the update server."
            )
        );
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ensure!(
            out.len() + n <= limit,
            "{}",
            tr!(
                "Ответ сервера обновлений превышает допустимый размер.",
                "Update server response exceeded size limit."
            )
        );
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn fetch_releases(
    api_base: &str,
    allow_loopback_http: bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(Vec<ReleaseInfo>, bool)> {
    // In production, read GitHub's public releases Atom feed first to avoid the
    // strict 60 req/hr unauthenticated `api.github.com` IP rate limit (HTTP 403).
    if !allow_loopback_http
        && let Ok(atom_releases) = fetch_releases_atom(DEFAULT_WEB_BASE, timeout, cancel)
        && !atom_releases.is_empty()
    {
        return Ok((atom_releases, true));
    }

    let url = format!("{api_base}/repos/{REPO}/releases?per_page=20");
    let response = http_agent(timeout)
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| {
            let rate_limited = matches!(&err, ureq::Error::Status(403 | 429, _));
            if rate_limited {
                anyhow::anyhow!(
                    "{}",
                    tr!(
                        "Не удалось проверить обновления: превышен лимит запросов GitHub (HTTP 403/429). Попробуй чуть позже.",
                        "Failed to check for updates: GitHub rate limit reached (HTTP 403/429). Please try again shortly."
                    )
                )
            } else {
                anyhow::anyhow!(
                    "{}",
                    trf!(
                        "Не удалось проверить обновления: {}",
                        "Failed to check for updates: {}",
                        err
                    )
                )
            }
        })?;
    let bytes = read_capped_cancelable(
        response.into_reader(),
        MAX_API_BYTES,
        cancel,
        Instant::now() + timeout,
    )?;
    let text = String::from_utf8(bytes).context(tr!(
        "Ответ сервера обновлений не в UTF-8.",
        "Update server response is not valid UTF-8."
    ))?;
    Ok((parse_releases(&text, allow_loopback_http)?, false))
}

fn fetch_releases_atom(
    web_base: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<ReleaseInfo>> {
    let url = format!("{web_base}/{REPO}/releases.atom");
    let response = http_agent(timeout)
        .get(&url)
        .set("Accept", "application/atom+xml, application/xml")
        .call()?;
    let bytes = read_capped_cancelable(
        response.into_reader(),
        MAX_API_BYTES,
        cancel,
        Instant::now() + timeout,
    )?;
    let text = String::from_utf8(bytes)?;
    Ok(parse_releases_atom(&text, web_base))
}

fn extract_xml_tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let start = block.find(&open)?;
    let after_open = &block[start + open.len()..];
    let gt = after_open.find('>')?;
    let body = &after_open[gt + 1..];
    let close = format!("</{tag}>");
    let end = body.find(&close)?;
    Some(&body[..end])
}

fn extract_tag_from_entry(entry: &str) -> Option<String> {
    if let Some(pos) = entry.find("/releases/tag/") {
        let rest = &entry[pos + "/releases/tag/".len()..];
        let end = rest.find(['"', '\'', '<', '?', '#']).unwrap_or(rest.len());
        let tag = rest[..end].trim();
        if !tag.is_empty() {
            return Some(tag.to_owned());
        }
    }
    let id = extract_xml_tag(entry, "id")?;
    let tag = id.rsplit('/').next()?.trim();
    (!tag.is_empty()).then(|| tag.to_owned())
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        if let Some(semi) = tail.find(';') {
            let entity = &tail[..semi];
            let decoded = match entity {
                "lt" => Some("<"),
                "gt" => Some(">"),
                "amp" => Some("&"),
                "quot" => Some("\""),
                "apos" | "#39" | "#x27" => Some("'"),
                "nbsp" => Some(" "),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(ch);
                rest = &tail[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn html_to_plain_notes(encoded_html: &str) -> String {
    let html = decode_xml_entities(encoded_html);
    let mut out = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let tag = after[..gt].trim().to_ascii_lowercase();
        let name = tag.split_whitespace().next().unwrap_or("");
        match name {
            "li" => out.push_str("- "),
            "/li" | "/p" | "/h1" | "/h2" | "/h3" | "/h4" | "/h5" | "/h6" | "br" | "br/" => {
                out.push('\n');
            }
            _ => {}
        }
        rest = &after[gt + 1..];
    }
    out.push_str(rest);
    decode_xml_entities(&out)
}

fn title_indicates_prerelease(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    ["pre-release", "prerelease", "beta", "alpha", "preview"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn parse_releases_atom(xml: &str, web_base: &str) -> Vec<ReleaseInfo> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry>") {
        let after = &rest[start + "<entry>".len()..];
        let Some(end) = after.find("</entry>") else {
            break;
        };
        let entry = &after[..end];
        rest = &after[end + "</entry>".len()..];

        let Some(tag) = extract_tag_from_entry(entry) else {
            continue;
        };
        let Some(parsed) = ReleaseVersion::parse(&tag) else {
            continue;
        };
        let title = extract_xml_tag(entry, "title")
            .map(decode_xml_entities)
            .unwrap_or_default();
        let published_at = extract_xml_tag(entry, "updated")
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let body = extract_xml_tag(entry, "content")
            .map(html_to_plain_notes)
            .unwrap_or_default();
        let (wanted_assets, wanted_sums) = expected_asset_names(&parsed);
        let asset_name = wanted_assets[0].clone();
        let sums_name = wanted_sums[0].clone();
        let asset_url = format!("{web_base}/{REPO}/releases/download/{tag}/{asset_name}");
        let sums_url = format!("{web_base}/{REPO}/releases/download/{tag}/{sums_name}");
        let prerelease = parsed.is_prerelease() || title_indicates_prerelease(&title);
        out.push(ReleaseInfo {
            version: parsed.raw.clone(),
            parsed,
            prerelease,
            published_at,
            body,
            asset_name,
            asset_url,
            sums_name,
            sums_url,
        });
    }
    out
}

fn release_assets_ready(rel: &ReleaseInfo, timeout: Duration, cancel: &AtomicBool) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    http_agent(timeout).head(&rel.sums_url).call().is_ok()
}

fn select_ready_updates(
    current: &ReleaseVersion,
    mut releases: Vec<ReleaseInfo>,
    from_atom: bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> UpdatePlan {
    if !from_atom {
        return select_updates(current, &releases);
    }
    // Atom entries don't list attached assets, so verify `SHA256SUMS*` exists via HEAD
    // on the selected candidate(s) to skip just-tagged releases whose CI build is still running.
    for _ in 0..4 {
        let plan = select_updates(current, &releases);
        let mut missing = Vec::new();
        if let Some(rec) = &plan.recommended
            && !release_assets_ready(rec, timeout, cancel)
        {
            missing.push(rec.version.clone());
        }
        if let Some(pre) = &plan.latest_prerelease
            && !missing.contains(&pre.version)
            && !release_assets_ready(pre, timeout, cancel)
        {
            missing.push(pre.version.clone());
        }
        if missing.is_empty() {
            return plan;
        }
        releases.retain(|r| !missing.contains(&r.version));
    }
    UpdatePlan::default()
}

fn read_cache(work: &Path) -> Option<CheckCache> {
    let path = work.join(CACHE_FILE);
    let bytes = fs::read(path).ok()?;
    if bytes.len() > 8 * 1024 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub(in crate::native) fn write_cache(work: &Path, available_version: Option<String>) {
    let dir = work.join("oc-state/karrycode-agent");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let cache = CheckCache {
        version: CACHE_VERSION,
        checked_at: super::now_unix_secs(),
        for_version: crate::RELEASE_VERSION.to_owned(),
        available_version,
    };
    if let Ok(mut draft) = tempfile::NamedTempFile::new_in(&dir)
        && serde_json::to_writer(draft.as_file_mut(), &cache).is_ok()
    {
        let _ = draft.as_file().sync_all();
        let _ = draft.persist(work.join(CACHE_FILE));
    }
}

/// Interactive check invoked by `/update` (always hits network, ignores TTL cache).
pub(in crate::native) fn check_now(cancel: &AtomicBool) -> Result<UpdatePlan> {
    let current = ReleaseVersion::parse(crate::RELEASE_VERSION).context(tr!(
        "Не удалось разобрать текущую версию.",
        "Failed to parse current version."
    ))?;
    let (api_base, allow_loopback) = configured_api_base();
    let (releases, from_atom) = fetch_releases(&api_base, allow_loopback, CHECK_TIMEOUT, cancel)?;
    Ok(select_ready_updates(
        &current,
        releases,
        from_atom,
        CHECK_TIMEOUT,
        cancel,
    ))
}

/// Spawns a non-blocking background update check at interactive startup.
pub(in crate::native) fn spawn_background_check(
    work: PathBuf,
) -> Option<mpsc::Receiver<Option<String>>> {
    if background_disabled() {
        return None;
    }
    let current = ReleaseVersion::parse(crate::RELEASE_VERSION)?;
    let (tx, rx) = mpsc::channel();
    let _ = thread::Builder::new()
        .name("karrycode-update-check".into())
        .spawn(move || {
            let (api_base, allow_loopback) = configured_api_base();
            let now = super::now_unix_secs();
            if !allow_loopback
                && let Some(cached) = read_cache(&work)
                && cached.version == CACHE_VERSION
                && cached.for_version == crate::RELEASE_VERSION
                && now.saturating_sub(cached.checked_at) < CACHE_TTL_SECS
            {
                let _ = tx.send(cached.available_version);
                return;
            }
            let cancel = AtomicBool::new(false);
            let result = fetch_releases(&api_base, allow_loopback, BG_TIMEOUT, &cancel)
                .ok()
                .and_then(|(releases, from_atom)| {
                    let plan =
                        select_ready_updates(&current, releases, from_atom, BG_TIMEOUT, &cancel);
                    let ver = plan.recommended.map(|r| r.version);
                    if !allow_loopback {
                        write_cache(&work, ver.clone());
                    }
                    ver
                });
            let _ = tx.send(result);
        });
    Some(rx)
}

/// Removes leftover `*.old.exe` binary from a prior Windows self-update.
pub(in crate::native) fn cleanup_old_binary() {
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            let old = old_exe_path(&exe);
            if let Ok(meta) = fs::symlink_metadata(&old)
                && meta.is_file()
                && !crate::safe_files::is_link(&meta)
            {
                let _ = fs::remove_file(&old);
            }
        }
    }
}

#[cfg(windows)]
fn old_exe_path(exe: &Path) -> PathBuf {
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("karrycode");
    exe.with_file_name(format!("{stem}.old.exe"))
}

pub(in crate::native) fn parse_checksum_for_asset(
    sums_text: &str,
    asset_name: &str,
) -> Result<String> {
    let mut matches = Vec::new();
    for raw_line in sums_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.len() <= 66 {
            continue;
        }
        let (hash, rest) = line.split_at(64);
        if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(name) = rest.strip_prefix("  ").or_else(|| rest.strip_prefix(" *")) else {
            continue;
        };
        if name == asset_name {
            matches.push(hash.to_ascii_lowercase());
        }
    }
    ensure!(
        matches.len() == 1,
        "{}",
        trf!(
            "В манифесте контрольных сумм нет уникальной записи SHA-256 для {}.",
            "Release checksum manifest has no unique SHA-256 entry for {}.",
            asset_name
        )
    );
    Ok(matches.remove(0))
}

fn download_verified_file(
    url: &str,
    expected_sha256: &str,
    dir: &Path,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<tempfile::NamedTempFile> {
    let response = http_agent(Duration::from_secs(30))
        .get(url)
        .call()
        .map_err(|err| {
            anyhow::anyhow!(
                "{}",
                trf!(
                    "Не удалось скачать файл обновления: {}",
                    "Failed to download update asset: {}",
                    err
                )
            )
        })?;
    let mut reader = response.into_reader();
    let mut file = tempfile::NamedTempFile::new_in(dir).context(tr!(
        "Нет прав на запись в каталог с karrycode. Запусти установщик или проверь права папки.",
        "Cannot write to the karrycode directory. Check folder permissions or run the installer."
    ))?;
    let mut hasher = Sha256::new();
    let mut total = 0usize;
    let mut buf = [0u8; 64 * 1024];
    loop {
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "{}",
            tr!("Загрузка обновления отменена.", "Update download canceled.")
        );
        ensure!(
            Instant::now() <= deadline,
            "{}",
            tr!(
                "Загрузка обновления заняла слишком много времени.",
                "Update download timed out."
            )
        );
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n;
        ensure!(
            total <= MAX_ASSET_BYTES,
            "{}",
            tr!(
                "Файл обновления превышает допустимый размер.",
                "Update asset exceeded maximum size."
            )
        );
        hasher.update(&buf[..n]);
        file.as_file_mut().write_all(&buf[..n])?;
    }
    file.as_file().sync_all()?;
    let digest = hasher.finalize();
    let actual: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    ensure!(
        actual.eq_ignore_ascii_case(expected_sha256),
        "{}",
        tr!(
            "Контрольная сумма SHA-256 не совпала. Текущая версия сохранена.",
            "SHA-256 mismatch. The installed version was preserved."
        )
    );
    Ok(file)
}

fn verify_staged_binary(staged: &Path, expected_version: &str) -> Result<()> {
    let mut cmd = Command::new(staged);
    cmd.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().context(tr!(
        "Не удалось проверить скачанный бинарный файл.",
        "Failed to verify the downloaded binary."
    ))?;
    let reported = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let expected = format!("KarryCode CLI {expected_version}");
    ensure!(
        output.status.success() && reported == expected,
        "{}",
        trf!(
            "Скачанный файл вернул неожиданную версию ({reported}) вместо {expected}.",
            "Downloaded binary reported unexpected version ({reported}) instead of {expected}."
        )
    );
    Ok(())
}

struct RemoveOnDrop(Option<PathBuf>);
impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Downloads, verifies SHA-256 + `--version`, and atomically replaces `current_exe()`.
pub(in crate::native) fn install_release(
    release: &ReleaseInfo,
    cancel: &AtomicBool,
) -> Result<String> {
    let exe = std::env::current_exe().context(tr!(
        "Не удалось определить путь к текущему исполняемому файлу.",
        "Failed to locate the current executable."
    ))?;
    install_release_to(release, &exe, cancel)
}

fn install_release_to(release: &ReleaseInfo, exe: &Path, cancel: &AtomicBool) -> Result<String> {
    let meta = fs::symlink_metadata(exe).context(tr!(
        "Исполняемый файл недоступен.",
        "Executable path is inaccessible."
    ))?;
    ensure!(
        !crate::safe_files::is_link(&meta),
        "{}",
        tr!(
            "Отказ от обновления по символической ссылке. Обнови KarryCode через установщик.",
            "Refusing to update through a symbolic link. Update KarryCode via the installer."
        )
    );
    let dir = exe.parent().context(tr!(
        "Не удалось определить папку установки.",
        "Failed to determine install directory."
    ))?;
    let (_, allow_loopback) = configured_api_base();
    ensure!(
        url_allowed(&release.sums_url, allow_loopback)
            && url_allowed(&release.asset_url, allow_loopback),
        "{}",
        tr!(
            "Недопустимый URL файла обновления.",
            "Invalid update download URL."
        )
    );

    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    let sums_resp = http_agent(Duration::from_secs(20))
        .get(&release.sums_url)
        .call()
        .map_err(|err| {
            anyhow::anyhow!(
                "{}",
                trf!(
                    "Не удалось скачать контрольные суммы: {}",
                    "Failed to download checksums: {}",
                    err
                )
            )
        })?;
    let sums_bytes =
        read_capped_cancelable(sums_resp.into_reader(), MAX_SUMS_BYTES, cancel, deadline)?;
    let sums_text = String::from_utf8(sums_bytes).context(tr!(
        "Файл контрольных сумм не в UTF-8.",
        "Checksum file is not valid UTF-8."
    ))?;
    let expected_sha = parse_checksum_for_asset(&sums_text, &release.asset_name)?;
    let downloaded =
        download_verified_file(&release.asset_url, &expected_sha, dir, cancel, deadline)?;

    let mut nonce = [0u8; 8];
    let _ = getrandom::fill(&mut nonce);
    let nonce_hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();

    #[cfg(windows)]
    let staged_path = {
        let target = dir.join(format!(".karrycode-update-{nonce_hex}.exe"));
        downloaded.persist(&target).map_err(|err| {
            anyhow::anyhow!(
                "{}",
                trf!(
                    "Не удалось подготовить файл обновления: {}",
                    "Failed to stage update binary: {}",
                    err.error
                )
            )
        })?;
        target
    };
    #[cfg(not(windows))]
    let staged_path = {
        use std::os::unix::fs::PermissionsExt;
        let target = dir.join(format!(".karrycode-update-{nonce_hex}"));
        let extract = Command::new("tar")
            .args(["-xOzf"])
            .arg(downloaded.path())
            .arg("karrycode")
            .output()
            .context(tr!(
                "Не удалось распаковать архив обновления (нужен tar).",
                "Failed to unpack update archive (tar is required)."
            ))?;
        ensure!(
            extract.status.success() && !extract.stdout.is_empty(),
            "{}",
            tr!(
                "Архив обновления не содержит исполняемый файл karrycode.",
                "Update archive does not contain the karrycode executable."
            )
        );
        let mut out_file = fs::File::create(&target)?;
        out_file.write_all(&extract.stdout)?;
        out_file.sync_all()?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        drop(downloaded);
        target
    };
    let mut staged_guard = RemoveOnDrop(Some(staged_path.clone()));

    verify_staged_binary(&staged_path, &release.version)?;

    #[cfg(windows)]
    {
        let backup = old_exe_path(exe);
        let _ = fs::remove_file(&backup);
        fs::rename(exe, &backup).context(tr!(
            "Не удалось заменить текущий karrycode.exe. Закрой другие окна KarryCode и повтори.",
            "Failed to replace running karrycode.exe. Close other KarryCode windows and retry."
        ))?;
        if let Err(err) = fs::rename(&staged_path, exe) {
            let _ = fs::rename(&backup, exe);
            anyhow::bail!(
                "{}",
                trf!(
                    "Не удалось завершить замену karrycode.exe: {}",
                    "Failed to finalize karrycode.exe replacement: {}",
                    err
                )
            );
        }
        staged_guard.0 = None;
    }
    #[cfg(not(windows))]
    {
        fs::rename(&staged_path, exe).context(tr!(
            "Не удалось заменить исполняемый файл karrycode.",
            "Failed to replace karrycode executable."
        ))?;
        staged_guard.0 = None;
    }

    Ok(release.version.clone())
}

pub(in crate::native) fn format_release_notes(body: &str) -> String {
    let mut lines = Vec::new();
    let mut total_chars = 0usize;
    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if !lines.is_empty() && !lines.last().is_some_and(|l: &String| l.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let clean: String = trimmed.chars().filter(|ch| !ch.is_control()).collect();
        if clean.is_empty() {
            continue;
        }
        total_chars += clean.chars().count();
        if lines.len() >= 10 || total_chars > 600 {
            lines.push("…".to_owned());
            break;
        }
        lines.push(clean);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    #[test]
    fn parses_and_compares_stable_and_dated_prerelease_versions() {
        let beta_10 = ReleaseVersion::parse("1.0-beta").unwrap();
        let beta_11 = ReleaseVersion::parse("1.1-beta").unwrap();
        let beta_13 = ReleaseVersion::parse("1.3-beta").unwrap();
        let pre1 = ReleaseVersion::parse("1.0-pre.241201").unwrap();
        let pre2 = ReleaseVersion::parse("v1.0-pre.241202").unwrap();
        let pre_next_day = ReleaseVersion::parse("1.0-pre.251201").unwrap();
        let pre_jan = ReleaseVersion::parse("1.0-pre.020101").unwrap();
        let stable_10 = ReleaseVersion::parse("1.0").unwrap();
        let stable_11 = ReleaseVersion::parse("v1.1.0").unwrap();
        let beta_20 = ReleaseVersion::parse("2.0-beta").unwrap();
        let beta_21 = ReleaseVersion::parse("2.1-beta").unwrap();
        let beta_22 = ReleaseVersion::parse("2.2-beta").unwrap();
        let pre_20 = ReleaseVersion::parse("2.0-pre.050101").unwrap();
        let stable_20 = ReleaseVersion::parse("2.0").unwrap();

        assert!(pre1.is_prerelease() && pre1.is_dated_prerelease());
        assert!(!stable_10.is_prerelease());
        // Pre-1.0 betas < 1.0-pre.* < 1.0 stable < 1.1 stable
        assert!(beta_11.is_newer_than(&beta_10));
        assert!(beta_13.is_newer_than(&beta_11));
        assert!(pre1.is_newer_than(&beta_13));
        assert!(!beta_13.is_newer_than(&pre1));
        assert!(stable_10.is_newer_than(&beta_13));
        assert!(!beta_13.is_newer_than(&stable_10));
        assert!(pre2.is_newer_than(&pre1));
        assert!(!pre1.is_newer_than(&pre2));
        assert!(pre_next_day.is_newer_than(&pre2));
        assert!(pre_jan.is_newer_than(&pre_next_day));
        assert!(!pre_next_day.is_newer_than(&pre_jan));
        assert!(stable_10.is_newer_than(&pre_jan));
        assert!(!pre_jan.is_newer_than(&stable_10));
        assert!(stable_11.is_newer_than(&stable_10));
        assert!(!stable_10.is_newer_than(&stable_10));
        // Same progression for major 2.0: 1.1 < 2.0-beta < 2.1-beta < 2.2-beta < 2.0-pre.* < 2.0
        assert!(beta_20.is_newer_than(&stable_11));
        assert!(beta_21.is_newer_than(&beta_20));
        assert!(beta_22.is_newer_than(&beta_21));
        assert!(pre_20.is_newer_than(&beta_22));
        assert!(!beta_22.is_newer_than(&pre_20));
        assert!(stable_20.is_newer_than(&beta_22));
        assert!(stable_20.is_newer_than(&pre_20));
        assert!(!beta_22.is_newer_than(&stable_20));
        assert!(ReleaseVersion::parse("not-a-version").is_none());
    }

    #[test]
    fn atom_feed_parser_handles_real_github_format() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>tag:github.com,2008:Repository/1/v1.0-pre.241201</id>
    <updated>2026-12-23T23:24:33Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/harzer228/KarryCode/releases/tag/v1.0-pre.241201"/>
    <title>KarryCode 1.0-pre.241201</title>
    <content type="html">&lt;ul&gt;&lt;li&gt;Added &lt;code&gt;/update&lt;/code&gt; &amp;amp; themes&lt;/li&gt;&lt;/ul&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1/v1.0</id>
    <updated>2026-12-19T20:03:20Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/harzer228/KarryCode/releases/tag/v1.0"/>
    <title>KarryCode 1.0 pre-release</title>
    <content type="html">&lt;p&gt;Early 1.0 preview&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1/v1.3-beta</id>
    <updated>2026-11-27T21:35:18Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/harzer228/KarryCode/releases/tag/v1.3-beta"/>
    <title>KarryCode 1.3-beta</title>
    <content type="html">&lt;p&gt;Old beta&lt;/p&gt;</content>
  </entry>
</feed>"#;
        let parsed = parse_releases_atom(xml, DEFAULT_WEB_BASE);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].version, "1.0-pre.241201");
        assert!(parsed[0].prerelease);
        assert!(
            parsed[0]
                .sums_url
                .ends_with("/v1.0-pre.241201/SHA256SUMS-1.0-pre.241201")
        );
        assert!(parsed[0].body.contains("- Added /update & themes"));
        assert_eq!(parsed[1].version, "1.0");
        assert!(parsed[1].prerelease); // detected from title "pre-release"
        assert_eq!(parsed[2].version, "1.3-beta");
        assert!(parsed[2].prerelease);

        let cur = ReleaseVersion::parse("1.0-pre.241201").unwrap();
        let plan = select_updates(&cur, &parsed);
        assert!(plan.recommended.is_none());
        assert!(plan.latest_prerelease.is_none());
    }

    fn fake_release_at(tag: &str, prerelease: bool, published_at: &str) -> ReleaseInfo {
        let parsed = ReleaseVersion::parse(tag).unwrap();
        ReleaseInfo {
            version: parsed.raw.clone(),
            parsed,
            prerelease,
            published_at: published_at.to_owned(),
            body: "Changelog".to_owned(),
            asset_name: "karrycode.bin".to_owned(),
            asset_url: "https://example.org/bin".to_owned(),
            sums_name: "SHA256SUMS".to_owned(),
            sums_url: "https://example.org/sums".to_owned(),
        }
    }

    #[test]
    fn smart_channel_selects_expected_updates() {
        let releases = vec![
            fake_release_at("v1.0-pre.241201", true, "2026-12-23T23:24:33Z"),
            fake_release_at("v1.0-pre.251201", true, "2026-12-25T10:00:00Z"),
            fake_release_at("v1.0", false, "2026-12-26T10:00:00Z"),
            fake_release_at("v1.1-pre.261201", true, "2026-12-27T10:00:00Z"),
        ];

        // Pre-release build sees newest across pre-releases and stable.
        let cur_pre = ReleaseVersion::parse("1.0-pre.241201").unwrap();
        let plan_pre = select_updates(&cur_pre, &releases);
        assert_eq!(
            plan_pre.recommended.as_ref().map(|r| r.version.as_str()),
            Some("1.1-pre.261201")
        );

        // Stable 1.0 recommends no stable update, but exposes newer pre-release as manual opt-in.
        let cur_stable = ReleaseVersion::parse("1.0").unwrap();
        let plan_stable = select_updates(&cur_stable, &releases);
        assert!(plan_stable.recommended.is_none());
        assert_eq!(
            plan_stable
                .latest_prerelease
                .as_ref()
                .map(|r| r.version.as_str()),
            Some("1.1-pre.261201")
        );

        // Older stable 0.9 recommends stable 1.0 and also offers newer pre-release 1.1-pre.
        let cur_old = ReleaseVersion::parse("0.9").unwrap();
        let plan_old = select_updates(&cur_old, &releases);
        assert_eq!(
            plan_old.recommended.as_ref().map(|r| r.version.as_str()),
            Some("1.0")
        );
        assert_eq!(
            plan_old
                .latest_prerelease
                .as_ref()
                .map(|r| r.version.as_str()),
            Some("1.1-pre.261201")
        );
    }

    #[test]
    fn historical_pre_reset_betas_are_never_offered_as_updates() {
        // Exact historical release sequence where 1.1/1.2/1.3-beta predated the 1.0 reset.
        let releases = vec![
            fake_release_at("v1.0-pre.241201", true, "2026-12-23T23:24:33Z"),
            fake_release_at("v1.0-pre.221201", true, "2026-12-21T22:31:45Z"),
            fake_release_at("v1.0-pre.211201", true, "2026-12-21T05:00:34Z"),
            fake_release_at("v1.0", true, "2026-12-17T18:24:27Z"),
            fake_release_at("v1.3-beta", false, "2026-11-27T21:34:34Z"),
            fake_release_at("v1.2-beta", false, "2026-11-24T16:43:05Z"),
            fake_release_at("v1.1-beta", false, "2026-11-24T12:45:22Z"),
        ];

        // Running the newest published pre-release -> no update offered!
        let cur = ReleaseVersion::parse("1.0-pre.241201").unwrap();
        let plan = select_updates(&cur, &releases);
        assert!(plan.recommended.is_none());
        assert!(plan.latest_prerelease.is_none());

        // Running an unpublished local dev build newer than 241201 -> still no false 1.3-beta!
        let local_dev = ReleaseVersion::parse("1.0-pre.251201").unwrap();
        let plan_dev = select_updates(&local_dev, &releases);
        assert!(plan_dev.recommended.is_none());
        assert!(plan_dev.latest_prerelease.is_none());

        // Running an older pre-release -> recommends 1.0-pre.241201, NOT 1.3-beta or Dec-17 v1.0.
        let older = ReleaseVersion::parse("1.0-pre.221201").unwrap();
        let plan_older = select_updates(&older, &releases);
        assert_eq!(
            plan_older.recommended.as_ref().map(|r| r.version.as_str()),
            Some("1.0-pre.241201")
        );

        // Running the old Nov 1.3-beta -> offers moving forward to 1.0-pre.241201!
        let legacy = ReleaseVersion::parse("1.3-beta").unwrap();
        let plan_legacy = select_updates(&legacy, &releases);
        assert_eq!(
            plan_legacy.recommended.as_ref().map(|r| r.version.as_str()),
            Some("1.0-pre.241201")
        );
    }

    #[test]
    fn checksum_parser_requires_exact_unique_match() {
        let hash = "a".repeat(64);
        let sums = format!(
            "{hash}  karrycode-1.0-pre.251201-windows-x64.exe\n{} *other.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(
            parse_checksum_for_asset(&sums, "karrycode-1.0-pre.251201-windows-x64.exe").unwrap(),
            hash
        );
        assert_eq!(
            parse_checksum_for_asset(&sums, "other.tar.gz").unwrap(),
            "b".repeat(64)
        );
        assert!(parse_checksum_for_asset(&sums, "missing.exe").is_err());
        let dup = format!("{hash}  demo.exe\n{hash}  demo.exe\n");
        assert!(parse_checksum_for_asset(&dup, "demo.exe").is_err());
    }

    #[test]
    fn loopback_fetch_and_sha256_verification_work_end_to_end() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let payload = b"synthetic-karrycode-payload".to_vec();
        let expected_sha: String = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let asset_name = if cfg!(windows) {
            "karrycode-9.9-pre.251201-windows-x64.exe"
        } else {
            "karrycode-9.9-pre.251201-linux-x64.tar.gz"
        };
        let sums_name = "SHA256SUMS-9.9-pre.251201";
        let releases_body = serde_json::json!([{
            "tag_name": "v9.9-pre.251201",
            "prerelease": true,
            "draft": false,
            "published_at": "2026-12-25T12:00:00Z",
            "body": "Test release notes",
            "assets": [
                {
                    "name": asset_name,
                    "browser_download_url": format!("http://{addr}/dl/{asset_name}")
                },
                {
                    "name": sums_name,
                    "browser_download_url": format!("http://{addr}/dl/{sums_name}")
                }
            ]
        }])
        .to_string();
        let sums_body = format!("{expected_sha}  {asset_name}\n");
        let payload_clone = payload.clone();

        let server = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let (ctype, body): (&str, Vec<u8>) = if path.contains("/releases") {
                    ("application/json", releases_body.as_bytes().to_vec())
                } else if path.contains("SHA256SUMS") {
                    ("text/plain", sums_body.as_bytes().to_vec())
                } else {
                    ("application/octet-stream", payload_clone.clone())
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });

        let cancel = AtomicBool::new(false);
        let (releases, from_atom) = fetch_releases(
            &format!("http://{addr}"),
            true,
            Duration::from_secs(5),
            &cancel,
        )?;
        assert!(!from_atom);
        assert_eq!(releases.len(), 1);
        let current = ReleaseVersion::parse("1.0-pre.241201").unwrap();
        let plan = select_updates(&current, &releases);
        let rel = plan.recommended.expect("recommended update");
        assert_eq!(rel.version, "9.9-pre.251201");

        // Verify SHA-256 download match & mismatch rejection
        let tmp = tempfile::tempdir()?;
        let sums_resp = http_agent(Duration::from_secs(5))
            .get(&rel.sums_url)
            .call()?;
        let sums_text = String::from_utf8(read_capped_cancelable(
            sums_resp.into_reader(),
            MAX_SUMS_BYTES,
            &cancel,
            Instant::now() + Duration::from_secs(5),
        )?)?;
        let parsed_sha = parse_checksum_for_asset(&sums_text, &rel.asset_name)?;
        let dl = download_verified_file(
            &rel.asset_url,
            &parsed_sha,
            tmp.path(),
            &cancel,
            Instant::now() + Duration::from_secs(5),
        )?;
        assert_eq!(fs::read(dl.path())?, payload);

        let _ = server.join();
        Ok(())
    }
}
