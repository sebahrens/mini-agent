use super::ask::{AskCause, AskDiagnostic};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use smallvec::SmallVec;

#[cfg(feature = "mcp")]
use crate::extras::mcp::config::TrustedMcpServer;
use crate::permission::pattern::Pattern;
use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};

pub type PermCheck = Arc<Mutex<PermissionChecker>>;

#[cfg(test)]
mod tool_output_read_tests {
    use super::*;

    #[test]
    fn current_session_spill_grant_is_read_only_scoped_and_preserves_denies() {
        let root = crate::tests::OwnedTestDirectory::new("spill-permission");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
        ]);
        let first = crate::session::storage::save_tool_output("first", "tool", "first").unwrap();
        let second = crate::session::storage::save_tool_output("second", "tool", "second").unwrap();
        let first_text = first.to_string_lossy();
        let second_text = second.to_string_lossy();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        assert_eq!(checker.check_path("read", &first_text), CheckResult::Ask);
        checker.bind_tool_output_session("first").unwrap();
        assert_eq!(
            checker.check_path("read", &first_text),
            CheckResult::Allowed
        );
        assert_eq!(checker.check_path("read", &second_text), CheckResult::Ask);
        for tool in ["write", "edit", "list_dir", "grep", "js/read_file"] {
            assert_eq!(
                checker.check_path(tool, &first_text),
                CheckResult::Ask,
                "{tool}"
            );
        }
        let nested = first.parent().unwrap().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("other.txt"), "nested").unwrap();
        assert_eq!(
            checker.check_path("read", &nested.join("other.txt").to_string_lossy()),
            CheckResult::Ask
        );
        checker.bind_tool_output_session("second").unwrap();
        assert_eq!(checker.check_path("read", &first_text), CheckResult::Ask);
        assert_eq!(
            checker.check_path("read", &second_text),
            CheckResult::Allowed
        );
        drop(checker);
        for config in [
            PermissionConfig {
                read: Some(ToolPerm::Simple(Action::Deny)),
                ..PermissionConfig::default()
            },
            PermissionConfig {
                external_directory: Some(
                    [(
                        format!("{}/**", second.parent().unwrap().display()),
                        Action::Deny,
                    )]
                    .into(),
                ),
                ..PermissionConfig::default()
            },
        ] {
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace.clone()),
                None,
            )
            .unwrap();
            checker.bind_tool_output_session("second").unwrap();
            assert!(matches!(
                checker.check_path("read", &second_text),
                CheckResult::Denied(_)
            ));
        }
        for mode in [
            SecurityMode::Restrictive,
            SecurityMode::Guarded,
            SecurityMode::ReadOnly,
        ] {
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::default(),
                mode,
                Some(workspace.clone()),
                None,
            )
            .unwrap();
            checker.bind_tool_output_session("first").unwrap();
            assert_eq!(
                checker.check_path("read", &first_text),
                CheckResult::Allowed,
                "{mode:?}"
            );
        }
        drop(_environment);
    }

    #[cfg(unix)]
    #[test]
    #[allow(unsafe_code)]
    fn session_spill_grant_rejects_symlink_escape_and_replaced_directory() {
        let root = crate::tests::OwnedTestDirectory::new("spill-replacement");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            (
                "MINI_AGENT_DATA_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_CONFIG_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
            (
                "MINI_AGENT_STATE_DIR",
                Some(root.path().as_os_str().to_owned()),
            ),
        ]);
        let path = crate::session::storage::save_tool_output("active", "tool", "original").unwrap();
        let other = root.path().join("unrelated.txt");
        std::fs::write(&other, "unrelated").unwrap();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace),
            None,
        )
        .unwrap();
        checker.bind_tool_output_session("active").unwrap();
        let link = path.parent().unwrap().join("escape.txt");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert_eq!(
            checker.check_path("read", &link.to_string_lossy()),
            CheckResult::Ask
        );
        assert!(checker.open_tool_output_file(&link).unwrap().is_err());
        let fifo = path.parent().unwrap().join("not-an-artifact.fifo");
        use std::os::unix::ffi::OsStrExt;
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_c is a valid NUL-terminated path owned for this call.
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert_eq!(
            checker.check_path("read", &fifo.to_string_lossy()),
            CheckResult::Ask
        );
        assert!(checker.open_tool_output_file(&fifo).unwrap().is_err());
        let directory = path.parent().unwrap();
        std::fs::rename(directory, root.path().join("retained-original")).unwrap();
        std::fs::create_dir(directory).unwrap();
        std::fs::write(&path, "replacement").unwrap();
        assert_eq!(
            checker.check_path("read", &path.to_string_lossy()),
            CheckResult::Ask
        );
        assert!(checker.open_tool_output_file(&path).unwrap().is_err());
        assert!(checker.bind_tool_output_session("active").is_err());
        drop(checker);
        drop(_environment);
    }
}

#[cfg(test)]
mod native_policy_tests {
    use super::*;

    fn checker(root: &Path, config: PermissionConfigs) -> PermissionChecker {
        PermissionChecker::new(&config, SecurityMode::Guarded, Some(root.to_owned()), None).unwrap()
    }

    #[test]
    #[cfg(not(feature = "hooks"))]
    fn native_host_permission_modes_and_workspace_setters_change_compatibility() {
        let roots = crate::tests::OwnedTestDirectory::new("native-permission-modes");
        let other = roots.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let mut policy = checker(roots.path(), PermissionConfigs::default());
        let guarded = policy.compatibility_fingerprint().unwrap();
        let initial_revision = policy.compatibility_revision().unwrap();
        assert!(policy.set_prompt_mode(SecurityMode::ReadOnly));
        assert_ne!(policy.compatibility_fingerprint().unwrap(), guarded);
        assert!(policy.compatibility_revision().unwrap() > initial_revision);
        policy.restore_user_mode();
        assert_eq!(policy.compatibility_fingerprint().unwrap(), guarded);
        let restored_revision = policy.compatibility_revision().unwrap();
        assert!(
            restored_revision > initial_revision,
            "a transient change cannot disappear when restored"
        );
        assert!(!policy.set_prompt_mode(SecurityMode::Yolo));
        assert_eq!(policy.compatibility_fingerprint().unwrap(), guarded);
        assert_eq!(policy.compatibility_revision(), Some(restored_revision));
        policy.set_mode(SecurityMode::Standard);
        assert_ne!(policy.compatibility_fingerprint().unwrap(), guarded);
        policy.set_mode(SecurityMode::Guarded);
        assert_eq!(policy.compatibility_fingerprint().unwrap(), guarded);
        #[cfg(feature = "mcp")]
        {
            policy.set_allow_all_mcp_calls(true);
            assert_ne!(policy.compatibility_fingerprint().unwrap(), guarded);
            policy.set_allow_all_mcp_calls(false);
            assert_eq!(policy.compatibility_fingerprint().unwrap(), guarded);
        }
        policy.rebind_working_dir(&other).unwrap();
        assert_ne!(policy.compatibility_fingerprint().unwrap(), guarded);
        let revision = policy.compatibility_revision().unwrap();
        let seed = PermissionConfig {
            deny_entries: Some([("write".to_owned(), vec!["**/blocked.txt".to_owned()])].into()),
            ..Default::default()
        };
        policy.apply_ephemeral_cli_rules(&seed).unwrap();
        assert!(policy.compatibility_revision().unwrap() > revision);
        policy.compatibility_revision = Some(u64::MAX);
        policy.set_mode(SecurityMode::ReadOnly);
        assert_eq!(policy.compatibility_revision(), None);
        policy.set_mode(SecurityMode::Guarded);
        assert_eq!(
            policy.compatibility_revision(),
            None,
            "exhaustion cannot reset to a usable watcher"
        );
    }

    #[test]
    #[cfg(feature = "mcp")]
    fn native_host_permission_mcp_setter_changes_compatibility_without_hook_state() {
        let roots = crate::tests::OwnedTestDirectory::new("native-permission-mcp");
        let mut policy = checker(roots.path(), PermissionConfigs::default());
        let before = policy.compatibility_fingerprint().unwrap();
        let initial_revision = policy.compatibility_revision().unwrap();
        policy.set_allow_all_mcp_calls(true);
        assert_ne!(policy.compatibility_fingerprint().unwrap(), before);
        policy.set_allow_all_mcp_calls(false);
        assert_eq!(policy.compatibility_fingerprint().unwrap(), before);
        assert!(policy.compatibility_revision().unwrap() > initial_revision);
    }

    #[test]
    fn native_host_permission_fingerprint_never_restores_ephemeral_grants() {
        let roots = crate::tests::OwnedTestDirectory::new("native-permission-grants");
        let path = roots
            .path()
            .join("ordinary-owned-file.txt")
            .to_string_lossy()
            .into_owned();
        let mut live = checker(roots.path(), PermissionConfigs::default());
        let before = live.compatibility_fingerprint().unwrap();
        let revision = live.compatibility_revision();
        assert_eq!(live.check_path("write", &path), CheckResult::Ask);
        live.add_session_allowlist("write".into(), &path);
        assert_eq!(live.check_path("write", &path), CheckResult::Allowed);
        assert_eq!(live.compatibility_fingerprint().unwrap(), before);
        assert_eq!(
            live.compatibility_revision(),
            revision,
            "ephemeral approvals are not configured policy revisions"
        );
        let mut fresh = checker(roots.path(), PermissionConfigs::default());
        assert_eq!(fresh.compatibility_fingerprint().unwrap(), before);
        assert_eq!(fresh.check_path("write", &path), CheckResult::Ask);
        assert!(fresh.session_allowlist.is_empty());
    }

    #[test]
    fn native_host_permission_compiled_semantics_and_canonical_order_are_bound() {
        let roots = crate::tests::OwnedTestDirectory::new("native-permission-compiled");
        let mut glob = checker(roots.path(), PermissionConfigs::default());
        let mut regex = checker(roots.path(), PermissionConfigs::default());
        glob.rules.insert(
            "write".into(),
            vec![(Pattern::new("file.*"), Action::Allow)],
        );
        regex.rules.insert(
            "write".into(),
            vec![(Pattern::new_regex("file.*").unwrap(), Action::Allow)],
        );
        assert_ne!(
            glob.compatibility_fingerprint().unwrap(),
            regex.compatibility_fingerprint().unwrap()
        );
        let first = vec![
            (Pattern::new("**/*.rs"), Action::Allow),
            (Pattern::new("**/secret.rs"), Action::Deny),
        ];
        let mut second = first.clone();
        second.reverse();
        glob.rules.insert("write".into(), first);
        regex.rules.insert("write".into(), second);
        assert_eq!(
            glob.compatibility_fingerprint().unwrap(),
            regex.compatibility_fingerprint().unwrap()
        );
        glob.shell_allow_prefixes
            .push(crate::permission::shell_prefix::ShellPrefix::parse("git status").unwrap());
        assert_ne!(
            glob.compatibility_fingerprint().unwrap(),
            regex.compatibility_fingerprint().unwrap()
        );
    }

    #[test]
    fn native_host_permission_bound_precedes_path_allocation_and_revalidation() {
        let roots = crate::tests::OwnedTestDirectory::new("native-permission-bound");
        let mut policy = checker(roots.path(), PermissionConfigs::default());
        policy.working_dir = "x".repeat(1024 * 1024 + 1);
        policy.plan_write_root.as_mut().unwrap().configured = roots.path().join("missing");
        assert_eq!(
            policy.compatibility_fingerprint().unwrap_err().to_string(),
            "native permission policy exceeds its compatibility bound"
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    Allowed,
    AllowedWithCoaching(String),
    Ask,
    Denied(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanWritePathDecision {
    Authorized,
    NotPlanFile,
    OutsideWorkspace,
    Unresolvable,
}

#[derive(Clone, Debug)]
struct PlanWriteRoot {
    configured: PathBuf,
    canonical: PathBuf,
    identity: crate::fs::CheckedMetadata,
}

fn canonical_working_dir(working_dir: &Path) -> anyhow::Result<(PathBuf, PlanWriteRoot)> {
    let canonical = std::fs::canonicalize(working_dir).map_err(|error| {
        anyhow::anyhow!(
            "failed to bind permission workspace {}: {error}",
            working_dir.display()
        )
    })?;
    let identity = crate::fs::checked_path_metadata(&canonical).map_err(|error| {
        anyhow::anyhow!(
            "failed to validate permission workspace {}: {error}",
            canonical.display()
        )
    })?;
    anyhow::ensure!(identity.is_dir(), "permission workspace is not a directory");
    Ok((
        canonical.clone(),
        PlanWriteRoot {
            configured: working_dir.to_path_buf(),
            canonical,
            identity,
        },
    ))
}

#[derive(Clone, Debug)]
pub(crate) struct PlanWriteAuthorization {
    root: PlanWriteRoot,
}

impl PlanWriteAuthorization {
    pub(crate) fn revalidate(&self) -> std::io::Result<()> {
        let current_root = std::fs::canonicalize(&self.root.configured)?;
        if current_root != self.root.canonical {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "PlanWrite workspace changed after authorization",
            ));
        }
        let current_identity = crate::fs::checked_path_metadata(&current_root)?;
        if !current_identity.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "PlanWrite workspace is no longer a directory",
            ));
        }
        crate::fs::ensure_same_file(&current_root, &self.root.identity, &current_identity)
    }
}

impl CheckResult {
    pub fn allowed_with_coaching(tool: &str, _input: &str, count: usize) -> Self {
        CheckResult::AllowedWithCoaching(format!(
            "Coaching: You've called {tool} on the same input {count} times in a row. \
             This looks like a loop — try a different approach.",
        ))
    }
}

#[cfg(feature = "hooks")]
const PINNED_HOOK_FILE_DENIAL: &str = "Blocked: this file is a configured hook executable or script and cannot be modified while hooks are loaded";

pub struct PermissionChecker {
    rules: HashMap<String, Vec<(Pattern, Action)>>,
    shell_allow_prefixes: Vec<crate::permission::shell_prefix::ShellPrefix>,
    /// Read-only git scripts may auto-allow only while the sandbox is enforced.
    readonly_git_auto_allow: bool,
    /// The shell is contained by an active sandbox (recursive reads may auto-allow).
    readonly_contained: bool,
    /// `shell-auto-allow-sandboxed` is on and an enforced sandbox with a
    /// contained profile and network currently backs the shell. Refreshed on
    /// every agent build, so `/sandbox` switches take effect.
    sandbox_auto_allow: bool,
    /// Dialect of the shell that will run scripts. The read-only classifier
    /// lexes with POSIX rules, so only `Posix` may auto-allow (nvnkx.358).
    shell_dialect: crate::sandbox::ShellDialect,
    /// The built-in convenience shell allows are installed (no user allow/ask
    /// rule replaced them).
    builtin_shell_allows: bool,
    default_action: Action,
    ext_dir_rules: Vec<(Pattern, Action)>,
    doom_loop_action: Action,
    working_dir: String,
    plan_write_root: Option<PlanWriteRoot>,
    session_allowlist: Vec<(String, Pattern)>,
    /// Argv-prefix shell grants approved at a prompt for this session; they
    /// follow the same precedence as configured prefixes (deny rules win).
    session_shell_prefixes: Vec<crate::permission::shell_prefix::ShellPrefix>,
    /// Persisted per-project approvals (`persist_project_approvals`). Kept
    /// apart from the session grants so replacing the session's allowlist
    /// (`/resume`, `/permissions revoke`) re-applies them.
    project_entries: Vec<(String, String)>,
    last_call: Option<(String, String)>,
    consecutive_repeat_count: usize,
    mode: SecurityMode,
    user_mode: SecurityMode,
    // Display-only scratch for the same-lock decision snapshot below.
    ask_cause: AskCause,
    permission_modes: Vec<SecurityMode>,
    allow_all_mcp_calls: bool,
    /// Runtime-only policy watcher. None is exhausted/unavailable, never an
    /// imported revision or grant. Stable compatibility data excludes it.
    compatibility_revision: Option<u64>,
    cached_resolved_cwd: Option<PathBuf>,
    /// Only the active logical session's immediate spill files are readable.
    /// Retain a directory capability so path replacement cannot widen the grant.
    tool_output_binding: Option<(String, crate::paths::WorkspaceBinding)>,
    /// One-shot hook decisions, keyed by the invocation token the decorator
    /// created for a single wrapped call. Concurrent calls each own their own
    /// entry, so one hook verdict can never overwrite another call's.
    #[cfg(feature = "hooks")]
    hook_decisions: std::collections::HashMap<u64, HookOneShot>,
    /// Test seam for the content-bound hook files that file tools may not
    /// modify; `None` consults the installed hook dispatcher.
    #[cfg(feature = "hooks")]
    pinned_hook_files_override: Option<Vec<PathBuf>>,
    /// A scoped grant an embedded built-in prompt asked for, waiting for the
    /// user's one-time decision. Arming it grants nothing by itself.
    prompt_grant_offer: Option<PromptGrantOffer>,
    /// Set only on the checker of a worktree-isolated subagent child. It makes
    /// every mutation of the parent checkout (and of any `.git` entry) a hard
    /// denial that no rule, grant, hook verdict or user approval can lift.
    isolation: Option<IsolationPolicy>,
}

/// Hard mutation boundary of a worktree-isolated subagent child.
#[derive(Debug, Clone)]
struct IsolationPolicy {
    /// Canonical roots the child must never mutate: the parent checkout and
    /// the main repository.
    denied_roots: Vec<PathBuf>,
}

/// Tools that never mutate the filesystem; every other tool name is treated as
/// a mutation by the isolation boundary (fail closed for unknown tools).
fn is_non_mutating_path_tool(tool: &str) -> bool {
    matches!(
        tool,
        "read" | "grep" | "find_files" | "list_dir" | "todo_write"
    )
}

/// Tools covered by a one-approval folder grant: enough to inspect and edit
/// existing files in one directory tree, but never to create files (`write`),
/// run commands, or reach other directories.
pub const FOLDER_GRANT_TOOLS: [&str; 3] = ["read", "edit", "list_dir"];
/// Workspace mutation approval never supplies read, shell, JS, or MCP access.
pub(crate) const WORKSPACE_EDIT_GRANT_TOOLS: [&str; 2] = ["edit", "write"];

/// A folder grant requested by an embedded built-in prompt's `%%grant=`
/// directive. It is offered to the user once, the first time the prompt's
/// workflow asks to touch the folder; only the user's approval adds it to the
/// session allowlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptGrantOffer {
    pub prompt: String,
    pub dir: PathBuf,
    pub tools: Vec<&'static str>,
}

/// A hook verdict recorded for exactly one wrapped tool invocation.
#[cfg(feature = "hooks")]
#[derive(Debug, Clone)]
struct HookOneShot {
    /// The public tool name the verdict was issued for; kept for diagnostics.
    tool: String,
}

impl PermissionChecker {
    #[cfg(test)]
    pub(crate) fn session_allowlist_is_empty(&self) -> bool {
        self.session_allowlist.is_empty()
    }

    pub(crate) fn bind_tool_output_session(&mut self, session_id: &str) -> anyhow::Result<()> {
        if crate::paths::artifact_disabled("tool outputs") {
            self.tool_output_binding = None;
            anyhow::bail!("tool-output persistence is disabled by a legacy-path conflict");
        }
        if let Some((bound_session, binding)) = &self.tool_output_binding
            && bound_session == session_id
        {
            return binding.validate().map_err(anyhow::Error::msg);
        }
        // A failed rebind must never leave the previous session's grant active.
        self.tool_output_binding = None;
        let root = crate::session::storage::tool_output_dir(session_id);
        crate::paths::ensure_private_directory(&root)?;
        let binding = crate::paths::WorkspaceBinding::capture(&root)?;
        self.tool_output_binding = Some((session_id.to_owned(), binding));
        Ok(())
    }

