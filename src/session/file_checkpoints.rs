//! Exact native mutation preimages. Display diffs and imported text are never restore data.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Checkpoint limits. Configurable through `[file_checkpoints]`; the
/// per-file default follows the edit/write size limit (see
/// [`configure`]). Deserialized inventories are validated against the hard
/// ceilings so a session saved under larger limits still loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub file_bytes: usize,
    pub total_bytes: usize,
    pub records: usize,
}
impl Limits {
    pub(crate) const DEFAULT_FILE_BYTES: usize = 16 * 1024 * 1024;
    pub(crate) const DEFAULT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
    pub(crate) const DEFAULT_RECORDS: usize = 2048;
    const HARD_FILE_BYTES: usize = 1024 * 1024 * 1024;
    const HARD_TOTAL_BYTES: usize = 4 * 1024 * 1024 * 1024;
    const HARD_RECORDS: usize = 100_000;
    const DEFAULT: Self = Self {
        file_bytes: Self::DEFAULT_FILE_BYTES,
        total_bytes: Self::DEFAULT_TOTAL_BYTES,
        records: Self::DEFAULT_RECORDS,
    };
    const HARD: Self = Self {
        file_bytes: Self::HARD_FILE_BYTES,
        total_bytes: Self::HARD_TOTAL_BYTES,
        records: Self::HARD_RECORDS,
    };
    /// Resolves configured values: absent fields use the defaults (the file
    /// limit follows `edit_limit` when given), zero is raised to one record or
    /// byte, and everything is clamped to the hard ceilings.
    pub(crate) fn resolve(
        file_bytes: Option<u64>,
        total_bytes: Option<u64>,
        records: Option<u64>,
        edit_limit: Option<u64>,
    ) -> Self {
        let clamp = |value: Option<u64>, default: usize, hard: usize| {
            value
                .map_or(default, |value| {
                    usize::try_from(value).unwrap_or(usize::MAX)
                })
                .clamp(1, hard)
        };
        let file_default = edit_limit.map_or(Self::DEFAULT_FILE_BYTES, |limit| {
            usize::try_from(limit).unwrap_or(usize::MAX)
        });
        Self {
            file_bytes: clamp(file_bytes, file_default, Self::HARD_FILE_BYTES),
            total_bytes: clamp(
                total_bytes,
                Self::DEFAULT_TOTAL_BYTES,
                Self::HARD_TOTAL_BYTES,
            ),
            records: clamp(records, Self::DEFAULT_RECORDS, Self::HARD_RECORDS),
        }
    }
}
/// Whether this platform can publish a checked replacement or retirement of a
/// workspace file. Windows does it with handle-bound moves (see
/// `paths::exchange_relative` and `paths::retire_relative_expecting`).
pub(crate) const FILE_RESTORE_SUPPORTED: bool =
    cfg!(any(target_os = "linux", target_os = "macos", windows));
/// Whole-workspace snapshots around shell commands use the same checked
/// primitives, so they are available wherever file rewind is.
pub(crate) const WORKSPACE_RESTORE_SUPPORTED: bool = FILE_RESTORE_SUPPORTED;
static LIMITS: std::sync::RwLock<Limits> = std::sync::RwLock::new(Limits::DEFAULT);
/// Installs the process-wide checkpoint limits (agent construction).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn configure(limits: Limits) {
    *LIMITS.write().unwrap_or_else(|e| e.into_inner()) = limits;
}
fn limits() -> Limits {
    *LIMITS.read().unwrap_or_else(|e| e.into_inner())
}

