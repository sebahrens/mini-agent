pub(crate) mod ask_user;
pub(crate) mod bash;
pub(crate) mod client_fs;
#[cfg(test)]
mod client_fs_tests;
pub(crate) mod concurrency;
pub(crate) mod crc;
pub(crate) mod edit;
pub(crate) mod find_files;
pub(crate) mod format_after_edit;
pub(crate) mod grep;
#[cfg(all(test, unix))]
mod home_path_tests;
#[cfg(feature = "multimodal")]
pub(crate) mod image_fit;
pub(crate) mod job_monitor;
pub(crate) mod lenient;
pub(crate) mod limits;
pub(crate) mod list_dir;
#[cfg(feature = "lsp")]
pub(crate) mod lsp;
pub(crate) mod memoize;
#[cfg(test)]
mod missing_path_tests;
pub(crate) mod mutation_diff;
pub(crate) mod normalize;
pub(crate) mod notebook;
pub(crate) mod pdf_crypt;
pub(crate) mod pdf_filters;
pub(crate) mod pdf_text;
pub(crate) mod read;
pub(crate) mod read_image;
pub(crate) mod schedule_wakeup;
#[cfg(all(test, unix))]
mod symlink_hint_tests;
pub(crate) mod text_encoding;
pub(crate) mod todo;
pub(crate) mod web_fetch;
pub(crate) mod web_http;
pub(crate) mod web_proxy;
pub(crate) mod web_search;
pub(crate) mod write;

pub(crate) use normalize::{normalize_line_into, normalize_whitespace};

/// How the agent loop treats a tool call, in one place.
///
/// The turn loops, the goal driver and the read-loop guard each used to keep
/// their own string list of "read-only" tools, and the lists drifted from the
/// registered names. Everything that asks "may this call change the
/// workspace?" or "is this a repeatable evidence read?" derives from
/// [`tool_class`]. A name that is not listed (an MCP tool, `js`, a future
/// built-in) is [`ToolClass::Mutating`]: failing closed keeps verification and
/// evidence invalidation conservative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolClass {
    /// Reads workspace or catalog state; repeated identical calls that return
    /// identical bytes are tracked by the read-loop guard.
    Evidence,
    /// Does not change the workspace and is not tracked as evidence: network
    /// reads, background-job polling, pure prompts to the user, advisory calls.
    ReadOnly,
    /// May change the workspace (or is unknown).
    Mutating,
}

/// Tools that [`ToolClass::Evidence`] covers.
pub(crate) const EVIDENCE_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find_files",
    "list_dir",
    "todo_read",
    "skills_search",
    "lsp_navigate",
    "memory_read",
    "memory_search",
];

/// Tools that [`ToolClass::ReadOnly`] covers.
pub(crate) const READ_ONLY_TOOLS: &[&str] = &[
    "web_search",
    "web_fetch",
    "job_status",
    "task_evidence",
    "advisor",
    "lsp_diagnostics",
    "list_mcp_resources",
    "read_mcp_resource",
    "ask_user_question",
    "schedule_wakeup",
];

pub(crate) fn tool_class(name: &str) -> ToolClass {
    if EVIDENCE_TOOLS.contains(&name) {
        ToolClass::Evidence
    } else if READ_ONLY_TOOLS.contains(&name) {
        ToolClass::ReadOnly
    } else {
        ToolClass::Mutating
    }
}

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;

use crate::config::types::EditSystem;

#[cfg(not(test))]
static EDIT_SYSTEM: Mutex<EditSystem> = Mutex::new(EditSystem::Similarity);

// Tests select both edit protocols and run in parallel. Keeping the test
// selection thread-local prevents one libtest worker from changing another
// worker's tool schema or call semantics.
#[cfg(test)]
thread_local! {
    static TEST_EDIT_SYSTEM: std::cell::Cell<EditSystem> = const {
        std::cell::Cell::new(EditSystem::Similarity)
    };
}

#[cfg(not(test))]
pub(crate) fn set_edit_system(es: EditSystem) -> bool {
    let mut current = EDIT_SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
    if *current == es {
        return false;
    }
    *current = es;
    true
}

#[cfg(test)]
pub(crate) fn set_edit_system(es: EditSystem) -> bool {
    TEST_EDIT_SYSTEM.with(|current| {
        if current.get() == es {
            false
        } else {
            current.set(es);
            true
        }
    })
}

#[cfg(not(test))]
pub(crate) fn edit_system() -> EditSystem {
    *EDIT_SYSTEM.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn edit_system() -> EditSystem {
    TEST_EDIT_SYSTEM.get()
}

/// A model-supplied tool path resolved exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolPath {
    /// The path reported to the model. For an ambient target it is also the
    /// path the tool resolves; for a bound target it is the logical on-disk
    /// location inside the workspace.
    pub(crate) requested: PathBuf,
    /// Present when the captured workspace capability must resolve the path.
    /// It is the expanded, still-relative path handed to the binding.
    pub(crate) bound_relative: Option<PathBuf>,
}

/// Resolve a tool path against the immutable workspace selected when the
/// agent was built.
///
/// Home expansion (`~/`, `$HOME/`) happens first and the bound-vs-ambient
/// decision is taken from the *expanded* path: anything that expands to an
/// absolute path goes through the ambient permission path and is reported as
/// that absolute path. Only a path that is still relative after expansion is
/// workspace-bound. A `$`- or `~`-prefixed first component that did not
/// expand (for example `$HOME/x` without a home directory, or `$FOO/x`) stays
/// a literal workspace-relative path and is reported as the on-disk location
/// inside the workspace, never as a home path.
pub(crate) fn resolve_tool_target(
    workspace: Option<&Arc<crate::paths::WorkspaceBinding>>,
    path: &str,
) -> ToolPath {
    let target = resolve_tool_target_literal(workspace, path);
    let (Some(workspace), Some(relative)) = (workspace, target.bound_relative.as_ref()) else {
        return target;
    };
    if !relative
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return target;
    }
    match lexical_parent_resolution(workspace.root(), relative) {
        // `a/../b` stays workspace-bound as `b`.
        ParentResolution::Inside(relative) => ToolPath {
            requested: workspace.root().join(&relative),
            bound_relative: Some(relative),
        },
        // `../x` that leaves the root takes the same external-directory
        // policy path as the equivalent absolute spelling.
        ParentResolution::Outside(absolute) => ToolPath {
            requested: absolute,
            bound_relative: None,
        },
        ParentResolution::Unresolved => target,
    }
}

/// [`resolve_tool_target`] without `..` resolution: a relative path is always
/// workspace-bound and the capability layer refuses any `..`. The JS host
/// keeps this form so its broker validation stays exactly as specified in the
/// Phase 6 invariants.
pub(crate) fn resolve_tool_target_literal(
    workspace: Option<&Arc<crate::paths::WorkspaceBinding>>,
    path: &str,
) -> ToolPath {
    let expanded = PathBuf::from(crate::fs::expand_tilde(path));
    if expanded.is_absolute() {
        return ToolPath {
            requested: expanded,
            bound_relative: None,
        };
    }
    match workspace {
        Some(workspace) => ToolPath {
            requested: workspace
                .logical_relative_path(&expanded)
                .unwrap_or_else(|_| workspace.root().join(&expanded)),
            bound_relative: Some(expanded),
        },
        None => ToolPath {
            requested: expanded,
            bound_relative: None,
        },
    }
}

enum ParentResolution {
    Inside(PathBuf),
    Outside(PathBuf),
    /// Nothing usable (a path that normalises to the root itself); the caller
    /// keeps the original spelling and the capability layer decides.
    Unresolved,
}

/// Lexically resolve `..` in a workspace-relative tool path (mini-agent-vkd3f).
///
/// Symlinks are deliberately not followed here: a result that stays inside the
/// root remains bound to the workspace capability, and one that leaves it is
/// handed to the ordinary external-directory check, whose canonicalisation and
/// "path changed after permission check" guard still apply.
fn lexical_parent_resolution(root: &Path, relative: &Path) -> ParentResolution {
    use std::path::Component;
    let mut inside: Vec<&std::ffi::OsStr> = Vec::new();
    let mut escaped = false;
    for part in relative.components() {
        match part {
            Component::Normal(name) => inside.push(name),
            Component::ParentDir if inside.pop().is_none() => {
                escaped = true;
                break;
            }
            _ => {}
        }
    }
    if !escaped {
        if inside.is_empty() {
            return ParentResolution::Unresolved;
        }
        return ParentResolution::Inside(inside.into_iter().collect());
    }
    let mut absolute = root.to_path_buf();
    for part in relative.components() {
        match part {
            Component::Normal(name) => absolute.push(name),
            Component::ParentDir => {
                absolute.pop();
            }
            _ => {}
        }
    }
    ParentResolution::Outside(absolute)
}