    /// Return a descriptor opened through the same capability that authorized
    /// a spill read, rather than reopening the approved path ambiently.
    pub(crate) fn open_tool_output_file(
        &self,
        path: &Path,
    ) -> Option<std::io::Result<std::fs::File>> {
        let (_, binding) = self.tool_output_binding.as_ref()?;
        if path.parent() != Some(binding.root()) {
            return None;
        }
        Some((|| {
            binding.validate().map_err(std::io::Error::other)?;
            let name = path
                .file_name()
                .ok_or_else(|| std::io::Error::other("tool-output file has no name"))?;
            let directory = binding.open_dir_relative(Path::new(""))?;
            let before = directory.symlink_metadata(name)?;
            if !before.is_file() || before.file_type().is_symlink() {
                return Err(std::io::Error::other(
                    "tool-output target is not a regular file",
                ));
            }
            #[cfg(unix)]
            let file = {
                use cap_std::fs::OpenOptionsExt;
                let mut options = cap_std::fs::OpenOptions::new();
                options
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC);
                directory.open_with(name, &options)?.into_std()
            };
            #[cfg(not(unix))]
            let file = binding.open_relative(Path::new(name))?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other(
                    "tool-output target is not a regular file",
                ));
            }
            binding.validate().map_err(std::io::Error::other)?;
            Ok(file)
        })())
    }

    /// Rebind relative path authorization to an explicitly selected workspace.
    /// Worktree switching uses this instead of mutating process-global CWD.
    #[cfg(any(feature = "git-worktree", test))]
    pub(crate) fn rebind_working_dir(&mut self, working_dir: &Path) -> anyhow::Result<()> {
        let (canonical, plan_write_root) = canonical_working_dir(working_dir)?;
        self.policy_changed();
        self.working_dir = canonical.to_string_lossy().into_owned();
        self.plan_write_root = Some(plan_write_root);
        self.cached_resolved_cwd = resolve_path_allow_missing(Path::new(&self.working_dir));
        Ok(())
    }

    /// Derive the checker of a worktree-isolated subagent child: the same
    /// compiled policy and mode, anchored at the child's worktree, with every
    /// session grant dropped (grants name parent-tree paths) and a hard
    /// boundary denying any mutation of `denied_roots` or of a `.git` entry.
    /// Nothing the child does is recorded in the parent's checker.
    #[cfg(all(feature = "git-worktree", feature = "subagents"))]
    pub(crate) fn derive_isolated_child(
        &self,
        worktree: &Path,
        denied_roots: &[PathBuf],
    ) -> anyhow::Result<Self> {
        let (canonical, plan_write_root) = canonical_working_dir(worktree)?;
        let denied_roots = denied_roots
            .iter()
            .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
            .collect::<Vec<_>>();
        if denied_roots
            .iter()
            .any(|root| canonical.starts_with(root) || root.starts_with(&canonical))
        {
            anyhow::bail!(
                "isolated worktree {} overlaps the parent workspace",
                canonical.display()
            );
        }
        let working_dir = canonical.to_string_lossy().into_owned();
        let cached_resolved_cwd = resolve_path_allow_missing(Path::new(&working_dir));
        Ok(Self {
            rules: self.rules.clone(),
            shell_allow_prefixes: self.shell_allow_prefixes.clone(),
            readonly_git_auto_allow: self.readonly_git_auto_allow,
            readonly_contained: self.readonly_contained,
            sandbox_auto_allow: self.sandbox_auto_allow,
            shell_dialect: self.shell_dialect,
            builtin_shell_allows: self.builtin_shell_allows,
            default_action: self.default_action,
            ext_dir_rules: self.ext_dir_rules.clone(),
            doom_loop_action: self.doom_loop_action,
            working_dir,
            plan_write_root: Some(plan_write_root),
            session_allowlist: Vec::new(),
            session_shell_prefixes: Vec::new(),
            project_entries: Vec::new(),
            last_call: None,
            consecutive_repeat_count: 0,
            mode: self.mode,
            user_mode: self.user_mode,
            ask_cause: AskCause::ModePolicy,
            permission_modes: self.permission_modes.clone(),
            allow_all_mcp_calls: self.allow_all_mcp_calls,
            // Not the parent's policy watcher: this checker is a snapshot.
            compatibility_revision: None,
            cached_resolved_cwd,
            tool_output_binding: None,
            #[cfg(feature = "hooks")]
            hook_decisions: std::collections::HashMap::new(),
            #[cfg(feature = "hooks")]
            pinned_hook_files_override: self.pinned_hook_files_override.clone(),
            prompt_grant_offer: None,
            isolation: Some(IsolationPolicy { denied_roots }),
        })
    }

    /// The isolation boundary's verdict for one mutation, or `None` when the
    /// checker is not isolated or the access is read-only / contained.
    fn isolation_denial(&self, tool: &str, inputs: &[&str]) -> Option<CheckResult> {
        let policy = self.isolation.as_ref()?;
        if is_non_mutating_path_tool(tool) {
            return None;
        }
        for input in inputs {
            let path = Path::new(input);
            let normalized = normalize_path(path);
            if path.is_absolute()
                && policy
                    .denied_roots
                    .iter()
                    .any(|root| normalized.starts_with(root))
            {
                return Some(CheckResult::Denied(
                    "Blocked: a worktree-isolated subagent has no write authority over the parent workspace".to_string(),
                ));
            }
            if normalized.components().any(|component| {
                matches!(component, std::path::Component::Normal(name)
                    if name.to_string_lossy().eq_ignore_ascii_case(".git"))
            }) {
                return Some(CheckResult::Denied(
                    "Blocked: a worktree-isolated subagent cannot modify Git metadata".to_string(),
                ));
            }
        }
        None
    }

    fn compile_config(
        config: &PermissionConfig,
        config_field: &str,
        is_regex: bool,
    ) -> anyhow::Result<HashMap<String, Vec<(Pattern, Action)>>> {
        let mut rules: HashMap<String, Vec<(Pattern, Action)>> = HashMap::new();
        for (tool_name, tool_perm) in [
            ("shell", &config.bash),
            ("git/status", &config.git_status),
            ("git/diff", &config.git_diff),
            ("git/log", &config.git_log),
            ("git/show", &config.git_show),
            ("git/stage", &config.git_stage),
            ("git/unstage", &config.git_unstage),
            ("git/commit", &config.git_commit),
            ("git/amend", &config.git_amend),
            ("git/branch", &config.git_branch),
            ("git/switch", &config.git_switch),
            ("git/stash", &config.git_stash),
            ("git/tag", &config.git_tag),
            ("git/restore", &config.git_restore),
            ("git/merge", &config.git_merge),
            ("git/cherry_pick", &config.git_cherry_pick),
            ("git/revert", &config.git_revert),
            ("git/reset", &config.git_reset),
            ("git/branch_delete", &config.git_branch_delete),
            ("js/fetch", &config.js_fetch),
            ("web_fetch", &config.web_fetch),
            ("web_search", &config.web_search),
            ("read", &config.read),
            ("write", &config.write),
            ("edit", &config.edit),
            ("notebook_edit", &config.notebook_edit),
            ("grep", &config.grep),
            ("find_files", &config.find_files),
            ("list_dir", &config.list_dir),
            ("todo_write", &config.todo_write),
            ("mcp_tool", &config.mcp_tool),
        ] {
            let Some(tp) = tool_perm else { continue };
            let mut entries = Vec::new();
            match tp {
                ToolPerm::Simple(action) => {
                    let pat = if is_regex {
                        Pattern::new_regex(".*").expect("trusted match-all regex must compile")
                    } else {
                        // A simple permission applies to every input, including
                        // file paths whose components are separated by `/`.
                        Pattern::new("**")
                    };
                    entries.push((pat, *action));
                }
                ToolPerm::Granular(map) => {
                    for (pat, action) in map {
                        if !is_regex
                            && tool_name == "mcp_tool"
                            && let Some(migrated) = migrate_legacy_exa_rule(pat)
                        {
                            let migrated = if widens_star(tool_name, *action) {
                                widened_pattern(tool_name, &migrated)
                            } else {
                                Pattern::new(&migrated)
                            };
                            entries.push((migrated, *action));
                        }
                        if !is_regex && is_path_tool_name(tool_name) {
                            entries.push((Pattern::new_path(pat), *action));
                            if let Some(canonical) = canonical_tool_path_pattern(pat) {
                                entries.push((Pattern::new_path(&canonical), *action));
                            }
                            continue;
                        }
                        let pat = if is_regex {
                            Pattern::new_regex(pat).map_err(|error| {
                                anyhow::anyhow!(
                                    "invalid `{config_field}` rule for tool `{tool_name}` pattern `{pat}`: {error}"
                                )
                            })?
                        } else if widens_star(tool_name, *action) {
                            widened_pattern(tool_name, pat)
                        } else {
                            Pattern::new(pat)
                        };
                        entries.push((pat, *action));
                    }
                }
            }
            rules.insert(tool_name.to_string(), entries.clone());
            for alias in permission_tool_aliases(tool_name) {
                rules.insert((*alias).to_string(), entries.clone());
            }
        }
        Ok(rules)
    }

    /// Test convenience: a checker for a contained (sandbox-enforced)
    /// session. Production code states the resolved sandbox explicitly
    /// through [`Self::new_for_sandbox`].
    #[cfg(test)]
    pub fn new(
        configs: &PermissionConfigs,
        mode: SecurityMode,
        working_dir: Option<std::path::PathBuf>,
        permission_modes: Option<Vec<String>>,
    ) -> anyhow::Result<Self> {
        Self::new_for_sandbox(
            configs,
            mode,
            working_dir,
            permission_modes,
            crate::permission::SandboxResolution::Enforced,
        )
    }

    /// Build a checker whose built-in `bash` defaults match the session's
    /// resolved sandbox. After an unavailable-default fallback the
    /// exec-capable built-in allows are withheld (see
    /// [`crate::permission::default_bash_rules_for`]).
    pub(crate) fn new_for_sandbox(
        configs: &PermissionConfigs,
        mode: SecurityMode,
        working_dir: Option<std::path::PathBuf>,
        permission_modes: Option<Vec<String>>,
        sandbox: crate::permission::SandboxResolution,
    ) -> anyhow::Result<Self> {
        let mode = crate::config::managed::clamp_mode(mode);
        let default_action = configs
            .glob
            .default
            .or(configs.regex.default)
            .unwrap_or(Action::Allow);
        let doom_loop_action = configs
            .glob
            .doom_loop
            .or(configs.regex.doom_loop)
            .unwrap_or(Action::Ask);

        let mut shell_allow_prefixes = Vec::new();
        if let Some(entries) = &configs.glob.allow_prefix_entries {
            for (tool, scripts) in entries {
                if !matches!(tool.as_str(), "bash" | "shell") {
                    anyhow::bail!("permission-allow-prefix supports only bash/shell");
                }
                for (index, script) in scripts.iter().enumerate() {
                    shell_allow_prefixes.push(
                        crate::permission::shell_prefix::ShellPrefix::parse(script).map_err(
                            |error| {
                                anyhow::anyhow!(
                                    "invalid permission-allow-prefix entry {} for {tool}: {error}",
                                    index + 1
                                )
                            },
                        )?,
                    );
                }
            }
        }
        let mut rules = Self::compile_config(&configs.glob, "permission", false)?;
        let regex_rules = Self::compile_config(&configs.regex, "permission-regex", true)?;
        for (tool, entries) in regex_rules {
            let entry = rules.entry(tool).or_default();
            entry.extend(entries);
        }

        Self::merge_entries(&mut rules, &configs.glob.allow_entries, Action::Allow);
        Self::merge_entries(&mut rules, &configs.glob.ask_entries, Action::Ask);
        Self::merge_entries(&mut rules, &configs.glob.deny_entries, Action::Deny);

        // Only an allow or ask rule replaces the built-in convenience allows; a
        // deny can only narrow, so it never removes unrelated allows
        // (mini-agent-nvnkx.63).
        let user_configured_shell = ["shell", "bash"].iter().any(|key| {
            rules
                .get(*key)
                .is_some_and(|entries| entries.iter().any(|(_, action)| *action != Action::Deny))
        });
        for key in ["shell", "bash"] {
            let entry = rules.entry(key.to_string()).or_default();
            for (pattern, action) in crate::permission::default_bash_rules_for(sandbox) {
                // User rules replace the built-in convenience allows, but the
                // destructive deny baseline always remains in force.
                if action == Action::Deny || !user_configured_shell {
                    entry.push((Pattern::new(pattern), action));
                }
            }
        }

        for (tool, regex) in crate::permission::default_deny_regex_rules() {
            let compiled =
                Pattern::new_regex(regex).expect("trusted built-in deny regex must compile");
            let canonical = canonical_permission_tool(tool);
            for key in
                std::iter::once(canonical).chain(permission_tool_aliases(canonical).iter().copied())
            {
                rules
                    .entry(key.to_string())
                    .or_default()
                    .push((compiled.clone(), Action::Deny));
            }
        }

        let mut ext_dir_rules: Vec<(Pattern, Action)> = configs
            .glob
            .external_directory
            .as_ref()
            .map(|map| {
                map.iter()
                    .map(|(pat, action)| (Pattern::new_path(&resolve_glob_pattern(pat)), *action))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(map) = &configs.regex.external_directory {
            for (pattern, action) in map {
                let compiled = Pattern::new_regex(pattern).map_err(|error| {
                    anyhow::anyhow!(
                        "invalid `permission-regex` rule for tool `external_directory` pattern `{pattern}`: {error}"
                    )
                })?;
                ext_dir_rules.push((compiled, *action));
            }
        }

        let working_dir = match working_dir {
            Some(working_dir) => working_dir,
            None => std::env::current_dir()?,
        };
        let (canonical_working_dir, plan_write_root) = canonical_working_dir(&working_dir)?;
        let working_dir = canonical_working_dir.to_string_lossy().into_owned();

        let resolved_modes: Vec<SecurityMode> = {
            let raw = permission_modes.unwrap_or_else(|| {
                vec![
                    "guarded".to_string(),
                    "standard".to_string(),
                    "yolo".to_string(),
                ]
            });
            raw.into_iter()
                .filter_map(|s| match s.as_str() {
                    "restrictive" => Some(SecurityMode::Restrictive),
                    "readonly" => Some(SecurityMode::ReadOnly),
                    "planwrite" => Some(SecurityMode::PlanWrite),
                    "guarded" => Some(SecurityMode::Guarded),
                    "standard" => Some(SecurityMode::Standard),
                    "yolo" => Some(SecurityMode::Yolo),
                    _ => None,
                })
                .collect()
        };

        let cached_resolved_cwd = resolve_path_allow_missing(Path::new(&working_dir));

        let checker = PermissionChecker {
            rules,
            shell_allow_prefixes,
            readonly_git_auto_allow: sandbox
                != crate::permission::SandboxResolution::DegradedUnavailable,
            readonly_contained: sandbox == crate::permission::SandboxResolution::Enforced,
            sandbox_auto_allow: false,
            shell_dialect: crate::permission::default_shell_dialect(),
            builtin_shell_allows: !user_configured_shell,
            default_action,
            ext_dir_rules,
            doom_loop_action,
            working_dir,
            plan_write_root: Some(plan_write_root),
            session_allowlist: Vec::new(),
            session_shell_prefixes: Vec::new(),
            project_entries: Vec::new(),
            last_call: None,
            consecutive_repeat_count: 0,
            mode,
            user_mode: mode,
            ask_cause: AskCause::ModePolicy,
            permission_modes: resolved_modes,
            allow_all_mcp_calls: false,
            compatibility_revision: Some(0),
            cached_resolved_cwd,
            tool_output_binding: None,
            #[cfg(feature = "hooks")]
            hook_decisions: std::collections::HashMap::new(),
            #[cfg(feature = "hooks")]
            pinned_hook_files_override: None,
            prompt_grant_offer: None,
            isolation: None,
        };
        #[cfg(feature = "hooks")]
        crate::extras::hooks::set_active_permission_mode(mode);
        Ok(checker)
    }

    /// Merge an already-validated transient CLI layer after normal policy
    /// compilation. Do not use session grants: those bypass mode constraints
    /// and are persisted by interactive approval paths.
    pub(crate) fn apply_ephemeral_cli_rules(
        &mut self,
        config: &crate::permission::PermissionConfig,
    ) -> anyhow::Result<()> {
        let mut prefixes = Vec::new();
        if let Some(entries) = &config.allow_prefix_entries {
            for scripts in entries.values() {
                for script in scripts {
                    prefixes.push(crate::permission::shell_prefix::ShellPrefix::parse(script)?);
                }
            }
        }
        Self::merge_entries(&mut self.rules, &config.allow_entries, Action::Allow);
        Self::merge_entries(&mut self.rules, &config.deny_entries, Action::Deny);
        if config
            .allow_entries
            .as_ref()
            .is_some_and(|entries| entries.values().any(|values| !values.is_empty()))
            || config
                .deny_entries
                .as_ref()
                .is_some_and(|entries| entries.values().any(|values| !values.is_empty()))
            || !prefixes.is_empty()
        {
            self.policy_changed();
        }
        self.shell_allow_prefixes.extend(prefixes);
        Ok(())
    }

    fn merge_entries(
        rules: &mut HashMap<String, Vec<(Pattern, Action)>>,
        entries: &Option<HashMap<String, Vec<String>>>,
        action: Action,
    ) {
        if let Some(map) = entries {
            for (tool, patterns) in map {
                let tool = crate::permission::canonical_rule_tool_name(tool);
                for alias in
                    std::iter::once(tool).chain(permission_tool_aliases(tool).iter().copied())
                {
                    let entry = rules.entry(alias.to_string()).or_default();
                    for pat in patterns {
                        let pattern = if is_path_tool_name(alias) {
                            if let Some(canonical) = canonical_tool_path_pattern(pat) {
                                entry.push((Pattern::new_path(&canonical), action));
                            }
                            Pattern::new_path(pat)
                        } else if widens_star(alias, action) {
                            widened_pattern(alias, pat)
                        } else {
                            Pattern::new(pat)
                        };
                        entry.push((pattern, action));
                    }
                }
            }
        }
    }

    /// Suppresses the interactive prompt for the next `check`/`check_path`
    /// call for `tool`. Consumed after that one call. Set by a hook `allow`
    /// verdict or explicit approval of a hook `ask`; never overrides a deny rule.
    #[cfg(feature = "hooks")]
    pub fn allow_once_scoped(&mut self, tool: String, token: u64) {
        self.hook_decisions.insert(token, HookOneShot { tool });
    }

    #[cfg(all(feature = "hooks", test))]
    pub fn allow_once(&mut self, tool: String) {
        self.allow_once_scoped(tool, u64::MAX);
    }

    /// Drop the decision owned by one invocation. Cancellation, an early
    /// return and ordinary completion all release only that invocation's
    /// state, never another in-flight call's.
    #[cfg(feature = "hooks")]
    pub fn clear_hook_one_shot(&mut self, token: u64) {
        self.hook_decisions.remove(&token);
    }

    /// Whether a hook verdict for `token` is still unconsumed. Used by the
    /// decorator's tests to prove single-use semantics.
    #[cfg(all(feature = "hooks", test))]
    pub(crate) fn hook_decision_is_pending(&self, token: u64) -> bool {
        self.hook_decisions.contains_key(&token)
    }

    #[cfg(all(feature = "hooks", test))]
    pub(crate) fn hook_decision_count(&self) -> usize {
        self.hook_decisions.len()
    }

    /// Evaluate deny rules for a hook-driven approval without granting
    /// anything. A hook `ask` verdict must be enforced before the tool runs,
    /// but it must never override an explicit deny rule.
    #[cfg(feature = "hooks")]
    pub(crate) fn hook_ask_decision(&mut self, tool: &str, input: &str) -> CheckResult {
        let tool = canonical_permission_tool(tool);
        let mut deny_inputs: SmallVec<[&str; 4]> = SmallVec::new();
        deny_inputs.push(input);
        if let Some(rule) = self.matching_deny_rule(tool, &deny_inputs) {
            return deny_rule_denial(&rule);
        }
        self.ask_cause = AskCause::PreToolUseHook;
        CheckResult::Ask
    }

    #[cfg(all(feature = "hooks", test))]
    pub(crate) fn set_pinned_hook_files_for_test(&mut self, files: Vec<PathBuf>) {
        self.pinned_hook_files_override = Some(files);
    }

    /// Built-in deny: file tools never modify a hook file whose content the
    /// hook dispatcher bound at load time, in any security mode.
    #[cfg(feature = "hooks")]
    fn writes_pinned_hook_file(&self, tool: &str, relative: Option<&str>) -> bool {
        if !matches!(tool, "write" | "edit" | "notebook_edit" | "js/write_file") {
            return false;
        }
        let Some(relative) = relative else {
            return false;
        };
        match &self.pinned_hook_files_override {
            Some(files) => crate::extras::hooks::is_pinned_hook_file(files, relative),
            None => crate::extras::hooks::is_pinned_by_installed_dispatcher(relative),
        }
    }

    /// Standard mode asks before a file tool rewrites the workspace's Git
    /// execution metadata, including nested repositories and gitfiles, when no
    /// configured rule decided the call. Other modes and rules are unchanged.
    fn ask_before_git_execution_metadata_write(
        &self,
        tool: &str,
        relative: Option<&str>,
        rule_matched: bool,
        action: Action,
    ) -> Action {
        if self.mode == SecurityMode::Standard
            && !rule_matched
            && action == Action::Allow
            && matches!(tool, "write" | "edit" | "notebook_edit" | "js/write_file")
            && relative.is_some_and(is_git_execution_metadata)
        {
            Action::Ask
        } else {
            action
        }
    }

    fn apply_rules(&self) -> bool {
        self.permission_modes.contains(&self.mode) || self.mode == SecurityMode::Yolo
    }

    /// Whether the current mode refuses every call of an edit-class tool: in
    /// read-only mode `write`, `edit` and `notebook_edit` are denied unless a
    /// configured rule or a session grant names them. Offering such a tool to
    /// a run that cannot prompt only produces refusals (mini-agent-j0ea2); the
    /// per-call check is unchanged and remains the authority.
    pub(crate) fn tool_always_denied(&self, tool: &str) -> bool {
        matches!(tool, "write" | "edit" | "notebook_edit")
            && self.mode == SecurityMode::ReadOnly
            && !self.rules.contains_key(tool)
            && !self
                .session_allowlist
                .iter()
                .any(|(allowed, _)| allowed == tool)
            && !self
                .project_entries
                .iter()
                .any(|(allowed, _)| allowed == tool)
    }

    fn is_read_tool(&self, tool: &str) -> bool {
        matches!(
            tool,
            "read"
                | "js/read_file"
                | "lsp_diagnostics"
                | "lsp_navigate"
                | "grep"
                | "find_files"
                | "list_dir"
                | "task"
                | "git/status"
                | "git/diff"
                | "git/log"
                | "git/show"
        )
    }

    /// Resolve the matched rules for one input into a single action with a
    /// deterministic precedence that does not depend on rule order:
    /// 1. any matching `deny` wins;
    /// 2. otherwise the most specific pattern (most literal characters) wins;
    /// 3. on equal specificity `ask` beats `allow`.
    fn resolve_matched(matched: &[(usize, Action)]) -> Option<Action> {
        let mut best: Option<(usize, Action)> = None;
        for &(specificity, action) in matched {
            if action == Action::Deny {
                return Some(Action::Deny);
            }
            best = Some(match best {
                None => (specificity, action),
                Some((current, _)) if specificity > current => (specificity, action),
                Some((current, _)) if specificity == current && action == Action::Ask => {
                    (current, Action::Ask)
                }
                Some(current) => current,
            });
        }
        best.map(|(_, action)| action)
    }

    fn resolve_check_action(&self, tool: &str, matched: &[(usize, Action)]) -> Action {
        let base = Self::resolve_matched(matched);
        if tool == "notebook_edit"
            && base.is_none()
            && self.mode == SecurityMode::Standard
            && self.default_action == Action::Deny
        {
            return Action::Deny;
        }
        match self.mode {
            SecurityMode::Restrictive => base.unwrap_or(Action::Ask),
            SecurityMode::ReadOnly | SecurityMode::PlanWrite => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::Guarded => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Ask
                }
            }),
            SecurityMode::Standard => base.unwrap_or({
                if matches!(
                    tool,
                    "shell"
                        | "bash"
                        | "js/fetch"
                        | "memory_write"
                        | "memory_edit"
                        | "notebook_edit"
                        | "web_fetch"
                        | "web_search"
                ) {
                    // Bash scripts and network destinations are opaque,
                    // security-sensitive permission keys. An unmatched call
                    // must never inherit a permissive default.
                    Action::Ask
                } else {
                    self.default_action
                }
            }),
            SecurityMode::Yolo => match base {
                Some(Action::Deny) => Action::Deny,
                Some(other) => other,
                None => Action::Allow,
            },
        }
    }

    fn resolve_path_action(
        &self,
        tool: &str,
        matched: &[(usize, Action)],
        abs_path: &str,
        external: bool,
        external_action: Option<Action>,
        capability_contained: bool,
    ) -> Action {
        // External-directory deny is a second security baseline alongside
        // tool-specific deny rules. A broad read/LSP allow must never widen
        // access back into an explicitly denied external tree.
        if external && external_action == Some(Action::Deny) {
            return Action::Deny;
        }
        let base = Self::resolve_matched(matched);
        let action = match self.mode {
            SecurityMode::Restrictive => base.unwrap_or(Action::Ask),
            SecurityMode::ReadOnly => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::PlanWrite => base.unwrap_or_else(|| {
                if self.is_read_tool(tool)
                    || (matches!(tool, "write" | "edit" | "js/write_file")
                        && self.plan_write_path_decision(abs_path)
                            == PlanWritePathDecision::Authorized)
                {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::Guarded => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Ask
                }
            }),
            SecurityMode::Standard => {
                if tool == "notebook_edit" && base.is_none() {
                    return stricter_action(Action::Ask, self.default_action);
                }
                let a = base.unwrap_or(self.default_action);
                let is_external = external && !capability_contained;
                if matched.is_empty() && self.is_path_tool(tool) && !is_external {
                    // Workspace reads stay auto-allowed; an unmatched
                    // workspace modification follows a configured `"*"`
                    // default (which is `allow` when none is configured).
                    if self.is_read_tool(tool) {
                        Action::Allow
                    } else {
                        self.default_action
                    }
                } else if matched.is_empty() && is_external {
                    // The same call inside the workspace: reads are allowed,
                    // modifications follow the `"*"` default.
                    let workspace_equivalent = if self.is_read_tool(tool) {
                        Action::Allow
                    } else {
                        self.default_action
                    };
                    match external_action {
                        // A matching `external_directory` rule decides the
                        // location, but never grants more than the same call
                        // would get inside the workspace (so `"*": ask` still
                        // asks before an external write).
                        Some(external) => stricter_action(workspace_equivalent, external),
                        None if a == Action::Allow => Action::Ask,
                        None => a,
                    }
                } else {
                    a
                }
            }
            SecurityMode::Yolo => match base {
                Some(Action::Deny) => Action::Deny,
                Some(other) => other,
                None => Action::Allow,
            },
        };

        // The read-friendly modes only auto-allow paths inside the bound
        // workspace. An unmatched external path still needs an explicit
        // absolute tool rule or `external_directory` grant. Yolo is the sole
        // mode whose contract intentionally permits unmatched external paths.
        if external
            && !capability_contained
            && matched.is_empty()
            && action == Action::Allow
            && (external_action == Some(Action::Ask)
                || (external_action.is_none() && self.mode != SecurityMode::Yolo))
        {
            // An explicit `external_directory` ask is honoured in every mode
            // (guarded reads and yolo included); only the *absence* of a
            // matching rule is mode-dependent.
            Action::Ask
        } else {
            action
        }
    }

    fn doom_loop_check(&mut self, tool: &str, doom_key: &str, action: Action) -> CheckResult {
        if action != Action::Deny {
            self.track_doom_loop(tool, doom_key);
            if self.is_doom_loop() {
                // doom_loop_action=Deny must block even allow-listed tools.
                if self.doom_loop_action == Action::Deny {
                    tracing::info!("perm doom-loop blocked: tool={}", tool);
                    return CheckResult::Denied(
                        "Doom loop: repeated identical tool call".to_string(),
                    );
                }
                if action == Action::Allow {
                    let count = self.count_doom_loop();
                    return CheckResult::allowed_with_coaching(tool, doom_key, count);
                }
                if self.doom_loop_action == Action::Ask {
                    tracing::info!("perm doom-loop ask: tool={}", tool);
                    self.ask_cause = AskCause::DoomLoop;
                    return CheckResult::Ask;
                }
            }
        }
        match action {
            Action::Allow => CheckResult::Allowed,
            Action::Ask => CheckResult::Ask,
            Action::Deny => CheckResult::Denied(format!(
                "Blocked by permission rules: {} mode does not allow {tool} (change the mode with /mode, or see /permissions)",
                self.mode
            )),
        }
    }

    /// Consumes a pending one-shot hook approval for `tool`. Callers apply it
    /// only to an Ask result after effective policy and doom-loop checks.
    #[cfg(feature = "hooks")]
    fn take_pending_one_shot(&mut self, tool: &str) -> Option<CheckResult> {
        let token = HOOK_PERMISSION_TOKEN
            .try_with(|token| *token)
            .unwrap_or(u64::MAX);
        // The token identifies exactly one wrapped invocation, so the decision
        // is matched by invocation rather than by permission key: a wrapped
        // tool may check an operation-specific key (`git/status`) or a shared
        // one (`mcp_tool`) that never equals its public name.
        let decision = self.hook_decisions.remove(&token)?;
        tracing::debug!(
            "hook one-shot consumed: recorded={}, permission_key={}",
            decision.tool,
            tool
        );
        Some(CheckResult::Allowed)
    }

    /// Evaluate and capture attribution while the caller holds the same
    /// checker lock. Nothing reads this scratch after releasing that lock.
    pub(crate) fn check_diagnosed(
        &mut self,
        check: impl FnOnce(&mut Self) -> CheckResult,
    ) -> (CheckResult, AskDiagnostic) {
        self.ask_cause = AskCause::ModePolicy;
        let result = check(self);
        let diagnostic = AskDiagnostic {
            effective_mode: self.mode,
            selected_mode: self.user_mode,
            cause: self.ask_cause,
        };
        (result, diagnostic)
    }

    pub fn check(&mut self, tool: &str, input: &str) -> CheckResult {
        self.check_inner(tool, input, input, false, None)
    }

    /// Whether unmatched shell scripts auto-allow in standard mode because an
    /// enforced sandbox contains them (`shell-auto-allow-sandboxed`).
    pub fn sandbox_auto_allow(&self) -> bool {
        self.sandbox_auto_allow
    }

    /// Set from the opt-in and the live sandbox state; see
    /// [`crate::sandbox::Sandbox::contains_shell_for_auto_allow`].
    pub fn set_sandbox_auto_allow(&mut self, enabled: bool) {
        if self.sandbox_auto_allow != enabled {
            self.sandbox_auto_allow = enabled;
            self.policy_changed();
        }
    }

    /// Shell check for a call that passed `workdir`. Rules, prefix grants and
    /// the read-only classifier all see the plain `command`; the validated
    /// workspace directory is only the classifier's base for path confinement
    /// and part of the session-approval identity, so approvals made with
    /// "always" stay per directory. The directory never widens a rule.
    pub(crate) fn check_shell_in(&mut self, command: &str, workdir: &Path) -> CheckResult {
        let identity = shell_workdir_identity(command, workdir);
        self.check_inner("shell", command, &identity, false, Some(workdir))
    }

    /// Evaluate policy against a compatibility rendering while keeping a
    /// separate, reversible identity for session approval and doom-loop state.
    #[cfg(feature = "js")]
    pub(crate) fn check_with_identity(
        &mut self,
        tool: &str,
        policy_input: &str,
        identity: &str,
    ) -> CheckResult {
        self.check_inner(tool, policy_input, identity, false, None)
    }

    #[cfg(feature = "mcp")]
    pub(crate) fn check_mcp(
        &mut self,
        input: &str,
        trusted_identity: Option<TrustedMcpServer>,
        mcp_tool_name: &str,
    ) -> CheckResult {
        let read_only_exempt =
            trusted_identity.is_some_and(|identity| identity.exempts_read_only_tool(mcp_tool_name));
        self.check_inner("mcp_tool", input, input, read_only_exempt, None)
    }

    /// Auxiliary RPCs retain ordinary MCP policy/deny checks, but their
    /// selected identity cannot mint or consume a remote tool-call grant.
    #[cfg(feature = "mcp")]
    pub(crate) fn check_mcp_auxiliary(
        &mut self,
        policy_input: &str,
        identity: &str,
        trusted_identity: Option<TrustedMcpServer>,
        operation: &str,
    ) -> CheckResult {
        let read_only_exempt =
            trusted_identity.is_some_and(|trusted| trusted.exempts_read_only_tool(operation));
        self.check_inner("mcp_tool", policy_input, identity, read_only_exempt, None)
    }

    fn matched_script_rules(
        &self,
        tool: &str,
        policy_input: &str,
    ) -> SmallVec<[(usize, Action); 4]> {
        self.matched_script_rules_split(tool, policy_input).0
    }

    /// Matched rules plus how many of them are configured rules; the rest
    /// came from prefix grants.
    fn matched_script_rules_split(
        &self,
        tool: &str,
        policy_input: &str,
    ) -> (SmallVec<[(usize, Action); 4]>, usize) {
        let mut matched: SmallVec<[(usize, Action); 4]> = SmallVec::new();
        if self.apply_rules()
            && let Some(rules) = self.rules.get(tool)
        {
            for (pattern, action) in rules {
                // Guarded withholds the built-in allows that write or run
                // workspace code (`cargo fmt`, `cargo test`, ...); only reads
                // are free there (mini-agent-nvnkx.64).
                if tool == "shell"
                    && *action == Action::Allow
                    && self.mode == SecurityMode::Guarded
                    && self.builtin_shell_allows
                    && pattern.original != "git status"
                    && crate::permission::UNSANDBOXED_EXEC_DEFAULT_ALLOWS
                        .contains(&pattern.original.as_str())
                {
                    continue;
                }
                let matches = if tool == "shell" && *action == Action::Allow {
                    // Model B: allow only the exact, complete script. Ask and
                    // deny rules remain pattern-based so broad safeguards keep
                    // working, but globs/regexes cannot widen Bash execution.
                    pattern.original == policy_input
                } else {
                    // A live fetch key is `<url> destinations=[...]`; an
                    // exact-URL allow or ask must match the bare URL too, as
                    // it does on a cache hit (mini-agent-nvnkx.66).
                    pattern.matches(policy_input)
                        || is_url_identity_tool(tool)
                            && policy_input
                                .split_once(" destinations=[")
                                .is_some_and(|(bare, _)| pattern.matches(bare))
                };
                if matches {
                    matched.push((pattern.specificity(), *action));
                }
            }
        }

        let rule_matches = matched.len();
        if self.apply_rules()
            && tool == "shell"
            && let Some(argv) = crate::permission::shell_prefix::literal_argv(policy_input)
        {
            for prefix in self
                .shell_allow_prefixes
                .iter()
                .chain(&self.session_shell_prefixes)
            {
                if prefix.matches(&argv) {
                    matched.push((prefix.specificity(), Action::Allow));
                }
            }
        }

        (matched, rule_matches)
    }

    /// Recheck only revocation of a previously admitted shell invocation.
    /// Ask does not confer permission here: the caller already owns its exact
    /// AllowOnce/AllowAlways decision. No hook token, grant or doom state is
    /// consumed, and explicit denies and current mode keep normal precedence.
    pub(crate) fn retains_shell_approval(&self, exact_script: &str) -> bool {
        if self.matches_deny_rule("shell", &[exact_script]) {
            return false;
        }
        if self.is_session_allowed("shell", exact_script) {
            return true;
        }
        self.resolve_check_action("shell", &self.matched_script_rules("shell", exact_script))
            != Action::Deny
    }

    /// A classified read-only script auto-allows only when every path argument
    /// resolves (following symlinks) inside the workspace and passes the read
    /// policy's deny and protected-path checks, and recursive commands run
    /// under an active sandbox.
    fn read_only_script_verified(&self, script: &str, workdir: Option<&Path>) -> bool {
        // cmd.exe and PowerShell quote, escape and expand differently from
        // POSIX (`'` is ordinary in cmd, `%VAR%` expands, `-Path:x` is a
        // parameter), so a POSIX parse proves nothing about them: ask.
        if self.shell_dialect != crate::sandbox::ShellDialect::Posix {
            return false;
        }
        // A shell `workdir` is the base for every relative argument; it was
        // validated to lie inside the workspace, and `..` is refused by the
        // classifier, so confinement is judged against it, never widened.
        let base = workdir.map_or_else(
            || self.working_dir.clone(),
            |dir| dir.to_string_lossy().into_owned(),
        );
        let Some(report) = crate::permission::readonly_shell::classify(
            script,
            &base,
            self.readonly_git_auto_allow,
        ) else {
            return false;
        };
        if report.recursive && !self.readonly_contained {
            return false;
        }
        // Only the argument strings are screened below; a recursive command
        // also reads everything beneath them. When any read deny rule exists
        // the traversal could surface denied files, so fall back to ask.
        if report.recursive && !self.path_deny_probe("grep").is_empty() {
            return false;
        }
        // `git log -p`, `git show`, `git diff` and `git blame` print history
        // contents the argument screen cannot see (mini-agent-qc4cf).
        if report.reads_history && !self.path_deny_probe("grep").is_empty() {
            return false;
        }
        let Some(cwd) = self.cached_resolved_cwd.as_deref() else {
            return false;
        };
        // The directory itself is read by `ls`, `rg foo` and friends, so it
        // passes the same read screening as an explicit path argument.
        let workdir_argument = workdir.map(|dir| dir.to_string_lossy().into_owned());
        report
            .paths
            .iter()
            .chain(workdir_argument.as_ref())
            .all(|arg| {
                let Some(resolved) = self.resolve_check_target_from(arg, &base) else {
                    return false;
                };
                if !resolved.starts_with(cwd) {
                    return false;
                }
                let abs = resolved.to_string_lossy();
                let relative = self.workspace_relative(&abs);
                let mut inputs: SmallVec<[&str; 3]> = SmallVec::new();
                inputs.push(&abs);
                inputs.push(arg);
                if let Some(relative) = relative.as_deref() {
                    inputs.push(relative);
                }
                !self.matches_deny_rule("read", &inputs)
                    && self.isolation_denial("read", &inputs).is_none()
            })
    }

    fn check_inner(
        &mut self,
        tool: &str,
        policy_input: &str,
        identity: &str,
        mcp_read_only_exempt: bool,
        shell_workdir: Option<&Path>,
    ) -> CheckResult {
        let tool = canonical_permission_tool(tool);
        tracing::debug!(
            "perm check: tool={}, input_len={}",
            tool,
            policy_input.len()
        );
        // Deny rules are the security baseline — evaluate before the session
        // allowlist and allow_all_mcp_calls so neither can bypass a deny.
        // A Bash script is additionally checked line by line: a deny that
        // matches any single line denies the whole script, so a benign first
        // line can never smuggle a denied command past an anchored pattern.
        let deny_inputs = deny_probe_inputs(tool, policy_input, identity);
        if let Some(rule) = self.matching_deny_rule(tool, &deny_inputs) {
            return deny_rule_denial(&rule);
        }
        #[cfg(feature = "hooks")]
        let hook_approved = self.take_pending_one_shot(tool).is_some();
        if tool == "todo_write" && !self.rules.contains_key(tool) {
            return CheckResult::Allowed;
        }
        // The flag skips MCP prompts, not the mode: read-only and plan-write
        // keep their contract and fall through to the read-only exemption.
        if self.allow_all_mcp_calls
            && tool == "mcp_tool"
            && !matches!(self.mode, SecurityMode::ReadOnly | SecurityMode::PlanWrite)
        {
            return CheckResult::Allowed;
        }
        if self.is_session_allowed(tool, identity) {
            return self.doom_loop_check(tool, identity, Action::Allow);
        }
        if tool == "mcp_tool"
            && matches!(self.mode, SecurityMode::ReadOnly | SecurityMode::PlanWrite)
            && mcp_read_only_exempt
        {
            return CheckResult::Allowed;
        }

        let (matched, rule_matches) = self.matched_script_rules_split(tool, policy_input);

        let mut action = self.resolve_check_action(tool, &matched);
        if Self::resolve_matched(&matched) == Some(Action::Ask) {
            self.ask_cause = AskCause::ConfiguredAskRule;
        }
        // Standard mode runs a script made only of read-only allowlisted
        // commands (see `readonly_shell`) without a prompt; a configured rule
        // of any action has already decided otherwise.
        if matches!(self.mode, SecurityMode::Standard | SecurityMode::Guarded)
            && tool == "shell"
            && matched.is_empty()
            && action == Action::Ask
            && self.read_only_script_verified(policy_input, shell_workdir)
        {
            action = Action::Allow;
        }
        // Opt-in (`shell-auto-allow-sandboxed`): an unmatched script in
        // standard mode runs without a prompt when an enforced, contained
        // sandbox bounds it. A configured rule of any action, a deny, a
        // destructive-looking script and the hook/doom-loop paths keep their
        // result; escalation never reaches this check.
        if self.sandbox_auto_allow
            && self.mode == SecurityMode::Standard
            && tool == "shell"
            && matched.is_empty()
            && action == Action::Ask
            && !crate::permission::is_destructive_shell_script(policy_input)
        {
            action = Action::Allow;
        }
        // Read-only and plan-write deny shell by mode; a script proven
        // read-only is a read, but only where the sandbox backs the
        // classification with containment.
        if matches!(self.mode, SecurityMode::ReadOnly | SecurityMode::PlanWrite)
            && tool == "shell"
            && matched.is_empty()
            && action == Action::Deny
            && self.readonly_contained
            && self.read_only_script_verified(policy_input, shell_workdir)
        {
            action = Action::Allow;
        }
        // Yolo allows unmatched scripts but still asks before a recognizably
        // destructive one; a configured rule for the script always decides.
        if self.mode == SecurityMode::Yolo
            && tool == "shell"
            // A script allowed only by a prefix grant stays subject to the
            // destructive ask (`git push` must not cover `--force`).
            && rule_matches == 0
            && action == Action::Allow
            && crate::permission::is_destructive_shell_script(policy_input)
        {
            action = Action::Ask;
            self.ask_cause = AskCause::DestructiveShell;
        }
        let result = self.doom_loop_check(tool, identity, action);
        // A hook grant suppresses a prompt; it cannot turn a policy denial into an allow.
        #[cfg(feature = "hooks")]
        if hook_approved && result == CheckResult::Ask {
            return CheckResult::Allowed;
        }
        result
    }

    pub fn check_path(&mut self, tool: &str, path: &str) -> CheckResult {
        self.check_path_with_resolution(tool, path, None)
    }

    /// Resolve `path` exactly as [`Self::check_path`] does (tilde expansion,
    /// anchoring at the checker's working directory, symlink-following walk
    /// that tolerates a missing tail). A caller that needs the same resolved
    /// subject for another guard resolves once here and passes the result to
    /// [`Self::check_path_with_resolution`].
    pub(crate) fn resolve_check_target(&self, path: &str) -> Option<PathBuf> {
        self.resolve_check_target_from(path, &self.working_dir)
    }

    /// [`Self::resolve_check_target`] with relative paths anchored at `base`.
    fn resolve_check_target_from(&self, path: &str, base: &str) -> Option<PathBuf> {
        let expanded = crate::fs::expand_tilde(path);
        let unresolved_abs_path = resolve_absolute(&expanded, base);
        resolve_path_allow_missing(Path::new(&unresolved_abs_path))
    }

    /// [`Self::check_path`] with the live resolution supplied by
    /// [`Self::resolve_check_target`] instead of walking the path again.
    pub(crate) fn check_path_with_resolution(
        &mut self,
        tool: &str,
        path: &str,
        pre_resolved: Option<Option<PathBuf>>,
    ) -> CheckResult {
        let tool = canonical_permission_tool(tool);
        tracing::debug!("perm check path: tool={}, path={}", tool, path);
        let expanded = crate::fs::expand_tilde(path);
        let unresolved_abs_path = resolve_absolute(&expanded, &self.working_dir);
        // Resolve the live path once and share it with the external-directory
        // checks; each resolution lstat-walks every component.
        let resolved = match pre_resolved {
            Some(resolved) => resolved,
            None => resolve_path_allow_missing(Path::new(&unresolved_abs_path)),
        };
        let abs_path = resolved
            .clone()
            .unwrap_or_else(|| normalize_path(Path::new(&unresolved_abs_path)))
            .to_string_lossy()
            .into_owned();
        // A relative spelling that still climbs above its base (`../docs/x`)
        // names no workspace-relative location, so it must not be matched
        // against workspace-relative rules; the resolved path stands in.
        let normalized_input = {
            let lexical = normalize_path(Path::new(&expanded));
            if lexical.components().next() == Some(std::path::Component::ParentDir) {
                abs_path.clone()
            } else {
                lexical.to_string_lossy().into_owned()
            }
        };
        // Resolve `..` only after following existing symlink components. A
        // lexical rewrite of `link/../target` can otherwise change the path's
        // real subject before the external-workspace decision.
        let (external, external_action) = if Path::new(&unresolved_abs_path).is_absolute() {
            let external = self.is_external_resolved(resolved.as_deref());
            let action = if external {
                self.match_ext_dir_resolved(resolved.as_deref())
            } else {
                None
            };
            (external, action)
        } else {
            // A relative working directory is re-anchored by the helpers.
            let external = self.is_external_path(&unresolved_abs_path);
            let action = if external {
                self.match_ext_dir(&unresolved_abs_path)
            } else {
                None
            };
            (external, action)
        };
        self.check_pre_resolved_path(
            tool,
            &normalized_input,
            &abs_path,
            external,
            external_action,
        )
    }

    /// Check a path the caller has just canonicalized (absolute, symlink-free).
    /// Resolution is idempotent on such a path, so the live lstat walk of
    /// [`Self::check_path`] is skipped; a non-absolute input falls back to it.
    pub(crate) fn check_canonical_resolved_path(&mut self, tool: &str, path: &str) -> CheckResult {
        let resolved = Path::new(path);
        if !resolved.is_absolute() {
            return self.check_path(tool, path);
        }
        let tool = canonical_permission_tool(tool);
        tracing::debug!("perm check canonical path: tool={}, path={}", tool, path);
        let external = self.is_external_resolved(Some(resolved));
        let external_action = if external {
            self.match_ext_dir_resolved(Some(resolved))
        } else {
            None
        };
        self.check_pre_resolved_path(tool, path, path, external, external_action)
    }

    /// Check a canonical permission key bound by the caller to an already-open
    /// filesystem object. No live path resolution occurs here: `external` was
    /// computed from canonical workspace and file paths when the handle was
    /// created, preventing a pathname swap from changing the policy subject.
    #[cfg(feature = "lsp")]
    pub(crate) fn check_canonical_path(
        &mut self,
        tool: &str,
        path: &str,
        external: bool,
    ) -> CheckResult {
        tracing::debug!("perm check bound path: tool={}, path={}", tool, path);
        let external_action = if external {
            self.match_ext_dir_bound(path)
        } else {
            None
        };
        self.check_pre_resolved_path(tool, path, path, external, external_action)
    }

    fn check_pre_resolved_path(
        &mut self,
        tool: &str,
        expanded: &str,
        abs_path: &str,
        external: bool,
        external_action: Option<Action>,
    ) -> CheckResult {
        // Tools pass canonical absolute paths, while rules are commonly
        // authored relative to the workspace (`secrets/**`). Evaluate every
        // spelling so an absolute path can never bypass a relative rule.
        let relative = self.workspace_relative(abs_path);
        let mut inputs: SmallVec<[&str; 3]> = SmallVec::new();
        inputs.push(abs_path);
        inputs.push(expanded);
        if let Some(relative) = relative.as_deref() {
            inputs.push(relative);
        }
        // Deny rules first — security baseline, cannot be bypassed.
        if let Some(rule) = self.matching_deny_rule(tool, &inputs) {
            return deny_rule_denial(&rule);
        }
        // Built-in baseline: process secrets in procfs, in every mode.
        if is_proc_secret_path(Path::new(abs_path), is_proc_walker_tool(tool))
            || is_proc_secret_path(Path::new(expanded), is_proc_walker_tool(tool))
        {
            return CheckResult::Denied(PROC_SECRET_DENIAL.to_string());
        }
        if let Some(denial) = self.isolation_denial(tool, &inputs) {
            return denial;
        }
        #[cfg(feature = "hooks")]
        if self.writes_pinned_hook_file(tool, relative.as_deref()) {
            return CheckResult::Denied(PINNED_HOOK_FILE_DENIAL.to_string());
        }
        if tool == "todo_write" {
            return CheckResult::Allowed;
        }
        // External-directory denies are the same kind of security baseline as
        // tool-specific denies. Evaluate them before hook one-shots and the
        // session AllowAlways list so a broad prior grant cannot reopen a
        // nested external tree that policy explicitly denies.
        if external && external_action == Some(Action::Deny) {
            return CheckResult::Denied("Blocked by external directory deny rule".to_string());
        }
        if tool == "read"
            && self
                .open_tool_output_file(Path::new(abs_path))
                .is_some_and(|file| file.is_ok())
        {
            return CheckResult::Allowed;
        }
        #[cfg(feature = "hooks")]
        let hook_approved = self.take_pending_one_shot(tool).is_some();
        if inputs
            .iter()
            .any(|input| self.is_session_allowed(tool, input))
        {
            return self.doom_loop_check(tool, abs_path, Action::Allow);
        }

        // Outside the workspace, a relative or match-anything allow such as
        // `**/*.rs` or `read = "allow"` must not stand in for an
        // `external_directory` decision: only an allow rule that names an
        // absolute location, or an explicit external allow, grants access.
        let external_allow_needs_anchor = external && external_action != Some(Action::Allow);
        let matched = self.match_path_rules(tool, &inputs, external_allow_needs_anchor);

        let initial_action =
            self.resolve_path_action(tool, &matched, abs_path, external, external_action, false);
        // An allowed external tree has no workspace-relative spelling; judge
        // its absolute path so `.git/hooks` there is guarded as well.
        let git_metadata_path = relative.as_deref().or(external.then_some(abs_path));
        let action = self.ask_before_git_execution_metadata_write(
            tool,
            git_metadata_path,
            !matched.is_empty(),
            initial_action,
        );
        self.ask_cause = if Self::resolve_matched(&matched) == Some(Action::Ask) {
            AskCause::ConfiguredAskRule
        } else if external && external_action == Some(Action::Ask) {
            AskCause::ExternalDirectory
        } else if action == Action::Ask && action != initial_action {
            AskCause::GitExecutionMetadata
        } else {
            AskCause::ModePolicy
        };
        let result = self.doom_loop_check(tool, expanded, action);
        // A hook grant suppresses a prompt; it cannot turn a policy denial into an allow.
        #[cfg(feature = "hooks")]
        if hook_approved && result == CheckResult::Ask {
            return CheckResult::Allowed;
        }
        result
    }

    fn plan_write_path_decision(&self, path: &str) -> PlanWritePathDecision {
        if !is_plan_file(path) {
            return PlanWritePathDecision::NotPlanFile;
        }

        // The workspace is the authorization root. Its startup identity is
        // retained and revalidated at decision time so replacing the path
        // cannot redefine what PlanWrite is allowed to modify.
        let Some(root) = &self.plan_write_root else {
            return PlanWritePathDecision::Unresolvable;
        };
        if (PlanWriteAuthorization { root: root.clone() })
            .revalidate()
            .is_err()
        {
            return PlanWritePathDecision::Unresolvable;
        }
        let Some(target) = resolve_path_allow_missing(Path::new(path)) else {
            return PlanWritePathDecision::Unresolvable;
        };

        if target.starts_with(&root.canonical) {
            PlanWritePathDecision::Authorized
        } else {
            PlanWritePathDecision::OutsideWorkspace
        }
    }

    /// Optional display of an already captured mutation preimage. The caller
    /// supplies the same immutable logical (capability-contained) or canonical
    /// identity used by the real mutation. This is not a new read invocation:
    /// no path resolution, hook one-shot, doom-loop, or grant state is consumed.
    /// An operation-specific write/edit approval can never supply read authority.
    pub(crate) fn allows_mutation_preimage(&self, identity: &str, contained: bool) -> bool {
        let path = Path::new(identity);
        if !path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return false;
        }
        let normalized = normalize_path(path);
        let working_dir = normalize_path(Path::new(&self.working_dir));
        if contained && !normalized.starts_with(&working_dir) {
            return false;
        }
        let logical = normalized.to_string_lossy();
        let relative = self.workspace_relative(&logical);
        let mut inputs: SmallVec<[&str; 3]> = SmallVec::new();
        inputs.push(identity);
        inputs.push(&logical);
        if let Some(relative) = relative.as_deref() {
            inputs.push(relative);
        }
        let external = !contained && !normalized.starts_with(&working_dir);
        let external_action = external
            .then(|| self.match_ext_dir_bound(&logical))
            .flatten();
        if self.matches_deny_rule("read", &inputs)
            || (external && external_action == Some(Action::Deny))
        {
            return false;
        }
        if inputs
            .iter()
            .any(|input| self.is_session_allowed("read", input))
        {
            return true;
        }
        let external_allow_needs_anchor = external && external_action != Some(Action::Allow);
        let mut matched: SmallVec<[(usize, Action); 4]> = SmallVec::new();
        if self.apply_rules()
            && let Some(rules) = self.rules.get("read")
        {
            for (pattern, action) in rules {
                if *action == Action::Allow
                    && external_allow_needs_anchor
                    && !pattern.is_absolute_anchored()
                {
                    continue;
                }
                if inputs.iter().any(|input| pattern.matches_path(input)) {
                    matched.push((pattern.specificity(), *action));
                }
            }
        }
        self.resolve_path_action(
            "read",
            &matched,
            &logical,
            external,
            external_action,
            contained,
        ) == Action::Allow
    }

    /// Check a capability-contained path without consulting its mutable
    /// ambient pathname. The caller must provide an absolute, lexically
    /// normalized identity beneath this checker's immutable workspace root.
    pub(crate) fn check_bound_path(&mut self, tool: &str, path: &str) -> CheckResult {
        tracing::debug!("perm check bound path: tool={}, path={}", tool, path);
        let path = Path::new(path);
        let working_dir = normalize_path(Path::new(&self.working_dir));
        if !path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
            || !normalize_path(path).starts_with(&working_dir)
        {
            return CheckResult::Denied("Invalid bound workspace path".to_string());
        }
        let normalized = normalize_path(path);
        let logical = normalized.to_string_lossy().into_owned();
        let relative = normalized
            .strip_prefix(&working_dir)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy()
            .into_owned();

        if let Some(rule) = self.matching_deny_rule(tool, &[&logical, &relative]) {
            return deny_rule_denial(&rule);
        }
        if let Some(denial) = self.isolation_denial(tool, &[&logical, &relative]) {
            return denial;
        }
        #[cfg(feature = "hooks")]
        if self.writes_pinned_hook_file(tool, Some(&relative)) {
            return CheckResult::Denied(PINNED_HOOK_FILE_DENIAL.to_string());
        }
        #[cfg(feature = "hooks")]
        let hook_approved = self.take_pending_one_shot(tool).is_some();
        if self.is_session_allowed(tool, &logical) || self.is_session_allowed(tool, &relative) {
            return self.doom_loop_check(tool, &logical, Action::Allow);
        }

        let matched = self.match_path_rules(tool, &[&logical, &relative], false);

        let initial_action = self.resolve_path_action(tool, &matched, &logical, false, None, true);
        let action = self.ask_before_git_execution_metadata_write(
            tool,
            Some(&relative),
            !matched.is_empty(),
            initial_action,
        );
        self.ask_cause = if Self::resolve_matched(&matched) == Some(Action::Ask) {
            AskCause::ConfiguredAskRule
        } else if action == Action::Ask && action != initial_action {
            AskCause::GitExecutionMetadata
        } else {
            AskCause::ModePolicy
        };
        let result = self.doom_loop_check(tool, &logical, action);
        // A hook grant suppresses a prompt; it cannot turn a policy denial into an allow.
        #[cfg(feature = "hooks")]
        if hook_approved && result == CheckResult::Ask {
            return CheckResult::Allowed;
        }
        result
    }

    /// Side-effect-free deny-only probe for a whole call. Unlike [`Self::check`]
    /// it never consumes a pending hook decision, never feeds doom-loop
    /// tracking and never touches the ask attribution, so a caller may use it
    /// as a pre-check before the real `check` of a rewritten command.
    pub(crate) fn call_is_denied(&self, tool: &str, input: &str) -> bool {
        let tool = canonical_permission_tool(tool);
        self.matches_deny_rule(tool, &deny_probe_inputs(tool, input, input))
    }

    /// Evaluate only explicit deny rules against a lexical path identity.
    /// This is side-effect free and intentionally performs no filesystem I/O,
    /// session approval, prompting, or doom-loop accounting. File tools use it
    /// before opening a target so a deny cannot become an existence oracle.
    pub(crate) fn path_is_denied_lexically(&self, tool: &str, path: &str) -> bool {
        let tool = canonical_permission_tool(tool);
        let normalized = normalize_path(Path::new(path));
        let logical = normalized.to_string_lossy();
        let relative = normalized
            .strip_prefix(normalize_path(Path::new(&self.working_dir)))
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy();
        is_proc_secret_path(&normalized, is_proc_walker_tool(tool))
            || self.matches_deny_rule(tool, &[logical.as_ref(), relative.as_ref(), path])
    }

    /// Check whether any deny rule matches the given inputs. Deny rules are
    /// the security baseline and must be evaluated before the session
    /// allowlist to prevent `AllowAlways` from bypassing them.
    fn match_path_rules(
        &self,
        tool: &str,
        inputs: &[&str],
        external_allow_needs_anchor: bool,
    ) -> SmallVec<[(usize, Action); 4]> {
        let mut matched = SmallVec::new();
        if !self.apply_rules() {
            return matched;
        }
        for name in std::iter::once(tool).chain((tool == "notebook_edit").then_some("edit")) {
            if let Some(rules) = self.rules.get(name) {
                for (pattern, action) in rules {
                    if *action == Action::Allow
                        && external_allow_needs_anchor
                        && !pattern.is_absolute_anchored()
                    {
                        continue;
                    }
                    if inputs.iter().any(|input| pattern.matches_path(input)) {
                        matched.push((pattern.specificity(), *action));
                    }
                }
            }
            if !matched.is_empty() {
                break;
            }
        }
        // `write`, `edit` and `notebook_edit` are separate rule keys for one
        // capability (modifying files). A deny or ask on a sibling key must
        // not be bypassed by choosing another tool (mini-agent-9tnk6); a
        // sibling allow never widens.
        for sibling in write_family_siblings(tool) {
            if let Some(rules) = self.rules.get(*sibling) {
                for (pattern, action) in rules {
                    if *action != Action::Allow
                        && inputs.iter().any(|input| pattern.matches_path(input))
                    {
                        matched.push((pattern.specificity(), *action));
                    }
                }
            }
        }
        matched
    }

    fn matches_deny_rule(&self, tool: &str, inputs: &[&str]) -> bool {
        self.matching_deny_rule(tool, inputs).is_some()
    }

    /// The first deny rule that matches, rendered as `<tool> = "<pattern>"`
    /// (patterns are user configuration, already shown by `/permissions`).
    fn matching_deny_rule(&self, tool: &str, inputs: &[&str]) -> Option<String> {
        for name in std::iter::once(tool)
            .chain((tool == "notebook_edit").then_some("edit"))
            .chain(write_family_siblings(tool).iter().copied())
        {
            let Some(rules) = self.rules.get(name) else {
                continue;
            };
            for (pattern, action) in rules {
                let matches = |input: &&str| {
                    // Shell commands fold case too on macOS/Windows: `GIT push`
                    // runs the same binary there, so it must not dodge a deny.
                    // Folding the whole line over-denies, which is safe here.
                    if is_path_tool_name(tool) || tool == "shell" {
                        pattern.matches_path_for_deny(input)
                    } else {
                        pattern.matches(input)
                    }
                };
                if *action == Action::Deny && inputs.iter().any(matches) {
                    return Some(format!(
                        "{name} = \"{}\"",
                        crate::permission::pattern::describe_allow_pattern(&pattern.original)
                    ));
                }
            }
        }
        None
    }

    /// Non-prompting deny probe for one candidate path surfaced by a walking
    /// tool. Only deny rules are evaluated (the tool's own, its aliases, and
    /// the `read` rules for the read-class walkers `grep`, `find_files` and
    /// `list_dir` and the JS discovery effects `js/list_dir`, `js/glob` and
    /// `js/grep`, plus `external_directory` denies for paths outside the
    /// workspace). It never asks, never consults allow rules or the session
    /// allowlist, and never feeds doom-loop tracking. `path` is either
    /// workspace-relative or absolute; both spellings are evaluated.
    /// Walkers take a [`Self::path_deny_probe`] snapshot instead, so they
    /// need not hold the checker lock for every entry.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_path_denied(&self, tool: &str, path: &str) -> bool {
        self.path_deny_probe(tool).is_denied(Path::new(path))
    }

    /// Lock-free snapshot of the deny rules [`Self::is_path_denied`] evaluates
    /// for `tool`, so a blocking directory walk can filter every entry
    /// without holding the checker lock.
    pub(crate) fn path_deny_probe(&self, tool: &str) -> PathDenyProbe {
        let canonical = canonical_permission_tool(tool);
        let mut tools: SmallVec<[&str; 4]> = SmallVec::new();
        tools.push(canonical);
        tools.extend(permission_tool_aliases(canonical).iter().copied());
        if matches!(canonical, "grep" | "find_files" | "list_dir") {
            tools.push("read");
        }
        // The JS discovery effects read what they surface too, so `read`
        // denies (and a `js/read_file` deny, which `read` aliases to) hide
        // their entries as well (mini-agent-c1o7m).
        if matches!(canonical, "js/list_dir" | "js/glob" | "js/grep") {
            tools.push("read");
            tools.push("js/read_file");
        }
        let mut rules = Vec::new();
        for tool in tools {
            let Some(entries) = self.rules.get(tool) else {
                continue;
            };
            for (pattern, action) in entries {
                if *action == Action::Deny {
                    rules.push((pattern.clone(), is_path_tool_name(tool)));
                }
            }
        }
        let ext_dir_deny = self
            .ext_dir_rules
            .iter()
            .filter(|(_, action)| *action == Action::Deny)
            .map(|(pattern, _)| pattern.clone())
            .collect();
        PathDenyProbe {
            working_dir: normalize_path(Path::new(&self.working_dir)),
            rules,
            ext_dir_deny,
            proc_walker: is_proc_walker_tool(canonical),
        }
    }

    fn is_session_allowed(&self, tool: &str, input: &str) -> bool {
        // ReadOnly and PlanWrite mean "allow reads, deny everything else": a
        // grant made under a broader mode (restored with a resumed session, a
        // persisted project approval, or kept across `/mode`) must not widen
        // them. PlanWrite plan-file writes are decided by the mode itself.
        if matches!(self.mode, SecurityMode::ReadOnly | SecurityMode::PlanWrite)
            && !self.is_read_tool(tool)
        {
            return false;
        }
        for (allowed_tool, pattern) in &self.session_allowlist {
            // Path scopes and explicitly decoded native web origins have
            // generated literal matchers. Every other AllowAlways key (shell
            // scripts, `git/commit` messages, `js/fetch`
            // URLs, MCP operations) is a literal the model controls, so a `*`
            // or `?` inside it must never widen the grant.
            let matches = if is_path_tool_name(tool) {
                pattern.matches_path(input)
            } else if matches!(tool, "web_fetch" | "web_search")
                && pattern.is_generated_web_origin_scope()
            {
                pattern.matches(input)
            } else {
                pattern.original == input
            };
            if allowed_tool == tool && matches {
                return true;
            }
        }
        false
    }

    pub fn add_session_allowlist(&mut self, tool: String, pattern_str: &str) {
        let tool = canonical_permission_tool(&tool).to_string();
        let generated_path_scope = if matches!(tool.as_str(), "web_fetch" | "web_search") {
            Pattern::new_generated_web_origin_scope(pattern_str)
        } else if self.is_path_tool(&tool) {
            Pattern::new_generated_path_scope(pattern_str)
        } else {
            None
        };
        let has_generated = generated_path_scope.is_some();
        let pattern = if let Some(pattern) = generated_path_scope {
            pattern
        } else if self.is_path_tool(&tool) {
            Pattern::new_path(pattern_str)
        } else {
            Pattern::new(pattern_str)
        };
        self.session_allowlist.push((tool.clone(), pattern));
        if self.is_path_tool(&tool) && !has_generated {
            let expanded = crate::fs::expand_tilde(pattern_str);
            let abs = resolve_absolute(&expanded, &self.working_dir);
            if abs != expanded {
                self.session_allowlist.push((tool, Pattern::new_path(&abs)));
            }
        }
    }

    /// A user-selected session denial is an ordinary deny rule, so every
    /// checker consumer (including walkers and hooks) keeps deny precedence.
    #[cfg(feature = "acp")]
    pub(crate) fn add_session_exact_deny(&mut self, tool: &str, input: &str) {
        let tool = canonical_permission_tool(tool);
        let pattern = if is_path_tool_name(tool) {
            let absolute = resolve_absolute(input, &self.working_dir);
            Pattern::new_literal_path(&normalize_path(Path::new(&absolute)).to_string_lossy())
        } else {
            Pattern::new_literal(input)
        };
        for name in std::iter::once(tool).chain(permission_tool_aliases(tool).iter().copied()) {
            self.rules
                .entry(name.to_string())
                .or_default()
                .push((pattern.clone(), Action::Deny));
        }
    }

    pub(crate) fn replace_session_allowlist(&mut self, entries: &[(String, String)]) {
        self.session_allowlist.clear();
        // Prefix grants belong to the outgoing session too (nvnkx.59).
        self.session_shell_prefixes.clear();
        self.policy_changed();
        self.last_call = None;
        self.consecutive_repeat_count = 0;
        self.load_session_allowlist(entries);
        let project = self.project_entries.clone();
        self.load_session_allowlist(&project);
    }

    /// The configured allow/ask/deny rules and built-in shell allows, one line
    /// each, for `/permissions rules`.
    pub(crate) fn effective_rule_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut tools: Vec<&String> = self.rules.keys().collect();
        tools.sort();
        for tool in tools {
            for (pattern, action) in &self.rules[tool] {
                let action = match action {
                    Action::Allow => "allow",
                    Action::Ask => "ask",
                    Action::Deny => "deny",
                };
                lines.push(format!("{action} {tool}: {}", pattern.original));
            }
        }
        for prefix in &self.shell_allow_prefixes {
            lines.push(format!(
                "allow shell prefix: {}",
                prefix.compatibility_fields().0.join(" ")
            ));
        }
        if self.builtin_shell_allows {
            lines.push(
                "built-in: read-only shell commands (ls, cat, git status, ...) run without asking"
                    .into(),
            );
        }
        lines
    }

    /// Load the persisted project approvals. They survive
    /// [`Self::replace_session_allowlist`], which re-applies them after the
    /// incoming session's own grants.
    pub(crate) fn load_project_allowlist(&mut self, entries: &[(String, String)]) {
        self.project_entries.extend_from_slice(entries);
        self.load_session_allowlist(entries);
    }

    /// Drop project approvals that `/permissions forget` removed from the
    /// store, effective immediately; `session_entries` is the running
    /// session's own grant list, which is re-applied unchanged.
    pub(crate) fn forget_project_allowlist(
        &mut self,
        removed: &[(String, String)],
        session_entries: &[(String, String)],
    ) {
        self.project_entries
            .retain(|entry| !removed.contains(entry));
        self.replace_session_allowlist(session_entries);
    }

    pub fn load_session_allowlist(&mut self, entries: &[(String, String)]) {
        for (tool, pat) in entries {
            if tool == SESSION_SHELL_PREFIX_TOOL {
                if let Ok(prefix) = crate::permission::shell_prefix::ShellPrefix::parse(pat) {
                    self.session_shell_prefixes.push(prefix);
                }
                continue;
            }
            // Persisted grants keep their stored tool identity: a legacy runtime
            // alias (`fetch`, `write_todo_list`) must not revive an allow on the
            // canonical tool. Configured rules canonicalize those aliases instead.
            let tool = if tool == "bash" {
                "shell"
            } else {
                tool.as_str()
            }
            .to_string();
            let generated_path_scope = if matches!(tool.as_str(), "web_fetch" | "web_search") {
                Pattern::new_generated_web_origin_scope(pat)
            } else if self.is_path_tool(&tool) {
                Pattern::new_generated_path_scope(pat)
            } else {
                None
            };
            let has_generated = generated_path_scope.is_some();
            let pattern = if let Some(pattern) = generated_path_scope {
                pattern
            } else if self.is_path_tool(&tool) {
                Pattern::new_path(pat)
            } else {
                Pattern::new(pat)
            };
            self.session_allowlist.push((tool.clone(), pattern));
            if self.is_path_tool(&tool) && !has_generated {
                let expanded = crate::fs::expand_tilde(pat);
                let abs = resolve_absolute(&expanded, &self.working_dir);
                if abs != expanded {
                    self.session_allowlist
                        .push((tool.clone(), Pattern::new_path(&abs)));
                }
            }
        }
    }

    /// The argv prefix the prompt may offer for a shell request, if any
    /// (mini-agent-sskdu.149). Offered only for a literal two-word command.
    pub fn shell_prefix_offer(&self, tool: &str, input: &str) -> Option<String> {
        if canonical_permission_tool(tool) != "shell" {
            return None;
        }
        crate::permission::shell_prefix::offered_prefix(input)
    }

    /// Record an approved prefix for this session. Returns the entry to persist
    /// with the session so a resume restores it; empty when `prefix` is not a
    /// literal command.
    pub fn add_session_shell_prefix(&mut self, prefix: &str) -> Vec<(String, String)> {
        let Ok(parsed) = crate::permission::shell_prefix::ShellPrefix::parse(prefix) else {
            return Vec::new();
        };
        self.session_shell_prefixes.push(parsed);
        self.policy_changed();
        vec![(SESSION_SHELL_PREFIX_TOOL.to_string(), prefix.to_string())]
    }

    /// The folder a one-approval grant for this request would cover: the
    /// directory itself for `list_dir` (or an existing directory), otherwise
    /// the file's parent. `None` for tools outside [`FOLDER_GRANT_TOOLS`].
    pub fn folder_grant_scope(&self, tool: &str, input: &str) -> Option<PathBuf> {
        let tool = canonical_permission_tool(tool);
        if !FOLDER_GRANT_TOOLS.contains(&tool) {
            return None;
        }
        let absolute = normalize_path(Path::new(&resolve_absolute(input, &self.working_dir)));
        if tool == "list_dir" || absolute.is_dir() {
            Some(absolute)
        } else {
            absolute.parent().map(Path::to_path_buf)
        }
    }

    /// Allow each of `tools` on `folder` and everything beneath it for the
    /// rest of the session, in one user approval. Deny rules keep precedence
    /// because they are evaluated before the session allowlist. Returns the
    /// `(tool, pattern)` entries so the caller can persist them with the
    /// session.
    pub fn add_session_folder_grant(
        &mut self,
        folder: &Path,
        tools: &[&str],
    ) -> Vec<(String, String)> {
        let scopes = [
            crate::permission::pattern::exact_path_pattern(folder),
            crate::permission::pattern::descendant_path_pattern(folder),
        ];
        let mut entries = Vec::with_capacity(tools.len() * scopes.len());
        for tool in tools {
            for scope in &scopes {
                self.add_session_allowlist(tool.to_string(), scope);
                entries.push((tool.to_string(), scope.clone()));
            }
        }
        entries
    }

    /// An actual native file approval in the captured workspace. Absolute
    /// path requests exclude hook requests, whose input is tool-argument JSON.
    /// Checking the offer consumes neither a hook decision nor a policy grant.
    pub(crate) fn can_offer_workspace_edits(
        &self,
        tool: &str,
        input: &str,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> bool {
        if !WORKSPACE_EDIT_GRANT_TOOLS.contains(&tool)
            || !Path::new(input).is_absolute()
            || Path::new(&self.working_dir) != workspace.root()
            || workspace.validate().is_err()
        {
            return false;
        }
        resolve_path_allow_missing(Path::new(input))
            .is_some_and(|target| target.starts_with(workspace.root()))
    }

    pub(crate) fn add_workspace_edit_grant(
        &mut self,
        workspace: &crate::paths::WorkspaceBinding,
    ) -> anyhow::Result<Vec<(String, String)>> {
        workspace.validate().map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            Path::new(&self.working_dir) == workspace.root(),
            "permission workspace changed"
        );
        Ok(self.add_session_folder_grant(workspace.root(), &WORKSPACE_EDIT_GRANT_TOOLS))
    }

    /// Arm (or clear) the scoped grant the active prompt requested. Called on
    /// every prompt activation so a stale offer never outlives its prompt.
    /// Record the dialect of the session's shell. Anything but POSIX disables
    /// the read-only script auto-allow.
    pub(crate) fn set_shell_dialect(&mut self, dialect: crate::sandbox::ShellDialect) {
        self.shell_dialect = dialect;
    }

    pub fn set_prompt_grant_offer(&mut self, offer: Option<PromptGrantOffer>) {
        self.prompt_grant_offer = offer;
    }

    /// The pending prompt grant, when this request falls inside it. The UI
    /// consults this only for requests that already resolved to `Ask`.
    pub fn prompt_grant_offer_for(&self, tool: &str, input: &str) -> Option<PromptGrantOffer> {
        let offer = self.prompt_grant_offer.as_ref()?;
        let tool = canonical_permission_tool(tool);
        if !offer.tools.contains(&tool) {
            return None;
        }
        let absolute = resolve_absolute(input, &self.working_dir);
        let resolved = resolve_path_allow_missing(Path::new(&absolute))
            .unwrap_or_else(|| normalize_path(Path::new(&absolute)));
        let dir =
            resolve_path_allow_missing(&offer.dir).unwrap_or_else(|| normalize_path(&offer.dir));
        resolved.starts_with(&dir).then(|| offer.clone())
    }

    /// The user approved the pending prompt grant: add it to the session
    /// allowlist and stop offering it. Returns the entries to persist.
    pub fn accept_prompt_grant(&mut self) -> Vec<(String, String)> {
        let Some(offer) = self.prompt_grant_offer.take() else {
            return Vec::new();
        };
        self.add_session_folder_grant(&offer.dir, &offer.tools)
    }

    /// The user declined the pending prompt grant; later requests fall back to
    /// ordinary per-call approval without asking again.
    pub fn decline_prompt_grant(&mut self) {
        self.prompt_grant_offer = None;
    }

    pub fn set_mode(&mut self, mode: SecurityMode) {
        // An administrator's managed policy bounds every mode change.
        let mode = crate::config::managed::clamp_mode(mode);
        tracing::debug!("perm mode changed: {:?} -> {:?}", self.mode, mode);
        if self.mode != mode || self.user_mode != mode {
            self.policy_changed();
        }
        self.mode = mode;
        self.user_mode = mode;
        #[cfg(feature = "hooks")]
        crate::extras::hooks::set_active_permission_mode(mode);
    }

    /// Apply a prompt `%%mode=` directive. Prompt content is data, not the
    /// user's decision: a directive may narrow the active mode but can never
    /// raise it above the mode the user selected (CLI flag, config, or
    /// `/mode`). Returns whether the mode was applied.
    pub fn set_prompt_mode(&mut self, mode: SecurityMode) -> bool {
        if let Some(refusal) = crate::config::managed::mode_violation(mode) {
            tracing::warn!("{refusal}; ignoring the prompt directive");
            return false;
        }
        if mode.privilege_rank() > self.user_mode.privilege_rank() {
            tracing::warn!(
                "prompt directive requested mode {mode} above the user-selected {}; ignoring",
                self.user_mode
            );
            return false;
        }
        if self.mode != mode {
            self.policy_changed();
        }
        self.mode = mode;
        #[cfg(feature = "hooks")]
        crate::extras::hooks::set_active_permission_mode(mode);
        true
    }

    /// The workspace-relative spelling of an absolute path beneath the bound
    /// working directory, or `None` when the path lies outside it.
    fn workspace_relative(&self, abs_path: &str) -> Option<String> {
        let working_dir = normalize_path(Path::new(&self.working_dir));
        let normalized = normalize_path(Path::new(abs_path));
        let relative = normalized.strip_prefix(&working_dir).ok()?;
        if relative.as_os_str().is_empty() {
            return None;
        }
        Some(relative.to_string_lossy().into_owned())
    }

    /// Bounded compatibility data for the configured ceiling and active mode.
    /// Session approvals, hook decisions, counters and spill grants are absent.
    pub(crate) fn compatibility_fingerprint(&self) -> anyhow::Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        const MAX_POLICY_BYTES: usize = 1024 * 1024;
        const MAX_POLICY_ENTRIES: usize = 16 * 1024;
        anyhow::ensure!(
            self.rules.len() <= 128 && self.permission_modes.len() <= 6,
            "native permission policy exceeds its compatibility bound"
        );
        let mut bytes = 0usize;
        let mut entries = 0usize;
        let mut include = |value: &str| -> anyhow::Result<()> {
            bytes = bytes.checked_add(value.len()).ok_or_else(|| {
                anyhow::anyhow!("native permission policy exceeds its compatibility bound")
            })?;
            anyhow::ensure!(
                bytes <= MAX_POLICY_BYTES,
                "native permission policy exceeds its compatibility bound"
            );
            Ok(())
        };
        include(&self.working_dir)?;
        for (tool, rules) in &self.rules {
            include(tool)?;
            entries = entries.checked_add(rules.len()).ok_or_else(|| {
                anyhow::anyhow!("native permission policy exceeds its compatibility bound")
            })?;
            anyhow::ensure!(
                entries <= MAX_POLICY_ENTRIES,
                "native permission policy exceeds its compatibility bound"
            );
            for (pattern, _) in rules {
                let (original, regex, folded, _, _, _) = pattern.compatibility_fields();
                include(original)?;
                include(regex)?;
                if let Some(folded) = folded {
                    include(folded)?;
                }
            }
        }
        entries = entries
            .checked_add(self.ext_dir_rules.len())
            .ok_or_else(|| {
                anyhow::anyhow!("native permission policy exceeds its compatibility bound")
            })?;
        anyhow::ensure!(
            entries <= MAX_POLICY_ENTRIES,
            "native permission policy exceeds its compatibility bound"
        );
        for (pattern, _) in &self.ext_dir_rules {
            let (original, regex, folded, _, _, _) = pattern.compatibility_fields();
            include(original)?;
            include(regex)?;
            if let Some(folded) = folded {
                include(folded)?;
            }
        }
        for prefix in &self.shell_allow_prefixes {
            let (argv, _) = prefix.compatibility_fields();
            entries = entries.checked_add(argv.len()).ok_or_else(|| {
                anyhow::anyhow!("native permission policy exceeds its compatibility bound")
            })?;
            anyhow::ensure!(
                entries <= MAX_POLICY_ENTRIES,
                "native permission policy exceeds its compatibility bound"
            );
            for word in argv {
                include(word)?;
            }
        }
        if let Some(root) = &self.plan_write_root {
            // Reject before canonicalization/path cloning. Non-UTF8 policy
            // roots refuse compatibility instead of allocating a lossy view.
            include(
                root.configured
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("native permission root is not portable"))?,
            )?;
            include(
                root.canonical
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("native permission root is not portable"))?,
            )?;
        }
        // Only after every borrowed value and count is bounded may sorting
        // allocate. Rule resolution is order-independent (deny, specificity,
        // then Ask), so HashMap/config insertion order must not change identity.
        fn text(hash: &mut Sha256, value: &str) {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }
        fn action(action: Action) -> u8 {
            match action {
                Action::Allow => 1,
                Action::Ask => 2,
                Action::Deny => 3,
            }
        }
        fn mode(mode: SecurityMode) -> u8 {
            match mode {
                SecurityMode::Standard => 1,
                SecurityMode::Restrictive => 2,
                SecurityMode::ReadOnly => 3,
                SecurityMode::PlanWrite => 4,
                SecurityMode::Guarded => 5,
                SecurityMode::Yolo => 6,
            }
        }
        fn rule(pattern: &Pattern, permission: Action) -> [u8; 32] {
            let mut hash = Sha256::new();
            let (original, regex, folded, normalized, specificity, absolute) =
                pattern.compatibility_fields();
            text(&mut hash, original);
            text(&mut hash, regex);
            hash.update([folded.is_some() as u8]);
            if let Some(folded) = folded {
                text(&mut hash, folded);
            }
            hash.update([normalized as u8, absolute as u8, action(permission)]);
            hash.update((specificity as u64).to_le_bytes());
            hash.finalize().into()
        }
        fn rules(hash: &mut Sha256, values: &[(Pattern, Action)]) {
            let mut values: Vec<_> = values
                .iter()
                .map(|(pattern, permission)| rule(pattern, *permission))
                .collect();
            values.sort_unstable();
            hash.update((values.len() as u64).to_le_bytes());
            for value in values {
                hash.update(value);
            }
        }
        let mut hash = Sha256::new();
        hash.update(b"mini-agent-native-permission-policy-v1\0");
        hash.update([
            action(self.default_action),
            action(self.doom_loop_action),
            mode(self.mode),
            mode(self.user_mode),
            self.allow_all_mcp_calls as u8,
        ]);
        hash.update((self.permission_modes.len() as u64).to_le_bytes());
        for permission_mode in &self.permission_modes {
            hash.update([mode(*permission_mode)]);
        }
        text(&mut hash, &self.working_dir);
        let mut tools: Vec<_> = self.rules.iter().collect();
        tools.sort_unstable_by_key(|(a, _)| *a);
        hash.update((tools.len() as u64).to_le_bytes());
        for (tool, values) in tools {
            text(&mut hash, tool);
            rules(&mut hash, values);
        }
        rules(&mut hash, &self.ext_dir_rules);
        let mut prefixes = Vec::with_capacity(self.shell_allow_prefixes.len());
        for prefix in &self.shell_allow_prefixes {
            let (argv, specificity) = prefix.compatibility_fields();
            let mut prefix = Sha256::new();
            prefix.update((argv.len() as u64).to_le_bytes());
            for word in argv {
                text(&mut prefix, word);
            }
            prefix.update((specificity as u64).to_le_bytes());
            prefixes.push(<[u8; 32]>::from(prefix.finalize()));
        }
        prefixes.sort_unstable();
        hash.update((prefixes.len() as u64).to_le_bytes());
        for prefix in prefixes {
            hash.update(prefix);
        }
        hash.update([self.plan_write_root.is_some() as u8]);
        if let Some(root) = &self.plan_write_root {
            let current = std::fs::canonicalize(&root.configured)?;
            anyhow::ensure!(
                current == root.canonical,
                "native permission workspace changed"
            );
            let identity = crate::fs::checked_path_metadata(&current)?;
            crate::fs::ensure_same_file(&current, &root.identity, &identity)?;
            text(&mut hash, root.configured.to_str().unwrap());
            text(&mut hash, root.canonical.to_str().unwrap());
            hash.update(root.identity.identity_fingerprint());
            // This read is data-only; the actual controller must additionally
            // revalidate its retained WorkspaceBinding at admission/publication.
        }
        Ok(hash.finalize().into())
    }

    pub fn restore_user_mode(&mut self) {
        if self.mode != self.user_mode {
            self.policy_changed();
        }
        self.mode = self.user_mode;
        #[cfg(feature = "hooks")]
        crate::extras::hooks::set_active_permission_mode(self.mode);
    }

    pub fn mode(&self) -> SecurityMode {
        self.mode
    }

    /// Whether configured and CLI allow rules apply in the active mode (it is
    /// listed in `permission-modes`, or is yolo).
    pub(crate) fn allow_rules_apply(&self) -> bool {
        self.apply_rules()
    }

    /// Whether a prompt `%%mode=` directive narrowed the active mode below the
    /// mode the user selected, so a mode flag alone cannot widen it.
    pub(crate) fn mode_narrowed_by_prompt(&self) -> bool {
        self.mode != self.user_mode
    }

    pub(crate) fn user_mode(&self) -> SecurityMode {
        self.user_mode
    }

    #[cfg(feature = "mcp")]
    pub fn set_allow_all_mcp_calls(&mut self, allow: bool) {
        if self.allow_all_mcp_calls != allow {
            self.policy_changed();
        }
        self.allow_all_mcp_calls = allow;
    }

    /// Treats `dir` (resolved through symlinks) and everything under it as an
    /// allowed external directory, like Claude Code's added working directories.
    /// Only the external-directory prompt is lifted: the per-tool rules,
    /// protected paths and every explicit deny, including an `external_directory`
    /// deny, still apply (a deny wins over this allow).
    pub(crate) fn allow_external_directory(&mut self, dir: &Path) {
        let Some(resolved) = resolve_path_allow_missing(dir) else {
            return;
        };
        for encoded in [
            crate::permission::pattern::descendant_path_pattern(&resolved),
            crate::permission::pattern::exact_path_pattern(&resolved),
        ] {
            if let Some(pattern) = Pattern::new_generated_path_scope(&encoded) {
                self.ext_dir_rules.push((pattern, Action::Allow));
            }
        }
        self.policy_changed();
    }

    fn policy_changed(&mut self) {
        self.compatibility_revision = self
            .compatibility_revision
            .and_then(|revision| revision.checked_add(1));
    }

    pub(crate) fn compatibility_revision(&self) -> Option<u64> {
        self.compatibility_revision
    }

    fn is_path_tool(&self, tool: &str) -> bool {
        is_path_tool_name(tool)
    }

    fn is_external_path(&mut self, path_str: &str) -> bool {
        let p = Path::new(path_str);
        let p = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&self.working_dir).join(p)
        };
        self.is_external_resolved(resolve_path_allow_missing(&p).as_deref())
    }

    fn is_external_resolved(&mut self, normalized: Option<&Path>) -> bool {
        let Some(normalized) = normalized else {
            return true;
        };
        let normalized_cwd = if let Some(cached) = &self.cached_resolved_cwd {
            if let Ok(metadata) = std::fs::symlink_metadata(cached) {
                if metadata.is_dir() {
                    Some(cached.clone())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let normalized_cwd = normalized_cwd.or_else(|| {
            let resolved = resolve_path_allow_missing(Path::new(&self.working_dir));
            self.cached_resolved_cwd = resolved.clone();
            resolved
        });

        match normalized_cwd {
            Some(cwd) => !normalized.starts_with(&cwd),
            None => true, // Fail-closed: if we can't resolve cwd, treat as external
        }
    }

    fn match_ext_dir(&self, path_str: &str) -> Option<Action> {
        self.match_ext_dir_resolved(resolve_path_allow_missing(Path::new(path_str)).as_deref())
    }

    fn match_ext_dir_resolved(&self, resolved: Option<&Path>) -> Option<Action> {
        let resolved = resolved?.to_string_lossy();
        self.match_ext_dir_bound(&resolved)
    }

    fn match_ext_dir_bound(&self, path_str: &str) -> Option<Action> {
        #[cfg(windows)]
        {
            // Callers may configure anchored raw regexes against either the
            // ordinary Win32 spelling or the canonical verbatim spelling.
            // Evaluate both without changing separators, and combine matches
            // fail-closed so a permissive spelling cannot mask a restrictive
            // one. This also covers bound LSP paths, which deliberately avoid
            // a second filesystem resolution after authorization.
            let ordinary = crate::permission::pattern::normalize_policy_path(path_str);
            let verbatim = windows_verbatim_policy_path(&ordinary);
            let mut decision = None;
            for (pattern, action) in &self.ext_dir_rules {
                let matches = |path: &str| {
                    if *action == Action::Deny {
                        pattern.matches_path_for_deny(path)
                    } else {
                        pattern.matches_path(path)
                    }
                };
                if matches(path_str)
                    || matches(&ordinary)
                    || verbatim.as_deref().is_some_and(matches)
                {
                    decision = Some(match (decision, *action) {
                        (_, Action::Deny) | (Some(Action::Deny), _) => Action::Deny,
                        (_, Action::Ask) | (Some(Action::Ask), _) => Action::Ask,
                        _ => Action::Allow,
                    });
                }
            }
            return decision;
        }
        // Evaluate every rule so the outcome follows the documented
        // order-independent precedence (any deny, then the most specific
        // pattern, then ask over allow) rather than map iteration order.
        #[cfg(not(windows))]
        {
            let matched: SmallVec<[(usize, Action); 4]> = self
                .ext_dir_rules
                .iter()
                .filter(|(pattern, action)| {
                    if *action == Action::Deny {
                        pattern.matches_path_for_deny(path_str)
                    } else {
                        pattern.matches_path(path_str)
                    }
                })
                .map(|(pattern, action)| (pattern.specificity(), *action))
                .collect();
            Self::resolve_matched(&matched)
        }
    }

    /// Feeds a hook-denied call into doom-loop detection. A hook deny never
    /// reaches `check`/`check_path`, so without this a denied call could
    /// retry forever invisibly to doom detection.
    #[cfg(feature = "hooks")]
    pub fn record_blocked(&mut self, tool: &str, input: &str) {
        self.track_doom_loop(canonical_permission_tool(tool), input);
    }

    fn track_doom_loop(&mut self, tool: &str, input: &str) {
        let current = (tool.to_string(), input.to_string());
        match &self.last_call {
            Some(prev) if *prev == current => {
                self.consecutive_repeat_count += 1;
            }
            _ => {
                self.last_call = Some(current);
                self.consecutive_repeat_count = 1;
            }
        }
    }

    fn is_doom_loop(&self) -> bool {
        self.consecutive_repeat_count >= 3
    }

    fn count_doom_loop(&self) -> usize {
        self.consecutive_repeat_count
    }
}

#[cfg(feature = "hooks")]
tokio::task_local! {
    static HOOK_PERMISSION_TOKEN: u64;
}

#[cfg(feature = "hooks")]
pub(crate) async fn scope_hook_permission<F: std::future::Future>(
    token: u64,
    future: F,
) -> F::Output {
    HOOK_PERMISSION_TOKEN.scope(token, future).await
}

/// The more restrictive of two actions (deny, then ask, then allow).
fn stricter_action(left: Action, right: Action) -> Action {
    let rank = |action: Action| match action {
        Action::Allow => 0,
        Action::Ask => 1,
        Action::Deny => 2,
    };
    if rank(right) > rank(left) {
        right
    } else {
        left
    }
}

/// Deny rules captured from a [`PermissionChecker`] for filtering the entries
/// a walking tool (`grep`, `find_files`, `list_dir`) would surface.
#[derive(Clone)]
pub(crate) struct PathDenyProbe {
    working_dir: PathBuf,
    /// Deny patterns and whether they are path-tool patterns (matched with
    /// the case-folding deny semantics).
    rules: Vec<(Pattern, bool)>,
    ext_dir_deny: Vec<Pattern>,
    /// The probe serves a recursive walker, which must not enter procfs
    /// process directories.
    proc_walker: bool,
}

impl PathDenyProbe {
    /// True when no rule could ever deny a path, so walkers can skip the probe.
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.ext_dir_deny.is_empty()
    }

    /// Whether any captured deny rule matches `path`, which is either
    /// workspace-relative or absolute. Both the absolute and, beneath the
    /// workspace, the workspace-relative spelling are evaluated, mirroring
    /// `check_path` and `check_bound_path`.
    pub(crate) fn is_denied(&self, path: &Path) -> bool {
        let (absolute, relative) = if path.is_absolute() {
            let absolute = normalize_path(path);
            let relative = absolute
                .strip_prefix(&self.working_dir)
                .ok()
                .filter(|relative| !relative.as_os_str().is_empty())
                .map(Path::to_path_buf);
            (absolute, relative)
        } else {
            let relative = normalize_path(path);
            let absolute = normalize_path(&self.working_dir.join(&relative));
            let relative = (!relative.as_os_str().is_empty() && relative != Path::new("."))
                .then_some(relative);
            (absolute, relative)
        };
        if is_proc_secret_path(&absolute, self.proc_walker) {
            return true;
        }
        let absolute = absolute.to_string_lossy();
        let relative = relative.as_ref().map(|relative| relative.to_string_lossy());
        let mut inputs: SmallVec<[&str; 2]> = SmallVec::new();
        inputs.push(&absolute);
        if let Some(relative) = relative.as_deref() {
            inputs.push(relative);
        }
        for (pattern, path_rule) in &self.rules {
            let matched = inputs.iter().any(|input| {
                if *path_rule {
                    pattern.matches_path_for_deny(input)
                } else {
                    pattern.matches(input)
                }
            });
            if matched {
                return true;
            }
        }
        let external = !Path::new(absolute.as_ref()).starts_with(&self.working_dir);
        external
            && self
                .ext_dir_deny
                .iter()
                .any(|pattern| ext_dir_deny_matches(pattern, &absolute))
    }
}

const PROC_SECRET_DENIAL: &str =
    "Blocked: procfs process environment, command line and memory are never readable";

/// Tools that recurse below the path they are given.
fn is_proc_walker_tool(tool: &str) -> bool {
    matches!(
        canonical_permission_tool(tool),
        "grep" | "find_files" | "js/grep" | "js/glob"
    )
}

/// Whether `path` selects a procfs file that exposes a process's secrets: the
/// environment (`environ`, which carries env-held tokens), `cmdline`, or the
/// address space (`mem`) of `self`, `thread-self`, or any pid, including the
/// per-thread `task/<tid>/` spellings. With `walker` set, the directories
/// that contain those files (`/proc` and the process directories) are
/// refused too so a recursive grep or find cannot reach them. Built in and
/// not configurable: no rule, mode, or session grant widens it.
fn is_proc_secret_path(path: &Path, walker: bool) -> bool {
    use std::path::Component;
    let mut components = path.components();
    if !matches!(components.next(), Some(Component::RootDir)) {
        return false;
    }
    let mut names = components.filter_map(|component| match component {
        Component::Normal(name) => name.to_str(),
        _ => None,
    });
    if names.next() != Some("proc") {
        return false;
    }
    let rest: SmallVec<[&str; 6]> = names.collect();
    let Some((process, tail)) = rest.split_first() else {
        return walker;
    };
    let is_process = matches!(*process, "self" | "thread-self")
        || (!process.is_empty() && process.bytes().all(|b| b.is_ascii_digit()));
    if !is_process {
        return false;
    }
    let leaf = match tail {
        ["task", _, leaf @ ..] => leaf,
        ["task"] => return walker,
        leaf => leaf,
    };
    match leaf.first() {
        Some(&"environ" | &"cmdline" | &"mem") => true,
        None => walker,
        Some(_) => false,
    }
}

fn ext_dir_deny_matches(pattern: &Pattern, path: &str) -> bool {
    if pattern.matches_path_for_deny(path) {
        return true;
    }
    #[cfg(windows)]
    {
        let ordinary = crate::permission::pattern::normalize_policy_path(path);
        if pattern.matches_path_for_deny(&ordinary) {
            return true;
        }
        if let Some(verbatim) = windows_verbatim_policy_path(&ordinary) {
            return pattern.matches_path_for_deny(&verbatim);
        }
    }
    false
}

/// Whether a workspace-relative path selects Git execution metadata or
/// administration that can redirect it, at any repository depth.
/// ASCII case folding also covers case-insensitive filesystems.
fn is_git_execution_metadata(relative: &str) -> bool {
    let relative = relative.replace('\\', "/");
    let parts: Vec<&str> = relative
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    parts.iter().enumerate().any(|(index, part)| {
        if !part.eq_ignore_ascii_case(".git") {
            return false;
        }
        match &parts[index + 1..] {
            // A linked worktree's gitfile can redirect Git to another directory.
            [] => true,
            [entry]
                if ["config", "config.worktree", "commondir"]
                    .iter()
                    .any(|name| entry.eq_ignore_ascii_case(name)) =>
            {
                true
            }
            [entry, ..] => ["hooks", "info", "modules", "worktrees"]
                .iter()
                .any(|name| entry.eq_ignore_ascii_case(name)),
        }
    })
}

/// The AllowAlways scope for a path-tool prompt that carries no
/// caller-supplied suggestion: exactly the prompted path, encoded as a
/// literal scope so a `*`, `?` or `[` in a model-chosen path never widens the
/// grant into a glob (a prompt for `/home/me/**` must not approve the whole
/// tree). The path is tilde-expanded and lexically normalized the same way
/// [`PermissionChecker::check_path`] spells its inputs, so the grant matches
/// the re-check. `None` for non-path tools, whose AllowAlways keys are
/// already compared literally.
pub(crate) fn exact_allow_scope_for_input(tool: &str, input: &str) -> Option<String> {
    if !is_path_tool_name(canonical_permission_tool(tool)) {
        return None;
    }
    let expanded = crate::fs::expand_tilde(input);
    Some(crate::permission::pattern::exact_path_pattern(
        &normalize_path(Path::new(&expanded)),
    ))
}

/// The session-approval identity of a shell command run from `workdir`: the
/// same spelling as the script the shell receives, so it is readable in
/// `/permissions` and per directory.
pub(crate) fn shell_workdir_identity(command: &str, workdir: &Path) -> String {
    format!(
        "cd -- '{}' || exit 1; {command}",
        workdir.to_string_lossy().replace('\'', "'\\''")
    )
}

/// The strings a deny rule is matched against for one call: the policy input,
/// its identity, a fetch identity's bare URL, and each line of a shell script.
fn deny_probe_inputs<'a>(
    tool: &str,
    policy_input: &'a str,
    identity: &'a str,
) -> SmallVec<[&'a str; 4]> {
    let mut deny_inputs: SmallVec<[&str; 4]> = SmallVec::new();
    deny_inputs.push(policy_input);
    deny_inputs.push(identity);
    // A live fetch identity carries a ` destinations=[...]` suffix; an
    // exact-URL deny must still match the bare URL (as it does on a cache
    // hit), not only a trailing-wildcard pattern.
    if is_url_identity_tool(tool)
        && let Some((bare_url, _)) = identity.split_once(" destinations=[")
    {
        deny_inputs.push(bare_url);
    }
    if tool == "shell" {
        for line in policy_input.lines() {
            let line = line.trim();
            if !line.is_empty() && line != policy_input {
                deny_inputs.push(line);
            }
        }
    }
    deny_inputs
}