/// Why a mutation could not be checkpointed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipReason {
    ReadPolicy,
    Outside,
    Records(usize),
    FileSize(usize),
    TotalBytes(usize),
    Storage,
    /// A typed git operation rewrote working-tree files that were not captured.
    #[cfg_attr(not(any(test, feature = "git-worktree")), allow(dead_code))]
    GitOperation,
    /// The whole-workspace snapshot for a turn was refused (caps or storage).
    WorkspaceSnapshot,
    /// The platform cannot restore files at all.
    Platform,
}
impl SkipReason {
    fn describe(self) -> String {
        match self {
            Self::ReadPolicy => "read permission does not cover the previous content".into(),
            Self::Outside => "the file is outside the bound session workspace".into(),
            Self::Records(limit) => format!(
                "the session reached the {limit}-mutation checkpoint limit (file_checkpoints.max_records)"
            ),
            Self::FileSize(limit) => format!(
                "the file is larger than the {limit}-byte checkpoint limit (file_checkpoints.max_file_bytes)"
            ),
            Self::TotalBytes(limit) => format!(
                "the session reached its {limit}-byte checkpoint storage limit (file_checkpoints.max_total_bytes)"
            ),
            Self::Storage => "checkpoint storage failed".into(),
            Self::GitOperation => {
                "a git operation rewrote working-tree files that are not checkpointed".into()
            }
            Self::WorkspaceSnapshot => {
                "the workspace snapshot for shell commands was refused (see /rewind)".into()
            }
            Self::Platform => {
                "file rewind is not supported on this platform; only conversation rewind is available"
                    .into()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Record {
    session: String,
    turn: usize,
    workspace: [u8; 32],
    path: String,
    before: Option<String>,
    after: String,
    #[serde(default)]
    retired: bool,
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
/// The snapshot taken before a turn's first shell command, or why none exists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct WorkspaceRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
}
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Data {
    records: Vec<Record>,
    blobs: BTreeMap<String, usize>,
    #[serde(default)]
    skipped: BTreeMap<usize, usize>,
    #[serde(default)]
    mutations: u64,
    /// Turns in which a shell command or a git operation ran. Their file
    /// effects are not checkpointed, so a rewind range containing one is
    /// flagged in the picker.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    external: BTreeMap<usize, usize>,
    /// Whole-workspace snapshots by turn (see `workspace_snapshots`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspace: BTreeMap<usize, WorkspaceRef>,
    /// Bytes newly stored by those snapshots, against the per-session cap.
    #[serde(default, skip_serializing_if = "is_zero")]
    workspace_bytes: u64,
    /// Why the most recent uncaptured mutation was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skip_reason: Option<String>,
}
#[derive(Debug)]
struct State {
    data: Data,
    trusted: bool,
    memory: BTreeMap<String, Vec<u8>>,
    /// Blob directory whose contents are already merged into `data.blobs`.
    /// Runtime-only; cleared by any create failure so the next prepare rescans.
    scanned: Option<PathBuf>,
    /// Runtime-only: the one-time "not captured" notice for this store.
    notice: UncapturedNotice,
    /// Test-only per-store limits; production uses the process-wide ones.
    #[cfg(test)]
    limits: Option<Limits>,
    #[cfg(test)]
    scans: usize,
    #[cfg(feature = "subagents")]
    observation: crate::session::background_observation::ObservationStamp,
    /// Launch-row anchors of live background recorders, shifted together with
    /// the rows when compaction replaces a prefix so a job that keeps running
    /// across compaction records its edits at the right turn.
    #[cfg(feature = "subagents")]
    background_turns: Vec<std::sync::Weak<std::sync::atomic::AtomicUsize>>,
}
impl State {
    fn limits(&self) -> Limits {
        #[cfg(test)]
        if let Some(limits) = self.limits {
            return limits;
        }
        limits()
    }
}
#[derive(Debug, Default)]
enum UncapturedNotice {
    #[default]
    None,
    Pending(SkipReason),
    Shown,
}
/// Live clones deliberately share actual filesystem observations, like TodoStore.
#[derive(Clone, Debug)]
pub(crate) struct FileCheckpoints(Arc<Mutex<State>>);
impl Default for FileCheckpoints {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State {
            data: Data::default(),
            trusted: true,
            memory: BTreeMap::new(),
            scanned: None,
            notice: UncapturedNotice::None,
            #[cfg(test)]
            limits: None,
            #[cfg(test)]
            scans: 0,
            #[cfg(feature = "subagents")]
            observation: Default::default(),
            #[cfg(feature = "subagents")]
            background_turns: Vec::new(),
        })))
    }
}
impl Serialize for FileCheckpoints {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data
            .serialize(s)
    }
}
impl<'de> Deserialize<'de> for FileCheckpoints {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let data = Data::deserialize(d)?;
        let hard = Limits::HARD;
        if data.skipped.len() > hard.records
            || data.external.len() > hard.records
            || data.workspace.len() > hard.records
            || data.workspace.values().any(|w| {
                w.manifest.as_deref().is_some_and(|m| !valid_digest(m))
                    || w.refused.as_ref().is_some_and(|r| r.len() > 512)
            })
            || data.records.len() > hard.records
            || data.blobs.len() > hard.records
            || data.blobs.values().any(|n| *n > hard.file_bytes)
            || data
                .blobs
                .values()
                .try_fold(0usize, |a, n| a.checked_add(*n))
                .is_none_or(|n| n > hard.total_bytes)
            || data
                .skip_reason
                .as_ref()
                .is_some_and(|reason| reason.len() > 512)
            || data.blobs.keys().any(|s| !valid_digest(s))
            || data.records.iter().any(|r| {
                r.session.len() > 256
                    || r.path.len() > 4096
                    || !relative_path(Path::new(&r.path))
                    || !valid_digest(&r.after)
                    || r.before
                        .as_deref()
                        .is_some_and(|s| !valid_digest(s) || !data.blobs.contains_key(s))
            })
        {
            return Err(serde::de::Error::custom(
                "invalid file checkpoint inventory",
            ));
        }
        Ok(Self(Arc::new(Mutex::new(State {
            data,
            trusted: false,
            memory: BTreeMap::new(),
            scanned: None,
            notice: UncapturedNotice::None,
            #[cfg(test)]
            limits: None,
            #[cfg(test)]
            scans: 0,
            #[cfg(feature = "subagents")]
            observation: Default::default(),
            #[cfg(feature = "subagents")]
            background_turns: Vec::new(),
        }))))
    }
}
// The guard stamps every serialized change, including early failures during
// preimage preparation. Runtime-only blob bytes/trust flags are not serialized.
struct FileMutation<'a> {
    state: std::sync::MutexGuard<'a, State>,
    /// Rare whole-inventory edits compare against a snapshot; per-tool-call
    /// paths set `changed` explicitly through `mark` instead of cloning.
    #[cfg(feature = "subagents")]
    before: Option<Data>,
    #[cfg(feature = "subagents")]
    changed: bool,
    #[cfg(feature = "subagents")]
    observation: Option<crate::session::background_observation::JobObservation>,
}
impl std::ops::Deref for FileMutation<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}
impl std::ops::DerefMut for FileMutation<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}
impl FileMutation<'_> {
    /// Records that serialized data changed (observation stamp must advance).
    fn mark(&mut self) {
        #[cfg(feature = "subagents")]
        {
            self.changed = true;
        }
    }
}
impl Drop for FileMutation<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "subagents")]
        if self.changed
            || self
                .before
                .as_ref()
                .is_some_and(|before| *before != self.state.data)
        {
            self.state.observation.changed(self.observation.as_ref());
        }
    }
}
#[cfg(feature = "subagents")]
#[derive(Debug, Clone)]
pub(crate) struct FileObservation {
    original: FileCheckpoints,
    data: Data,
    stamp: crate::session::background_observation::ObservationStamp,
}
#[cfg(feature = "subagents")]
impl FileObservation {
    pub(crate) fn frozen(&self) -> FileCheckpoints {
        FileCheckpoints(Arc::new(Mutex::new(State {
            data: self.data.clone(),
            trusted: false,
            memory: Default::default(),
            scanned: None,
            notice: UncapturedNotice::None,
            #[cfg(test)]
            limits: None,
            #[cfg(test)]
            scans: 0,
            observation: Default::default(),
            #[cfg(feature = "subagents")]
            background_turns: Vec::new(),
        })))
    }
    pub(crate) fn validates_since(
        &self,
        previous: &Self,
        owner: &Arc<crate::session::background_observation::ObservationOwner>,
    ) -> bool {
        Arc::ptr_eq(&self.original.0, &previous.original.0)
            && self.stamp.validates_since(&previous.stamp, owner)
    }
}
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn digest(bytes: &[u8]) -> String {
    crate::hex::encode_lower(Sha256::digest(bytes))
}
fn relative_path(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}
impl FileCheckpoints {
    #[cfg(test)]
    pub(crate) fn set_limits_for_test(&self, limits: Limits) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).limits = Some(limits);
    }
    #[cfg(feature = "subagents")]
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    /// Whole-inventory edits (rewind, compaction, restore) diff a snapshot.
    fn edit(&self) -> FileMutation<'_> {
        #[cfg(feature = "subagents")]
        {
            let mut mutation = self.edit_marked();
            mutation.before = Some(mutation.state.data.clone());
            mutation
        }
        #[cfg(not(feature = "subagents"))]
        self.edit_marked()
    }
    /// Per-tool-call edits call `FileMutation::mark` where data actually changes.
    fn edit_marked(&self) -> FileMutation<'_> {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        FileMutation {
            #[cfg(feature = "subagents")]
            before: None,
            #[cfg(feature = "subagents")]
            changed: false,
            state,
            #[cfg(feature = "subagents")]
            observation: None,
        }
    }
    #[cfg(feature = "subagents")]
    fn edit_observation(
        &self,
        observation: Option<&crate::session::background_observation::JobObservation>,
    ) -> FileMutation<'_> {
        let mut mutation = self.edit_marked();
        mutation.observation = observation.cloned();
        mutation
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn with_observation_snapshot<T>(
        &self,
        capture: impl FnOnce(FileObservation) -> T,
    ) -> T {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        capture(FileObservation {
            original: self.clone(),
            data: state.data.clone(),
            stamp: state.observation.clone(),
        })
    }
    #[cfg(feature = "subagents")]
    pub(crate) fn bind_observation_owner(
        &self,
        owner: &Arc<crate::session::background_observation::ObservationOwner>,
    ) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .observation
            .bind(owner)
    }
    pub(crate) fn revision(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data
            .mutations
    }
    pub(crate) fn is_empty(&self) -> bool {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.data.records.is_empty() && s.data.skipped.is_empty()
    }
    pub(crate) fn trust_owned_load(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).trusted = true;
    }
    pub(crate) fn recorder(&self, session: &str, turn: usize, ephemeral: bool) -> Recorder {
        Recorder {
            store: self.clone(),
            session: session.into(),
            turn: Arc::new(std::sync::atomic::AtomicUsize::new(turn)),
            ephemeral,
            #[cfg(feature = "subagents")]
            observation: None,
            #[cfg(test)]
            blob_root: None,
        }
    }
    pub(crate) fn summary_from(&self, session: &str, index: usize) -> String {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut paths = std::collections::BTreeSet::new();
        for r in &state.data.records {
            if !r.retired && r.turn >= index && r.session == session {
                paths.insert(r.path.as_str());
            }
        }
        let names = paths
            .iter()
            .take(5)
            .map(|path| format!("{path:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let missing = state
            .data
            .skipped
            .range(index..)
            .fold(0usize, |total, (_, count)| total.saturating_add(*count));
        let unavailable = if missing == 0 {
            String::new()
        } else {
            format!(
                "; unavailable checkpoints: {missing} edit{} not restorable{}",
                if missing == 1 { "" } else { "s" },
                state
                    .data
                    .skip_reason
                    .as_deref()
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default()
            )
        };
        let external = if state.data.external.range(index..).next().is_some() {
            "; shell or git commands also ran in this range and any file changes they made are not restorable"
        } else {
            ""
        };
        format!(
            "{} files{unavailable}{external}: {names}{}",
            paths.len(),
            if paths.len() > 5 { ", …" } else { "" }
        )
    }
    /// The inventory entries created from turn index `from_turn` on, with the
    /// blob sizes they reference, for the turn journal
    /// (`session::turn_journal`). Small: records name preimages by digest.
    pub(crate) fn journal_delta(&self, from_turn: usize) -> serde_json::Value {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let data = &state.data;
        let records: Vec<&Record> = data
            .records
            .iter()
            .filter(|record| record.turn >= from_turn && !record.retired)
            .collect();
        let mut blobs = BTreeMap::new();
        for record in &records {
            for digest in record.before.iter().chain(std::iter::once(&record.after)) {
                if let Some(size) = data.blobs.get(digest) {
                    blobs.insert(digest.clone(), *size);
                }
            }
        }
        let skipped: BTreeMap<usize, usize> = data
            .skipped
            .iter()
            .filter(|(turn, _)| **turn >= from_turn)
            .map(|(turn, count)| (*turn, *count))
            .collect();
        serde_json::json!({
            "records": records,
            "blobs": blobs,
            "skipped": skipped,
            "mutations": data.mutations,
            "skip_reason": data.skip_reason,
        })
    }
    /// Merge a [`FileCheckpoints::journal_delta`] into this inventory after a
    /// crash. The merged inventory must pass the same validation as a loaded
    /// one, otherwise nothing changes.
    pub(crate) fn apply_journal_delta(&self, delta: &serde_json::Value) -> anyhow::Result<()> {
        #[derive(Deserialize)]
        struct Delta {
            records: Vec<Record>,
            blobs: BTreeMap<String, usize>,
            #[serde(default)]
            skipped: BTreeMap<usize, usize>,
            #[serde(default)]
            mutations: u64,
            #[serde(default)]
            skip_reason: Option<String>,
        }
        let delta: Delta = serde_json::from_value(delta.clone())?;
        let mut merged = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data
            .clone();
        for record in delta.records {
            if !merged.records.contains(&record) {
                merged.records.push(record);
            }
        }
        merged.blobs.extend(delta.blobs);
        merged.skipped.extend(delta.skipped);
        merged.mutations = merged.mutations.max(delta.mutations);
        if delta.skip_reason.is_some() {
            merged.skip_reason = delta.skip_reason;
        }
        // Validation only: the same checks a saved inventory passes on load.
        serde_json::from_value::<FileCheckpoints>(serde_json::to_value(&merged)?)?;
        self.edit().data = merged;
        Ok(())
    }
    pub(crate) fn retire_from(&self, index: usize) {
        let mut state = self.edit();
        for r in &mut state.data.records {
            if r.turn >= index {
                r.retired = true;
            }
        }
        let skipped_before = state.data.skipped.len();
        state
            .data
            .skipped
            .retain(|turn, _| *turn < index || *turn == usize::MAX);
        state
            .data
            .external
            .retain(|turn, _| *turn < index || *turn == usize::MAX);
        state.data.workspace.retain(|turn, _| *turn < index);
        if state.data.skipped.len() != skipped_before {
            // The one optional reason describes the latest uncaptured edit.
            // Once its suffix is removed it cannot describe an earlier one;
            // omit it rather than inventing a reason (mini-agent-gkqd4.14).
            state.data.skip_reason = None;
        }
        reclaim_retired(&mut state);
    }
    /// The summary replaces a prefix, so surviving user rows move together
    /// with their exact checkpoints. Pruned turns cannot become later turns.
    pub(crate) fn compact_prefix(&self, removed: usize) {
        let mut state = self.edit();
        #[cfg(feature = "subagents")]
        state.background_turns.retain(|turn| {
            let Some(turn) = turn.upgrade() else {
                return false;
            };
            use std::sync::atomic::Ordering::Relaxed;
            let old = turn.load(Relaxed);
            // A launch row the summary replaced now sits at the summary row.
            let shifted = if old < removed { 0 } else { old - removed + 1 };
            turn.store(shifted, Relaxed);
            true
        });
        for record in &mut state.data.records {
            if record.turn < removed {
                record.retired = true;
            } else {
                record.turn = record.turn.saturating_sub(removed).saturating_add(1);
            }
        }
        let shift = |map: BTreeMap<usize, usize>| -> BTreeMap<usize, usize> {
            map.into_iter()
                .filter_map(|(turn, count)| {
                    if turn == usize::MAX {
                        Some((turn, count))
                    } else if turn >= removed {
                        Some((turn - removed + 1, count))
                    } else {
                        None
                    }
                })
                .collect()
        };
        state.data.skipped = shift(std::mem::take(&mut state.data.skipped));
        state.data.external = shift(std::mem::take(&mut state.data.external));
        state.data.workspace = std::mem::take(&mut state.data.workspace)
            .into_iter()
            .filter_map(|(turn, snapshot)| {
                (turn >= removed).then(|| (turn - removed + 1, snapshot))
            })
            .collect();
        reclaim_retired(&mut state);
    }
    /// Reverses the index shift of [`compact_prefix`](Self::compact_prefix) when
    /// a compaction that replaced `removed` messages is undone. The records the
    /// compaction retired were reclaimed with their preimages, so `/rewind`
    /// cannot reach them.
    pub(crate) fn uncompact_prefix(&self, removed: usize) {
        let mut state = self.edit();
        #[cfg(feature = "subagents")]
        state.background_turns.retain(|turn| {
            let Some(turn) = turn.upgrade() else {
                return false;
            };
            use std::sync::atomic::Ordering::Relaxed;
            let old = turn.load(Relaxed);
            turn.store(old.saturating_sub(1).saturating_add(removed), Relaxed);
            true
        });
        for record in &mut state.data.records {
            if !record.retired {
                record.turn = record.turn.saturating_sub(1).saturating_add(removed);
            }
        }
        let shift = |map: BTreeMap<usize, usize>| -> BTreeMap<usize, usize> {
            map.into_iter()
                .map(|(turn, count)| {
                    if turn == usize::MAX {
                        (turn, count)
                    } else {
                        (turn.saturating_sub(1).saturating_add(removed), count)
                    }
                })
                .collect()
        };
        state.data.skipped = shift(std::mem::take(&mut state.data.skipped));
        state.data.external = shift(std::mem::take(&mut state.data.external));
        state.data.workspace = std::mem::take(&mut state.data.workspace)
            .into_iter()
            .map(|(turn, snapshot)| (turn.saturating_sub(1).saturating_add(removed), snapshot))
            .collect();
    }
    /// Explicit operator action; all inputs remain bound to the current retained workspace.
    /// Preflight every file before the first write, then each publication checks identity+content again.
    pub(crate) fn restore(
        &self,
        session: &str,
        index: usize,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> anyhow::Result<usize> {
        self.restore_with_root(session, index, workspace, None, false)
            .map(|report| report.restored)
    }
    /// Like [`restore`](Self::restore) but per file: paths whose current bytes
    /// are no longer the recorded postimage (a formatter, an editor or a shell
    /// command changed them) are left untouched and named in the report, and
    /// uncaptured mutations in the range no longer refuse the others.
    pub(crate) fn restore_unchanged(
        &self,
        session: &str,
        index: usize,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> anyhow::Result<RestoreReport> {
        self.restore_with_root(session, index, workspace, None, true)
    }
    fn restore_with_root(
        &self,
        session: &str,
        index: usize,
        workspace: &crate::paths::WorkspaceBinding,
        root: Option<&Path>,
        partial: bool,
    ) -> anyhow::Result<RestoreReport> {
        anyhow::ensure!(
            FILE_RESTORE_SUPPORTED,
            "{}",
            SkipReason::Platform.describe()
        );
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(state.trusted, "imported checkpoints cannot restore files");
        let uncaptured = state
            .data
            .skipped
            .range(index..)
            .fold(0usize, |total, (_, count)| total.saturating_add(*count));
        anyhow::ensure!(
            partial || uncaptured == 0,
            "some changes have no restorable checkpoint; choose conversation only"
        );
        let fingerprint = workspace
            .compatibility_fingerprint()
            .map_err(anyhow::Error::msg)?;
        let mut left = Vec::<String>::new();
        let mut selected = BTreeMap::<String, Record>::new();
        for record in state
            .data
            .records
            .iter()
            .filter(|r| !r.retired && r.turn >= index && r.session == session)
        {
            anyhow::ensure!(
                record.workspace == fingerprint,
                "checkpoint belongs to another workspace identity"
            );
            if left.contains(&record.path) {
                continue;
            }
            if let Some(prior) = selected.get_mut(&record.path) {
                // Intervening edits outside this checkpoint chain must never be silently undone.
                if record.before.as_deref() != Some(prior.after.as_str()) {
                    anyhow::ensure!(partial, "checkpoint chain has an intervening change");
                    selected.remove(&record.path);
                    left.push(record.path.clone());
                    continue;
                }
                prior.after = record.after.clone();
            } else {
                selected.insert(record.path.clone(), record.clone());
            }
        }
        let mut prepared = Vec::new();
        for record in selected.values() {
            let prepare = || -> anyhow::Result<_> {
                let path = Path::new(&record.path);
                anyhow::ensure!(
                    workspace.symlink_component(path).is_none(),
                    "checkpoint path now contains a symbolic link"
                );
                let mut current = workspace.open_regular_relative(path)?;
                let expected = crate::fs::checked_file_metadata(&current)?;
                let mut bytes = Vec::new();
                current
                    .by_ref()
                    .take(Limits::HARD_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                anyhow::ensure!(
                    bytes.len() <= Limits::HARD_FILE_BYTES && digest(&bytes) == record.after,
                    "file changed since checkpoint: {}",
                    record.path
                );
                let before = match &record.before {
                    Some(hash) => Some(match state.memory.get(hash) {
                        Some(bytes) => bytes.clone(),
                        None => read_blob(
                            root.map(Path::to_path_buf)
                                .unwrap_or_else(|| blob_root(session)),
                            hash,
                        )?,
                    }),
                    None => None,
                };
                Ok((
                    record.path.clone(),
                    expected,
                    crate::fs::ContentDigest::of(&bytes),
                    before,
                ))
            };
            match prepare() {
                Ok(item) => prepared.push(item),
                Err(_) if partial => left.push(record.path.clone()),
                Err(error) => return Err(error),
            }
        }
        drop(state);
        let mut restored = 0;
        for (path, expected, base, before) in prepared {
            let result = match before {
                Some(bytes) => workspace.replace_relative_atomic_expecting(
                    Path::new(&path),
                    &bytes,
                    &expected,
                    &base,
                ),
                None => workspace.retire_relative_expecting(Path::new(&path), &expected, &base),
            };
            if let Err(error) = result {
                if partial && error.kind() == std::io::ErrorKind::PermissionDenied {
                    // A race changed this file after the preflight: leave it.
                    left.push(path);
                    continue;
                }
                anyhow::bail!("restored {restored} files; stopped at {path}: {error}");
            }
            restored += 1;
            for record in &mut self.edit().data.records {
                if record.session == session && record.turn >= index && record.path == path {
                    record.retired = true;
                }
            }
        }
        reclaim_retired(&mut self.edit());
        left.sort();
        Ok(RestoreReport {
            restored,
            left,
            uncaptured,
        })
    }
}

/// Result of a workspace restore.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceReport {
    pub changed: usize,
    pub snapshot_turn: usize,
}

impl FileCheckpoints {
    /// The earliest snapshot at or after `index` (the state just before that
    /// turn's first shell command).
    fn workspace_from(&self, index: usize) -> Option<(usize, WorkspaceRef)> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state
            .data
            .workspace
            .range(index..)
            .next()
            .map(|(turn, snapshot)| (*turn, snapshot.clone()))
    }

    /// Records the workspace before the first shell command of `turn`.
    /// Blocking; returns the refusal reason when no snapshot could be taken.
    fn capture_workspace_with(
        &self,
        turn: usize,
        root: &Path,
        dir: &Path,
        caps: super::workspace_snapshots::Caps,
    ) -> Option<String> {
        {
            let mut state = self.edit();
            if state.data.workspace.contains_key(&turn) {
                return None;
            }
            let reason = (state.data.workspace_bytes >= caps.session_bytes)
                .then(|| "the session's snapshot storage cap was reached".to_string());
            state.data.workspace.insert(
                turn,
                WorkspaceRef {
                    manifest: None,
                    refused: Some(
                        reason
                            .clone()
                            .unwrap_or_else(|| "capture in progress".into()),
                    ),
                },
            );
            if reason.is_some() {
                return reason;
            }
        }
        let result = super::workspace_snapshots::capture(root, dir, caps);
        let mut state = self.edit();
        match result {
            Ok((manifest, written)) => {
                state.data.workspace_bytes = state.data.workspace_bytes.saturating_add(written);
                state.data.workspace.insert(
                    turn,
                    WorkspaceRef {
                        manifest: Some(manifest),
                        refused: None,
                    },
                );
                None
            }
            Err(reason) => {
                let reason: String = reason.chars().take(400).collect();
                state.data.workspace.insert(
                    turn,
                    WorkspaceRef {
                        manifest: None,
                        refused: Some(reason.clone()),
                    },
                );
                Some(reason)
            }
        }
    }

    /// One line for the rewind confirmation: what restoring the workspace
    /// would change, or why it cannot be offered.
    pub(crate) fn workspace_summary(&self, session: &str, index: usize, root: &Path) -> String {
        self.workspace_summary_with(index, root, &workspace_dir(session))
    }
    fn workspace_summary_with(&self, index: usize, root: &Path, dir: &Path) -> String {
        let Some((_, snapshot)) = self.workspace_from(index) else {
            return "no workspace snapshot in this range (no shell command ran)".into();
        };
        let Some(id) = snapshot.manifest else {
            return format!(
                "unavailable: {}",
                snapshot.refused.unwrap_or_else(|| "refused".into())
            );
        };
        match super::workspace_snapshots::read_manifest(dir, &id).and_then(|manifest| {
            super::workspace_snapshots::plan(
                root,
                &manifest,
                super::workspace_snapshots::Caps::DEFAULT,
            )
        }) {
            Ok(plan) if plan.is_empty() => "nothing has changed since the snapshot".into(),
            Ok(plan) => plan.summary(),
            Err(error) => format!("unavailable: {error}"),
        }
    }

    /// Restores every non-ignored file to the snapshot taken before the first
    /// shell command at or after `index`: changed files are rewritten, deleted
    /// ones recreated, files created since removed. Refused when the snapshot
    /// was refused, is damaged, or the platform cannot restore files.
    pub(crate) fn restore_workspace(
        &self,
        session: &str,
        index: usize,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> anyhow::Result<WorkspaceReport> {
        self.restore_workspace_with(index, workspace, &workspace_dir(session))
    }
    fn restore_workspace_with(
        &self,
        index: usize,
        workspace: &crate::paths::WorkspaceBinding,
        dir: &Path,
    ) -> anyhow::Result<WorkspaceReport> {
        anyhow::ensure!(
            WORKSPACE_RESTORE_SUPPORTED,
            "{}",
            SkipReason::Platform.describe()
        );
        anyhow::ensure!(
            self.0.lock().unwrap_or_else(|e| e.into_inner()).trusted,
            "imported checkpoints cannot restore files"
        );
        let (turn, snapshot) = self
            .workspace_from(index)
            .ok_or_else(|| anyhow::anyhow!("no workspace snapshot exists for this range"))?;
        let id = snapshot.manifest.ok_or_else(|| {
            anyhow::anyhow!(
                "workspace snapshot unavailable: {}",
                snapshot.refused.unwrap_or_else(|| "refused".into())
            )
        })?;
        let caps = super::workspace_snapshots::Caps::DEFAULT;
        let manifest =
            super::workspace_snapshots::read_manifest(dir, &id).map_err(anyhow::Error::msg)?;
        let plan = super::workspace_snapshots::plan(workspace.root(), &manifest, caps)
            .map_err(anyhow::Error::msg)?;
        let changed = super::workspace_snapshots::apply(workspace, dir, &manifest, &plan)
            .map_err(anyhow::Error::msg)?;
        Ok(WorkspaceReport {
            changed,
            snapshot_turn: turn,
        })
    }
}

fn workspace_dir(session: &str) -> PathBuf {
    super::storage::tool_output_dir(session).join("workspace-snapshots")
}

/// Records the workspace before a turn's first shell command (once per turn).
/// Blocking filesystem work runs on the blocking pool; a refusal is kept for
/// the rewind picker and, with `workspace_snapshots = true`, announced once.
pub(crate) async fn before_shell(root: &Path) {
    let mode = super::workspace_snapshots::mode();
    if mode == super::workspace_snapshots::Mode::Off || !WORKSPACE_RESTORE_SUPPORTED {
        return;
    }
    let Some(recorder) = current() else { return };
    if recorder.ephemeral {
        return;
    }
    let turn = recorder.turn();
    let dir = workspace_dir(&recorder.session);
    let root = root.to_path_buf();
    let store = recorder.store.clone();
    let reason = crate::agent::runner::spawn_blocking_scoped(move || {
        store.capture_workspace_with(turn, &root, &dir, super::workspace_snapshots::Caps::DEFAULT)
    })
    .await
    .ok()
    .flatten();
    if reason.is_some() && mode == super::workspace_snapshots::Mode::On {
        let mut state = recorder.edit_store();
        if matches!(state.notice, UncapturedNotice::None) {
            state.notice = UncapturedNotice::Pending(SkipReason::WorkspaceSnapshot);
        }
        state.mark();
    }
}

/// Outcome of a per-file rewind.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RestoreReport {
    pub restored: usize,
    /// Paths left untouched because their current bytes no longer match the
    /// recorded postimage (or their chain/blob could not be verified).
    pub left: Vec<String>,
    /// Edits in the range that were never captured.
    pub uncaptured: usize,
}

/// Drops retired records (their preimages can no longer be restored) and
/// deletes the blobs no surviving record references, so retired history does
/// not count against the per-session record and byte limits.
fn reclaim_retired(state: &mut State) {
    if !state.data.records.iter().any(|r| r.retired) {
        return;
    }
    let sessions: std::collections::BTreeSet<String> = state
        .data
        .records
        .iter()
        .filter(|r| r.retired)
        .map(|r| r.session.clone())
        .collect();
    // Only preimages a dropped record referenced are candidates: a blob that
    // a concurrent, not yet committed capture just stored is never touched.
    let dropped: std::collections::BTreeSet<String> = state
        .data
        .records
        .iter()
        .filter(|r| r.retired)
        .filter_map(|r| r.before.clone())
        .collect();
    state.data.records.retain(|r| !r.retired);
    let live: std::collections::BTreeSet<&str> = state
        .data
        .records
        .iter()
        .filter_map(|r| r.before.as_deref())
        .collect();
    let garbage: Vec<String> = dropped
        .into_iter()
        .filter(|hash| !live.contains(hash.as_str()) && state.data.blobs.contains_key(hash))
        .collect();
    if garbage.is_empty() {
        return;
    }
    let mut roots: Vec<PathBuf> = sessions.iter().map(|s| blob_root(s)).collect();
    if let Some(scanned) = state.scanned.clone()
        && !roots.contains(&scanned)
    {
        roots.push(scanned);
    }
    for hash in &garbage {
        state.data.blobs.remove(hash);
        state.memory.remove(hash);
    }
    for root in roots {
        let Ok(binding) = crate::paths::WorkspaceBinding::capture(&root) else {
            continue;
        };
        if binding.validate_private_root().is_err() {
            continue;
        }
        let Ok(directory) = binding.open_dir_relative(Path::new("")) else {
            continue;
        };
        for hash in &garbage {
            let _ = directory.remove_file(format!("{hash}.bin"));
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Recorder {
    store: FileCheckpoints,
    session: String,
    turn: Arc<std::sync::atomic::AtomicUsize>,
    ephemeral: bool,
    #[cfg(feature = "subagents")]
    observation: Option<crate::session::background_observation::JobObservation>,
    #[cfg(test)]
    blob_root: Option<PathBuf>,
}
impl Recorder {
    #[cfg(feature = "subagents")]
    pub(crate) fn belongs_to_store(&self, session: &str, store: &FileCheckpoints) -> bool {
        self.session == session && self.store.same_owner(store)
    }
    #[cfg(feature = "subagents")]
    pub(crate) fn for_background(
        &self,
        observation: crate::session::background_observation::JobObservation,
    ) -> Self {
        let turn = Arc::new(std::sync::atomic::AtomicUsize::new(self.turn()));
        {
            let mut state = self.store.0.lock().unwrap_or_else(|e| e.into_inner());
            state
                .background_turns
                .retain(|turn| turn.strong_count() > 0);
            state.background_turns.push(Arc::downgrade(&turn));
        }
        Self {
            // This launch row stays fixed even when foreground steering rebases
            // the original recorder before subsequent foreground effects.
            turn,
            observation: Some(observation),
            ..self.clone()
        }
    }
    fn edit_store(&self) -> FileMutation<'_> {
        #[cfg(feature = "subagents")]
        {
            self.store.edit_observation(self.observation.as_ref())
        }
        #[cfg(not(feature = "subagents"))]
        {
            self.store.edit_marked()
        }
    }
    fn turn(&self) -> usize {
        self.turn.load(std::sync::atomic::Ordering::Relaxed)
    }
    // Clones captured by the actor share the exact UI-acknowledged turn anchor.
    pub(crate) fn rebase_turn(&self, turn: usize) {
        self.turn.store(turn, std::sync::atomic::Ordering::Relaxed);
    }
}
/// Runtime-only acknowledgement: the SDK cannot poll the next completion until
/// the same live Session has appended the injected user row. Clones share one
/// consuming claim; imported/model-visible data cannot construct this token.
#[derive(Clone, Debug)]
pub struct SteeringHandoff(Arc<Mutex<Option<PendingSteeringHandoff>>>);
#[derive(Debug)]
struct PendingSteeringHandoff {
    recorder: Recorder,
    acknowledgement: tokio::sync::oneshot::Sender<()>,
}
impl SteeringHandoff {
    pub(crate) fn acknowledge(self, session: &super::Session, turn: usize) -> anyhow::Result<()> {
        let PendingSteeringHandoff {
            recorder,
            acknowledgement,
        } = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| anyhow::anyhow!("steering checkpoint already settled"))?;
        anyhow::ensure!(
            recorder.session == session.id.as_str()
                && Arc::ptr_eq(&recorder.store.0, &session.file_checkpoints.0)
                && session
                    .messages
                    .get(turn)
                    .is_some_and(|message| message.role == super::MessageRole::User),
            "steering checkpoint session changed"
        );
        recorder.rebase_turn(turn);
        acknowledgement
            .send(())
            .map_err(|_| anyhow::anyhow!("steering run already retired"))
    }
}
pub(crate) fn steering_handoff() -> (
    Option<SteeringHandoff>,
    Option<tokio::sync::oneshot::Receiver<()>>,
) {
    let Some(recorder) = current() else {
        return (None, None);
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    (
        Some(SteeringHandoff(Arc::new(Mutex::new(Some(
            PendingSteeringHandoff {
                recorder,
                acknowledgement: sender,
            },
        ))))),
        Some(receiver),
    )
}

#[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
pub(crate) fn inserted_context(rows: usize) {
    if let Some(recorder) = current() {
        let _ = recorder.turn.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |turn| Some(turn.saturating_add(rows)),
        );
    }
}

tokio::task_local! { static CURRENT: Option<Recorder>; }
pub(crate) fn current() -> Option<Recorder> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}
pub(crate) fn scope<F: std::future::Future>(
    recorder: Option<Recorder>,
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    CURRENT.scope(recorder, future)
}
/// Records a mutation that cannot be checkpointed because its target is
/// outside the bound workspace.
pub(crate) fn skipped() {
    if let Some(recorder) = current() {
        let mut state = recorder.edit_store();
        skip(&mut state, recorder.turn(), SkipReason::Outside);
        state.mark();
    }
}
/// Records working-tree files rewritten by a typed git operation (switch,
/// stash) whose individual preimages are not captured.
#[cfg_attr(not(any(test, feature = "git-worktree")), allow(dead_code))]
pub(crate) fn skipped_git() {
    if let Some(recorder) = current() {
        let mut state = recorder.edit_store();
        skip(&mut state, recorder.turn(), SkipReason::GitOperation);
        state.mark();
    }
}
/// Marks the current turn as having run a shell command or git operation whose
/// file effects are not checkpointed, so the rewind picker can say so.
pub(crate) fn external_mutation() {
    if let Some(recorder) = current() {
        let mut state = recorder.edit_store();
        let hard = Limits::HARD_RECORDS;
        let turn = recorder.turn();
        let key = if state.data.external.len() >= hard && !state.data.external.contains_key(&turn) {
            state.data.external.pop_last();
            usize::MAX
        } else {
            turn
        };
        let count = state.data.external.entry(key).or_default();
        *count = count.saturating_add(1);
        state.mark();
    }
}
/// The one-time model- and user-visible notice for the first mutation in
/// this session that file checkpoints could not capture; `None` afterwards
/// and while every mutation is captured.
pub(crate) fn take_uncaptured_notice() -> Option<String> {
    let recorder = current()?;
    let mut state = recorder.store.0.lock().unwrap_or_else(|e| e.into_inner());
    let UncapturedNotice::Pending(reason) = state.notice else {
        return None;
    };
    state.notice = UncapturedNotice::Shown;
    Some(format!(
        "\n\nNote: this change is not captured by /rewind file checkpoints because {}. /rewind cannot restore files for this turn; further uncaptured changes in this session are not reported again.",
        reason.describe()
    ))
}
pub(crate) fn published() {
    if let Some(recorder) = current() {
        let mut state = recorder.edit_store();
        state.data.mutations = state.data.mutations.wrapping_add(1);
        state.mark();
    }
}

fn blob_root(session: &str) -> PathBuf {
    super::storage::tool_output_dir(session).join("checkpoints")
}
// Include orphaned preimages from interrupted preparations in the physical
// budget. Reloading a session must not reset its on-disk storage ceiling.
fn existing_blobs(root: &Path) -> anyhow::Result<BTreeMap<String, usize>> {
    let binding = crate::paths::WorkspaceBinding::capture(root)?;
    binding.validate_private_root()?;
    let directory = binding.open_dir_relative(Path::new(""))?;
    let mut blobs = BTreeMap::new();
    let mut total = 0usize;
    for (index, entry) in directory.read_dir(".")?.enumerate() {
        anyhow::ensure!(
            index < Limits::HARD_RECORDS,
            "checkpoint directory entry limit"
        );
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid checkpoint name"))?;
        let hash = name
            .strip_suffix(".bin")
            .filter(|hash| valid_digest(hash))
            .ok_or_else(|| anyhow::anyhow!("invalid checkpoint name"))?;
        let metadata = directory.symlink_metadata(name)?;
        anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "checkpoint entry is not regular"
        );
        let file = binding.open_regular_relative(Path::new(name))?;
        crate::fs::validate_private_file(&file)?;
        let size = usize::try_from(file.metadata()?.len())?;
        total = total
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("checkpoint byte limit"))?;
        // Blobs written under earlier (larger) limits still count.
        anyhow::ensure!(
            size <= Limits::HARD_FILE_BYTES && total <= Limits::HARD_TOTAL_BYTES,
            "checkpoint byte limit"
        );
        blobs.insert(hash.into(), size);
    }
    binding.validate_private_root()?;
    Ok(blobs)
}