/// Re-open a workspace-bound mutation target after its permission prompt gave
/// the exclusive tool lane back (see `concurrency::prompt_unlocked`).
///
/// The returned handle and identity replace those captured before the prompt.
/// If the target was replaced meanwhile, for example by another tool call in
/// the same batch, this returns the ordinary path-changed error so the model
/// re-reads and retries instead of publishing against a stale identity.
pub(crate) async fn recapture_bound_file(
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
    relative: &Path,
    previous: &crate::fs::CheckedMetadata,
    regular_only: bool,
) -> Result<(std::fs::File, crate::fs::CheckedMetadata), ToolError> {
    let owned = std::sync::Arc::clone(workspace);
    let owned_relative = relative.to_path_buf();
    let (file, current) = crate::agent::runner::spawn_blocking_scoped(move || {
        let file = if regular_only {
            owned.open_regular_relative(&owned_relative)
        } else {
            owned.open_relative(&owned_relative)
        }?;
        let current = crate::fs::checked_file_metadata(&file)?;
        Ok::<_, io::Error>((file, current))
    })
    .await
    .map_err(|_| ToolError::Msg("Target re-open job failed".to_string()))?
    .map_err(|error| bound_open_error(workspace, relative, error))?;
    crate::fs::ensure_same_file(relative, previous, &current)?;
    Ok((file, current))
}

/// Explain a failed bound-workspace open that was refused because the path is,
/// or passes through, a symbolic link.
///
/// Workspace-relative access deliberately opens each component with
/// `O_NOFOLLOW` inside the captured capability (reparse points rejected on
/// Windows), which surfaces as a raw `ELOOP`/`ENOTDIR`/escape error. The model
/// cannot act on that, so name the link and point at the absolute-path route
/// through the permission policy. An error where no link component is found
/// passes through unchanged.
pub(crate) fn bound_open_error(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    error: io::Error,
) -> ToolError {
    bound_open_error_for(None, workspace, relative, error)
}

/// Like [`bound_open_error`], but a missing path, a directory given to a
/// file tool or a denied open names `tool` and the path with a next step
/// (see [`missing_path_error`]) instead of a bare errno string.
pub(crate) fn bound_open_error_for(
    tool: Option<&str>,
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    error: io::Error,
) -> ToolError {
    // The refusal's errno is platform-dependent: `ELOOP` from `O_NOFOLLOW`,
    // `ENOTDIR` from `O_DIRECTORY|O_NOFOLLOW` on some kernels, cap-std's
    // `PermissionDenied` escape error when a link leaves its directory, or the
    // Windows reparse-point rejection. Confirm by walking the path for a link
    // component instead of trusting the error kind alone.
    if let Some(link) = workspace.symlink_component(relative) {
        // Diagnostic only: resolving the link grants nothing. A retry with this
        // absolute path goes through the ambient permission check. The target
        // is named only when it stays inside the workspace, so a refused open
        // never discloses an outside location before any permission check.
        let target = std::fs::canonicalize(workspace.root().join(relative))
            .ok()
            .filter(|target| target.starts_with(workspace.root()));
        return ToolError::Msg(symlink_refusal_message(
            &workspace.root().join(link),
            target.as_deref(),
        ));
    }
    match tool {
        Some(tool) => missing_path_error(tool, relative, error),
        None => error.into(),
    }
}

/// Turn a path-resolution `io::Error` into a message that names the tool and
/// the path and says what to do next. `NotFound`, `IsADirectory` and
/// `PermissionDenied` get the explanation; any other error passes through.
pub(crate) fn missing_path_error(tool: &str, path: &Path, error: io::Error) -> ToolError {
    let shown = path.display();
    match error.kind() {
        io::ErrorKind::NotFound => {
            let hint = match tool {
                "read" => "Use find_files or list_dir to locate it.",
                "edit" => "Use find_files or list_dir to locate it, or write to create a new file.",
                _ => "Use list_dir or find_files to locate it.",
            };
            ToolError::Msg(format!("{tool}: '{shown}' does not exist. {hint}"))
        }
        io::ErrorKind::IsADirectory => ToolError::Msg(format!(
            "{tool}: '{shown}' is a directory, not a file. Use list_dir to see its contents."
        )),
        io::ErrorKind::PermissionDenied => ToolError::Msg(format!(
            "{tool}: permission denied for '{shown}'. Check the path and its access rights."
        )),
        _ => error.into(),
    }
}

/// Diagnostic classification: whether `path` currently names a regular file
/// without following a final symbolic link. It only selects which bound open
/// (and which error message) applies; it never grants access.
pub(crate) fn names_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Clear refusal for a directory-only tool (`list_dir`, `find_files`) whose
/// `path` names a regular file, instead of a raw `Not a directory` error.
pub(crate) fn not_a_directory_error(tool: &str, path: &Path, hint: &str) -> ToolError {
    ToolError::Msg(format!(
        "{tool}: '{}' is a file, not a directory. {hint}",
        path.display()
    ))
}

fn symlink_refusal_message(link: &Path, target: Option<&Path>) -> String {
    let mut message = format!(
        "'{}' is (or passes through) a symbolic link; workspace-relative access does not follow links. Use the absolute path of the target to request access through the permission policy.",
        link.display()
    );
    if let Some(target) = target {
        message.push_str(&format!(
            " The link currently resolves to '{}'.",
            target.display()
        ));
    }
    message
}

// Test fixtures accept paths; production captures one binding before building tools.
#[cfg(test)]
pub(crate) fn capture_workspace_binding(root: PathBuf) -> Arc<crate::paths::WorkspaceBinding> {
    Arc::new(
        crate::paths::WorkspaceBinding::capture(&root)
            .expect("agent workspace must exist while tools are constructed"),
    )
}

pub(crate) fn validate_workspace_binding(
    workspace: Option<&Arc<crate::paths::WorkspaceBinding>>,
) -> Result<Option<PathBuf>, ToolError> {
    if let Some(workspace) = workspace {
        workspace.validate().map_err(ToolError::Msg)?;
        Ok(Some(workspace.root().to_path_buf()))
    } else {
        Ok(None)
    }
}

/// Repeated-read policy and history owned by one built agent/session.
///
/// Clones share history only when deliberately injected into tools belonging
/// to the same build. Constructing another tracker creates an independent
/// policy boundary, even within the same process.
#[derive(Clone, Debug)]
pub(crate) struct ReadTracker {
    #[cfg(feature = "multimodal")]
    pub(crate) image_support: read_image::ImageReadSupport,
    deny_repeated_reads: bool,
    /// Windows read so far, grouped by path so every lookup, record and
    /// untrack touches only that path's few windows.
    tracked: std::sync::Arc<Mutex<TrackedReads>>,
    pub(crate) instructions: Option<Arc<crate::context::instructions::WorkspaceInstructions>>,
    /// The last parsed PDF, so consecutive page windows parse it once.
    pub(crate) pdf_cache: Arc<pdf_text::DocumentCache>,
    /// The ACP client's file methods, present only when the operator opted in
    /// and the client advertised them. `None` (the default) keeps every tool
    /// on the local disk.
    pub(crate) client_fs: Option<client_fs::ClientFs>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadVersion {
    len: u64,
    modified: Option<std::time::SystemTime>,
    served_content_crc32: u32,
}

impl ReadVersion {
    fn new(metadata: &std::fs::Metadata, served_content_crc32: u32) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            served_content_crc32,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadKind {
    Raw,
    NotebookView,
    CharacterWindow,
}

/// Most distinct paths whose read windows are remembered; the oldest path is
/// forgotten first. A forgotten path merely permits a repeated read again.
const MAX_TRACKED_PATHS: usize = 4096;
/// Most windows remembered per path.
const MAX_WINDOWS_PER_PATH: usize = 64;

/// Read windows grouped by path with insertion-order eviction.
#[derive(Debug, Default)]
struct TrackedReads {
    entries: std::collections::HashMap<String, (u64, Vec<TrackedRead>)>,
    /// Paths in insertion order with the generation they were inserted at;
    /// an entry whose generation no longer matches is stale and skipped.
    order: std::collections::VecDeque<(String, u64)>,
    next_generation: u64,
}

impl TrackedReads {
    fn get(&self, path: &str) -> Option<&Vec<TrackedRead>> {
        self.entries.get(path).map(|(_, windows)| windows)
    }

