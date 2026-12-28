//! Automatic reconnection of a remote (URL) MCP server whose transport closed
//! mid-session (server restart, network drop, expired session).
//!
//! One [`ServerLink`] belongs to each URL server's [`McpClientHandle`] and is
//! shared by that server's tools. Before a tool call sends its request the
//! tool asks the link for the live connection. When the current transport is
//! closed the link re-establishes it from the *same captured definition*
//! (never a re-read configuration), up to [`MAX_RECONNECT_ATTEMPTS`] times with
//! a doubling backoff starting at [`RECONNECT_BASE_DELAY`]. While it runs the
//! server shows as `pending` (`/mcp`, `/doctor`); after the last failed attempt
//! it is marked `failed` with the last attempt's reason. A failed link is not
//! terminal: once a cool-down (2, 5, then 15 minutes) has passed, the next call
//! runs one new attempt cycle, so unattended sessions heal without `/mcp
//! reconnect`. A 401/403 failure stops its cycle after one attempt (more
//! attempts cannot help until the credential changes). A call rejected with
//! 401 on a `headersHelper` server retires the connection and runs one cycle
//! (which re-runs the helper) before the error is reported. Stdio servers have
//! no link and stay manual.
//!
//! A call that was already in flight when the connection dropped is never
//! replayed: it fails, and only the next call reconnects, so a non-idempotent
//! tool is not executed twice. The link never outlives the handle it belongs
//! to: dropping the handle retires the link and closes any replacement.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use compact_str::CompactString;
use futures::future::BoxFuture;
use rmcp::service::{Peer, RoleClient};

use super::client::McpClientHandle;
use super::health::{AttemptKind, AttemptOutcome, Health};

/// Reconnect attempts after a dropped transport before the server is failed.
pub(crate) const MAX_RECONNECT_ATTEMPTS: usize = 5;
/// Delay before the first attempt; each later attempt doubles it.
pub(crate) const RECONNECT_BASE_DELAY: Duration = Duration::from_secs(1);
/// Cool-down after a failed cycle before the next call may try again: the
/// n-th consecutive failed cycle waits `COOLDOWNS[min(n, len) - 1]`.
const COOLDOWNS: [Duration; 3] = [
    Duration::from_secs(120),
    Duration::from_secs(300),
    Duration::from_secs(900),
];
/// Least gap between two reconnects triggered by a 401 on a live link.
const REAUTH_MIN_GAP: Duration = Duration::from_secs(30);

/// The live pieces of one connection generation.
#[derive(Clone)]
pub(crate) struct Conn {
    pub(crate) peer: Peer<RoleClient>,
    pub(crate) elicitation: super::elicitation::Handler,
    /// The server's tool-list and prompt/resource caches. They belong to the
    /// original handle and survive reconnects (so registered resource tools
    /// keep one catalogue); a reconnect marks them stale and makes them follow
    /// the replacement connection's `list_changed` notifications.
    pub(crate) tools: Arc<super::client::ToolListCache>,
    pub(crate) auxiliary: Arc<super::catalogue::AuxiliaryCache>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkState {
    Connected,
    Reconnecting,
    Failed,
}

pub(crate) type Connector =
    Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<McpClientHandle>> + Send + Sync>;

pub(crate) struct ServerLink {
    name: CompactString,
    current: Mutex<Conn>,
    state: Mutex<LinkState>,
    /// Keeps the replacement connection alive (dropping it cancels it).
    replacement: Mutex<Option<McpClientHandle>>,
    retired: AtomicBool,
    serialise: tokio::sync::Mutex<()>,
    connector: Connector,
    base_delay: Duration,
    health: Mutex<Option<Health>>,
    /// When the link last became `Failed`, how many cycles failed in a row,
    /// the last attempt's bounded reason and whether it needs a login.
    failed: Mutex<Option<FailedCycle>>,
    failed_cycles: AtomicU32,
    /// A `headersHelper` server: a 401 retires the connection and reconnects.
    reauth: AtomicBool,
    /// Bumped each time a replacement connection is installed.
    generation: AtomicU32,
    last_reauth: Mutex<Option<tokio::time::Instant>>,
}

struct FailedCycle {
    at: tokio::time::Instant,
    attempts: usize,
    reason: Option<String>,
    needs_login: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl ServerLink {
    pub(crate) fn new(
        name: CompactString,
        initial: Conn,
        connector: Connector,
        base_delay: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            current: Mutex::new(initial),
            state: Mutex::new(LinkState::Connected),
            replacement: Mutex::new(None),
            retired: AtomicBool::new(false),
            serialise: tokio::sync::Mutex::new(()),
            connector,
            base_delay,
            health: Mutex::new(None),
            failed: Mutex::new(None),
            failed_cycles: AtomicU32::new(0),
            reauth: AtomicBool::new(false),
            generation: AtomicU32::new(0),
            last_reauth: Mutex::new(None),
        })
    }