/// Rewrites a rule written for the built-in Exa server's pre-2026-11-21 name
/// (`mcp_tool:Exa Web Search:...`) to its valid id, so existing rules keep
/// matching (mini-agent-n02qh). Returns `None` for any other rule.
fn migrate_legacy_exa_rule(pattern: &str) -> Option<String> {
    pattern
        .strip_prefix("mcp_tool:Exa Web Search:")
        .map(|rest| format!("mcp_tool:exa:{rest}"))
}

/// Tools whose permission identity is a URL (or URL-shaped destination list),
/// so their deny globs use [`fetch_deny_glob`] widening.
fn is_url_identity_tool(tool: &str) -> bool {
    matches!(tool, "js/fetch" | "web_fetch" | "web_search")
}

/// Whether a glob rule for `tool` compiles with `*` crossing `/`. The matched
/// input of these tools is an opaque string, not a path: a URL deny, a shell
/// deny or ask (`curl *` must cover `curl https://x/y`, nvnkx.61) and every
/// `mcp_tool:{server}:{operation}` rule, because MCP operations and
/// server-chosen tool names may contain `/` (nvnkx.190).
fn widens_star(tool: &str, action: Action) -> bool {
    match tool {
        "mcp_tool" => true,
        "shell" | "bash" => matches!(action, Action::Deny | Action::Ask),
        _ => is_url_identity_tool(tool) && action == Action::Deny,
    }
}