fn read_blob(root: PathBuf, hash: &str) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(valid_digest(hash), "invalid checkpoint digest");
    let binding = crate::paths::WorkspaceBinding::capture(&root)?;
    binding.validate_private_root()?;
    let mut file = binding.open_regular_relative(Path::new(&format!("{hash}.bin")))?;
    crate::fs::validate_private_file(&file)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(Limits::HARD_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= Limits::HARD_FILE_BYTES && digest(&bytes) == hash,
        "checkpoint blob changed"
    );
    crate::fs::validate_private_file(&file)?;
    binding.validate_private_root()?;
    Ok(bytes)
}
/// Held before CAS, then committed immediately after publication, before any optional await.
pub(crate) struct Pending {
    recorder: Recorder,
    record: Record,
    recorded_index: Option<usize>,
}
/// Preimage bytes with their precomputed lowercase SHA-256 hex.
pub(crate) struct Preimage {
    bytes: Arc<[u8]>,
    hash: String,
}
impl Preimage {
    /// Takes shared bytes so a caller that also keeps the preimage for a diff
    /// preview does not hold a second copy.
    pub(crate) fn new(bytes: impl Into<Arc<[u8]>>, digest: &crate::fs::ContentDigest) -> Self {
        Self {
            bytes: bytes.into(),
            hash: digest.hex(),
        }
    }
}
/// Runs the filesystem work (blob create with durable fsyncs) on the blocking
/// pool. The task-local recorder is captured here and moved in by value.
pub(crate) async fn prepare(
    workspace: &Arc<crate::paths::WorkspaceBinding>,
    path: &Path,
    before: Option<Preimage>,
    read_allowed: bool,
) -> Option<Pending> {
    let recorder = current()?;
    let workspace = Arc::clone(workspace);
    let path = path.to_path_buf();
    let task = crate::agent::runner::spawn_blocking_scoped({
        let recorder = recorder.clone();
        move || {
            prepare_with(
                recorder,
                &workspace,
                &path,
                before.as_ref().map(|p| (&*p.bytes, p.hash.as_str())),
                read_allowed,
            )
        }
    });
    match task.await {
        Ok(pending) => pending,
        Err(_) => {
            let mut state = recorder.edit_store();
            skip(&mut state, recorder.turn(), SkipReason::Storage);
            state.mark();
            None
        }
    }
}
#[cfg(test)]
fn prepare_sync(
    workspace: &crate::paths::WorkspaceBinding,
    path: &Path,
    before: Option<&[u8]>,
    read_allowed: bool,
) -> Option<Pending> {
    let recorder = current()?;
    let hash = before.map(digest);
    prepare_with(
        recorder,
        workspace,
        path,
        before.zip(hash.as_deref()),
        read_allowed,
    )
}
fn prepare_with(
    recorder: Recorder,
    workspace: &crate::paths::WorkspaceBinding,
    path: &Path,
    before: Option<(&[u8], &str)>,
    read_allowed: bool,
) -> Option<Pending> {
    let mut state = recorder.edit_store();
    if !FILE_RESTORE_SUPPORTED {
        skip(&mut state, recorder.turn(), SkipReason::Platform);
        state.mark();
        return None;
    }
    let limits = state.limits();
    let mut reason = SkipReason::Storage;
    let make = (|| -> anyhow::Result<Record> {
        if !read_allowed {
            reason = SkipReason::ReadPolicy;
            anyhow::bail!("checkpoint read policy");
        }
        if state.data.records.len() >= limits.records {
            reason = SkipReason::Records(limits.records);
            anyhow::bail!("checkpoint record limit");
        }
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::Normal(name) => normalized.push(name),
                std::path::Component::CurDir => {}
                _ => anyhow::bail!("checkpoint path is not contained"),
            }
        }
        let path = normalized
            .to_str()
            .filter(|s| s.len() <= 4096 && relative_path(Path::new(s)))
            .ok_or_else(|| anyhow::anyhow!("checkpoint path is not contained UTF-8"))?;
        let hash = before.map(|(_, hash)| hash.to_owned());
        if let Some((bytes, hash)) = before {
            if bytes.len() > limits.file_bytes {
                reason = SkipReason::FileSize(limits.file_bytes);
                anyhow::bail!("checkpoint file limit");
            }
            if !state.data.blobs.contains_key(hash) {
                if state.data.blobs.len() >= limits.records {
                    reason = SkipReason::Records(limits.records);
                    anyhow::bail!("checkpoint blob limit");
                }
                if state
                    .data
                    .blobs
                    .values()
                    .sum::<usize>()
                    .saturating_add(bytes.len())
                    > limits.total_bytes
                {
                    reason = SkipReason::TotalBytes(limits.total_bytes);
                    anyhow::bail!("checkpoint session byte limit");
                }
                if recorder.ephemeral {
                    state.memory.insert(hash.to_owned(), bytes.to_vec());
                } else {
                    #[cfg(test)]
                    let root = recorder
                        .blob_root
                        .clone()
                        .unwrap_or_else(|| blob_root(&recorder.session));
                    #[cfg(not(test))]
                    let root = blob_root(&recorder.session);
                    // The directory is scanned once per store and root; afterwards
                    // `data.blobs` is the authoritative inventory (every create
                    // inserts into it). A create failure clears the marker so the
                    // next call rescans the physical directory.
                    if state.scanned.as_deref() != Some(root.as_path()) {
                        crate::paths::ensure_private_directory(&root)?;
                        #[cfg(test)]
                        {
                            state.scans += 1;
                        }
                        let existing = existing_blobs(&root)?;
                        if !(existing.contains_key(hash)
                            || (existing.len() < limits.records
                                && existing.values().sum::<usize>().saturating_add(bytes.len())
                                    <= limits.total_bytes))
                        {
                            reason = SkipReason::TotalBytes(limits.total_bytes);
                            anyhow::bail!("physical checkpoint byte limit");
                        }
                        let before_len = state.data.blobs.len();
                        state.data.blobs.extend(existing);
                        if state.data.blobs.len() != before_len {
                            state.mark();
                        }
                        state.scanned = Some(root.clone());
                    }
                    if !state.data.blobs.contains_key(hash) {
                        match crate::fs::private_atomic_create_sync(
                            &root.join(format!("{hash}.bin")),
                            bytes,
                        ) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                state.scanned = None;
                                anyhow::ensure!(
                                    read_blob(root, hash)? == bytes,
                                    "checkpoint blob mismatch"
                                );
                            }
                            Err(e) => {
                                state.scanned = None;
                                return Err(e.into());
                            }
                        }
                    }
                }
                state.data.blobs.insert(hash.to_owned(), bytes.len());
                state.mark();
            }
        }
        Ok(Record {
            session: recorder.session.clone(),
            turn: recorder.turn(),
            workspace: workspace
                .compatibility_fingerprint()
                .map_err(anyhow::Error::msg)?,
            path: path.into(),
            before: hash,
            after: String::new(),
            retired: false,
        })
    })();
    match make {
        Ok(record) => {
            drop(state);
            Some(Pending {
                recorder,
                record,
                recorded_index: None,
            })
        }
        Err(_) => {
            skip(&mut state, recorder.turn(), reason);
            state.mark();
            None
        }
    }
}
impl Pending {
    pub(crate) fn committed(&mut self, after: &crate::fs::ContentDigest, after_len: usize) {
        self.record.after = after.hex();
        let mut state = self.recorder.edit_store();
        let limits = state.limits();
        let reason = if state.data.records.len() >= limits.records {
            Some(SkipReason::Records(limits.records))
        } else if after_len > limits.file_bytes {
            Some(SkipReason::FileSize(limits.file_bytes))
        } else {
            None
        };
        if let Some(reason) = reason {
            skip(&mut state, self.record.turn, reason);
            state.mark();
            return;
        }
        self.recorded_index = Some(state.data.records.len());
        state.data.records.push(self.record.clone());
        state.mark();
    }
    pub(crate) fn formatted(&self, after: Option<&str>) {
        let mut state = self.recorder.edit_store();
        let mut changed = false;
        if let Some(record) = self
            .recorded_index
            .and_then(|index| state.data.records.get_mut(index))
        {
            // Missing authorized final bytes leaves the original posthash; restore safely conflicts.
            if let Some(after) = after {
                let after = digest(after.as_bytes());
                if record.after != after {
                    record.after = after;
                    changed = true;
                }
            }
        }
        if changed {
            state.mark();
        }
    }
}