    /// Re-run the connector (and so the `headersHelper`) when a call is
    /// rejected with 401 on a healthy transport.
    pub(crate) fn enable_reauth(&self) {
        self.reauth.store(true, Ordering::Release);
    }

    /// A call on this link failed with 401. On a `headersHelper` link this
    /// retires the current connection and runs one reconnect cycle before the
    /// caller reports the error; the failed call is never replayed. `true`
    /// when a fresh connection is now installed.
    pub(crate) async fn reauthenticate(&self) -> bool {
        if !self.reauth.load(Ordering::Acquire) || self.retired.load(Ordering::Acquire) {
            return false;
        }
        {
            let mut last = lock(&self.last_reauth);
            let now = tokio::time::Instant::now();
            if last.is_some_and(|at| now.duration_since(at) < REAUTH_MIN_GAP) {
                return false;
            }
            *last = Some(now);
        }
        self.force_reconnect().await.is_ok()
    }

    async fn force_reconnect(&self) -> Result<Conn, String> {
        let observed = self.generation.load(Ordering::Acquire);
        let _serial = self.serialise.lock().await;
        // Another caller already replaced the connection this one saw.
        if self.generation.load(Ordering::Acquire) != observed {
            return Ok(self.conn());
        }
        self.reconnect_locked(self.conn()).await
    }

    pub(crate) fn bind_health(&self, health: Health) {
        *lock(&self.health) = Some(health);
    }

    pub(crate) fn state(&self) -> LinkState {
        *lock(&self.state)
    }

    /// Bounded, credential-free reason shown for a failed server: the last
    /// attempt's classified error and when the link will try again.
    pub(crate) fn failure_message(&self) -> String {
        let failed = lock(&self.failed);
        let (attempts, reason, needs_login) = failed
            .as_ref()
            .map_or((MAX_RECONNECT_ATTEMPTS, None, false), |failed| {
                (failed.attempts, failed.reason.clone(), failed.needs_login)
            });
        let attempts_text = if attempts == 1 {
            "1 reconnect attempt".to_owned()
        } else {
            format!("{attempts} reconnect attempts")
        };
        let mut text = format!("connection dropped; {attempts_text} failed");
        if let Some(reason) = reason {
            text.push_str(&format!(": {reason}"));
        }
        let cooldown = cooldown(self.failed_cycles.load(Ordering::Acquire));
        if needs_login {
            text.push_str(&format!(" (run mini-agent mcp login {}", self.name));
        } else {
            text.push_str(&format!(" (run /mcp reconnect {}", self.name));
        }
        text.push_str(&format!(
            "; retries automatically after {} min)",
            cooldown.as_secs() / 60
        ));
        text
    }

    pub(crate) fn conn(&self) -> Conn {
        lock(&self.current).clone()
    }