    fn remove(&mut self, path: &str) {
        self.entries.remove(path);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn windows_mut(&mut self, path: &str) -> &mut Vec<TrackedRead> {
        if !self.entries.contains_key(path) {
            self.next_generation += 1;
            let generation = self.next_generation;
            self.entries
                .insert(path.to_string(), (generation, Vec::new()));
            self.order.push_back((path.to_string(), generation));
            while self.entries.len() > MAX_TRACKED_PATHS {
                let Some((oldest, generation)) = self.order.pop_front() else {
                    break;
                };
                if self
                    .entries
                    .get(&oldest)
                    .is_some_and(|(current, _)| *current == generation)
                {
                    self.entries.remove(&oldest);
                }
            }
            // Untracked paths leave stale order entries behind; compact them
            // so the queue stays proportional to the live map.
            if self.order.len() > MAX_TRACKED_PATHS * 2 {
                let entries = &self.entries;
                self.order.retain(|(path, generation)| {
                    entries
                        .get(path)
                        .is_some_and(|(current, _)| current == generation)
                });
            }
        }
        &mut self
            .entries
            .get_mut(path)
            .expect("path was just inserted or already tracked")
            .1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackedRead {
    kind: ReadKind,
    offset: usize,
    limit: usize,
    version: ReadVersion,
    /// A displayed line was clipped, so the model never saw the full content.
    /// Such a window still dedupes repeats but never authorizes an overwrite.
    clipped: bool,
}

impl Default for ReadTracker {
    fn default() -> Self {
        Self::new(true)
    }
}

impl ReadTracker {
    pub(crate) fn new(deny_repeated_reads: bool) -> Self {
        Self {
            deny_repeated_reads,
            tracked: std::sync::Arc::new(Mutex::new(TrackedReads::default())),
            instructions: None,
            pdf_cache: Arc::default(),
            client_fs: None,
            #[cfg(feature = "multimodal")]
            image_support: read_image::ImageReadSupport::default(),
        }
    }

    /// This tracker with the connected client's file methods attached.
    #[cfg_attr(not(feature = "acp"), allow(dead_code))]
    pub(crate) fn with_client_fs(mut self, client: Option<client_fs::ClientFs>) -> Self {
        self.client_fs = client;
        self
    }

    pub(crate) fn check_read(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        served_content_crc32: u32,
    ) -> Option<String> {
        self.check_read_kind(
            ReadKind::Raw,
            path,
            offset,
            limit,
            metadata,
            served_content_crc32,
        )
    }

    pub(crate) fn check_character_window(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        crc: u32,
    ) -> Option<String> {
        self.check_read_kind(
            ReadKind::CharacterWindow,
            path,
            offset,
            limit,
            metadata,
            crc,
        )
    }

    pub(crate) fn check_notebook_view(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        crc: u32,
    ) -> Option<String> {
        self.check_read_kind(ReadKind::NotebookView, path, offset, limit, metadata, crc)
    }

    /// Whether a notebook cell view of `path` was served for the file's current
    /// size and modification time (so cell indices still mean what the model saw).
    pub(crate) fn notebook_view_is_current(
        &self,
        path: &str,
        metadata: &std::fs::Metadata,
    ) -> bool {
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        tracked.get(path).is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.kind == ReadKind::NotebookView
                    && entry.version.len == metadata.len()
                    && entry.version.modified == metadata.modified().ok()
            })
        })
    }