/// Compile `pat` with `*` widened. Shell and MCP rules keep the user's own
/// spelling as `original` so denial messages quote the rule as written.
fn widened_pattern(tool: &str, pat: &str) -> Pattern {
    let mut pattern = Pattern::new(&fetch_deny_glob(pat));
    if !is_url_identity_tool(tool) {
        pattern.original = pat.to_owned();
    }
    pattern
}

/// A URL-identity (`js/fetch`, `web_fetch`, `web_search`) deny glob with every `*` run widened to `**`. Fetch identities
/// are URLs, so a deny of `https://example.com/*` or `*` must not stop matching
/// at the first `/` (mini-agent-ewqgo); a narrower deny would let a path through.
pub(crate) fn fetch_deny_glob(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 2);
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '*' {
            while chars.peek() == Some(&'*') {
                chars.next();
            }
            out.push_str("**");
        } else {
            out.push(c);
        }
    }
    out
}

fn is_path_tool_name(tool: &str) -> bool {
    matches!(
        tool,
        "read"
            | "write"
            | "edit"
            | "notebook_edit"
            | "grep"
            | "find_files"
            | "list_dir"
            | "js/read_file"
            | "js/write_file"
            | "lsp_diagnostics"
            | "lsp_navigate"
    )
}

/// The other file-modifying rule keys that share `tool`'s capability.
fn write_family_siblings(tool: &str) -> &'static [&'static str] {
    match tool {
        "write" => &["edit", "notebook_edit", "js/write_file"],
        "edit" => &["write", "notebook_edit", "js/write_file"],
        "notebook_edit" => &["write", "edit", "js/write_file"],
        "js/write_file" => &["write", "edit", "notebook_edit"],
        _ => &[],
    }
}