    /// Dropping the owning handle ends the link and its replacement.
    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        drop(lock(&self.replacement).take());
    }

    /// The live connection, reconnecting first when the transport closed.
    pub(crate) async fn ensure_connected(&self) -> Result<Conn, String> {
        let _serial = self.serialise.lock().await;
        if self.retired.load(Ordering::Acquire) {
            return Err(self.retired_message());
        }
        let conn = self.conn();
        if !conn.peer.is_transport_closed() {
            return Ok(conn);
        }
        if self.state() == LinkState::Failed {
            let due = lock(&self.failed).as_ref().is_some_and(|failed| {
                failed.at.elapsed() >= cooldown(self.failed_cycles.load(Ordering::Acquire))
            });
            if !due {
                return Err(format!(
                    "MCP server '{}' {}",
                    self.name,
                    self.failure_message()
                ));
            }
        }
        self.reconnect_locked(conn).await
    }

    fn retired_message(&self) -> String {
        format!(
            "MCP connection retired; server '{0}' was replaced or removed, ask the user to run /mcp reconnect {0}",
            self.name
        )
    }

    /// One reconnect cycle; the caller holds `serialise`.
    async fn reconnect_locked(&self, conn: Conn) -> Result<Conn, String> {
        let retired = || self.retired_message();
        *lock(&self.state) = LinkState::Reconnecting;
        let attempt = lock(&self.health)
            .clone()
            .map(|health| health.begin(&self.name, AttemptKind::Connection));
        let mut delay = self.base_delay;
        let mut last_error: Option<(String, bool)> = None;
        let mut attempts_made = 0;
        for number in 1..=MAX_RECONNECT_ATTEMPTS {
            let waited = tokio::select! {
                biased;
                _ = crate::agent::runner::current_work_scope_cancelled() => false,
                _ = tokio::time::sleep(delay) => true,
            };
            delay = delay.saturating_mul(2);
            if !waited || self.retired.load(Ordering::Acquire) {
                *lock(&self.state) = if lock(&self.failed).is_some() {
                    LinkState::Failed
                } else {
                    LinkState::Connected
                };
                if let Some(attempt) = attempt {
                    attempt.finish(AttemptOutcome::Cancelled);
                }
                return Err(retired_or_cancelled(self.retired.load(Ordering::Acquire)));
            }
            tracing::debug!(
                "MCP reconnecting dropped server '{}' (attempt {number}/{MAX_RECONNECT_ATTEMPTS})",
                self.name
            );
            attempts_made = number;
            let connected = tokio::select! {
                biased;
                _ = crate::agent::runner::current_work_scope_cancelled() => None,
                result = (self.connector)() => Some(result),
            };
            match connected {
                None => {
                    *lock(&self.state) = if lock(&self.failed).is_some() {
                        LinkState::Failed
                    } else {
                        LinkState::Connected
                    };
                    if let Some(attempt) = attempt {
                        attempt.finish(AttemptOutcome::Cancelled);
                    }
                    return Err("MCP reconnect cancelled".to_owned());
                }
                Some(Ok(handle)) => {
                    if self.retired.load(Ordering::Acquire) {
                        return Err(retired());
                    }
                    let fresh = Conn {
                        peer: handle.peer(),
                        elicitation: handle.elicitation.clone(),
                        tools: Arc::clone(&conn.tools),
                        auxiliary: Arc::clone(&conn.auxiliary),
                    };
                    let previous = lock(&self.replacement).replace(handle);
                    {
                        // An initializer consuming either invalidation must
                        // see this peer when it samples the current connection.
                        let mut current = lock(&self.current);
                        conn.tools
                            .adopt_replacement(fresh.elicitation.tools_changed.clone());
                        conn.auxiliary
                            .adopt_replacement(fresh.elicitation.auxiliary_changed.clone());
                        *current = fresh.clone();
                    }
                    drop(previous);
                    self.generation.fetch_add(1, Ordering::AcqRel);
                    *lock(&self.failed) = None;
                    self.failed_cycles.store(0, Ordering::Release);
                    *lock(&self.state) = LinkState::Connected;
                    if let Some(attempt) = attempt {
                        attempt.finish(AttemptOutcome::Succeeded);
                    }
                    return Ok(fresh);
                }
                Some(Err(error)) => {
                    let (reason, auth) = classify(&error);
                    last_error = Some((reason, auth));
                    // A rejected credential cannot be fixed by retrying.
                    if matches!(last_error, Some((_, true))) {
                        break;
                    }
                }
            }
        }
        let (reason, needs_login) = last_error.unzip();
        let reason = reason.map(|reason| super::health::bound_detail(&reason));
        self.failed_cycles.fetch_add(1, Ordering::AcqRel);
        *lock(&self.failed) = Some(FailedCycle {
            at: tokio::time::Instant::now(),
            attempts: attempts_made.max(1),
            reason: reason.clone(),
            needs_login: needs_login.unwrap_or(false),
        });
        *lock(&self.state) = LinkState::Failed;
        let message = format!("MCP server '{}' {}", self.name, self.failure_message());
        if let Some(attempt) = attempt {
            match &reason {
                Some(reason) => attempt.finish_with(AttemptOutcome::Failed, reason),
                None => attempt.finish(AttemptOutcome::Failed),
            }
        }
        Err(message)
    }
}

/// Cool-down before the next cycle after `cycles` consecutive failed ones.
fn cooldown(cycles: u32) -> Duration {
    let index = (cycles.max(1) as usize - 1).min(COOLDOWNS.len() - 1);
    COOLDOWNS[index]
}

/// A bounded, credential-free reason for a failed attempt and whether it was
/// an authentication failure (no use retrying within the cycle). Host-written
/// failure text is kept; anything that came off the wire is reduced to a
/// fixed class so no URL or header value can reach the health row.
fn classify(error: &anyhow::Error) -> (String, bool) {
    use super::client::ConnectFailureKind as Kind;
    if let Some((kind, detail)) = super::client::connect_failure_of(error) {
        return match kind {
            Kind::AuthRequired => (format!("authentication required: {detail}"), true),
            Kind::InitTimedOut => ("initialization timed out".to_owned(), false),
            Kind::Cancelled => ("cancelled".to_owned(), false),
            Kind::Local => (detail, false),
        };
    }
    let text = format!("{error:#}").to_ascii_lowercase();
    let has_status = |wanted: &dyn Fn(&str) -> bool| {
        text.split(|c: char| !c.is_ascii_digit())
            .any(|token| token.len() == 3 && wanted(token))
    };
    let class = if text.contains("unauthorized")
        || text.contains("auth required")
        || text.contains("forbidden")
        || has_status(&|code| code == "401" || code == "403")
    {
        return (
            "authentication required (401/403): the credential was rejected".to_owned(),
            true,
        );
    } else if text.contains("timed out") || text.contains("timeout") {
        "request timed out"
    } else if has_status(&|code| code.starts_with('5')) {
        "server error (5xx)"
    } else if text.contains("dns")
        || text.contains("resolve")
        || text.contains("lookup")
        || text.contains("name or service")
    {
        "DNS lookup failed"
    } else if text.contains("refused") || text.contains("connect") || text.contains("unreachable") {
        "connection refused or unreachable"
    } else if text.contains("source changed") {
        "the server definition changed"
    } else {
        "connection failed"
    };
    (class.to_owned(), false)
}

