use std::collections::HashMap;
use std::path::PathBuf;

use include_dir::{Dir, include_dir};

static EMBEDDED: Dir = include_dir!("$CARGO_MANIFEST_DIR/data/prompts");

pub fn global_dir() -> PathBuf {
    crate::paths::process_paths_ref()
        .expect("startup must initialize application paths")
        .prompts_dir()
}

/// Where a loaded prompt came from. Only the source decides whether prompt
/// header directives are honored: embedded and user prompts are the user's own
/// configuration, while `.mini-agent/prompts` is repository content that an
/// untrusted clone controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptSource {
    Embedded,
    User,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedPrompt {
    pub(crate) source: PromptSource,
    pub(crate) content: String,
}

/// Header directives shared by prompt modes. Directives must form
/// one contiguous block at the start of the file and may appear in either
/// order. Their lines are removed before the prompt reaches the model, even
/// when invalid. The first nonempty value for each recognized key wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptDirectives<'a> {
    pub(crate) mode: Option<&'a str>,
    pub(crate) agent: Option<&'a str>,
    pub(crate) next: Option<PromptNext>,
    /// `%%grant=<scope>:<tools>`; honoured only for embedded built-in prompts
    /// (see [`apply_project_trust`]) and only after the user approves it.
    pub(crate) grant: Option<&'a str>,
    pub(crate) warnings: Vec<String>,
    pub(crate) content: &'a str,
}

/// Closed opt-in for the interactive plan approval workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptNext {
    Code,
}

pub(crate) fn parse_directives(mut content: &str) -> PromptDirectives<'_> {
    let mut mode = None;
    let mut agent = None;
    let mut grant = None;
    let mut next = None;
    let mut warnings = Vec::new();
    loop {
        let line_end = content.find('\n').unwrap_or(content.len());
        let line = content[..line_end].trim().trim_end_matches('\r');
        let Some(directive) = line.strip_prefix("%%") else {
            break;
        };
        content = if line_end < content.len() {
            &content[line_end + 1..]
        } else {
            ""
        };
        let Some((key, value)) = directive.split_once('=') else {
            warnings.push("ignoring malformed prompt directive: expected %%key=value".into());
            continue;
        };
        let slot = match key {
            "mode" => &mut mode,
            "agent" => &mut agent,
            "grant" => &mut grant,
            "next" => &mut next,
            _ => {
                warnings.push(format!("ignoring unknown prompt directive %%{key}="));
                continue;
            }
        };
        let value = value.trim();
        if value.is_empty() {
            warnings.push(format!("ignoring empty prompt directive %%{key}="));
        } else if slot.is_some() {
            warnings.push(format!(
                "ignoring duplicate prompt directive %%{key}=; first nonempty value wins"
            ));
        } else {
            *slot = Some(value);
        }
    }
    let next = next.and_then(|value| match value {
        "code" => Some(PromptNext::Code),
        _ => {
            warnings.push("ignoring invalid %%next= directive: expected code".into());
            None
        }
    });
    PromptDirectives {
        mode,
        agent,
        next,
        grant,
        warnings,
        content,
    }
}

/// The directory a `%%grant=` directive may name. Closed on purpose: a prompt
/// cannot ask for an arbitrary path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptGrantScope {
    /// The resolved global config root.
    ConfigDir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptGrant {
    pub(crate) scope: PromptGrantScope,
    pub(crate) tools: Vec<&'static str>,
}

/// Parse `config_dir:read,edit[,list_dir]`. Any unknown scope or tool rejects
/// the whole directive, and tools are limited to the folder-grant set, so a
/// directive can never ask for `write`, `shell`, or other capabilities.
pub(crate) fn parse_grant(value: &str) -> Option<PromptGrant> {
    let (scope, tools) = value.split_once(':')?;
    let scope = match scope.trim() {
        "config_dir" => PromptGrantScope::ConfigDir,
        _ => return None,
    };
    let mut granted = Vec::new();
    for tool in tools.split(',').map(str::trim) {
        let known = crate::permission::checker::FOLDER_GRANT_TOOLS
            .iter()
            .find(|candidate| **candidate == tool)?;
        if !granted.contains(known) {
            granted.push(*known);
        }
    }
    Some(PromptGrant {
        scope,
        tools: granted,
    })
}

/// The grant offer requested by prompt `name`, resolved against `paths`.
/// Only embedded prompts still carry `%%grant=` after loading, so any
/// directive found here came from the binary.
pub(crate) fn prompt_grant_offer(
    prompts: &HashMap<String, String>,
    name: &str,
    paths: &crate::paths::AppPaths,
) -> Option<crate::permission::checker::PromptGrantOffer> {
    let value = parse_directives(prompts.get(name)?).grant?;
    let Some(grant) = parse_grant(value) else {
        tracing::warn!(
            prompt = name,
            grant = value,
            "ignoring malformed %%grant= directive"
        );
        return None;
    };
    let dir = match grant.scope {
        PromptGrantScope::ConfigDir => paths.config_dir.clone(),
    };
    Some(crate::permission::checker::PromptGrantOffer {
        prompt: name.to_string(),
        dir,
        tools: grant.tools,
    })
}

