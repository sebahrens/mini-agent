use std::io::Read;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::session::Session;

pub(crate) const MAX_SESSION_BYTES: usize = 32 * 1024 * 1024;
/// Growth past the bytes a futile compaction left that re-arms mid-turn byte
/// pressure (2 MiB, 1/16 of the ceiling).
pub(crate) const MID_TURN_REARM_GROWTH_BYTES: usize = MAX_SESSION_BYTES / 16;
pub(crate) const MAX_SESSION_MESSAGES: usize = 100_000;

/// The persisted-storage error remains static and never includes session data.
/// Frontends can use the attached counts for an actionable, deduplicated notice.
#[derive(Debug)]
pub(crate) struct SessionSizeError {
    pub(crate) encoded_bytes: usize,
    pub(crate) limit_bytes: usize,
}

impl std::fmt::Display for SessionSizeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("persisted session exceeds the byte limit")
    }
}

impl std::error::Error for SessionSizeError {}

pub(crate) fn is_session_size_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SessionSizeError>().is_some()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SaveSizeState {
    #[default]
    Normal,
    NearLimit,
    Oversized,
}

/// Ephemeral presentation state: excluded from storage, canonical digests and
/// imports. Warn on size-state transitions, rather than on every later turn.
#[derive(Debug, Default, Clone)]
pub(crate) struct SaveNoticeState {
    size: SaveSizeState,
    encoded_bytes: Option<usize>,
    pending: Vec<String>,
}

/// A decode failure that keeps the serde location and, for a missing or
/// unknown field, the field name; never any file content (a type error's
/// message can quote a value, so it is reduced to its position).
fn decode_failure(error: serde_json::Error) -> anyhow::Error {
    let message = error.to_string();
    let field = ["unknown field `", "missing field `"]
        .iter()
        .find_map(|prefix| {
            let rest = message.strip_prefix(prefix)?;
            let name = rest.split('`').next()?;
            let kind = if prefix.starts_with("unknown") {
                "unknown"
            } else {
                "missing"
            };
            (name.len() <= 64).then(|| format!(", {kind} field `{name}`"))
        })
        .unwrap_or_default();
    anyhow::anyhow!(
        "invalid persisted session JSON (line {}, column {}{field})",
        error.line(),
        error.column()
    )
}

fn newer_format_error(format: u32, written_by: &str) -> anyhow::Error {
    let by = if written_by.is_empty() {
        "a newer mini-agent".to_owned()
    } else {
        format!(
            "{} (a newer build)",
            written_by.chars().take(120).collect::<String>()
        )
    };
    anyhow::anyhow!(
        "session saved by {by}, newer than this build (session format {format}, this build reads up to {}); upgrade mini-agent to open it",
        super::SESSION_FORMAT
    )
}

/// When `json` declares a format this build does not know, the typed error.
fn newer_format(json: &str) -> Option<anyhow::Error> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        session_format: u32,
        #[serde(default)]
        written_by: String,
    }
    let probe: Probe = serde_json::from_str(json).ok()?;
    (probe.session_format > super::SESSION_FORMAT)
        .then(|| newer_format_error(probe.session_format, &probe.written_by))
}

/// The field names `Session`'s own `Deserialize` declares, captured from its
/// derived `deserialize_struct` call so they cannot drift from the struct.
fn session_field_names() -> &'static [&'static str] {
    #[derive(Debug)]
    struct Captured(&'static [&'static str]);
    impl std::fmt::Display for Captured {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("captured session fields")
        }
    }
    impl std::error::Error for Captured {}
    impl serde::de::Error for Captured {
        fn custom<T: std::fmt::Display>(_: T) -> Self {
            Captured(&[])
        }
    }
    struct Capture;
    impl<'de> serde::Deserializer<'de> for Capture {
        type Error = Captured;
        fn deserialize_any<V: serde::de::Visitor<'de>>(self, _: V) -> Result<V::Value, Captured> {
            Err(Captured(&[]))
        }
        fn deserialize_struct<V: serde::de::Visitor<'de>>(
            self,
            _name: &'static str,
            fields: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Captured> {
            Err(Captured(fields))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map enum identifier ignored_any
        }
    }
    static FIELDS: std::sync::OnceLock<&'static [&'static str]> = std::sync::OnceLock::new();
    FIELDS.get_or_init(
        || match <Session as serde::Deserialize>::deserialize(Capture) {
            Err(Captured(fields)) => fields,
            Ok(_) => &[],
        },
    )
}

/// Top-level keys of a saved session that this build's `Session` does not
/// declare, with their raw values (borrowed while scanning, then owned).
fn unknown_top_level_fields(json: &str) -> Vec<(String, Box<serde_json::value::RawValue>)> {
    let known = session_field_names();
    if known.is_empty() {
        return Vec::new();
    }
    let Ok(top) = serde_json::from_str::<
        std::collections::BTreeMap<String, &serde_json::value::RawValue>,
    >(json) else {
        return Vec::new();
    };
    top.into_iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key, value.to_owned()))
        .collect()
}

/// Decode only bounded data. Provider/workspace compatibility and fresh runtime
/// grants belong to the host's import controller, never saved labels.
pub(crate) fn decode_session_json(json: &str) -> anyhow::Result<Session> {
    anyhow::ensure!(
        json.len() <= MAX_SESSION_BYTES,
        "persisted session exceeds the byte limit"
    );
    let mut session: Session = match serde_json::from_str(json) {
        Ok(session) => session,
        // A file written by a newer build may use a variant this one cannot
        // decode; say so instead of reporting corruption.
        Err(error) => return Err(newer_format(json).unwrap_or_else(|| decode_failure(error))),
    };
    if session.session_format > super::SESSION_FORMAT {
        return Err(newer_format_error(
            session.session_format,
            &session.written_by,
        ));
    }
    session.unknown_fields = unknown_top_level_fields(json);
    anyhow::ensure!(
        session.messages.len() <= MAX_SESSION_MESSAGES,
        "persisted session exceeds the message limit"
    );
    session
        .validate_native_persistence()
        .map_err(anyhow::Error::from)?;
    Ok(session)
}

#[cfg(test)]
thread_local! {
    /// Counts whole-session serializations on this test thread so tests can
    /// pin that per-event paths (tool calls/results) do not re-encode it.
    pub(crate) static SERIALIZE_BOUNDED_CALLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Whole-file session reads on this test thread (`read_private_string`),
    /// so tests can pin that head peeks avoid them.
    pub(crate) static FULL_SESSION_READS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Session file bytes. Identical to [`serialize_bounded_session`] except that a
/// tool-result row whose display `content` is `prefix + tool.output` writes the
/// output once (`content_prefix`), roughly halving tool-heavy files and the
/// session byte budget they consume (mini-agent-buv2v). Loading restores `content`
/// exactly, and every digest is taken over the canonical form, never this one.
pub(super) fn serialize_session_for_storage(session: &Session) -> anyhow::Result<String> {
    let _storage = super::StorageEncodingGuard::enable();
    serialize_bounded_session(session)
}

pub(super) fn serialize_bounded_session(session: &Session) -> anyhow::Result<String> {
    #[cfg(test)]
    SERIALIZE_BOUNDED_CALLS.with(|calls| calls.set(calls.get() + 1));
    // Encode the shared stores' coherent observation cut through a thread-local
    // override instead of deep-cloning the whole Session (mini-agent-hcb3s).
    #[cfg(feature = "subagents")]
    let _frozen = super::background_observation::SharedObservations::capture(session)
        .map(|observations| observations.install_frozen_serialization());
    session.validate_user_messages()?;
    anyhow::ensure!(
        session.messages.len() <= MAX_SESSION_MESSAGES,
        "persisted session exceeds the message limit"
    );
    struct BoundedJson {
        bytes: Vec<u8>,
        encoded_bytes: usize,
    }
    impl std::io::Write for BoundedJson {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.encoded_bytes = self.encoded_bytes.saturating_add(bytes.len());
            // Continue counting after overflow without retaining more bytes.
            // This reports the encoded size (including JSON escaping), while
            // keeping the buffer bounded and never writing a partial session.
            if self.encoded_bytes <= MAX_SESSION_BYTES {
                self.bytes.extend_from_slice(bytes);
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Encode shared task/account owners once. A separate count pass would not
    // constrain a second snapshot if one of those owners changed meanwhile.
    let mut json = BoundedJson {
        bytes: Vec::new(),
        encoded_bytes: 0,
    };
    serde_json::to_writer(&mut json, session)?;
    if !session.unknown_fields.is_empty() {
        // Re-emit fields a newer or differently featured build wrote, so a
        // round trip through this build does not erase them.
        use std::io::Write as _;
        let retained = json.encoded_bytes <= MAX_SESSION_BYTES;
        if retained && json.bytes.last() == Some(&b'}') {
            json.bytes.pop();
            json.encoded_bytes -= 1;
        }
        for (key, value) in &session.unknown_fields {
            write!(
                json,
                ",{}:{}",
                serde_json::to_string(key).unwrap_or_default(),
                value.get()
            )?;
        }
        json.write_all(b"}")?;
    }
    if json.encoded_bytes > MAX_SESSION_BYTES {
        return Err(SessionSizeError {
            encoded_bytes: json.encoded_bytes,
            limit_bytes: MAX_SESSION_BYTES,
        }
        .into());
    }
    String::from_utf8(json.bytes).map_err(|_| anyhow::anyhow!("invalid persisted session UTF-8"))
}

/// Why an exact read-only load refused a session file that exists. Typed so a
/// frontend can say which problem the user can fix; `Display` stays bounded
/// and never echoes file contents beyond the saved workspace label.
#[cfg(any(feature = "acp", test))]
#[derive(Debug)]
pub(crate) enum ExactLoadRefusal {
    /// The session was saved for a different workspace (the saved label).
    WorkspaceMismatch {
        #[cfg_attr(
            not(feature = "acp"),
            allow(
                dead_code,
                reason = "only the ACP load-failure mapping reads the saved label"
            )
        )]
        saved: String,
    },
    /// The file is not a session this build can read.
    Incompatible,
    /// The file holds a different session than the requested id.
    IdentityMismatch,
}

#[cfg(any(feature = "acp", test))]
impl std::fmt::Display for ExactLoadRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkspaceMismatch { .. } => {
                f.write_str("persisted session belongs to another workspace")
            }
            Self::Incompatible => f.write_str("persisted session is not readable by this version"),
            Self::IdentityMismatch => f.write_str("persisted session identity mismatch"),
        }
    }
}

#[cfg(any(feature = "acp", test))]
impl std::error::Error for ExactLoadRefusal {}

/// Exact, noncreating and nonrepairing import. Both retained directories are
/// supplied by the host; stored working_dir is compared as text, never opened.
#[cfg(any(feature = "acp", test))]
pub(crate) fn load_session_exact_read_only(
    sessions_root: &crate::paths::WorkspaceBinding,
    requested_id: &str,
    workspace: &crate::paths::WorkspaceBinding,
) -> anyhow::Result<Option<Session>> {
    crate::paths::validate_portable_component(requested_id)?;
    sessions_root.validate_private_root()?;
    workspace.validate().map_err(anyhow::Error::msg)?;
    let relative = PathBuf::from(format!("{requested_id}.json"));
    let mut file = match sessions_root.open_regular_relative(&relative) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    crate::fs::validate_private_file(&file)?;
    let identity = crate::fs::checked_file_metadata(&file)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_SESSION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_SESSION_BYTES,
        "persisted session exceeds the byte limit"
    );
    crate::fs::validate_private_file(&file)?;
    let current = sessions_root.open_regular_relative(&relative)?;
    crate::fs::validate_private_file(&current)?;
    crate::fs::ensure_same_file(
        &sessions_root.logical_relative_path(&relative)?,
        &identity,
        &crate::fs::checked_file_metadata(&current)?,
    )?;
    sessions_root.validate_private_root()?;
    workspace.validate().map_err(anyhow::Error::msg)?;
    let json = std::str::from_utf8(&bytes).map_err(|_| ExactLoadRefusal::Incompatible)?;
    let mut session = decode_session_json(json).map_err(|_| ExactLoadRefusal::Incompatible)?;
    if session.id != requested_id {
        return Err(ExactLoadRefusal::IdentityMismatch.into());
    }
    if !super::catalogue::same_workspace(&session.working_dir, workspace) {
        return Err(ExactLoadRefusal::WorkspaceMismatch {
            saved: session.working_dir.to_string(),
        }
        .into());
    }
    // Import history/task data, never explicit grants or concealed redo.
    session.permission_allowlist.clear();
    session.rewind_undo = None;
    Ok(Some(session))
}