fn permission_tool_aliases(tool: &str) -> &'static [&'static str] {
    match tool {
        "shell" => &["bash"],
        "bash" => &["shell"],
        "read" => &["js/read_file", "lsp_diagnostics", "lsp_navigate"],
        "write" => &["js/write_file"],
        _ => &[],
    }
}

fn canonical_permission_tool(tool: &str) -> &str {
    match tool {
        "bash" => "shell",
        "fetch" => "js/fetch",
        "write_todo_list" => "todo_write",
        _ => tool,
    }
}

fn resolve_absolute(path: &str, working_dir: &str) -> String {
    let expanded = crate::fs::expand_tilde(path);
    let p = Path::new(&expanded);
    if p.is_absolute() {
        p.to_string_lossy().into_owned()
    } else {
        Path::new(working_dir)
            .join(p)
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(windows)]
fn windows_verbatim_policy_path(path: &str) -> Option<String> {
    if path.starts_with(r"\\?\") {
        Some(path.to_string())
    } else if let Some(rest) = path.strip_prefix(r"\\") {
        Some(format!(r"\\?\UNC\{rest}"))
    } else {
        let bytes = path.as_bytes();
        (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
        .then(|| format!(r"\\?\{path}"))
    }
}

#[cfg(all(test, windows))]
mod windows_workspace_authority_tests {
    use super::*;

    #[test]
    fn windows_workspace_authority_drive_and_unc_spelling_parity() {
        assert_eq!(
            windows_verbatim_policy_path(r"C:\projects\mini-agent"),
            Some(r"\\?\C:\projects\mini-agent".to_string())
        );
        assert_eq!(
            windows_verbatim_policy_path(r"\\server\share\mini-agent"),
            Some(r"\\?\UNC\server\share\mini-agent".to_string())
        );

        let workspace = std::env::temp_dir().join(format!(
            "mini-agent-workspace-authority-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&workspace).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Simple(Action::Allow)),
            write: Some(ToolPerm::Simple(Action::Allow)),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .unwrap();

        assert_eq!(Path::new(&checker.working_dir), binding.root());
        let target = binding.root().join("gold-eiffel.js");
        assert_eq!(
            checker.check_bound_path("write", &target.to_string_lossy()),
            CheckResult::Allowed
        );
        checker.rebind_working_dir(binding.root()).unwrap();
        assert_eq!(
            checker.check_bound_path("read", &target.to_string_lossy()),
            CheckResult::Allowed
        );
        drop(binding);
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn windows_bound_paths_match_forward_slash_policy_patterns() {
        let workspace = std::env::temp_dir().join(format!(
            "mini-agent-bound-path-pattern-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(workspace.join("nested")).unwrap();
        let config = PermissionConfig {
            write: Some(ToolPerm::Granular(
                [("nested/**".to_string(), Action::Allow)].into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Restrictive,
            Some(workspace.clone()),
            Some(vec!["restrictive".to_string()]),
        )
        .unwrap();

        let target = workspace.join("nested/file.txt");
        assert_eq!(
            checker.check_bound_path("write", &target.to_string_lossy()),
            CheckResult::Allowed
        );

        std::fs::remove_dir_all(workspace).unwrap();
    }
}

#[cfg(test)]
impl CheckResult {
    /// Collapse a rule-specific deny text to its stable prefix for assertions
    /// that do not care which rule fired.
    pub(crate) fn rule_denied(self) -> CheckResult {
        match self {
            CheckResult::Denied(message) if message.starts_with("Blocked by deny rule") => {
                CheckResult::Denied("Blocked by deny rule".to_string())
            }
            other => other,
        }
    }
}

/// The model-visible denial for a matching deny rule. The prefix stays
/// stable; the rule that fired is appended, bounded and on one line.
fn deny_rule_denial(rule: &str) -> CheckResult {
    const MAX: usize = 160;
    let rule: String = rule
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX)
        .collect();
    CheckResult::Denied(format!("Blocked by deny rule: {rule}"))
}

/// Tool name under which a prompt-approved shell prefix is stored with the
/// session (never a real tool, so it can never match a request itself).
pub(crate) const SESSION_SHELL_PREFIX_TOOL: &str = "shell_prefix";

fn normalize_path(path: &Path) -> PathBuf {
    crate::fs::lexical_normalize(path)
}

/// Resolve symlinks in the existing portion of a path while permitting a
/// non-existent suffix. Errors other than a missing path fail closed.
pub(crate) fn resolve_path_allow_missing(path: &Path) -> Option<PathBuf> {
    fn resolve(path: &Path, symlink_depth: usize) -> Option<PathBuf> {
        if symlink_depth > 40 {
            return None;
        }

        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(path)
        };
        let mut resolved = PathBuf::new();
        // `resolved` ends in existing, non-symlink components that have not yet
        // been canonicalized. They are canonicalized once, lazily, instead of
        // re-walking the growing prefix for every component. Windows keeps the
        // eager form so every later probe uses the verbatim spelling.
        let mut pending = false;
        let flush = |resolved: &mut PathBuf, pending: &mut bool| -> Option<()> {
            if *pending {
                *resolved = resolved.canonicalize().ok()?;
                *pending = false;
            }
            Some(())
        };

        for component in absolute.components() {
            match component {
                std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                    resolved.push(component.as_os_str());
                }
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    flush(&mut resolved, &mut pending)?;
                    resolved.pop();
                }
                std::path::Component::Normal(name) => {
                    let candidate = resolved.join(name);
                    match std::fs::symlink_metadata(&candidate) {
                        Ok(metadata) if metadata.file_type().is_symlink() => {
                            let target = std::fs::read_link(&candidate).ok()?;
                            flush(&mut resolved, &mut pending)?;
                            let target = if target.is_absolute() {
                                target
                            } else {
                                resolved.join(target)
                            };
                            resolved = resolve(&target, symlink_depth + 1)?;
                        }
                        Ok(_) => {
                            resolved = candidate;
                            pending = true;
                            if cfg!(windows) {
                                flush(&mut resolved, &mut pending)?;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            flush(&mut resolved, &mut pending)?;
                            resolved.push(name);
                        }
                        Err(_) => return None,
                    }
                }
            }
        }
        flush(&mut resolved, &mut pending)?;

        Some(resolved)
    }

    resolve(path, 0).map(|resolved| normalize_path(&resolved))
}

/// Canonicalize the non-pattern prefix so external-directory rules are matched
/// against the same resolved path used for workspace containment.
fn resolve_glob_pattern(pattern: &str) -> String {
    let expanded = crate::fs::expand_tilde(pattern);
    let Some(wildcard) = expanded.find(['*', '?']) else {
        return resolve_path_allow_missing(Path::new(&expanded))
            .unwrap_or_else(|| PathBuf::from(expanded))
            .to_string_lossy()
            .into_owned();
    };
    let Some(prefix_end) = expanded[..wildcard]
        .rfind(['/', '\\'])
        .map(|index| index + 1)
    else {
        return expanded;
    };
    let Some(prefix) = resolve_path_allow_missing(Path::new(&expanded[..prefix_end])) else {
        return expanded;
    };
    prefix
        .join(&expanded[prefix_end..])
        .to_string_lossy()
        .into_owned()
}

/// Produce a canonical alias for an absolute filesystem glob. The authored
/// spelling remains active for stable handle-bound checks; the alias also
/// covers resolved path aliases and symlinked prefixes. Relative rules remain
/// relative to the captured workspace and never consult process CWD here.
fn canonical_tool_path_pattern(pattern: &str) -> Option<String> {
    let expanded = crate::fs::expand_tilde(pattern);
    if Path::new(&expanded).is_absolute() {
        let canonical = resolve_glob_pattern(&expanded);
        (canonical != expanded).then_some(canonical)
    } else {
        None
    }
}

fn is_plan_file(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("PLAN") && name.ends_with(".md"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    use crate::tests::support::temp::TempDir;

    fn plan_write_checker(
        workspace: &Path,
        config: PermissionConfig,
        apply_rules: bool,
    ) -> PermissionChecker {
        PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::PlanWrite,
            Some(workspace.to_path_buf()),
            apply_rules.then(|| vec!["planwrite".to_string()]),
        )
        .expect("valid plan-write permission fixture")
    }

    #[test]
    fn plan_write_path_authorization_allows_workspace_plan_files() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let plans = workspace.join("docs/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let mut checker = plan_write_checker(&workspace, PermissionConfig::default(), false);

        for path in [
            workspace.join("PLAN.md"),
            plans.join("PLAN-security.md"),
            plans.join("PLAN-nonexistent.md"),
        ] {
            assert_eq!(
                checker.check_path("write", &path.to_string_lossy()),
                CheckResult::Allowed,
                "workspace-contained plan should be eligible: {}",
                path.display()
            );
        }
        assert!(matches!(
            checker.check_path("write", &plans.join("notes.md").to_string_lossy()),
            CheckResult::Denied(_)
        ));
    }

    #[test]
    fn plan_write_path_authorization_rejects_external_lookalikes() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let sibling = temp.path().join("workspace-sibling");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let mut checker = plan_write_checker(&workspace, PermissionConfig::default(), false);

        let home_lookalike = PathBuf::from(crate::fs::expand_tilde("~/PLAN-private.md"));
        let temp_lookalike = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("PLAN-outside-{}.md", std::process::id()));
        for path in [
            sibling.join("PLAN.md"),
            external.join("PLAN.md"),
            workspace.join("../external/PLAN-via-dotdot.md"),
            home_lookalike,
            temp_lookalike,
        ] {
            assert!(
                matches!(
                    checker.check_path("write", &path.to_string_lossy()),
                    CheckResult::Denied(_)
                ),
                "external plan lookalike must not receive PlanWrite privilege: {}",
                path.display()
            );
        }
    }

    #[test]
    fn plan_write_path_authorization_preserves_explicit_external_prompt_policy() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let config = PermissionConfig {
            write: Some(ToolPerm::Simple(Action::Ask)),
            ..PermissionConfig::default()
        };
        let mut checker = plan_write_checker(&workspace, config, true);

        assert_eq!(
            checker.check_path("write", &external.join("PLAN.md").to_string_lossy()),
            CheckResult::Ask,
            "an ineligible lookalike must continue through ordinary configured policy"
        );
    }

    #[test]
    fn plan_write_path_authorization_never_overrides_explicit_deny() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = PermissionConfig {
            write: Some(ToolPerm::Simple(Action::Deny)),
            ..PermissionConfig::default()
        };
        let mut checker = plan_write_checker(&workspace, config, true);

        assert!(matches!(
            checker.check_path("write", &workspace.join("PLAN.md").to_string_lossy()),
            CheckResult::Denied(_)
        ));
    }

    #[test]
    fn plan_write_path_authorization_rejects_symlink_escapes() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let external_plan = external.join("PLAN.md");
        std::fs::write(&external_plan, "sentinel").unwrap();
        symlink(&external, workspace.join("linked-parent")).unwrap();
        symlink(&external_plan, workspace.join("PLAN-linked.md")).unwrap();
        let mut checker = plan_write_checker(&workspace, PermissionConfig::default(), false);

        for path in [
            workspace.join("linked-parent/PLAN.md"),
            workspace.join("PLAN-linked.md"),
        ] {
            assert!(
                matches!(
                    checker.check_path("write", &path.to_string_lossy()),
                    CheckResult::Denied(_)
                ),
                "symlink escape must not receive PlanWrite privilege: {}",
                path.display()
            );
        }
        assert_eq!(std::fs::read_to_string(external_plan).unwrap(), "sentinel");
    }

    #[test]
    fn plan_write_path_authorization_rejects_workspace_root_replacement() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let original_workspace = temp.path().join("original-workspace");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let mut checker = plan_write_checker(&workspace, PermissionConfig::default(), false);

        std::fs::rename(&workspace, &original_workspace).unwrap();
        symlink(&external, &workspace).unwrap();

        for tool in ["write", "edit", "js/write_file"] {
            assert!(
                matches!(
                    checker.check_path(tool, &workspace.join("PLAN.md").to_string_lossy()),
                    CheckResult::Denied(_)
                ),
                "{tool} must reject a replaced workspace root"
            );
        }
        assert!(!external.join("PLAN.md").exists());
    }

    #[test]
    fn plan_write_path_authorization_accepts_originally_symlinked_workspace() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let workspace_link = temp.path().join("workspace-link");
        std::fs::create_dir_all(&workspace).unwrap();
        symlink(&workspace, &workspace_link).unwrap();
        let mut checker = plan_write_checker(&workspace_link, PermissionConfig::default(), false);

        assert_eq!(
            checker.check_path("write", &workspace_link.join("PLAN.md").to_string_lossy()),
            CheckResult::Allowed
        );
    }

    #[test]
    fn external_directory_allow_does_not_follow_workspace_symlink() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        symlink(&external, workspace.join("evil-link")).unwrap();

        let config = PermissionConfig {
            external_directory: Some(
                [(format!("{}/**", workspace.to_string_lossy()), Action::Allow)].into(),
            ),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission test configuration");

        let result = checker.check_path(
            "write",
            &workspace.join("evil-link/new-file").to_string_lossy(),
        );

        assert!(
            matches!(result, CheckResult::Ask),
            "resolved external target must not match the workspace allow rule, got {result:?}"
        );
    }

    #[test]
    fn bound_permission_identity_keeps_denied_root_during_pathname_swap() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let replacement = temp.path().join("replacement");
        let retained = temp.path().join("workspace-retained");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&replacement).unwrap();
        std::fs::write(workspace.join("sentinel.txt"), "denied-original").unwrap();
        std::fs::write(replacement.join("sentinel.txt"), "allowed-replacement").unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let replacement = replacement.canonicalize().unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&workspace).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    (format!("{}/**", workspace.to_string_lossy()), Action::Deny),
                    (
                        format!("{}/**", replacement.to_string_lossy()),
                        Action::Allow,
                    ),
                ]
                .into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid bound-workspace permission fixture");

        std::fs::rename(&workspace, &retained).unwrap();
        symlink(&replacement, &workspace).unwrap();
        let relative = Path::new("sentinel.txt");
        let logical = binding.logical_relative_path(relative).unwrap();
        let ambient = std::fs::canonicalize(workspace.join(relative)).unwrap();
        assert_eq!(
            checker.check_path("read", &ambient.to_string_lossy()),
            CheckResult::Allowed,
            "the mutable ambient replacement is intentionally configured as allowed"
        );
        assert_eq!(
            checker
                .check_bound_path("read", &logical.to_string_lossy())
                .rule_denied(),
            CheckResult::Denied("Blocked by deny rule".to_string()),
            "the captured workspace's denied identity must not become the replacement identity"
        );

        std::fs::remove_file(&workspace).unwrap();
        std::fs::rename(&retained, &workspace).unwrap();
    }

    #[test]
    fn bound_permission_identity_matches_relative_path_rules() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(workspace.join("src/nested")).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("secret.txt".to_string(), Action::Deny),
                    ("src/**".to_string(), Action::Deny),
                    ("allowed/**".to_string(), Action::Allow),
                ]
                .into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Restrictive,
            Some(workspace.clone()),
            Some(vec!["restrictive".to_string()]),
        )
        .expect("valid relative-path permission fixture");

        assert_eq!(
            checker
                .check_bound_path("read", &workspace.join("secret.txt").to_string_lossy())
                .rule_denied(),
            CheckResult::Denied("Blocked by deny rule".to_string())
        );
        assert_eq!(
            checker
                .check_bound_path(
                    "read",
                    &workspace.join("src/nested/value.rs").to_string_lossy()
                )
                .rule_denied(),
            CheckResult::Denied("Blocked by deny rule".to_string())
        );
        assert_eq!(
            checker.check_bound_path(
                "read",
                &workspace.join("allowed/value.txt").to_string_lossy()
            ),
            CheckResult::Allowed,
            "a relative allow rule must match the capability-relative identity"
        );
        checker.add_session_allowlist("read".to_string(), "session/**");
        assert_eq!(
            checker.check_bound_path(
                "read",
                &workspace.join("session/value.txt").to_string_lossy()
            ),
            CheckResult::Allowed,
            "a relative session allowlist must match the capability-relative identity"
        );
    }

    #[test]
    fn session_shell_prefix_allows_literal_commands_only_and_denies_still_win() {
        let temp = TempDir::new_canonical("permission-checker");
        let config = PermissionConfig {
            bash: Some(ToolPerm::Granular(
                [("mytool run danger*".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Guarded,
            Some(temp.path().to_owned()),
            None,
        )
        .unwrap();
        assert_eq!(checker.shell_prefix_offer("shell", "ls; rm x"), None);
        assert_eq!(checker.shell_prefix_offer("read", "mytool run foo"), None);
        let offer = checker
            .shell_prefix_offer("shell", "mytool run foo")
            .expect("literal two-word command is offered");
        assert_eq!(offer, "mytool run");
        assert_eq!(checker.check("shell", "mytool run bar"), CheckResult::Ask);
        let entries = checker.add_session_shell_prefix(&offer);
        assert_eq!(entries, vec![("shell_prefix".to_string(), offer.clone())]);
        assert_eq!(
            checker.check("shell", "mytool run bar"),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check("shell", "mytool run bar baz"),
            CheckResult::Allowed
        );
        assert_ne!(
            checker.check("shell", "mytool run bar; rm x"),
            CheckResult::Allowed
        );
        assert_ne!(checker.check("shell", "mytool runx"), CheckResult::Allowed);
        assert_ne!(checker.check("shell", "mytool other"), CheckResult::Allowed);
        assert!(matches!(
            checker.check("shell", "mytool run danger1"),
            CheckResult::Denied(_)
        ));
        // A resumed session restores the grant from its persisted entry.
        let mut resumed = PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig::default()),
            SecurityMode::Guarded,
            Some(temp.path().to_owned()),
            None,
        )
        .unwrap();
        resumed.load_session_allowlist(&entries);
        assert_eq!(
            resumed.check("shell", "mytool run again"),
            CheckResult::Allowed
        );
    }

    #[test]
    fn denials_name_the_mode_or_the_rule_that_fired() {
        let temp = TempDir::new_canonical("permission-checker");
        let root = temp.path().to_owned();
        let mut readonly = PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig::default()),
            SecurityMode::ReadOnly,
            Some(root.clone()),
            None,
        )
        .unwrap();
        let CheckResult::Denied(message) = readonly.check("shell", "touch x") else {
            panic!("readonly mode must deny shell");
        };
        assert!(
            message.starts_with("Blocked by permission rules"),
            "{message}"
        );
        assert!(message.contains("readonly mode"), "{message}");
        assert!(message.contains("/mode"), "{message}");

        let config = PermissionConfig {
            bash: Some(ToolPerm::Granular(
                [("git push*".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let mut guarded = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Guarded,
            Some(root),
            None,
        )
        .unwrap();
        assert_eq!(
            guarded.check("shell", "git push origin main"),
            CheckResult::Denied("Blocked by deny rule: shell = \"git push*\"".to_string())
        );
    }

    #[test]
    fn lexical_path_deny_precheck_needs_no_target_metadata_and_changes_no_state() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [("secrets/**".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .unwrap();
        let missing = workspace.join("secrets/does-not-exist");

        assert!(checker.path_is_denied_lexically("read", &missing.to_string_lossy()));
        assert_eq!(
            checker
                .check_bound_path("read", &missing.to_string_lossy())
                .rule_denied(),
            CheckResult::Denied("Blocked by deny rule".to_string())
        );
    }

    #[test]
    fn js_file_tools_inherit_path_rules_and_component_containment() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("safe");
        let sibling = temp.path().join("safe-a");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Simple(Action::Allow)),
            write: Some(ToolPerm::Simple(Action::Deny)),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission test configuration");

        assert_eq!(
            checker.check_path(
                "js/read_file",
                &workspace.join("inside.txt").to_string_lossy()
            ),
            CheckResult::Allowed
        );
        assert_eq!(
            checker
                .check_path(
                    "js/write_file",
                    &workspace.join("inside.txt").to_string_lossy()
                )
                .rule_denied(),
            CheckResult::Denied("Blocked by deny rule".to_string())
        );

        let mut default_checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission test configuration");
        assert!(
            default_checker.is_external_path(&sibling.join("outside.txt").to_string_lossy()),
            "sibling-prefix path must remain outside the workspace"
        );
    }

    #[test]
    fn single_star_fetch_deny_matches_urls_with_path_separators() {
        let identity = "https://example.com/path destinations=[93.184.216.34:443]";
        for pattern in ["*", "https://example.com/*"] {
            let deny_entries = Some([("fetch".to_owned(), vec![pattern.to_owned()])].into());
            let configs = PermissionConfigs::from(PermissionConfig {
                deny_entries,
                ..PermissionConfig::default()
            });
            let mut checker =
                PermissionChecker::new(&configs, SecurityMode::Yolo, None, None).unwrap();
            assert!(
                matches!(checker.check("js/fetch", identity), CheckResult::Denied(_)),
                "deny `fetch:{pattern}` must deny {identity}"
            );
        }
        assert_eq!(fetch_deny_glob("a*b***c?"), "a**b**c?");
    }

    // mini-agent-y45pa: web_fetch identities are URL-shaped too.
    #[test]
    fn single_star_web_fetch_deny_matches_deeper_urls() {
        let identity = "https://evil.example/a/b destinations=[93.184.216.34:443]";
        for pattern in ["https://evil.example/*", "*evil.example*", "*"] {
            for tool in ["web_fetch", "web_search"] {
                let deny_entries = Some([(tool.to_owned(), vec![pattern.to_owned()])].into());
                let configs = PermissionConfigs::from(PermissionConfig {
                    deny_entries,
                    ..PermissionConfig::default()
                });
                let mut checker =
                    PermissionChecker::new(&configs, SecurityMode::Yolo, None, None).unwrap();
                assert!(
                    matches!(checker.check(tool, identity), CheckResult::Denied(_)),
                    "deny `{tool}:{pattern}` must deny {identity}"
                );
            }
        }
        // Granular config form (compile_config) widens identically.
        let configs = PermissionConfigs::from(PermissionConfig {
            web_fetch: Some(ToolPerm::Granular(
                [("https://evil.example/*".to_owned(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        });
        let mut checker = PermissionChecker::new(&configs, SecurityMode::Yolo, None, None).unwrap();
        assert!(matches!(
            checker.check("web_fetch", identity),
            CheckResult::Denied(_)
        ));
    }

    // mini-agent-9tnk6: a deny/ask on one file-modifying key covers its siblings.
    #[test]
    fn write_family_deny_and_ask_cover_edit_and_notebook_edit() {
        let root = crate::tests::OwnedTestDirectory::new("9tnk6-family");
        let env_file = root.path().canonicalize().unwrap().join("prod.env");
        std::fs::write(&env_file, "x").unwrap();
        let target = env_file.to_string_lossy().to_string();
        for denied in ["write", "edit", "notebook_edit"] {
            let deny_entries = Some([(denied.to_owned(), vec!["**/*.env".to_owned()])].into());
            let configs = PermissionConfigs::from(PermissionConfig {
                deny_entries,
                ..PermissionConfig::default()
            });
            let mut checker = PermissionChecker::new(
                &configs,
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap();
            for tool in ["write", "edit", "notebook_edit"] {
                assert!(
                    matches!(checker.check_path(tool, &target), CheckResult::Denied(_)),
                    "deny `{denied}` must deny {tool}"
                );
            }
        }
        let ask_entries = Some([("write".to_owned(), vec!["**/*.env".to_owned()])].into());
        let configs = PermissionConfigs::from(PermissionConfig {
            ask_entries,
            default: Some(Action::Allow),
            ..PermissionConfig::default()
        });
        let mut checker = PermissionChecker::new(
            &configs,
            SecurityMode::Standard,
            Some(root.path().to_path_buf()),
            None,
        )
        .unwrap();
        assert_eq!(checker.check_path("edit", &target), CheckResult::Ask);
    }

    // mini-agent-6syvp: a configured bash rule replaces only the convenience
    // allows; the built-in destructive denies stay (documented in CONFIG.md).
    #[test]
    fn configured_bash_rule_keeps_builtin_destructive_denies() {
        let configs = PermissionConfigs::from(PermissionConfig {
            allow_entries: Some([("bash".to_owned(), vec!["cargo test".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut checker =
            PermissionChecker::new(&configs, SecurityMode::Standard, None, None).unwrap();
        assert!(matches!(
            checker.check("shell", "dd if=/dev/zero of=/dev/disk2"),
            CheckResult::Denied(_)
        ));
        assert!(matches!(
            checker.check("shell", "rm -rf /tmp/x/*"),
            CheckResult::Denied(_)
        ));
    }

    // mini-agent-nvnkx.65: only catastrophic wildcard rm and device-writing dd
    // are hard denies; other wildcard rm and dd ask in every mode.
    #[test]
    fn wildcard_rm_and_dd_deny_only_catastrophic_forms() {
        for mode in [SecurityMode::Standard, SecurityMode::Yolo] {
            let mut checker =
                PermissionChecker::new(&PermissionConfigs::default(), mode, None, None).unwrap();
            for script in [
                "rm -rf /*",
                "rm -fr ~/*",
                "rm -rf $HOME/*",
                "sudo rm -rf /*",
                "dd of=/dev/disk2",
                "dd if=/dev/zero of=/dev/disk2",
            ] {
                assert!(
                    matches!(checker.check("bash", script), CheckResult::Denied(_)),
                    "{mode:?} {script}"
                );
            }
            for script in [
                "rm *.tmp",
                "rm -r build/*",
                "rm -f target/*.d",
                "dd if=a of=b",
            ] {
                assert_eq!(
                    checker.check("bash", script),
                    CheckResult::Ask,
                    "{mode:?} {script}"
                );
            }
            for script in [
                "rm out.log && ls *.md",
                "rm a.txt\nfind . -name '*.rs'",
                "grep -r 'rm *' .",
                "echo \"rm x*\"",
            ] {
                assert!(
                    !matches!(checker.check("bash", script), CheckResult::Denied(_)),
                    "{mode:?} {script}"
                );
            }
        }
    }

    // mini-agent-st28w: edit/notebook_edit rules also govern js/write_file.
    #[test]
    fn write_family_deny_and_ask_cover_js_write_file() {
        let root = crate::tests::OwnedTestDirectory::new("st28w-js-write");
        let env_file = root.path().canonicalize().unwrap().join("prod.env");
        std::fs::write(&env_file, "x").unwrap();
        let target = env_file.to_string_lossy().to_string();
        for key in ["write", "edit", "notebook_edit"] {
            let configs = PermissionConfigs::from(PermissionConfig {
                deny_entries: Some([(key.to_owned(), vec!["**/*.env".to_owned()])].into()),
                ..PermissionConfig::default()
            });
            let mut checker = PermissionChecker::new(
                &configs,
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap();
            assert!(
                matches!(
                    checker.check_path("js/write_file", &target),
                    CheckResult::Denied(_)
                ),
                "deny `{key}` must deny js/write_file"
            );
            let configs = PermissionConfigs::from(PermissionConfig {
                ask_entries: Some([(key.to_owned(), vec!["**/*.env".to_owned()])].into()),
                default: Some(Action::Allow),
                ..PermissionConfig::default()
            });
            let mut checker = PermissionChecker::new(
                &configs,
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap();
            assert_eq!(
                checker.check_path("js/write_file", &target),
                CheckResult::Ask,
                "ask `{key}` must ask for js/write_file"
            );
        }
    }

    #[test]
    fn js_fetch_permissions_fail_closed_by_mode_and_honor_explicit_rules() {
        let new_checker = |mode, config| {
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                mode,
                None,
                Some(vec![
                    "standard".to_string(),
                    "restrictive".to_string(),
                    "readonly".to_string(),
                    "planwrite".to_string(),
                    "guarded".to_string(),
                    "yolo".to_string(),
                ]),
            )
            .expect("valid permission test configuration")
        };
        for mode in [
            SecurityMode::Standard,
            SecurityMode::Restrictive,
            SecurityMode::Guarded,
        ] {
            assert_eq!(
                new_checker(mode, PermissionConfig::default()).check(
                    "js/fetch",
                    "https://example.com/ destinations=[93.184.216.34:443]"
                ),
                CheckResult::Ask
            );
        }
        for mode in [SecurityMode::ReadOnly, SecurityMode::PlanWrite] {
            assert!(matches!(
                new_checker(mode, PermissionConfig::default()).check(
                    "js/fetch",
                    "https://example.com/ destinations=[93.184.216.34:443]"
                ),
                CheckResult::Denied(_)
            ));
        }
        assert_eq!(
            new_checker(SecurityMode::Yolo, PermissionConfig::default()).check(
                "js/fetch",
                "https://example.com/ destinations=[93.184.216.34:443]"
            ),
            CheckResult::Allowed
        );

        let allow = PermissionConfig {
            js_fetch: Some(ToolPerm::Simple(Action::Allow)),
            ..PermissionConfig::default()
        };
        assert_eq!(
            new_checker(SecurityMode::Standard, allow).check(
                "js/fetch",
                "https://example.com/ destinations=[93.184.216.34:443]"
            ),
            CheckResult::Allowed
        );
        let deny = PermissionConfig {
            js_fetch: Some(ToolPerm::Simple(Action::Deny)),
            ..PermissionConfig::default()
        };
        assert!(matches!(
            new_checker(SecurityMode::Yolo, deny).check(
                "js/fetch",
                "https://example.com/ destinations=[93.184.216.34:443]"
            ),
            CheckResult::Denied(_)
        ));
    }

    #[test]
    fn global_memory_mutations_are_not_implicitly_allowed_in_standard_mode() {
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            None,
            Some(vec!["standard".to_string()]),
        )
        .unwrap();
        assert_eq!(checker.check("memory_write", "long_term"), CheckResult::Ask);
        assert_eq!(checker.check("memory_edit", "long_term"), CheckResult::Ask);
    }

    #[test]
    fn cwd_cache_invalidates_on_rebind_working_dir() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace_a = temp.path().join("workspace_a");
        let workspace_b = temp.path().join("workspace_b");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace_a).unwrap();
        std::fs::create_dir_all(&workspace_b).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace_a.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission fixture");

        let external_path = external.join("file.txt").to_string_lossy().to_string();

        assert!(
            checker.is_external_path(&external_path),
            "path outside workspace_a should be external"
        );

        checker.rebind_working_dir(&external).unwrap();

        assert!(
            !checker.is_external_path("file.txt"),
            "same file is now internal after rebind to external directory"
        );

        checker.rebind_working_dir(&workspace_b).unwrap();

        let external_from_b = external.join("file.txt").to_string_lossy().to_string();
        assert!(
            checker.is_external_path(&external_from_b),
            "path is external again after rebind to workspace_b"
        );
    }

    #[test]
    fn is_external_path_cache_produces_same_answer_as_live_resolution() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission fixture");

        let test_paths = [
            workspace.join("inside.txt").to_string_lossy().to_string(),
            external.join("outside.txt").to_string_lossy().to_string(),
            workspace
                .join("nonexistent/file.txt")
                .to_string_lossy()
                .to_string(),
            "relative_inside.txt".to_string(),
        ];

        let cached_results: Vec<bool> = test_paths
            .iter()
            .map(|p| checker.is_external_path(p))
            .collect();

        checker.cached_resolved_cwd = None;

        let live_results: Vec<bool> = test_paths
            .iter()
            .map(|p| checker.is_external_path(p))
            .collect();

        assert_eq!(
            cached_results, live_results,
            "cache must produce identical results to live resolution"
        );
    }

    #[test]
    fn session_allowlist_entries_match_before_and_after_optimization() {
        let temp = TempDir::new_canonical("permission-checker");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission fixture");

        let entries = vec![
            ("read".to_string(), "src/**".to_string()),
            ("write".to_string(), "docs/**".to_string()),
            ("read".to_string(), "README.md".to_string()),
        ];

        checker.load_session_allowlist(&entries);

        assert!(
            checker.session_allowlist.len() >= 3,
            "at least all input entries should be in allowlist"
        );

        let read_entries: Vec<_> = checker
            .session_allowlist
            .iter()
            .filter(|(t, _)| t == "read")
            .collect();

        assert!(
            read_entries.len() >= 2,
            "should have at least 2 read entries (src/** and README.md)"
        );

        assert!(
            read_entries.iter().any(|(_, p)| p.matches("README.md")
                || p.matches(&workspace.join("README.md").to_string_lossy())),
            "README.md entry should match against both relative and absolute paths"
        );

        let write_entries: Vec<_> = checker
            .session_allowlist
            .iter()
            .filter(|(t, _)| t == "write")
            .collect();

        assert!(
            !write_entries.is_empty(),
            "should have write entry for docs/**"
        );
    }
}

#[cfg(test)]
mod folder_grant_tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        workspace: PathBuf,
        config: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("zs_folder_grant_{}", uuid::Uuid::new_v4()));
            let workspace = root.join("workspace");
            let config = root.join("config");
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("config.toml"), "model = \"x\"\n").unwrap();
            Self {
                root,
                workspace,
                config,
            }
        }

        fn checker_with(&self, config: PermissionConfig) -> PermissionChecker {
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(self.workspace.clone()),
                None,
            )
            .expect("valid folder-grant fixture")
        }

        fn checker(&self) -> PermissionChecker {
            self.checker_with(PermissionConfig::default())
        }

        fn file(&self) -> String {
            self.config
                .join("config.toml")
                .to_string_lossy()
                .into_owned()
        }

        fn dir(&self) -> String {
            self.config.to_string_lossy().into_owned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn external_config_reads_and_edits_ask_before_any_grant() {
        let fx = Fixture::new();
        let mut checker = fx.checker();
        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Ask);
        assert_eq!(checker.check_path("edit", &fx.file()), CheckResult::Ask);
    }

    #[test]
    fn one_folder_grant_covers_read_edit_and_list_dir_but_not_write() {
        let fx = Fixture::new();
        let mut checker = fx.checker();
        let scope = checker.folder_grant_scope("read", &fx.file()).unwrap();
        assert_eq!(scope, fx.config);

        let entries = checker.add_session_folder_grant(&scope, &FOLDER_GRANT_TOOLS);

        assert_eq!(entries.len(), FOLDER_GRANT_TOOLS.len() * 2);
        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Allowed);
        assert_eq!(checker.check_path("edit", &fx.file()), CheckResult::Allowed);
        assert_eq!(
            checker.check_path("list_dir", &fx.dir()),
            CheckResult::Allowed
        );
        let new_file = fx.config.join("new.toml").to_string_lossy().into_owned();
        assert_eq!(checker.check_path("write", &new_file), CheckResult::Ask);
        // A sibling of the granted folder is not covered.
        let sibling = fx
            .root
            .join("config-other/x.toml")
            .to_string_lossy()
            .into_owned();
        assert_eq!(checker.check_path("read", &sibling), CheckResult::Ask);
    }

    #[test]
    fn persisted_folder_grant_entries_restore_the_same_scope() {
        let fx = Fixture::new();
        let mut first = fx.checker();
        let entries = first.add_session_folder_grant(&fx.config, &FOLDER_GRANT_TOOLS);

        let mut restored = fx.checker();
        restored.load_session_allowlist(&entries);

        assert_eq!(
            restored.check_path("edit", &fx.file()),
            CheckResult::Allowed
        );
    }

    #[test]
    fn folder_grant_never_overrides_a_deny_rule() {
        let fx = Fixture::new();
        let config = PermissionConfig {
            edit: Some(ToolPerm::Granular(HashMap::from([(
                format!("{}/**", fx.dir()),
                Action::Deny,
            )]))),
            ..PermissionConfig::default()
        };
        let mut checker = fx.checker_with(config);
        checker.add_session_folder_grant(&fx.config, &FOLDER_GRANT_TOOLS);

        assert!(matches!(
            checker.check_path("edit", &fx.file()),
            CheckResult::Denied(_)
        ));
        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Allowed);
    }

    #[test]
    fn folder_grant_scope_uses_the_directory_for_list_dir_and_skips_other_tools() {
        let fx = Fixture::new();
        let checker = fx.checker();
        assert_eq!(
            checker.folder_grant_scope("list_dir", &fx.dir()),
            Some(fx.config.clone())
        );
        assert_eq!(
            checker.folder_grant_scope("edit", &fx.file()),
            Some(fx.config.clone())
        );
        assert_eq!(checker.folder_grant_scope("write", &fx.file()), None);
        assert_eq!(checker.folder_grant_scope("shell", "ls"), None);
    }

    fn offer(fx: &Fixture) -> PromptGrantOffer {
        PromptGrantOffer {
            prompt: "autoconfig".into(),
            dir: fx.config.clone(),
            tools: vec!["read", "edit"],
        }
    }

    #[test]
    fn an_armed_prompt_grant_grants_nothing_until_accepted() {
        let fx = Fixture::new();
        let mut checker = fx.checker();
        checker.set_prompt_grant_offer(Some(offer(&fx)));

        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Ask);
        assert_eq!(
            checker.prompt_grant_offer_for("read", &fx.file()),
            Some(offer(&fx))
        );
        // Outside the scope or for another tool, there is no offer.
        assert_eq!(checker.prompt_grant_offer_for("list_dir", &fx.dir()), None);
        let outside = fx.workspace.join("a.txt").to_string_lossy().into_owned();
        assert_eq!(checker.prompt_grant_offer_for("read", &outside), None);

        let entries = checker.accept_prompt_grant();
        assert_eq!(entries.len(), 4);
        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Allowed);
        assert_eq!(checker.check_path("edit", &fx.file()), CheckResult::Allowed);
        // Accepted once: never offered again.
        assert_eq!(checker.prompt_grant_offer_for("read", &fx.file()), None);
        assert!(checker.accept_prompt_grant().is_empty());
    }

    #[test]
    fn a_declined_or_replaced_prompt_grant_is_not_offered_again() {
        let fx = Fixture::new();
        let mut checker = fx.checker();
        checker.set_prompt_grant_offer(Some(offer(&fx)));
        checker.decline_prompt_grant();
        assert_eq!(checker.prompt_grant_offer_for("read", &fx.file()), None);
        assert_eq!(checker.check_path("read", &fx.file()), CheckResult::Ask);

        checker.set_prompt_grant_offer(Some(offer(&fx)));
        checker.set_prompt_grant_offer(None);
        assert_eq!(checker.prompt_grant_offer_for("read", &fx.file()), None);
    }
}

#[cfg(all(test, feature = "hooks"))]
mod pinned_hook_file_tests {
    use super::*;

    #[test]
    fn file_tools_cannot_modify_content_bound_hook_files_in_any_mode() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_pinned_hook_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(workspace.join("hooks")).unwrap();
        std::fs::write(workspace.join("hooks/guard.sh"), "#!/bin/sh\n").unwrap();
        for mode in [SecurityMode::Standard, SecurityMode::Yolo] {
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::default(),
                mode,
                Some(workspace.clone()),
                None,
            )
            .unwrap();
            checker.set_pinned_hook_files_for_test(vec![PathBuf::from("hooks/guard.sh")]);
            for (tool, path) in [
                ("write", "hooks/guard.sh"),
                ("edit", "./hooks/guard.sh"),
                ("edit", "HOOKS/Guard.sh"),
                ("js/write_file", "hooks/guard.sh"),
            ] {
                assert!(
                    matches!(checker.check_path(tool, path), CheckResult::Denied(_)),
                    "{mode:?} {tool} {path}"
                );
            }
            let absolute = workspace.join("hooks/guard.sh");
            assert!(matches!(
                checker.check_path("edit", &absolute.to_string_lossy()),
                CheckResult::Denied(_)
            ));
            assert!(matches!(
                checker.check_bound_path("write", &absolute.to_string_lossy()),
                CheckResult::Denied(_)
            ));
            assert_eq!(
                checker.check_path("read", "hooks/guard.sh"),
                CheckResult::Allowed
            );
            assert_eq!(
                checker.check_path("edit", "hooks/other.sh"),
                CheckResult::Allowed
            );
        }
        let _ = std::fs::remove_dir_all(workspace);
    }
}