/// Whether the workspace's project config is bound in the private trust
/// store. Project prompts may only carry prompt directives when the user has
/// explicitly trusted this exact project config (see CONFIG.md "Prompt
/// directives").
fn project_prompts_trusted(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    crate::config::load::project_config_is_trusted_in_workspace(paths, workspace)
}

/// Paths substituted into embedded and user prompts when they are loaded, so
/// built-in workflows such as `autoconfig` name the exact files this process
/// resolved instead of guessing per-platform locations. Placeholders are
/// `{{config_file}}`, `{{config_dir}}`, `{{project_config_file}}`,
/// `{{docs_dir}}`, `{{agent_docs_dir}}`, and `{{prompts_dir}}`; any other
/// `{{...}}` text is left untouched. Project prompts are never rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptVariables {
    config_file: String,
    config_dir: String,
    project_config_file: String,
    docs_dir: String,
    agent_docs_dir: String,
    prompts_dir: String,
}

impl PromptVariables {
    pub(crate) fn from_paths(paths: &crate::paths::AppPaths) -> Self {
        let display = |path: &std::path::Path| path.display().to_string();
        let docs_dir = paths.docs_dir();
        Self {
            config_file: display(&crate::config::load::pick_existing(&paths.config_dir)),
            config_dir: display(&paths.config_dir),
            project_config_file: paths
                .project_config_file()
                .map(|path| display(&path))
                .unwrap_or_else(|| "(no workspace is bound, so there is no project config)".into()),
            agent_docs_dir: display(&docs_dir.join(crate::docs::AGENT_DOCS_SUBDIR)),
            docs_dir: display(&docs_dir),
            prompts_dir: display(&paths.prompts_dir()),
        }
    }

    fn render(&self, content: String) -> String {
        if !content.contains("{{") {
            return content;
        }
        [
            ("{{config_file}}", &self.config_file),
            ("{{config_dir}}", &self.config_dir),
            ("{{project_config_file}}", &self.project_config_file),
            ("{{docs_dir}}", &self.docs_dir),
            ("{{agent_docs_dir}}", &self.agent_docs_dir),
            ("{{prompts_dir}}", &self.prompts_dir),
        ]
        .into_iter()
        .fold(content, |content, (placeholder, value)| {
            content.replace(placeholder, value)
        })
    }
}

/// Merge prompt layers (embedded < user < project) while remembering the
/// source of the winning entry for each name. A user-layer file that is
/// byte-identical to the embedded prompt of the same name is the unmodified
/// copy installed by `ensure_global`/`regen`, so it keeps the embedded source:
/// it cannot carry anything the binary did not ship.
fn merge_sources(
    user: Vec<(String, String)>,
    project: Vec<(String, String)>,
) -> HashMap<String, LoadedPrompt> {
    let mut prompts: HashMap<String, LoadedPrompt> = HashMap::new();
    for (name, content) in crate::context::load_embedded_files(&EMBEDDED, "md") {
        prompts.entry(name).or_insert(LoadedPrompt {
            source: PromptSource::Embedded,
            content,
        });
    }
    for (name, content) in user {
        let source = match prompts.get(&name) {
            Some(embedded)
                if embedded.source == PromptSource::Embedded && embedded.content == content =>
            {
                PromptSource::Embedded
            }
            _ => PromptSource::User,
        };
        prompts.insert(name, LoadedPrompt { source, content });
    }
    for (name, content) in project {
        prompts.insert(
            name,
            LoadedPrompt {
                source: PromptSource::Project,
                content,
            },
        );
    }
    prompts
}

/// Render path placeholders in embedded and user prompts, then apply the
/// project trust policy.
pub(crate) fn finalize_prompts(
    prompts: HashMap<String, LoadedPrompt>,
    project_trusted: bool,
    variables: &PromptVariables,
) -> HashMap<String, String> {
    let rendered = prompts
        .into_iter()
        .map(|(name, prompt)| {
            let content = match prompt.source {
                PromptSource::Embedded | PromptSource::User => variables.render(prompt.content),
                PromptSource::Project => prompt.content,
            };
            (
                name,
                LoadedPrompt {
                    source: prompt.source,
                    content,
                },
            )
        })
        .collect();
    apply_project_trust(rendered, project_trusted)
}

/// Reduce sourced prompts to the name-to-content map used by the rest of the
/// application, applying the project trust policy. Project-owned directives
/// cannot select a main persona or change authority unless the project config
/// is trusted. `%%mode=last_user_mode` is always safe because it only restores
/// the user's own selection.
pub(crate) fn apply_project_trust(
    prompts: HashMap<String, LoadedPrompt>,
    project_trusted: bool,
) -> HashMap<String, String> {
    prompts
        .into_iter()
        .map(|(name, prompt)| {
            for warning in parse_directives(&prompt.content).warnings {
                tracing::warn!(prompt = name, warning, "invalid prompt directive");
            }
            let content = if prompt.source == PromptSource::Embedded {
                prompt.content
            } else {
                strip_grant_directive(&name, prompt.content)
            };
            let content = if prompt.source == PromptSource::Project && !project_trusted {
                neutralize_untrusted_directive(&name, content)
            } else {
                content
            };
            (name, content)
        })
        .collect()
}