fn session_dir() -> PathBuf {
    app_paths().sessions_dir()
}

pub(crate) fn session_path(session_id: &str) -> anyhow::Result<PathBuf> {
    crate::paths::validate_portable_component(session_id)?;
    Ok(session_dir().join(format!("{session_id}.json")))
}

pub fn tool_output_dir(session_id: &str) -> PathBuf {
    app_paths()
        .tool_outputs_dir()
        .join(crate::paths::opaque_name(
            "session-tool-output-directory",
            &[session_id.as_bytes()],
        ))
}

/// Directory for full-output command logs of `session_id`: the same private,
/// read-tool-authorized directory as tool-result spills. `None` when
/// tool-output persistence is unavailable.
pub(crate) fn command_log_dir(session_id: &str) -> Option<PathBuf> {
    if disabled("tool outputs") || crate::paths::process_paths_ref().is_err() {
        return None;
    }
    Some(tool_output_dir(session_id))
}

fn app_paths() -> &'static crate::paths::AppPaths {
    crate::paths::process_paths_ref().expect("startup must initialize application paths")
}

fn disabled(artifact: &'static str) -> bool {
    crate::paths::artifact_disabled(artifact)
}

pub(super) fn existing_session_dir() -> anyhow::Result<Option<PathBuf>> {
    let dir = session_dir();
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {
            crate::paths::ensure_private_directory(&dir)?;
            Ok(Some(dir))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_private_string(path: &Path) -> anyhow::Result<String> {
    #[cfg(test)]
    FULL_SESSION_READS.with(|reads| reads.set(reads.get() + 1));
    let file = crate::fs::open_private_file(path).map_err(|error| {
        anyhow::anyhow!("refusing unsafe session file {}: {}", path.display(), error)
    })?;
    // Reject an oversized file from its recorded length before allocating,
    // then bound the read itself in case the file grows concurrently.
    let recorded = file.metadata()?.len();
    anyhow::ensure!(
        recorded <= MAX_SESSION_BYTES as u64,
        "persisted session {} exceeds the session size limit ({} byte limit)",
        path.display(),
        MAX_SESSION_BYTES
    );
    let mut bytes = Vec::with_capacity(recorded as usize);
    file.take((MAX_SESSION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_SESSION_BYTES,
        "persisted session {} exceeds the session size limit ({} byte limit) while reading",
        path.display(),
        MAX_SESSION_BYTES
    );
    String::from_utf8(bytes)
        .map_err(|error| anyhow::anyhow!("session file {} is not UTF-8: {error}", path.display()))
}

#[cfg(test)]
pub(crate) fn config_path() -> PathBuf {
    app_paths().config_dir.clone()
}

/// Write `content` privately and atomically via a same-directory temporary
/// file. A crash mid-write leaves the previous version intact, and once this
/// returns `Ok` the new version is durable: the temporary file is `fsync`ed
/// before the rename and the directory after it (mini-agent-p73n1), so a
/// power loss cannot leave an undecodable session for `--continue` to skip.
pub fn atomic_write(path: &std::path::Path, content: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        crate::paths::ensure_private_directory(parent)?;
    }
    crate::fs::private_atomic_write_sync(path, content.as_bytes())?;
    Ok(())
}

#[cfg(all(test, unix))]
pub(crate) fn atomic_write_with_failure(
    path: &Path,
    content: &str,
    fail_rename: bool,
) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        crate::paths::ensure_private_directory(parent)?;
    }
    crate::fs::private_atomic_write_with_failure_sync(path, content.as_bytes(), fail_rename)?;
    Ok(())
}

// Strict writes are retained for persistence and stale-snapshot probes. Ordinary
// production consumers must use the shared recovering preparation path.
#[cfg(test)]
pub fn save_session(session: &Session) -> anyhow::Result<()> {
    prepare_save(session)?.commit()
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SaveEncoding {
    pub(crate) encoded_bytes: usize,
    pub(crate) undo_dropped: bool,
}

/// The single bounded shrink ladder. Callers must already own any mutation
/// authority required by their persistence domain; strict digests never call it.
fn encode_with_recovery<T>(
    session: &mut Session,
    mut encode: impl FnMut(&Session) -> anyhow::Result<T>,
    allow_undo_drop: bool,
) -> (anyhow::Result<T>, bool) {
    let mut result = encode(session);
    let undo_dropped = result.as_ref().is_err_and(is_session_size_error)
        && allow_undo_drop
        && session.rewind_undo.take().is_some();
    if undo_dropped {
        result = encode(session);
    }
    (result, undo_dropped)
}

/// Only an exact native actor may call this before sealing a new digest.
/// Immutable raw snapshots and replay hashes keep the strict serializer.
pub(crate) fn encode_owned_session(
    session: &mut Session,
    in_flight: bool,
) -> anyhow::Result<(String, Option<String>, SaveEncoding)> {
    let encode = |session: &Session| {
        let canonical = serialize_bounded_session(session)?;
        let denied = if in_flight {
            let _projection = super::native_replay::InFlightEncoding::install();
            Some(serialize_bounded_session(session)?)
        } else {
            None
        };
        Ok((canonical, denied))
    };
    let (result, undo_dropped) = encode_with_recovery(session, encode, true);
    let (canonical, denied) = result?;
    let encoding = SaveEncoding {
        encoded_bytes: denied.as_ref().unwrap_or(&canonical).len(),
        undo_dropped,
    };
    Ok((canonical, denied, encoding))
}

pub(crate) fn record_native_undo_drop(session: &mut Session, encoding: SaveEncoding) {
    if encoding.undo_dropped && session.rewind_undo.take().is_some() {
        session
            .save_notice_state
            .pending
            .push("undo snapshot dropped to stay within the session size limit".into());
    }
}

/// Adopt only an acknowledged native owner's encoding decision. Notices are
/// queued for its frontend, rather than printed by a blocking storage worker.
pub(crate) fn adopt_native_encoding(session: &mut Session, encoding: SaveEncoding) {
    record_native_undo_drop(session, encoding);
    let mut pending = Vec::new();
    session.save_notice_state.encoded_bytes = Some(encoding.encoded_bytes);
    report_save_success(session, |notice| pending.push(notice.to_owned()));
    session.save_notice_state.pending.extend(pending);
}

pub(crate) fn queue_native_save_failure(session: &mut Session, error: &anyhow::Error) {
    let mut pending = Vec::new();
    report_save_failure(session, error, |notice| pending.push(notice.to_owned()));
    session.save_notice_state.pending.extend(pending);
}

pub(crate) fn report_pending_save_notices(session: &mut Session, mut notice: impl FnMut(&str)) {
    for pending in std::mem::take(&mut session.save_notice_state.pending) {
        notice(&pending);
    }
}

/// Save with the bounded recovery policy shared by ordinary frontends.
/// Only optional rewind undo may be discarded; history is never truncated.
pub(crate) fn save_session_recovering(
    session: &mut Session,
    mut notice: impl FnMut(&str),
) -> anyhow::Result<()> {
    let prepared = prepare_save_recovering(session, &mut notice)?;
    prepared.commit()?;
    report_save_success(session, notice);
    Ok(())
}

/// Capture bytes before any disk publication. Native snapshots stay strict:
/// removing undo would invalidate their canonical replay/publication digest.
pub(crate) fn prepare_save_recovering(
    session: &mut Session,
    notice: impl FnMut(&str),
) -> anyhow::Result<PreparedSave> {
    prepare_save_recovering_with(session, notice, true)
}

/// `measure_native` encodes a native session once just to learn its size. The
/// deferred turn-end path passes false: the writer thread encodes the session
/// anyway and the last sealed encoding's size is already in
/// `save_notice_state.encoded_bytes`, so the UI task skips a whole-session
/// encode (mini-agent-sskdu.4).
fn prepare_save_recovering_with(
    session: &mut Session,
    mut notice: impl FnMut(&str),
    measure_native: bool,
) -> anyhow::Result<PreparedSave> {
    report_pending_save_notices(session, &mut notice);
    flush_precompact(session, &mut notice);
    // An idle native session whose metadata changed after its last publication
    // (title, name, permissions, schedules, usage charges) or whose failed
    // publication left no live actor is republished as a new revision under
    // its own owner. The strict digest check below would otherwise refuse
    // every later save and turn until a restart (mini-agent-nvnkx.262/.266).
    if super::native_publication::idle_republish_needed_with(session, measure_native) {
        deferred::supersede(&session.id);
        match super::native_publication::republish_idle_sync(session) {
            Ok(cause) => {
                if let Some(cause) = cause {
                    notice(cause.notice());
                }
                report_pending_save_notices(session, &mut notice);
                return Ok(PreparedSave::Published);
            }
            Err(error) => {
                report_save_failure(session, &error, notice);
                return Err(error);
            }
        }
    }
    let native = super::native_publication::is_native_bearing(session);
    let last_native_size = session.save_notice_state.encoded_bytes;
    let prepare = |session: &Session| -> anyhow::Result<(PreparedSave, Option<usize>)> {
        // Native publication uses canonical bytes; ordinary files use their
        // compact storage representation. Never change either digest domain.
        let native_size = if native && measure_native {
            Some(serialize_bounded_session(session)?.len())
        } else if native {
            last_native_size
        } else {
            None
        };
        let prepared = prepare_save(session)?;
        let size = match &prepared {
            PreparedSave::Legacy { json, .. } => Some(json.len()),
            PreparedSave::Native(_) => native_size,
            PreparedSave::Disabled { .. } | PreparedSave::Published => None,
        };
        Ok((prepared, size))
    };
    let (result, undo_dropped) = encode_with_recovery(session, prepare, !native);
    if undo_dropped {
        notice("undo snapshot dropped to stay within the session size limit");
    }
    match result {
        Ok((prepared, size)) => {
            session.save_notice_state.encoded_bytes = size;
            Ok(prepared)
        }
        Err(error) => {
            report_save_failure(session, &error, notice);
            Err(error)
        }
    }
}

pub(crate) fn report_save_failure(
    session: &mut Session,
    error: &anyhow::Error,
    mut notice: impl FnMut(&str),
) {
    if let Some(size) = error.downcast_ref::<SessionSizeError>() {
        if session.save_notice_state.size != SaveSizeState::Oversized {
            notice(&format!(
                "session was not saved: encoded size {} bytes exceeds the {} byte limit; use /compact to reduce history before saving again",
                size.encoded_bytes, size.limit_bytes
            ));
        }
        session.save_notice_state.size = SaveSizeState::Oversized;
    }
}

pub(crate) fn report_save_success(session: &mut Session, mut notice: impl FnMut(&str)) {
    let Some(bytes) = session.save_notice_state.encoded_bytes else {
        return;
    };
    let size = if bytes >= MAX_SESSION_BYTES * 3 / 4 {
        SaveSizeState::NearLimit
    } else {
        SaveSizeState::Normal
    };
    if size == SaveSizeState::NearLimit && session.save_notice_state.size != size {
        notice(&format!(
            "session encoded size is {} bytes of the {} byte limit (75% or more); use /compact to make room",
            bytes, MAX_SESSION_BYTES
        ));
    }
    session.save_notice_state.size = size;
}

/// Turn-end form of the same recovery policy. The captured snapshot is handed
/// to the existing single-flight writer; no unbounded clone or model work is
/// introduced for legacy sessions.
pub(crate) fn save_session_deferred_recovering(
    session: &mut Session,
    mut notice: impl FnMut(&str),
) -> anyhow::Result<()> {
    let Some(runtime) = deferred::runtime() else {
        return save_session_recovering(session, notice);
    };
    let prepared = prepare_save_recovering_with(session, &mut notice, false)?;
    let result = match prepared {
        PreparedSave::Legacy { id, json } => {
            deferred::queue(&runtime, &id, deferred::Snapshot::Legacy(json.into_bytes()))
        }
        PreparedSave::Native(snapshot) => {
            super::native_publication::ensure_snapshot_owner(&snapshot)?;
            deferred::queue(
                &runtime,
                &snapshot.id.clone(),
                deferred::Snapshot::Native(snapshot),
            )
        }
        done @ (PreparedSave::Disabled { .. } | PreparedSave::Published) => done.commit(),
    };
    result?;
    report_save_success(session, notice);
    Ok(())
}

/// A session snapshot captured for a later blocking write. A legacy session is
/// fully encoded (borrowing the live session, no deep clone); a native-bearing
/// session needs the write-time digest/revision/lease checks against a whole
/// `Session`, so it keeps an owned clone (mini-agent-twon3).
pub(crate) enum PreparedSave {
    Native(Box<Session>),
    Legacy {
        id: String,
        json: String,
    },
    Disabled {
        id: String,
    },
    /// An idle republish already wrote the session; nothing is left to commit.
    Published,
}

/// Validate and capture `session` without the optional-state recovery in
/// [`prepare_save_recovering`], and without
/// touching the disk. The result is `Send` and is written by [`PreparedSave::commit`].
pub(crate) fn prepare_save(session: &Session) -> anyhow::Result<PreparedSave> {
    if super::native_publication::is_native_bearing(session) {
        return Ok(PreparedSave::Native(Box::new(session.clone())));
    }
    if disabled("sessions") {
        return Ok(PreparedSave::Disabled {
            id: session.id.to_string(),
        });
    }
    session
        .validate_native_persistence()
        .map_err(anyhow::Error::from)?;
    Ok(PreparedSave::Legacy {
        id: session.id.to_string(),
        json: serialize_session_for_storage(session)?,
    })
}

impl PreparedSave {
    pub(crate) fn commit(self) -> anyhow::Result<()> {
        match self {
            // A synchronous save supersedes any queued turn-end snapshot and
            // must not race an in-flight one: drop the queued bytes and join
            // the writer first.
            Self::Native(session) => {
                deferred::supersede(&session.id);
                super::native_publication::save_snapshot(&session)
            }
            Self::Legacy { id, json } => {
                deferred::supersede(&id);
                write_legacy_snapshot(&id, json.as_bytes())
            }
            Self::Disabled { id } => {
                deferred::supersede(&id);
                Ok(())
            }
            Self::Published => Ok(()),
        }
    }
}

/// Turn-end save: the session is serialized here, on the caller's task, and
/// the bytes are handed to a per-session single-flight blocking writer
/// (latest snapshot wins). The write itself is the same atomic, fsynced,
/// lock-owned publication as [`save_session`]. Without a Tokio runtime, or
/// with persistence disabled, this is exactly [`save_session`].
///
/// A native-bearing session is not serialized here at all: its exact owner is
/// checked, then a clone goes to the same writer, which runs the ordinary
/// native snapshot (digest, revision/phase and lease checks, projection,
/// fsync) off the UI task. The write-time revision check still refuses to
/// overwrite a newer checkpoint, and a snapshot an acknowledged newer
/// checkpoint of the same owner has superseded is dropped (latest wins).
///
/// A failure of an earlier deferred write is returned by the next call (and by
/// [`flush_deferred_sessions`]), so callers still warn about it.
#[cfg(test)]
pub fn save_session_deferred(session: &Session) -> anyhow::Result<()> {
    let Some(runtime) = deferred::runtime() else {
        return save_session(session);
    };
    if super::native_publication::is_native_bearing(session) {
        super::native_publication::ensure_snapshot_owner(session)?;
        return deferred::queue(
            &runtime,
            &session.id,
            deferred::Snapshot::Native(Box::new(session.clone())),
        );
    }
    if disabled("sessions") {
        return save_session(session);
    }
    session
        .validate_native_persistence()
        .map_err(anyhow::Error::from)?;
    let json = serialize_session_for_storage(session)?;
    deferred::queue(
        &runtime,
        &session.id,
        deferred::Snapshot::Legacy(json.into_bytes()),
    )
}

/// Join every deferred session write; returns the first failure. Exit paths
/// call this so saves are complete before the process returns.
pub fn flush_deferred_sessions() -> anyhow::Result<()> {
    deferred::flush(None)
}

/// Join the deferred writer of one session (session switch / lock release).
pub fn flush_deferred_session(session_id: &str) -> anyhow::Result<()> {
    deferred::flush(Some(session_id))
}

/// A pending turn's journal starts on the preceding settled snapshot. Join
/// its deferred writer before appending, while retaining any save error for
/// the normal turn-end or exit reporter.
pub(super) fn wait_for_journal_base(session_id: &str) {
    deferred::wait_for_journal_base(session_id);
}

/// Opt this test thread into deferred turn-end saves until dropped.
#[cfg(test)]
pub(crate) struct DeferSavesForTest(());

#[cfg(test)]
pub(crate) fn defer_saves_for_test() -> DeferSavesForTest {
    deferred::ENABLED_FOR_TEST.with(|enabled| enabled.set(true));
    DeferSavesForTest(())
}

#[cfg(test)]
impl Drop for DeferSavesForTest {
    fn drop(&mut self) {
        deferred::ENABLED_FOR_TEST.with(|enabled| enabled.set(false));
    }
}

/// What this process last published for a session file. A save whose bytes
/// are identical and whose file is still the exact inode this process wrote
/// (same length and mtime) changes nothing on disk, so it skips the claim,
/// the legacy pre-read and both fsyncs (mini-agent-3bri2). Any difference,
/// including a deleted or replaced file, falls through to the full write.
#[derive(Clone, PartialEq, Eq)]
struct PublishedSnapshot {
    digest: [u8; 32],
    file: FileStamp,
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    device: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(unix)]
        inode: metadata.ino(),
        #[cfg(unix)]
        device: metadata.dev(),
    })
}