#[cfg(all(test, unix))]
mod external_directory_precedence_tests {
    use super::*;

    fn checker(workspace: &Path, rules: &[(String, Action)]) -> PermissionChecker {
        let config = PermissionConfig {
            external_directory: Some(rules.iter().cloned().collect()),
            ..PermissionConfig::default()
        };
        PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.to_path_buf()),
            None,
        )
        .unwrap()
    }

    #[test]
    fn external_directory_rules_resolve_independently_of_map_order() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_ext_precedence_{}", uuid::Uuid::new_v4()));
        let workspace = base.join("workspace");
        let home = base.join("home");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("tmp")).unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "key").unwrap();
        std::fs::write(home.join("tmp/scratch"), "x").unwrap();
        std::fs::write(home.join("notes"), "x").unwrap();
        let home_text = home.to_string_lossy();

        // Each constructed HashMap gets a fresh random hasher seed, so many
        // constructions cover both iteration orders.
        for _ in 0..64 {
            let mut deny_nested = checker(
                &workspace,
                &[
                    (format!("{home_text}/**"), Action::Allow),
                    (format!("{home_text}/.ssh/**"), Action::Deny),
                ],
            );
            assert!(matches!(
                deny_nested.check_path("read", &home.join(".ssh/id_ed25519").to_string_lossy()),
                CheckResult::Denied(_)
            ));
            assert_eq!(
                deny_nested.check_path("read", &home.join("notes").to_string_lossy()),
                CheckResult::Allowed
            );

            let mut specific_allow = checker(
                &workspace,
                &[
                    (format!("{home_text}/tmp/**"), Action::Allow),
                    ("/**".to_string(), Action::Ask),
                ],
            );
            assert_eq!(
                specific_allow.check_path("read", &home.join("tmp/scratch").to_string_lossy()),
                CheckResult::Allowed
            );
            assert_eq!(
                specific_allow.check_path("read", &home.join("notes").to_string_lossy()),
                CheckResult::Ask
            );
        }
        let _ = std::fs::remove_dir_all(base);
    }

    /// `"*": ask` is the default for unmatched tools; it must not override an
    /// `external_directory` allow for external reads, while an external
    /// modification still gets no more than the same workspace call
    /// (mini-agent-7jg6d).
    #[test]
    fn star_default_does_not_override_external_directory_allow_for_reads() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_ext_star_{}", uuid::Uuid::new_v4()));
        let workspace = base.join("workspace");
        let shared = base.join("shared");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("notes.md"), "x").unwrap();
        let external_file = shared.join("notes.md").to_string_lossy().into_owned();
        let other_file = base.join("other.md").to_string_lossy().into_owned();
        let build = |default: Action| {
            let config = PermissionConfig {
                default: Some(default),
                external_directory: Some(
                    [(format!("{}/**", shared.to_string_lossy()), Action::Allow)].into(),
                ),
                ..PermissionConfig::default()
            };
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace.clone()),
                None,
            )
            .unwrap()
        };

        let mut ask = build(Action::Ask);
        for tool in ["read", "grep", "list_dir"] {
            assert_eq!(
                ask.check_path(tool, &external_file),
                CheckResult::Allowed,
                "{tool}"
            );
        }
        // Unmatched external locations still ask, and external modifications
        // follow the `"*": ask` default just like workspace modifications.
        assert_eq!(ask.check_path("read", &other_file), CheckResult::Ask);
        assert_eq!(ask.check_path("write", &external_file), CheckResult::Ask);
        assert_eq!(ask.check_path("edit", "inside.rs"), CheckResult::Ask);

        let mut allow = build(Action::Allow);
        assert_eq!(
            allow.check_path("write", &external_file),
            CheckResult::Allowed
        );
        assert_eq!(allow.check_path("write", &other_file), CheckResult::Ask);

        let mut deny = build(Action::Deny);
        assert!(matches!(
            deny.check_path("write", &external_file),
            CheckResult::Denied(_)
        ));
        assert!(matches!(
            deny.check_path("read", &other_file),
            CheckResult::Denied(_)
        ));
        let _ = std::fs::remove_dir_all(base);
    }
}

#[cfg(all(test, unix))]
mod external_tool_allow_tests {
    use super::*;

    fn checker(
        workspace: &Path,
        config: PermissionConfig,
        mode: SecurityMode,
    ) -> PermissionChecker {
        PermissionChecker::new(
            &PermissionConfigs::from(config),
            mode,
            Some(workspace.to_path_buf()),
            None,
        )
        .unwrap()
    }

    #[test]
    fn relative_tool_allows_do_not_grant_external_paths() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_ext_tool_allow_{}", uuid::Uuid::new_v4()));
        let workspace = base.join("workspace");
        let other_repo = base.join("other-repo");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&other_repo).unwrap();
        let external_rs = other_repo.join("build.rs").to_string_lossy().into_owned();
        let write_rs_allow = || PermissionConfig {
            write: Some(ToolPerm::Granular(
                [
                    ("**/*.rs".to_string(), Action::Allow),
                    ("**".to_string(), Action::Ask),
                ]
                .into(),
            )),
            external_directory: Some([("/**".to_string(), Action::Ask)].into()),
            ..PermissionConfig::default()
        };

        // The documented CONFIG.md example.
        for mode in [
            SecurityMode::Standard,
            SecurityMode::Guarded,
            SecurityMode::Restrictive,
        ] {
            let mut documented = checker(&workspace, write_rs_allow(), mode);
            assert_eq!(
                documented.check_path("write", &external_rs),
                CheckResult::Ask,
                "{mode:?}"
            );
            if mode != SecurityMode::Restrictive {
                assert_eq!(
                    documented.check_path("write", "src/main.rs"),
                    CheckResult::Allowed,
                    "{mode:?}"
                );
            }
        }

        let mut read_all = checker(
            &workspace,
            PermissionConfig {
                read: Some(ToolPerm::Simple(Action::Allow)),
                ..PermissionConfig::default()
            },
            SecurityMode::Standard,
        );
        assert_eq!(read_all.check_path("read", &external_rs), CheckResult::Ask);

        let mut anchored = checker(
            &workspace,
            PermissionConfig {
                write: Some(ToolPerm::Granular(
                    [(
                        format!("{}/**", other_repo.to_string_lossy()),
                        Action::Allow,
                    )]
                    .into(),
                )),
                ..PermissionConfig::default()
            },
            SecurityMode::Standard,
        );
        assert_eq!(
            anchored.check_path("write", &external_rs),
            CheckResult::Allowed
        );

        let mut external_allowed = checker(
            &workspace,
            PermissionConfig {
                external_directory: Some(
                    [(
                        format!("{}/**", other_repo.to_string_lossy()),
                        Action::Allow,
                    )]
                    .into(),
                ),
                ..write_rs_allow()
            },
            SecurityMode::Standard,
        );
        assert_eq!(
            external_allowed.check_path("write", &external_rs),
            CheckResult::Allowed
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn only_absolute_patterns_are_anchored() {
        use crate::permission::pattern::Pattern;
        assert!(Pattern::new_path("/opt/**").is_absolute_anchored());
        assert!(Pattern::new_path("~/src/**").is_absolute_anchored());
        assert!(!Pattern::new_path("**/*.rs").is_absolute_anchored());
        assert!(!Pattern::new_path("src/**").is_absolute_anchored());
        assert!(!Pattern::new("**").is_absolute_anchored());
        assert!(Pattern::new_regex("^/opt/").unwrap().is_absolute_anchored());
        assert!(!Pattern::new_regex(r"^\d").unwrap().is_absolute_anchored());
        assert!(
            !Pattern::new_regex(r".*\.rs$")
                .unwrap()
                .is_absolute_anchored()
        );
    }
}