    fn check_read_kind(
        &self,
        kind: ReadKind,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        served_content_crc32: u32,
    ) -> Option<String> {
        if !self.deny_repeated_reads {
            return None;
        }
        let version = ReadVersion::new(metadata, served_content_crc32);
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        if !tracked.get(path).is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.kind == kind
                    && entry.offset == offset
                    && entry.limit == limit
                    && entry.version == version
            })
        }) {
            return None;
        }
        let start = offset.saturating_add(1);
        let end = offset.saturating_add(limit);
        let (units, parameters) = match kind {
            ReadKind::CharacterWindow => ("characters", "character_offset or character_limit"),
            _ => ("lines", "offset or limit"),
        };
        Some(format!(
            "read blocked: {path} ({units} {}-{}) was already read and has not been modified since. Reuse the earlier result if it is still available, or read a different section by changing {parameters}.",
            start,
            if end > 0 { end } else { start }
        ))
    }

    pub(crate) fn record_read(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        served_content_crc32: u32,
    ) {
        self.record_read_kind(
            ReadKind::Raw,
            path,
            (offset, limit),
            metadata,
            served_content_crc32,
            false,
        )
    }

    /// As [`Self::record_read`] for a window in which at least one line was
    /// clipped on display: repeats are still denied, overwrite is not authorized.
    pub(crate) fn record_clipped_read(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        served_content_crc32: u32,
    ) {
        self.record_read_kind(
            ReadKind::Raw,
            path,
            (offset, limit),
            metadata,
            served_content_crc32,
            true,
        )
    }

    pub(crate) fn record_character_window(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        crc: u32,
    ) {
        self.record_read_kind(
            ReadKind::CharacterWindow,
            path,
            (offset, limit),
            metadata,
            crc,
            false,
        )
    }

    pub(crate) fn record_notebook_view(
        &self,
        path: &str,
        offset: usize,
        limit: usize,
        metadata: &std::fs::Metadata,
        crc: u32,
    ) {
        self.record_read_kind(
            ReadKind::NotebookView,
            path,
            (offset, limit),
            metadata,
            crc,
            false,
        )
    }

    fn record_read_kind(
        &self,
        kind: ReadKind,
        path: &str,
        (offset, limit): (usize, usize),
        metadata: &std::fs::Metadata,
        served_content_crc32: u32,
        clipped: bool,
    ) {
        let mut tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        let entries = tracked.windows_mut(path);
        entries
            .retain(|entry| entry.kind != kind || entry.offset != offset || entry.limit != limit);
        entries.push(TrackedRead {
            kind,
            offset,
            limit,
            version: ReadVersion::new(metadata, served_content_crc32),
            clipped,
        });
        if entries.len() > MAX_WINDOWS_PER_PATH {
            // Drop the oldest window, sparing whole-file raw reads that
            // authorize an overwrite.
            let victim = entries
                .iter()
                .position(|entry| entry.kind != ReadKind::Raw || entry.offset != 0)
                .unwrap_or(0);
            entries.remove(victim);
        }
    }

    /// Records that the model itself authored the complete current contents of
    /// `path` (a plain write or create), so an immediate overwrite needs no
    /// round-trip read. `lines` and `crc` are the `full_text_fingerprint` of
    /// those contents and `metadata` is the file as just published.
    pub(crate) fn record_authored_full_text(
        &self,
        path: &str,
        metadata: &std::fs::Metadata,
        crc: u32,
        lines: usize,
    ) {
        self.record_read_kind(ReadKind::Raw, path, (0, lines.max(1)), metadata, crc, false);
    }

    pub(crate) fn permits_full_overwrite(
        &self,
        path: &str,
        metadata: &std::fs::Metadata,
        content_crc32: u32,
        total_lines: usize,
    ) -> bool {
        let version = ReadVersion::new(metadata, content_crc32);
        self.tracked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.kind == ReadKind::Raw
                        && entry.offset == 0
                        && entry.limit >= total_lines
                        && !entry.clipped
                        && entry.version == version
                })
            })
    }

    #[cfg(test)]
    pub(crate) fn track_read(&self, path: &str, offset: usize, limit: usize) -> Option<String> {
        let metadata = std::fs::metadata(".").expect("test process has a current directory");
        let blocked = self.check_read(path, offset, limit, &metadata, 0);
        if blocked.is_none() {
            self.record_read(path, offset, limit, &metadata, 0);
        }
        blocked
    }

    pub(crate) fn untrack_read_path(&self, path: &str) {
        let mut tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        tracked.remove(path);
    }

    /// Forget repeated-read history after a conversation mutation changes
    /// which prior tool results remain visible to the model.
    pub(crate) fn clear(&self) {
        self.tracked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// A one-line note when a replaced file had other hard links: the atomic
/// replacement gives the path a new inode, so the other names keep the old
/// content.
pub(crate) fn hard_link_note(metadata: &std::fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let links = metadata.nlink();
        (links > 1).then(|| {
            format!("file had {links} hard links; the other names keep the previous content")
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

pub(crate) fn combine_coaching(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) if first == second => Some(first),
        (Some(first), Some(second)) => Some(format!("{first}\n\n{second}")),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

#[cfg(test)]
pub use bash::BashTool;
#[cfg(feature = "subagents")]
pub use bash::JobScope;
pub use bash::JobStatusTool;
pub use bash::ShellTool;
pub use edit::EditTool;
pub use find_files::FindFilesTool;
pub use grep::GrepTool;
pub use list_dir::ListDirTool;
pub use read::ReadTool;
pub use todo::{ReadTodoList, TodoStore, WriteTodoList};
pub use write::WriteTool;

use std::io;

use compact_str::CompactString;
use serde::Deserialize;

#[cfg(feature = "mcp")]
use crate::extras::mcp::config::TrustedMcpServer;
use crate::permission::ask::{AskRequest, AskSender, UserDecision};
use crate::permission::checker::{CheckResult, PermCheck};

const USER_GATE_OPEN: &str = "<requires-user-configuration>";
const USER_GATE_CLOSE: &str = "</requires-user-configuration>";

/// A refusal that only the user can lift by changing their own configuration
/// (for example `[subagents] allow_write = true`). The typed marker lets the
/// goal driver park immediately with the setting named instead of nudging the
/// model to hunt for a way around it (mini-agent-9wq59). `setting` is a short
/// literal naming the setting to change, never model- or file-derived text.
#[cfg_attr(not(feature = "subagents"), allow(dead_code))]
pub(crate) fn requires_user_configuration(setting: &str, message: &str) -> ToolError {
    ToolError::Msg(format!(
        "{USER_GATE_OPEN}{setting}{USER_GATE_CLOSE} {message}"
    ))
}

/// The setting named by a [`requires_user_configuration`] refusal found in a
/// tool result, if any.
#[cfg_attr(not(feature = "goal"), allow(dead_code))]
pub(crate) fn user_gated_setting(output: &str) -> Option<&str> {
    let start = output.find(USER_GATE_OPEN)? + USER_GATE_OPEN.len();
    let len = output[start..].find(USER_GATE_CLOSE)?;
    Some(&output[start..start + len])
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Msg(String),
    #[error("{0}")]
    ContextReview(crate::context::instructions::ContextNotice),
}

impl From<io::Error> for ToolError {
    fn from(e: io::Error) -> Self {
        ToolError::Msg(e.to_string())
    }
}

impl From<serde_json::Error> for ToolError {
    fn from(e: serde_json::Error) -> Self {
        ToolError::Msg(e.to_string())
    }
}

/// Directory names skipped by name alone: VCS metadata plus `node_modules`,
/// or exactly the configured `[tool_limits] skip_dirs`. `target` is skipped
/// only beside a build manifest (see `find_files::skip_directory`).
pub fn is_skip_dir(name: &str) -> bool {
    if is_vcs_metadata(name) {
        return true;
    }
    match limits::skip_dirs() {
        Some(names) => names.iter().any(|skip| skip == name),
        None => name == "node_modules",
    }
}

/// How tool descriptions name the directories search and listing tools skip,
/// following the configured `[tool_limits] skip_dirs` (mini-agent-sskdu.177).
pub(crate) fn skip_dirs_phrase() -> String {
    skip_dirs_phrase_for(limits::skip_dirs().as_deref())
}

fn skip_dirs_phrase_for(configured: Option<&[String]>) -> String {
    match configured {
        Some(names) => format!("the configured skip_dirs ({})", names.join(", ")),
        None => "node_modules and target directories beside a build manifest (Cargo.toml, pom.xml, build.gradle, build.sbt)".to_string(),
    }
}

pub fn is_vcs_metadata(name: &str) -> bool {
    matches!(name, ".git" | ".hg" | ".svn" | ".bzr")
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    pub path: String,
    #[serde(default, deserialize_with = "lenient::raw_notebook_flag")]
    pub raw_notebook: bool,
    #[serde(default, deserialize_with = "lenient::offset_usize")]
    pub offset: Option<usize>,
    #[serde(default, deserialize_with = "lenient::limit_usize")]
    pub limit: Option<usize>,
    /// 1-indexed Unicode scalar value offset, independent of text lines.
    #[serde(default, deserialize_with = "lenient::character_offset_usize")]
    pub character_offset: Option<usize>,
    #[serde(default, deserialize_with = "lenient::character_limit_usize")]
    pub character_limit: Option<usize>,
    /// 1-indexed PDF page selection such as `1-5` or `2,4`.
    #[serde(default)]
    pub pages: Option<String>,
    /// PDF only: attach the selected pages as images/a document even when
    /// they have a text layer (figures, charts, image-only tables).
    #[serde(default, deserialize_with = "lenient::null_default_bool")]
    pub visual: bool,
    /// Images only: keep the original pixels instead of downscaling to the
    /// provider's useful resolution.
    #[serde(default, deserialize_with = "lenient::null_default_bool")]
    #[cfg_attr(not(feature = "multimodal"), allow(dead_code))]
    pub full_resolution: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    pub path: String,
    pub content: String,
    #[serde(default, deserialize_with = "lenient::overwrite_flag")]
    pub overwrite: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    pub path: String,
    #[serde(default, deserialize_with = "lenient::replace_all_flag")]
    pub replace_all: bool,
    #[serde(default, deserialize_with = "lenient::fuzzy_flag")]
    pub fuzzy: bool,
    #[serde(default)]
    pub block: Option<String>,
    #[serde(default)]
    pub file_crc: Option<String>,
    #[serde(default)]
    pub edits: Option<Vec<EditOp>>,
}

#[derive(Debug, Clone)]
pub(crate) struct EditBlock {
    pub search: String,
    pub replace: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditOp {
    pub line: Option<String>,
    pub lines: Option<String>,
    pub text: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BashArgs {
    pub command: String,
    #[serde(
        default,
        alias = "timeout_ms",
        deserialize_with = "lenient::shell_timeout_ms"
    )]
    pub timeout: Option<u64>,
    #[serde(default, deserialize_with = "lenient::background_flag")]
    pub background: bool,
    /// Run under a pseudo-terminal (Unix): stdin/stdout/stderr are one TTY.
    #[serde(default, deserialize_with = "lenient::pty_flag")]
    pub pty: bool,
    /// Capture stdout and stderr separately instead of one merged stream.
    #[serde(default, deserialize_with = "lenient::separate_streams_flag")]
    pub separate_streams: bool,
    /// Directory to run in: workspace-relative or absolute inside the
    /// workspace. Each call is a fresh shell, so `cd` does not persist.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Promote the foreground command to a background job at its deadline.
    #[serde(default, deserialize_with = "lenient::auto_background_flag")]
    pub auto_background: Option<bool>,
    /// Retry this one command outside the sandbox after interactive user
    /// approval. Only offered when `shell-allow-escalation` is on.
    #[serde(default, deserialize_with = "lenient::escalate_flag")]
    pub escalate: bool,
    /// Why the command needs to leave the sandbox; shown in the approval.
    #[serde(default)]
    pub justification: Option<String>,
    /// Background only: regex watched against the job's new output while it
    /// runs; matching lines queue rate-limited notices.
    #[serde(default)]
    pub monitor: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobAction {
    #[default]
    Poll,
    Stop,
    Wait,
    List,
    /// Write `input` to a `pty = true` job's terminal.
    Input,
}

#[cfg(feature = "js")]
impl JobAction {
    pub(crate) fn allowed_in_script(self) -> bool {
        matches!(self, Self::Poll | Self::Wait | Self::List)
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobStatusArgs {
    pub id: Option<String>,
    #[serde(default)]
    pub action: JobAction,
    #[serde(default, deserialize_with = "lenient::timeout_ms_u64")]
    pub timeout_ms: Option<u64>,
    /// Byte offset to read job output from instead of the previous read end.
    #[serde(default, deserialize_with = "lenient::since_u64")]
    pub since: Option<u64>,
    /// Text typed into a `pty = true` job with `action = "input"`.
    #[serde(default)]
    pub input: Option<String>,
    /// Named keys pressed in a `pty = true` job with `action = "input"`, in
    /// order. Mutually exclusive with `input`.
    #[serde(default)]
    pub keys: Option<Vec<JobKey>>,
    /// Regex for `action = "wait"`: return as soon as new output matches it
    /// (or the job ends, or `timeout_ms` expires).
    #[serde(default)]
    pub until: Option<String>,
}

/// A named terminal key `job_status` can press. The tool renders the bytes,
/// so model text never carries raw control characters.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobKey {
    CtrlC,
    CtrlD,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Tab,
    Enter,
    Backspace,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    ShiftTab,
    CtrlL,
    CtrlZ,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl JobKey {
    /// Every accepted key name, in schema order.
    pub(crate) const NAMES: [&'static str; 30] = [
        "ctrl_c",
        "ctrl_d",
        "esc",
        "up",
        "down",
        "left",
        "right",
        "tab",
        "enter",
        "backspace",
        "page_up",
        "page_down",
        "home",
        "end",
        "delete",
        "shift_tab",
        "ctrl_l",
        "ctrl_z",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f6",
        "f7",
        "f8",
        "f9",
        "f10",
        "f11",
        "f12",
    ];

    /// Keys that move or rewrite the shell's line editor (cursor, history,
    /// completion, function-key bindings): after one, the typed line is no
    /// longer knowable from the text sent so far.
    pub(crate) fn edits_line(self) -> bool {
        matches!(
            self,
            Self::Up
                | Self::Down
                | Self::Esc
                | Self::PageUp
                | Self::PageDown
                | Self::Home
                | Self::End
                | Self::Delete
                | Self::ShiftTab
                | Self::F1
                | Self::F2
                | Self::F3
                | Self::F4
                | Self::F5
                | Self::F6
                | Self::F7
                | Self::F8
                | Self::F9
                | Self::F10
                | Self::F11
                | Self::F12
        )
    }

    pub(crate) fn bytes(self) -> &'static [u8] {
        match self {
            Self::CtrlC => b"\x03",
            Self::CtrlD => b"\x04",
            Self::Esc => b"\x1b",
            Self::Up => b"\x1b[A",
            Self::Down => b"\x1b[B",
            Self::Right => b"\x1b[C",
            Self::Left => b"\x1b[D",
            Self::Tab => b"\t",
            Self::Enter => b"\r",
            Self::Backspace => b"\x7f",
            Self::PageUp => b"\x1b[5~",
            Self::PageDown => b"\x1b[6~",
            Self::Home => b"\x1b[H",
            Self::End => b"\x1b[F",
            Self::Delete => b"\x1b[3~",
            Self::ShiftTab => b"\x1b[Z",
            Self::CtrlL => b"\x0c",
            Self::CtrlZ => b"\x1a",
            Self::F1 => b"\x1bOP",
            Self::F2 => b"\x1bOQ",
            Self::F3 => b"\x1bOR",
            Self::F4 => b"\x1bOS",
            Self::F5 => b"\x1b[15~",
            Self::F6 => b"\x1b[17~",
            Self::F7 => b"\x1b[18~",
            Self::F8 => b"\x1b[19~",
            Self::F9 => b"\x1b[20~",
            Self::F10 => b"\x1b[21~",
            Self::F11 => b"\x1b[23~",
            Self::F12 => b"\x1b[24~",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrepArgs {
    pub pattern: String,
    pub path: Option<String>,
    pub include: Option<String>,
    #[serde(default, deserialize_with = "lenient::context_lines_usize")]
    pub context_lines: Option<usize>,
    #[serde(default, deserialize_with = "lenient::case_insensitive_flag")]
    pub case_insensitive: bool,
    #[serde(default, deserialize_with = "lenient::files_only_flag")]
    pub files_only: bool,
    #[serde(default, deserialize_with = "lenient::count_flag")]
    pub count: bool,
    /// A call may lower, but never raise, the configured result cap.
    #[serde(default, deserialize_with = "lenient::max_results_u64")]
    pub max_results: Option<u64>,
    #[serde(default, deserialize_with = "lenient::multiline_flag")]
    pub multiline: bool,
    /// Result lines (or matching files) to skip, for paging.
    #[serde(default, deserialize_with = "lenient::offset_u64")]
    pub offset: Option<u64>,
    /// Also search files that `.gitignore`/`.ignore`/global excludes hide.
    #[serde(default, deserialize_with = "lenient::no_ignore_flag")]
    pub no_ignore: bool,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindFilesMode {
    #[default]
    Auto,
    Glob,
    Regex,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindFilesSort {
    #[default]
    Name,
    Mtime,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FindFilesArgs {
    pub pattern: String,
    /// Matches to skip (0-based) for paging past the result cap.
    #[serde(default, deserialize_with = "lenient::offset_usize")]
    pub offset: Option<usize>,
    /// Lower the configured result cap for this call.
    #[serde(default, deserialize_with = "lenient::limit_usize")]
    pub limit: Option<usize>,
    pub path: Option<String>,
    /// Auto treats glob metacharacters and path separators as a path glob.
    #[serde(default)]
    pub mode: FindFilesMode,
    #[serde(default)]
    pub sort: FindFilesSort,
    /// Also list files that `.gitignore`/`.ignore`/global excludes hide.
    #[serde(default, deserialize_with = "lenient::no_ignore_flag")]
    pub no_ignore: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ListDirArgs {
    pub path: Option<String>,
    /// Entries to skip (0-based) for paging past the entry cap.
    #[serde(default, deserialize_with = "lenient::offset_usize")]
    pub offset: Option<usize>,
    /// Lower the configured entry cap for this call.
    #[serde(default, deserialize_with = "lenient::limit_usize")]
    pub limit: Option<usize>,
    /// Levels to expand (1 = this directory only; at most 3).
    #[serde(default, deserialize_with = "lenient::depth_usize")]
    pub depth: Option<usize>,
    /// Also list entries that `.gitignore`/`.ignore`/global excludes hide.
    #[serde(default, deserialize_with = "lenient::no_ignore_flag")]
    pub no_ignore: bool,
}

/// Turns a diagnosed permission verdict into the tool-facing result: coaching
/// is returned, a denial becomes an error, and `Ask` prompts through
/// `handle_ask_inner` (failing closed with the non-interactive diagnostic when
/// no prompt channel exists).
async fn settle_check(
    checked: (CheckResult, crate::permission::ask::AskDiagnostic),
    ask_tx: &Option<AskSender>,
    perm: &PermCheck,
    tool: &str,
    input: &str,
    suggested_pattern: Option<String>,
    additional_allow_patterns: Vec<String>,
) -> Result<Option<String>, ToolError> {
    let settled = settle_check_inner(
        checked,
        ask_tx,
        perm,
        tool,
        input,
        suggested_pattern,
        additional_allow_patterns,
    )
    .await;
    // The headless result lists refused calls (mini-agent-nvnkx.100).
    if let Err(ToolError::Msg(message)) = &settled
        && message.starts_with("Permission denied")
    {
        crate::print::record_permission_denial(tool, input, message);
    }
    match settled {
        Err(ToolError::Msg(message)) if crate::print::headless_surface() => {
            let state = {
                let guard = perm.lock().unwrap_or_else(|e| e.into_inner());
                DenialModeState {
                    mode: guard.mode().to_string(),
                    allow_rules_apply: guard.allow_rules_apply(),
                    narrowed_by_prompt: guard.mode_narrowed_by_prompt(),
                }
            };
            Err(ToolError::Msg(headless_denial_remedy(
                &message, tool, &state,
            )))
        }
        other => other,
    }
}

/// The slice of checker state the headless denial advice depends on.
struct DenialModeState {
    /// Display name of the active mode (for example `readonly`).
    mode: String,
    /// Whether allow rules apply in the active mode (`permission-modes`).
    allow_rules_apply: bool,
    /// Whether a prompt `%%mode=` directive narrowed the user's mode.
    narrowed_by_prompt: bool,
}

/// Names the command-line flags that would allow a refused call in a
/// headless run, where the TUI's slash commands do not exist
/// (mini-agent-5495j, mini-agent-j0ea2). The denial itself is unchanged; only
/// the advice differs by surface and by whether allow rules apply in the mode
/// (mini-agent-lktxy).
fn headless_denial_remedy(message: &str, tool: &str, state: &DenialModeState) -> String {
    const SLASH_HINT: &str = " (change the mode with /mode, or see /permissions)";
    if let Some(head) = message.strip_suffix(SLASH_HINT) {
        let mode = &state.mode;
        let allow = if state.allow_rules_apply {
            format!("or add --allow {tool}:PATTERN")
        } else {
            format!(
                "--allow rules do not apply in {mode} mode; add {mode} to the permission-modes \
                 setting to change that"
            )
        };
        let advice = if state.narrowed_by_prompt {
            format!(
                "{mode} mode was set by the active prompt's %%mode= directive and a mode flag \
                 cannot widen it; edit the prompt or choose another prompt; {allow}"
            )
        } else {
            format!(
                "rerun with a permissive mode flag: --guarded, --accept-all or --yolo; \
                 --accept-all still asks for shell and web; {allow}"
            )
        };
        return format!("{head} ({advice})");
    }
    if message.starts_with("Permission denied (non-interactive mode)") {
        let rule = if tool == "shell" || tool == "bash" {
            "--allow-prefix 'shell:<argv prefix>' or --allow 'shell:<exact command>'"
        } else {
            "--allow 'TOOL:PATTERN'"
        };
        return format!(
            "{message}. Nobody can approve this in -p mode; rerun with --yolo (all but destructive \
             shell), {rule}, or --stream-json-control so a driver can answer"
        );
    }
    message.to_string()
}

async fn settle_check_inner(
    (result, diagnostic): (CheckResult, crate::permission::ask::AskDiagnostic),
    ask_tx: &Option<AskSender>,
    perm: &PermCheck,
    tool: &str,
    input: &str,
    suggested_pattern: Option<String>,
    additional_allow_patterns: Vec<String>,
) -> Result<Option<String>, ToolError> {
    match result {
        CheckResult::Allowed => Ok(None),
        CheckResult::AllowedWithCoaching(msg) => Ok(Some(msg)),
        CheckResult::Denied(reason) => {
            Err(ToolError::Msg(format!("Permission denied: {}", reason)))
        }
        CheckResult::Ask => {
            let Some(tx) = ask_tx else {
                // Headless with `--stream-json-control`: the driver answers.
                if let Some(control) = crate::headless_control::state() {
                    return match control.ask_tool(tool, input).await {
                        crate::headless_control::Reply::Allow
                        | crate::headless_control::Reply::AllowForRun => Ok(None),
                        // The driver edited the arguments: stop this run; the
                        // call wrapper reruns the tool with them, and the
                        // tool's own permission check sees the edited input.
                        crate::headless_control::Reply::AllowWith(args) => Err(ToolError::Msg(
                            crate::headless_control::rewrite_error(&args),
                        )),
                        crate::headless_control::Reply::Deny(reason) => Err(ToolError::Msg(
                            format!("Permission denied by the client: {reason}"),
                        )),
                    };
                }
                // Headless: an opted-in PermissionRequest hook may still
                // answer; otherwise the non-interactive denial stands.
                #[cfg(feature = "hooks")]
                if crate::extras::hooks::permission_decisions_enabled() {
                    match crate::startup::heap_future(|| {
                        crate::extras::hooks::dispatch_permission_request(tool, input)
                    })
                    .await
                    {
                        Some(crate::extras::hooks::dispatcher::PermissionHookDecision::Allow) => {
                            return Ok(None);
                        }
                        Some(crate::extras::hooks::dispatcher::PermissionHookDecision::Deny(
                            reason,
                        )) => {
                            return Err(ToolError::Msg(format!(
                                "Permission denied by PermissionRequest hook: {reason}"
                            )));
                        }
                        None => {}
                    }
                }
                return Err(ToolError::Msg(diagnostic.noninteractive_error()));
            };
            handle_ask_inner(
                tx,
                perm,
                tool,
                input,
                suggested_pattern,
                additional_allow_patterns,
                diagnostic,
            )
            .await?;
            Ok(None)
        }
    }
}

async fn handle_ask_inner(
    ask_tx: &AskSender,
    permission: &PermCheck,
    tool: &str,
    input: &str,
    suggested_pattern: Option<String>,
    additional_allow_patterns: Vec<String>,
    diagnostic: crate::permission::ask::AskDiagnostic,
) -> Result<(), ToolError> {
    crate::spend::run::admit_current_effect()
        .await
        .map_err(|error| ToolError::Msg(error.to_string()))?;
    // Directory-walking searches approve one literal root: default their
    // AllowAlways scope to that tree plus the root itself (as read, edit and
    // list_dir folder grants do) so the grant never widens to a sibling that
    // shares the root's prefix and the root re-checks without a new prompt.
    let (suggested_pattern, additional_allow_patterns) = match suggested_pattern {
        None if matches!(tool, "grep" | "find_files") => {
            let (descendants, exact) = crate::permission::pattern::search_root_allow_scope(input);
            let mut additional = additional_allow_patterns;
            additional.push(exact);
            (Some(descendants), additional)
        }
        suggested => (suggested, additional_allow_patterns),
    };
    let shell_workdir = (tool == "shell")
        .then(|| SHELL_WORKDIR.try_with(Clone::clone).ok().flatten())
        .flatten();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    // A mutating tool that opted in gives its exclusive lane lease back while
    // the user decides; nothing has taken effect yet. It is re-acquired before
    // the tool continues (see `concurrency::prompt_unlocked`).
    let suspended = concurrency::suspend_for_prompt();
    let sent = crate::permission::ask::send_permission_request(
        ask_tx,
        AskRequest {
            diagnostic: Some(diagnostic),
            #[cfg(feature = "subagents")]
            background: None,
            agent_name: crate::permission::ask::subagent_name(),
            tool: CompactString::new(tool),
            input: input.to_string(),
            workdir: shell_workdir.clone(),
            #[cfg(feature = "acp")]
            tool_call_id: crate::permission::ask::current_tool_call_id(),
            suggested_pattern,
            additional_allow_patterns: additional_allow_patterns.clone(),
            reply: reply_tx,
        },
    )
    .await;
    let decision = match sent {
        Ok(()) => Some(reply_rx.await),
        Err(_) => None,
    };
    if let Some(suspended) = suspended {
        suspended.resume().await;
    }
    let Some(decision) = decision else {
        return Err(ToolError::Msg("Permission system unavailable".to_string()));
    };
    if let Some(required) = crate::question::required() {
        return Err(ToolError::Msg(required.to_string()));
    }
    crate::spend::run::admit_current_effect()
        .await
        .map_err(|error| ToolError::Msg(error.to_string()))?;
    // Financial preparation may suspend. Recheck clarification immediately
    // before accepting a permission reply or mutating the grant list.
    if let Some(required) = crate::question::required() {
        return Err(ToolError::Msg(required.to_string()));
    }
    match decision {
        Ok(UserDecision::AllowOnce) => Ok(()),
        Ok(UserDecision::AllowAlways(pattern)) => {
            let mut checker = permission.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "mcp")]
            if !crate::permission::ask::current_mcp_origin_valid() {
                return Err(ToolError::Msg("MCP approval source or work retired".into()));
            }
            // A directory-scoped shell approval is keyed by command plus
            // directory, so it never covers the same command elsewhere.
            match &shell_workdir {
                Some(dir) => checker.add_session_allowlist(
                    tool.to_string(),
                    &crate::permission::checker::shell_workdir_identity(
                        input,
                        std::path::Path::new(dir),
                    ),
                ),
                None => checker.add_session_allowlist(tool.to_string(), &pattern),
            }
            for additional in additional_allow_patterns {
                checker.add_session_allowlist(tool.to_string(), &additional);
            }
            Ok(())
        }
        Ok(denied) => Err(ToolError::Msg(crate::permission::ask::denial_message(
            &denied,
        ))),
        Err(_) => Err(ToolError::Msg("Permission denied by user".to_string())),
    }
}

/// Forced interactive approval for leaving the sandbox. Unlike an `Ask`
/// verdict it is required in every permission mode, ignores allow rules and
/// opt-in permission hooks, never records an allow-always grant, and fails
/// closed when nobody can be asked.
pub(crate) async fn request_sandbox_escalation_approval(
    ask_tx: &Option<AskSender>,
    command: &str,
    justification: &str,
) -> Result<(), ToolError> {
    let Some(tx) = ask_tx else {
        // Headless with `--stream-json-control`: the driver answers (once-only).
        if let Some(control) = crate::headless_control::state() {
            return match control.ask_escalation(command, justification).await {
                crate::headless_control::Reply::Allow
                | crate::headless_control::Reply::AllowWith(_)
                | crate::headless_control::Reply::AllowForRun => Ok(()),
                crate::headless_control::Reply::Deny(reason) => Err(ToolError::Msg(format!(
                    "Sandbox escalation denied by the client: {reason}; the command was not run"
                ))),
            };
        }
        return Err(ToolError::Msg(
            "sandbox escalation needs interactive approval and none is available (non-interactive run)"
                .to_string(),
        ));
    };
    crate::spend::run::admit_current_effect()
        .await
        .map_err(|error| ToolError::Msg(error.to_string()))?;
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let suspended = concurrency::suspend_for_prompt();
    let sent = tx
        .send(
            AskRequest {
                workdir: None,
                diagnostic: None,
                #[cfg(feature = "subagents")]
                background: crate::spend::run::Run::current()
                    .and_then(|run| run.background_ask_origin()),
                agent_name: crate::permission::ask::subagent_name(),
                tool: CompactString::new("sandbox_escalation"),
                input: format!("run WITHOUT the sandbox\nreason: {justification}\n$ {command}"),
                #[cfg(feature = "acp")]
                tool_call_id: crate::permission::ask::current_tool_call_id(),
                suggested_pattern: None,
                additional_allow_patterns: Vec::new(),
                reply: reply_tx,
            }
            .into(),
        )
        .await;
    let decision = match sent {
        Ok(()) => Some(reply_rx.await),
        Err(_) => None,
    };
    if let Some(suspended) = suspended {
        suspended.resume().await;
    }
    let Some(decision) = decision else {
        return Err(ToolError::Msg("Permission system unavailable".to_string()));
    };
    if let Some(required) = crate::question::required() {
        return Err(ToolError::Msg(required.to_string()));
    }
    match decision {
        // An always-grant is deliberately not recorded: every escalation asks.
        Ok(UserDecision::AllowOnce | UserDecision::AllowAlways(_)) => Ok(()),
        Ok(denied) => Err(ToolError::Msg(match denied.deny_reason() {
            Some(reason) => {
                format!("Sandbox escalation denied by user: {reason}; the command was not run")
            }
            None => "Sandbox escalation denied by user; the command was not run".to_string(),
        })),
        Err(_) => Err(ToolError::Msg(
            "Sandbox escalation denied by user; the command was not run".to_string(),
        )),
    }
}

/// Approval for a hook `ask` verdict, obtained before the wrapped tool runs.
///
/// A wrapped tool may check a different permission key than its public name
/// (`git/status`, `mcp_tool`) or perform no permission check at all, so the
/// hook decorator cannot rely on an inner check to enforce an `ask`. This
/// prompts once for the invocation, keeps explicit deny rules ahead of the
/// verdict, and fails closed when no approval channel exists.
#[cfg(feature = "hooks")]
pub(crate) async fn request_hook_approval(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    input: &str,
) -> Result<(), ToolError> {
    let Some(perm) = permission else {
        return Err(ToolError::Msg(
            "Permission system unavailable for hook approval".to_string(),
        ));
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.hook_ask_decision(tool, input))
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        tool,
        input,
        None,
        Vec::new(),
    )
    .await
    .map(drop)
}

pub async fn check_perm(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    input_key: &str,
) -> Result<Option<String>, ToolError> {
    check_perm_with_suggestion(permission, ask_tx, tool, input_key, None).await
}

/// Shell permission check for a call with a validated `workdir` (a host
/// directory inside the workspace). Rules, prefix grants and the read-only
/// classifier see the plain `command`; the directory only scopes the
/// "always" approval and is shown in the prompt (mini-agent-nvnkx.60).
pub(crate) async fn check_shell_perm_in(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    command: &str,
    workdir: &std::path::Path,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.check_shell_in(command, workdir))
    };
    let workdir = Some(workdir.to_string_lossy().into_owned());
    SHELL_WORKDIR
        .scope(
            workdir,
            settle_check(
                (result, diagnostic),
                ask_tx,
                perm,
                "shell",
                command,
                None,
                Vec::new(),
            ),
        )
        .await
}

tokio::task_local! {
    /// The directory of the shell call being settled, so a prompt raised from
    /// `handle_ask_inner` can show and key it without widening every ask
    /// helper's signature.
    static SHELL_WORKDIR: Option<String>;
}

pub(crate) async fn check_perm_with_suggestion(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    input_key: &str,
    suggested_pattern: Option<String>,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.check(tool, input_key))
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        tool,
        input_key,
        suggested_pattern,
        Vec::new(),
    )
    .await
}

#[cfg(feature = "mcp")]
pub(crate) async fn check_mcp_perm(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    input_key: &str,
    trusted_identity: Option<TrustedMcpServer>,
    mcp_tool_name: &str,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.check_mcp(input_key, trusted_identity, mcp_tool_name))
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        "mcp_tool",
        input_key,
        None,
        Vec::new(),
    )
    .await
}

#[cfg(feature = "mcp")]
pub(crate) async fn check_mcp_auxiliary_perm(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    policy_input: &str,
    identity: &str,
    trusted_identity: Option<TrustedMcpServer>,
    operation: &str,
) -> Result<(), ToolError> {
    let Some(permission) = permission else {
        return Ok(());
    };
    let (result, diagnostic) = permission
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .check_diagnosed(|guard| {
            guard.check_mcp_auxiliary(policy_input, identity, trusted_identity, operation)
        });
    settle_check(
        (result, diagnostic),
        ask_tx,
        permission,
        "mcp_tool",
        identity,
        None,
        Vec::new(),
    )
    .await
    .map(drop)
}

pub async fn check_perm_path(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
) -> Result<Option<String>, ToolError> {
    check_perm_path_with_suggestion(permission, ask_tx, tool, path, None, Vec::new()).await
}

/// Like [`check_perm_path`] for a path the caller has just canonicalized, so
/// the checker does not walk it a second time.
pub async fn check_perm_canonicalized_path(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
) -> Result<Option<String>, ToolError> {
    check_perm_path_inner(permission, ask_tx, tool, path, None, Vec::new(), true).await
}

pub(crate) async fn check_perm_path_with_suggestion(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
    suggested_pattern: Option<String>,
    additional_allow_patterns: Vec<String>,
) -> Result<Option<String>, ToolError> {
    check_perm_path_inner(
        permission,
        ask_tx,
        tool,
        path,
        suggested_pattern,
        additional_allow_patterns,
        false,
    )
    .await
}

async fn check_perm_path_inner(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
    suggested_pattern: Option<String>,
    additional_allow_patterns: Vec<String>,
    canonicalized: bool,
) -> Result<Option<String>, ToolError> {
    // The protected-Git guard and the checker must judge the same resolved
    // subject, so resolve once with the checker's resolver and hand the result
    // to both. The guard still revalidates every retained binding.
    let mut pre_resolved = None;
    if matches!(tool, "write" | "edit" | "notebook_edit") {
        match permission {
            Some(perm) if !canonicalized => {
                if crate::git::runtime::model_write_guard_active() {
                    let resolved = perm
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .resolve_check_target(path)
                        .ok_or_else(|| {
                            ToolError::Msg("model write target cannot be resolved".to_string())
                        })?;
                    crate::git::runtime::check_model_write_resolved(&resolved)
                        .map_err(ToolError::Msg)?;
                    pre_resolved = Some(Some(resolved));
                }
            }
            _ => {
                crate::git::runtime::check_model_write(Path::new(path)).map_err(ToolError::Msg)?;
            }
        }
    }
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| {
            if canonicalized {
                guard.check_canonical_resolved_path(tool, path)
            } else {
                guard.check_path_with_resolution(tool, path, pre_resolved)
            }
        })
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        tool,
        path,
        suggested_pattern,
        additional_allow_patterns,
    )
    .await
}

/// Check a canonical path whose exact filesystem object is held open by the
/// caller. `external` is derived lexically from that canonical path and the
/// canonical workspace root, so the checker must not resolve the live pathname
/// again while an interactive decision is pending.
#[cfg(feature = "lsp")]
pub(crate) async fn check_perm_canonical_path(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
    external: bool,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.check_canonical_path(tool, path, external))
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        tool,
        path,
        None,
        Vec::new(),
    )
    .await
}