fn published_snapshots()
-> std::sync::MutexGuard<'static, std::collections::HashMap<PathBuf, PublishedSnapshot>> {
    static PUBLISHED: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, PublishedSnapshot>>,
    > = std::sync::LazyLock::new(Default::default);
    PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn snapshot_digest(json: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(json).into()
}

fn write_legacy_snapshot(session_id: &str, json: &[u8]) -> anyhow::Result<()> {
    write_legacy_snapshot_inner(session_id, json)?;
    // The snapshot now holds everything the turn journal recorded
    // (mini-agent-nvnkx.46); only a published snapshot makes it obsolete.
    super::turn_journal::discard(session_id);
    Ok(())
}

fn write_legacy_snapshot_inner(session_id: &str, json: &[u8]) -> anyhow::Result<()> {
    let dir = session_dir();
    crate::paths::ensure_private_directory(&dir)?;
    let path = session_path(session_id)?;
    let digest = snapshot_digest(json);
    if let Some(published) = published_snapshots().get(&path).cloned()
        && published.digest == digest
        && file_stamp(&path).as_ref() == Some(&published.file)
    {
        return Ok(());
    }
    // The snapshot replaces the whole file, so only the process that owns the
    // session may write it; another owner's turns would otherwise be lost
    // (mini-agent-e42za). Without an established lock, only an atomic
    // create-only publication of a missing target is eligible.
    match crate::session::lock::claim_session(session_id) {
        Ok(crate::session::lock::SessionClaim::Owned) => {
            super::lock::publish_legacy_owned_id(session_id, json)?;
            match file_stamp(&path) {
                Some(file) => {
                    published_snapshots().insert(path, PublishedSnapshot { digest, file });
                }
                None => {
                    published_snapshots().remove(&path);
                }
            }
            Ok(())
        }
        Ok(crate::session::lock::SessionClaim::HeldElsewhere) => {
            Err(crate::session::lock::held_elsewhere_error(session_id))
        }
        Err(error) => {
            // Without exact ownership, classification cannot exclude an
            // existing or concurrently activated native checkpoint. Preserve
            // only the legacy new-target fallback through create-only CAS.
            tracing::warn!(
                "session lock unavailable; refusing replacement and trying create-only persistence: {}",
                error
            );
            let root = crate::paths::WorkspaceBinding::capture(&dir)?;
            root.validate_private_root()?;
            let parent = crate::fs::checked_file_metadata(&root.try_clone_directory_file()?)?;
            // An existing snapshot is never replaced without ownership: it may
            // be (or become) a native checkpoint that only its lock-backed
            // owner may write. Say why, so the user can fix the cause
            // (mini-agent-nvnkx.211) instead of seeing a bare "exists".
            crate::fs::private_atomic_create_checked_sync(&path, json, &parent).map_err(
                |error| match error.kind() {
                    std::io::ErrorKind::AlreadyExists => anyhow::anyhow!(
                        "{}: later turns cannot replace the first snapshot",
                        super::lock::LOCK_UNAVAILABLE_NOTICE
                    ),
                    _ => error.into(),
                },
            )?;
            root.validate_private_root()?;
            Ok(())
        }
    }
}

mod deferred {
    use std::collections::HashMap;
    use std::sync::{Condvar, LazyLock, Mutex};

    /// One queued turn-end snapshot. Latest wins, whichever kind it is.
    pub(super) enum Snapshot {
        Legacy(Vec<u8>),
        Native(Box<crate::session::Session>),
    }

    #[derive(Default)]
    struct Slot {
        queued: Option<Snapshot>,
        writing: bool,
        error: Option<String>,
    }

    #[derive(Default)]
    struct Writers {
        slots: Mutex<HashMap<String, Slot>>,
        idle: Condvar,
    }

    static WRITERS: LazyLock<Writers> = LazyLock::new(Writers::default);