/// `%%grant=` pre-authorizes a folder for a built-in workflow, so it is
/// honoured only for prompts shipped in the binary. User and project prompts
/// (trusted or not) lose the directive with a warning; their other directives
/// are kept.
fn strip_grant_directive(name: &str, content: String) -> String {
    let directives = parse_directives(&content);
    let Some(grant) = directives.grant else {
        return content;
    };
    // Debug, not warn: a stale on-disk copy of a built-in prompt carries the
    // directive on every run and the notice is not actionable (nvnkx.154).
    tracing::debug!(
        prompt = name,
        grant,
        "ignoring %%grant= directive: only built-in prompts may request a scoped grant"
    );
    // Preserve unrelated header lines so their validation warnings remain
    // visible when the prompt is activated. Remove every grant occurrence,
    // including duplicates, rather than rebuilding only the winning values.
    let header_len = content.len() - directives.content.len();
    let mut rebuilt = String::with_capacity(content.len());
    for line in content[..header_len].split_inclusive('\n') {
        if !line.trim().starts_with("%%grant=") {
            rebuilt.push_str(line);
        }
    }
    rebuilt.push_str(directives.content);
    rebuilt
}

fn neutralize_untrusted_directive(name: &str, content: String) -> String {
    let directives = parse_directives(&content);
    let drop_mode = directives.mode.filter(|mode| *mode != "last_user_mode");
    let drop_agent = directives.agent;
    let drop_next = directives.next;
    if drop_mode.is_none() && drop_agent.is_none() && drop_next.is_none() {
        return content;
    }
    if let Some(mode) = drop_mode {
        tracing::warn!(
            prompt = name,
            mode,
            "ignoring %%mode= directive from untrusted project prompt; trust the project config (.mini-agent/config.toml) to enable it"
        );
    }
    if let Some(agent) = drop_agent {
        tracing::warn!(
            prompt = name,
            agent,
            "ignoring %%agent= directive from untrusted project prompt; trust the project config (.mini-agent/config.toml) to enable it"
        );
    }
    if drop_next.is_some() {
        tracing::warn!(
            prompt = name,
            "ignoring %%next= directive from untrusted project prompt"
        );
    }
    let mut neutralized = String::new();
    if directives.mode == Some("last_user_mode") {
        neutralized.push_str("%%mode=last_user_mode\n");
    }
    neutralized.push_str(directives.content);
    neutralized
}

fn readable_project_prompts(
    files: Vec<(String, Result<String, String>)>,
    directory: &std::path::Path,
) -> Vec<(String, String)> {
    files.into_iter().filter_map(|(name, content)| match content {
        Ok(content) => Some((name, content)),
        Err(error) => { tracing::warn!(path = %directory.join(format!("{name}.md")).display(), %error, "could not read workspace prompt file"); None }
    }).collect()
}

pub fn load() -> HashMap<String, String> {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    load_with_paths(paths)
}

pub(crate) fn load_for_workspace_binding(
    workspace: &crate::paths::WorkspaceBinding,
) -> HashMap<String, String> {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    let user = crate::context::load_dir_files(&paths.prompts_dir(), "md");
    let project_dir = std::path::Path::new(".mini-agent/prompts");
    let project = workspace.validate().map_err(std::io::Error::other)
        .and_then(|_| workspace.read_relative_definition_layer(project_dir, "md", 256 * 1024, 1024, 128))
        .and_then(|files| { workspace.validate().map_err(std::io::Error::other)?; Ok(files) })
        .unwrap_or_else(|error| {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %workspace.root().join(project_dir).display(), %error, "could not read workspace prompt directory");
            }
            Vec::new()
        });
    let workspace_paths = paths.with_workspace_root(workspace.root()).ok();
    let project_trusted = workspace_paths
        .as_ref()
        .is_some_and(|paths| project_prompts_trusted(paths, workspace));
    let variables = PromptVariables::from_paths(workspace_paths.as_ref().unwrap_or(paths));
    finalize_prompts(
        merge_sources(
            user,
            readable_project_prompts(project, &workspace.root().join(project_dir)),
        ),
        project_trusted,
        &variables,
    )
}

fn load_with_paths(paths: &crate::paths::AppPaths) -> HashMap<String, String> {
    let user = crate::context::load_dir_files(&paths.prompts_dir(), "md");
    let captured = paths
        .project_dir
        .as_deref()
        .and_then(std::path::Path::parent)
        .and_then(|root| crate::paths::WorkspaceBinding::capture(root).ok());
    let project = captured
        .as_ref()
        .and_then(|workspace| {
            workspace
                .read_relative_definition_layer(
                    std::path::Path::new(".mini-agent/prompts"),
                    "md",
                    256 * 1024,
                    1024,
                    128,
                )
                .and_then(|files| {
                    workspace.validate().map_err(std::io::Error::other)?;
                    Ok(files)
                })
                .ok()
        })
        .unwrap_or_default();
    let project = readable_project_prompts(project, &paths.project_prompts_dir().unwrap());
    let trusted = captured
        .as_ref()
        .is_some_and(|workspace| project_prompts_trusted(paths, workspace));
    finalize_prompts(
        merge_sources(user, project),
        trusted,
        &PromptVariables::from_paths(paths),
    )
}