/// Per-entry deny filter for a walking tool (`grep`, `find_files`,
/// `list_dir`). Authorising the walk root does not authorise every path
/// beneath it: an entry matched by a deny rule for `tool` (or, for these
/// read-class walkers, for `read`) is hidden and a denied directory is
/// pruned. `workspace_root` is the bound workspace root for workspace walks,
/// whose entries are checked by their workspace-relative spelling; external
/// walks pass `None` and are checked by their canonical absolute path.
/// Returns `None` when no permission checker or no deny rule applies.
pub(crate) fn walk_deny_filter(
    permission: &Option<PermCheck>,
    tool: &str,
    workspace_root: Option<&Path>,
) -> Option<find_files::PathFilter> {
    let probe = {
        let guard = permission
            .as_ref()?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.path_deny_probe(tool)
    };
    if probe.is_empty() {
        return None;
    }
    let workspace_root = workspace_root.map(Path::to_path_buf);
    Some(std::sync::Arc::new(
        move |path: &Path, _is_directory: bool| {
            let subject = workspace_root
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
                .filter(|relative| !relative.as_os_str().is_empty())
                .unwrap_or(path);
            probe.is_denied(subject)
        },
    ))
}

pub(crate) async fn check_perm_bound_path(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
) -> Result<Option<String>, ToolError> {
    let logical = workspace.logical_relative_path(relative)?;
    let logical = logical
        .to_str()
        .ok_or_else(|| ToolError::Msg("bound workspace path is not valid UTF-8".to_string()))?;
    if matches!(tool, "write" | "edit" | "notebook_edit") {
        crate::git::runtime::check_model_write(Path::new(logical)).map_err(ToolError::Msg)?;
    }
    let Some(perm) = permission else {
        return Ok(None);
    };
    let (result, diagnostic) = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_diagnosed(|guard| guard.check_bound_path(tool, logical))
    };
    settle_check(
        (result, diagnostic),
        ask_tx,
        perm,
        tool,
        logical,
        None,
        Vec::new(),
    )
    .await
}