    #[cfg(test)]
    thread_local! {
        /// Deferral is opt-in per test thread so existing tests keep reading
        /// the disk synchronously after a save.
        pub(super) static ENABLED_FOR_TEST: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        pub(super) static RELEASE_WRITER_ON_JOURNAL_WAIT: std::cell::Cell<Option<std::sync::mpsc::Sender<()>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn runtime() -> Option<tokio::runtime::Handle> {
        #[cfg(test)]
        if !ENABLED_FOR_TEST.with(std::cell::Cell::get) {
            return None;
        }
        tokio::runtime::Handle::try_current().ok()
    }

    fn slots() -> std::sync::MutexGuard<'static, HashMap<String, Slot>> {
        WRITERS
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn queue(
        runtime: &tokio::runtime::Handle,
        session_id: &str,
        snapshot: Snapshot,
    ) -> anyhow::Result<()> {
        let (start, previous) = {
            let mut slots = slots();
            let slot = slots.entry(session_id.to_string()).or_default();
            slot.queued = Some(snapshot);
            let start = !slot.writing;
            slot.writing = true;
            (start, slot.error.take())
        };
        if start {
            let id = session_id.to_string();
            runtime.spawn_blocking(move || drain(&id));
        }
        match previous {
            Some(error) => Err(anyhow::anyhow!(error)),
            None => Ok(()),
        }
    }

    /// Clears `writing` if a write panics, so joins never hang.
    struct PanicReset<'a>(&'a str);
    impl Drop for PanicReset<'_> {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                return;
            }
            let mut slots = slots();
            if let Some(slot) = slots.get_mut(self.0) {
                slot.writing = false;
                slot.error = Some("deferred session save panicked".into());
            }
            WRITERS.idle.notify_all();
        }
    }

    fn drain(session_id: &str) {
        let _reset = PanicReset(session_id);
        loop {
            let snapshot = {
                let mut slots = slots();
                let Some(slot) = slots.get_mut(session_id) else {
                    WRITERS.idle.notify_all();
                    return;
                };
                match slot.queued.take() {
                    Some(snapshot) => snapshot,
                    None => {
                        // Cleared under the same lock `queue` checks, so a
                        // snapshot queued now starts a new writer.
                        slot.writing = false;
                        WRITERS.idle.notify_all();
                        return;
                    }
                }
            };
            let result = match snapshot {
                Snapshot::Legacy(bytes) => super::write_legacy_snapshot(session_id, &bytes),
                Snapshot::Native(session) => {
                    super::super::native_publication::save_snapshot_deferred(&session)
                }
            };
            let mut slots = slots();
            if let Some(slot) = slots.get_mut(session_id) {
                slot.error = result.err().map(|error| format!("{error:#}"));
            }
        }
    }

    fn wait_idle(
        mut slots: std::sync::MutexGuard<'static, HashMap<String, Slot>>,
        session_id: Option<&str>,
    ) -> std::sync::MutexGuard<'static, HashMap<String, Slot>> {
        loop {
            let busy = match session_id {
                Some(id) => slots.get(id).is_some_and(|slot| slot.writing),
                None => slots.values().any(|slot| slot.writing),
            };
            if !busy {
                return slots;
            }
            slots = WRITERS
                .idle
                .wait(slots)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(super) fn supersede(session_id: &str) {
        let mut slots = slots();
        let Some(slot) = slots.get_mut(session_id) else {
            return;
        };
        slot.queued = None;
        let mut slots = wait_idle(slots, Some(session_id));
        slots.remove(session_id);
    }

    pub(super) fn wait_for_journal_base(session_id: &str) {
        #[cfg(test)]
        RELEASE_WRITER_ON_JOURNAL_WAIT.with(|release| drop(release.take()));
        drop(wait_idle(slots(), Some(session_id)));
    }

    pub(super) fn flush(session_id: Option<&str>) -> anyhow::Result<()> {
        let mut slots = wait_idle(slots(), session_id);
        let mut first = None;
        slots.retain(|id, slot| {
            if session_id.is_some_and(|wanted| wanted != id) {
                return true;
            }
            if first.is_none() {
                first = slot.error.take();
            }
            false
        });
        match first {
            Some(error) => Err(anyhow::anyhow!(error)),
            None => Ok(()),
        }
    }
}

pub fn save_tool_output(
    session_id: &str,
    tool_name: &str,
    output: &str,
) -> anyhow::Result<PathBuf> {
    if disabled("tool outputs") {
        anyhow::bail!("tool-output persistence is disabled by a legacy-path conflict");
    }
    let dir = tool_output_dir(session_id);
    crate::paths::ensure_private_directory(&dir)?;
    let nonce = Uuid::new_v4().to_string();
    let filename = crate::paths::digest_filename(
        "session-tool-output",
        &[
            session_id.as_bytes(),
            tool_name.as_bytes(),
            nonce.as_bytes(),
        ],
        "txt",
    )?;
    let path = dir.join(filename);
    crate::fs::private_atomic_create_sync(&path, output.as_bytes())?;
    Ok(path)
}

/// Largest spill file a fork copies; a larger one is left to the source and
/// its reference is dropped from the fork.
const MAX_FORKED_SPILL_BYTES: u64 = 64 * 1024 * 1024;

/// Gives a fork its own copy of every spill file its tool results reference.
/// The read capability is bound to one session's directory and deleting the
/// source removes that directory, so references into the source would be
/// unreadable in the fork and dangle later. Copied rows are rewritten to the
/// fork's path; a spill that no longer exists (or is too large to copy) loses
/// its `artifact_path`, so the model is told to re-run the tool instead.
pub(crate) fn fork_tool_outputs(source_id: &str, fork: &mut crate::session::Session) {
    if disabled("tool outputs") || crate::paths::process_paths_ref().is_err() {
        return;
    }
    let source_dir = tool_output_dir(source_id);
    let fork_dir = tool_output_dir(&fork.id);
    let mut copied: std::collections::HashMap<String, Option<String>> = Default::default();
    for message in &mut fork.messages {
        let Some(crate::session::PersistedToolMessage::Result {
            artifact_path,
            output,
            ..
        }) = &mut message.tool
        else {
            continue;
        };
        let Some(old) = artifact_path.as_deref().map(str::to_owned) else {
            continue;
        };
        let old_path = PathBuf::from(&old);
        if old_path.parent() != Some(source_dir.as_path()) {
            continue;
        }
        let new = copied
            .entry(old.clone())
            .or_insert_with(|| copy_spill(&old_path, &fork_dir))
            .clone();
        match new {
            Some(new) => {
                *artifact_path = Some(new.as_str().into());
                if message.content.contains(&old) {
                    message.content = message.content.replace(&old, &new).into();
                }
                if output.contains(&old) {
                    *output = output.replace(&old, &new).into();
                }
            }
            None => *artifact_path = None,
        }
    }
}

fn copy_spill(old: &Path, fork_dir: &Path) -> Option<String> {
    let name = old.file_name()?;
    let file = crate::fs::open_private_file(old).ok()?;
    if file.metadata().ok()?.len() > MAX_FORKED_SPILL_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FORKED_SPILL_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_FORKED_SPILL_BYTES {
        return None;
    }
    crate::paths::ensure_private_directory(fork_dir).ok()?;
    let new = fork_dir.join(name);
    match crate::fs::private_atomic_create_sync(&new, &bytes) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    new.to_str().map(str::to_owned)
}

/// Remove a tool-output artifact created by an uncommitted UI turn. The path
/// is accepted only when it is an immediate child of this session's private,
/// opaque output directory; callers cannot use rollback bookkeeping as an
/// arbitrary-file deletion primitive.
pub(crate) fn delete_uncommitted_tool_output(session_id: &str, path: &Path) -> anyhow::Result<()> {
    let expected_dir = tool_output_dir(session_id);
    if path.parent() != Some(expected_dir.as_path()) {
        anyhow::bail!("refusing tool-output rollback outside the session directory");
    }
    crate::paths::ensure_private_directory(&expected_dir)?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                anyhow::bail!("refusing non-regular tool-output rollback target");
            }
            drop(crate::fs::open_private_file(path)?);
            std::fs::remove_file(path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn delete_session(id: &str) -> anyhow::Result<()> {
    if disabled("sessions") {
        return Ok(());
    }
    crate::paths::validate_portable_component(id)?;
    // A session another live process owns keeps its file, sidecar and spilled
    // tool outputs: deleting them would pull the files out from under it and
    // its next save would silently recreate the snapshot.
    let already_owned = super::lock::held_by_this_process(id);
    match super::lock::claim_session(id)? {
        super::lock::SessionClaim::Owned => {}
        super::lock::SessionClaim::HeldElsewhere => {
            anyhow::bail!(
                "session {id} is open in another mini-agent process; close it there before deleting"
            );
        }
    }
    let result = delete_session_files(id);
    // The snapshot is gone, so this process has nothing left to own; releasing
    // also unlinks the now-pointless lock file (mini-agent-nvnkx.54). A failed
    // delete keeps an ownership this process already had.
    if result.is_ok() || !already_owned {
        super::lock::release_session(id);
    }
    result
}

/// Newest pre-compaction sidecars kept per session.
const MAX_PRECOMPACT_SIDECARS: usize = 5;

/// `<id>.precompact-<n>.jsonl`: the transcript compaction number `n` replaced,
/// one persisted message per line, in the private session directory.
pub(crate) fn precompact_path(session_id: &str, number: usize) -> anyhow::Result<PathBuf> {
    crate::paths::validate_portable_component(session_id)?;
    Ok(session_dir().join(format!("{session_id}.precompact-{number}.jsonl")))
}

/// `<id>.turn.jsonl`: the append-only journal of the turn in progress (see
/// `session::turn_journal`), in the private session directory.
pub(crate) fn turn_journal_path(session_id: &str) -> anyhow::Result<PathBuf> {
    crate::paths::validate_portable_component(session_id)?;
    Ok(session_dir().join(format!("{session_id}.turn.jsonl")))
}

/// The messages compaction number `number` replaced, read back from its
/// sidecar (mini-agent-sskdu.244). Bounded by the session size limit; a line
/// that does not parse refuses the whole file rather than restoring a part.
pub(crate) fn read_precompact(
    session_id: &str,
    number: usize,
) -> anyhow::Result<Vec<crate::session::SessionMessage>> {
    let path = precompact_path(session_id, number)?;
    let file = crate::fs::open_private_file(&path)
        .map_err(|error| anyhow::anyhow!("no saved transcript at {}: {error}", path.display()))?;
    let mut body = String::new();
    file.take(MAX_SESSION_BYTES as u64 + 1)
        .read_to_string(&mut body)?;
    anyhow::ensure!(
        body.len() <= MAX_SESSION_BYTES,
        "saved transcript exceeds the session size limit"
    );
    body.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|error| anyhow::anyhow!("saved transcript is corrupt: {error}"))
        })
        .collect()
}

/// Write the transcript the latest compaction replaced to its sidecar so a bad
/// summary can be repaired from the original. Best effort: a failure becomes a
/// notice and never blocks the save. Retention follows the session: deleting
/// or pruning it removes its sidecars, and only the newest
/// [`MAX_PRECOMPACT_SIDECARS`] are kept.
fn flush_precompact(session: &mut Session, _notice: &mut impl FnMut(&str)) {
    let Some((number, messages)) = session.pending_precompact.take() else {
        return;
    };
    if disabled("sessions") || messages.is_empty() {
        return;
    }
    let result = (|| -> anyhow::Result<PathBuf> {
        let path = precompact_path(&session.id, number)?;
        let mut body = String::new();
        for message in &messages {
            body.push_str(&serde_json::to_string(message)?);
            body.push('\n');
        }
        anyhow::ensure!(
            body.len() <= MAX_SESSION_BYTES,
            "replaced transcript exceeds the session size limit"
        );
        atomic_write(&path, &body)?;
        if number > MAX_PRECOMPACT_SIDECARS
            && let Ok(old) = precompact_path(&session.id, number - MAX_PRECOMPACT_SIDECARS)
        {
            let _ = std::fs::remove_file(old);
        }
        Ok(path)
    })();
    match result {
        Ok(path) => tracing::info!("pre-compaction transcript kept at {}", path.display()),
        Err(error) => tracing::warn!("could not keep the pre-compaction transcript: {error:#}"),
    }
}