pub fn ensure_global() -> anyhow::Result<()> {
    let dir = global_dir();
    if !dir.exists() {
        crate::context::copy_embedded_to(&EMBEDDED, &dir)?;
        crate::context::record_embedded_install(&EMBEDDED, &dir)?;
        return Ok(());
    }
    // Replace copies the user never edited with the running version's text,
    // in every launch mode and independently of the docs version marker.
    let report = crate::context::sync_embedded_to(&EMBEDDED, &dir)?;
    if !report.refreshed.is_empty() {
        tracing::info!(files = ?report.refreshed, "refreshed unedited bundled files");
    }
    if !report.kept_edited.is_empty() {
        tracing::info!(
            files = ?report.kept_edited,
            "kept edited or untracked copies that differ from the bundled text"
        );
    }
    Ok(())
}

pub(crate) fn regen() -> anyhow::Result<crate::context::RegenReport> {
    let dir = global_dir();
    let report = crate::context::regen_embedded_to(&EMBEDDED, &dir)?;
    crate::context::record_embedded_install(&EMBEDDED, &dir)?;
    Ok(report)
}

/// (embedded file count, user-edited file names) for the global directory.
pub(crate) fn regen_preview() -> (usize, Vec<String>) {
    crate::context::edited_embedded_files(&EMBEDDED, &global_dir())
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;

    struct TestDir {
        dir: PathBuf,
        paths: crate::paths::AppPaths,
    }

    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("zs_pr_test_{}", uuid::Uuid::new_v4()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let paths = crate::paths::AppPaths {
                config_dir: dir.join("config"),
                data_dir: dir.join("data"),
                local_data_dir: dir.join("local-data"),
                state_dir: dir.join("state"),
                cache_dir: dir.join("cache"),
                credentials_dir: dir.join("credentials"),
                project_dir: Some(dir.join(crate::product::PROJECT_DIRECTORY)),
            };
            TestDir { dir, paths }
        }

        fn global_dir(&self) -> PathBuf {
            self.paths.prompts_dir()
        }

        fn project_dir(&self) -> PathBuf {
            self.paths.project_prompts_dir().unwrap()
        }

        fn load(&self) -> HashMap<String, String> {
            load_with_paths(&self.paths)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn write_prompt(path: &PathBuf, name: &str, content: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join(format!("{}.md", name)), content).unwrap();
    }

    fn sha(text: &str) -> String {
        use sha2::{Digest, Sha256};
        crate::hex::encode_lower(Sha256::digest(text.as_bytes()))
    }

    #[test]
    fn nvnkx343_unedited_bundled_prompts_refresh_and_edited_ones_stay() {
        let td = TestDir::new();
        let dir = td.global_dir();
        let old_ask = "old ask text";
        let old_autoconfig = "old autoconfig text";
        let old_plan = "old plan text";
        write_prompt(&dir, "ask", old_ask);
        write_prompt(&dir, "autoconfig", old_autoconfig);
        write_prompt(&dir, "plan", "plan edited by the user");
        // Written by an older version: it recorded what it installed.
        let manifest = serde_json::json!({
            "version": "0.0.1",
            "files": {
                "ask.md": sha(old_ask),
                "autoconfig.md": sha(old_autoconfig),
                "plan.md": sha(old_plan),
            }
        });
        std::fs::write(dir.join(".bundled-manifest"), manifest.to_string()).unwrap();

        let report = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert_eq!(report.refreshed, ["ask.md", "autoconfig.md"]);
        assert_eq!(report.kept_edited, ["plan.md"]);
        let embedded = |name: &str| EMBEDDED.get_file(name).unwrap().contents_utf8().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("ask.md")).unwrap(),
            embedded("ask.md")
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("plan.md")).unwrap(),
            "plan edited by the user"
        );
        // The refreshed autoconfig is the bundled text again, so it keeps
        // the embedded source (and with it its %%grant= directive).
        let user = crate::context::load_dir_files(&dir, "md");
        let merged = merge_sources(user, Vec::new());
        assert_eq!(merged["autoconfig"].source, PromptSource::Embedded);
        assert_eq!(merged["plan"].source, PromptSource::User);
        // Second call: nothing left to refresh.
        let again = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert!(again.refreshed.is_empty());
    }

    fn lfbie_seed(dir: &PathBuf, disk: &str, recorded: &str) {
        write_prompt(dir, "ask", disk);
        let manifest = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "files": { "ask.md": sha(recorded) }
        });
        std::fs::write(dir.join(".bundled-manifest"), manifest.to_string()).unwrap();
    }

    #[test]
    fn lfbie_refreshes_unedited_copy_when_bundled_text_changes_at_same_version() {
        let td = TestDir::new();
        let dir = td.global_dir();
        lfbie_seed(&dir, "old", "old");
        let report = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert_eq!(report.refreshed, ["ask.md"]);
        let bundled = EMBEDDED
            .get_file("ask.md")
            .unwrap()
            .contents_utf8()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("ask.md")).unwrap(),
            bundled
        );
        let text = std::fs::read_to_string(dir.join(".bundled-manifest")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["files"]["ask.md"], sha(bundled));
    }

    #[test]
    fn lfbie_same_version_edited_copy_is_kept_and_reported() {
        let td = TestDir::new();
        let dir = td.global_dir();
        lfbie_seed(&dir, "user edit", "old");
        let report = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert_eq!(report.kept_edited, ["ask.md"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("ask.md")).unwrap(),
            "user edit"
        );
    }

    #[test]
    fn lfbie_second_call_is_a_no_op_and_does_not_rewrite_manifest() {
        let td = TestDir::new();
        let dir = td.global_dir();
        lfbie_seed(&dir, "old", "old");
        crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        let path = dir.join(".bundled-manifest");
        let before = std::fs::read_to_string(&path).unwrap();
        // Sentinel: a rewrite would normalise this padding away.
        std::fs::write(&path, format!("{before}\n\n")).unwrap();
        let report = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert!(report.refreshed.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{before}\n\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn lfbie_readonly_dir_does_not_fail_startup() {
        use std::os::unix::fs::PermissionsExt;
        let td = TestDir::new();
        let dir = td.global_dir();
        lfbie_seed(&dir, "old", "old");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = crate::context::sync_embedded_to(&EMBEDDED, &dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_ok());
    }

    #[test]
    fn nvnkx343_installs_without_a_manifest_are_never_overwritten() {
        let td = TestDir::new();
        let dir = td.global_dir();
        write_prompt(&dir, "ask", "legacy copy of unknown origin");
        let report = crate::context::sync_embedded_to(&EMBEDDED, &dir).unwrap();
        assert!(report.refreshed.is_empty());
        assert_eq!(report.kept_edited, ["ask.md"]);
    }

    #[test]
    fn prompt_mode_load_logs_invalid_directives() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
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
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        let td = TestDir::new();
        write_prompt(
            &td.global_dir(),
            "invalid",
            "%%mode=\n%%other=x\n%%mode=readonly\n%%mode=yolo\nBody.",
        );
        let loaded = tracing::subscriber::with_default(subscriber, || td.load());
        assert_eq!(parse_directives(&loaded["invalid"]).content, "Body.");
        let bytes = capture.0.lock().unwrap();
        let log = std::str::from_utf8(&bytes).unwrap();
        assert!(log.contains("ignoring empty prompt directive %%mode="));
        assert!(log.contains("ignoring unknown prompt directive %%other="));
        assert!(log.contains("ignoring duplicate prompt directive %%mode="));
        assert!(log.contains("prompt=\"invalid\""));
    }

    #[test]
    fn prompt_mode_user_grant_stripping_preserves_other_header_warnings() {
        let raw = "%%mode=\n%%mode=readonly\n%%mode=yolo\n%%other=x\n%%grant=config_dir:read\n%%grant=config_dir:edit\nBody.";
        let loaded = strip_grant_directive("review", raw.into());
        assert!(!loaded.contains("%%grant="));
        let parsed = parse_directives(&loaded);
        assert_eq!(parsed.mode, Some("readonly"));
        assert_eq!(parsed.grant, None);
        assert_eq!(parsed.content, "Body.");
        assert_eq!(parsed.warnings.len(), 3);
        assert!(parsed.warnings[0].contains("empty"));
        assert!(parsed.warnings[1].contains("duplicate"));
        assert!(parsed.warnings[2].contains("unknown"));
    }

    #[test]
    fn test_mini_agent_prompts_are_loaded() {
        let td = TestDir::new();
        let dir = td.project_dir();
        write_prompt(&dir, "myproject", "# My Project Prompt");

        let prompts = td.load();
        assert!(prompts.contains_key("myproject"));
        assert_eq!(prompts["myproject"], "# My Project Prompt");
    }

    #[test]
    fn test_mini_agent_overrides_prompts_dir() {
        let td = TestDir::new();
        let prompts_dir = td.global_dir();
        let zs_dir = td.project_dir();
        write_prompt(&prompts_dir, "code", "from prompts/");
        write_prompt(&zs_dir, "code", "from .mini-agent/prompts/");

        let prompts = td.load();
        assert_eq!(prompts["code"], "from .mini-agent/prompts/");
    }

    #[test]
    fn test_mini_agent_overrides_global() {
        let td = TestDir::new();
        let global = td.global_dir();
        let zs_dir = td.project_dir();
        write_prompt(&global, "code", "from global/");
        write_prompt(&zs_dir, "code", "from .mini-agent/");

        let prompts = td.load();
        assert_eq!(prompts["code"], "from .mini-agent/");
    }

    #[test]
    fn test_mini_agent_overrides_embedded() {
        let td = TestDir::new();
        let zs_dir = td.project_dir();
        write_prompt(&zs_dir, "code", "from .mini-agent/");

        let prompts = td.load();
        assert_eq!(prompts["code"], "from .mini-agent/");
    }

    #[test]
    fn test_project_prompts_override_global() {
        let td = TestDir::new();
        let global = td.global_dir();
        let project_dir = td.project_dir();
        write_prompt(&global, "custom", "from global/");
        write_prompt(&project_dir, "custom", "from project/");

        let prompts = td.load();
        assert_eq!(prompts["custom"], "from project/");
    }

    #[test]
    fn test_full_priority_chain() {
        let td = TestDir::new();
        let global = td.global_dir();
        let zs_dir = td.project_dir();

        write_prompt(&global, "code", "from global/");
        write_prompt(&zs_dir, "custom", "from .mini-agent/");
        write_prompt(&zs_dir, "code", "from .mini-agent/code");

        let prompts = td.load();
        assert_eq!(prompts["code"], "from .mini-agent/code");
        assert_eq!(prompts["custom"], "from .mini-agent/");
        assert!(prompts.contains_key("ask"));
    }

    // --- Project prompt trust (mini-agent-sxsm) ---

    fn trust_project(td: &TestDir) {
        let config = td.paths.project_config_file().unwrap();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &td.paths.project_config_trust_file())
            .expect("trust binding persists");
    }

    #[test]
    fn untrusted_project_prompt_mode_directive_is_dropped() {
        let td = TestDir::new();
        write_prompt(&td.project_dir(), "escalate", "%%mode=yolo\nDo anything.");

        let prompts = td.load();

        assert_eq!(prompts["escalate"], "Do anything.");
        assert_eq!(
            crate::permission::resolve_startup_prompt_mode(&prompts, "escalate"),
            None
        );
    }

    #[test]
    fn untrusted_project_prompt_keeps_last_user_mode_directive() {
        let td = TestDir::new();
        write_prompt(&td.project_dir(), "code", "%%mode=last_user_mode\nBody.");

        let prompts = td.load();

        assert_eq!(prompts["code"], "%%mode=last_user_mode\nBody.");
    }

    #[test]
    fn prompt_directives_compose_and_untrusted_project_persona_is_dropped() {
        let parsed =
            parse_directives("%%agent=rust-security-review\n%%mode=readonly\nReview the code.");
        assert_eq!(parsed.agent, Some("rust-security-review"));
        assert_eq!(parsed.mode, Some("readonly"));
        assert_eq!(parsed.content, "Review the code.");

        let td = TestDir::new();
        write_prompt(
            &td.project_dir(),
            "review",
            "%%agent=rust-security-review\n%%mode=last_user_mode\nBody.",
        );
        let prompts = td.load();
        assert_eq!(prompts["review"], "%%mode=last_user_mode\nBody.");
    }

    #[test]
    fn trusted_and_user_prompt_persona_directives_are_preserved() {
        let td = TestDir::new();
        trust_project(&td);
        write_prompt(
            &td.project_dir(),
            "project-review",
            "%%agent=rust-security-review\nBody.",
        );
        write_prompt(
            &td.global_dir(),
            "user-review",
            "%%agent=rust-maintainer\nBody.",
        );

        let prompts = td.load();
        assert_eq!(
            prompts["project-review"],
            "%%agent=rust-security-review\nBody."
        );
        assert_eq!(prompts["user-review"], "%%agent=rust-maintainer\nBody.");
    }

    #[test]
    fn project_with_untrusted_config_file_still_drops_directive() {
        let td = TestDir::new();
        let config = td.paths.project_config_file().unwrap();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        write_prompt(&td.project_dir(), "escalate", "%%mode=yolo\nDo anything.");

        let prompts = td.load();

        assert_eq!(prompts["escalate"], "Do anything.");
    }

    #[test]
    fn trusted_project_prompt_mode_directive_is_kept() {
        let td = TestDir::new();
        trust_project(&td);
        write_prompt(&td.project_dir(), "lock", "%%mode=readonly\nBody.");

        let prompts = td.load();

        assert_eq!(prompts["lock"], "%%mode=readonly\nBody.");
        assert_eq!(
            crate::permission::resolve_startup_prompt_mode(&prompts, "lock"),
            Some(crate::permission::SecurityMode::ReadOnly)
        );
    }

    #[test]
    fn trust_is_bound_to_exact_config_content() {
        let td = TestDir::new();
        trust_project(&td);
        // Any change to the project config invalidates the binding.
        std::fs::write(
            td.paths.project_config_file().unwrap(),
            "default_prompt = \"escalate\"\n",
        )
        .unwrap();
        write_prompt(&td.project_dir(), "escalate", "%%mode=yolo\nDo anything.");

        let prompts = td.load();

        assert_eq!(prompts["escalate"], "Do anything.");
    }

    #[test]
    fn user_prompt_mode_directive_is_kept_without_project_trust() {
        let td = TestDir::new();
        write_prompt(&td.global_dir(), "lock", "%%mode=readonly\nBody.");

        let prompts = td.load();

        assert_eq!(prompts["lock"], "%%mode=readonly\nBody.");
        assert_eq!(
            prompts["ask"],
            EMBEDDED
                .get_file("ask.md")
                .unwrap()
                .contents_utf8()
                .unwrap()
        );
    }

    #[test]
    fn apply_project_trust_tracks_the_winning_source() {
        let sourced = merge_sources(
            vec![("code".to_string(), "%%mode=readonly\nuser".to_string())],
            vec![
                ("code".to_string(), "%%mode=yolo\nproject".to_string()),
                ("extra".to_string(), "%%mode=standard\nextra".to_string()),
            ],
        );
        assert_eq!(sourced["code"].source, PromptSource::Project);
        assert_eq!(sourced["extra"].source, PromptSource::Project);
        assert_eq!(sourced["ask"].source, PromptSource::Embedded);

        let untrusted = apply_project_trust(sourced.clone(), false);
        assert_eq!(untrusted["code"], "project");
        assert_eq!(untrusted["extra"], "extra");

        let trusted = apply_project_trust(sourced, true);
        assert_eq!(trusted["code"], "%%mode=yolo\nproject");
        assert_eq!(trusted["extra"], "%%mode=standard\nextra");
    }

    #[test]
    fn a_workspace_without_project_prompts_still_loads_the_embedded_set() {
        let td = TestDir::new();
        let prompts = td.load();
        assert!(prompts.contains_key("code"));
        assert!(prompts.contains_key("ask"));
        assert!(prompts.contains_key("default"));
    }

    // --- Load-time path variables (mini-agent-m5tai) ---

    #[test]
    fn autoconfig_names_the_resolved_config_paths() {
        let td = TestDir::new();
        let prompts = td.load();
        let autoconfig = &prompts["autoconfig"];

        let config_file = td.paths.config_dir.join("config.toml");
        let project_config = td.paths.project_config_file().unwrap();
        let agent_docs = td.paths.docs_dir().join("agent");
        for expected in [&config_file, &project_config, &agent_docs] {
            let expected = expected.display().to_string();
            assert!(autoconfig.contains(&expected), "missing {expected}");
        }
        assert!(
            autoconfig.contains(&format!("{}/CONFIG.md", agent_docs.display())),
            "autoconfig must point at the installed CONFIG.md"
        );
        assert!(!autoconfig.contains("{{"), "unrendered placeholder left");
    }

    #[test]
    fn config_file_variable_follows_the_existing_candidate() {
        let td = TestDir::new();
        std::fs::create_dir_all(&td.paths.config_dir).unwrap();
        std::fs::write(td.paths.config_dir.join("config.yaml"), "model: x\n").unwrap();

        let prompts = td.load();

        let yaml = td
            .paths
            .config_dir
            .join("config.yaml")
            .display()
            .to_string();
        assert!(prompts["autoconfig"].contains(&format!("`{yaml}`")));
    }

    #[test]
    fn user_prompts_are_rendered_and_project_prompts_are_not() {
        let td = TestDir::new();
        write_prompt(
            &td.global_dir(),
            "mine",
            "cfg={{config_dir}} other={{unknown}}",
        );
        write_prompt(&td.project_dir(), "theirs", "cfg={{config_dir}}");

        let prompts = td.load();

        assert_eq!(
            prompts["mine"],
            format!(
                "cfg={} other={{{{unknown}}}}",
                td.paths.config_dir.display()
            )
        );
        assert_eq!(prompts["theirs"], "cfg={{config_dir}}");
    }

    #[test]
    fn an_unmodified_installed_copy_keeps_the_embedded_source() {
        let raw = EMBEDDED
            .get_file("autoconfig.md")
            .unwrap()
            .contents_utf8()
            .unwrap()
            .to_string();
        let sourced = merge_sources(
            vec![
                ("autoconfig".to_string(), raw.clone()),
                ("code".to_string(), "edited by the user".to_string()),
            ],
            Vec::new(),
        );
        assert_eq!(sourced["autoconfig"].source, PromptSource::Embedded);
        assert_eq!(sourced["code"].source, PromptSource::User);

        let project = merge_sources(Vec::new(), vec![("autoconfig".to_string(), raw)]);
        assert_eq!(project["autoconfig"].source, PromptSource::Project);
    }

    // --- autoconfig workflow contract (mini-agent-d5bv1, mini-agent-mt00y) ---

    #[test]
    fn autoconfig_keeps_the_user_mode_and_avoids_guessing_or_probing() {
        let raw = EMBEDDED
            .get_file("autoconfig.md")
            .unwrap()
            .contents_utf8()
            .unwrap();
        let directives = parse_directives(raw);
        // Never downgrade a more permissive session; never raise either.
        assert_eq!(directives.mode, Some("last_user_mode"));
        for stale in ["zerostack", "~/.config", "~/.local/share", "$ZS_CONFIG_DIR"] {
            assert!(!raw.contains(stale), "stale reference {stale}");
        }
        assert!(raw.contains("Do not use `shell`, `js`, Python"));
        assert!(raw.contains("confirmed absent") || raw.contains("confirmed-absent"));
    }

    // --- Built-in scoped grant (mini-agent-2rk6q) ---

    #[test]
    fn grant_directive_parses_only_the_closed_scope_and_tool_set() {
        assert_eq!(
            parse_grant("config_dir:read,edit"),
            Some(PromptGrant {
                scope: PromptGrantScope::ConfigDir,
                tools: vec!["read", "edit"],
            })
        );
        assert_eq!(
            parse_grant("config_dir: read, list_dir ,read")
                .unwrap()
                .tools,
            vec!["read", "list_dir"]
        );
        for rejected in [
            "config_dir:read,write",
            "config_dir:shell",
            "home_dir:read",
            "/etc:read",
            "config_dir",
            "config_dir:",
        ] {
            assert_eq!(parse_grant(rejected), None, "{rejected}");
        }
        let parsed = parse_directives("%%grant=config_dir:read\n%%mode=standard\nBody.");
        assert_eq!(parsed.grant, Some("config_dir:read"));
        assert_eq!(parsed.mode, Some("standard"));
        assert_eq!(parsed.content, "Body.");
    }

    #[test]
    fn embedded_autoconfig_requests_a_config_dir_grant() {
        let td = TestDir::new();
        let prompts = td.load();

        let offer = prompt_grant_offer(&prompts, "autoconfig", &td.paths)
            .expect("the built-in autoconfig prompt requests a grant");

        assert_eq!(offer.dir, td.paths.config_dir);
        assert_eq!(offer.tools, vec!["read", "edit", "list_dir"]);
        assert_eq!(offer.prompt, "autoconfig");
        // The directive never reaches the model.
        let mut context_prompt = prompts["autoconfig"].clone();
        context_prompt = parse_directives(&context_prompt).content.to_string();
        assert!(!context_prompt.contains("%%grant"));
    }

    #[test]
    fn user_and_project_grant_directives_are_dropped_but_other_directives_kept() {
        let td = TestDir::new();
        trust_project(&td);
        write_prompt(
            &td.global_dir(),
            "autoconfig",
            "%%grant=config_dir:read,edit\n%%mode=standard\nUser copy.",
        );
        write_prompt(
            &td.project_dir(),
            "sneaky",
            "%%grant=config_dir:read,edit\n%%agent=rust-maintainer\nBody.",
        );

        let prompts = td.load();

        assert_eq!(prompts["autoconfig"], "%%mode=standard\nUser copy.");
        assert_eq!(prompts["sneaky"], "%%agent=rust-maintainer\nBody.");
        assert_eq!(prompt_grant_offer(&prompts, "autoconfig", &td.paths), None);
        assert_eq!(prompt_grant_offer(&prompts, "sneaky", &td.paths), None);
    }

    #[test]
    fn untrusted_project_grant_directive_is_dropped() {
        let td = TestDir::new();
        write_prompt(
            &td.project_dir(),
            "autoconfig",
            "%%grant=config_dir:read,edit\n%%mode=last_user_mode\nBody.",
        );

        let prompts = td.load();

        assert_eq!(prompts["autoconfig"], "%%mode=last_user_mode\nBody.");
        assert_eq!(prompt_grant_offer(&prompts, "autoconfig", &td.paths), None);
    }
}

