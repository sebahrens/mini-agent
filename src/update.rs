//! Opt-in, anonymous interactive release notices. No downloads or provider data.

use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_CACHE_BYTES: u64 = 4096;

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    schema: u32,
    checked_at: u64,
    latest_version: Option<String>,
}

struct CheckLease(std::fs::File);

impl Drop for CheckLease {
    fn drop(&mut self) {
        // An owned child may briefly inherit the open description before exec.
        // Explicit unlock releases admission without waiting for that child.
        let _ = self.0.unlock();
    }
}

pub(crate) fn stable_version(value: &str) -> Option<[u64; 3]> {
    if value.len() > 64 {
        return None;
    }
    let mut parts = value.strip_prefix('v').unwrap_or(value).split('.');
    let mut version = [0; 3];
    for component in &mut version {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *component = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

pub(crate) fn normalized_version(value: &str) -> Option<String> {
    let [major, minor, patch] = stable_version(value)?;
    Some(format!("{major}.{minor}.{patch}"))
}

pub(crate) fn release_version(value: &str) -> Option<semver::Version> {
    let value = value.strip_prefix('v').unwrap_or(value);
    let version = (value.len() <= 64)
        .then(|| semver::Version::parse(value).ok())
        .flatten()?;
    version.build.is_empty().then_some(version)
}

pub(crate) fn github_latest_url(repository: &str) -> Option<String> {
    let repository = repository.strip_prefix("https://github.com/")?;
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    let mut parts = repository.split('/');
    let owner = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some()
        || [owner, name].iter().any(|part| {
            part.is_empty()
                || part.len() > 100
                || matches!(*part, "." | "..")
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    {
        return None;
    }
    Some(format!(
        "https://api.github.com/repos/{owner}/{name}/releases/latest"
    ))
}

fn running_channel(version: &str) -> crate::self_update::InstallChannel {
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .ok();
    let home = std::env::var("HOME").ok();
    match &exe {
        Some(exe) => {
            crate::self_update::classify_install(&exe.to_string_lossy(), home.as_deref(), version)
        }
        None => crate::self_update::InstallChannel::SelfManaged,
    }
}

fn notice(version: Option<&str>, current: &str) -> Option<String> {
    let channel = running_channel(version.unwrap_or(current));
    notice_for(version, current, &channel)
}

/// The notice text for an install channel: self-managed installs are told to
/// run `mini-agent update`; a managed one gets its own upgrade instruction
/// (never the `install.sh` pipeline, which would create a second binary).
fn notice_for(
    version: Option<&str>,
    current: &str,
    channel: &crate::self_update::InstallChannel,
) -> Option<String> {
    let version = version?;
    if stable_version(version)? <= stable_version(current)? {
        return None;
    }
    let version = normalized_version(version)?;
    Some(match channel {
        crate::self_update::InstallChannel::SelfManaged => {
            format!("[update] v{version} available; run `mini-agent update`.")
        }
        crate::self_update::InstallChannel::Managed(instruction) => {
            format!("[update] v{version} available. {instruction}")
        }
    })
}

pub(crate) fn should_check(
    cli: &crate::cli::Cli,
    cfg: &crate::config::Config,
    interactive: bool,
) -> bool {
    if !interactive || cli.print || !cfg.update_check.unwrap_or(false) {
        return false;
    }
    #[cfg(feature = "loop")]
    if cli.loop_mode {
        return false;
    }
    #[cfg(feature = "acp")]
    if cli.acp_enabled {
        return false;
    }
    true
}

/// One-line stderr notice for a `-p` run, from the cached daily check only (no
/// network, so a headless run never waits). Interactive sessions refresh the
/// cache; `update_check = true` and `--quiet` unset are both required.
pub(crate) fn headless_notice(
    cli: &crate::cli::Cli,
    cfg: &crate::config::Config,
    state: &Path,
) -> Option<String> {
    if !cli.print || cli.quiet || !cfg.update_check.unwrap_or(false) {
        return None;
    }
    #[cfg(feature = "loop")]
    if cli.loop_mode {
        return None;
    }
    cached_headless_notice(state, env!("CARGO_PKG_VERSION"))
}

fn cached_headless_notice(state: &Path, current: &str) -> Option<String> {
    cached_headless_notice_with(state, current, running_channel)
}

/// Same install-channel classification as the interactive notice, so a
/// managed install is told its package manager's command, not `update`.
fn cached_headless_notice_with(
    state: &Path,
    current: &str,
    channel: impl FnOnce(&str) -> crate::self_update::InstallChannel,
) -> Option<String> {
    let cache = read_cache(&state.join("update").join("latest.json")).ok()??;
    let latest = cache.latest_version.as_deref()?;
    notice_for(Some(latest), current, &channel(latest))
}

static PENDING_STARTUP_NOTICE: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<String>>> =
    std::sync::Mutex::new(None);

/// Starts the opt-in check in the background so the TUI never waits on the
/// network or its cache writes; the run loop shows the notice when it lands.
pub(crate) fn spawn_startup_notice(
    cli: &crate::cli::Cli,
    cfg: &crate::config::Config,
    interactive: bool,
    state: &Path,
) {
    if !should_check(cli, cfg, interactive) {
        return;
    }
    let state = state.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if let Some(notice) = checked_notice(&state).await {
            let _ = tx.send(notice);
        }
    });
    *PENDING_STARTUP_NOTICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(rx);
}

/// The receiver for a notice started by [`spawn_startup_notice`], once.
pub(crate) fn take_startup_notice() -> Option<tokio::sync::oneshot::Receiver<String>> {
    PENDING_STARTUP_NOTICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[cfg(test)]
pub(crate) async fn startup_notice(
    cli: &crate::cli::Cli,
    cfg: &crate::config::Config,
    interactive: bool,
    state: &Path,
) -> Option<String> {
    if !should_check(cli, cfg, interactive) {
        return None;
    }
    checked_notice(state).await
}

async fn checked_notice(state: &Path) -> Option<String> {
    let endpoint = github_latest_url(env!("CARGO_PKG_REPOSITORY"))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    match check_cached(state, now, env!("CARGO_PKG_VERSION"), || {
        fetch_latest(&endpoint)
    })
    .await
    {
        Ok(notice) => notice,
        Err(_) => {
            tracing::debug!("optional update check unavailable");
            None
        }
    }
}

/// What the cache file held: nothing, a trusted cache, or content that cannot
/// be trusted (oversize, bad JSON, unsupported schema, invalid version).
enum CacheState {
    Absent,
    Valid(Cache),
    Invalid(&'static str),
}

fn read_cache_state(path: &Path) -> io::Result<CacheState> {
    let file = match crate::fs::open_private_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(CacheState::Absent),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Ok(CacheState::Invalid("update cache exceeds its bound"));
    }
    let Ok(cache) = serde_json::from_slice::<Cache>(&bytes) else {
        return Ok(CacheState::Invalid("update cache is not valid"));
    };
    if cache.schema != 1
        || cache
            .latest_version
            .as_deref()
            .is_some_and(|v| stable_version(v).is_none())
    {
        return Ok(CacheState::Invalid("unsupported update cache"));
    }
    Ok(CacheState::Valid(cache))
}

fn read_cache(path: &Path) -> io::Result<Option<Cache>> {
    match read_cache_state(path)? {
        CacheState::Absent => Ok(None),
        CacheState::Valid(cache) => Ok(Some(cache)),
        CacheState::Invalid(reason) => Err(io::Error::other(reason)),
    }
}

fn save_cache(path: &Path, cache: &Cache) -> io::Result<()> {
    crate::fs::private_atomic_write_sync(
        path,
        &serde_json::to_vec(cache).map_err(io::Error::other)?,
    )
}

fn recently_checked(checked_at: u64, now: u64) -> bool {
    // A small clock rollback still counts as recent (no retry storm), but a
    // `checked_at` further ahead than one interval (a clock that was far
    // ahead, or an edited file) is stale, not "checked just now" until the
    // clock catches up.
    checked_at.saturating_sub(now) <= CHECK_INTERVAL_SECS
        && now.saturating_sub(checked_at) < CHECK_INTERVAL_SECS
}

async fn check_cached<F, Fut>(
    state: &Path,
    now: u64,
    current: &str,
    fetch: F,
) -> io::Result<Option<String>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<String>>,
{
    let directory = state.join("update");
    crate::fs::ensure_private_directory(&directory)?;
    let lock_path = directory.join("check.lock");
    match crate::fs::private_atomic_create_sync(&lock_path, b"") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let lease = CheckLease(crate::fs::open_private_file(&lock_path)?);
    match lease.0.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let cache_path = directory.join("latest.json");
    // Unusable content is treated as absent and overwritten below, so one bad
    // write cannot disable the notice until the file is removed by hand. An
    // unreadable or untrusted file (permissions, symlink) still fails closed.
    let previous = match read_cache_state(&cache_path)? {
        CacheState::Valid(cache) => Some(cache),
        CacheState::Absent => None,
        CacheState::Invalid(reason) => {
            tracing::debug!(reason, "discarding unusable update cache");
            None
        }
    };
    if let Some(cache) = &previous
        && recently_checked(cache.checked_at, now)
    {
        return Ok(notice(cache.latest_version.as_deref(), current));
    }
    let mut cache = Cache {
        schema: 1,
        checked_at: now,
        latest_version: previous.and_then(|cache| cache.latest_version),
    };
    // Reserve this day's attempt durably before network work. Cancellation or
    // an offline/rate-limited response must not trigger a request every startup.
    save_cache(&cache_path, &cache)?;
    if let Ok(Some(version)) = tokio::time::timeout(REQUEST_TIMEOUT, fetch()).await {
        cache.latest_version = normalized_version(&version);
        save_cache(&cache_path, &cache)?;
    }
    Ok(notice(cache.latest_version.as_deref(), current))
}

#[cfg(test)]
pub(crate) async fn verify_cross_process_admission(
    state: &Path,
    now: u64,
    hold: bool,
) -> io::Result<()> {
    if hold {
        let admitted = check_cached(state, now, env!("CARGO_PKG_VERSION"), || {
            std::future::pending()
        });
        tokio::pin!(admitted);
        assert!(futures::poll!(admitted.as_mut()).is_pending());
        crate::tests::update_tests::run_admission_child(state, now).await;
    } else {
        assert!(
            check_cached(state, now, env!("CARGO_PKG_VERSION"), || async {
                panic!("a second process must not admit another request in the same interval")
            })
            .await?
            .is_none()
        );
    }
    Ok(())
}

async fn fetch_latest(endpoint: &str) -> Option<String> {
    fetch_latest_within(endpoint, REQUEST_TIMEOUT).await
}

/// How the release lookup reaches GitHub. The passive startup/headless check
/// stays direct (documented); an explicit `mini-agent update` honours the
/// environment proxies and `https` redirects like its archive download does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LookupPolicy {
    Passive,
    Explicit,
}

/// [`fetch_latest`] with a caller-chosen deadline (an explicit `update` can wait longer
/// than the startup notice). Passive policy: direct, no redirects.
pub(crate) async fn fetch_latest_within(endpoint: &str, timeout: Duration) -> Option<String> {
    request_latest(endpoint, timeout, LookupPolicy::Passive)
        .await
        .ok()
}

/// The explicit-command lookup: environment proxies, up to five `https`
/// redirects, and an error that names the HTTP status or transport failure.
pub(crate) async fn fetch_latest_explicit(
    endpoint: &str,
    timeout: Duration,
) -> Result<String, String> {
    request_latest(endpoint, timeout, LookupPolicy::Explicit).await
}

pub(crate) fn build_lookup_client(
    timeout: Duration,
    policy: LookupPolicy,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .user_agent(concat!("mini-agent/", env!("CARGO_PKG_VERSION")));
    builder = match policy {
        LookupPolicy::Passive => builder
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none()),
        LookupPolicy::Explicit => builder.redirect(crate::self_update::https_only_redirects()),
    };
    builder.build().map_err(|error| error.to_string())
}

async fn request_latest(
    endpoint: &str,
    timeout: Duration,
    policy: LookupPolicy,
) -> Result<String, String> {
    let bytes = request_releases(endpoint, timeout, policy, MAX_RESPONSE_BYTES).await?;
    let release: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|_| "the release response is not valid release JSON".to_string())?;
    if release.draft || release.prerelease {
        return Err("the latest release is a draft or prerelease".into());
    }
    normalized_version(&release.tag_name)
        .ok_or_else(|| format!("the release tag {:?} is not a version", release.tag_name))
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

pub(crate) async fn fetch_prerelease_explicit(
    latest_endpoint: &str,
    timeout: Duration,
) -> Result<semver::Version, String> {
    let releases = latest_endpoint
        .strip_suffix("/latest")
        .ok_or("invalid releases endpoint")?;
    let bytes = request_releases(
        &format!("{releases}?per_page=30"),
        timeout,
        LookupPolicy::Explicit,
        4 * 1024 * 1024,
    )
    .await?;
    select_prerelease(&bytes)
}

fn select_prerelease(bytes: &[u8]) -> Result<semver::Version, String> {
    let releases: Vec<GitHubRelease> = serde_json::from_slice(bytes)
        .map_err(|_| "the releases response is not valid release JSON".to_string())?;
    releases
        .into_iter()
        .filter(|release| !release.draft && release.tag_name.starts_with('v'))
        .filter_map(|release| {
            let version = release_version(&release.tag_name)?;
            (release.prerelease != version.pre.is_empty()).then_some(version)
        })
        .max()
        .ok_or_else(|| "no eligible release found on the prerelease channel".into())
}

async fn request_releases(
    endpoint: &str,
    timeout: Duration,
    policy: LookupPolicy,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let client = build_lookup_client(timeout, policy)?;
    let mut response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| format!("request to {endpoint} failed: {error}"))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("{endpoint} answered HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err("the release response is too large".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("reading the release response failed: {error}"))?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err("the release response is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn self_managed(_: &str) -> crate::self_update::InstallChannel {
        crate::self_update::InstallChannel::SelfManaged
    }

    // mini-agent-z7jcp: a managed install gets its channel instruction in
    // headless runs, never `mini-agent update`.
    #[test]
    fn prerelease_channel_selects_highest_eligible_version() {
        let releases = br#"[
            {"tag_name":"v9.0.0","draft":true,"prerelease":false},
            {"tag_name":"v8.0.0","draft":false,"prerelease":true},
            {"tag_name":"v7.0.0-rc.1","draft":false,"prerelease":false},
            {"tag_name":"v6.0.0-rc.1+other","draft":false,"prerelease":true},
            {"tag_name":"vv5.0.0-rc.1","draft":false,"prerelease":true},
            {"tag_name":"4.0.0-rc.1","draft":false,"prerelease":true},
            {"tag_name":"v1.3.0-rc.2","draft":false,"prerelease":true},
            {"tag_name":"v1.2.0","draft":false,"prerelease":false},
            {"tag_name":"v1.3.0-rc.10","draft":false,"prerelease":true}
        ]"#;
        assert_eq!(
            select_prerelease(releases).unwrap().to_string(),
            "1.3.0-rc.10"
        );

        let stable = br#"[
            {"tag_name":"v1.3.0","draft":false,"prerelease":false},
            {"tag_name":"v1.3.0-rc.10","draft":false,"prerelease":true}
        ]"#;
        assert_eq!(select_prerelease(stable).unwrap().to_string(), "1.3.0");
        assert!(select_prerelease(b"[]").is_err());
        for invalid in ["v1.2.3-../rc", "1.2.3-rc.01", "1.2.3+build", "1.2.3;cmd"] {
            assert!(release_version(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn headless_notice_uses_the_install_channel_instruction() {
        let dir =
            std::env::temp_dir().join(format!("update-headless-channel-{}", uuid::Uuid::new_v4()));
        let update = dir.join("update");
        std::fs::create_dir_all(&update).unwrap();
        let cache = Cache {
            schema: 1,
            checked_at: 1,
            latest_version: Some("9.9.9".into()),
        };
        save_cache(&update.join("latest.json"), &cache).unwrap();
        let managed =
            |_: &str| crate::self_update::InstallChannel::Managed("Run `brew upgrade foo`.".into());
        let text = cached_headless_notice_with(&dir, "1.0.0", managed).unwrap();
        assert_eq!(text, "[update] v9.9.9 available. Run `brew upgrade foo`.");
        assert!(!text.contains("mini-agent update"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn headless_notice_reads_only_the_cache_and_ignores_stale_or_hostile_values() {
        let dir = std::env::temp_dir().join(format!("update-notice-{}", uuid::Uuid::new_v4()));
        let update = dir.join("update");
        crate::fs::ensure_private_directory(&update).unwrap();
        assert_eq!(
            cached_headless_notice_with(&dir, "1.0.0", self_managed),
            None,
            "no cache, no network"
        );
        let write = |version: &str| {
            let cache = Cache {
                schema: 1,
                checked_at: 1,
                latest_version: Some(version.into()),
            };
            save_cache(&update.join("latest.json"), &cache).unwrap();
        };
        write("1.2.0");
        assert_eq!(
            cached_headless_notice_with(&dir, "1.0.0", self_managed).as_deref(),
            Some("[update] v1.2.0 available; run `mini-agent update`.")
        );
        assert_eq!(
            cached_headless_notice_with(&dir, "1.2.0", self_managed),
            None
        );
        assert_eq!(
            cached_headless_notice_with(&dir, "2.0.0", self_managed),
            None
        );
        std::fs::write(
            update.join("latest.json"),
            br#"{"schema":1,"checked_at":1,"latest_version":"1.2.0; rm -rf /"}"#,
        )
        .unwrap();
        assert_eq!(
            cached_headless_notice_with(&dir, "1.0.0", self_managed),
            None
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn update_versions_compare_numerically_and_reject_command_text() {
        assert!(
            notice_for(
                Some("v1.10.0"),
                "1.9.4",
                &crate::self_update::InstallChannel::SelfManaged
            )
            .unwrap()
            .contains("v1.10.0 available; run `mini-agent update`")
        );
        assert!(notice(Some("1.9.4"), "1.9.4").is_none());
        assert!(notice(Some("1.9.3"), "1.9.4").is_none());
        assert!(notice(Some("2.0.0"), "1.99.99").is_some());
        for invalid in [
            "1.2",
            "1.2.3.4",
            "1.02.3",
            "1.2.3-rc1",
            "1.2.3+meta",
            "1.2.3; touch /tmp/effect",
            "\u{1b}[31m1.2.3",
            "18446744073709551616.0.0",
        ] {
            assert!(stable_version(invalid).is_none(), "{invalid:?}");
            assert!(notice(Some(invalid), "1.0.0").is_none());
        }
    }

    #[test]
    fn update_notice_matches_the_install_channel() {
        use crate::self_update::{InstallChannel, classify_install};
        let text = |channel: &InstallChannel| notice_for(Some("1.10.0"), "1.9.0", channel).unwrap();
        let own = text(&InstallChannel::SelfManaged);
        assert_eq!(own, "[update] v1.10.0 available; run `mini-agent update`.");
        assert!(!own.contains("curl"));
        let home = Some("/home/u");
        for (path, needle) in [
            (
                "/opt/homebrew/Cellar/mini-agent/1/bin/mini-agent",
                "Homebrew",
            ),
            ("/home/u/.cargo/bin/mini-agent", "cargo install --locked"),
            ("/nix/store/x-mini-agent/bin/mini-agent", "Nix"),
            ("/usr/bin/mini-agent", "package manager"),
            ("/home/u/.vscode/extensions/m/bin/mini-agent", "extension"),
        ] {
            let channel = classify_install(path, home, "1.10.0");
            let notice = text(&channel);
            assert!(
                notice.starts_with("[update] v1.10.0 available. "),
                "{notice}"
            );
            assert!(notice.contains(needle), "{path}: {notice}");
            assert!(!notice.contains("install.sh"), "{notice}");
        }
        // Windows installs point at the MSI document, never the bash pipeline.
        let windows = InstallChannel::Managed(
            "Windows installs are updated with the MSI (see docs/agent/WINDOWS_INSTALL.md)".into(),
        );
        assert!(text(&windows).contains("WINDOWS_INSTALL.md"));
        assert!(notice_for(Some("1.9.0"), "1.9.0", &InstallChannel::SelfManaged).is_none());
    }

    async fn serve_once(response: &str) -> String {
        let response = response.to_owned();
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0u8; 2048];
                let _ = socket.read(&mut buffer).await;
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        format!("http://{address}/latest")
    }

    #[tokio::test]
    async fn explicit_lookup_reports_status_and_blocks_non_https_redirects() {
        let timeout = Duration::from_secs(2);
        let moved = serve_once(
            "HTTP/1.1 301 Moved\r\nLocation: http://127.0.0.1:1/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let error = fetch_latest_explicit(&moved, timeout).await.unwrap_err();
        assert!(error.contains("redirect"), "{error}");
        let missing =
            serve_once("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        let error = fetch_latest_explicit(&missing, timeout).await.unwrap_err();
        assert!(error.contains("HTTP 404"), "{error}");
        let body = r#"{"tag_name":"v9.9.9","draft":false,"prerelease":false}"#;
        let ok = serve_once(&format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await;
        assert_eq!(fetch_latest_explicit(&ok, timeout).await.unwrap(), "9.9.9");
        let unreachable = fetch_latest_explicit("http://127.0.0.1:1/latest", timeout)
            .await
            .unwrap_err();
        assert!(unreachable.contains("failed"), "{unreachable}");
        // The passive check keeps its quiet Option contract.
        assert_eq!(
            fetch_latest_within("http://127.0.0.1:1/latest", timeout).await,
            None
        );
    }

    #[test]
    fn passive_lookup_is_direct_and_explicit_lookup_follows_the_environment() {
        let timeout = Duration::from_secs(1);
        assert!(build_lookup_client(timeout, LookupPolicy::Passive).is_ok());
        assert!(build_lookup_client(timeout, LookupPolicy::Explicit).is_ok());
        assert_ne!(LookupPolicy::Passive, LookupPolicy::Explicit);
    }

    #[test]
    fn update_cache_ttl_has_exact_day_boundary_and_clock_rollback_does_not_retry() {
        assert!(recently_checked(100, 100));
        assert!(recently_checked(100, 99));
        assert!(recently_checked(100, 100 + CHECK_INTERVAL_SECS - 1));
        assert!(!recently_checked(100, 100 + CHECK_INTERVAL_SECS));
        assert!(!recently_checked(100, u64::MAX));
        // mini-agent-u7rlk: a cache stamped in the future is stale.
        assert!(recently_checked(101, 100));
        assert!(recently_checked(100 + CHECK_INTERVAL_SECS, 100));
        assert!(!recently_checked(101 + CHECK_INTERVAL_SECS, 100));
        assert!(!recently_checked(99_999_999_999, 1_700_000_000));
    }

    #[test]
    fn update_endpoint_uses_only_a_literal_github_repository() {
        assert_eq!(
            github_latest_url(env!("CARGO_PKG_REPOSITORY")).as_deref(),
            Some("https://api.github.com/repos/sebahrens/mini-agent/releases/latest")
        );
        assert_eq!(
            github_latest_url("https://github.com/example/repo.git").as_deref(),
            Some("https://api.github.com/repos/example/repo/releases/latest")
        );
        for invalid in [
            "http://github.com/a/b",
            "https://github.com/a/b/extra",
            "https://github.com/a/b?secret=key",
            "https://github.com/../b",
            "https://github.com//b",
            "https://other.example/a/b",
        ] {
            assert!(github_latest_url(invalid).is_none());
        }
    }

    #[tokio::test]
    async fn update_checks_are_opt_in_and_inert_outside_interactive_mode() {
        let root = crate::tests::OwnedTestDirectory::new("update-modes");
        let state = root.path().join("must-stay-absent");
        let cli = crate::cli::Cli::default();
        assert!(
            startup_notice(&cli, &crate::config::Config::default(), true, &state)
                .await
                .is_none()
        );
        let cfg = crate::config::Config {
            update_check: Some(true),
            ..Default::default()
        };
        assert!(should_check(&cli, &cfg, true));
        assert!(startup_notice(&cli, &cfg, false, &state).await.is_none());
        let headless = crate::cli::Cli {
            print: true,
            ..Default::default()
        };
        assert!(
            startup_notice(&headless, &cfg, true, &state)
                .await
                .is_none()
        );
        #[cfg(feature = "loop")]
        assert!(!should_check(
            &crate::cli::Cli {
                loop_mode: true,
                ..Default::default()
            },
            &cfg,
            true
        ));
        #[cfg(feature = "acp")]
        assert!(!should_check(
            &crate::cli::Cli {
                acp_enabled: true,
                ..Default::default()
            },
            &cfg,
            true
        ));
        assert!(
            !state.exists(),
            "excluded modes must not even create cache state"
        );
    }

    // mini-agent-u7rlk
    #[tokio::test]
    async fn update_cache_stamped_in_the_future_is_refreshed() {
        let root = crate::tests::OwnedTestDirectory::new("update-cache-future");
        let update = root.path().join("update");
        std::fs::create_dir_all(&update).unwrap();
        std::fs::write(
            update.join("latest.json"),
            br#"{"schema":1,"checked_at":99999999999,"latest_version":null}"#,
        )
        .unwrap();
        let calls = AtomicUsize::new(0);
        let notice = check_cached(root.path(), 1_700_000_000, "1.9.4", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Some("v1.10.0".into())
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "future cache must refresh");
        assert!(notice.unwrap().contains("v1.10.0 available"));
    }

    #[tokio::test]
    async fn update_cache_reserves_failed_and_cancelled_attempts_without_redownloading() {
        let root = crate::tests::OwnedTestDirectory::new("update-cache");
        let calls = AtomicUsize::new(0);
        let first = check_cached(root.path(), 100, "1.9.4", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Some("v1.10.0".into())
        })
        .await
        .unwrap();
        assert!(first.unwrap().contains("v1.10.0 available"));
        let cached = check_cached(root.path(), 101, "1.9.4", || async {
            panic!("cache hit must not request a release")
        })
        .await
        .unwrap();
        assert!(cached.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let next_day = 100 + CHECK_INTERVAL_SECS;
        let offline = check_cached(root.path(), next_day, "1.10.0", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        })
        .await
        .unwrap();
        assert!(offline.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        check_cached(root.path(), next_day + 1, "1.10.0", || async {
            panic!("offline attempts must be cached too")
        })
        .await
        .unwrap();

        let cancellation_day = next_day + CHECK_INTERVAL_SECS;
        {
            let cancelled = check_cached(root.path(), cancellation_day, "1.10.0", || {
                std::future::pending()
            });
            tokio::pin!(cancelled);
            assert!(futures::poll!(cancelled.as_mut()).is_pending());
            // A second opener has independent ownership: it cannot borrow the
            // first check's lock or create another in-flight request.
            assert!(
                check_cached(root.path(), cancellation_day, "1.9.4", || async {
                    panic!("concurrent check must not request")
                })
                .await
                .unwrap()
                .is_none()
            );
        }
        // Polling above durably wrote the attempt before waiting for network.
        let cache = read_cache(&root.path().join("update/latest.json"))
            .unwrap()
            .unwrap();
        assert_eq!(cache.checked_at, cancellation_day);
        check_cached(root.path(), cancellation_day + 1, "1.10.0", || async {
            panic!("cancelled attempt must remain reserved after lease retirement")
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn update_cache_rejects_unbounded_or_untrusted_state_before_network() {
        let root = crate::tests::OwnedTestDirectory::new("update-cache-invalid");
        let directory = root.path().join("update");
        crate::fs::ensure_private_directory(&directory).unwrap();
        let path = directory.join("latest.json");
        for contents in [
            vec![b'x'; MAX_CACHE_BYTES as usize + 1],
            br#"{"schema":2,"checked_at":0,"latest_version":null}"#.to_vec(),
            br#"{"schema":1,"checked_at":0,"latest_version":"1.2.3;evil"}"#.to_vec(),
        ] {
            crate::fs::private_atomic_write_sync(&path, &contents).unwrap();
            assert!(read_cache(&path).is_err());
            // Unusable content is discarded and rewritten, never fatal.
            let notice = check_cached(root.path(), 100, "1.0.0", || async {
                Some("1.2.0".to_string())
            })
            .await
            .unwrap();
            assert_eq!(notice.as_deref().map(|n| n.contains("1.2.0")), Some(true));
            let healed = read_cache(&path).unwrap().unwrap();
            assert_eq!(healed.checked_at, 100);
            assert_eq!(healed.latest_version.as_deref(), Some("1.2.0"));
        }
        // An empty object (the reported repro) heals the same way.
        crate::fs::private_atomic_write_sync(&path, b"{}").unwrap();
        check_cached(root.path(), 100, "1.0.0", || async { None })
            .await
            .unwrap();
        assert!(read_cache(&path).unwrap().is_some());
        #[cfg(unix)]
        {
            let target = root.path().join("other.json");
            std::fs::write(&target, "untouched").unwrap();
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(
                check_cached(root.path(), 100, "1.0.0", || async {
                    panic!("linked cache must not cause network work")
                })
                .await
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(target).unwrap(), "untouched");
        }
    }

    struct HttpFixture {
        endpoint: String,
        task: Option<tokio::task::JoinHandle<String>>,
        release: std::sync::Arc<tokio::sync::Notify>,
    }

    impl HttpFixture {
        async fn start(response: Vec<u8>, stall_after_headers: bool) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/releases/latest", listener.local_addr().unwrap());
            let release = std::sync::Arc::new(tokio::sync::Notify::new());
            let task_release = release.clone();
            let task = tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                        let count = socket.read(&mut buffer).await.unwrap();
                        assert!(count > 0 && request.len() + count <= 16 * 1024);
                        request.extend_from_slice(&buffer[..count]);
                    }
                    // A response-limit test may close the socket before its
                    // oversized body is completely sent.
                    let _ = socket.write_all(&response).await;
                    if stall_after_headers {
                        task_release.notified().await;
                    }
                    String::from_utf8(request).unwrap()
                })
                .await
                .expect("owned HTTP fixture deadline")
            });
            Self {
                endpoint,
                task: Some(task),
                release,
            }
        }

        async fn finish(mut self) -> String {
            self.release.notify_one();
            let request = tokio::time::timeout(Duration::from_secs(5), self.task.as_mut().unwrap())
                .await
                .expect("owned HTTP fixture must retire")
                .unwrap();
            self.task.take();
            request
        }
    }

    impl Drop for HttpFixture {
        fn drop(&mut self) {
            self.release.notify_one();
            if let Some(task) = self.task.take() {
                task.abort();
            }
        }
    }

    fn response(body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[tokio::test]
    async fn update_http_reads_only_valid_stable_release_metadata_without_credentials() {
        for (body, expected) in [
            (
                br#"{"tag_name":"v1.10.0","draft":false,"prerelease":false,"body":"ignored"}"#
                    .as_slice(),
                Some("1.10.0"),
            ),
            (
                br#"{"tag_name":"v2.0.0","draft":true,"prerelease":false}"#.as_slice(),
                None,
            ),
            (
                br#"{"tag_name":"v2.0.0","draft":false,"prerelease":true}"#.as_slice(),
                None,
            ),
            (
                br#"{"tag_name":"v2.0.0-rc1","draft":false,"prerelease":false}"#.as_slice(),
                None,
            ),
            (br#"{"tag_name":"v2.0.0"}"#.as_slice(), None),
        ] {
            let fixture = HttpFixture::start(response(body), false).await;
            assert_eq!(fetch_latest(&fixture.endpoint).await.as_deref(), expected);
            let request = fixture.finish().await.to_ascii_lowercase();
            assert!(request.starts_with("get /releases/latest http/1.1\r\n"));
            assert!(!request.contains("authorization:") && !request.contains("cookie:"));
            assert!(request.contains("accept: application/vnd.github+json"));
        }
    }

    #[tokio::test]
    async fn update_http_refuses_redirects_and_bounds_declared_and_chunked_bodies() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            target.local_addr().unwrap()
        );
        let fixture = HttpFixture::start(redirect.into_bytes(), false).await;
        assert!(fetch_latest(&fixture.endpoint).await.is_none());
        fixture.finish().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err(),
            "redirect destination must receive no connection"
        );

        let fixture =
            HttpFixture::start(response(&vec![b'x'; MAX_RESPONSE_BYTES + 1]), false).await;
        assert!(fetch_latest(&fixture.endpoint).await.is_none());
        fixture.finish().await;
        let mut chunked = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            MAX_RESPONSE_BYTES + 1
        )
        .into_bytes();
        chunked.extend(vec![b'x'; MAX_RESPONSE_BYTES + 1]);
        chunked.extend_from_slice(b"\r\n0\r\n\r\n");
        let fixture = HttpFixture::start(chunked, false).await;
        assert!(fetch_latest(&fixture.endpoint).await.is_none());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn update_http_body_stall_has_a_finite_deadline_and_retires_its_fixture() {
        let fixture = HttpFixture::start(
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{".to_vec(),
            true,
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), fetch_latest(&fixture.endpoint))
                .await
                .expect("release body must obey the two-second request deadline")
                .is_none()
        );
        fixture.finish().await;
    }
}