fn delete_session_files(id: &str) -> anyhow::Result<()> {
    let Some(dir) = existing_session_dir()? else {
        tracing::debug!("session delete skipped (not found): id={}", id);
        return Ok(());
    };
    let path = dir.join(format!("{}.json", id));
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            drop(crate::fs::open_private_file(&path)?);
            std::fs::remove_file(&path)?;
            tracing::debug!("session deleted: id={}", id);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!("session delete skipped (not found): id={}", id);
        }
        Err(error) => return Err(error.into()),
    }
    // The catalogue's metadata sidecar goes with its session.
    let _ = std::fs::remove_file(dir.join(format!("{id}.index")));
    let _ = std::fs::remove_file(dir.join(format!("{id}.turn.jsonl")));
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let prefix = format!("{id}.precompact-");
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    remove_tool_output_dir(id);
    Ok(())
}

/// Remove a real (non-symlink) directory tree under the tool-output root.
/// `remove_dir_all` does not follow symlinks inside the tree, and a symlink
/// or non-directory at the top is refused rather than followed.
fn remove_private_tree(dir: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            std::fs::remove_dir_all(dir)?;
            Ok(true)
        }
        Ok(_) => Err(std::io::Error::other(
            "refusing non-directory tool-output entry",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Delete the session's private tool-output directory (spilled results, full
/// command logs, file-checkpoint preimages). Best effort: a failure is logged
/// and never blocks deleting the session itself.
fn remove_tool_output_dir(id: &str) {
    if disabled("tool outputs") || crate::paths::process_paths_ref().is_err() {
        return;
    }
    if let Err(error) = remove_private_tree(&tool_output_dir(id)) {
        tracing::warn!("could not remove tool outputs of session {id}: {error}");
    }
}

/// How long a tool-output directory with no matching saved session must have
/// been untouched before [`sweep_orphan_tool_outputs`] removes it. Unsaved
/// live sessions (no snapshot yet) own such directories too.
pub(crate) const ORPHAN_TOOL_OUTPUT_GRACE: std::time::Duration =
    std::time::Duration::from_secs(14 * 86_400);

/// Remove tool-output directories that belong to no saved session and have
/// not been modified within `grace`: leftovers of sessions deleted before
/// deletion cleaned up after itself, or of sessions that never saved.
/// Directory names are opaque digests of the session id, so ownership is
/// decided by recomputing the name of every saved session. Returns the number
/// of directories removed; an unreadable session directory removes nothing.
pub(crate) fn sweep_orphan_tool_outputs(
    now: std::time::SystemTime,
    grace: std::time::Duration,
) -> anyhow::Result<usize> {
    if disabled("sessions") || disabled("tool outputs") {
        return Ok(0);
    }
    let root = app_paths().tool_outputs_dir();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let Some(cutoff) = now.checked_sub(grace) else {
        return Ok(0);
    };
    let mut known = std::collections::HashSet::new();
    if let Some(sessions) = existing_session_dir()? {
        for entry in std::fs::read_dir(&sessions)?.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
                && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            {
                known.insert(tool_output_dir(id));
            }
        }
    }
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if known.contains(&path) {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            continue;
        }
        // Newest of the directory and its checkpoint subdirectory: writes add
        // entries to one of them.
        let newest = [path.clone(), path.join("checkpoints")]
            .iter()
            .filter_map(|dir| std::fs::symlink_metadata(dir).ok()?.modified().ok())
            .max();
        if newest.is_none_or(|modified| modified >= cutoff) {
            continue;
        }
        match remove_private_tree(&path) {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                "orphan tool-output sweep skipped {}: {error}",
                path.display()
            ),
        }
    }
    if removed > 0 {
        tracing::info!("removed {removed} orphaned session tool-output directories");
    }
    Ok(removed)
}

/// Delete saved session snapshots whose mtime is older than `days` days
/// (`session_retention_days`). `0` disables retention. Only UUID-named regular
/// `.json` snapshots are considered; a session owned by this process or locked
/// by another live process is never removed. Returns the number deleted.
pub(crate) fn prune_sessions_older_than(
    days: u32,
    now: std::time::SystemTime,
) -> anyhow::Result<usize> {
    if days == 0 || disabled("sessions") {
        return Ok(0);
    }
    let Some(dir) = existing_session_dir()? else {
        return Ok(0);
    };
    let Some(cutoff) = now.checked_sub(std::time::Duration::from_secs(u64::from(days) * 86_400))
    else {
        return Ok(0);
    };
    let mut deleted = 0;
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if uuid::Uuid::try_parse(id).is_err() {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || metadata.modified().map_or(true, |mtime| mtime >= cutoff) {
            continue;
        }
        if super::lock::held_by_this_process(id) {
            continue;
        }
        match super::lock::claim_session(id) {
            Ok(super::lock::SessionClaim::Owned) => {}
            _ => continue,
        }
        let result = delete_session(id);
        super::lock::release_session(id);
        match result {
            Ok(()) => {
                deleted += 1;
                if let Ok(lock) = super::lock::lock_path(id) {
                    let _ = std::fs::remove_file(lock);
                }
            }
            Err(error) => tracing::warn!("session retention could not delete {id}: {error:#}"),
        }
    }
    if deleted > 0 {
        tracing::info!("session retention removed {deleted} saved sessions older than {days} days");
    }
    Ok(deleted)
}

/// At most this many per-entry diagnostics are emitted for one discovery call;
/// the rest are summarized so a corrupted directory cannot flood the log.
const MAX_DISCOVERY_DIAGNOSTICS: usize = 5;

/// Per-entry failures encountered while enumerating saved sessions.
#[derive(Default)]
struct SkippedEntries {
    reported: usize,
    total: usize,
    first: Vec<SkippedSession>,
}

/// One session file that discovery could not use: its id (file stem) and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedSession {
    pub id: String,
    pub reason: String,
}

/// The unusable files a discovery call passed over, newest first.
#[derive(Debug, Default, Clone)]
pub struct DiscoverySkips {
    pub total: usize,
    pub first: Vec<SkippedSession>,
}

impl SkippedEntries {
    fn note(&mut self, path: &Path, error: &dyn std::fmt::Display) {
        self.total += 1;
        if self.reported < MAX_DISCOVERY_DIAGNOSTICS {
            self.reported += 1;
            tracing::warn!("session discovery skipped {}: {}", path.display(), error);
            self.first.push(SkippedSession {
                id: path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("?")
                    .to_owned(),
                reason: error.to_string(),
            });
        }
    }

    fn report(&self) -> DiscoverySkips {
        DiscoverySkips {
            total: self.total,
            first: self.first.clone(),
        }
    }

    fn finish(&self, operation: &str) {
        if self.total > self.reported {
            tracing::warn!(
                "session discovery ({}) skipped {} entries in total",
                operation,
                self.total
            );
        }
    }
}

/// Decode one candidate session file during multi-session discovery.
///
/// Discovery must stay available when an unrelated entry is unsafe, unreadable,
/// invalid or disappears mid-iteration, so those entries are skipped with a
/// bounded diagnostic instead of aborting the whole search. Exact-identifier
/// loading (`load_session_exact`) stays fail-closed.
fn read_discovered_session(path: &Path, skipped: &mut SkippedEntries) -> Option<Session> {
    let json = match read_private_string(path) {
        Ok(json) => json,
        Err(error) => {
            skipped.note(path, &error);
            return None;
        }
    };
    match decode_session_json(&json) {
        Ok(mut session) => {
            if path.file_stem().and_then(|stem| stem.to_str()) == Some(session.id.as_str()) {
                super::turn_journal::recover(&mut session);
                session.file_checkpoints.trust_owned_load();
            }
            Some(session)
        }
        Err(error) => {
            skipped.note(path, &error);
            None
        }
    }
}

/// Bytes of a session file inspected for its `name`. `id` and `name` are the
/// first serialized fields, so a few KiB covers every realistic file.
const NAME_PEEK_BYTES: usize = 4 * 1024;

/// Read a top-level string field (`name`, `working_dir`) from the head of a
/// session file without reading or parsing the rest. `None` means
/// "undetermined" (unsafe or unreadable file, key absent or not a string before
/// the cut), and the caller then decodes the full file.
fn peek_session_string(path: &Path, key: &str) -> Option<String> {
    let file = crate::fs::open_private_file(path).ok()?;
    peek_session_string_from(file, key)
}

/// [`peek_session_string`] over an already-opened, validated reader (the
/// catalogue keeps its own descriptor-bound open path).
pub(super) fn peek_session_string_from(reader: impl std::io::Read, key: &str) -> Option<String> {
    use serde::de::{Deserializer as _, Error as _, IgnoredAny, MapAccess, Visitor};
    struct Head<'a>(&'a str, &'a mut Option<String>);
    impl<'de> Visitor<'de> for Head<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a session object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key == self.0 {
                    *self.1 = Some(map.next_value::<String>()?);
                    return Err(A::Error::custom("key found"));
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }
    let (head, _) = crate::paths::read_utf8_prefix(reader, NAME_PEEK_BYTES).ok()??;
    let mut value = None;
    let _ = serde_json::Deserializer::from_str(&head).deserialize_map(Head(key, &mut value));
    value
}

fn peek_session_name(path: &Path) -> Option<String> {
    peek_session_string(path, "name")
}

pub fn find_sessions_by_prefix(prefix: &str) -> anyhow::Result<Vec<Session>> {
    find_sessions_by_prefix_reporting(prefix).map(|(sessions, _)| sessions)
}

/// [`find_sessions_by_prefix`] plus the files it could not read, so a caller
/// can say why a session that exists on disk was not found.
pub fn find_sessions_by_prefix_reporting(
    prefix: &str,
) -> anyhow::Result<(Vec<Session>, DiscoverySkips)> {
    if disabled("sessions") {
        return Ok((Vec::new(), DiscoverySkips::default()));
    }
    let Some(dir) = existing_session_dir()? else {
        return Ok((Vec::new(), DiscoverySkips::default()));
    };
    let lower = prefix.to_lowercase();
    let mut sessions: Vec<Session> = Vec::new();
    let mut skipped = SkippedEntries::default();
    for entry in std::fs::read_dir(&dir)? {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                skipped.note(&dir, &error);
                continue;
            }
        };
        if path.extension().is_some_and(|e| e == "json")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            // The stem alone decides a prefix match. Otherwise the name near
            // the head of the file decides, so a non-matching session is never
            // read in full or decoded (mini-agent-hf54t). A name that cannot
            // be peeked falls back to the full decode below.
            if !stem.starts_with(prefix)
                && peek_session_name(&path)
                    .is_some_and(|name| !name.to_lowercase().contains(&lower))
            {
                continue;
            }
            if let Some(session) = read_discovered_session(&path, &mut skipped)
                && (stem.starts_with(prefix) || session.name.to_lowercase().contains(&lower))
            {
                sessions.push(session);
            }
        }
    }
    skipped.finish("prefix search");
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    sessions.dedup_by(|a, b| a.id == b.id);
    tracing::debug!(
        "find_sessions_by_prefix('{}'): {} results",
        prefix,
        sessions.len(),
    );
    Ok((sessions, skipped.report()))
}