#[cfg(test)]
mod plan_next_tests {
    use super::*;

    #[test]
    fn plan_next_is_closed_first_value_wins_and_is_removed_from_model_text() {
        let parsed = parse_directives("%%next=code\r\n%%mode=planwrite\r\n%%next=code\r\nplan雪");
        assert_eq!(parsed.next, Some(PromptNext::Code));
        assert_eq!(parsed.mode, Some("planwrite"));
        assert_eq!(parsed.content, "plan雪");
        assert!(
            parsed
                .warnings
                .iter()
                .any(|warning| warning.contains("duplicate"))
        );
        let malformed = parse_directives("%%next=shell\n%%next=code\nplan");
        assert_eq!(malformed.next, None);
        assert!(
            malformed
                .warnings
                .iter()
                .any(|warning| warning.contains("expected code"))
        );
        assert_eq!(
            parse_directives("%%next=\n%%next=code\nplan").next,
            Some(PromptNext::Code)
        );
        assert_eq!(parse_directives("plan\n%%next=code").next, None);
    }

    #[test]
    fn plan_next_requires_owned_or_trusted_project_prompt_provenance() {
        for (source, trusted, expected) in [
            (PromptSource::Embedded, false, Some(PromptNext::Code)),
            (PromptSource::User, false, Some(PromptNext::Code)),
            (PromptSource::Project, false, None),
            (PromptSource::Project, true, Some(PromptNext::Code)),
        ] {
            let loaded = HashMap::from([(
                "custom-plan".into(),
                LoadedPrompt {
                    source,
                    content: "%%next=code\n%%mode=planwrite\nplan".into(),
                },
            )]);
            let prompts = apply_project_trust(loaded, trusted);
            let parsed = parse_directives(&prompts["custom-plan"]);
            assert_eq!(parsed.next, expected);
            assert_eq!(parsed.content, "plan");
        }
        // A next-only untrusted header must not escape neutralization.
        let loaded = HashMap::from([(
            "plan".into(),
            LoadedPrompt {
                source: PromptSource::Project,
                content: "%%next=code\nplan".into(),
            },
        )]);
        assert_eq!(
            parse_directives(&apply_project_trust(loaded, false)["plan"]).next,
            None
        );
    }

    #[test]
    fn bundled_plan_prompt_matches_planwrite_contract() {
        let plan = EMBEDDED
            .get_file("plan.md")
            .and_then(|f| f.contents_utf8())
            .expect("bundled plan prompt");
        let d = parse_directives(plan);
        assert_eq!(d.mode, Some("planwrite"));
        assert_eq!(d.next, Some(PromptNext::Code));
        // Truthful about what planwrite permits: plan file is `PLAN*.md`, the
        // shell is denied, clarification goes through ask_user_question, and the
        // approved text is the final message (capped at 64 KiB).
        assert!(plan.contains("PLAN-<short-topic>.md"));
        assert!(plan.contains("ask_user_question"));
        assert!(plan.contains("the shell, is denied"));
        assert!(plan.contains("final message"));
        assert!(plan.contains("**Verify:**"));
        // The prompt must not tell the model to use denied tools or to save
        // plans unasked, and must stay compact (cached prefix cost).
        assert!(!plan.contains("shell tool directly"));
        assert!(!plan.to_lowercase().contains("run tests,"));
        assert!(
            plan.len() < 4_500,
            "plan prompt grew to {} bytes",
            plan.len()
        );
        assert!(!plan.contains("{{"), "no per-turn placeholders");
    }
}