fn skip(state: &mut State, turn: usize, reason: SkipReason) {
    state.data.skip_reason = Some(reason.describe());
    if matches!(state.notice, UncapturedNotice::None) {
        state.notice = UncapturedNotice::Pending(reason);
    }
    let key = if state.data.skipped.len() >= state.limits().records
        && !state.data.skipped.contains_key(&turn)
    {
        state.data.skipped.pop_last();
        usize::MAX
    } else {
        turn
    };
    let count = state.data.skipped.entry(key).or_default();
    *count = count.saturating_add(1);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agent::tools::{EditArgs, ReadArgs, ReadTracker, WriteArgs};
    use rig::tool::Tool;

    /// The historical defaults, small enough to exhaust in a test.
    const SMALL: Limits = Limits {
        file_bytes: 1024 * 1024,
        total_bytes: 16 * 1024 * 1024,
        records: 512,
    };

    async fn overwrite(workspace: &Arc<crate::paths::WorkspaceBinding>, path: &str, text: &str) {
        let tracker = ReadTracker::new(true);
        crate::agent::tools::read::ReadTool::new_with_tracker(
            None,
            None,
            None,
            100,
            tracker.clone(),
        )
        .with_workspace(workspace.root())
        .call(ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: path.into(),
            offset: None,
            limit: None,
        })
        .await
        .unwrap();
        crate::agent::tools::write::WriteTool::new_with_tracker(None, None, None, tracker)
            .with_workspace_binding(workspace.clone())
            .with_diff_options(crate::agent::tools::mutation_diff::DiffOptions {
                context: 0,
                max_lines: 0,
            })
            .call(WriteArgs {
                path: path.into(),
                content: text.into(),
                overwrite: true,
            })
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn rewind35_actual_write_edit_chain_and_creation_restore_exact_files_after_failure() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-native");
        std::fs::write(root.path().join("old.txt"), "original α\r\n").unwrap();
        std::fs::write(root.path().join("unrelated"), "operator").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        let failed:Result<(),&str>=scope(Some(store.recorder("session",0,true)),async {
            overwrite(&workspace,"old.txt","middle🙂\n").await;
            let edit=crate::agent::tools::edit::EditTool::new(None,None).with_workspace(root.path());
            edit.call(serde_json::from_value::<EditArgs>(serde_json::json!({"path":"old.txt","block":"<<<<<<< SEARCH\nmiddle🙂\n=======\nfinal\n>>>>>>> REPLACE"})).unwrap()).await.unwrap();
            crate::agent::tools::write::WriteTool::new(None,None,None).with_workspace(root.path())
                .call(WriteArgs{path:"new.txt".into(),content:"created".into(),overwrite:false}).await.unwrap();
            Err("caller stopped after committed effects")
        }).await;
        assert!(failed.is_err());
        assert_eq!(
            std::fs::read_to_string(root.path().join("old.txt")).unwrap(),
            "final\n"
        );
        assert!(store.summary_from("session", 0).contains("2 files"));
        assert_eq!(store.restore("session", 0, &workspace).unwrap(), 2);
        assert_eq!(
            std::fs::read(root.path().join("old.txt")).unwrap(),
            "original α\r\n".as_bytes()
        );
        assert!(!root.path().join("new.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.path().join("unrelated")).unwrap(),
            "operator"
        );
        assert_eq!(
            store.restore("session", 0, &workspace).unwrap(),
            0,
            "retired files are not applied twice"
        );
    }
    #[tokio::test]
    async fn uncaptured_mutations_warn_once_and_rewind_summary_names_the_reason() {
        let root = crate::tests::OwnedTestDirectory::new("rewind-limit-notice");
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        store.set_limits_for_test(Limits {
            file_bytes: 1024,
            total_bytes: 4096,
            records: 2,
        });
        let outputs = scope(Some(store.recorder("session", 0, true)), async {
            let mut outputs = Vec::new();
            for index in 0..4 {
                outputs.push(
                    crate::agent::tools::write::WriteTool::new(None, None, None)
                        .with_workspace_binding(workspace.clone())
                        .call(WriteArgs {
                            path: format!("new-{index}.txt"),
                            content: "created".into(),
                            overwrite: false,
                        })
                        .await
                        .unwrap(),
                );
            }
            outputs
        })
        .await;
        assert!(!outputs[0].contains("not captured"), "{}", outputs[0]);
        assert!(!outputs[1].contains("not captured"), "{}", outputs[1]);
        assert!(
            outputs[2].contains("not captured by /rewind file checkpoints")
                && outputs[2].contains("2-mutation checkpoint limit"),
            "{}",
            outputs[2]
        );
        assert!(!outputs[3].contains("not captured"), "warned only once");
        let summary = store.summary_from("session", 0);
        assert!(
            summary.contains("2 edits not restorable (the session reached the 2-mutation"),
            "{summary}"
        );

        // An oversized preimage is reported with the per-file limit.
        std::fs::write(root.path().join("big.txt"), "x".repeat(64)).unwrap();
        let sized = FileCheckpoints::default();
        sized.set_limits_for_test(Limits {
            file_bytes: 16,
            total_bytes: 4096,
            records: 64,
        });
        let edited = scope(Some(sized.recorder("session", 0, true)), async {
            crate::agent::tools::edit::EditTool::new(None, None)
                .with_workspace(root.path())
                .call(
                    serde_json::from_value::<EditArgs>(serde_json::json!({
                        "path": "big.txt",
                        "block": format!("<<<<<<< SEARCH\n{}\n=======\nsmall\n>>>>>>> REPLACE", "x".repeat(64))
                    }))
                    .unwrap(),
                )
                .await
                .unwrap()
        })
        .await;
        assert!(edited.contains("16-byte checkpoint limit"), "{edited}");
        assert!(
            sized
                .summary_from("session", 0)
                .contains("1 edit not restorable (the file is larger than the 16-byte")
        );
    }

    #[test]
    fn limits_resolve_defaults_follow_edit_limit_and_clamp() {
        assert_eq!(
            Limits::resolve(None, None, None, None),
            Limits {
                file_bytes: Limits::DEFAULT_FILE_BYTES,
                total_bytes: Limits::DEFAULT_TOTAL_BYTES,
                records: Limits::DEFAULT_RECORDS,
            }
        );
        assert_eq!(
            Limits::resolve(None, None, None, Some(5 * 1024 * 1024)).file_bytes,
            5 * 1024 * 1024
        );
        let explicit = Limits::resolve(Some(10), Some(0), Some(u64::MAX), Some(1 << 30));
        assert_eq!(explicit.file_bytes, 10);
        assert_eq!(explicit.total_bytes, 1);
        assert_eq!(explicit.records, Limits::HARD_RECORDS);
        let parsed: crate::config::types::FileCheckpointsConfig =
            toml::from_str("max_records = 4096\nmax_total_bytes = 1000").unwrap();
        assert_eq!(parsed.max_records, Some(4096));
        assert!(
            toml::from_str::<crate::config::types::FileCheckpointsConfig>("max_files = 1").is_err()
        );
    }

    #[tokio::test]
    async fn rewind_restores_exact_utf16_preimage_after_edit() {
        use crate::agent::tools::text_encoding::{TextEncoding, encode};
        let root = crate::tests::OwnedTestDirectory::new("rewind-utf16");
        let original = encode("alpha\r\nbeta\r\n", TextEncoding::Utf16Le);
        std::fs::write(root.path().join("script.ps1"), &original).unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        scope(Some(store.recorder("session", 0, true)), async {
            crate::agent::tools::edit::EditTool::new(None, None)
                .with_workspace(root.path())
                .call(
                    serde_json::from_value::<EditArgs>(serde_json::json!({
                        "path": "script.ps1",
                        "block": "<<<<<<< SEARCH\nbeta\n=======\ngamma\n>>>>>>> REPLACE"
                    }))
                    .unwrap(),
                )
                .await
                .unwrap();
        })
        .await;
        assert_eq!(
            std::fs::read(root.path().join("script.ps1")).unwrap(),
            encode("alpha\r\ngamma\r\n", TextEncoding::Utf16Le)
        );
        assert_eq!(store.restore("session", 0, &workspace).unwrap(), 1);
        assert_eq!(
            std::fs::read(root.path().join("script.ps1")).unwrap(),
            original
        );
    }

    #[tokio::test]
    async fn rewind_restores_exact_notebook_preimage_after_notebook_edit() {
        let root = crate::tests::OwnedTestDirectory::new("rewind-notebook");
        // Jupyter-style bytes (indent 1, trailing newline) must come back exactly.
        let original = "{\n \"cells\": [\n  {\n   \"cell_type\": \"code\",\n   \"execution_count\": 3,\n   \"id\": \"c1\",\n   \"metadata\": {},\n   \"outputs\": [],\n   \"source\": [\n    \"print(1)\"\n   ]\n  }\n ],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n";
        std::fs::write(root.path().join("book.ipynb"), original).unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        scope(Some(store.recorder("session", 0, true)), async {
            crate::agent::tools::notebook::NotebookTool::new(
                None,
                None,
                workspace.clone(),
                ReadTracker::new(true),
                None,
                crate::agent::tools::mutation_diff::DiffOptions::default(),
            )
            .call(
                serde_json::from_value(serde_json::json!({
                    "path": "book.ipynb", "mode": "replace", "cell_id": "c1", "source": "print(2)"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        })
        .await;
        assert_ne!(
            std::fs::read_to_string(root.path().join("book.ipynb")).unwrap(),
            original
        );
        let summary = store.summary_from("session", 0);
        assert!(summary.contains("1 files"), "{summary}");
        assert!(summary.contains("book.ipynb"), "{summary}");
        assert!(!summary.contains("unavailable"), "{summary}");
        assert_eq!(store.restore("session", 0, &workspace).unwrap(), 1);
        assert_eq!(
            std::fs::read(root.path().join("book.ipynb")).unwrap(),
            original.as_bytes()
        );
    }
    #[tokio::test]
    async fn rewind35_checks_all_postimages_before_any_restore_and_preserves_editor_changes() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-conflict");
        for path in ["a", "z"] {
            std::fs::write(root.path().join(path), "old").unwrap();
        }
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        scope(Some(store.recorder("session", 4, true)), async {
            overwrite(&workspace, "a", "new").await;
            overwrite(&workspace, "z", "new").await;
        })
        .await;
        std::fs::write(root.path().join("z"), "editor").unwrap();
        let error = store.restore("session", 4, &workspace).unwrap_err();
        assert!(error.to_string().contains("changed since checkpoint"));
        assert_eq!(
            std::fs::read_to_string(root.path().join("a")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("z")).unwrap(),
            "editor"
        );
        // A symlink replacement is never followed to undo a different file.
        std::fs::remove_file(root.path().join("z")).unwrap();
        std::os::unix::fs::symlink("a", root.path().join("z")).unwrap();
        assert!(store.restore("session", 4, &workspace).is_err());
        assert_eq!(
            std::fs::read_to_string(root.path().join("a")).unwrap(),
            "new"
        );
    }
    #[tokio::test]
    async fn rewind35_private_saved_reload_restores_but_import_fork_and_corrupt_blob_do_not() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-storage");
        let _env = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().join("config").into_os_string()),
            ),
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().join("data").into_os_string()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().join("state").into_os_string()),
            ),
            (
                "MINI_AGENT_CACHE_DIR",
                Some(root.path().join("cache").into_os_string()),
            ),
        ]);
        let work = root.path().join("workspace");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("file"), "private before").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&work).unwrap());
        let mut session = crate::session::Session::new("openrouter", "test", 1000, "");
        session.working_dir = work.to_string_lossy().as_ref().into();
        session.add_message(crate::session::MessageRole::User, "change file");
        scope(
            Some(session.file_checkpoints.recorder(&session.id, 0, false)),
            overwrite(&workspace, "file", "after"),
        )
        .await;
        super::super::storage::save_session(&session).unwrap();
        let raw = serde_json::to_string(&session.file_checkpoints).unwrap();
        let imported: FileCheckpoints = serde_json::from_str(&raw).unwrap();
        assert!(
            imported
                .restore(&session.id, 0, &workspace)
                .unwrap_err()
                .to_string()
                .contains("imported")
        );
        let fork = super::super::lock::fork_session(&session).unwrap();
        assert!(fork.file_checkpoints.is_empty());
        let loaded = super::super::storage::load_session_exact(&session.id)
            .unwrap()
            .unwrap();
        let hash = digest(b"private before");
        let path = blob_root(&session.id).join(format!("{hash}.bin"));
        assert_eq!(std::fs::read(&path).unwrap(), b"private before");
        std::fs::write(&path, b"tampered").unwrap();
        assert!(
            loaded
                .file_checkpoints
                .restore(&loaded.id, 0, &workspace)
                .unwrap_err()
                .to_string()
                .contains("blob changed")
        );
        assert_eq!(std::fs::read_to_string(work.join("file")).unwrap(), "after");
        std::fs::write(&path, b"private before").unwrap();
        assert_eq!(
            loaded
                .file_checkpoints
                .restore(&loaded.id, 0, &workspace)
                .unwrap(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(work.join("file")).unwrap(),
            "private before"
        );
        crate::session::lock::release_session(&session.id);
    }
    #[tokio::test]
    async fn rewind35_read_policy_limits_and_replaced_workspace_fail_closed() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-bounds");
        let work = root.path().join("workspace");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("file"), "old").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&work).unwrap());
        let denied = FileCheckpoints::default();
        scope(Some(denied.recorder("session", 0, true)), async {
            assert!(prepare_sync(&workspace, Path::new("file"), Some(b"old"), false).is_none());
        })
        .await;
        assert!(
            denied
                .restore("session", 0, &workspace)
                .unwrap_err()
                .to_string()
                .contains("no restorable checkpoint")
        );
        let large = vec![b'x'; SMALL.file_bytes + 1];
        let bounded = FileCheckpoints::default();
        bounded.set_limits_for_test(SMALL);
        scope(Some(bounded.recorder("session", 0, true)), async {
            assert!(prepare_sync(&workspace, Path::new("file"), Some(&large), true).is_none());
        })
        .await;
        assert!(bounded.restore("session", 0, &workspace).is_err());
        let store = FileCheckpoints::default();
        scope(
            Some(store.recorder("session", 0, true)),
            overwrite(&workspace, "file", "new"),
        )
        .await;
        std::fs::rename(&work, root.path().join("old-workspace")).unwrap();
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("file"), "new").unwrap();
        assert!(store.restore("session", 0, &workspace).is_err());
        assert_eq!(std::fs::read_to_string(work.join("file")).unwrap(), "new");
        assert_eq!(
            std::fs::read_to_string(root.path().join("old-workspace/file")).unwrap(),
            "new"
        );
    }
    #[tokio::test]
    async fn rewind35_actual_sdk_dispatch_keeps_private_checkpoint_without_display_diff() {
        use futures::StreamExt;
        use rig::{
            agent::AgentBuilder,
            streaming::StreamingChat,
            test_utils::{MockCompletionModel, MockStreamEvent},
        };
        let root = crate::tests::OwnedTestDirectory::new("rewind35-sdk");
        std::fs::write(root.path().join("file"), "PRIVATE_PREIMAGE").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let tracker = ReadTracker::new(true);
        crate::agent::tools::read::ReadTool::new_with_tracker(
            None,
            None,
            None,
            100,
            tracker.clone(),
        )
        .with_workspace(root.path())
        .call(ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: "file".into(),
            offset: None,
            limit: None,
        })
        .await
        .unwrap();
        let write =
            crate::agent::tools::write::WriteTool::new_with_tracker(None, None, None, tracker)
                .with_workspace(root.path())
                .with_diff_options(crate::agent::tools::mutation_diff::DiffOptions {
                    context: 0,
                    max_lines: 0,
                });
        let tools = crate::agent::tools::concurrency::bind(
            crate::agent::tools::memoize::definitions(vec![Box::new(write)]),
        );
        let model = MockCompletionModel::from_stream_turns(vec![
            vec![
                MockStreamEvent::tool_call(
                    "write-current",
                    "write",
                    serde_json::json!({"path":"file","content":"actual published","overwrite":true}),
                ),
                MockStreamEvent::final_response_with_default_usage(),
            ],
            vec![
                MockStreamEvent::text("done"),
                MockStreamEvent::final_response_with_default_usage(),
            ],
        ]);
        let agent = AgentBuilder::new(model).tools(tools).build();
        let session = crate::session::Session::new("openrouter", "test", 1000, "");
        let pending = crate::ui::state::PendingMainTurn::capture(&session, "edit");
        let store = session.file_checkpoints.clone();
        let recorder = store.recorder("session", 0, true);
        let captured_before_rebase = recorder.clone();
        recorder.rebase_turn(1); // Owned SessionStart context precedes this user.
        scope(Some(captured_before_rebase), async {
            #[cfg(feature = "hooks")]
            inserted_context(1); // UserPromptSubmit adds a second System row.
            let mut stream = agent
                .stream_chat("edit", Vec::<rig::completion::Message>::new())
                .max_turns(2)
                .await;
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        })
        .await;
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "actual published"
        );
        assert!(
            pending.has_progress(&session, "", &[]),
            "a committed file is progress even before any transcript event is consumed"
        );
        let user_index = if cfg!(feature = "hooks") { 2 } else { 1 };
        assert_eq!(store.restore("session", user_index, &workspace).unwrap(), 1);
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "PRIVATE_PREIMAGE"
        );
    }
    #[tokio::test]
    async fn rewind35_actual_steering_ack_anchors_later_write_and_refuses_stale_or_cancelled_turn()
    {
        use crate::agent::runner::{AgentWorkScope, spawn_agent_paused_in_scope};
        use crate::{
            event::AgentEvent,
            session::{MessageRole, Session},
        };
        use futures::FutureExt;
        use rig::{
            agent::AgentBuilder,
            test_utils::{MockCompletionModel, MockStreamEvent},
        };
        for case in 0..4 {
            let root = crate::tests::OwnedTestDirectory::new("rewind35-steering");
            let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
            let mut session = Session::new("openrouter", "test", 1000, "");
            session.add_message(MessageRole::User, "original");
            let recorder = session.file_checkpoints.recorder(&session.id, 0, true);
            let model = MockCompletionModel::from_stream_turns(vec![
                vec![
                    MockStreamEvent::tool_call(
                        "before",
                        "write",
                        serde_json::json!({"path":"before","content":"original turn"}),
                    ),
                    MockStreamEvent::final_response_with_default_usage(),
                ],
                vec![
                    MockStreamEvent::tool_call(
                        "after",
                        "write",
                        serde_json::json!({"path":"after","content":"steered turn"}),
                    ),
                    MockStreamEvent::final_response_with_default_usage(),
                ],
                vec![
                    MockStreamEvent::text("done"),
                    MockStreamEvent::final_response_with_default_usage(),
                ],
            ]);
            let write = crate::agent::tools::write::WriteTool::new_with_tracker(
                None,
                None,
                None,
                ReadTracker::new(true),
            )
            .with_workspace_binding(workspace.clone());
            let agent = AgentBuilder::new(model.clone())
                .tool(write)
                .default_max_turns(3)
                .build();
            let work = AgentWorkScope::new();
            let paused = scope(Some(recorder.clone()), async {
                spawn_agent_paused_in_scope(
                    agent,
                    "original".into(),
                    Vec::new().into(),
                    crate::retry::RetryConfig::default(),
                    None,
                    #[cfg(feature = "skills")]
                    None,
                    #[cfg(feature = "hooks")]
                    None,
                    None,
                    work.clone(),
                )
            })
            .await;
            let cancellation = paused.cancellation_handle();
            let mut runner = paused.start();
            runner.steering.enable();
            runner.steering.submit("steering user").unwrap();
            let result = std::panic::AssertUnwindSafe(async {
                let (messages, checkpoint) =
                    tokio::time::timeout(std::time::Duration::from_secs(3), async {
                        loop {
                            match runner.event_rx.recv().await.expect("owned consumed event") {
                                AgentEvent::SteerConsumed {
                                    messages,
                                    checkpoint,
                                } => break (messages, checkpoint.expect("captured recorder")),
                                AgentEvent::Error { message, .. } => panic!("{message}"),
                                _ => {}
                            }
                        }
                    })
                    .await
                    .expect("SDK reaches steering boundary");
                assert_eq!(
                    messages,
                    vec![rig::completion::Message::user("steering user")]
                );
                assert_eq!(
                    std::fs::read_to_string(root.path().join("before")).unwrap(),
                    "original turn"
                );
                // A live, deliberately held acknowledgement cannot be passed by
                // queueing the next HTTP or by executing its actual native tool.
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(30), async {
                        while let Some(event) = runner.event_rx.recv().await {
                            assert!(!matches!(
                                event,
                                AgentEvent::Done { .. } | AgentEvent::Error { .. }
                            ));
                        }
                    })
                    .await
                    .is_err()
                );
                assert_eq!(model.requests().len(), 1);
                assert!(!root.path().join("after").exists());
                session.add_message(MessageRole::Assistant, "settled original segment");
                let steer_index = session.messages.len();
                session.add_message(MessageRole::User, "steering user");
                let duplicate = checkpoint.clone();
                match case {
                    0 => {
                        checkpoint.acknowledge(&session, steer_index).unwrap();
                        assert!(duplicate.acknowledge(&session, 0).is_err());
                    }
                    1 => {
                        let foreign = Session::new("openrouter", "test", 1000, "");
                        assert!(checkpoint.acknowledge(&foreign, 0).is_err());
                        drop(duplicate);
                    }
                    2 => {
                        drop(checkpoint);
                        drop(duplicate);
                    }
                    _ => {
                        cancellation.cancel();
                        drop(checkpoint);
                        drop(duplicate);
                    }
                }
                let mut done = false;
                while let Some(event) = runner.event_rx.recv().await {
                    done |= matches!(event, AgentEvent::Done { .. });
                }
                if case == 0 {
                    assert!(done);
                    assert_eq!(recorder.turn(), steer_index);
                    assert_eq!(model.requests().len(), 3);
                    assert_eq!(
                        std::fs::read_to_string(root.path().join("after")).unwrap(),
                        "steered turn"
                    );
                    assert_eq!(
                        session
                            .file_checkpoints
                            .restore(&session.id, steer_index, &workspace)
                            .unwrap(),
                        1
                    );
                    assert!(!root.path().join("after").exists());
                    assert_eq!(
                        std::fs::read_to_string(root.path().join("before")).unwrap(),
                        "original turn"
                    );
                } else {
                    assert!(!done);
                    assert_eq!(model.requests().len(), 1);
                    assert!(!root.path().join("after").exists());
                    assert_eq!(recorder.turn(), 0);
                }
            })
            .catch_unwind();
            let result = tokio::time::timeout(std::time::Duration::from_secs(5), result).await;
            cancellation.cancel();
            runner.abort_handle.abort();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while runner.event_rx.recv().await.is_some() {}
                work.wait_idle().await;
            })
            .await
            .expect("all owned work retires before fixture deletion");
            match result {
                Ok(Ok(())) => {}
                Ok(Err(panic)) => std::panic::resume_unwind(panic),
                Err(error) => panic!("{error}"),
            }
        }
    }

    #[tokio::test]
    async fn rewind35_actual_compaction_remaps_kept_turn_without_restoring_pruned_edits() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-compaction");
        for path in ["old-turn", "kept-turn"] {
            std::fs::write(root.path().join(path), "original").unwrap();
        }
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let mut session = crate::session::Session::new("openrouter", "test", 1000, "");
        for content in ["oldest", "pruned", "kept"] {
            session.add_message(crate::session::MessageRole::User, content);
            let index = session.messages.len() - 1;
            if content != "oldest" {
                scope(
                    Some(session.file_checkpoints.recorder(&session.id, index, true)),
                    async {
                        overwrite(
                            &workspace,
                            if content == "pruned" {
                                "old-turn"
                            } else {
                                "kept-turn"
                            },
                            "modified",
                        )
                        .await;
                    },
                )
                .await;
            }
            session.add_message(crate::session::MessageRole::Assistant, "done");
        }
        session.compress("summary".into(), 4, 0);
        assert_eq!(session.messages[1].content, "kept");
        assert_eq!(
            session
                .file_checkpoints
                .restore(&session.id, 1, &workspace)
                .unwrap(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("old-turn")).unwrap(),
            "modified"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("kept-turn")).unwrap(),
            "original"
        );
    }
    #[tokio::test]
    async fn rewind35_orphaned_preimages_keep_physical_budget_and_private_links_fail_closed() {
        let root = crate::tests::OwnedTestDirectory::new("rewind35-orphans");
        let blobs = root.path().join("blobs");
        crate::paths::ensure_private_directory(&blobs).unwrap();
        for value in 0..16u8 {
            let bytes = vec![value; SMALL.file_bytes];
            let name = digest(&bytes);
            crate::fs::private_atomic_create_sync(&blobs.join(format!("{name}.bin")), &bytes)
                .unwrap();
        }
        let workspace = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
        let store = FileCheckpoints::default();
        store.set_limits_for_test(SMALL);
        let mut recorder = store.recorder("session", 1, false);
        recorder.blob_root = Some(blobs.clone());
        scope(Some(recorder), async {
            assert!(
                prepare_sync(&workspace, Path::new("file"), Some(b"one extra byte"), true)
                    .is_none()
            );
        })
        .await;
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 16);
        assert!(store.restore("session", 1, &workspace).is_err());
        let links = root.path().join("links");
        crate::paths::ensure_private_directory(&links).unwrap();
        let name = format!("{}.bin", digest(b"secret"));
        crate::fs::private_atomic_create_sync(&links.join(&name), b"secret").unwrap();
        std::fs::hard_link(links.join(&name), root.path().join("alias")).unwrap();
        assert!(
            existing_blobs(&links).is_err(),
            "hardlink metadata cannot become private checkpoint storage"
        );
    }

    #[tokio::test]
    async fn perf_prepare_scans_blob_directory_once_and_syncs_off_the_caller() {
        let root = crate::tests::OwnedTestDirectory::new("perf-prepare-scan");
        let blobs = root.path().join("blobs");
        crate::paths::ensure_private_directory(&blobs).unwrap();
        let orphan = vec![9u8; 16];
        crate::fs::private_atomic_create_sync(
            &blobs.join(format!("{}.bin", digest(&orphan))),
            &orphan,
        )
        .unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        let mut recorder = store.recorder("session", 1, false);
        recorder.blob_root = Some(blobs.clone());
        let syncs_before = crate::fs::DURABLE_SYNCS.with(|count| count.get());
        scope(Some(recorder), async {
            for value in 0..5u8 {
                let bytes = vec![value; 32];
                let digest = crate::fs::ContentDigest::of(&bytes);
                let pending = prepare(
                    &workspace,
                    Path::new("file"),
                    Some(Preimage::new(bytes, &digest)),
                    true,
                )
                .await;
                assert!(pending.is_some());
            }
            // A repeated preimage is already inventoried: no scan, no write.
            let bytes = vec![0u8; 32];
            let digest = crate::fs::ContentDigest::of(&bytes);
            assert!(
                prepare(
                    &workspace,
                    Path::new("file"),
                    Some(Preimage::new(bytes, &digest)),
                    true
                )
                .await
                .is_some()
            );
        })
        .await;
        assert_eq!(
            crate::fs::DURABLE_SYNCS.with(|count| count.get()),
            syncs_before,
            "durable fsyncs must run on the blocking pool, not the caller"
        );
        let state = store.0.lock().unwrap();
        assert_eq!(state.scans, 1, "blob directory scanned once per store");
        assert_eq!(state.data.blobs.len(), 6, "orphan merged plus five new");
        drop(state);
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 6);
    }
    #[tokio::test]
    async fn nvnkx47_compaction_reclaims_retired_records_and_blob_files() {
        let root = crate::tests::OwnedTestDirectory::new("nvnkx47-reclaim");
        let blobs = root.path().join("blobs");
        crate::paths::ensure_private_directory(&blobs).unwrap();
        for path in ["a", "b", "c", "d"] {
            std::fs::write(root.path().join(path), format!("old-{path}")).unwrap();
        }
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        store.set_limits_for_test(Limits {
            file_bytes: 1024,
            total_bytes: 1024 * 1024,
            records: 2,
        });
        let mut recorder = store.recorder("session", 1, false);
        recorder.blob_root = Some(blobs.clone());
        scope(Some(recorder.clone()), async {
            overwrite(&workspace, "a", "new").await;
            overwrite(&workspace, "b", "new").await;
        })
        .await;
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 2);
        store.compact_prefix(5);
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 0);
        assert!(store.0.lock().unwrap().data.records.is_empty());
        scope(Some(recorder), async {
            overwrite(&workspace, "c", "new").await;
            overwrite(&workspace, "d", "new").await;
        })
        .await;
        let state = store.0.lock().unwrap();
        assert_eq!(state.data.records.len(), 2);
        assert!(state.data.skipped.is_empty(), "no capture was skipped");
        drop(state);
        assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 2);
    }
    #[tokio::test]
    async fn nvnkx48_partial_rewind_restores_unchanged_files_and_names_the_drifted_one() {
        let root = crate::tests::OwnedTestDirectory::new("nvnkx48-partial");
        for path in ["a", "z"] {
            std::fs::write(root.path().join(path), "old").unwrap();
        }
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        scope(Some(store.recorder("session", 4, true)), async {
            overwrite(&workspace, "a", "new").await;
            overwrite(&workspace, "z", "new").await;
        })
        .await;
        std::fs::write(root.path().join("z"), "formatter").unwrap();
        assert!(store.restore("session", 4, &workspace).is_err());
        let report = store.restore_unchanged("session", 4, &workspace).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.left, vec!["z".to_string()]);
        assert_eq!(
            std::fs::read_to_string(root.path().join("a")).unwrap(),
            "old"
        );
        assert_eq!(std::fs::read(root.path().join("z")).unwrap(), b"formatter");
    }
    #[tokio::test]
    async fn nvnkx48_partial_rewind_proceeds_past_uncaptured_edits() {
        let root = crate::tests::OwnedTestDirectory::new("nvnkx48-uncaptured");
        std::fs::write(root.path().join("a"), "old").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root.path()).unwrap());
        let store = FileCheckpoints::default();
        scope(Some(store.recorder("session", 4, true)), async {
            overwrite(&workspace, "a", "new").await;
            skipped_git();
        })
        .await;
        assert!(store.restore("session", 4, &workspace).is_err());
        let report = store.restore_unchanged("session", 4, &workspace).unwrap();
        assert_eq!((report.restored, report.uncaptured), (1, 1));
        assert_eq!(
            std::fs::read_to_string(root.path().join("a")).unwrap(),
            "old"
        );
    }
    #[tokio::test]
    async fn nvnkx49_external_mutations_are_flagged_in_the_rewind_summary() {
        let store = FileCheckpoints::default();
        assert!(
            !store
                .summary_from("session", 1)
                .contains("shell or git commands")
        );
        scope(Some(store.recorder("session", 3, true)), async {
            external_mutation();
        })
        .await;
        assert!(
            store
                .summary_from("session", 2)
                .contains("shell or git commands also ran in this range")
        );
        assert!(!store.summary_from("session", 4).contains("shell or git"));
        store.compact_prefix(2);
        assert!(store.summary_from("session", 1).contains("shell or git"));
        let reloaded: FileCheckpoints =
            serde_json::from_value(serde_json::to_value(&store).unwrap()).unwrap();
        assert!(reloaded.summary_from("session", 1).contains("shell or git"));
    }
    #[test]
    fn nvnkx57_platform_skip_reason_is_readable() {
        assert!(SkipReason::Platform.describe().contains("not supported"));
    }
    #[test]
    fn nvnkx140_rewind_restores_what_a_shell_turn_edited_created_and_deleted() {
        let root = crate::tests::OwnedTestDirectory::new("nvnkx140-turn");
        let store_dir = crate::tests::OwnedTestDirectory::new("nvnkx140-turn-store");
        let dir = store_dir.path().join("snapshots");
        let ws = root.path();
        std::fs::write(ws.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir(ws.join("ignored")).unwrap();
        std::fs::write(ws.join("edited.txt"), "before\n").unwrap();
        std::fs::write(ws.join("deleted.txt"), "doomed\n").unwrap();
        std::fs::write(ws.join("ignored/cache"), "cache\n").unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(ws).unwrap();
        let checkpoints = FileCheckpoints::default();
        let caps = super::super::workspace_snapshots::Caps::DEFAULT;
        // The turn's first shell command: snapshot, then the command runs.
        assert!(
            checkpoints
                .capture_workspace_with(5, ws, &dir, caps)
                .is_none()
        );
        assert!(
            checkpoints
                .capture_workspace_with(5, ws, &dir, caps)
                .is_none()
        );
        std::fs::write(ws.join("edited.txt"), "sed -i was here\n").unwrap();
        std::fs::remove_file(ws.join("deleted.txt")).unwrap();
        std::fs::write(ws.join("created.txt"), "codegen\n").unwrap();
        std::fs::write(ws.join("ignored/cache"), "rebuilt\n").unwrap();

        let summary = checkpoints.workspace_summary_with(5, ws, &dir);
        assert!(summary.contains("2 to restore, 1 to delete"), "{summary}");
        let report = checkpoints
            .restore_workspace_with(5, &binding, &dir)
            .unwrap();
        assert_eq!(
            report,
            WorkspaceReport {
                changed: 3,
                snapshot_turn: 5
            }
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("edited.txt")).unwrap(),
            "before\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("deleted.txt")).unwrap(),
            "doomed\n"
        );
        assert!(!ws.join("created.txt").exists());
        assert_eq!(
            std::fs::read_to_string(ws.join("ignored/cache")).unwrap(),
            "rebuilt\n"
        );
        // A later index (after every snapshot) has nothing to restore.
        assert!(
            checkpoints
                .restore_workspace_with(6, &binding, &dir)
                .is_err()
        );
        // The inventory survives a save and reload and is shifted by compaction.
        let reloaded: FileCheckpoints =
            serde_json::from_value(serde_json::to_value(&checkpoints).unwrap()).unwrap();
        assert!(reloaded.workspace_from(5).is_some());
        checkpoints.compact_prefix(3);
        assert!(checkpoints.workspace_from(3).is_some());
        assert!(
            checkpoints
                .workspace_from(0)
                .is_some_and(|(turn, _)| turn == 3)
        );
        checkpoints.retire_from(0);
        assert!(checkpoints.workspace_from(0).is_none());
    }

    #[test]
    fn nvnkx140_an_oversized_workspace_is_refused_not_partially_restored() {
        let root = crate::tests::OwnedTestDirectory::new("nvnkx140-refuse");
        let store_dir = crate::tests::OwnedTestDirectory::new("nvnkx140-refuse-store");
        let dir = store_dir.path().join("snapshots");
        for n in 0..4 {
            std::fs::write(root.path().join(format!("f{n}")), "x").unwrap();
        }
        let binding = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
        let checkpoints = FileCheckpoints::default();
        let tight = super::super::workspace_snapshots::Caps {
            files: 2,
            ..super::super::workspace_snapshots::Caps::DEFAULT
        };
        let reason = checkpoints
            .capture_workspace_with(1, root.path(), &dir, tight)
            .expect("refused");
        assert!(reason.contains("more than 2 files"), "{reason}");
        std::fs::write(root.path().join("f0"), "changed").unwrap();
        let error = checkpoints
            .restore_workspace_with(1, &binding, &dir)
            .unwrap_err()
            .to_string();
        assert!(error.contains("snapshot unavailable"), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("f0")).unwrap(),
            "changed"
        );
        assert!(
            checkpoints
                .workspace_summary_with(1, root.path(), &dir)
                .starts_with("unavailable")
        );
    }

    #[test]
    fn nvnkx140_workspace_snapshot_setting_parses_auto_and_booleans() {
        use crate::config::types::{
            FileCheckpointsConfig, WorkspaceSnapshotsName, WorkspaceSnapshotsSetting as S,
        };
        for (text, expected) in [
            (
                "workspace_snapshots = 'auto'",
                S::Named(WorkspaceSnapshotsName::Auto),
            ),
            ("workspace_snapshots = true", S::Flag(true)),
            ("workspace_snapshots = false", S::Flag(false)),
        ] {
            let parsed: FileCheckpointsConfig = toml::from_str(text).unwrap();
            assert_eq!(parsed.workspace_snapshots, Some(expected), "{text}");
        }
        assert!(toml::from_str::<FileCheckpointsConfig>("workspace_snapshots = 'maybe'").is_err());
    }
}