/// Load one private session by its complete portable identifier. This exact
/// lookup is also used to reconcile the visible state when an atomic save
/// reports an error after publication may already have occurred.
pub fn load_session_exact(id: &str) -> anyhow::Result<Option<Session>> {
    if disabled("sessions") {
        return Ok(None);
    }
    crate::paths::validate_portable_component(id)?;
    let Some(dir) = existing_session_dir()? else {
        return Ok(None);
    };
    let path = dir.join(format!("{id}.json"));
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            let json = read_private_string(&path)?;
            let session = decode_session_json(&json)
                .map_err(|error| anyhow::anyhow!("invalid persisted session {id}: {error}"))?;
            session
                .validate_native_persistence()
                .map_err(|reason| anyhow::anyhow!(reason))?;
            anyhow::ensure!(
                session.id == id,
                "persisted session ID mismatch: requested {id}, found {}",
                session.id
            );
            let mut session = session;
            super::turn_journal::recover(&mut session);
            session.file_checkpoints.trust_owned_load();
            Ok(Some(session))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
pub fn find_session_by_name(name: &str) -> anyhow::Result<Option<Session>> {
    if disabled("sessions") {
        return Ok(None);
    }
    let Some(dir) = existing_session_dir()? else {
        return Ok(None);
    };
    let lower = name.to_lowercase();
    let mut skipped = SkippedEntries::default();
    for entry in std::fs::read_dir(&dir)? {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                skipped.note(&dir, &error);
                continue;
            }
        };
        if path.extension().is_some_and(|e| e == "json")
            && let Some(session) = read_discovered_session(&path, &mut skipped)
            && session.name.to_lowercase() == lower
        {
            skipped.finish("name search");
            return Ok(Some(session));
        }
    }
    skipped.finish("name search");
    Ok(None)
}

/// How a `--session <query>` argument resolved against the saved sessions.
pub enum SessionSelection {
    One(Box<Session>),
    NoMatch,
    Ambiguous(Vec<Session>),
}

/// Pick the session a `--session <query>` means from the prefix-search
/// candidates (id prefix or name substring, newest first).
///
/// An exact id wins, then an exact (case-insensitive) name, then a single
/// prefix/substring match. Without the exact-name step a session named `work`
/// could never be selected while another was named `homework`
/// (mini-agent-6wvoz).
pub fn select_session(query: &str, candidates: Vec<Session>) -> SessionSelection {
    if let Some(index) = candidates.iter().position(|s| s.id == query) {
        return SessionSelection::One(Box::new(candidates.into_iter().nth(index).unwrap()));
    }
    let lower = query.to_lowercase();
    let exact_names = candidates
        .iter()
        .filter(|s| !s.name.is_empty() && s.name.to_lowercase() == lower)
        .count();
    if exact_names > 0 {
        let mut named: Vec<Session> = candidates
            .into_iter()
            .filter(|s| !s.name.is_empty() && s.name.to_lowercase() == lower)
            .collect();
        return if named.len() == 1 {
            SessionSelection::One(Box::new(named.remove(0)))
        } else {
            SessionSelection::Ambiguous(named)
        };
    }
    match candidates.len() {
        0 => SessionSelection::NoMatch,
        1 => SessionSelection::One(Box::new(candidates.into_iter().next().unwrap())),
        _ => SessionSelection::Ambiguous(candidates),
    }
}

/// Saved session files, newest modification first.
fn session_paths_newest_first(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|e| e == "json"))
        .map(|e| {
            let path = e.path();
            let mtime = std::fs::symlink_metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
            (mtime, path)
        })
        .collect();
    entries.sort_by_key(|b| std::cmp::Reverse(b.0));
    Ok(entries.into_iter().map(|(_, path)| path).collect())
}

#[cfg(test)]
pub fn find_recent_sessions(limit: usize) -> anyhow::Result<Vec<Session>> {
    if disabled("sessions") {
        return Ok(Vec::new());
    }
    let Some(dir) = existing_session_dir()? else {
        return Ok(Vec::new());
    };
    // Sort by filesystem mtime to avoid loading all sessions
    let entries = session_paths_newest_first(&dir)?;

    let mut sessions: Vec<Session> = Vec::new();
    let mut skipped = SkippedEntries::default();
    // The limit applies to sessions that actually decoded: a run of broken
    // recent files must not hide older valid sessions.
    for path in entries.iter() {
        if sessions.len() == limit {
            break;
        }
        if let Some(session) = read_discovered_session(path, &mut skipped) {
            sessions.push(session);
        }
    }
    skipped.finish("recent sessions");
    tracing::debug!(
        "find_recent_sessions(limit={}): {} results",
        limit,
        sessions.len(),
    );
    Ok(sessions)
}

/// Return recent sessions whose persisted workspace is exactly the captured
/// workspace. `--continue` uses this instead of silently importing history and
/// approvals from whichever project happened to run most recently.
///
/// Files are visited newest first, and only a file whose `working_dir`
/// matches is fully decoded, so `--continue` stops at the first match instead
/// of deserializing every saved session (mini-agent-5s9me).
#[cfg(test)]
pub fn find_recent_sessions_for_workspace(
    limit: usize,
    workspace: &Path,
) -> anyhow::Result<Vec<Session>> {
    find_recent_sessions_for_workspace_reporting(limit, workspace).map(|(found, _)| found)
}

/// [`find_recent_sessions_for_workspace`] plus the files passed over. Because
/// files are visited newest first, every reported skip is newer than the
/// sessions returned.
pub fn find_recent_sessions_for_workspace_reporting(
    limit: usize,
    workspace: &Path,
) -> anyhow::Result<(Vec<Session>, DiscoverySkips)> {
    #[derive(serde::Deserialize)]
    struct WorkspacePeek {
        #[serde(default)]
        working_dir: String,
    }

    let workspace = std::fs::canonicalize(workspace)?;
    let mut matches = Vec::new();
    if limit == 0 || disabled("sessions") {
        return Ok((matches, DiscoverySkips::default()));
    }
    let Some(dir) = existing_session_dir()? else {
        return Ok((matches, DiscoverySkips::default()));
    };
    let mut skipped = SkippedEntries::default();
    let mut canonical_matches = std::collections::HashMap::<String, bool>::new();
    for path in session_paths_newest_first(&dir)? {
        // `working_dir` serializes right after `name`, so the head normally
        // answers without reading the file. A legacy file (field written late)
        // or an unparseable head falls back to the full read (mini-agent-vb5vw.58).
        let (working_dir, mut json) = match peek_session_string(&path, "working_dir") {
            Some(working_dir) => (working_dir, None),
            None => {
                let json = match read_private_string(&path) {
                    Ok(json) => json,
                    Err(error) => {
                        skipped.note(&path, &error);
                        continue;
                    }
                };
                let peek = match serde_json::from_str::<WorkspacePeek>(&json) {
                    Ok(peek) => peek,
                    Err(error) => {
                        skipped.note(&path, &error);
                        continue;
                    }
                };
                (peek.working_dir, Some(json))
            }
        };
        // Many sessions share a few workspaces: resolve each distinct stored
        // label once per scan.
        let same_workspace =
            *canonical_matches
                .entry(working_dir)
                .or_insert_with_key(|working_dir| {
                    std::fs::canonicalize(Path::new(working_dir.as_str()))
                        .ok()
                        .as_deref()
                        == Some(workspace.as_path())
                });
        if !same_workspace {
            continue;
        }
        let json = match json.take() {
            Some(json) => json,
            None => match read_private_string(&path) {
                Ok(json) => json,
                Err(error) => {
                    skipped.note(&path, &error);
                    continue;
                }
            },
        };
        match decode_session_json(&json) {
            Ok(session) => {
                // `--continue` resumes the last conversation: a session that
                // never received a prompt (a launch closed at once) is not one
                // (mini-agent-nvnkx.210).
                if !session
                    .messages
                    .iter()
                    .any(|message| message.role == super::MessageRole::User)
                {
                    continue;
                }
                if path.file_stem().and_then(|stem| stem.to_str()) == Some(session.id.as_str()) {
                    session.file_checkpoints.trust_owned_load();
                }
                matches.push(session);
            }
            Err(error) => {
                skipped.note(&path, &error);
                continue;
            }
        }
        if matches.len() == limit {
            break;
        }
    }
    skipped.finish("workspace sessions");
    Ok((matches, skipped.report()))
}

pub fn agents_path() -> PathBuf {
    app_paths().global_agents_file()
}

#[cfg(feature = "archmd")]
pub fn architecture_path() -> PathBuf {
    app_paths().global_architecture_file()
}

pub fn suffix_path() -> PathBuf {
    app_paths().suffix_file()
}

pub fn load_suffix() -> Option<String> {
    read_suffix_bounded(&suffix_path())
}

/// Upper bound on SUFFIX.md bytes read into the system prompt, matching the
/// `/add` file cap so an oversized file cannot stall every preamble build.
const MAX_SUFFIX_BYTES: u64 = 512 * 1024;

