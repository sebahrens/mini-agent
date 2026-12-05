use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use include_dir::Dir;
use smallvec::SmallVec;

use crate::session::storage;

pub mod agents;
pub(crate) mod commands;
pub(crate) mod instructions;
#[cfg(any(test, feature = "subagents"))]
pub(crate) mod mentions;
pub mod prompts;
pub(crate) mod rule_scan;
pub(crate) mod rules;
pub mod themes;

pub(crate) fn load_embedded_files(embedded: &Dir, ext: &str) -> Vec<(String, String)> {
    let mut results = Vec::new();
    for file in embedded.files() {
        if file.path().extension().is_some_and(|e| e == ext)
            && let Some(name) = file.path().file_stem().and_then(|s| s.to_str())
            && let Some(content) = file.contents_utf8()
        {
            results.push((name.to_string(), content.to_string()));
        }
    }
    results
}

#[cfg(test)]
thread_local! {
    /// Count of `prompts` directory reads on this thread (test seam).
    pub(crate) static PROMPT_DIR_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn load_dir_files(dir: &Path, ext: &str) -> Vec<(String, String)> {
    #[cfg(test)]
    if dir.file_name().is_some_and(|name| name == "prompts") {
        PROMPT_DIR_READS.with(|reads| reads.set(reads.get() + 1));
    }
    let mut results = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            // Windows can report NotFound for enumeration of an existing
            // non-directory. Suppress only an actually absent optional path.
            let absent = error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(dir)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            if !absent {
                tracing::warn!(path = %dir.display(), %error, "could not read prompt/theme directory");
            }
            return results;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(path = %dir.display(), %error, "could not read prompt/theme directory entry");
                continue;
            }
        };
        let path = entry.path();
        if path.extension().is_some_and(|e| e == ext)
            && let Some(name) = path.file_stem().and_then(|s| s.to_str())
        {
            match std::fs::read_to_string(&path) {
                Ok(content) => results.push((name.to_string(), content)),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "could not read prompt/theme file")
                }
            }
        }
    }
    results
}

pub(crate) fn load_dir_files_bounded_status(
    dir: &Path,
    ext: &str,
    max_bytes: usize,
) -> Vec<(String, Result<String, String>)> {
    let mut results = Vec::new();
    if dir.exists()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != ext) {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let content = match std::fs::File::open(&path) {
                Ok(file) => match crate::paths::read_utf8_bounded_status(file, max_bytes) {
                    Ok(crate::paths::BoundedUtf8Read::Content(content)) => Ok(content),
                    Ok(crate::paths::BoundedUtf8Read::Oversized) => {
                        Err(format!("exceeds the {max_bytes}-byte limit"))
                    }
                    Ok(crate::paths::BoundedUtf8Read::InvalidUtf8) => {
                        Err("is not valid UTF-8".to_string())
                    }
                    Err(error) => Err(format!("could not be read: {error}")),
                },
                Err(error) => Err(format!("could not be opened: {error}")),
            };
            results.push((name.to_string(), content));
        }
    }
    results
}

#[cfg(test)]
mod regen_tests {
    use super::*;

    static THEMES: Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/data/themes");