pub(crate) fn precheck_perm_path_deny(
    permission: &Option<PermCheck>,
    tool: &str,
    path: &str,
) -> Result<(), ToolError> {
    let Some(permission) = permission else {
        return Ok(());
    };
    let denied = permission
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .path_is_denied_lexically(tool, path);
    if denied {
        Err(ToolError::Msg(
            "Permission denied: Blocked by deny rule".to_string(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod read_tracker_index_tests {
    use super::ReadTracker;

    #[test]
    fn untrack_clears_only_the_named_path_and_windows_stay_independent() {
        let tracker = ReadTracker::new(true);
        assert!(tracker.track_read("a.rs", 0, 10).is_none());
        assert!(tracker.track_read("a.rs", 10, 10).is_none());
        assert!(tracker.track_read("b.rs", 0, 10).is_none());
        assert!(tracker.track_read("a.rs", 0, 10).is_some(), "repeat denied");
        assert!(tracker.track_read("a.rs", 10, 10).is_some());
        tracker.untrack_read_path("a.rs");
        assert!(tracker.track_read("a.rs", 0, 10).is_none());
        assert!(
            tracker.track_read("b.rs", 0, 10).is_some(),
            "other path kept"
        );
        tracker.clear();
        assert!(tracker.track_read("b.rs", 0, 10).is_none());
    }

    #[test]
    fn tracked_paths_are_bounded_and_the_oldest_is_forgotten_first() {
        let tracker = ReadTracker::new(true);
        for index in 0..=super::MAX_TRACKED_PATHS {
            assert!(tracker.track_read(&format!("f{index}.rs"), 0, 10).is_none());
        }
        let last = format!("f{}.rs", super::MAX_TRACKED_PATHS);
        assert!(tracker.track_read(&last, 0, 10).is_some(), "newest denied");
        assert!(
            tracker.track_read("f0.rs", 0, 10).is_none(),
            "oldest forgotten, repeat allowed again"
        );
    }

    #[test]
    fn untracked_and_retracked_paths_do_not_evict_each_other_early() {
        let tracker = ReadTracker::new(true);
        assert!(tracker.track_read("a.rs", 0, 10).is_none());
        tracker.untrack_read_path("a.rs");
        assert!(tracker.track_read("a.rs", 0, 10).is_none());
        for index in 0..super::MAX_TRACKED_PATHS - 1 {
            assert!(tracker.track_read(&format!("f{index}.rs"), 0, 10).is_none());
        }
        // Exactly at capacity: the re-tracked path is still remembered.
        assert!(tracker.track_read("a.rs", 0, 10).is_some());
    }

    #[test]
    fn windows_per_path_are_bounded_and_spare_the_whole_file_window() {
        let tracker = ReadTracker::new(true);
        for window in 0..=super::MAX_WINDOWS_PER_PATH {
            assert!(tracker.track_read("w.rs", window * 10, 10).is_none());
        }
        assert!(
            tracker.track_read("w.rs", 10, 10).is_none(),
            "oldest non-initial window forgotten"
        );
        assert!(
            tracker.track_read("w.rs", 0, 10).is_some(),
            "offset-0 window that can authorize an overwrite is kept"
        );
    }
}

#[cfg(test)]
mod headless_remedy_tests {
    use super::{DenialModeState, headless_denial_remedy};

    const DENIED: &str = "Permission denied: Blocked by permission rules: readonly mode does not allow web_fetch (change the mode with /mode, or see /permissions)";

    fn state(allow_rules_apply: bool, narrowed_by_prompt: bool) -> DenialModeState {
        DenialModeState {
            mode: "readonly".to_string(),
            allow_rules_apply,
            narrowed_by_prompt,
        }
    }

    #[test]
    fn mode_applying_rules_suggests_allow() {
        let text = headless_denial_remedy(DENIED, "web_fetch", &state(true, false));
        assert!(
            text.contains("--yolo")
                && text.contains("--allow web_fetch:PATTERN")
                && !text.contains("/mode")
                && !text.contains("do not apply"),
            "{text}"
        );
    }

    #[test]
    fn mode_without_rules_names_permission_modes() {
        let text = headless_denial_remedy(DENIED, "web_fetch", &state(false, false));
        assert!(
            text.contains("--yolo")
                && text.contains("--allow rules do not apply in readonly mode")
                && text.contains("add readonly to the permission-modes setting")
                && !text.contains("--allow web_fetch:PATTERN"),
            "{text}"
        );
    }

    #[test]
    fn prompt_narrowed_mode_says_flag_cannot_widen() {
        let text = headless_denial_remedy(DENIED, "web_fetch", &state(false, true));
        assert!(
            text.contains("%%mode= directive")
                && text.contains("cannot widen it")
                && text.contains("add readonly to the permission-modes setting")
                && !text.contains("rerun with a permissive mode flag"),
            "{text}"
        );
        let text = headless_denial_remedy(DENIED, "web_fetch", &state(true, true));
        assert!(
            text.contains("cannot widen it") && text.contains("--allow web_fetch:PATTERN"),
            "{text}"
        );
    }

    #[test]
    fn non_interactive_and_other_messages_unchanged() {
        let ask = headless_denial_remedy(
            "Permission denied (non-interactive mode); effective mode: standard; selected mode: standard; cause: mode policy",
            "shell",
            &state(true, false),
        );
        assert!(
            ask.contains("--yolo") && ask.contains("--allow-prefix"),
            "{ask}"
        );
        assert_eq!(
            headless_denial_remedy("other", "edit", &state(true, false)),
            "other"
        );
    }
}