#[cfg(test)]
mod retired_checkpoint_reason_tests {
    use super::*;

    #[test]
    fn rewind_drops_the_retired_skip_reason() {
        let checkpoints = FileCheckpoints::default();
        {
            let mut state = checkpoints.edit();
            skip(&mut state, 1, SkipReason::ReadPolicy);
            skip(&mut state, 2, SkipReason::FileSize(12345));
        }
        checkpoints.retire_from(2);
        let summary = checkpoints.summary_from("session", 1);
        assert!(summary.contains("1 edit not restorable"), "{summary}");
        assert!(
            !summary.contains("12345-byte"),
            "the only surviving unavailable edit was READ-denied, but the summary names a retired size failure: {summary}"
        );
    }

    /// A background job keeps its launch row across compaction: the row moves
    /// with the kept rows, or onto the summary when it was summarized away
    /// (mini-agent-nvnkx.176).
    #[cfg(feature = "subagents")]
    #[test]
    fn compaction_shifts_the_launch_row_of_live_background_recorders() {
        let store = FileCheckpoints::default();
        let owner = crate::session::background_observation::ObservationOwner::new();
        let (kept, _kept_life) = owner.admit().unwrap();
        let (gone, _gone_life) = owner.admit().unwrap();
        let kept = store.recorder("s", 12, false).for_background(kept);
        let gone = store.recorder("s", 3, false).for_background(gone);
        store.compact_prefix(10);
        assert_eq!(kept.turn(), 3, "row 12 follows the 10 summarized rows");
        assert_eq!(
            gone.turn(),
            0,
            "a summarized launch row sits at the summary"
        );
        store.uncompact_prefix(10);
        assert_eq!(kept.turn(), 12);
    }