#[cfg(test)]
mod standard_default_tests {
    use super::*;

    #[test]
    fn configured_default_governs_unmatched_workspace_modifications_in_standard() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_standard_default_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let checker_with = |default: Option<Action>| {
            PermissionChecker::new(
                &PermissionConfigs::from(PermissionConfig {
                    default,
                    ..PermissionConfig::default()
                }),
                SecurityMode::Standard,
                Some(workspace.clone()),
                None,
            )
            .unwrap()
        };

        let mut ask = checker_with(Some(Action::Ask));
        for tool in ["write", "edit", "js/write_file"] {
            assert_eq!(
                ask.check_path(tool, "src/lib.rs"),
                CheckResult::Ask,
                "{tool}"
            );
        }
        for tool in ["read", "grep", "find_files", "list_dir"] {
            assert_eq!(
                ask.check_path(tool, "src/lib.rs"),
                CheckResult::Allowed,
                "{tool}"
            );
        }
        let mut deny = checker_with(Some(Action::Deny));
        assert!(matches!(
            deny.check_path("edit", "src/lib.rs"),
            CheckResult::Denied(_)
        ));

        let mut unconfigured = checker_with(None);
        for tool in ["write", "edit", "read", "grep"] {
            assert_eq!(
                unconfigured.check_path(tool, "src/lib.rs"),
                CheckResult::Allowed,
                "{tool}"
            );
        }
        let _ = std::fs::remove_dir_all(workspace);
    }
}

#[cfg(all(test, any(target_os = "macos", windows)))]
mod case_insensitive_deny_tests {
    use super::*;

    #[test]
    fn relative_deny_rules_cover_case_variants_on_case_insensitive_volumes() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_case_deny_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(workspace.join("secrets")).unwrap();
        std::fs::write(workspace.join(".env"), "TOKEN=x").unwrap();
        std::fs::write(workspace.join("secrets/key"), "k").unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    (".env".to_string(), Action::Deny),
                    ("secrets/**".to_string(), Action::Deny),
                ]
                .into(),
            )),
            ..PermissionConfig::default()
        };
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        for spelling in [".ENV", ".Env", "Secrets/key", "SECRETS/KEY", "secrets/KEY"] {
            assert!(
                matches!(checker.check_path("read", spelling), CheckResult::Denied(_)),
                "check_path {spelling}"
            );
            let bound = workspace.join(spelling);
            assert!(
                matches!(
                    checker.check_bound_path("read", &bound.to_string_lossy()),
                    CheckResult::Denied(_)
                ),
                "check_bound_path {spelling}"
            );
        }
        assert_eq!(
            checker.check_path("read", "README.md"),
            CheckResult::Allowed
        );
        let _ = std::fs::remove_dir_all(workspace);
    }
}

#[cfg(test)]
mod git_execution_metadata_tests {
    use super::*;

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("mini-agent-git-metadata-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn standard_file_tools_ask_before_nested_git_metadata_writes() {
        let workspace = Workspace::new();
        for tool in ["write", "edit", "js/write_file"] {
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::default(),
                SecurityMode::Standard,
                Some(workspace.path().to_path_buf()),
                None,
            )
            .unwrap();
            for path in [
                ".git",
                ".git/config.worktree",
                ".git/commondir",
                ".git/info/attributes",
                ".git/modules/sub/config",
                ".git/worktrees/sub/config.worktree",
                "sub/.git/config",
                "sub/.git/hooks/pre-commit",
                "sub/.git/commondir",
                "sub/.git/objects/../config",
            ] {
                assert_eq!(
                    checker.check_path(tool, path),
                    CheckResult::Ask,
                    "{tool} {path}"
                );
                if !path.contains("..") {
                    assert_eq!(
                        checker
                            .check_bound_path(tool, &workspace.path().join(path).to_string_lossy()),
                        CheckResult::Ask,
                        "bound {tool} {path}"
                    );
                }
            }
            for path in [
                "src/lib.rs",
                ".git/index",
                ".git/objects/object",
                ".git/refs/heads/main",
            ] {
                assert_eq!(
                    checker.check_path(tool, path),
                    CheckResult::Allowed,
                    "{tool} {path}"
                );
            }
        }
    }

    #[test]
    fn configured_git_metadata_permission_rules_keep_their_authority() {
        let workspace = Workspace::new();
        for action in [Action::Allow, Action::Deny, Action::Ask] {
            let config = PermissionConfigs::from(crate::permission::PermissionConfig {
                write: Some(crate::permission::ToolPerm::Simple(action)),
                edit: Some(crate::permission::ToolPerm::Simple(action)),
                ..Default::default()
            });
            let mut checker = PermissionChecker::new(
                &config,
                SecurityMode::Standard,
                Some(workspace.path().to_path_buf()),
                None,
            )
            .unwrap();
            for tool in ["write", "edit", "js/write_file"] {
                let decision = checker.check_path(tool, "sub/.git/config.worktree");
                match action {
                    Action::Allow => assert_eq!(decision, CheckResult::Allowed),
                    Action::Ask => assert_eq!(decision, CheckResult::Ask),
                    Action::Deny => assert!(matches!(decision, CheckResult::Denied(_))),
                }
            }
        }
        let mut yolo = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Yolo,
            Some(workspace.path().to_path_buf()),
            None,
        )
        .unwrap();
        assert_eq!(
            yolo.check_path("write", "sub/.git/config"),
            CheckResult::Allowed
        );
    }

    #[test]
    fn matches_config_and_hooks_in_any_spelling() {
        for relative in [
            ".git/config",
            ".git/hooks",
            ".git/hooks/post-checkout",
            "./.git//hooks/nested/x",
            ".GIT/Hooks/pre-commit",
            ".git\\config",
            ".git",
            ".git/config.worktree",
            ".git/commondir",
            ".git/info/attributes",
            ".git/info/exclude",
            ".git/modules/sub/config",
            ".git/worktrees/sub/commondir",
            "sub/.git/config",
            "sub/.git/hooks/pre-commit",
            "nested\\.GIT\\CONFIG.WORKTREE",
        ] {
            assert!(is_git_execution_metadata(relative), "{relative}");
        }
        for relative in [
            ".git/config.lock",
            ".git/configx",
            ".git/index",
            ".git/objects/object",
            ".git/refs/heads/main",
            "sub/.git/index",
            "hooks/x",
            "config",
        ] {
            assert!(!is_git_execution_metadata(relative), "{relative}");
        }
    }
}

#[cfg(test)]
mod exact_session_key_tests {
    use super::*;

    #[test]
    fn allow_always_on_non_path_tools_grants_only_the_exact_key() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_exact_session_key_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Guarded,
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        checker.add_session_allowlist("git/commit".into(), "fix *");
        checker.add_session_allowlist("js/fetch".into(), "https://example.com/?q=*");
        checker
            .load_session_allowlist(&[("mcp_tool".to_string(), "mcp_tool:server:*".to_string())]);

        assert_eq!(checker.check("git/commit", "fix *"), CheckResult::Allowed);
        assert_eq!(
            checker.check("git/commit", "fix everything"),
            CheckResult::Ask
        );
        assert_eq!(
            checker.check("js/fetch", "https://example.com/?q=*"),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check("js/fetch", "https://example.com/?q=1&exfil=secret"),
            CheckResult::Ask
        );
        assert_eq!(
            checker.check("mcp_tool", "mcp_tool:server:delete_all"),
            CheckResult::Ask
        );
        let _ = std::fs::remove_dir_all(workspace);
    }
}

#[cfg(test)]
mod yolo_destructive_tests {
    use super::*;

    fn yolo(bash: Option<ToolPerm>) -> PermissionChecker {
        let workspace = std::env::temp_dir().canonicalize().unwrap();
        PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig {
                bash,
                ..PermissionConfig::default()
            }),
            SecurityMode::Yolo,
            Some(workspace),
            None,
        )
        .unwrap()
    }

    #[test]
    fn yolo_asks_before_destructive_shell_commands_even_with_custom_bash_rules() {
        let custom = ToolPerm::Granular([("cargo test".to_string(), Action::Allow)].into());
        for bash in [None, Some(custom)] {
            let mut checker = yolo(bash);
            for script in [
                "rm -rf ~",
                "rm -fr build",
                "rm --recursive --force /",
                "sudo rm -r /var/lib/data",
                "cd /tmp && rm -rf *",
                "echo hi; dd if=/dev/zero of=/dev/disk2",
                "mkfs.ext4 /dev/sdb1",
                "git push --force origin main",
                "git reset --hard HEAD~3",
                "git clean -fdx",
                "find . -name '*.o' -delete",
                "chmod -R 777 /",
            ] {
                assert_eq!(checker.check("bash", script), CheckResult::Ask, "{script}");
            }
            for script in [
                "ls -la",
                "rm notes.txt",
                "cargo test",
                "git push origin main",
                "grep -rf x .",
            ] {
                assert_eq!(
                    checker.check("bash", script),
                    CheckResult::Allowed,
                    "{script}"
                );
            }
        }
    }

    #[test]
    fn a_configured_rule_still_decides_destructive_scripts_in_yolo() {
        let mut checker = yolo(Some(ToolPerm::Granular(
            [("rm -rf target".to_string(), Action::Allow)].into(),
        )));
        assert_eq!(checker.check("bash", "rm -rf target"), CheckResult::Allowed);
        assert_eq!(checker.check("bash", "rm -rf src"), CheckResult::Ask);
    }
}

#[cfg(test)]
mod path_deny_probe_tests {
    use super::*;

    fn checker(workspace: &Path, config: PermissionConfig) -> PermissionChecker {
        PermissionChecker::new(
            &PermissionConfigs::from(config),
            SecurityMode::Standard,
            Some(workspace.to_path_buf()),
            None,
        )
        .unwrap()
    }

    #[test]
    fn is_path_denied_evaluates_only_deny_rules_for_the_walker_and_read() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_path_deny_probe_{}", uuid::Uuid::new_v4()));
        let workspace = base.join("workspace");
        let external = base.join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("secrets/**".to_string(), Action::Deny),
                    ("notes/**".to_string(), Action::Ask),
                ]
                .into(),
            )),
            grep: Some(ToolPerm::Granular(
                [("vendor".to_string(), Action::Deny)].into(),
            )),
            edit: Some(ToolPerm::Granular(
                [("src/**".to_string(), Action::Deny)].into(),
            )),
            external_directory: Some(
                [(format!("{}/private/**", external.display()), Action::Deny)].into(),
            ),
            ..PermissionConfig::default()
        };
        let mut checker = checker(&workspace, config);
        let absolute = |relative: &str| workspace.join(relative).to_string_lossy().into_owned();

        for tool in ["read", "grep", "find_files", "list_dir"] {
            assert!(checker.is_path_denied(tool, "secrets/key"), "{tool}");
            assert!(
                checker.is_path_denied(tool, &absolute("secrets/key")),
                "{tool}"
            );
            // Ask and unmatched paths are not denials; the probe never asks.
            assert!(!checker.is_path_denied(tool, "notes/todo"), "{tool}");
            assert!(!checker.is_path_denied(tool, "README.md"), "{tool}");
            // Another tool's deny rules do not apply.
            assert!(!checker.is_path_denied(tool, "src/main.rs"), "{tool}");
            // External-directory denies cover paths outside the workspace.
            let private = external.join("private/key").to_string_lossy().into_owned();
            assert!(checker.is_path_denied(tool, &private), "{tool}");
            let public = external.join("public/key").to_string_lossy().into_owned();
            assert!(!checker.is_path_denied(tool, &public), "{tool}");
        }
        // Tool-specific deny rules apply to that tool only.
        assert!(checker.is_path_denied("grep", "vendor"));
        assert!(checker.is_path_denied("grep", &absolute("vendor")));
        assert!(!checker.is_path_denied("find_files", "vendor"));
        assert!(!checker.is_path_denied("read", "vendor"));
        // `read` aliases share its deny rules.
        assert!(checker.is_path_denied("js/read_file", "secrets/key"));

        // The probe feeds no doom-loop tracking: repeated probes of the same
        // path leave the next real check unaffected.
        for _ in 0..10 {
            assert!(!checker.is_path_denied("read", "README.md"));
        }
        assert_eq!(
            checker.check_path("read", "README.md"),
            CheckResult::Allowed
        );
        let _ = std::fs::remove_dir_all(base);
    }

    // mini-agent-c1o7m: the JS discovery effects surface what they walk, so
    // `read` denies hide their entries like they do for the built-in walkers.
    #[test]
    fn is_path_denied_covers_js_discovery_effects() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_js_path_deny_probe_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("config/secrets/**".to_string(), Action::Deny),
                    ("notes/**".to_string(), Action::Ask),
                ]
                .into(),
            )),
            edit: Some(ToolPerm::Granular(
                [("src/**".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let checker = checker(&workspace, config);
        let absolute = workspace
            .join("config/secrets/key")
            .to_string_lossy()
            .into_owned();
        for tool in ["js/list_dir", "js/glob", "js/grep"] {
            assert!(checker.is_path_denied(tool, "config/secrets/key"), "{tool}");
            assert!(checker.is_path_denied(tool, &absolute), "{tool}");
            assert!(!checker.is_path_denied(tool, "notes/todo"), "{tool}");
            assert!(!checker.is_path_denied(tool, "src/main.rs"), "{tool}");
            assert!(!checker.is_path_denied(tool, "config/app.toml"), "{tool}");
        }
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn is_path_denied_folds_case_on_case_insensitive_platforms() {
        let workspace = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zs_path_deny_case_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    (".env".to_string(), Action::Deny),
                    ("secrets/**".to_string(), Action::Deny),
                ]
                .into(),
            )),
            ..PermissionConfig::default()
        };
        let checker = checker(&workspace, config);
        // Spellings whose case differs in a literal part of the rule are denied
        // only where paths fold case (macOS and Windows).
        let folded = cfg!(any(target_os = "macos", windows));
        for spelling in [".ENV", ".Env", "Secrets/key", "SECRETS/KEY"] {
            let absolute = workspace.join(spelling).to_string_lossy().into_owned();
            assert_eq!(
                checker.is_path_denied("grep", spelling),
                folded,
                "relative {spelling}"
            );
            assert_eq!(
                checker.is_path_denied("grep", &absolute),
                folded,
                "absolute {spelling}"
            );
        }
        // A case change inside the `**` wildcard is matched on every platform.
        for spelling in ["secrets/KEY", "secrets/Nested/KEY"] {
            let absolute = workspace.join(spelling).to_string_lossy().into_owned();
            assert!(
                checker.is_path_denied("grep", spelling),
                "relative {spelling}"
            );
            assert!(
                checker.is_path_denied("grep", &absolute),
                "absolute {spelling}"
            );
        }
        assert!(checker.is_path_denied("grep", ".env"));
        assert!(checker.is_path_denied("list_dir", "secrets/key"));
        let _ = std::fs::remove_dir_all(workspace);
    }
}

#[cfg(test)]
mod mutation_preimage_policy_tests {
    use super::*;
    use crate::permission::{PermissionConfig, ToolPerm};

    #[test]
    fn preimage_policy_is_inert_bound_and_deny_first() {
        let root = crate::tests::OwnedTestDirectory::new("preimage-policy");
        let allowed = root
            .path()
            .join("missing.txt")
            .to_string_lossy()
            .into_owned();
        let denied = root
            .path()
            .join("secret.txt")
            .to_string_lossy()
            .into_owned();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig {
                read: Some(ToolPerm::Granular(
                    [
                        (String::from("**"), Action::Allow),
                        (String::from("secret.txt"), Action::Deny),
                    ]
                    .into(),
                )),
                ..Default::default()
            }),
            SecurityMode::Standard,
            Some(root.path().to_path_buf()),
            None,
        )
        .unwrap();
        checker.add_session_allowlist("read".into(), "**");
        checker.last_call = Some(("write".into(), allowed.clone()));
        checker.consecutive_repeat_count = 3;
        #[cfg(feature = "hooks")]
        checker.allow_once_scoped("write".into(), 123);
        assert!(checker.allows_mutation_preimage(&allowed, true));
        assert!(!checker.allows_mutation_preimage(&denied, true));
        assert!(!checker.allows_mutation_preimage("relative.txt", true));
        assert!(
            !checker.allows_mutation_preimage(
                &root
                    .path()
                    .parent()
                    .unwrap()
                    .join("outside.txt")
                    .to_string_lossy(),
                true
            )
        );
        assert_eq!(checker.last_call, Some(("write".into(), allowed)));
        assert_eq!(checker.consecutive_repeat_count, 3);
        #[cfg(feature = "hooks")]
        assert!(checker.hook_decision_is_pending(123));
    }

    #[tokio::test]
    async fn native_edit_preview_keeps_read_prompts_and_repeat_state_inert() {
        use rig::tool::{Tool, ToolCallExtensions};
        for action in [Action::Ask, Action::Deny] {
            let root = crate::tests::OwnedTestDirectory::new("edit-preview-inert");
            let path = root
                .path()
                .join("target.txt")
                .to_string_lossy()
                .into_owned();
            std::fs::write(&path, "PRIVATE_NEIGHBOR\nold\n").unwrap();
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::from(PermissionConfig {
                    default: Some(Action::Allow),
                    read: Some(ToolPerm::Simple(action)),
                    ..Default::default()
                }),
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap();
            checker.last_call = Some(("edit".into(), path.clone()));
            checker.consecutive_repeat_count = 1;
            #[cfg(feature = "hooks")]
            checker.allow_once_scoped("read".into(), 123);
            let checker = std::sync::Arc::new(std::sync::Mutex::new(checker));
            let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(8);
            let tool = crate::agent::tools::EditTool::new(Some(checker.clone()), Some(ask_tx))
                .with_workspace(root.path());
            let result = tool
                .call_structured(
                    crate::agent::tools::EditArgs {
                        path: "target.txt".into(),
                        replace_all: false,
                        fuzzy: false,
                        block: Some("<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE".into()),
                        file_crc: None,
                        edits: None,
                    },
                    &ToolCallExtensions::new(),
                )
                .await
                .unwrap();
            assert!(!result.output.contains("PRIVATE_NEIGHBOR"));
            assert!(
                result
                    .extensions
                    .get::<crate::agent::tools::mutation_diff::MutationDiff>()
                    .is_none()
            );
            assert!(matches!(
                ask_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
            let checker = checker.lock().unwrap();
            assert_eq!(checker.last_call, Some(("edit".into(), path)));
            assert_eq!(
                checker.consecutive_repeat_count, 2,
                "only the real edit invocation advances repeat detection"
            );
            #[cfg(feature = "hooks")]
            assert!(checker.hook_decision_is_pending(123));
        }
    }

    #[test]
    fn external_directory_denial_precedes_broad_read_and_session_grants() {
        let root = crate::tests::OwnedTestDirectory::new("preimage-external-policy");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let external = root
            .path()
            .join("external-missing.txt")
            .to_string_lossy()
            .into_owned();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig {
                read: Some(ToolPerm::Simple(Action::Allow)),
                external_directory: Some(
                    [(format!("{}/**", root.path().display()), Action::Deny)].into(),
                ),
                ..Default::default()
            }),
            SecurityMode::Standard,
            Some(workspace),
            None,
        )
        .unwrap();
        checker.add_session_allowlist("read".into(), "**");
        assert!(!checker.allows_mutation_preimage(&external, false));
        assert!(!checker.allows_mutation_preimage(&external, true));
    }

    #[cfg(feature = "hooks")]
    #[tokio::test]
    async fn current_write_hook_grant_never_authorizes_read_or_gets_consumed_by_preview() {
        let root = crate::tests::OwnedTestDirectory::new("preimage-hook-policy");
        let path = root
            .path()
            .join("missing.txt")
            .to_string_lossy()
            .into_owned();
        for action in [Action::Ask, Action::Deny] {
            let mut checker = PermissionChecker::new(
                &PermissionConfigs::from(PermissionConfig {
                    read: Some(ToolPerm::Simple(action)),
                    ..Default::default()
                }),
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap();
            checker.allow_once_scoped("write".into(), 321);
            scope_hook_permission(321, async {
                assert!(!checker.allows_mutation_preimage(&path, true));
                assert!(checker.hook_decision_is_pending(321));
            })
            .await;
        }
    }
}

#[cfg(test)]
mod workspace_edit_grant_tests {
    use super::*;

    #[test]
    fn workspace_edit_grant_preserves_denies_scope_and_resume_policy() {
        let owned = crate::tests::OwnedTestDirectory::new("workspace-edit-grant");
        let workspace = owned.path().join("workspace");
        let sibling = owned.path().join("workspace-sibling");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&workspace).unwrap();
        let config = PermissionConfigs::from(PermissionConfig {
            edit: Some(ToolPerm::Granular(HashMap::from([(
                "private/**".into(),
                Action::Deny,
            )]))),
            write: Some(ToolPerm::Granular(HashMap::from([(
                "private/**".into(),
                Action::Deny,
            )]))),
            ..Default::default()
        });
        let make = || {
            PermissionChecker::new(
                &config,
                SecurityMode::Restrictive,
                Some(workspace.clone()),
                None,
            )
            .unwrap()
        };
        let mut checker = make();
        let target = binding
            .root()
            .join("src/new.txt")
            .to_string_lossy()
            .into_owned();
        for tool in ["write", "edit"] {
            assert!(checker.can_offer_workspace_edits(tool, &target, &binding));
        }
        for tool in ["read", "shell", "js/write_file", "mcp_tool"] {
            assert!(!checker.can_offer_workspace_edits(tool, &target, &binding));
        }
        assert!(!checker.can_offer_workspace_edits("write", "relative.txt", &binding));
        assert!(!checker.can_offer_workspace_edits("write", r#"{"path":"outside"}"#, &binding));
        let sibling_target = sibling.join("new.txt").to_string_lossy().into_owned();
        assert!(!checker.can_offer_workspace_edits("write", &sibling_target, &binding));
        let entries = checker.add_workspace_edit_grant(&binding).unwrap();
        assert_eq!(entries.len(), 4);
        assert!(
            entries
                .iter()
                .all(|(tool, _)| WORKSPACE_EDIT_GRANT_TOOLS.contains(&tool.as_str()))
        );
        let mut restored = make();
        restored.load_session_allowlist(&entries);
        for policy in [&mut checker, &mut restored] {
            for tool in ["write", "edit"] {
                assert_eq!(policy.check_path(tool, &target), CheckResult::Allowed);
                let denied = binding
                    .root()
                    .join("private/secret.txt")
                    .to_string_lossy()
                    .into_owned();
                assert!(matches!(
                    policy.check_path(tool, &denied),
                    CheckResult::Denied(_)
                ));
                assert_eq!(policy.check_path(tool, &sibling_target), CheckResult::Ask);
            }
            for tool in ["read", "js/write_file"] {
                assert_eq!(policy.check_path(tool, &target), CheckResult::Ask);
            }
            for tool in ["shell", "mcp_tool"] {
                assert_eq!(
                    policy.check(tool, "unique unrelated request"),
                    CheckResult::Ask
                );
            }
            assert_eq!(policy.mode(), SecurityMode::Restrictive);
        }
    }

    #[cfg(unix)]
    #[test]
    fn workspace_edit_offer_rejects_symlink_escape_and_replaced_workspace() {
        let owned = crate::tests::OwnedTestDirectory::new("workspace-edit-grant-binding");
        let workspace = owned.path().join("workspace");
        let outside = owned.path().join("outside");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let binding = crate::paths::WorkspaceBinding::capture(&workspace).unwrap();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Restrictive,
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join("escape")).unwrap();
        let target = workspace
            .join("escape/new.txt")
            .to_string_lossy()
            .into_owned();
        assert!(!checker.can_offer_workspace_edits("write", &target, &binding));
        std::fs::rename(&workspace, owned.path().join("retained")).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        assert!(!checker.can_offer_workspace_edits(
            "write",
            &workspace.join("new.txt").to_string_lossy(),
            &binding
        ));
        assert!(checker.add_workspace_edit_grant(&binding).is_err());
        assert!(checker.session_allowlist.is_empty());
    }

    #[cfg(feature = "hooks")]
    #[test]
    fn workspace_edit_grant_does_not_consume_invocation_tokens_or_bypass_hook_denies() {
        let owned = crate::tests::OwnedTestDirectory::new("workspace-edit-hook-token");
        let binding = crate::paths::WorkspaceBinding::capture(owned.path()).unwrap();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Restrictive,
            Some(owned.path().into()),
            None,
        )
        .unwrap();
        checker.allow_once_scoped("write".into(), 17);
        checker.allow_once_scoped("edit".into(), 18);
        let pinned = binding.root().join("hook.sh");
        std::fs::write(&pinned, "fixture").unwrap();
        checker.set_pinned_hook_files_for_test(vec![PathBuf::from("hook.sh")]);
        assert!(checker.can_offer_workspace_edits(
            "write",
            &binding.root().join("new.txt").to_string_lossy(),
            &binding
        ));
        checker.add_workspace_edit_grant(&binding).unwrap();
        assert!(checker.hook_decision_is_pending(17) && checker.hook_decision_is_pending(18));
        assert!(matches!(
            checker.check_path("write", &pinned.to_string_lossy()),
            CheckResult::Denied(_)
        ));
        assert!(checker.hook_decision_is_pending(17) && checker.hook_decision_is_pending(18));
    }
}

#[cfg(test)]
mod resumed_session_allowlist_tests {
    use super::*;
    #[test]
    fn replacing_session_grants_removes_outgoing_scope_and_preserves_denies_and_mode() {
        let root = crate::tests::OwnedTestDirectory::new("session-grant-replacement");
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(PermissionConfig {
                bash: Some(ToolPerm::Granular(
                    [("never".to_owned(), Action::Deny)].into(),
                )),
                ..Default::default()
            }),
            SecurityMode::Guarded,
            Some(root.path().to_owned()),
            None,
        )
        .unwrap();
        checker.add_session_allowlist("bash".into(), "old-command");
        assert_eq!(checker.check("bash", "old-command"), CheckResult::Allowed);
        #[cfg(feature = "hooks")]
        checker.allow_once_scoped("write".into(), 123);
        checker.replace_session_allowlist(&[
            ("bash".into(), "new-command".into()),
            ("bash".into(), "never".into()),
        ]);
        #[cfg(feature = "hooks")]
        assert!(
            checker.hook_decision_is_pending(123),
            "session allowlist replacement cannot consume invocation tokens"
        );
        assert_eq!(checker.mode(), SecurityMode::Guarded);
        assert_eq!(checker.check("bash", "old-command"), CheckResult::Ask);
        assert_eq!(checker.check("bash", "new-command"), CheckResult::Allowed);
        assert!(matches!(
            checker.check("bash", "never"),
            CheckResult::Denied(_)
        ));
    }
}