    fn temp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("mini-agent-regen-{tag}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn regen_backs_up_edited_files_and_leaves_pristine_ones() {
        let dir = temp("edit");
        copy_embedded_to(&THEMES, &dir).unwrap();
        let (total, edited) = edited_embedded_files(&THEMES, &dir);
        assert!(total > 0 && edited.is_empty());

        let victim = THEMES
            .files()
            .next()
            .and_then(|f| f.path().file_name()?.to_str().map(String::from))
            .unwrap();
        std::fs::write(dir.join(&victim), "my edits").unwrap();
        let (_, edited) = edited_embedded_files(&THEMES, &dir);
        assert_eq!(edited, vec![victim.clone()]);

        let report = regen_embedded_to(&THEMES, &dir).unwrap();
        assert_eq!(report.written, 1);
        assert_eq!(report.backed_up, vec![victim.clone()]);
        assert_eq!(
            std::fs::read_to_string(dir.join(format!("{victim}.bak"))).unwrap(),
            "my edits"
        );
        assert!(edited_embedded_files(&THEMES, &dir).1.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn regen_writes_missing_files_without_backup() {
        let dir = temp("missing");
        let report = regen_embedded_to(&THEMES, &dir).unwrap();
        assert!(report.written > 0 && report.backed_up.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod bounded_directory_file_tests {
    use super::*;

    #[test]
    fn bounded_directory_loaders_stop_at_limit_plus_one() {
        let root = std::env::temp_dir().join(format!(
            "mini-agent-bounded-directory-files-{}",
            uuid::Uuid::new_v4()
        ));
        let agents = root.join(".mini-agent/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("exact.md"), b"12345678").unwrap();
        std::fs::write(agents.join("oversized.md"), b"123456789").unwrap();
        std::fs::write(agents.join("invalid.md"), [0xff, 0xfe]).unwrap();

        let direct_status = load_dir_files_bounded_status(&agents, "md", 8);
        assert_eq!(direct_status.len(), 3);
        assert!(direct_status.contains(&("exact".to_string(), Ok("12345678".to_string()))));
        assert!(direct_status.contains(&(
            "oversized".to_string(),
            Err("exceeds the 8-byte limit".to_string())
        )));
        assert!(
            direct_status.contains(&("invalid".to_string(), Err("is not valid UTF-8".to_string())))
        );

        let workspace = crate::paths::WorkspaceBinding::capture(&root).unwrap();
        let capability_status = workspace
            .read_relative_dir_files_bounded_status(Path::new(".mini-agent/agents"), "md", 8)
            .unwrap();
        assert_eq!(capability_status.len(), 3);
        assert!(capability_status.contains(&("exact".to_string(), Ok("12345678".to_string()))));
        assert!(capability_status.contains(&(
            "oversized".to_string(),
            Err("exceeds the 8-byte limit".to_string())
        )));
        assert!(
            capability_status
                .contains(&("invalid".to_string(), Err("is not valid UTF-8".to_string())))
        );

        drop(workspace);
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub(crate) fn copy_embedded_to(embedded: &Dir, dest: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dest)?;
    for file in embedded.files() {
        if let Some(name) = file.path().file_name().and_then(|s| s.to_str()) {
            let dest_path = dest.join(name);
            if let Some(content) = file.contents_utf8() {
                std::fs::write(&dest_path, content)?;
            }
        }
    }
    Ok(())
}

/// Records which bundled files were installed into a user directory, so a
/// later version can replace the copies the user never edited. Lives next to
/// the files (no extension, so no loader reads it) and carries its own
/// version, independent of the docs install marker.
const BUNDLED_MANIFEST: &str = ".bundled-manifest";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct BundledManifest {
    version: String,
    /// File name -> sha256 of the content last installed by mini-agent.
    files: std::collections::BTreeMap<String, String>,
}

fn content_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    crate::hex::encode_lower(Sha256::digest(bytes))
}

fn read_bundled_manifest(dest: &Path) -> Option<BundledManifest> {
    let text = std::fs::read_to_string(dest.join(BUNDLED_MANIFEST)).ok()?;
    serde_json::from_str(&text).ok()
}

/// What [`sync_embedded_to`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SyncReport {
    /// Unedited installed copies replaced by the newer bundled text.
    pub refreshed: Vec<String>,
    /// Files that differ from the bundle and from what was installed (or have
    /// no install record); left alone.
    pub kept_edited: Vec<String>,
}

/// Brings an installed copy of `embedded` in `dest` up to date whenever the
/// bundled content differs from the installed copy (independent of the crate
/// version). Files whose on-disk hash still equals the recorded install hash
/// were never edited and are replaced silently; edited files and files from
/// before the manifest existed are kept. Missing files stay missing (the
/// bundled layer still serves them). The manifest is rewritten only when its
/// version or recorded hashes change, and a failed write is a warning, not an
/// error (the config dir may be read-only).
pub(crate) fn sync_embedded_to(embedded: &Dir, dest: &Path) -> anyhow::Result<SyncReport> {
    let version = env!("CARGO_PKG_VERSION");
    let manifest = read_bundled_manifest(dest);
    let previous = manifest
        .as_ref()
        .map(|m| (m.version.clone(), m.files.clone()));
    let recorded = manifest.map(|m| m.files).unwrap_or_default();
    let mut report = SyncReport::default();
    let mut files = std::collections::BTreeMap::new();
    for file in embedded.files() {
        let (Some(name), Some(content)) = (
            file.path().file_name().and_then(|s| s.to_str()),
            file.contents_utf8(),
        ) else {
            continue;
        };
        let Ok(existing) = std::fs::read(dest.join(name)) else {
            continue;
        };
        let disk = content_hash(&existing);
        let bundled = content_hash(content.as_bytes());
        if disk == bundled {
            files.insert(name.to_string(), bundled);
        } else if recorded.get(name) == Some(&disk) {
            if let Err(error) = std::fs::write(dest.join(name), content) {
                tracing::warn!(file = name, %error, "could not refresh bundled file");
                files.insert(name.to_string(), disk);
                continue;
            }
            files.insert(name.to_string(), bundled);
            report.refreshed.push(name.to_string());
        } else {
            if let Some(old) = recorded.get(name) {
                files.insert(name.to_string(), old.clone());
            }
            report.kept_edited.push(name.to_string());
        }
    }
    report.refreshed.sort();
    report.kept_edited.sort();
    if previous.as_ref() != Some(&(version.to_string(), files.clone())) {
        if let Err(error) = write_bundled_manifest(dest, version, &files) {
            tracing::warn!(%error, "could not record bundled install manifest");
        }
    }
    Ok(report)
}

fn write_bundled_manifest(
    dest: &Path,
    version: &str,
    files: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let manifest = BundledManifest {
        version: version.to_string(),
        files: files.clone(),
    };
    let target = dest.join(BUNDLED_MANIFEST);
    let temp = dest.join(format!("{BUNDLED_MANIFEST}.{}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_string_pretty(&manifest)?)?;
    if let Err(error) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

/// Records every file of `dest` that equals its bundled original as an
/// unedited install, after a fresh copy or a regeneration.
pub(crate) fn record_embedded_install(embedded: &Dir, dest: &Path) -> anyhow::Result<()> {
    let mut files = std::collections::BTreeMap::new();
    for file in embedded.files() {
        let (Some(name), Some(content)) = (
            file.path().file_name().and_then(|s| s.to_str()),
            file.contents_utf8(),
        ) else {
            continue;
        };
        if std::fs::read(dest.join(name)).is_ok_and(|existing| existing == content.as_bytes()) {
            files.insert(name.to_string(), content_hash(content.as_bytes()));
        }
    }
    write_bundled_manifest(dest, env!("CARGO_PKG_VERSION"), &files)
}

/// Outcome of a regeneration: how many embedded files were written and which
/// differing (user-edited or older-version) files were saved as `<name>.bak`
/// before being replaced.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RegenReport {
    pub written: usize,
    pub backed_up: Vec<String>,
}

/// Names of embedded files whose on-disk copy exists and differs from the
/// embedded original, plus the total number of embedded files.
pub(crate) fn edited_embedded_files(embedded: &Dir, dest: &Path) -> (usize, Vec<String>) {
    let mut total = 0;
    let mut edited = Vec::new();
    for file in embedded.files() {
        let (Some(name), Some(content)) = (
            file.path().file_name().and_then(|s| s.to_str()),
            file.contents_utf8(),
        ) else {
            continue;
        };
        total += 1;
        if let Ok(existing) = std::fs::read(dest.join(name))
            && existing != content.as_bytes()
        {
            edited.push(name.to_string());
        }
    }
    edited.sort();
    (total, edited)
}

/// Like `copy_embedded_to`, but never silently discards a differing file: it
/// is first copied to `<name>.bak` (extension no loader reads).
pub(crate) fn regen_embedded_to(embedded: &Dir, dest: &Path) -> anyhow::Result<RegenReport> {
    std::fs::create_dir_all(dest)?;
    let mut report = RegenReport::default();
    for file in embedded.files() {
        let (Some(name), Some(content)) = (
            file.path().file_name().and_then(|s| s.to_str()),
            file.contents_utf8(),
        ) else {
            continue;
        };
        let dest_path = dest.join(name);
        if let Ok(existing) = std::fs::read(&dest_path) {
            if existing == content.as_bytes() {
                continue;
            }
            std::fs::write(dest.join(format!("{name}.bak")), existing)?;
            report.backed_up.push(name.to_string());
        }
        std::fs::write(&dest_path, content)?;
        report.written += 1;
    }
    report.backed_up.sort();
    Ok(report)
}

#[derive(Clone)]
pub struct ContextFiles {
    /// Workspace used for project context and relative agent tool paths.
    pub workspace_root: PathBuf,
    pub agents: Option<String>,
    /// Authored root snapshots preserve include origin; diagnostics never reread them.
    pub(crate) instruction_roots: Vec<instructions::InstructionRoot>,
    pub prompts: HashMap<String, String>,
    pub current_prompt: Option<String>,
    pub current_prompt_name: Option<String>,
    pub agent_definitions: HashMap<String, agents::AgentDefinition>,
    pub current_agent_name: Option<String>,
    /// True when `/agent` (including `/agent default`) is the authority for
    /// the current persona. Prompt reloads must not overwrite that choice.
    pub(crate) current_agent_explicit: bool,
    pub themes: HashMap<String, String>,
    pub current_theme_name: Option<String>,
    pub extra_files: Vec<std::path::PathBuf>,
    /// Preloaded file contents keyed by canonical path. Populated at /add time using
    /// spawn_blocking so agent-build paths never perform synchronous filesystem reads.
    pub extra_file_contents: HashMap<PathBuf, Arc<String>>,
    pub one_shot_restore: Option<ActiveContextSelection>,
    pub chain_declined: Vec<String>,
    /// Runtime-only discovery metadata, shared by captured context clones.
    /// Session IDs, binding identity and source/schema fingerprints partition
    /// this state; imported history never contains tool activation authority.
    #[cfg(feature = "mcp")]
    pub(crate) mcp_discovery: crate::extras::mcp::deferred::DiscoverySessions,
    #[cfg(feature = "memory")]
    pub memory: Option<String>,
    #[cfg(feature = "archmd")]
    pub architecture: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ActiveContextSelection {
    pub(crate) prompt_name: Option<String>,
    pub(crate) agent_name: Option<String>,
    pub(crate) agent_explicit: bool,
}

impl ContextFiles {
    /// Text of the user's own global `AGENTS.md`, when one was loaded.
    pub(crate) fn global_instruction_text(&self) -> Option<&str> {
        self.instruction_roots
            .iter()
            .find_map(instructions::InstructionRoot::global_text)
    }

    pub(crate) fn active_selection(&self) -> ActiveContextSelection {
        ActiveContextSelection {
            prompt_name: self.current_prompt_name.clone(),
            agent_name: self.current_agent_name.clone(),
            agent_explicit: self.current_agent_explicit,
        }
    }

    /// Select a prompt mode, strip its header directives, and compose its
    /// optional persona with the current main-agent selection. Returns the
    /// requested security-mode directive for the permission layer.
    pub(crate) fn activate_prompt(&mut self, name: &str) -> Option<Option<String>> {
        let content = self.prompts.get(name)?.clone();
        let directives = prompts::parse_directives(&content);
        self.current_prompt = Some(directives.content.to_string());
        self.current_prompt_name = Some(name.to_string());
        if let Some(agent) = directives.agent {
            self.current_agent_explicit = false;
            if agent == "default" {
                self.current_agent_name = None;
            } else if self.agent_definitions.contains_key(agent) {
                self.current_agent_name = Some(agent.to_string());
            } else {
                tracing::warn!(
                    prompt = name,
                    agent,
                    "prompt names an unavailable main-agent persona"
                );
                self.current_agent_name = None;
            }
        }
        Some(directives.mode.map(str::to_string))
    }

    /// Activate `name` as the main loop's startup prompt: [`Self::activate_prompt`]
    /// followed by the capability list the main agent is told about. Startup
    /// (`default_prompt` and `--load-prompt`) and every ACP session select their
    /// prompt through this one entry point, so both surfaces give the model the
    /// same system prompt for the same prompt name.
    pub(crate) fn activate_main_prompt(&mut self, name: &str) -> Option<Option<String>> {
        let mode = self.activate_prompt(name)?;
        let mut prompt_text = self.current_prompt.take().unwrap_or_default();
        let caps: &[&str] = &[
            #[cfg(feature = "memory")]
            "- **Memory**: persistent memory across sessions (memory_read, memory_write, memory_search)",
            #[cfg(feature = "subagents")]
            "- **Subagents**: delegate specific multi-step investigations to parallel subagents via the `task` tool",
        ];
        if !caps.is_empty() {
            prompt_text.push_str("\n\n## Available Capabilities\n\n");
            prompt_text.push_str(&caps.join("\n"));
            prompt_text.push('\n');
        }
        self.current_prompt = Some(prompt_text);
        Some(mode)
    }

    /// Select a persona for the main loop and return its optional default
    /// prompt mode. The caller applies that prompt so model and permission
    /// mappings stay on the same path as an explicit `/prompt` selection.
    pub(crate) fn activate_agent(&mut self, name: &str) -> Option<Option<String>> {
        let mode = self.agent_definitions.get(name)?.mode.clone();
        self.current_agent_name = Some(name.to_string());
        self.current_agent_explicit = true;
        Some(mode)
    }

    pub(crate) fn restore_selection(&mut self, selection: ActiveContextSelection) {
        if let Some(name) = selection.prompt_name {
            let _ = self.activate_prompt(&name);
        } else {
            self.current_prompt = None;
            self.current_prompt_name = None;
        }
        self.current_agent_name = selection
            .agent_name
            .filter(|name| self.agent_definitions.contains_key(name));
        self.current_agent_explicit = selection.agent_explicit;
    }

    #[cfg(feature = "memory")]
    pub(crate) fn replace_memory_if_changed(&mut self, memory: Option<String>) -> bool {
        if self.memory == memory {
            return false;
        }
        self.memory = memory;
        true
    }

    /// Refresh persistent-memory prompt context without destabilizing the
    /// provider cache when its rendered content is byte-identical. Unchanged
    /// memory files (same paths, mtimes and lengths) are not re-read: the
    /// previously rendered block is reused, so a submit only stats them.
    ///
    /// `exclude_compaction` is the session's
    /// [`crate::session::Session::active_compaction_ref`]: that summary is
    /// already replayed as the session's recap, so its daily-log copy is left
    /// out of the block.
    #[cfg(feature = "memory")]
    pub(crate) async fn refresh_memory_if_changed(
        &mut self,
        exclude_compaction: Option<String>,
    ) -> bool {
        match Self::render_memory(exclude_compaction).await {
            Some(memory) => self.replace_memory_if_changed(memory),
            None => false,
        }
    }

    /// [`Self::refresh_memory_if_changed`] on a shared context: the same `Arc`
    /// comes back when the rendered memory is unchanged, so an unchanged
    /// refresh costs no deep copy of the instruction/prompt/agent text.
    #[cfg(all(feature = "memory", feature = "acp"))]
    pub(crate) async fn with_refreshed_memory(
        self: &Arc<Self>,
        exclude_compaction: Option<String>,
    ) -> Arc<Self> {
        match Self::render_memory(exclude_compaction).await {
            Some(memory) if self.memory != memory => {
                let mut refreshed = (**self).clone();
                refreshed.replace_memory_if_changed(memory);
                Arc::new(refreshed)
            }
            _ => Arc::clone(self),
        }
    }

    /// The freshly rendered memory block; `None` when rendering failed.
    #[cfg(feature = "memory")]
    async fn render_memory(exclude_compaction: Option<String>) -> Option<Option<String>> {
        match tokio::task::spawn_blocking(move || {
            crate::extras::memory::Mem::open()
                .context_block_excluding_cached(exclude_compaction.as_deref())
        })
        .await
        {
            Ok(memory) => Some(memory),
            Err(error) => {
                tracing::warn!(%error, "failed to refresh persistent memory context");
                None
            }
        }
    }

    #[cfg(any(test, feature = "acp", feature = "git-worktree"))]
    pub(crate) fn for_workspace_binding(
        &self,
        no_context_files: bool,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> Self {
        let mut context = self.clone();
        let (agents, architecture, instruction_roots) = if no_context_files {
            (None, None, Vec::new())
        } else {
            walk_bound_context_files(workspace)
        };
        context.workspace_root = workspace.root().to_path_buf();
        context.agents = agents;
        context.instruction_roots = instruction_roots;
        context.prompts = prompts::load_for_workspace_binding(workspace);
        context.agent_definitions = agents::load_for_workspace_binding(workspace);
        if context
            .current_agent_name
            .as_ref()
            .is_some_and(|name| !context.agent_definitions.contains_key(name))
        {
            context.current_agent_name = None;
        }
        if let Some(name) = &context.current_prompt_name {
            context.current_prompt = context.prompts.get(name).cloned();
        }
        #[cfg(feature = "archmd")]
        {
            context.architecture = architecture;
        }
        #[cfg(not(feature = "archmd"))]
        let _ = architecture;
        context
    }

    /// Re-read the root instruction files for `/reload`, leaving prompts,
    /// personas, themes and memory untouched.
    pub(crate) fn reload_instruction_files(
        &mut self,
        no_context_files: bool,
        workspace: &crate::paths::WorkspaceBinding,
    ) {
        let (agents, architecture, instruction_roots) = if no_context_files {
            (None, None, Vec::new())
        } else {
            walk_bound_context_files(workspace)
        };
        self.agents = agents;
        self.instruction_roots = instruction_roots;
        #[cfg(feature = "archmd")]
        {
            self.architecture = architecture;
        }
        #[cfg(not(feature = "archmd"))]
        let _ = architecture;
    }

    /// One notice per changed instruction file: `AGENTS.md changed on disk`
    /// and how to apply it. Each distinct change is reported once.
    pub(crate) fn instruction_change_notices(&self) -> Vec<String> {
        change_notices(&self.instruction_roots)
    }

    #[cfg(feature = "git-worktree")]
    pub(crate) fn reload_from_binding(
        &mut self,
        no_context_files: bool,
        workspace: &crate::paths::WorkspaceBinding,
    ) {
        let mut rebound = self.for_workspace_binding(no_context_files, workspace);
        rebound.themes = themes::load();
        rebound.current_theme_name = crate::session::storage::load_theme_name();
        #[cfg(feature = "memory")]
        {
            rebound.memory = crate::extras::memory::Mem::open().context_block();
        }
        *self = rebound;
    }
}

fn change_notices(roots: &[instructions::InstructionRoot]) -> Vec<String> {
    type Reported = HashSet<(PathBuf, Option<std::time::SystemTime>, u64)>;
    static REPORTED: std::sync::Mutex<Option<Reported>> = std::sync::Mutex::new(None);
    let mut reported = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
    let reported = reported.get_or_insert_with(HashSet::new);
    let mut notices = Vec::new();
    for root in roots {
        if let Some((path, modified, len)) = root.changed_on_disk()
            && reported.insert((path.clone(), modified, len))
        {
            notices.push(format!(
                "{} changed on disk: /reload to apply (it rebuilds the system prompt, so the provider prompt cache and, on native Anthropic sessions, the thinking chain restart)",
                path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned()
                )
            ));
        }
    }
    notices
}

fn walk_bound_context_files(
    workspace: &crate::paths::WorkspaceBinding,
) -> (
    Option<String>,
    Option<String>,
    Vec<instructions::InstructionRoot>,
) {
    // Opt-in: the user-level compat files (and rule symlinks) are read only
    // when `user_instruction_files` is on.
    let home = USER_INSTRUCTION_FILES
        .load(std::sync::atomic::Ordering::Relaxed)
        .then(dirs::home_dir)
        .flatten();
    // A second, separate opt-in lets rule symlinks resolve anywhere inside the
    // home directory (`rule_external_symlinks`).
    let external = RULE_EXTERNAL_SYMLINKS
        .load(std::sync::atomic::Ordering::Relaxed)
        .then(dirs::home_dir)
        .flatten();
    walk_bound_context_files_in(workspace, home.as_deref(), external.as_deref())
}

/// [`walk_bound_context_files`] with the opt-in home explicit: `None` keeps
/// every user-level file closed. `external_links` is the directory rule
/// symlinks may resolve into outside the workspace and `~/.claude/rules`
/// (`rule_external_symlinks`); `None` keeps that closed. Links whose target is
/// inside the workspace always load.
fn walk_bound_context_files_in(
    workspace: &crate::paths::WorkspaceBinding,
    home: Option<&Path>,
    external_links: Option<&Path>,
) -> (
    Option<String>,
    Option<String>,
    Vec<instructions::InstructionRoot>,
) {
    let mut agent_parts: SmallVec<[String; 4]> = SmallVec::new();
    #[cfg_attr(not(feature = "archmd"), allow(unused_mut))]
    let mut arch_parts: SmallVec<[String; 4]> = SmallVec::new();
    let mut roots = Vec::new();
    let mut budget = ContextBudget::default();
    let global = storage::agents_path();
    if let Some((content, truncated, binding, relative, identity)) =
        load_captured_global_file(&global)
        && let Some(content) = budget.admit("global AGENTS.md", content, truncated)
    {
        roots.push(
            instructions::InstructionRoot::global(binding, relative, &content)
                .with_identity(identity),
        );
        agent_parts.push(format!("# Global AGENTS.md\n{content}"));
    }
    // Opt-in compat: the user-level files Claude Code and Codex users already
    // maintain, after mini-agent's own global file and under the same budget
    // and capture rules (mini-agent-4l9rf).
    let user_claude = home.and_then(rule_scan::UserClaudeDir::capture);
    if let Some(home) = home {
        load_user_instruction_files(home, &mut budget, &mut roots, &mut agent_parts);
    }
    // `.claude/rules` discovery is sorted and reports what it could not load.
    let (project_rules, user_rules) = rule_scan::scan(
        workspace,
        Path::new(rules::RULES_DIR),
        user_claude.as_ref(),
        external_links,
        rule_scan::Limits {
            depth: rules::MAX_RULE_DEPTH,
            entries: rules::MAX_RULE_ENTRIES,
            files: rules::MAX_RULE_FILES,
        },
    );
    let mut rule_notes = project_rules.notes;
    rule_notes.extend(user_rules.notes.iter().map(|note| format!("user {note}")));
    #[cfg(feature = "archmd")]
    if let Some((content, truncated, _, _, _)) =
        load_captured_global_file(&storage::architecture_path())
        && let Some(content) = budget.admit("global ARCHITECTURE.md", content, truncated)
    {
        arch_parts.push(format!("# Global ARCHITECTURE.md\n{content}"));
    }
    // Instruction files of the enclosing git repository, outermost first, as
    // inert text under the same budget. Only AGENTS.md and CLAUDE.md are read:
    // every executable asset stays bound to the launch directory.
    for (directory, name, content, truncated) in ancestor_instruction_files(workspace.root()) {
        let Some(content) = budget.admit(
            &format!("{name} ({})", directory.display()),
            content,
            truncated,
        ) else {
            continue;
        };
        agent_parts.push(format!(
            "# {} ({}; repository ancestor of the working directory)\n{}",
            name,
            directory.display(),
            content
        ));
    }
    // The retained root is the entire walk. Ambient parents are intentionally
    // excluded, including when their lexical spelling is a symlink ancestor.
    let names = if cfg!(feature = "archmd") {
        &["AGENTS.md", "CLAUDE.md", "ARCHITECTURE.md"][..]
    } else {
        &["AGENTS.md", "CLAUDE.md"][..]
    };
    for (_, name, content, truncated, identity) in
        workspace.read_root_context_files(names, MAX_ANCESTOR_CONTEXT_BYTES)
    {
        let Some(content) = budget.admit(&name, content, truncated) else {
            continue;
        };
        if name == "ARCHITECTURE.md" {
            #[cfg(feature = "archmd")]
            arch_parts.push(format!(
                "# ARCHITECTURE.md ({})\n{}",
                workspace.root().display(),
                content
            ));
        } else {
            let Ok(root) =
                instructions::InstructionRoot::workspace(workspace, PathBuf::from(&name), &content)
            else {
                continue;
            };
            roots.push(root.with_identity(identity));
            agent_parts.push(format!(
                "# {} ({})\n{}",
                name,
                workspace.root().display(),
                content
            ));
        }
    }
    // Claude Code's modular layout: `.claude/CLAUDE.md` and the one-topic
    // files under `.claude/rules/`. Unconditional ones join the root context
    // here; rules scoped by `paths:` are registered for first-touch delivery
    // (mini-agent-dzrup). Same budget and data framing as CLAUDE.md.
    if let Some((content, truncated, identity)) = workspace
        .read_relative_context_file(Path::new(".claude/CLAUDE.md"), MAX_ANCESTOR_CONTEXT_BYTES)
    {
        let relative = PathBuf::from(".claude/CLAUDE.md");
        if let Some(content) = budget.admit(".claude/CLAUDE.md", content, truncated)
            && let Ok(root) =
                instructions::InstructionRoot::workspace(workspace, relative, &content)
        {
            roots.push(root.with_identity(identity));
            agent_parts.push(format!(
                "# .claude/CLAUDE.md ({})\n{}",
                workspace.root().display(),
                content
            ));
        }
    }
    // User rules come after the workspace's own AGENTS.md, CLAUDE.md and
    // `.claude/CLAUDE.md`, so a large personal rule set can never use up the
    // budget the project's root instruction files need (mini-agent-8g87g).
    if let Some(user) = &user_claude {
        for file in &user_rules.files {
            admit_rule_file(
                workspace,
                Some(user),
                file,
                &mut budget,
                &mut roots,
                &mut agent_parts,
                &mut rule_notes,
            );
        }
    }
    // A user rule reached through a project link loads once, as a user rule.
    let user_identities: HashSet<_> = user_rules
        .files
        .iter()
        .map(|user| user.identity())
        .collect();
    for file in project_rules
        .files
        .iter()
        .filter(|file| !user_identities.contains(&file.identity()))
    {
        admit_rule_file(
            workspace,
            user_claude.as_ref(),
            file,
            &mut budget,
            &mut roots,
            &mut agent_parts,
            &mut rule_notes,
        );
    }
    if !rule_notes.is_empty() {
        agent_parts.push(format!(
            "# Rule discovery notices (harness-generated; these rules were not loaded as written)\n{}",
            rule_notes
                .iter()
                .map(|note| format!("- {note}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    (
        (!agent_parts.is_empty()).then(|| agent_parts.join("\n\n")),
        (!arch_parts.is_empty()).then(|| arch_parts.join("\n\n")),
        roots,
    )
}
/// Reads one discovered rule file and either joins it to the root context
/// (unconditional) or registers it for first-touch delivery (`paths:`-scoped).
/// A rule whose scope cannot be honoured is skipped with a note.
fn admit_rule_file(
    workspace: &crate::paths::WorkspaceBinding,
    user: Option<&rule_scan::UserClaudeDir>,
    file: &rule_scan::RuleFile,
    budget: &mut ContextBudget,
    roots: &mut Vec<instructions::InstructionRoot>,
    agent_parts: &mut SmallVec<[String; 4]>,
    notes: &mut Vec<String>,
) {
    use rule_scan::RuleOrigin;
    // Rules read through their own capability (user or external) are framed
    // as global roots; only workspace rules are workspace roots.
    let own_capability = file.origin != RuleOrigin::Workspace;
    let binding: &crate::paths::WorkspaceBinding = match file.origin {
        RuleOrigin::Workspace => workspace,
        RuleOrigin::User => match user {
            Some(user) => &user.binding,
            None => return,
        },
        RuleOrigin::External => match &file.external {
            Some(binding) => binding,
            None => return,
        },
    };
    let name = file.display.to_string_lossy().replace('\\', "/");
    let name = match file.origin {
        RuleOrigin::Workspace => name,
        RuleOrigin::User => format!("user ~/.claude/{name}"),
        RuleOrigin::External => format!("external {name}"),
    };
    let Some((content, truncated, identity)) =
        binding.read_relative_context_file(&file.real, MAX_ANCESTOR_CONTEXT_BYTES)
    else {
        notes.push(format!(
            "rule {name} skipped: not readable as a UTF-8 regular file"
        ));
        return;
    };
    let rule = rules::parse_rule(&content);
    notes.extend(rule.notes.iter().map(|note| format!("rule {name}: {note}")));
    if let Some(reason) = &rule.skipped {
        tracing::warn!("rule {name} skipped: {reason}");
        notes.push(format!("rule {name} skipped: {reason}"));
        return;
    }
    let make = |text: &str| -> Option<instructions::InstructionRoot> {
        if own_capability {
            let own = match file.origin {
                RuleOrigin::User => user?.binding.clone(),
                _ => file.external.clone()?,
            };
            Some(instructions::InstructionRoot::global(
                own,
                file.real.clone(),
                text,
            ))
        } else {
            instructions::InstructionRoot::workspace(workspace, file.real.clone(), text).ok()
        }
    };
    if let Some(patterns) = rule.patterns {
        if let Some(root) = make("") {
            roots.push(root.scoped_to(patterns).with_identity(identity));
        }
        return;
    }
    let blank = rule.body.trim().is_empty();
    let Some(content) = budget.admit(&name, rule.body, truncated) else {
        if !blank {
            notes.push(format!(
                "rule {name} skipped: context files exceed {} bytes (see context_files_max_bytes)",
                budget.limit
            ));
        }
        return;
    };
    let Some(root) = make(&content) else { return };
    roots.push(root.with_identity(identity));
    agent_parts.push(format!(
        "# {name} ({})\n{}",
        binding.root().join(&file.real).display(),
        content
    ));
}

fn load_captured_global_file(
    path: &Path,
) -> Option<(
    String,
    bool,
    Arc<crate::paths::WorkspaceBinding>,
    PathBuf,
    crate::fs::CheckedMetadata,
)> {
    let binding = Arc::new(crate::paths::WorkspaceBinding::capture(path.parent()?).ok()?);
    let relative = PathBuf::from(path.file_name()?);
    let file = binding.open_regular_relative(&relative).ok()?;
    let identity = crate::fs::checked_file_metadata(&file).ok()?;
    let (content, truncated) = crate::paths::read_utf8_prefix(file, MAX_ANCESTOR_CONTEXT_BYTES)
        .ok()
        .flatten()?;
    binding.validate().ok()?;
    Some((content, truncated, binding, relative, identity))
}

#[cfg(test)]
pub fn load(no_context_files: bool) -> ContextFiles {
    let workspace_root = std::env::current_dir().ok();
    load_for_workspace(no_context_files, workspace_root.as_deref())
}

/// Load context for one explicitly selected workspace without changing the
/// process working directory. ACP sessions use this entry point so concurrent
/// roots cannot affect one another.
#[cfg(test)]
pub fn load_for_workspace(no_context_files: bool, workspace_root: Option<&Path>) -> ContextFiles {
    load_for_workspace_with(no_context_files, workspace_root, true)
}

/// Startup load against an already captured workspace binding: the context
/// walk, prompt directories and agent definitions are each read once (no
/// cwd-based load followed by a binding-based reload).
pub(crate) fn load_for_binding(
    no_context_files: bool,
    workspace: &crate::paths::WorkspaceBinding,
    read_memory: bool,
) -> ContextFiles {
    #[cfg(not(feature = "memory"))]
    let _ = read_memory;
    if let Err(e) = prompts::ensure_global() {
        tracing::warn!("failed to install default prompts: {e}");
    }
    if let Err(e) = themes::ensure_global() {
        tracing::warn!("failed to install default themes: {e}");
    }
    let (agents, arch_candidate, instruction_roots) = if no_context_files {
        (None, None, Vec::new())
    } else {
        walk_bound_context_files(workspace)
    };
    #[cfg(feature = "archmd")]
    let architecture = arch_candidate;
    #[cfg(not(feature = "archmd"))]
    let _ = arch_candidate;
    #[cfg(feature = "memory")]
    let memory = read_memory
        .then(|| crate::extras::memory::Mem::open().context_block())
        .flatten();
    ContextFiles {
        #[cfg(feature = "mcp")]
        mcp_discovery: Default::default(),
        workspace_root: workspace.root().to_path_buf(),
        agents,
        instruction_roots,
        prompts: prompts::load_for_workspace_binding(workspace),
        current_prompt: None,
        current_prompt_name: None,
        agent_definitions: agents::load_for_workspace_binding(workspace),
        current_agent_name: None,
        current_agent_explicit: false,
        themes: themes::load(),
        current_theme_name: crate::session::storage::load_theme_name(),
        extra_files: Vec::new(),
        extra_file_contents: HashMap::new(),
        one_shot_restore: None,
        chain_declined: Vec::new(),
        #[cfg(feature = "memory")]
        memory,
        #[cfg(feature = "archmd")]
        architecture,
    }
}

#[cfg(test)]
fn load_for_workspace_with(
    no_context_files: bool,
    workspace_root: Option<&Path>,
    read_memory: bool,
) -> ContextFiles {
    #[cfg(not(feature = "memory"))]
    let _ = read_memory;
    if let Err(e) = prompts::ensure_global() {
        tracing::warn!("failed to install default prompts: {e}");
    }
    if let Err(e) = themes::ensure_global() {
        tracing::warn!("failed to install default themes: {e}");
    }
    let (agents, arch_candidate, instruction_roots) = if no_context_files {
        (None, None, Vec::new())
    } else {
        walk_context_files(workspace_root)
    };
    #[cfg(feature = "archmd")]
    let architecture = arch_candidate;
    #[cfg(not(feature = "archmd"))]
    let _ = arch_candidate;
    let prompt_map = prompts::load();
    let workspace_binding =
        workspace_root.and_then(|root| crate::paths::WorkspaceBinding::capture(root).ok());
    let agent_definitions = workspace_binding
        .as_ref()
        .map(agents::load_for_workspace_binding)
        .unwrap_or_else(agents::load);
    let theme_map = themes::load();
    let theme_name = crate::session::storage::load_theme_name();
    #[cfg(feature = "memory")]
    let memory = read_memory
        .then(|| crate::extras::memory::Mem::open().context_block())
        .flatten();
    ContextFiles {
        #[cfg(feature = "mcp")]
        mcp_discovery: Default::default(),
        workspace_root: workspace_root
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default(),
        agents,
        instruction_roots,
        prompts: prompt_map,
        current_prompt: None,
        current_prompt_name: None,
        agent_definitions,
        current_agent_name: None,
        current_agent_explicit: false,
        themes: theme_map,
        current_theme_name: theme_name,
        extra_files: Vec::new(),
        extra_file_contents: HashMap::new(),
        one_shot_restore: None,
        chain_declined: Vec::new(),
        #[cfg(feature = "memory")]
        memory,
        #[cfg(feature = "archmd")]
        architecture,
    }
}

/// Maximum total bytes of context files (global and repository AGENTS.md,
/// CLAUDE.md, ARCHITECTURE.md) to load into the system prompt. Prevents a
/// planted or oversized file from blowing up the context window: a single
/// file larger than what remains is truncated, not loaded whole.
const MAX_ANCESTOR_CONTEXT_BYTES: usize = 524_288;

/// Appended where a context file was cut to fit the budget.
const CONTEXT_TRUNCATION_NOTICE: &str =
    "\n\n[context file truncated: combined limit reached; see context_files_max_bytes]";

/// Whether the user-level Claude Code and Codex instruction files are read
/// (`user_instruction_files`). Closed by default; set at startup from the
/// effective configuration, which a project layer can only change after the
/// project is trusted (mini-agent-4l9rf).
static USER_INSTRUCTION_FILES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether rule symlinks may resolve anywhere inside the home directory
/// (`rule_external_symlinks`). Closed by default; set at startup from the
/// effective configuration, which a project layer can only change after the
/// project is trusted.
static RULE_EXTERNAL_SYMLINKS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Install the `rule_external_symlinks` opt-in used by later loads.
pub(crate) fn set_rule_external_symlinks(enabled: bool) {
    RULE_EXTERNAL_SYMLINKS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `AGENTS.md`/`CLAUDE.md` of the enclosing git repository's root and
/// of the directories down to the launch directory are read
/// (`repo_root_instruction_files`). On by default.
static REPO_ROOT_INSTRUCTION_FILES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

pub(crate) fn set_repo_root_instruction_files(enabled: bool) {
    REPO_ROOT_INSTRUCTION_FILES.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn repo_root_instruction_files_enabled() -> bool {
    REPO_ROOT_INSTRUCTION_FILES.load(std::sync::atomic::Ordering::Relaxed)
}

/// `(directory, file name, content, truncated)` of the `AGENTS.md` and
/// `CLAUDE.md` found from the git repository root down to, but excluding, the
/// launch directory, outermost first. Empty when the launch directory is not
/// below a repository root (the root must be below the home directory, never
/// the filesystem root, and its `.git` must not be a symlink).
fn ancestor_instruction_files(launch: &Path) -> Vec<(PathBuf, String, String, bool)> {
    if !repo_root_instruction_files_enabled() {
        return Vec::new();
    }
    let home = crate::paths::process_home_dir();
    let Some(root) = crate::project_root::enclosing_git_root(launch, home.as_deref()) else {
        return Vec::new();
    };
    let Ok(launch) = launch.canonicalize() else {
        return Vec::new();
    };
    let mut directories: Vec<PathBuf> = launch
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(&root))
        .map(Path::to_path_buf)
        .collect();
    directories.reverse();
    let mut found = Vec::new();
    for directory in directories {
        let Ok(binding) = crate::paths::WorkspaceBinding::capture(&directory) else {
            continue;
        };
        for (_, name, content, truncated, _) in
            binding.read_root_context_files(&["AGENTS.md", "CLAUDE.md"], MAX_ANCESTOR_CONTEXT_BYTES)
        {
            found.push((directory.clone(), name, content, truncated));
        }
    }
    found
}

/// Install the `user_instruction_files` opt-in used by later loads.
pub(crate) fn set_user_instruction_files(enabled: bool) {
    USER_INSTRUCTION_FILES.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// The compat user-level instruction files, in load order, under `home`:
/// Claude Code's `~/.claude/CLAUDE.md` and Codex's `~/.codex/AGENTS.md`.
fn user_instruction_candidates(home: &Path) -> [(String, PathBuf); 2] {
    [
        (
            "user ~/.claude/CLAUDE.md".to_owned(),
            home.join(".claude").join("CLAUDE.md"),
        ),
        (
            "user ~/.codex/AGENTS.md".to_owned(),
            home.join(".codex").join("AGENTS.md"),
        ),
    ]
}

/// Reads the compat user-level files under `home` into the root context.
fn load_user_instruction_files(
    home: &Path,
    budget: &mut ContextBudget,
    roots: &mut Vec<instructions::InstructionRoot>,
    agent_parts: &mut SmallVec<[String; 4]>,
) {
    for (label, path) in user_instruction_candidates(home) {
        if let Some((content, truncated, binding, relative, identity)) =
            load_captured_global_file(&path)
            && let Some(content) = budget.admit(&label, content, truncated)
        {
            roots.push(
                instructions::InstructionRoot::global(binding, relative, &content)
                    .with_identity(identity),
            );
            agent_parts.push(format!("# {label} ({})\n{content}", path.display()));
        }
    }
}

/// Smallest accepted combined context-file budget.
const MIN_CONTEXT_FILE_BUDGET: usize = 16 * 1024;

/// Combined context-file budget for this process, set at startup from the
/// model's window (mini-agent-59sgr). Defaults to the absolute cap.
static CONTEXT_FILE_BUDGET: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(MAX_ANCESTOR_CONTEXT_BYTES);

/// The combined budget for a context window: explicit
/// `context_files_max_bytes`, else as many bytes as the window has tokens
/// (about a quarter of the window at four bytes per token). Always within
/// 16 KiB..512 KiB.
pub(crate) fn context_file_budget_for(context_window: u64, explicit: Option<u64>) -> usize {
    let bytes = explicit.unwrap_or(context_window);
    usize::try_from(bytes)
        .unwrap_or(usize::MAX)
        .clamp(MIN_CONTEXT_FILE_BUDGET, MAX_ANCESTOR_CONTEXT_BYTES)
}

/// Install the combined context-file budget used by later loads.
pub(crate) fn set_context_file_budget(bytes: usize) {
    CONTEXT_FILE_BUDGET.store(
        bytes.clamp(MIN_CONTEXT_FILE_BUDGET, MAX_ANCESTOR_CONTEXT_BYTES),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// The running total of context-file bytes admitted into the prompt
/// (mini-agent-ag4ze).
struct ContextBudget {
    used: usize,
    limit: usize,
}

impl Default for ContextBudget {
    fn default() -> Self {
        // Unit tests run concurrently with startup tests that install a
        // process budget; they construct explicit budgets instead.
        #[cfg(not(test))]
        let limit = CONTEXT_FILE_BUDGET.load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        let limit = MAX_ANCESTOR_CONTEXT_BYTES;
        Self { used: 0, limit }
    }
}

impl ContextBudget {
    /// The part of `content` that fits in what remains, with a notice when it
    /// was cut, or `None` when it is empty or nothing remains.
    fn admit(&mut self, label: &str, content: String, truncated: bool) -> Option<String> {
        if content.trim().is_empty() {
            return None;
        }
        let limit = self.limit;
        let remaining = limit.saturating_sub(self.used);
        if remaining == 0 {
            tracing::warn!("context file {label} skipped: context files exceed {limit} bytes");
            return None;
        }
        if content.len() <= remaining && !truncated {
            self.used += content.len();
            return Some(content);
        }
        let mut end = remaining.min(content.len());
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        tracing::warn!(
            "context file {label} truncated to {end} bytes: context files exceed {limit} bytes"
        );
        self.used = limit;
        let mut kept = content;
        kept.truncate(end);
        kept.push_str(CONTEXT_TRUNCATION_NOTICE);
        Some(kept)
    }
}

/// Reads context only from the explicitly selected workspace root. Global
/// application context is loaded separately; parent directories outside the
/// workspace capability must never influence the prompt.
#[cfg(test)]
fn walk_context_files(
    workspace_root: Option<&Path>,
) -> (
    Option<String>,
    Option<String>,
    Vec<instructions::InstructionRoot>,
) {
    if let Some(workspace) =
        workspace_root.and_then(|root| crate::paths::WorkspaceBinding::capture(root).ok())
    {
        return walk_bound_context_files(&workspace);
    }
    let mut roots = Vec::new();
    let mut budget = ContextBudget::default();
    let agents = load_captured_global_file(&storage::agents_path()).and_then(
        |(content, truncated, binding, relative, identity)| {
            budget
                .admit("global AGENTS.md", content, truncated)
                .map(|content| {
                    roots.push(
                        instructions::InstructionRoot::global(binding, relative, &content)
                            .with_identity(identity),
                    );
                    format!("# Global AGENTS.md\n{content}")
                })
        },
    );
    #[cfg(feature = "archmd")]
    let architecture = load_captured_global_file(&storage::architecture_path()).and_then(
        |(content, truncated, _, _, _)| {
            budget
                .admit("global ARCHITECTURE.md", content, truncated)
                .map(|content| format!("# Global ARCHITECTURE.md\n{content}"))
        },
    );
    #[cfg(not(feature = "archmd"))]
    let architecture = None;
    (agents, architecture, roots)
}

#[cfg(test)]
mod repository_context_tests {
    use super::*;

    #[test]
    fn unbound_loader_does_not_read_context_above_selected_workspace() {
        let parent = std::env::temp_dir().join(format!(
            "mini-agent-context-boundary-{}",
            uuid::Uuid::new_v4()
        ));
        let workspace = parent.join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(parent.join("AGENTS.md"), "PARENT_CONTEXT_MARKER").unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "WORKSPACE_CONTEXT_MARKER").unwrap();

        let (agents, _, _) = walk_context_files(Some(&workspace));

        let agents = agents.expect("workspace AGENTS.md should be loaded");
        assert!(agents.contains("WORKSPACE_CONTEXT_MARKER"));
        assert!(!agents.contains("PARENT_CONTEXT_MARKER"));
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn nvnkx231_repository_ancestors_load_outermost_first_and_only_inside_a_repository() {
        let dir = crate::tests::OwnedTestDirectory::new("ancestor-instructions");
        let repo = dir.path().join("repo");
        let launch = repo.join("pkg/src");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&launch).unwrap();
        std::fs::write(repo.join("AGENTS.md"), "ROOT_RULES").unwrap();
        std::fs::write(repo.join("pkg/AGENTS.md"), "PKG_RULES").unwrap();
        std::fs::write(launch.join("AGENTS.md"), "LAUNCH_RULES").unwrap();
        // Above the repository: never read, repository or not.
        std::fs::write(dir.path().join("AGENTS.md"), "OUTSIDE_RULES").unwrap();

        let (agents, _, _) = walk_context_files(Some(&launch));
        let agents = agents.expect("instruction files load");
        let at = |marker: &str| {
            agents
                .find(marker)
                .unwrap_or_else(|| panic!("{marker}: {agents}"))
        };
        assert!(at("ROOT_RULES") < at("PKG_RULES") && at("PKG_RULES") < at("LAUNCH_RULES"));
        assert!(!agents.contains("OUTSIDE_RULES"));

        // Without a repository nothing above the launch directory loads.
        let plain = dir.path().join("plain/inner");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(dir.path().join("plain/AGENTS.md"), "PLAIN_PARENT").unwrap();
        let (agents, _, _) = walk_context_files(Some(&plain));
        assert!(agents.is_none_or(|text| !text.contains("PLAIN_PARENT")));

        // The switch turns the ancestors off again.
        set_repo_root_instruction_files(false);
        let (agents, _, _) = walk_context_files(Some(&launch));
        set_repo_root_instruction_files(true);
        let agents = agents.unwrap();
        assert!(agents.contains("LAUNCH_RULES") && !agents.contains("ROOT_RULES"));
    }

    #[test]
    fn nvnkx219_an_edited_instruction_file_is_noticed_once() {
        let dir = crate::tests::OwnedTestDirectory::new("instruction-reload");
        let workspace_dir = dir.path().join("ws");
        std::fs::create_dir_all(&workspace_dir).unwrap();
        std::fs::write(workspace_dir.join("AGENTS.md"), "RULES_A").unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(&workspace_dir).unwrap();
        let (agents, _, roots) = walk_bound_context_files(&workspace);
        assert!(agents.unwrap().contains("RULES_A"));
        assert!(change_notices(&roots).is_empty());
        std::fs::write(workspace_dir.join("AGENTS.md"), "RULES_B_LONGER").unwrap();
        let notices = change_notices(&roots);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("AGENTS.md changed on disk: /reload"));
        // The same change is reported only once.
        assert!(change_notices(&roots).is_empty());
        // A reload reads the new text and records the new identity.
        let (agents, _, roots) = walk_bound_context_files(&workspace);
        assert!(agents.unwrap().contains("RULES_B_LONGER"));
        assert!(change_notices(&roots).is_empty());
    }

    // mini-agent-ag4ze: one oversized file is cut to the byte cap, and nothing
    // after the cap is admitted.
    // mini-agent-59sgr: a 400 KiB AGENTS.md under a 128k window is cut to a
    // window-relative budget with a visible notice.
    #[test]
    fn a_large_context_file_is_truncated_to_a_window_relative_budget() {
        let limit = context_file_budget_for(128_000, None);
        assert_eq!(limit, 128_000);
        assert_eq!(
            context_file_budget_for(1_000_000, None),
            MAX_ANCESTOR_CONTEXT_BYTES
        );
        assert_eq!(
            context_file_budget_for(8_000, None),
            MIN_CONTEXT_FILE_BUDGET
        );
        assert_eq!(context_file_budget_for(128_000, Some(64 * 1024)), 64 * 1024);
        assert_eq!(
            context_file_budget_for(128_000, Some(u64::MAX)),
            MAX_ANCESTOR_CONTEXT_BYTES
        );
        let mut budget = ContextBudget { used: 0, limit };
        let admitted = budget
            .admit("AGENTS.md", "a".repeat(400 * 1024), false)
            .unwrap();
        assert_eq!(admitted.len(), limit + CONTEXT_TRUNCATION_NOTICE.len());
        assert!(admitted.ends_with(CONTEXT_TRUNCATION_NOTICE));
        assert!(CONTEXT_TRUNCATION_NOTICE.contains("context_files_max_bytes"));
    }

    #[test]
    fn a_single_oversized_context_file_is_truncated_to_the_cap() {
        let mut budget = ContextBudget {
            used: 0,
            limit: MAX_ANCESTOR_CONTEXT_BYTES,
        };
        let huge = "x".repeat(MAX_ANCESTOR_CONTEXT_BYTES + 10);
        let admitted = budget.admit("AGENTS.md", huge, false).unwrap();
        assert!(admitted.ends_with(CONTEXT_TRUNCATION_NOTICE));
        assert_eq!(
            admitted.len(),
            MAX_ANCESTOR_CONTEXT_BYTES + CONTEXT_TRUNCATION_NOTICE.len()
        );
        assert!(budget.admit("CLAUDE.md", "more".into(), false).is_none());

        // A read that was already cut is marked even when it fits exactly.
        let mut budget = ContextBudget {
            used: 0,
            limit: MAX_ANCESTOR_CONTEXT_BYTES,
        };
        let admitted = budget.admit("AGENTS.md", "short".into(), true).unwrap();
        assert_eq!(admitted, format!("short{CONTEXT_TRUNCATION_NOTICE}"));

        // Multi-byte text is cut on a character boundary.
        let mut budget = ContextBudget {
            used: MAX_ANCESTOR_CONTEXT_BYTES - 3,
            limit: MAX_ANCESTOR_CONTEXT_BYTES,
        };
        let admitted = budget.admit("CLAUDE.md", "éé".into(), false).unwrap();
        assert_eq!(admitted, format!("é{CONTEXT_TRUNCATION_NOTICE}"));
    }

    #[test]
    fn an_oversized_workspace_file_is_never_loaded_whole() {
        let workspace =
            std::env::temp_dir().join(format!("mini-agent-context-cap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("AGENTS.md"),
            "y".repeat(2 * MAX_ANCESTOR_CONTEXT_BYTES),
        )
        .unwrap();

        let (agents, _, _) = walk_context_files(Some(&workspace));
        let agents = agents.expect("the file is loaded, truncated");
        assert!(
            agents.len() <= MAX_ANCESTOR_CONTEXT_BYTES + 256,
            "{}",
            agents.len()
        );
        assert!(agents.ends_with(CONTEXT_TRUNCATION_NOTICE));

        let binding = crate::paths::WorkspaceBinding::capture(&workspace).unwrap();
        let (agents, _, _) = walk_bound_context_files(&binding);
        let agents = agents.expect("the bound loader truncates too");
        assert!(
            agents.len() <= MAX_ANCESTOR_CONTEXT_BYTES + 256,
            "{}",
            agents.len()
        );
        assert!(agents.ends_with(CONTEXT_TRUNCATION_NOTICE));
        std::fs::remove_dir_all(workspace).unwrap();
    }
}

#[cfg(test)]
mod file_read_diagnostic_tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs<T>(run: impl FnOnce() -> T) -> (T, String) {
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let value = tracing::subscriber::with_default(subscriber, run);
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        (value, log)
    }

    #[test]
    fn file_read_diagnostics_report_unreadable_global_and_workspace_files() {
        let root = crate::tests::OwnedTestDirectory::new("prompt-theme-read-diagnostics");
        let _environment = crate::tests::ScopedProcessEnv::set(&[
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
        let paths = crate::paths::process_paths_ref().unwrap();
        let workspace_dir = root.path().join("workspace");
        let project_prompts = workspace_dir.join(".mini-agent/prompts");
        for directory in [
            paths.prompts_dir(),
            paths.themes_dir(),
            project_prompts.clone(),
        ] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let global_bad = paths.prompts_dir().join("global-invalid.md");
        let theme_bad = paths.themes_dir().join("theme-invalid.json");
        let project_bad = project_prompts.join("project-invalid.md");
        for path in [&global_bad, &theme_bad, &project_bad] {
            std::fs::write(path, [0xff]).unwrap();
        }
        std::fs::write(paths.prompts_dir().join("global-valid.md"), "GLOBAL_VALID").unwrap();
        std::fs::write(paths.themes_dir().join("theme-valid.json"), "{}").unwrap();
        std::fs::write(project_prompts.join("project-valid.md"), "PROJECT_VALID").unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(&workspace_dir).unwrap();
        let ((prompts, themes), log) = capture_logs(|| {
            (
                prompts::load_for_workspace_binding(&workspace),
                themes::load(),
            )
        });
        assert_eq!(
            prompts.get("global-valid").map(String::as_str),
            Some("GLOBAL_VALID")
        );
        assert_eq!(
            prompts.get("project-valid").map(String::as_str),
            Some("PROJECT_VALID")
        );
        assert_eq!(themes.get("theme-valid").map(String::as_str), Some("{}"));
        assert!(!prompts.contains_key("global-invalid"));
        assert!(!prompts.contains_key("project-invalid"));
        assert!(!themes.contains_key("theme-invalid"));
        for path in [&global_bad, &theme_bad, &project_bad] {
            assert!(log.contains(path.to_str().unwrap()), "{log}");
        }
        assert!(log.contains("could not read prompt/theme file"), "{log}");
        assert!(
            log.contains("could not read workspace prompt file"),
            "{log}"
        );
        assert!(log.contains("WARN"), "{log}");
        assert!(!log.contains("GLOBAL_VALID"));
        assert!(!log.contains("PROJECT_VALID"));
    }

    #[test]
    fn file_read_diagnostics_distinguish_absent_directories_from_read_failures() {
        let root = crate::tests::OwnedTestDirectory::new("context-directory-diagnostics");
        let missing = root.path().join("missing");
        let (loaded, log) = capture_logs(|| load_dir_files(&missing, "md"));
        assert!(loaded.is_empty());
        assert!(
            log.is_empty(),
            "a missing optional directory is normal: {log}"
        );
        let not_directory = root.path().join("not-directory");
        std::fs::write(&not_directory, "fixture").unwrap();
        let (loaded, log) = capture_logs(|| load_dir_files(&not_directory, "md"));
        assert!(loaded.is_empty());
        assert!(
            log.contains("could not read prompt/theme directory"),
            "{log}"
        );
        assert!(log.contains(not_directory.to_str().unwrap()), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn file_read_diagnostics_report_rejected_workspace_symlink_without_reading_target() {
        let root = crate::tests::OwnedTestDirectory::new("workspace-prompt-symlink-diagnostic");
        std::fs::create_dir_all(root.path().join("prompts")).unwrap();
        std::fs::write(root.path().join("target.md"), "TARGET_MUST_NOT_BE_READ").unwrap();
        let link = root.path().join("prompts/link.md");
        std::os::unix::fs::symlink("../target.md", &link).unwrap();
        std::fs::write(root.path().join("prompts/good.md"), "good").unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
        let (loaded, log) = capture_logs(|| {
            workspace
                .read_relative_dir_files(Path::new("prompts"), "md")
                .unwrap()
        });
        assert_eq!(loaded, vec![("good".into(), "good".into())]);
        assert!(log.contains(link.to_str().unwrap()), "{log}");
        assert!(
            log.contains("could not read workspace prompt file"),
            "{log}"
        );
        assert!(!log.contains("TARGET_MUST_NOT_BE_READ"));
    }
}

#[cfg(test)]
mod startup_binding_load_tests {
    use super::*;

    #[test]
    fn binding_load_reads_prompt_directory_once_and_matches_rebind() {
        let root = crate::tests::OwnedTestDirectory::new("startup-binding-load");
        let workspace_root = root.path().join("workspace");
        std::fs::create_dir(&workspace_root).unwrap();
        // Canonical `MINI_AGENT_*_DIR` override names (see
        // `paths::process_override`); the stale `ZS_*` prefix matched no
        // override, so this test silently resolved real default path roots.
        let environment = [
            "MINI_AGENT_CONFIG_DIR",
            "MINI_AGENT_DATA_DIR",
            "MINI_AGENT_LOCAL_DATA_DIR",
            "MINI_AGENT_STATE_DIR",
            "MINI_AGENT_CACHE_DIR",
            "MINI_AGENT_CREDENTIALS_DIR",
        ]
        .map(|name| (name, Some(root.path().join(name).into_os_string())));
        let _environment = crate::tests::ScopedProcessEnv::set(&environment);
        let process = crate::paths::process_paths_ref().unwrap();
        crate::paths::prepare_storage_roots(process).unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap();

        PROMPT_DIR_READS.with(|reads| reads.set(0));
        let direct = load_for_binding(true, &workspace, false);
        assert_eq!(PROMPT_DIR_READS.with(|reads| reads.get()), 1);

        let rebound =
            load_for_workspace(true, Some(&workspace_root)).for_workspace_binding(true, &workspace);
        assert_eq!(
            direct
                .prompts
                .keys()
                .collect::<std::collections::BTreeSet<_>>(),
            rebound
                .prompts
                .keys()
                .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(direct.workspace_root, rebound.workspace_root);
        assert_eq!(
            direct
                .agent_definitions
                .keys()
                .collect::<std::collections::BTreeSet<_>>(),
            rebound
                .agent_definitions
                .keys()
                .collect::<std::collections::BTreeSet<_>>()
        );
    }
}

#[cfg(test)]
mod claude_layout_tests {
    use super::*;

    fn bound(root: &Path) -> crate::paths::WorkspaceBinding {
        crate::paths::WorkspaceBinding::capture(root).unwrap()
    }

    // mini-agent-dzrup: `.claude/CLAUDE.md` and unconditional `.claude/rules`
    // files join the root context; `paths:`-scoped rules do not, and are
    // registered as scoped roots for first-touch delivery.
    #[test]
    fn claude_directory_files_load_and_scoped_rules_are_held_back() {
        let root = crate::tests::OwnedTestDirectory::new("claude-layout-walk");
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(workspace.join(".claude/rules/deep")).unwrap();
        std::fs::write(workspace.join("CLAUDE.md"), "ROOT_CLAUDE").unwrap();
        std::fs::write(workspace.join(".claude/CLAUDE.md"), "DOT_CLAUDE").unwrap();
        std::fs::write(
            workspace.join(".claude/rules/style.md"),
            "---\ndescription: style\n---\nALWAYS_RULE\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join(".claude/rules/deep/api.md"),
            "---\npaths:\n  - \"src/api/**\"\n---\nSCOPED_RULE_BODY\n",
        )
        .unwrap();
        std::fs::write(workspace.join(".claude/rules/notes.txt"), "NOT_MARKDOWN").unwrap();
        let (agents, _, roots) = walk_bound_context_files(&bound(&workspace));
        let agents = agents.unwrap();
        for expected in ["ROOT_CLAUDE", "DOT_CLAUDE", "ALWAYS_RULE"] {
            assert!(agents.contains(expected), "{expected}: {agents}");
        }
        assert!(agents.contains("# .claude/CLAUDE.md ("), "{agents}");
        assert!(agents.contains("# .claude/rules/style.md ("), "{agents}");
        assert!(
            !agents.contains("description: style"),
            "frontmatter stripped"
        );
        assert!(
            !agents.contains("SCOPED_RULE_BODY") && !agents.contains("NOT_MARKDOWN"),
            "{agents}"
        );
        assert_eq!(roots.len(), 4, "{roots:?}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_rules_and_directories_are_not_followed() {
        let root = crate::tests::OwnedTestDirectory::new("claude-layout-symlink");
        let workspace = root.path().join("ws");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(workspace.join(".claude/rules")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), "OUTSIDE_SECRET").unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.md"),
            workspace.join(".claude/rules/link.md"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join(".claude/rules/dir")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.md"),
            workspace.join(".claude/CLAUDE.md"),
        )
        .unwrap();
        let (agents, _, roots) = walk_bound_context_files(&bound(&workspace));
        assert!(
            !agents.unwrap_or_default().contains("OUTSIDE_SECRET"),
            "a symlink must not smuggle outside text into the prompt"
        );
        assert!(roots.is_empty());
    }

    #[test]
    fn rule_discovery_is_bounded() {
        let root = crate::tests::OwnedTestDirectory::new("claude-layout-bounds");
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(workspace.join(".claude/rules")).unwrap();
        for index in 0..(rules::MAX_RULE_FILES + 20) {
            std::fs::write(
                workspace.join(format!(".claude/rules/r{index:03}.md")),
                format!("RULE_{index:03}"),
            )
            .unwrap();
        }
        let (agents, _, roots) = walk_bound_context_files(&bound(&workspace));
        let agents = agents.unwrap();
        assert_eq!(roots.len(), rules::MAX_RULE_FILES);
        assert!(agents.contains("RULE_000") && !agents.contains("RULE_083"));
        assert!(agents.contains("Rule discovery notices"), "{agents}");
    }

    fn rules_fixture(name: &str) -> (crate::tests::OwnedTestDirectory, PathBuf) {
        let root = crate::tests::OwnedTestDirectory::new(name);
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(workspace.join(".claude/rules")).unwrap();
        (root, workspace)
    }

    // mini-agent-z8719: a dropped rule is named with the limit that dropped
    // it, and which rules survive does not depend on creation order.
    #[test]
    fn truncated_rules_are_reported_and_the_survivors_are_sorted() {
        let (_root, workspace) = rules_fixture("rules-notice");
        for index in (0..(rules::MAX_RULE_FILES + 3)).rev() {
            std::fs::write(
                workspace.join(format!(".claude/rules/r{index:03}.md")),
                format!("RULE_{index:03}"),
            )
            .unwrap();
        }
        let (agents, _, _) = walk_bound_context_files_in(&bound(&workspace), None, None);
        let agents = agents.unwrap();
        assert!(agents.contains("RULE_063") && !agents.contains("RULE_064"));
        assert!(agents.contains("# Rule discovery notices"), "{agents}");
        assert!(
            agents.contains("3 rule files")
                && agents.contains("r064.md")
                && agents.contains("64 files (limit)"),
            "{agents}"
        );
    }

    #[test]
    fn oversized_or_broken_scope_never_becomes_an_always_on_rule() {
        let (_root, workspace) = rules_fixture("rules-scope");
        let rules_dir = workspace.join(".claude/rules");
        std::fs::write(
            rules_dir.join("big.md"),
            format!(
                "---\npaths: [\"src/**\"]\nx: {}\n---\nBIG_SCOPED_BODY",
                "y".repeat(8192)
            ),
        )
        .unwrap();
        std::fs::write(
            rules_dir.join("bad.md"),
            "---\npaths: [unterminated\n---\nBAD_SCOPED_BODY",
        )
        .unwrap();
        std::fs::write(rules_dir.join("ok.md"), "OK_BODY").unwrap();
        let (agents, _, roots) = walk_bound_context_files_in(&bound(&workspace), None, None);
        let agents = agents.unwrap();
        assert!(agents.contains("OK_BODY"));
        assert!(
            !agents.contains("BIG_SCOPED_BODY")
                && !agents.contains("BAD_SCOPED_BODY")
                && !agents.contains("yyyy"),
            "{agents}"
        );
        assert!(
            agents.contains("rule .claude/rules/big.md skipped"),
            "{agents}"
        );
        assert!(
            agents.contains("rule .claude/rules/bad.md skipped"),
            "{agents}"
        );
        assert_eq!(roots.len(), 1);
    }

    #[test]
    fn entry_cap_is_deterministic_and_reported() {
        let (_root, workspace) = rules_fixture("rules-entry-cap");
        let dir = workspace.join(".claude/rules");
        for index in 0..5 {
            std::fs::write(dir.join(format!("a{index}.md")), format!("A_{index}")).unwrap();
        }
        let (scan, _) = rule_scan::scan(
            &bound(&workspace),
            Path::new(rules::RULES_DIR),
            None,
            None,
            rule_scan::Limits {
                depth: 4,
                entries: 3,
                files: 64,
            },
        );
        assert_eq!(scan.files.len(), 3);
        // The survivors are the first three in sorted order, whatever order
        // the filesystem listed them in (mini-agent-vbb4t).
        let survivors: Vec<_> = scan
            .files
            .iter()
            .map(|file| file.display.display().to_string())
            .collect();
        assert_eq!(
            survivors,
            [
                ".claude/rules/a0.md",
                ".claude/rules/a1.md",
                ".claude/rules/a2.md"
            ]
        );
        assert!(
            scan.notes.iter().any(|note| note.contains("from a3.md")),
            "{:?}",
            scan.notes
        );
        assert!(
            scan.notes
                .iter()
                .any(|note| note.contains("3 directory entries")),
            "{:?}",
            scan.notes
        );
        let (deep, _) = rule_scan::scan(
            &bound(&workspace),
            Path::new(rules::RULES_DIR),
            None,
            None,
            rule_scan::Limits {
                depth: 1,
                entries: 100,
                files: 64,
            },
        );
        assert_eq!(deep.files.len(), 5);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (deep, _) = rule_scan::scan(
            &bound(&workspace),
            Path::new(rules::RULES_DIR),
            None,
            None,
            rule_scan::Limits {
                depth: 1,
                entries: 100,
                files: 64,
            },
        );
        assert!(
            deep.notes
                .iter()
                .any(|note| note.contains("deeper than 1 levels"))
        );
    }

    // mini-agent-zyifs: user-level rules load only with the opt-in home, with
    // the project's rule limits, and the link policy is closed by default.
    #[cfg(unix)]
    #[test]
    fn user_rules_and_in_scope_symlinks_load_only_with_the_opt_in() {
        let root = crate::tests::OwnedTestDirectory::new("rules-user-links");
        let home = root.path().join("home");
        let workspace = root.path().join("ws");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(home.join(".claude/rules/team")).unwrap();
        std::fs::create_dir_all(workspace.join(".claude/rules")).unwrap();
        std::fs::create_dir_all(workspace.join("shared")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(home.join(".claude/rules/personal.md"), "USER_RULE").unwrap();
        std::fs::write(
            home.join(".claude/rules/team/scoped.md"),
            "---\npaths: [\"src/**\"]\n---\nUSER_SCOPED",
        )
        .unwrap();
        std::fs::write(workspace.join("shared/one.md"), "SHARED_IN_WORKSPACE").unwrap();
        std::fs::write(outside.join("secret.md"), "OUTSIDE_SECRET").unwrap();
        std::fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(home.join(".claude/creds.md"), "HOME_NOT_RULES").unwrap();
        let rules = workspace.join(".claude/rules");
        std::os::unix::fs::symlink(workspace.join("shared/one.md"), rules.join("one.md")).unwrap();
        std::os::unix::fs::symlink(workspace.join("shared"), rules.join("dir")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude/rules/team"), rules.join("team")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), rules.join("out.md")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude/creds.md"), rules.join("creds.md")).unwrap();
        std::os::unix::fs::symlink(&rules, rules.join("loop")).unwrap();

        // Default closed: nothing from home, links leaving the workspace are
        // skipped with a notice naming the opt-in; links inside it load
        // without any opt-in (mini-agent-fddr2).
        let (agents, _, roots) = walk_bound_context_files_in(&bound(&workspace), None, None);
        let agents = agents.unwrap();
        for hidden in ["USER_RULE", "OUTSIDE_SECRET", "USER_SCOPED"] {
            assert!(!agents.contains(hidden), "{hidden}: {agents}");
        }
        assert!(agents.contains("SHARED_IN_WORKSPACE"), "{agents}");
        assert_eq!(roots.len(), 1, "{roots:?}");
        assert!(
            agents.contains("rule symlink .claude/rules/out.md skipped"),
            "{agents}"
        );
        assert!(agents.contains("rule_external_symlinks"), "{agents}");

        // Opted in.
        let (agents, _, roots) = walk_bound_context_files_in(&bound(&workspace), Some(&home), None);
        let agents = agents.unwrap();
        assert!(
            agents.contains("# user ~/.claude/rules/personal.md"),
            "{agents}"
        );
        assert!(agents.contains("USER_RULE"));
        assert!(
            agents.contains("SHARED_IN_WORKSPACE"),
            "workspace link target: {agents}"
        );
        assert!(
            !agents.contains("OUTSIDE_SECRET") && !agents.contains("HOME_NOT_RULES"),
            "targets outside the workspace and ~/.claude/rules stay refused: {agents}"
        );
        assert!(
            agents.contains("rule symlink .claude/rules/out.md skipped"),
            "{agents}"
        );
        assert!(
            agents.contains("rule symlink .claude/rules/creds.md skipped"),
            "{agents}"
        );
        assert!(
            !agents.contains("USER_SCOPED"),
            "scoped rules are held back"
        );
        // personal.md, one.md (deduped with dir/one.md) and team/scoped.md
        // (deduped with the link to it).
        assert_eq!(roots.len(), 3, "{roots:?}");
    }

    // mini-agent-fddr2: external rule symlinks are an opt-in, contained to the
    // opted-in root, never `.git`, markdown only.
    #[cfg(unix)]
    #[test]
    fn external_rule_symlinks_are_opt_in_and_contained() {
        let root = crate::tests::OwnedTestDirectory::new("rules-external-links");
        let home = root.path().join("home");
        let workspace = root.path().join("ws");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(home.join("dotfiles/rules/sub")).unwrap();
        std::fs::create_dir_all(home.join("repo/.git")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(workspace.join(".claude/rules")).unwrap();
        std::fs::write(home.join("dotfiles/rules/shared.md"), "DOTFILES_RULE").unwrap();
        std::fs::write(home.join("dotfiles/rules/sub/deep.md"), "DOTFILES_DEEP").unwrap();
        std::fs::write(home.join("dotfiles/notes.txt"), "NOT_MARKDOWN_TARGET").unwrap();
        std::fs::write(home.join("repo/.git/hook.md"), "GIT_INTERNALS").unwrap();
        std::fs::write(elsewhere.join("away.md"), "AWAY_FROM_HOME").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join("dotfiles/rules/escape")).unwrap();
        let rules = workspace.join(".claude/rules");
        std::os::unix::fs::symlink(home.join("dotfiles/rules"), rules.join("team")).unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/notes.txt"), rules.join("n.md")).unwrap();
        std::os::unix::fs::symlink(home.join("repo/.git/hook.md"), rules.join("git.md")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("away.md"), rules.join("away.md")).unwrap();

        // Closed by default: nothing external loads, each link is reported.
        let (agents, _, _) = walk_bound_context_files_in(&bound(&workspace), None, None);
        let agents = agents.unwrap_or_default();
        for hidden in [
            "DOTFILES_RULE",
            "DOTFILES_DEEP",
            "GIT_INTERNALS",
            "AWAY_FROM_HOME",
        ] {
            assert!(!agents.contains(hidden), "{hidden}: {agents}");
        }
        assert!(
            agents.contains("rule symlink .claude/rules/team skipped"),
            "{agents}"
        );

        // Opted in: the home directory is the containment root.
        let (agents, _, roots) = walk_bound_context_files_in(&bound(&workspace), None, Some(&home));
        let agents = agents.unwrap();
        assert!(agents.contains("DOTFILES_RULE"), "{agents}");
        assert!(agents.contains("DOTFILES_DEEP"), "{agents}");
        assert!(
            agents.contains("# external .claude/rules/team/shared.md"),
            "{agents}"
        );
        for hidden in ["GIT_INTERNALS", "AWAY_FROM_HOME", "NOT_MARKDOWN_TARGET"] {
            assert!(!agents.contains(hidden), "{hidden}: {agents}");
        }
        assert!(
            agents.contains("rule symlink .claude/rules/away.md skipped"),
            "{agents}"
        );
        assert!(
            agents.contains("rule symlink .claude/rules/git.md skipped"),
            "{agents}"
        );
        // A link inside an external directory that leaves the root is refused too.
        assert!(
            agents.contains("rule symlink .claude/rules/team/escape skipped"),
            "{agents}"
        );
        assert_eq!(roots.len(), 2, "{roots:?}");
    }

    // mini-agent-uyghh: a symlinked rules directory is resolved under the same
    // policy or reported, never silently ignored.
    #[cfg(unix)]
    #[test]
    fn symlinked_rules_roots_load_or_are_reported() {
        let root = crate::tests::OwnedTestDirectory::new("rules-root-links");
        let home = root.path().join("home");
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(home.join("dotfiles/rules")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(workspace.join(".claude")).unwrap();
        std::fs::create_dir_all(workspace.join("shared-rules")).unwrap();
        std::fs::write(workspace.join("shared-rules/in.md"), "WORKSPACE_ROOT_LINK").unwrap();
        std::fs::write(home.join("dotfiles/rules/user.md"), "STOW_USER_RULE").unwrap();
        std::os::unix::fs::symlink(
            workspace.join("shared-rules"),
            workspace.join(".claude/rules"),
        )
        .unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/rules"), home.join(".claude/rules"))
            .unwrap();

        // In-workspace root link loads by default; the stow-style user root
        // is reported with the opt-in that would allow it.
        let (agents, _, _) = walk_bound_context_files_in(&bound(&workspace), Some(&home), None);
        let agents = agents.unwrap();
        assert!(agents.contains("WORKSPACE_ROOT_LINK"), "{agents}");
        assert!(!agents.contains("STOW_USER_RULE"), "{agents}");
        assert!(
            agents
                .contains("user rule directory ~/.claude/rules is a symlink and was not followed"),
            "{agents}"
        );
        assert!(agents.contains("rule_external_symlinks"), "{agents}");

        // Opted in: the user's rules directory resolves through the link.
        let (agents, _, _) =
            walk_bound_context_files_in(&bound(&workspace), Some(&home), Some(&home));
        let agents = agents.unwrap();
        assert!(agents.contains("STOW_USER_RULE"), "{agents}");
        assert!(agents.contains("# external rules/user.md"), "{agents}");

        // A project rules root linking outside the opted-in root is refused.
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("away.md"), "AWAY_ROOT").unwrap();
        std::fs::remove_file(workspace.join(".claude/rules")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, workspace.join(".claude/rules")).unwrap();
        let (agents, _, _) =
            walk_bound_context_files_in(&bound(&workspace), Some(&home), Some(&home));
        let agents = agents.unwrap();
        assert!(!agents.contains("AWAY_ROOT"), "{agents}");
        assert!(
            agents.contains("rule directory .claude/rules is a symlink and was not followed"),
            "{agents}"
        );
    }

    // mini-agent-8g87g: project instruction files are admitted before user
    // rules, and a rule dropped for budget is named in the notices.
    #[cfg(unix)]
    #[test]
    fn user_rules_cannot_starve_project_files_and_budget_skips_are_reported() {
        let root = crate::tests::OwnedTestDirectory::new("rules-budget");
        let home = root.path().join("home");
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(home.join(".claude/rules")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "PROJECT_AGENTS_BODY").unwrap();
        std::fs::write(workspace.join("CLAUDE.md"), "PROJECT_CLAUDE_BODY").unwrap();
        std::fs::write(
            home.join(".claude/rules/a_big.md"),
            "U".repeat(MAX_ANCESTOR_CONTEXT_BYTES + 1000),
        )
        .unwrap();
        std::fs::write(home.join(".claude/rules/b_dropped.md"), "DROPPED_BODY").unwrap();
        let (agents, _, _) = walk_bound_context_files_in(&bound(&workspace), Some(&home), None);
        let agents = agents.unwrap();
        assert!(agents.contains("PROJECT_AGENTS_BODY"), "{agents}");
        assert!(agents.contains("PROJECT_CLAUDE_BODY"), "{agents}");
        assert!(!agents.contains("DROPPED_BODY"), "{agents}");
        let notices = agents.split("# Rule discovery notices").nth(1).unwrap();
        assert!(
            notices
                .contains("rule user ~/.claude/rules/b_dropped.md skipped: context files exceed"),
            "{notices}"
        );
    }

    // mini-agent-4l9rf: the user-level compat files load in a fixed order from
    // a home directory, under the shared budget, and never by default.
    #[cfg(unix)]
    #[test]
    fn user_instruction_files_load_in_order_and_are_closed_by_default() {
        let root = crate::tests::OwnedTestDirectory::new("user-instruction-files");
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(home.join(".claude/CLAUDE.md"), "HOME_CLAUDE_RULES").unwrap();
        std::fs::write(home.join(".codex/AGENTS.md"), "HOME_CODEX_RULES").unwrap();

        let mut roots = Vec::new();
        let mut parts: SmallVec<[String; 4]> = SmallVec::new();
        let mut budget = ContextBudget {
            used: 0,
            limit: MAX_ANCESTOR_CONTEXT_BYTES,
        };
        load_user_instruction_files(&home, &mut budget, &mut roots, &mut parts);
        assert_eq!(roots.len(), 2);
        assert!(
            parts[0].starts_with("# user ~/.claude/CLAUDE.md"),
            "{parts:?}"
        );
        assert!(parts[0].contains("HOME_CLAUDE_RULES"));
        assert!(
            parts[1].starts_with("# user ~/.codex/AGENTS.md"),
            "{parts:?}"
        );

        // The shared budget applies: a spent budget admits nothing.
        let mut roots = Vec::new();
        let mut parts: SmallVec<[String; 4]> = SmallVec::new();
        let mut spent = ContextBudget {
            used: 10,
            limit: 10,
        };
        load_user_instruction_files(&home, &mut spent, &mut roots, &mut parts);
        assert!(roots.is_empty() && parts.is_empty());

        // Default closed: with HOME pointing at the files and no opt-in the
        // workspace walk never reads them.
        let _environment =
            crate::tests::ScopedProcessEnv::set(&[("HOME", Some(home.clone().into_os_string()))]);
        assert!(!USER_INSTRUCTION_FILES.load(std::sync::atomic::Ordering::Relaxed));
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "PROJECT_RULES").unwrap();
        let (agents, _, _) = walk_bound_context_files(&bound(&workspace));
        let agents = agents.unwrap();
        assert!(agents.contains("PROJECT_RULES"));
        assert!(
            !agents.contains("HOME_CLAUDE_RULES") && !agents.contains("HOME_CODEX_RULES"),
            "{agents}"
        );
    }
}