    /// A workspace snapshot taken in a summarized turn is dropped, not shifted:
    /// computing its new index underflowed (mini-agent-mcdkc).
    #[test]
    fn compaction_drops_workspace_snapshots_older_than_the_kept_rows() {
        let store = FileCheckpoints::default();
        let snapshot = || WorkspaceRef {
            manifest: None,
            refused: None,
        };
        for turn in [1, 5, 8] {
            store.edit().data.workspace.insert(turn, snapshot());
        }
        store.compact_prefix(5);
        let turns: Vec<usize> = store.edit().data.workspace.keys().copied().collect();
        assert_eq!(turns, [1, 4], "rows 5 and 8 follow the summary row");
    }
}

#[cfg(test)]
mod journal_delta_tests {
    use super::*;

    fn digest_of(text: &str) -> String {
        digest(text.as_bytes())
    }

    #[test]
    fn a_journaled_turn_delta_merges_into_the_older_snapshot_inventory() {
        let before = digest_of("old");
        let after = digest_of("new");
        let mut data = Data::default();
        data.blobs.insert(before.clone(), 3);
        data.blobs.insert(after.clone(), 3);
        data.records.push(Record {
            session: "s".into(),
            turn: 4,
            workspace: [7; 32],
            path: "src/a.rs".into(),
            before: Some(before),
            after,
            retired: false,
        });
        data.mutations = 3;
        let live = FileCheckpoints(Arc::new(Mutex::new(State {
            data,
            trusted: true,
            memory: BTreeMap::new(),
            scanned: None,
            notice: UncapturedNotice::None,
            #[cfg(test)]
            limits: None,
            #[cfg(test)]
            scans: 0,
            #[cfg(feature = "subagents")]
            observation: Default::default(),
            #[cfg(feature = "subagents")]
            background_turns: Vec::new(),
        })));
        // An older turn's record is outside the delta.
        let delta = live.journal_delta(4);
        assert_eq!(delta["records"].as_array().unwrap().len(), 1);
        assert_eq!(
            live.journal_delta(5)["records"].as_array().unwrap().len(),
            0
        );
        // The snapshot on disk predates the turn: its inventory is empty.
        let snapshot = FileCheckpoints::default();
        assert!(snapshot.is_empty());
        snapshot.apply_journal_delta(&delta).unwrap();
        assert!(!snapshot.is_empty());
        assert_eq!(snapshot.revision(), 3);
        // Replaying twice adds nothing; a corrupt delta changes nothing.
        snapshot.apply_journal_delta(&delta).unwrap();
        assert_eq!(
            snapshot.journal_delta(0)["records"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let mut bad = delta.clone();
        bad["records"][0]["after"] = "not-a-digest".into();
        assert!(snapshot.apply_journal_delta(&bad).is_err());
        assert_eq!(
            snapshot.journal_delta(0)["records"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[cfg(all(test, windows))]
mod windows_workspace_restore_tests {
    use super::*;

    #[test]
    fn rb4w2_workspace_restore_is_enabled_and_round_trips_through_the_store() {
        assert!(WORKSPACE_RESTORE_SUPPORTED);
        let root = crate::tests::OwnedTestDirectory::new("rb4w2-turn");
        let store_dir = crate::tests::OwnedTestDirectory::new("rb4w2-turn-store");
        let dir = store_dir.path().join("snapshots");
        let ws = root.path();
        std::fs::write(ws.join("edited.txt"), "before\n").unwrap();
        std::fs::write(ws.join("deleted.txt"), "doomed\n").unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(ws).unwrap();
        let checkpoints = FileCheckpoints::default();
        let caps = super::super::workspace_snapshots::Caps::DEFAULT;
        assert!(
            checkpoints
                .capture_workspace_with(5, ws, &dir, caps)
                .is_none()
        );
        std::fs::write(ws.join("edited.txt"), "shell\n").unwrap();
        std::fs::remove_file(ws.join("deleted.txt")).unwrap();
        std::fs::write(ws.join("created.txt"), "codegen\n").unwrap();
        let report = checkpoints
            .restore_workspace_with(5, &binding, &dir)
            .unwrap();
        assert_eq!(
            report,
            WorkspaceReport {
                changed: 3,
                snapshot_turn: 5
            }
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("edited.txt")).unwrap(),
            "before\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("deleted.txt")).unwrap(),
            "doomed\n"
        );
        assert!(!ws.join("created.txt").exists());
    }
}