fn read_suffix_bounded(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_SUFFIX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn theme_file_path() -> PathBuf {
    app_paths().theme_selection_file()
}

pub fn save_theme_name(name: Option<&str>) -> anyhow::Result<()> {
    let path = theme_file_path();
    if let Some(parent) = path.parent() {
        crate::paths::ensure_private_directory(parent)?;
    }
    let value = match name {
        Some(n) => serde_json::json!({ "theme": n }),
        None => serde_json::json!({ "theme": null }),
    };
    atomic_write(&path, &serde_json::to_string_pretty(&value)?)?;
    Ok(())
}

pub fn load_theme_name() -> Option<String> {
    let path = theme_file_path();
    let content = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    value.get("theme")?.as_str().map(|s| s.to_string())
}

#[cfg(test)]
mod suffix_bound_tests {
    use super::*;

    #[test]
    fn suffix_reads_are_bounded_and_blank_files_are_none() {
        let dir = std::env::temp_dir().join(format!("ma-suffix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("SUFFIX.md");
        std::fs::write(&big, "x".repeat(MAX_SUFFIX_BYTES as usize + 4096)).unwrap();
        assert_eq!(
            read_suffix_bounded(&big).unwrap().len(),
            MAX_SUFFIX_BYTES as usize
        );
        let blank = dir.join("BLANK.md");
        std::fs::write(&blank, " \n").unwrap();
        assert!(read_suffix_bounded(&blank).is_none());
        assert!(read_suffix_bounded(&dir.join("missing.md")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod readonly_import_tests {
    use super::*;
    use crate::paths::WorkspaceBinding;

    fn snapshot(
        root: &crate::tests::OwnedTestDirectory,
    ) -> (
        std::sync::Arc<WorkspaceBinding>,
        WorkspaceBinding,
        Session,
        PathBuf,
    ) {
        let state = root.path().join("state");
        crate::paths::ensure_private_directory(&state).unwrap();
        let workspace = std::sync::Arc::new(WorkspaceBinding::capture(root.path()).unwrap());
        let sessions = WorkspaceBinding::capture(&state).unwrap();
        let mut session = Session::new("untrusted-label", "data-model", 32_000, "");
        session.working_dir = workspace.root().to_string_lossy().into();
        session.add_message(crate::session::MessageRole::User, "literal saved history");
        session
            .permission_allowlist
            .push(crate::session::PermissionAllowEntry {
                tool: "write".into(),
                pattern: "**".into(),
            });
        let path = state.join(format!("{}.json", session.id));
        crate::fs::private_atomic_write_sync(
            &path,
            serde_json::to_string(&session).unwrap().as_bytes(),
        )
        .unwrap();
        (workspace, sessions, session, path)
    }

    #[test]
    fn readonly_session_import_is_exact_bounded_and_never_recreates_grants_or_missing_artifacts() {
        let root = crate::tests::OwnedTestDirectory::new("readonly-session-import");
        let (workspace, sessions, mut original, path) = snapshot(&root);
        let before = crate::fs::checked_path_metadata(&path).unwrap();
        let loaded = load_session_exact_read_only(&sessions, &original.id, &workspace)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.id, original.id);
        assert_eq!(loaded.messages[0].content, "literal saved history");
        assert!(loaded.permission_allowlist.is_empty());
        assert!(loaded.rewind_undo.is_none());
        crate::fs::ensure_same_file(
            &path,
            &before,
            &crate::fs::checked_path_metadata(&path).unwrap(),
        )
        .unwrap();
        // The readonly identity proof is complete. Retire its held descriptor
        // before this fixture deliberately replaces the snapshot for negatives.
        drop(before);
        let absent = uuid::Uuid::new_v4().to_string();
        assert!(
            load_session_exact_read_only(&sessions, &absent, &workspace)
                .unwrap()
                .is_none()
        );
        assert!(!sessions.root().join(format!("{absent}.json")).exists());
        assert!(load_session_exact_read_only(&sessions, "../credentials", &workspace).is_err());
        original.id = uuid::Uuid::new_v4().to_string().into();
        crate::fs::private_atomic_write_sync(
            &path,
            serde_json::to_string(&original).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(
            load_session_exact_read_only(&sessions, &loaded.id, &workspace)
                .unwrap_err()
                .to_string()
                .contains("identity mismatch")
        );
        original.id = loaded.id.clone();
        original.working_dir = sessions.root().to_string_lossy().into();
        crate::fs::private_atomic_write_sync(
            &path,
            serde_json::to_string(&original).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(
            load_session_exact_read_only(&sessions, &loaded.id, &workspace)
                .unwrap_err()
                .to_string()
                .contains("another workspace")
        );
        crate::fs::private_atomic_write_sync(&path, &vec![b' '; MAX_SESSION_BYTES + 1]).unwrap();
        assert!(
            load_session_exact_read_only(&sessions, &loaded.id, &workspace)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
    }

    #[cfg(unix)]
    #[test]
    fn readonly_session_import_refuses_unsafe_file_and_root_without_permission_repair() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let root = crate::tests::OwnedTestDirectory::new("readonly-session-policy");
        let (workspace, sessions, original, path) = snapshot(&root);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_session_exact_read_only(&sessions, &original.id, &workspace).is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let alias = sessions.root().join("hardlink.json");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(load_session_exact_read_only(&sessions, &original.id, &workspace).is_err());
        std::fs::remove_file(alias).unwrap();
        std::fs::set_permissions(sessions.root(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(load_session_exact_read_only(&sessions, &original.id, &workspace).is_err());
        assert_eq!(
            std::fs::metadata(sessions.root()).unwrap().mode() & 0o777,
            0o755
        );
        std::fs::set_permissions(sessions.root(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(root.path().join("outside.json"), &path).unwrap();
        assert!(load_session_exact_read_only(&sessions, &original.id, &workspace).is_err());
    }

    /// mini-agent-sskdu.244: the sidecar really lands on disk, and the newest
    /// compaction can be reversed from it.
    #[test]
    fn precompact_sidecar_is_written_to_disk_and_undo_restores_the_transcript() {
        let root = crate::tests::OwnedTestDirectory::new("session-precompact-undo");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let mut session = Session::new("openai", "gpt-4", 128_000, "");
        for (role, text) in [
            (crate::session::MessageRole::User, "first"),
            (crate::session::MessageRole::Assistant, "second"),
            (crate::session::MessageRole::User, "kept"),
        ] {
            session.add_message(role, text);
        }
        session.compress("summary".into(), 2, 0);
        assert_eq!(session.messages.len(), 2);
        save_session_recovering(&mut session, |_| {}).unwrap();
        let path = precompact_path(&session.id, 1).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body.lines().count(), 2, "{body}");
        assert!(body.contains("first") && body.contains("second") && !body.contains("kept"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
        }

        let replaced = read_precompact(&session.id, 1).unwrap();
        // A sidecar that does not match the record is refused untouched.
        let mut mismatched = session.clone();
        assert!(
            mismatched
                .undo_last_compaction(replaced[..1].to_vec())
                .is_err()
        );
        assert_eq!(mismatched.messages.len(), 2);
        assert_eq!(session.undo_last_compaction(replaced).unwrap(), 2);
        let texts: Vec<&str> = session
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(texts, ["first", "second", "kept"]);
        assert!(session.compactions.is_empty());
        assert!(session.undo_last_compaction(Vec::new()).is_err());
    }

    #[test]
    fn session_storage_global_limit_refuses_before_creating_and_keeps_errors_static() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-bound");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let mut invalid_projection = Session::new("provider", "model", 32_000, "");
        invalid_projection.add_user_message(
            crate::session::user::PersistedUserMessage::new(vec![
                crate::session::user::UserBlock::Text {
                    text: "canonical typed user text".into(),
                },
            ])
            .unwrap(),
        );
        invalid_projection.messages[0].content = "divergent public display projection".into();
        assert!(save_session(&invalid_projection).is_err());
        assert!(!root.path().join("state").exists());

        let mut session = Session::new("provider", "model", 32_000, "");
        session.add_message(
            crate::session::MessageRole::User,
            &"x".repeat(MAX_SESSION_BYTES),
        );
        assert!(
            serialize_bounded_session(&session)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        assert!(
            save_session(&session)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        assert!(!root.path().join("state").exists());
        let path = session_path(&session.id).unwrap();
        let previous =
            serde_json::to_string(&Session::new("provider", "model", 32_000, "previous")).unwrap();
        atomic_write(&path, &previous).unwrap();
        assert!(
            save_session(&session)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        // UTF-8 source size is not the encoded size: escaped content must be
        // checked as it is written, before the existing snapshot is replaced.
        session.messages.clear();
        session.add_message(
            crate::session::MessageRole::User,
            &"\"".repeat(MAX_SESSION_BYTES / 2),
        );
        assert!(session.messages[0].content.len() < MAX_SESSION_BYTES);
        assert!(
            save_session(&session)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        let oversized = serde_json::to_string(&session).unwrap();
        assert!(
            decode_session_json(&oversized)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        // Position only (mini-agent-sskdu.5): never any file content.
        let decode_error = decode_session_json("{\"messages\": [\"opaque-secret\"]}")
            .unwrap_err()
            .to_string();
        assert!(
            decode_error.starts_with("invalid persisted session JSON (line 1, column"),
            "{decode_error}"
        );
        assert!(!decode_error.contains("opaque-secret"));
        invalid_projection.id = session.id.clone();
        assert!(save_session(&invalid_projection).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        invalid_projection.messages[0].content = "canonical typed user text".into();
        invalid_projection.messages[0].role = crate::session::MessageRole::Assistant;
        assert!(save_session(&invalid_projection).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
    }

    #[test]
    fn session_save_recovery_drops_only_undo_and_notifies_once() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-undo");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "undo");
        session.add_message(super::super::MessageRole::User, "keep this history");
        session.add_message(
            super::super::MessageRole::Assistant,
            &"x".repeat(MAX_SESSION_BYTES),
        );
        session.rewind_to(1);
        assert!(session.rewind_undo.is_some());
        let history = serde_json::to_value(&session.messages).unwrap();
        let mut notices = Vec::new();
        SERIALIZE_BOUNDED_CALLS.with(|calls| calls.set(0));
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert_eq!(SERIALIZE_BOUNDED_CALLS.with(|calls| calls.get()), 2);
        assert_eq!(
            notices,
            ["undo snapshot dropped to stay within the session size limit"]
        );
        assert!(session.rewind_undo.is_none());
        assert_eq!(serde_json::to_value(&session.messages).unwrap(), history);
        let loaded = load_session_exact(&session.id).unwrap().unwrap();
        assert!(loaded.rewind_undo.is_none());
        assert_eq!(serde_json::to_value(&loaded.messages).unwrap(), history);
        notices.clear();
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert!(notices.is_empty());
    }

    #[test]
    fn session_save_recovery_refuses_oversize_without_creating_or_replacing_and_compact_recovers() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-refuse");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "oversize");
        session.add_message(
            super::super::MessageRole::User,
            &"\"".repeat(MAX_SESSION_BYTES / 2),
        );
        let encoded_size = serde_json::to_string(&session).unwrap().len();
        let mut notices = Vec::new();
        let error = save_session_recovering(&mut session, |notice| notices.push(notice.to_owned()))
            .unwrap_err();
        let size = error.downcast_ref::<SessionSizeError>().unwrap();
        assert_eq!(size.encoded_bytes, encoded_size);
        assert_eq!(size.limit_bytes, MAX_SESSION_BYTES);
        assert_eq!(
            error.to_string(),
            "persisted session exceeds the byte limit"
        );
        assert!(!root.path().join("state").exists());
        assert_eq!(session.messages.len(), 1, "history must never be truncated");
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains(&encoded_size.to_string()));
        assert!(notices[0].contains(&MAX_SESSION_BYTES.to_string()));
        assert!(notices[0].contains("/compact"));
        let path = session_path(&session.id).unwrap();
        let previous =
            serde_json::to_string(&Session::new("provider", "model", 32_000, "previous")).unwrap();
        atomic_write(&path, &previous).unwrap();
        notices.clear();
        // Even a later turn remains the same oversized state: no warning storm.
        session.add_message(super::super::MessageRole::Assistant, "another turn");
        assert!(
            save_session_recovering(&mut session, |notice| notices.push(notice.to_owned()))
                .is_err()
        );
        assert!(notices.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        session.apply_compaction("explicit compact summary".into(), 2, 0, 16 * 1024, 0);
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert!(notices.is_empty());
        let loaded = load_session_exact(&session.id).unwrap().unwrap();
        assert!(
            loaded.messages[0]
                .content
                .contains("explicit compact summary")
        );
        assert_eq!(loaded.compactions.len(), 1);
    }

    #[test]
    fn session_save_recovery_undo_retry_still_oversized_is_bounded_and_keeps_history() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-still-oversize");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "still oversized");
        session.add_message(
            super::super::MessageRole::User,
            &"x".repeat(MAX_SESSION_BYTES),
        );
        session.add_message(
            super::super::MessageRole::Assistant,
            "optional removed tail",
        );
        session.rewind_to(1);
        let mut notices = Vec::new();
        SERIALIZE_BOUNDED_CALLS.with(|calls| calls.set(0));
        assert!(
            save_session_recovering(&mut session, |notice| notices.push(notice.to_owned()))
                .is_err()
        );
        assert_eq!(SERIALIZE_BOUNDED_CALLS.with(|calls| calls.get()), 2);
        assert!(session.rewind_undo.is_none());
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].content.len(), MAX_SESSION_BYTES);
        assert_eq!(notices.len(), 2);
        assert_eq!(
            notices[0],
            "undo snapshot dropped to stay within the session size limit"
        );
        assert!(notices[1].contains("/compact"));
        assert!(!root.path().join("state").exists());
        notices.clear();
        assert!(
            save_session_recovering(&mut session, |notice| notices.push(notice.to_owned()))
                .is_err()
        );
        assert!(notices.is_empty());
    }

    #[test]
    fn session_save_recovery_warns_once_per_near_limit_crossing_and_never_serializes_notice_state()
    {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-threshold");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "threshold");
        session.add_message(
            super::super::MessageRole::User,
            &"x".repeat(MAX_SESSION_BYTES * 3 / 4),
        );
        let mut notices = Vec::new();
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("75%"));
        assert!(notices[0].contains("/compact"));
        let canonical = serde_json::to_string(&session).unwrap();
        assert!(!canonical.contains("save_notice_state"));
        notices.clear();
        session.add_message(super::super::MessageRole::Assistant, "small next turn");
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert!(notices.is_empty());
        session.apply_compaction("summary".into(), 2, 0, 16 * 1024, 0);
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert!(notices.is_empty());
        session.add_message(
            super::super::MessageRole::User,
            &"x".repeat(MAX_SESSION_BYTES * 3 / 4),
        );
        save_session_recovering(&mut session, |notice| notices.push(notice.to_owned())).unwrap();
        assert_eq!(notices.len(), 1);
    }

    #[test]
    fn session_save_recovery_does_not_drop_undo_for_non_size_validation_failure() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-validation");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "invalid");
        session.add_user_message(
            super::super::user::PersistedUserMessage::new(vec![
                super::super::user::UserBlock::Text {
                    text: "canonical user text".into(),
                },
            ])
            .unwrap(),
        );
        session.add_message(super::super::MessageRole::Assistant, "tail");
        session.rewind_to(1);
        session.messages[0].content = "mismatched user projection".into();
        let mut notices = Vec::new();
        assert!(
            save_session_recovering(&mut session, |notice| notices.push(notice.to_owned()))
                .is_err()
        );
        assert!(session.rewind_undo.is_some());
        assert!(notices.is_empty());
        assert!(!root.path().join("state").exists());
    }

    #[tokio::test]
    async fn session_save_recovery_deferred_uses_the_same_undo_ladder() {
        let root = crate::tests::OwnedTestDirectory::new("session-save-recovery-deferred");
        let _environment = scoped_state(&root);
        let _defer = defer_saves_for_test();
        let mut session = Session::new("provider", "model", 32_000, "deferred");
        session.add_message(super::super::MessageRole::User, "kept");
        session.add_message(
            super::super::MessageRole::Assistant,
            &"x".repeat(MAX_SESSION_BYTES),
        );
        session.rewind_to(1);
        let mut notices = Vec::new();
        save_session_deferred_recovering(&mut session, |notice| notices.push(notice.to_owned()))
            .unwrap();
        flush_deferred_session(&session.id).unwrap();
        assert_eq!(
            notices,
            ["undo snapshot dropped to stay within the session size limit"]
        );
        assert!(
            load_session_exact(&session.id)
                .unwrap()
                .unwrap()
                .rewind_undo
                .is_none()
        );
    }

    #[test]
    fn a_new_turn_journal_survives_the_previous_deferred_snapshot() {
        use super::super::{MessageRole, turn_journal};
        use std::sync::mpsc;
        use std::time::Duration;

        let root = crate::tests::OwnedTestDirectory::new("turn-journal-deferred-base");
        let _environment = scoped_state(&root);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let _defer = defer_saves_for_test();
            let mut session = Session::new("openrouter", "m", 128_000, "");
            session.add_message(MessageRole::User, "older prompt");
            session.add_message(MessageRole::Assistant, "older answer");
            save_session(&session).unwrap();

            let base_len = session.messages.len();
            session.add_message(MessageRole::User, "settling prompt");
            turn_journal::append(&session, base_len);
            session.add_message(MessageRole::Assistant, "settled answer");

            // Occupy the only blocking lane until the new turn tries to use
            // its journal. The preceding snapshot cannot publish earlier.
            let (started, wait_started) = mpsc::channel();
            let (release, wait_release) = mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = wait_release.recv_timeout(Duration::from_secs(10));
            });
            wait_started.recv_timeout(Duration::from_secs(10)).unwrap();
            save_session_deferred(&session).unwrap();
            deferred::RELEASE_WRITER_ON_JOURNAL_WAIT.with(|slot| slot.set(Some(release)));

            let base_len = session.messages.len();
            session.add_message(MessageRole::User, "following prompt");
            session.add_tool_call_with_id("next-call", "read", &serde_json::json!({"path":"a"}));
            turn_journal::append(&session, base_len);
            deferred::RELEASE_WRITER_ON_JOURNAL_WAIT.with(|slot| drop(slot.take()));
            blocker.await.unwrap();
            flush_deferred_session(&session.id).unwrap();

            let loaded = load_session_exact(&session.id).unwrap().unwrap();
            turn_journal::discard(&session.id);
            assert_eq!(loaded.messages[base_len - 1].content, "settled answer");
            assert_eq!(loaded.messages[base_len].content, "following prompt");
            let recovered_result = &loaded.messages[base_len + 2];
            assert_eq!(recovered_result.role, MessageRole::ToolResult);
            assert_eq!(recovered_result.tool_call_id.as_deref(), Some("next-call"));
        });
    }

    fn scoped_state(root: &crate::tests::OwnedTestDirectory) -> crate::tests::ScopedProcessEnv {
        // These must be the canonical `MINI_AGENT_*_DIR` override names that
        // `paths::resolve_override` actually reads (see `process_override`);
        // the stale `ZS_*` prefix used here previously matched nothing, so
        // every test using this helper silently fell through to the real
        // default path roots and shared on-disk state with every other test
        // (and process) doing the same, instead of this directory.
        crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ])
    }

    // mini-agent-3bri2: an unchanged session costs no fsync; any change,
    // or a vanished file, is still written.
    #[cfg(unix)]
    #[test]
    fn unchanged_save_skips_the_durable_write_but_changes_and_deleted_files_do_not() {
        let root = crate::tests::OwnedTestDirectory::new("session-unchanged-save");
        let _environment = scoped_state(&root);
        let mut session = Session::new("provider", "model", 32_000, "unchanged");
        session.add_message(crate::session::MessageRole::User, "hello");
        save_session(&session).unwrap();
        let syncs = || crate::fs::DURABLE_SYNCS.with(std::cell::Cell::get);
        let path = session_path(&session.id).unwrap();

        let before = syncs();
        save_session(&session).unwrap();
        assert_eq!(syncs(), before, "identical bytes must not be rewritten");

        session.add_message(crate::session::MessageRole::Assistant, "changed");
        save_session(&session).unwrap();
        assert!(syncs() > before, "a changed session must be written");
        assert!(std::fs::read_to_string(&path).unwrap().contains("changed"));

        std::fs::remove_file(&path).unwrap();
        let before = syncs();
        save_session(&session).unwrap();
        assert!(syncs() > before, "a deleted snapshot must be recreated");
        assert!(path.exists());
    }

    // mini-agent-hcb3s: the borrowed-session encoding with frozen stores is
    // identical to encoding a frozen clone, and leaves no override behind.
    #[cfg(feature = "subagents")]
    #[test]
    fn serialization_with_bound_observations_matches_the_frozen_clone_exactly() {
        let mut session = Session::new("provider", "model", 32_000, "frozen");
        session.initialize_spend_account(None).unwrap();
        session.add_message(crate::session::MessageRole::User, "hello");
        let _owner =
            super::super::background_observation::ObservationOwner::bind(&mut session).unwrap();
        let observations =
            super::super::background_observation::SharedObservations::capture(&session).unwrap();
        let expected = serde_json::to_string(&observations.frozen_session(&session)).unwrap();
        let actual = serialize_bounded_session(&session).unwrap();
        assert_eq!(actual, expected);
    }

    // mini-agent-twon3: a legacy session is captured as the exact bytes
    // `save_session` would write (borrowed, no Session clone); only a
    // native-bearing session keeps an owned snapshot.
    #[test]
    fn prepared_save_of_a_legacy_session_is_the_exact_serialized_bytes_without_a_clone() {
        let mut session = Session::new("provider", "model", 32_000, "prepared");
        session.add_message(crate::session::MessageRole::User, "hello");
        session.add_tool_call("read", &serde_json::json!({"path": "a"}));
        session.add_tool_result("read", "contents");
        let expected = serialize_bounded_session(&session).unwrap();
        match prepare_save(&session).unwrap() {
            PreparedSave::Legacy { id, json } => {
                assert_eq!(id, session.id);
                assert_eq!(json, expected);
            }
            _ => panic!("a legacy session must be captured as bytes, not cloned"),
        }
        session.messages[0].content = "x".repeat(MAX_SESSION_BYTES).into();
        assert!(prepare_save(&session).is_err());
    }

    // mini-agent-vb5vw.58: `--continue` answers foreign sessions from the file
    // head; only the matching file is read whole, and a legacy file that
    // serialized `working_dir` late still falls back to the full read.
    #[test]
    fn workspace_lookup_peeks_working_dir_and_reads_only_matching_files() {
        let root = crate::tests::OwnedTestDirectory::new("session-workspace-peek");
        let _environment = scoped_state(&root);
        let here = root.path().join("here");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let here = std::fs::canonicalize(here).unwrap();
        let elsewhere = std::fs::canonicalize(elsewhere).unwrap();
        let big = |name: &str, dir: &Path| {
            let mut session = Session::new("provider", "model", 32_000, name);
            session.working_dir = dir.to_string_lossy().into_owned().into();
            session.add_message(
                crate::session::MessageRole::User,
                "x".repeat(3 * NAME_PEEK_BYTES).as_str(),
            );
            session
        };
        let wanted = big("wanted", &here);
        save_session(&wanted).unwrap();
        // A legacy-layout file: `working_dir` far beyond the peeked head.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let legacy = big("legacy", &here);
        let mut value = serde_json::to_value(&legacy).unwrap();
        let object = value.as_object_mut().unwrap();
        let working_dir = object.remove("working_dir").unwrap();
        let mut late = serde_json::Map::new();
        late.extend(std::mem::take(object));
        late.insert("working_dir".into(), working_dir);
        let legacy_path = session_dir().join(format!("{}.json", legacy.id));
        atomic_write(&legacy_path, &serde_json::Value::Object(late).to_string()).unwrap();
        assert!(
            peek_session_string(&legacy_path, "working_dir").is_none(),
            "a late working_dir must be undetermined by the head peek"
        );
        for index in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            save_session(&big(&format!("foreign-{index}"), &elsewhere)).unwrap();
        }
        let head = |session: &Session| {
            peek_session_string(
                &session_dir().join(format!("{}.json", session.id)),
                "working_dir",
            )
        };
        assert_eq!(
            head(&wanted).as_deref(),
            Some(here.to_string_lossy().as_ref())
        );

        FULL_SESSION_READS.with(|reads| reads.set(0));
        let found = find_recent_sessions_for_workspace(1, &here).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, legacy.id);
        // 3 foreign heads are peeked (no read), then the legacy file is read
        // for the fallback and decoded from that same read.
        assert_eq!(FULL_SESSION_READS.with(|reads| reads.get()), 1);

        FULL_SESSION_READS.with(|reads| reads.set(0));
        let both = find_recent_sessions_for_workspace(2, &here).unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[1].id, wanted.id);
        // legacy: one read; wanted: peeked, then read once for the decode.
        assert_eq!(FULL_SESSION_READS.with(|reads| reads.get()), 2);
    }

    // mini-agent-hf54t: a prefix lookup decodes only the files it can match.
    #[test]
    fn prefix_lookup_peeks_names_and_decodes_only_matching_sessions() {
        let root = crate::tests::OwnedTestDirectory::new("session-prefix-peek");
        let _environment = scoped_state(&root);
        let mut wanted = Vec::new();
        for index in 0..20 {
            let name = if index == 7 { "Deploy Plan" } else { "other" };
            let mut session = Session::new("provider", "model", 32_000, name);
            session.add_message(
                crate::session::MessageRole::User,
                "x".repeat(2_000).as_str(),
            );
            save_session(&session).unwrap();
            if index == 7 {
                wanted.push(session.id.to_string());
            }
        }
        let dir = session_dir();
        // Not decodable as a session, but its head says the name does not match.
        let unrelated = dir.join("zz-unrelated.json");
        std::fs::write(
            &unrelated,
            "{\"id\":\"zz-unrelated\",\"name\":\"nothing\",\"messages\":[BROKEN",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(peek_session_name(&unrelated).as_deref(), Some("nothing"));
        let found = find_sessions_by_prefix("deploy").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id.as_str(), wanted[0]);
        let by_stem = find_sessions_by_prefix(&wanted[0][..12]).unwrap();
        assert_eq!(by_stem.len(), 1);
    }
}