fn retired_or_cancelled(retired: bool) -> String {
    if retired {
        "MCP connection retired; ask the user to run /mcp reconnect".to_owned()
    } else {
        "MCP reconnect cancelled".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn http_response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    async fn read_request(
        stream: &mut tokio::net::TcpStream,
    ) -> Option<(String, serde_json::Value)> {
        let mut buffer = Vec::new();
        let header_end = loop {
            if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            let mut chunk = [0_u8; 4096];
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let method = head.split(' ').next()?.to_string();
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buffer.len() < header_end + length {
            let mut chunk = [0_u8; 4096];
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body = serde_json::from_slice(&buffer[header_end..header_end + length])
            .unwrap_or(serde_json::Value::Null);
        Some((method, body))
    }

    /// A tiny stateless streamable-HTTP MCP server. `fail_initialize` answers
    /// that many `initialize` POSTs with `fail_status` first. Returns the URL
    /// and a counter of `initialize` requests received.
    async fn serve(
        fail_initialize: usize,
        fail_status: &'static str,
    ) -> Option<(String, Arc<AtomicUsize>)> {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(error) => panic!("loopback bind failed: {error}"),
        };
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let initializes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&initializes);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let counter = Arc::clone(&counter);
                tokio::spawn(async move {
                    let Some((method, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let response = match (method.as_str(), body.get("id")) {
                        ("POST", None) => http_response("202 Accepted", "text/plain", b""),
                        ("POST", Some(id)) => match body["method"].as_str() {
                            Some("initialize") => {
                                if counter.fetch_add(1, Ordering::SeqCst) < fail_initialize {
                                    http_response(fail_status, "text/plain", b"nope")
                                } else {
                                    http_response(
                                        "200 OK",
                                        "application/json",
                                        &serde_json::to_vec(&serde_json::json!({
                                            "jsonrpc": "2.0", "id": id,
                                            "result": {
                                                "protocolVersion": body["params"]["protocolVersion"],
                                                "capabilities": {"tools": {}},
                                                "serverInfo": {"name": "t", "version": "0"}
                                            }
                                        }))
                                        .unwrap(),
                                    )
                                }
                            }
                            _ => http_response("404 Not Found", "text/plain", b""),
                        },
                        _ => http_response("405 Method Not Allowed", "text/plain", b""),
                    };
                    let _ = stream.write_all(&response).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Some((url, initializes))
    }

    async fn connect(url: &str) -> anyhow::Result<McpClientHandle> {
        McpClientHandle::connect_http_with_timeout(
            "t".into(),
            url,
            &Default::default(),
            None,
            None,
            Duration::from_secs(5),
        )
        .await
    }

    fn conn_of(handle: &McpClientHandle) -> Conn {
        Conn {
            peer: handle.peer(),
            elicitation: handle.elicitation.clone(),
            tools: Arc::clone(&handle.tools),
            auxiliary: Arc::clone(&handle.auxiliary),
        }
    }

    #[tokio::test]
    async fn dropped_transport_reconnects_and_the_next_call_uses_the_new_peer() {
        let Some((url, initializes)) = serve(0, "200 OK").await else {
            return;
        };
        let original = connect(&url).await.unwrap();
        let connector_url = url.clone();
        let connector: Connector = Arc::new(move || {
            let url = connector_url.clone();
            async move { connect(&url).await }.boxed()
        });
        let link = ServerLink::new(
            "t".into(),
            conn_of(&original),
            connector,
            Duration::from_millis(5),
        );
        let health = Health::default();
        link.bind_health(health.clone());
        // Healthy: no reconnect, same peer.
        link.ensure_connected().await.unwrap();
        assert_eq!(initializes.load(Ordering::SeqCst), 1);
        // The transport drops.
        original.running_service.cancellation_token().cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !original.peer().is_transport_closed() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let fresh = link.ensure_connected().await.unwrap();
        assert!(!fresh.peer.is_transport_closed());
        assert_eq!(initializes.load(Ordering::SeqCst), 2);
        assert_eq!(link.state(), LinkState::Connected);
        assert_eq!(
            health.snapshot().servers["t"].connection.unwrap().outcome,
            AttemptOutcome::Succeeded
        );
        // A second call reuses the replacement without reconnecting again.
        link.ensure_connected().await.unwrap();
        assert_eq!(initializes.load(Ordering::SeqCst), 2);
        // Retiring (the owning handle dropped) refuses and closes it.
        link.retire();
        assert!(link.ensure_connected().await.is_err());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !fresh.peer.is_transport_closed() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn five_failed_attempts_mark_the_server_failed_and_stop_retrying() {
        let Some((url, _)) = serve(0, "200 OK").await else {
            return;
        };
        let original = connect(&url).await.unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let recovered = Arc::new(AtomicBool::new(false));
        let back = Arc::clone(&recovered);
        let revived = Arc::new(Mutex::new(Some(connect(&url).await.unwrap())));
        let connector: Connector = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let handle = back
                .load(Ordering::SeqCst)
                .then(|| revived.lock().unwrap().take())
                .flatten();
            async move { handle.ok_or_else(|| anyhow::anyhow!("HTTP 503 Service Unavailable")) }
                .boxed()
        });
        let link = ServerLink::new(
            "t".into(),
            conn_of(&original),
            connector,
            Duration::from_millis(1),
        );
        let health = Health::default();
        link.bind_health(health.clone());
        original.running_service.cancellation_token().cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !original.peer().is_transport_closed() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let error = link.ensure_connected().await.err().unwrap();
        assert!(error.contains("5 reconnect attempts failed"), "{error}");
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_RECONNECT_ATTEMPTS);
        assert_eq!(link.state(), LinkState::Failed);
        assert_eq!(
            health.snapshot().servers["t"].connection.unwrap().outcome,
            AttemptOutcome::Failed
        );
        // The last attempt's class is recorded and shown (never raw text).
        assert!(error.contains("server error (5xx)"), "{error}");
        let detail = health.snapshot().servers["t"]
            .connection_detail
            .clone()
            .unwrap();
        assert!(detail.contains("server error"), "{detail}");
        // Failed is held during the cool-down: no further attempts.
        assert!(link.ensure_connected().await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_RECONNECT_ATTEMPTS);
        // Once the cool-down has passed one new cycle runs, and it heals the
        // link when the server is back.
        recovered.store(true, Ordering::SeqCst);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(119)).await;
        assert!(link.ensure_connected().await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_RECONNECT_ATTEMPTS);
        tokio::time::advance(Duration::from_secs(2)).await;
        let healed = link.ensure_connected().await.unwrap();
        assert!(!healed.peer.is_transport_closed());
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_RECONNECT_ATTEMPTS + 1);
        assert_eq!(link.state(), LinkState::Connected);
    }

    #[test]
    fn cooldown_grows_and_caps() {
        assert_eq!(cooldown(1), Duration::from_secs(120));
        assert_eq!(cooldown(2), Duration::from_secs(300));
        assert_eq!(cooldown(3), Duration::from_secs(900));
        assert_eq!(cooldown(40), Duration::from_secs(900));
    }

    #[test]
    fn failure_classes_never_carry_raw_transport_text() {
        let (reason, auth) = classify(&anyhow::anyhow!(
            "HTTP 401 for https://u:pw@host/x?k=SECRET"
        ));
        assert!(
            auth && !reason.contains("SECRET") && !reason.contains("pw"),
            "{reason}"
        );
        let (reason, auth) = classify(&anyhow::anyhow!("error sending request: dns error"));
        assert!(!auth && reason == "DNS lookup failed", "{reason}");
        let (reason, _) = classify(&anyhow::anyhow!("weird token=SECRET"));
        assert_eq!(reason, "connection failed");
    }

    #[tokio::test]
    async fn a_rejected_credential_on_a_live_link_reruns_the_connector_once() {
        let Some((url, _)) = serve(0, "200 OK").await else {
            return;
        };
        let original = connect(&url).await.unwrap();
        let spare = Arc::new(Mutex::new(Some(connect(&url).await.unwrap())));
        let runs = Arc::new(AtomicUsize::new(0));
        let (counter, spare_for_connector) = (Arc::clone(&runs), Arc::clone(&spare));
        let connector: Connector = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let handle = spare_for_connector.lock().unwrap().take();
            async move { handle.ok_or_else(|| anyhow::anyhow!("down")) }.boxed()
        });
        let link = ServerLink::new(
            "t".into(),
            conn_of(&original),
            connector,
            Duration::from_millis(1),
        );
        // Not a `headersHelper` link: a 401 changes nothing.
        assert!(!link.reauthenticate().await);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        link.enable_reauth();
        assert!(!original.peer().is_transport_closed());
        assert!(link.reauthenticate().await, "the healthy link reconnects");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(link.state(), LinkState::Connected);
        // A burst of 401s cannot loop reconnects.
        assert!(!link.reauthenticate().await);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn backoff_doubles_from_the_base_delay() {
        let Some((url, _)) = serve(0, "200 OK").await else {
            return;
        };
        let original = connect(&url).await.unwrap();
        let connector: Connector = Arc::new(|| async { Err(anyhow::anyhow!("down")) }.boxed());
        let link = ServerLink::new(
            "t".into(),
            conn_of(&original),
            connector,
            Duration::from_millis(20),
        );
        original.running_service.cancellation_token().cancel();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        let _ = link.ensure_connected().await;
        // 20 + 40 + 80 + 160 + 320 ms of sleeping at least.
        assert!(started.elapsed() >= Duration::from_millis(620));
    }

    /// Like [`serve`] but with tools, resources and a per-connection tool name:
    /// `tool_v<N>` where N is the number of `initialize` requests so far, so a
    /// reconnect to a restarted server visibly exposes a different tool set.
    async fn serve_catalogue() -> Option<(String, Arc<AtomicUsize>)> {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(error) => panic!("loopback bind failed: {error}"),
        };
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let initializes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&initializes);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let counter = Arc::clone(&counter);
                tokio::spawn(async move {
                    let Some((method, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let json = |value: serde_json::Value| {
                        http_response(
                            "200 OK",
                            "application/json",
                            &serde_json::to_vec(&value).unwrap(),
                        )
                    };
                    let response = match (method.as_str(), body.get("id")) {
                        ("POST", None) => http_response("202 Accepted", "text/plain", b""),
                        ("POST", Some(id)) => {
                            let generation = counter.load(Ordering::SeqCst);
                            match body["method"].as_str() {
                                Some("initialize") => {
                                    counter.fetch_add(1, Ordering::SeqCst);
                                    json(serde_json::json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "result": {
                                            "protocolVersion": body["params"]["protocolVersion"],
                                            "capabilities": {"tools": {"listChanged": true}, "resources": {}},
                                            "serverInfo": {"name": "t", "version": "0"}
                                        }
                                    }))
                                }
                                Some("tools/list") => json(serde_json::json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "result": {"tools": [{
                                        "name": format!("tool_v{generation}"),
                                        "inputSchema": {"type": "object"}
                                    }]}
                                })),
                                Some("resources/list") => json(serde_json::json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "result": {"resources": [{
                                        "uri": format!("mem://doc{generation}"), "name": "doc"
                                    }]}
                                })),
                                Some("resources/templates/list") => json(serde_json::json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "result": {"resourceTemplates": []}
                                })),
                                _ => http_response("404 Not Found", "text/plain", b""),
                            }
                        }
                        _ => http_response("405 Method Not Allowed", "text/plain", b""),
                    };
                    let _ = stream.write_all(&response).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Some((url, initializes))
    }

    async fn dropped(handle: &McpClientHandle) {
        handle.running_service.cancellation_token().cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !handle.peer().is_transport_closed() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    /// A link-managed handle for `url`, with the link installed on it.
    async fn linked(url: &str) -> McpClientHandle {
        let mut original = connect(url).await.unwrap();
        let connector_url = url.to_owned();
        let connector: Connector = Arc::new(move || {
            let url = connector_url.clone();
            async move { connect(&url).await }.boxed()
        });
        original.link = Some(ServerLink::new(
            "t".into(),
            conn_of(&original),
            connector,
            Duration::from_millis(5),
        ));
        original
    }

    #[cfg(feature = "hooks")]
    #[tokio::test]
    async fn hook_registry_stays_bound_to_live_parent_when_same_named_child_retires() {
        let Some((url, initializes)) = serve_catalogue().await else {
            return;
        };
        let mut parent = linked(&url).await;
        parent.server_name = "scoped-hook-server".into();
        let parent_scope = crate::agent::runner::AgentWorkScope::new();
        let parent_peers =
            crate::extras::hooks::backend::capture_mcp_peers(std::slice::from_ref(&parent));
        parent_scope.set_hook_mcp_peers(parent_peers.clone());
        let mut child = linked(&url).await;
        child.server_name = parent.server_name.clone();
        let child_scope = crate::agent::runner::AgentWorkScope::new();
        child_scope.set_hook_mcp_peers(crate::extras::hooks::backend::capture_mcp_peers(
            std::slice::from_ref(&child),
        ));
        drop(child);
        let invoke = || {
            crate::extras::hooks::backend::call_mcp(
                "scoped-hook-server",
                "tool_v2",
                serde_json::Map::new(),
                Duration::from_secs(5),
            )
        };
        let child_result = child_scope.run(invoke()).await;
        assert!(String::from_utf8_lossy(&child_result.stderr).contains("not connected"));
        let result = parent_scope.run(invoke()).await;
        assert!(String::from_utf8_lossy(&result.stderr).contains("not annotated readOnlyHint"));
        assert!(parent_peers["scoped-hook-server"].is_current());
        let generations = initializes.load(Ordering::SeqCst);
        drop(parent);
        let result = parent_scope.run(invoke()).await;
        assert!(String::from_utf8_lossy(&result.stderr).contains("not connected"));
        assert_eq!(
            initializes.load(Ordering::SeqCst),
            generations,
            "retired capabilities must not reconnect"
        );
    }

    // mini-agent-bu3wp: resource/prompt discovery and reads reconnect like tools/call.
    #[tokio::test]
    async fn resource_catalogue_reaches_the_replacement_connection_after_a_drop() {
        let Some((url, initializes)) = serve_catalogue().await else {
            return;
        };
        let original = linked(&url).await;
        let client = crate::extras::mcp::catalogue::RpcClient::capture(&original);
        dropped(&original).await;
        // A link-managed server stays usable after the drop (the old guard
        // refused with Cancelled for ever).
        assert!(client.is_current());
        original
            .auxiliary
            .ensure(&client, Duration::from_secs(5))
            .await;
        let found = original.auxiliary.get().expect("catalogue discovered");
        assert_eq!(initializes.load(Ordering::SeqCst), 2, "one reconnect");
        assert_eq!(found.resources.len(), 1);
        assert_eq!(found.resources[0].uri, "mem://doc2");
        assert!(!client.live_peer().is_transport_closed());
    }

    // mini-agent-omfna: the tool list is relisted from the replacement and its
    // list_changed notifications are observed.
    #[tokio::test]
    async fn reconnect_relists_tools_and_follows_the_replacements_list_changed() {
        let Some((url, _)) = serve_catalogue().await else {
            return;
        };
        let original = linked(&url).await;
        let list = |handle: &McpClientHandle| {
            let peer = handle.live_peer();
            let options = handle.options.clone();
            let tools = Arc::clone(&handle.tools);
            let defer = handle.defer;
            async move {
                tools
                    .get_or_list(|| {
                        super::super::client::list_bounded_tools(
                            &peer,
                            Duration::from_secs(5),
                            &options,
                            defer,
                        )
                    })
                    .await
                    .map(|cached| {
                        cached
                            .listed
                            .entries
                            .iter()
                            .map(|e| e.definition.name.to_string())
                            .collect::<Vec<_>>()
                    })
            }
        };
        assert_eq!(list(&original).await.unwrap(), ["tool_v1"]);
        assert!(!original.tools.is_stale());
        dropped(&original).await;
        let link = original.link.clone().unwrap();
        link.ensure_connected().await.unwrap();
        // The manager sees the change without any notification.
        assert!(original.tools.is_stale(), "reconnect marks tools stale");
        assert!(original.auxiliary.is_stale());
        assert_eq!(list(&original).await.unwrap(), ["tool_v2"]);
        assert!(!original.tools.is_stale());
        // A list_changed notification on the replacement connection is observed.
        link.conn()
            .elicitation
            .tools_changed
            .store(true, Ordering::Release);
        assert!(original.tools.is_stale());
        let _ = list(&original).await.unwrap();
        assert!(!original.tools.is_stale());
        link.conn()
            .elicitation
            .auxiliary_changed
            .store(true, Ordering::Release);
        assert!(original.auxiliary.is_stale());
    }

    // mini-agent-yqb9w: /mcp <server> lists through the live peer after a reconnect.
    #[tokio::test]
    async fn cached_tools_lists_from_the_replacement_after_a_reconnect() {
        let Some((url, _)) = serve_catalogue().await else {
            return;
        };
        let original = linked(&url).await;
        let names = |listed: Arc<crate::extras::mcp::client::ListedTools>| {
            listed
                .entries
                .iter()
                .map(|e| e.definition.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(original.cached_tools().await.unwrap()), ["tool_v1"]);
        dropped(&original).await;
        original
            .link
            .clone()
            .unwrap()
            .ensure_connected()
            .await
            .unwrap();
        assert!(original.tools.is_stale());
        assert_eq!(names(original.cached_tools().await.unwrap()), ["tool_v2"]);
        assert!(!original.tools.is_stale());
    }

    #[tokio::test]
    async fn queued_tool_collection_lists_from_the_replacement_after_admission() {
        let Some((url, initializes)) = serve_catalogue().await else {
            return;
        };
        let original = linked(&url).await;
        assert_eq!(
            original.cached_tools().await.unwrap().entries[0]
                .definition
                .name
                .as_ref(),
            "tool_v1"
        );
        let manager = super::super::McpClientManager::from_handles(vec![original]);
        let original = &manager.handles[0];
        let sem = Arc::new(tokio::sync::Semaphore::new(0));
        let mut collecting = std::pin::pin!(manager.collect_tools_with_admission(
            None,
            None,
            super::super::McpToolTimeouts::default(),
            sem.clone(),
        ));
        assert!(futures::poll!(&mut collecting).is_pending());

        dropped(original).await;
        original
            .link
            .as_ref()
            .unwrap()
            .ensure_connected()
            .await
            .unwrap();
        assert_eq!(initializes.load(Ordering::SeqCst), 2);
        assert!(original.tools.is_stale());
        sem.add_permits(1);

        let tools = tokio::time::timeout(Duration::from_secs(5), collecting)
            .await
            .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].registered_name.as_str(), "tool_v2");
        assert!(!original.tools.is_stale());
    }

    // mini-agent-bu3wp: mcp_tool hooks reconnect instead of "not connected".
    #[cfg(feature = "hooks")]
    #[tokio::test]
    async fn mcp_tool_hook_reaches_the_server_after_a_transport_drop() {
        let Some((url, initializes)) = serve_catalogue().await else {
            return;
        };
        let mut original = linked(&url).await;
        original.server_name = "bu3wp-hook-server".into();
        let scope = crate::agent::runner::AgentWorkScope::new();
        scope.set_hook_mcp_peers(crate::extras::hooks::backend::capture_mcp_peers(
            std::slice::from_ref(&original),
        ));
        dropped(&original).await;
        let result = scope
            .run(crate::extras::hooks::backend::call_mcp(
                "bu3wp-hook-server",
                "tool_v2",
                serde_json::Map::new(),
                Duration::from_secs(5),
            ))
            .await;
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        // It reached the replacement: the read-only gate (not the connectivity
        // gate) is what refuses an unannotated tool.
        assert!(stderr.contains("not annotated readOnlyHint"), "{stderr}");
        assert_eq!(initializes.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn first_connect_retries_transient_5xx_but_not_4xx() {
        let Some((url, initializes)) = serve(2, "503 Service Unavailable").await else {
            return;
        };
        let handle =
            super::super::client::connect_http_retrying_for_test(&url, Duration::from_millis(5))
                .await
                .unwrap();
        assert!(!handle.peer().is_transport_closed());
        assert_eq!(initializes.load(Ordering::SeqCst), 3);

        // 4xx (and auth) responses are not retried.
        let Some((url, initializes)) = serve(100, "401 Unauthorized").await else {
            return;
        };
        let result =
            super::super::client::connect_http_retrying_for_test(&url, Duration::from_millis(5))
                .await;
        assert!(result.is_err());
        assert_eq!(initializes.load(Ordering::SeqCst), 1);

        // A persistent 5xx stops after the initial attempt plus 3 retries.
        let Some((url, initializes)) = serve(100, "500 Internal Server Error").await else {
            return;
        };
        let result =
            super::super::client::connect_http_retrying_for_test(&url, Duration::from_millis(5))
                .await;
        assert!(result.is_err());
        assert_eq!(initializes.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn first_connect_total_time_is_bounded_by_the_startup_budget() {
        use super::super::client::retry_transient_connect;
        // A hanging attempt is cut off at the budget and never retried.
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let started = std::time::Instant::now();
        let result: anyhow::Result<()> = retry_transient_connect(
            || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Ok(())
                }
            },
            3,
            Duration::from_millis(5),
            Duration::from_millis(100),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_secs(2));

        // A server-requested wait longer than the remaining budget stops retries.
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let result: anyhow::Result<()> = retry_transient_connect(
            || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    Err(anyhow::anyhow!(
                        "HTTP 429 Too Many Requests [retry-after: 30]: slow down"
                    ))
                }
            },
            3,
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn first_connect_huge_retry_after_stops_retries_without_panicking() {
        use super::super::client::retry_transient_connect;
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let result: anyhow::Result<()> = retry_transient_connect(
            || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    Err(anyhow::anyhow!(
                        "HTTP 503 Service Unavailable [retry-after: 18446744073709551615]: down"
                    ))
                }
            },
            3,
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn first_connect_retries_429_and_408_and_honours_retry_after() {
        use super::super::client::retry_transient_connect;
        for status in ["HTTP 429 Too Many Requests", "HTTP 408 Request Timeout"] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&attempts);
            let result: anyhow::Result<u8> = retry_transient_connect(
                || {
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n == 0 {
                            Err(anyhow::anyhow!("{status} [retry-after: 0]: later"))
                        } else {
                            Ok(7)
                        }
                    }
                },
                3,
                Duration::from_millis(5),
                Duration::from_secs(5),
            )
            .await;
            assert_eq!(result.unwrap(), 7, "{status}");
            assert_eq!(attempts.load(Ordering::SeqCst), 2);
        }
    }
}