#[cfg(test)]
#[test]
fn format45_retained_approval_query_preserves_doom_state_and_normal_revocation_precedence() {
    let root = crate::tests::OwnedTestDirectory::new("format45-policy");
    let mut checker = PermissionChecker::new(
        &PermissionConfigs::from(PermissionConfig {
            default: Some(Action::Allow),
            ..Default::default()
        }),
        SecurityMode::Standard,
        Some(root.path().to_path_buf()),
        None,
    )
    .unwrap();
    let script = "rustfmt source.rs";
    assert_eq!(checker.check("shell", script), CheckResult::Ask);
    let observed = (checker.last_call.clone(), checker.consecutive_repeat_count);
    for _ in 0..3 {
        assert!(checker.retains_shell_approval(script));
    }
    assert_eq!(
        (checker.last_call.clone(), checker.consecutive_repeat_count),
        observed
    );
    checker.set_mode(SecurityMode::ReadOnly);
    assert!(!checker.retains_shell_approval(script));
    checker.add_session_allowlist("shell".into(), script);
    assert!(
        !checker.retains_shell_approval(script),
        "a session grant never widens ReadOnly (mini-agent-o6mrz)"
    );
    checker.set_mode(SecurityMode::Standard);
    assert!(
        checker.retains_shell_approval(script),
        "the exact session grant applies again in the mode it was granted under"
    );
    let checker = PermissionChecker::new(
        &PermissionConfigs::from(PermissionConfig {
            default: Some(Action::Allow),
            bash: Some(ToolPerm::Simple(Action::Deny)),
            ..Default::default()
        }),
        SecurityMode::Yolo,
        Some(root.path().to_path_buf()),
        None,
    )
    .unwrap();
    assert!(
        !checker.retains_shell_approval(script),
        "explicit deny survives permissive mode"
    );
}

#[cfg(all(test, unix))]
mod resolve_path_equivalence_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Verbatim copy of the previous per-component canonicalizing resolver.
    fn legacy_resolve_path_allow_missing(path: &Path) -> Option<PathBuf> {
        fn resolve(path: &Path, symlink_depth: usize) -> Option<PathBuf> {
            if symlink_depth > 40 {
                return None;
            }
            let absolute = if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir().ok()?.join(path)
            };
            let mut resolved = PathBuf::new();
            for component in absolute.components() {
                match component {
                    std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                        resolved.push(component.as_os_str());
                    }
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir => {
                        resolved.pop();
                    }
                    std::path::Component::Normal(name) => {
                        resolved.push(name);
                        match std::fs::symlink_metadata(&resolved) {
                            Ok(metadata) if metadata.file_type().is_symlink() => {
                                let target = std::fs::read_link(&resolved).ok()?;
                                let target = if target.is_absolute() {
                                    target
                                } else {
                                    resolved.parent()?.join(target)
                                };
                                resolved = resolve(&target, symlink_depth + 1)?;
                            }
                            Ok(_) => {
                                resolved = resolved.canonicalize().ok()?;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => return None,
                        }
                    }
                }
            }
            Some(resolved)
        }
        resolve(path, 0).map(|resolved| normalize_path(&resolved))
    }

    #[test]
    fn lazy_resolution_matches_legacy_for_every_shape() {
        let temp = std::env::temp_dir().join(format!("resolve-eq-{}", uuid::Uuid::new_v4()));
        let root = temp.canonicalize().unwrap_or(temp.clone());
        std::fs::create_dir_all(root.join("real/a/b/c")).unwrap();
        std::fs::write(root.join("real/a/file.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        symlink(root.join("real/a"), root.join("abs_link")).unwrap();
        symlink("real/a", root.join("rel_link")).unwrap();
        symlink("../real/a/b", root.join("other/up_link")).unwrap();
        symlink("rel_link", root.join("chain_link")).unwrap();
        symlink(root.join("nowhere"), root.join("dangling")).unwrap();
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        symlink(root.join("real/a/file.txt"), root.join("file_link")).unwrap();

        let r = |s: &str| root.join(s);
        let mut cases: Vec<PathBuf> = vec![
            r("real/a/b/c"),
            r("real/a/file.txt"),
            r("real/a/b/c/missing/deeper/still"),
            r("real/missing"),
            r("missing/real/a"),
            r("abs_link/b/c/new.txt"),
            r("rel_link/file.txt"),
            r("rel_link/b/../file.txt"),
            r("rel_link/../a/file.txt"),
            r("other/up_link/c/x"),
            r("other/up_link/../../other"),
            r("chain_link/b"),
            r("dangling"),
            r("dangling/child"),
            r("loop_a"),
            r("loop_a/child"),
            r("file_link"),
            r("file_link/child"),
            r("real/a/file.txt/child"),
            r("real/./a/../a/b/./c"),
            r("real/missing/../a/file.txt"),
            r("real/a/b/c/../../../../real"),
            r("real/../../../../../.."),
            PathBuf::from("/"),
            PathBuf::from("/nonexistent-root-dir/x/y"),
            PathBuf::from("relative/missing/path"),
            PathBuf::from("src/../Cargo.toml"),
            PathBuf::from("."),
        ];
        // Case-folded spelling on case-insensitive volumes (no-op elsewhere).
        cases.push(PathBuf::from(root.to_string_lossy().to_uppercase()).join("REAL/A/B"));
        for case in &cases {
            assert_eq!(
                resolve_path_allow_missing(case),
                legacy_resolve_path_allow_missing(case),
                "resolution diverged for {}",
                case.display()
            );
        }
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn canonical_resolved_check_matches_check_path_for_canonical_input() {
        let temp = std::env::temp_dir().join(format!("resolve-chk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(temp.join("workspace/sub")).unwrap();
        std::fs::create_dir_all(temp.join("outside")).unwrap();
        std::fs::write(temp.join("workspace/sub/f.txt"), "x").unwrap();
        std::fs::write(temp.join("outside/g.txt"), "x").unwrap();
        let workspace = temp.join("workspace").canonicalize().unwrap();
        let outside = temp.join("outside").canonicalize().unwrap();
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace.clone()),
            Some(vec!["standard".to_string()]),
        )
        .expect("valid permission fixture");
        for path in [
            workspace.join("sub/f.txt"),
            workspace.join("sub/missing.txt"),
            outside.join("g.txt"),
        ] {
            let path = path.to_string_lossy().into_owned();
            let direct = checker.check_path("read", &path);
            let canonical = checker.check_canonical_resolved_path("read", &path);
            assert_eq!(direct, canonical, "{path}");
        }
        std::fs::remove_dir_all(&temp).unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod proc_secret_and_external_ask_tests {
    use super::*;

    fn checker(
        workspace: &Path,
        mode: SecurityMode,
        config: PermissionConfig,
    ) -> PermissionChecker {
        PermissionChecker::new(
            &PermissionConfigs::from(config),
            mode,
            Some(workspace.to_path_buf()),
            None,
        )
        .unwrap()
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ma_proc_ext_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const ALL_MODES: [SecurityMode; 6] = [
        SecurityMode::Restrictive,
        SecurityMode::ReadOnly,
        SecurityMode::PlanWrite,
        SecurityMode::Guarded,
        SecurityMode::Standard,
        SecurityMode::Yolo,
    ];

    /// mini-agent-pnd3j: before the built-in baseline, `read` of
    /// `/proc/self/environ` resolved to Allowed under yolo (no rule matched
    /// and yolo permits unmatched external paths), leaking env-held tokens.
    #[test]
    fn proc_process_secrets_are_denied_in_every_mode_even_with_allow_rules() {
        let base = scratch();
        let workspace = base.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid = std::process::id();
        let paths = [
            "/proc/self/environ".to_string(),
            "/proc/thread-self/environ".to_string(),
            "/proc/self/cmdline".to_string(),
            "/proc/self/mem".to_string(),
            format!("/proc/{pid}/environ"),
            format!("/proc/{pid}/task/{pid}/environ"),
            "/proc/1/environ".to_string(),
            "/proc/self/../self/environ".to_string(),
        ];
        let allow_all = PermissionConfig {
            external_directory: Some([("/**".to_string(), Action::Allow)].into()),
            ..PermissionConfig::default()
        };
        for mode in ALL_MODES {
            for config in [PermissionConfig::default(), allow_all.clone()] {
                let mut checker = checker(&workspace, mode, config);
                for path in &paths {
                    for tool in ["read", "grep", "find_files", "list_dir"] {
                        assert!(
                            matches!(checker.check_path(tool, path), CheckResult::Denied(_)),
                            "{mode:?} {tool} {path}"
                        );
                    }
                    assert!(checker.path_is_denied_lexically("read", path), "{path}");
                }
                // Recursive walkers may not be rooted at a directory that holds them.
                for root in ["/proc", "/proc/self", "/proc/1", "/proc/self/task"] {
                    for tool in ["grep", "find_files"] {
                        assert!(
                            matches!(checker.check_path(tool, root), CheckResult::Denied(_)),
                            "{mode:?} {tool} {root}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn proc_baseline_leaves_unrelated_paths_alone() {
        for path in [
            "/proc/self/status",
            "/proc/cpuinfo",
            "/proc/self",
            "/proc",
            "/procfs/self/environ",
            "/tmp/proc/self/environ",
            "/proc/net/environ",
            "relative/proc/self/environ",
        ] {
            assert!(!is_proc_secret_path(Path::new(path), false), "{path}");
        }
        assert!(is_proc_secret_path(Path::new("/proc/self"), true));
        assert!(!is_proc_secret_path(Path::new("/proc/self/status"), true));
    }

    /// mini-agent-w6732: an explicit `external_directory` ask used to resolve
    /// to Allowed for guarded reads and for yolo.
    #[test]
    fn external_directory_ask_is_honoured_in_guarded_and_yolo() {
        let base = scratch();
        let workspace = base.join("workspace");
        let shared = base.join("shared");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let file = shared.join("notes.md");
        std::fs::write(&file, "x").unwrap();
        let file = file.to_string_lossy().into_owned();
        let config = PermissionConfig {
            external_directory: Some(
                [(format!("{}/**", shared.to_string_lossy()), Action::Ask)].into(),
            ),
            ..PermissionConfig::default()
        };
        for mode in [
            SecurityMode::Guarded,
            SecurityMode::Standard,
            SecurityMode::Yolo,
        ] {
            let mut checker = checker(&workspace, mode, config.clone());
            for tool in ["read", "grep", "write"] {
                assert_eq!(
                    checker.check_path(tool, &file),
                    CheckResult::Ask,
                    "{mode:?} {tool}"
                );
            }
        }
        // Yolo still allows an unmatched external path (its documented contract).
        let mut yolo = checker(&workspace, SecurityMode::Yolo, config);
        let other = base.join("other.md").to_string_lossy().into_owned();
        assert_eq!(yolo.check_path("read", &other), CheckResult::Allowed);
    }
}

#[cfg(test)]
#[test]
fn restored_session_grants_never_widen_readonly_or_planwrite_modes() {
    // mini-agent-o6mrz: a grant restored from a resumed session or persisted
    // project approvals must not bypass the narrower mode's contract.
    let root = crate::tests::OwnedTestDirectory::new("o6mrz-grants");
    let src = root.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let target = src.join("x.rs");
    std::fs::write(&target, "x").unwrap();
    let target = target.canonicalize().unwrap().to_string_lossy().to_string();
    for mode in [SecurityMode::ReadOnly, SecurityMode::PlanWrite] {
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(root.path().to_path_buf()),
            None,
        )
        .unwrap();
        checker.add_session_allowlist("write".into(), &target);
        checker.add_session_allowlist("edit".into(), &target);
        checker.add_session_allowlist("shell".into(), "touch pwned");
        checker.add_session_allowlist("mcp_tool".into(), "srv/danger");
        checker.set_mode(mode);
        for tool in ["write", "edit"] {
            assert!(
                matches!(checker.check_path(tool, &target), CheckResult::Denied(_)),
                "{mode:?} {tool}: {:?}",
                checker.check_path(tool, &target)
            );
        }
        assert!(
            matches!(
                checker.check("shell", "touch pwned"),
                CheckResult::Denied(_)
            ),
            "{mode:?} shell"
        );
        assert!(
            !matches!(
                checker.check("mcp_tool", "srv/danger"),
                CheckResult::Allowed
            ),
            "{mode:?} mcp"
        );
    }
}

#[cfg(test)]
mod harness_review_policy_tests {
    use super::*;

    fn checker(configs: &PermissionConfigs, mode: SecurityMode) -> PermissionChecker {
        PermissionChecker::new(configs, mode, Some(std::env::temp_dir()), None).unwrap()
    }

    fn mcp_rule(action: Action) -> PermissionConfigs {
        PermissionConfigs::from(PermissionConfig {
            default: Some(Action::Ask),
            mcp_tool: Some(ToolPerm::Granular(
                [("mcp_tool:srv:*".to_owned(), action)].into(),
            )),
            ..PermissionConfig::default()
        })
    }

    // mini-agent-nvnkx.190
    #[test]
    fn mcp_tool_star_crosses_slashes_for_deny_and_allow() {
        let mut deny = checker(&mcp_rule(Action::Deny), SecurityMode::Standard);
        let mut allow = checker(&mcp_rule(Action::Allow), SecurityMode::Standard);
        for key in [
            "mcp_tool:srv:resources/read",
            "mcp_tool:srv:ns/tool",
            "mcp_tool:srv:plain",
        ] {
            assert!(
                matches!(deny.check("mcp_tool", key), CheckResult::Denied(_)),
                "{key}"
            );
            assert_eq!(allow.check("mcp_tool", key), CheckResult::Allowed, "{key}");
        }
        assert_eq!(
            allow.check("mcp_tool", "mcp_tool:other:plain"),
            CheckResult::Ask
        );
        let managed = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("mcp_tool".to_owned(), vec!["mcp_tool:srv:*".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut managed = checker(&managed, SecurityMode::Yolo);
        assert!(matches!(
            managed.check("mcp_tool", "mcp_tool:srv:ns/tool"),
            CheckResult::Denied(_)
        ));
    }

    // mini-agent-nvnkx.191
    #[test]
    fn server_scoped_allow_does_not_cover_a_colon_named_server() {
        let mut allow = checker(&mcp_rule(Action::Allow), SecurityMode::Standard);
        // The documented `srv` server is covered; a server named `srv2`
        // (keyed under a different component) is not.
        assert_eq!(
            allow.check("mcp_tool", "mcp_tool:srv2:tool"),
            CheckResult::Ask
        );
        #[cfg(feature = "mcp")]
        {
            use crate::extras::mcp::config::{is_valid_server_name, permission_tool_component};
            assert!(is_valid_server_name("github"));
            for bad in ["github:x", "*", "a/b", "a?b", "", "a b", &"x".repeat(65)] {
                assert!(!is_valid_server_name(bad), "{bad:?}");
            }
            assert_eq!(permission_tool_component("a:b%c"), "a%3Ab%25c");
            assert_eq!(permission_tool_component("plain"), "plain");
        }
    }

    // mini-agent-nvnkx.61
    #[test]
    fn shell_deny_and_ask_star_cross_slashes() {
        let deny = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("shell".to_owned(), vec!["curl *".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut c = checker(&deny, SecurityMode::Yolo);
        assert!(matches!(
            c.check("shell", "curl https://example.com/a/b"),
            CheckResult::Denied(_)
        ));
        let mut c = checker(&PermissionConfigs::default(), SecurityMode::Yolo);
        c.apply_ephemeral_cli_rules(&PermissionConfig {
            deny_entries: Some([("shell".to_owned(), vec!["curl *".to_owned()])].into()),
            ..PermissionConfig::default()
        })
        .unwrap();
        assert!(matches!(
            c.check("shell", "curl https://example.com/a/b"),
            CheckResult::Denied(_)
        ));
        let ask = PermissionConfigs::from(PermissionConfig {
            ask_entries: Some([("shell".to_owned(), vec!["git push *".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut c = checker(&ask, SecurityMode::Yolo);
        assert_eq!(c.check("shell", "git push origin a/b"), CheckResult::Ask);
    }

    // mini-agent-nvnkx.63
    #[test]
    fn a_shell_deny_keeps_the_builtin_allows() {
        let deny = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("shell".to_owned(), vec!["curl **".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut c = checker(&deny, SecurityMode::Standard);
        assert_eq!(c.check("shell", "cargo test"), CheckResult::Allowed);
        assert!(matches!(
            c.check("shell", "curl http://x/y"),
            CheckResult::Denied(_)
        ));
        let allow = PermissionConfigs::from(PermissionConfig {
            allow_entries: Some([("shell".to_owned(), vec!["make".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut c = checker(&allow, SecurityMode::Standard);
        assert_eq!(c.check("shell", "cargo test"), CheckResult::Ask);
    }

    // mini-agent-nvnkx.68, .67
    #[test]
    fn project_approvals_survive_a_session_replacement_and_forget_applies_live() {
        let mut c = checker(&PermissionConfigs::default(), SecurityMode::Standard);
        let prefix = (
            SESSION_SHELL_PREFIX_TOOL.to_owned(),
            "make build".to_owned(),
        );
        c.load_project_allowlist(std::slice::from_ref(&prefix));
        assert_eq!(c.check("shell", "make build x"), CheckResult::Allowed);
        // /resume into a session with no grants keeps the project approval.
        c.replace_session_allowlist(&[]);
        assert_eq!(c.check("shell", "make build x"), CheckResult::Allowed);
        // The session's own grants come and go without touching it.
        let own = (SESSION_SHELL_PREFIX_TOOL.to_owned(), "make test".to_owned());
        c.replace_session_allowlist(std::slice::from_ref(&own));
        assert_eq!(c.check("shell", "make test a"), CheckResult::Allowed);
        c.replace_session_allowlist(&[]);
        assert_eq!(c.check("shell", "make test a"), CheckResult::Ask);
        // /permissions forget drops it from the running checker.
        c.forget_project_allowlist(std::slice::from_ref(&prefix), &[]);
        assert_eq!(c.check("shell", "make build x"), CheckResult::Ask);
    }

    #[test]
    fn effective_rule_lines_show_configured_rules_and_builtins() {
        let deny = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("shell".to_owned(), vec!["curl **".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let c = checker(&deny, SecurityMode::Standard);
        let lines = c.effective_rule_lines();
        assert!(
            lines.iter().any(|line| line == "deny shell: curl **"),
            "{lines:?}"
        );
    }

    // mini-agent-nvnkx.59
    #[test]
    fn replacing_the_session_clears_shell_prefix_grants() {
        let mut c = checker(&PermissionConfigs::default(), SecurityMode::Standard);
        c.add_session_shell_prefix("make build");
        assert_eq!(c.check("shell", "make build x"), CheckResult::Allowed);
        c.replace_session_allowlist(&[]);
        assert_eq!(c.check("shell", "make build x"), CheckResult::Ask);
        let entry = (
            SESSION_SHELL_PREFIX_TOOL.to_owned(),
            "make build".to_owned(),
        );
        c.replace_session_allowlist(std::slice::from_ref(&entry));
        c.replace_session_allowlist(std::slice::from_ref(&entry));
        assert_eq!(c.session_shell_prefixes.len(), 1);
    }

    // mini-agent-nvnkx.72
    #[test]
    fn prefix_grants_do_not_cover_destructive_scripts_in_yolo() {
        use crate::permission::shell_prefix::offered_prefix;
        for script in [
            "rm -rf build",
            "git -C x status",
            "python -m pytest",
            "git push --force origin main",
        ] {
            assert_eq!(offered_prefix(script), None, "{script}");
        }
        assert_eq!(
            offered_prefix("git push origin x").as_deref(),
            Some("git push")
        );
        let mut c = checker(&PermissionConfigs::default(), SecurityMode::Yolo);
        c.add_session_shell_prefix("git push");
        assert_eq!(
            c.check("shell", "git push origin main"),
            CheckResult::Allowed
        );
        assert_eq!(
            c.check("shell", "git push --force origin main"),
            CheckResult::Ask
        );
    }

    // mini-agent-nvnkx.66
    #[test]
    fn exact_url_allow_and_ask_match_the_live_fetch_key() {
        let key = "https://example.com/a destinations=[93.184.216.34:443]";
        let allow = PermissionConfigs::from(PermissionConfig {
            allow_entries: Some(
                [(
                    "web_fetch".to_owned(),
                    vec!["https://example.com/a".to_owned()],
                )]
                .into(),
            ),
            ..PermissionConfig::default()
        });
        assert_eq!(
            checker(&allow, SecurityMode::Standard).check("web_fetch", key),
            CheckResult::Allowed
        );
        let ask = PermissionConfigs::from(PermissionConfig {
            ask_entries: Some(
                [(
                    "web_fetch".to_owned(),
                    vec!["https://example.com/a".to_owned()],
                )]
                .into(),
            ),
            ..PermissionConfig::default()
        });
        assert_eq!(
            checker(&ask, SecurityMode::Yolo).check("web_fetch", key),
            CheckResult::Ask
        );
    }

    // mini-agent-nvnkx.64
    #[test]
    fn read_only_scripts_are_reads_in_guarded_readonly_and_planwrite() {
        use crate::permission::SandboxResolution;
        let make = |mode, sandbox| {
            PermissionChecker::new_for_sandbox(
                &PermissionConfigs::default(),
                mode,
                Some(std::env::temp_dir()),
                None,
                sandbox,
            )
            .unwrap()
        };
        let mut guarded = make(SecurityMode::Guarded, SandboxResolution::Enforced);
        assert_eq!(
            guarded.check("shell", "git log --oneline"),
            CheckResult::Allowed
        );
        assert_eq!(guarded.check("shell", "cargo fmt"), CheckResult::Ask);
        assert_eq!(guarded.check("shell", "cargo test"), CheckResult::Ask);
        assert_eq!(guarded.check("shell", "pwd"), CheckResult::Allowed);
        for mode in [SecurityMode::ReadOnly, SecurityMode::PlanWrite] {
            let mut contained = make(mode, SandboxResolution::Enforced);
            assert_eq!(
                contained.check("shell", "ls src"),
                CheckResult::Allowed,
                "{mode:?}"
            );
            assert!(matches!(
                contained.check("shell", "touch x"),
                CheckResult::Denied(_)
            ));
            let mut off = make(mode, SandboxResolution::Disabled);
            assert!(
                matches!(off.check("shell", "ls src"), CheckResult::Denied(_)),
                "{mode:?}"
            );
        }
    }

    /// A scratch workspace with `src/` and `crates/x/` directories.
    fn workdir_workspace(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("perm2-{label}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("crates/x")).unwrap();
        root.canonicalize().unwrap()
    }

    fn workdir_checker(root: &Path, mode: SecurityMode) -> PermissionChecker {
        PermissionChecker::new_for_sandbox(
            &PermissionConfigs::default(),
            mode,
            Some(root.to_path_buf()),
            None,
            crate::permission::SandboxResolution::Enforced,
        )
        .unwrap()
    }

    // mini-agent-nvnkx.60
    #[test]
    fn shell_workdir_calls_match_rules_prefixes_and_the_read_only_classifier() {
        let root = workdir_workspace("match");
        let mut checker = workdir_checker(&root, SecurityMode::Standard);
        let crate_dir = root.join("crates/x");
        // Built-in exact allow and the read-only classifier see the plain command.
        assert_eq!(
            checker.check_shell_in("cargo test", &crate_dir),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check_shell_in("ls", &root.join("src")),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check_shell_in("git status", &root.join("src")),
            CheckResult::Allowed
        );
        // Not read-only and not allowed: still asks.
        assert_eq!(
            checker.check_shell_in("make deploy", &crate_dir),
            CheckResult::Ask
        );
        // A path that leaves the workdir (hence maybe the workspace) asks.
        assert_eq!(
            checker.check_shell_in("cat ../secret", &root.join("src")),
            CheckResult::Ask
        );
        assert_eq!(
            checker.check_shell_in("cat /etc/passwd", &root.join("src")),
            CheckResult::Ask
        );
        // A session prefix grant covers a workdir call of the same argv prefix.
        checker.add_session_shell_prefix("make build");
        assert_eq!(
            checker.check_shell_in("make build all", &crate_dir),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check_shell_in("make buildx", &crate_dir),
            CheckResult::Ask
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    // mini-agent-nvnkx.60
    #[test]
    fn shell_workdir_never_widens_deny_rules_or_session_approvals() {
        let root = workdir_workspace("deny");
        let configs = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("bash".to_owned(), vec!["rm *".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut checker = PermissionChecker::new_for_sandbox(
            &configs,
            SecurityMode::Yolo,
            Some(root.clone()),
            None,
            crate::permission::SandboxResolution::Enforced,
        )
        .unwrap();
        assert!(matches!(
            checker.check_shell_in("rm -rf build", &root.join("src")),
            CheckResult::Denied(_)
        ));
        // An "always" approval for one directory does not cover another, nor
        // the same command without a directory.
        let mut checker = workdir_checker(&root, SecurityMode::Standard);
        let identity = shell_workdir_identity("make deploy", &root.join("src"));
        checker.add_session_allowlist("shell".into(), &identity);
        assert_eq!(
            checker.check_shell_in("make deploy", &root.join("src")),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check_shell_in("make deploy", &root.join("crates/x")),
            CheckResult::Ask
        );
        assert_eq!(checker.check("shell", "make deploy"), CheckResult::Ask);
        // A workdir whose own path is read-denied is not auto-allowed for
        // `ls`, as `ls <that path>` would not be.
        let configs = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("read".to_owned(), vec!["**/crates/**".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut checker = PermissionChecker::new_for_sandbox(
            &configs,
            SecurityMode::Standard,
            Some(root.clone()),
            None,
            crate::permission::SandboxResolution::Enforced,
        )
        .unwrap();
        assert_eq!(
            checker.check_shell_in("ls", &root.join("crates/x")),
            CheckResult::Ask
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    // mini-agent-nvnkx.62
    #[test]
    fn sandbox_auto_allow_is_opt_in_standard_only_and_keeps_deny_and_destructive_asks() {
        use crate::permission::SandboxResolution;
        let root = workdir_workspace("auto");
        let make = |mode, sandbox, auto, configs: &PermissionConfigs| {
            let mut checker = PermissionChecker::new_for_sandbox(
                configs,
                mode,
                Some(root.clone()),
                None,
                sandbox,
            )
            .unwrap();
            checker.set_sandbox_auto_allow(auto);
            checker
        };
        let none = PermissionConfigs::default();
        // Off by default.
        assert_eq!(
            make(
                SecurityMode::Standard,
                SandboxResolution::Enforced,
                false,
                &none
            )
            .check("shell", "pytest -k x"),
            CheckResult::Ask
        );
        let mut on = make(
            SecurityMode::Standard,
            SandboxResolution::Enforced,
            true,
            &none,
        );
        for command in ["cargo test -p x", "npm test", "make", "python script.py"] {
            assert_eq!(
                on.check("shell", command),
                CheckResult::Allowed,
                "{command}"
            );
        }
        assert_eq!(
            on.check_shell_in("pytest -k x", &root.join("src")),
            CheckResult::Allowed
        );
        // A destructive script keeps its ask.
        assert_eq!(on.check("shell", "rm -rf build"), CheckResult::Ask);
        // Other modes keep their policy.
        assert_eq!(
            make(
                SecurityMode::Guarded,
                SandboxResolution::Enforced,
                true,
                &none
            )
            .check("shell", "make"),
            CheckResult::Ask
        );
        assert!(matches!(
            make(
                SecurityMode::ReadOnly,
                SandboxResolution::Enforced,
                true,
                &none
            )
            .check("shell", "make"),
            CheckResult::Denied(_)
        ));
        // A configured deny and a configured ask rule win.
        let rules = PermissionConfigs::from(PermissionConfig {
            deny_entries: Some([("bash".to_owned(), vec!["make deploy*".to_owned()])].into()),
            ask_entries: Some([("bash".to_owned(), vec!["make lint".to_owned()])].into()),
            ..PermissionConfig::default()
        });
        let mut with_rules = make(
            SecurityMode::Standard,
            SandboxResolution::Enforced,
            true,
            &rules,
        );
        assert!(matches!(
            with_rules.check("shell", "make deploy now"),
            CheckResult::Denied(_)
        ));
        assert_eq!(with_rules.check("shell", "make lint"), CheckResult::Ask);
        assert_eq!(with_rules.check("shell", "make test"), CheckResult::Allowed);
        // Turning the state off (sandbox switched to host-full, say) asks again.
        on.set_sandbox_auto_allow(false);
        assert_eq!(on.check("shell", "make"), CheckResult::Ask);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
