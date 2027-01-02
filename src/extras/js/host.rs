#[cfg(feature = "sandbox")]
use crate::agent::tools::web_http::*;
#[cfg(feature = "sandbox")]
pub(crate) use crate::agent::tools::web_http::{
    FETCH_REQUEST_BODY_MAX_BYTES, FETCH_RESPONSE_BODY_MAX_BYTES, FetchError, FetchPolicy,
    FetchRequest, FetchResult, FetchTransport, FetchTransportOutcome,
};
use std::future::Future;
use std::io::Read;
#[cfg(target_os = "linux")]
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(feature = "sandbox")]
use std::pin::Pin;
use std::time::{Duration, Instant};

use regex::{Regex, RegexBuilder};
#[cfg(all(feature = "sandbox", test))]
use rquickjs::prelude::Opt;
#[cfg(all(test, any(feature = "skills", feature = "sandbox")))]
use rquickjs::{Context, prelude::Func};
#[cfg(test)]
use rquickjs::{Ctx, IntoJs, Object, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::time::timeout;
use unicode_normalization::UnicodeNormalization;

use crate::agent::tools::find_files::BoundDirectory;
use crate::agent::tools::grep::{GrepTool, truncate_output_line};

#[cfg(any(test, feature = "skills"))]
use crate::extras::js::broker::GrantPrincipal;
use crate::extras::js::broker::{
    AuthorizedEffect, AuthorizedTarget, BatchExecution, ExecutablePreparationControl,
    ExecutablePreparationWaitError, HostEffectError, NormalizedTarget, ParentEffectFuture,
    ParentEffectService, PreparedEffect, SpawnExecutableIdentity,
    resolve_program_identity_controlled, run_executable_preparation,
};
#[cfg(target_os = "linux")]
use crate::extras::js::broker::{
    ExecutableCopyError, copy_and_hash_executable_controlled,
    resolve_program_identity_unhashed_controlled,
};
use crate::extras::js::protocol::{
    CALL_TOOL_ARGUMENTS_MAX_BYTES, CALL_TOOL_NAME_MAX_BYTES, CALL_TOOL_RESULT_MAX_BYTES,
    DirectoryEntry, DirectoryEntryKind, EffectOperation, EffectResult, GrepMatch, GrepOptions,
    GrepSkipped, SpawnOptions,
};
use crate::extras::js::session::{
    SCRATCH_VALUE_MAX_BYTES, STRUCTURED_RESULT_MAX_BYTES, ScratchStore, SessionStateError,
    canonical_json, validate_scratch_key,
};
#[cfg(feature = "skills")]
use crate::extras::js::skills::proposal::{
    JsProposal, PreparedProposalEffect, ProposalEffectService, proposal_service_error,
};
#[cfg(all(feature = "skills", test))]
use crate::extras::js::skills::proposal::{ProposalError, ProposalHost};
use crate::extras::js::tool::{PermissionBridge, PermissionBridgeError};
use crate::extras::js::tool_bridge::{ToolAccess, ToolBridge, ToolInvokeFailure};
use crate::extras::js::types::PermCancellation;
#[cfg(any(feature = "sandbox", test))]
use crate::extras::js::types::STEP_TIMEOUT;
use crate::extras::js::types::{
    DISCOVERY_MAX_RESULT_BYTES, DISCOVERY_MAX_RESULTS, DISCOVERY_MAX_VISITED_FILES,
    DISCOVERY_PATTERN_MAX_BYTES, EFFECT_PATH_MAX_BYTES, EffectServiceError, FETCH_URL_MAX_BYTES,
    GREP_FILE_MAX_BYTES, READ_FILE_MAX_BYTES, READ_FILES_MAX_PATH_BYTES, READ_FILES_MAX_PATHS,
    READ_FILES_MAX_RESULT_BYTES, READ_LINES_MAX_COUNT, READ_LINES_MAX_LINE_BYTES,
    READ_LINES_MAX_SCAN_BYTES, SPAWN_ARGUMENT_MAX_COUNT, SPAWN_ARGUMENTS_MAX_BYTES,
    SPAWN_ENV_MAX_BYTES, SPAWN_ENV_MAX_COUNT, SPAWN_STDIN_MAX_BYTES, SPAWN_TIMEOUT_MAX_MS,
    SpawnResult, WRITE_FILE_MAX_BYTES, canonical_spawn_permission_subject_with,
    spawn_policy_input_with,
};
#[cfg(test)]
use crate::extras::js::types::{canonical_spawn_permission_subject, spawn_policy_input};
#[cfg(target_os = "linux")]
use crate::sandbox::SandboxCommand;
#[cfg(any(unix, windows))]
use crate::sandbox::{CommandCancellation, CommandLimits, CommandOutputLimit, CommandStatus};
use crate::sandbox::{Sandbox, SandboxPolicy};
#[cfg(feature = "sandbox")]
use reqwest::Url;
#[cfg(all(feature = "sandbox", test))]
use std::net::Ipv4Addr;
#[cfg(feature = "sandbox")]
use std::net::{IpAddr, SocketAddr};
#[cfg(feature = "sandbox")]
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileAccess {
    Read,
    Write,
}

impl FileAccess {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AllowPolicyReason {
    NoConfiguredRoots(FileAccess),
    InvalidConfiguration(FileAccess),
    InvalidTarget(FileAccess),
    #[cfg_attr(not(test), allow(dead_code))]
    AmbiguousSymlink(FileAccess),
    OutsideConfiguredRoots(FileAccess),
    ProtectedGitAuthority,
}

impl std::fmt::Display for AllowPolicyReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (access, reason) = match self {
            Self::ProtectedGitAuthority => (
                &FileAccess::Write,
                "the target is retained Git executable authority",
            ),
            Self::NoConfiguredRoots(access) => (
                access,
                "no roots are configured; unrestricted access requires an explicit opt-in",
            ),
            Self::InvalidConfiguration(access) => {
                (access, "the configured roots are invalid or ambiguous")
            }
            Self::InvalidTarget(access) => {
                (access, "the target path is invalid or cannot be resolved")
            }
            Self::AmbiguousSymlink(access) => (access, "the target is a final or dangling symlink"),
            Self::OutsideConfiguredRoots(access) => (
                access,
                "the resolved target is outside the configured roots",
            ),
        };
        write!(formatter, "JS file {} denied: {reason}", access.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthorizationDecision {
    Allowed(PathBuf),
    Denied(AllowPolicyReason),
}

#[derive(Debug, Clone)]
enum PathPolicy {
    Deny(AllowPolicyReason),
    Roots(Vec<PathBuf>),
    Unrestricted,
}

/// What a file policy lets the model do, for the tool description (mini-agent-nvnkx.115).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FilePolicySummary {
    /// Every call fails: no roots configured, or the configuration is invalid.
    Disabled {
        invalid: bool,
    },
    Unrestricted,
    /// Allowed roots, relative to the workspace when inside it.
    Roots(Vec<String>),
}

/// Canonical, component-aware narrowing policy for the JS file host globals.
///
/// Relative configured roots are resolved against `base`, which is captured
/// once at startup. The resulting policy never consults the process CWD.
#[derive(Debug, Clone)]
pub(crate) struct AllowConfig {
    base: PathBuf,
    workspace_binding: Option<std::sync::Arc<crate::paths::WorkspaceBinding>>,
    read: PathPolicy,
    write: PathPolicy,
    /// `js-read-roots` and `js-read-unrestricted` were both absent: reads
    /// default to the bound workspace once one is attached (nvnkx.113). An
    /// explicit `js-read-roots = []` is the opt-out and never sets this.
    read_defaults_to_workspace: bool,
    #[cfg(feature = "sandbox")]
    fetch: FetchPolicy,
}

impl AllowConfig {
    #[cfg(feature = "sandbox")]
    pub(crate) fn fetch_policy(&self) -> FetchPolicy {
        self.fetch.clone()
    }

    pub(crate) fn from_settings(
        startup_base: &Path,
        configured_base: Option<&str>,
        read_roots: Option<&[String]>,
        write_roots: Option<&[String]>,
        read_unrestricted: bool,
        write_unrestricted: bool,
    ) -> Self {
        let base = resolve_policy_base(startup_base, configured_base);
        let Ok(base) = base else {
            return Self {
                base: startup_base.to_path_buf(),
                workspace_binding: None,
                read: PathPolicy::Deny(AllowPolicyReason::InvalidConfiguration(FileAccess::Read)),
                write: PathPolicy::Deny(AllowPolicyReason::InvalidConfiguration(FileAccess::Write)),
                read_defaults_to_workspace: false,
                #[cfg(feature = "sandbox")]
                fetch: FetchPolicy::default(),
            };
        };

        Self {
            read: build_path_policy(&base, read_roots, read_unrestricted, FileAccess::Read),
            write: build_path_policy(&base, write_roots, write_unrestricted, FileAccess::Write),
            read_defaults_to_workspace: read_roots.is_none() && !read_unrestricted,
            base,
            workspace_binding: None,
            #[cfg(feature = "sandbox")]
            fetch: FetchPolicy::default(),
        }
    }

    pub(crate) fn with_workspace_binding(
        mut self,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
    ) -> Self {
        if self.read_defaults_to_workspace {
            // Read-only, workspace-only: the same scope the built-in read and
            // grep tools expose. Every read is still a typed brokered effect
            // under the `js/read_file` permission key; writes stay default-deny.
            self.read = build_path_policy(
                workspace.root(),
                Some(&[".".to_string()]),
                false,
                FileAccess::Read,
            );
        }
        self.workspace_binding = Some(workspace);
        self
    }

    pub(crate) fn read_summary(&self) -> FilePolicySummary {
        self.summarize(&self.read)
    }

    pub(crate) fn write_summary(&self) -> FilePolicySummary {
        self.summarize(&self.write)
    }

    fn summarize(&self, policy: &PathPolicy) -> FilePolicySummary {
        match policy {
            PathPolicy::Deny(reason) => FilePolicySummary::Disabled {
                invalid: !matches!(reason, AllowPolicyReason::NoConfiguredRoots(_)),
            },
            PathPolicy::Unrestricted => FilePolicySummary::Unrestricted,
            PathPolicy::Roots(roots) => {
                let base = self.effect_base();
                let base = std::fs::canonicalize(&base).unwrap_or(base);
                FilePolicySummary::Roots(
                    roots
                        .iter()
                        .map(|root| match root.strip_prefix(&base) {
                            Ok(relative) if relative.as_os_str().is_empty() => ".".to_string(),
                            Ok(relative) => relative.display().to_string(),
                            Err(_) => root.display().to_string(),
                        })
                        .collect(),
                )
            }
        }
    }

    fn effect_base(&self) -> PathBuf {
        self.workspace_binding
            .as_ref()
            .map(|workspace| workspace.root().to_path_buf())
            .unwrap_or_else(|| self.base.clone())
    }

    fn workspace_binding(&self) -> Option<&std::sync::Arc<crate::paths::WorkspaceBinding>> {
        self.workspace_binding.as_ref()
    }

    /// Bound-vs-ambient decision for one JS file effect path
    /// (mini-agent-c1o7m). Like the built-in file tools it is taken from the
    /// home-expanded path via [`crate::agent::tools::resolve_tool_target_literal`]:
    /// a `~/` or `$HOME/` path that expands to an absolute path is ambient and
    /// is resolved (and reported) as that absolute path; only a path that is
    /// still relative after expansion goes through the captured workspace
    /// capability. An unexpanded `$FOO/` or `~user/` first component stays a
    /// literal workspace-relative name.
    fn effect_target(&self, path: &str) -> EffectTargetPath<'_> {
        let resolved =
            crate::agent::tools::resolve_tool_target_literal(self.workspace_binding.as_ref(), path);
        match (resolved.bound_relative, self.workspace_binding.as_ref()) {
            (Some(relative), Some(workspace)) => EffectTargetPath::Bound {
                workspace,
                relative,
            },
            _ => EffectTargetPath::Ambient(resolved.requested.to_string_lossy().into_owned()),
        }
    }

    pub(crate) fn with_fetch_settings(self, origins: Option<&[String]>, allow_http: bool) -> Self {
        #[cfg(feature = "sandbox")]
        {
            let mut configured = self;
            configured.fetch = FetchPolicy::from_settings(origins, allow_http);
            configured
        }
        #[cfg(not(feature = "sandbox"))]
        {
            let _ = (origins, allow_http);
            self
        }
    }

    #[cfg(test)]
    pub(crate) fn unrestricted(base: &Path) -> Self {
        Self::from_settings(base, None, None, None, true, true)
    }

    /// Normalises a failed read/discovery resolution to the policy denial when the target is
    /// outside the configured roots (mini-agent-pyzjc): a missing path, a `/proc` file that
    /// cannot be statted, or a symlink leaving the roots all answer `denied` with the same
    /// reason, so the error never reveals whether an out-of-root path exists.
    fn mask_outside_roots(
        &self,
        base: &Path,
        path: &str,
        error: EffectServiceError,
    ) -> EffectServiceError {
        if !matches!(
            error,
            EffectServiceError::NotFound
                | EffectServiceError::BackendFailure
                | EffectServiceError::InvalidTarget
        ) {
            return error;
        }
        let PathPolicy::Roots(roots) = &self.read else {
            return error;
        };
        let inside = |candidate: &Path| roots.iter().any(|root| candidate.starts_with(root));
        let lexical = absolute_lexical(base, Path::new(&crate::fs::expand_tilde(path)));
        let outside = !inside(&lexical)
            || std::fs::canonicalize(&lexical).is_ok_and(|canonical| !inside(&canonical));
        if outside {
            EffectServiceError::FileOutsideConfiguredRoots
        } else {
            error
        }
    }

    /// Resolving reference decision, kept as the oracle for [`Self::authorize_read_canonical`].
    #[cfg(test)]
    pub(crate) fn authorize_read(&self, target: &Path) -> AuthorizationDecision {
        let resolved = match resolve_policy_read_target(&self.base, target) {
            Ok(path) => path,
            Err(reason) => return AuthorizationDecision::Denied(reason),
        };
        authorize_resolved(&self.read, resolved, FileAccess::Read)
    }

    #[cfg(test)]
    pub(crate) fn authorize_write(&self, target: &Path) -> AuthorizationDecision {
        let resolved = match resolve_policy_write_target(&self.base, target) {
            Ok(path) => path,
            Err(reason) => return AuthorizationDecision::Denied(reason),
        };
        if crate::git::runtime::check_model_write(&resolved).is_err() {
            return AuthorizationDecision::Denied(AllowPolicyReason::ProtectedGitAuthority);
        }
        authorize_resolved(&self.write, resolved, FileAccess::Write)
    }

    /// Policy decision for a read target that [`resolve_read_target`] or discovery preparation
    /// already canonicalized in this same effect (mini-agent-q3uvr). It runs the identical
    /// spelling and root checks as [`Self::authorize_read`] but does not canonicalize again; the
    /// caller must have just re-proved the target's identity (descriptor or `fstat`-style check).
    fn authorize_read_canonical(&self, canonical: &Path) -> AuthorizationDecision {
        if !is_normalized_absolute(canonical) {
            return AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(
                FileAccess::Read,
            ));
        }
        authorize_resolved(&self.read, canonical.to_path_buf(), FileAccess::Read)
    }

    /// Write counterpart of [`Self::authorize_read_canonical`]: identical spelling, protected
    /// Git authority and root checks without re-resolving an already canonical target.
    fn authorize_write_canonical(&self, canonical: &Path) -> AuthorizationDecision {
        if !is_normalized_absolute(canonical) {
            return AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(
                FileAccess::Write,
            ));
        }
        if crate::git::runtime::check_model_write(canonical).is_err() {
            return AuthorizationDecision::Denied(AllowPolicyReason::ProtectedGitAuthority);
        }
        authorize_resolved(&self.write, canonical.to_path_buf(), FileAccess::Write)
    }

    fn authorize_bound(&self, relative: &Path, access: FileAccess) -> AuthorizationDecision {
        let Some(workspace) = self.workspace_binding() else {
            return AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(access));
        };
        let target = match workspace.logical_relative_path(relative) {
            Ok(target) => target,
            Err(_) => {
                return AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(access));
            }
        };
        let policy = match access {
            FileAccess::Read => &self.read,
            FileAccess::Write => &self.write,
        };
        authorize_resolved(policy, target, access)
    }

    fn authorize_bound_read(&self, relative: &Path) -> AuthorizationDecision {
        self.authorize_bound(relative, FileAccess::Read)
    }

    fn authorize_bound_write(&self, relative: &Path) -> AuthorizationDecision {
        if let Some(workspace) = self.workspace_binding()
            && let Ok(target) = workspace.logical_relative_path(relative)
            && crate::git::runtime::check_model_write(&target).is_err()
        {
            return AuthorizationDecision::Denied(AllowPolicyReason::ProtectedGitAuthority);
        }
        self.authorize_bound(relative, FileAccess::Write)
    }
}

/// True for an absolute path with only root/prefix/normal components and unambiguous spelling,
/// i.e. the shape `std::fs::canonicalize` produces.
fn is_normalized_absolute(path: &Path) -> bool {
    use std::path::Component;

    path.is_absolute()
        && !path_has_ambiguous_spelling(path)
        && path.components().all(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

fn path_has_ambiguous_spelling(path: &Path) -> bool {
    let Some(path) = path.to_str() else {
        return true;
    };
    if path.is_empty() || path.contains('\0') {
        return true;
    }
    #[cfg(unix)]
    if path.contains('\\') {
        return true;
    }
    false
}

fn absolute_lexical_from(base: &Path, path: &Path) -> std::io::Result<PathBuf> {
    use std::path::Component;

    let source = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in source.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.is_absolute() {
        Ok(normalized)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path did not resolve to an absolute path",
        ))
    }
}

fn resolve_policy_base(
    startup_base: &Path,
    configured_base: Option<&str>,
) -> std::io::Result<PathBuf> {
    if path_has_ambiguous_spelling(startup_base) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid startup base",
        ));
    }
    let startup_base = std::fs::canonicalize(startup_base)?;
    if !startup_base.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "startup base is not a directory",
        ));
    }
    let configured = configured_base.map_or_else(|| Path::new("."), Path::new);
    if path_has_ambiguous_spelling(configured) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid configured base",
        ));
    }
    let base = absolute_lexical_from(&startup_base, configured)?;
    let base = std::fs::canonicalize(base)?;
    if !base.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "configured base is not a directory",
        ));
    }
    Ok(base)
}

fn build_path_policy(
    base: &Path,
    roots: Option<&[String]>,
    unrestricted: bool,
    access: FileAccess,
) -> PathPolicy {
    if unrestricted {
        return if roots.is_some() {
            PathPolicy::Deny(AllowPolicyReason::InvalidConfiguration(access))
        } else {
            PathPolicy::Unrestricted
        };
    }
    let Some(roots) = roots else {
        return PathPolicy::Deny(AllowPolicyReason::NoConfiguredRoots(access));
    };
    if roots.is_empty() {
        return PathPolicy::Deny(AllowPolicyReason::NoConfiguredRoots(access));
    }

    let mut canonical_roots = Vec::with_capacity(roots.len());
    for root in roots {
        let root = Path::new(root);
        if path_has_ambiguous_spelling(root) {
            return PathPolicy::Deny(AllowPolicyReason::InvalidConfiguration(access));
        }
        let Ok(root) = absolute_lexical_from(base, root)
            .and_then(std::fs::canonicalize)
            .and_then(|root| {
                if root.is_dir() {
                    Ok(root)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "configured root is not a directory",
                    ))
                }
            })
        else {
            return PathPolicy::Deny(AllowPolicyReason::InvalidConfiguration(access));
        };
        if !canonical_roots.contains(&root) {
            canonical_roots.push(root);
        }
    }
    PathPolicy::Roots(canonical_roots)
}

#[cfg(test)]
fn resolve_policy_read_target(base: &Path, target: &Path) -> Result<PathBuf, AllowPolicyReason> {
    if path_has_ambiguous_spelling(target) {
        return Err(AllowPolicyReason::InvalidTarget(FileAccess::Read));
    }
    let absolute = absolute_lexical_from(base, target)
        .map_err(|_| AllowPolicyReason::InvalidTarget(FileAccess::Read))?;
    std::fs::canonicalize(absolute).map_err(|_| AllowPolicyReason::InvalidTarget(FileAccess::Read))
}

#[cfg(test)]
fn resolve_policy_write_target(base: &Path, target: &Path) -> Result<PathBuf, AllowPolicyReason> {
    use std::path::Component;

    if path_has_ambiguous_spelling(target) {
        return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write));
    }
    let absolute = absolute_lexical_from(base, target)
        .map_err(|_| AllowPolicyReason::InvalidTarget(FileAccess::Write))?;
    match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(AllowPolicyReason::AmbiguousSymlink(FileAccess::Write));
            }
            std::fs::canonicalize(absolute)
                .map_err(|_| AllowPolicyReason::InvalidTarget(FileAccess::Write))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut ancestor = absolute.as_path();
            let mut missing: Vec<std::ffi::OsString> = Vec::new();
            let canonical_parent = loop {
                match std::fs::canonicalize(ancestor) {
                    Ok(canonical) => break canonical,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let Some(name) = ancestor.file_name() else {
                            return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write));
                        };
                        missing.push(name.to_os_string());
                        let Some(parent) = ancestor.parent() else {
                            return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write));
                        };
                        ancestor = parent;
                    }
                    Err(_) => return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write)),
                }
            };
            if !canonical_parent.is_dir() {
                return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write));
            }
            let mut resolved = canonical_parent;
            for part in missing.into_iter().rev() {
                let part = Path::new(&part);
                if !part
                    .components()
                    .all(|component| matches!(component, Component::Normal(_)))
                {
                    return Err(AllowPolicyReason::InvalidTarget(FileAccess::Write));
                }
                resolved.push(part);
            }
            Ok(resolved)
        }
        Err(_) => Err(AllowPolicyReason::InvalidTarget(FileAccess::Write)),
    }
}

fn authorize_resolved(
    policy: &PathPolicy,
    target: PathBuf,
    access: FileAccess,
) -> AuthorizationDecision {
    if !target.is_absolute() || path_has_ambiguous_spelling(&target) {
        return AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(access));
    }
    match policy {
        PathPolicy::Deny(reason) => AuthorizationDecision::Denied(*reason),
        PathPolicy::Unrestricted => AuthorizationDecision::Allowed(target),
        PathPolicy::Roots(roots) => {
            if roots.iter().any(|root| target.starts_with(root)) {
                AuthorizationDecision::Allowed(target)
            } else {
                AuthorizationDecision::Denied(AllowPolicyReason::OutsideConfiguredRoots(access))
            }
        }
    }
}

#[cfg(test)]
impl<'js> IntoJs<'js> for SpawnResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let obj = Object::new(ctx.clone())?;
        obj.set("stdout", self.stdout)?;
        obj.set("stderr", self.stderr)?;
        obj.set("code", self.code)?;
        obj.set("timed_out", self.timed_out)?;
        obj.set("stdout_truncated", self.stdout_truncated)?;
        obj.set("stderr_truncated", self.stderr_truncated)?;
        Ok(obj.into())
    }
}

#[cfg(feature = "sandbox")]
trait FetchResolver: Send + Sync {
    fn resolve(
        &self,
        host: &str,
        port: u16,
        permission_bridge: &PermissionBridge,
    ) -> Result<Vec<SocketAddr>, FetchError>;
}

#[cfg(feature = "sandbox")]
type DnsLookupFuture =
    Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, FetchError>> + Send + 'static>>;

#[cfg(feature = "sandbox")]
trait DnsLookup: Send + Sync {
    fn lookup(
        self: Arc<Self>,
        host: String,
        port: u16,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> DnsLookupFuture;
}

#[cfg(feature = "sandbox")]
struct SystemDnsLookup;

#[cfg(feature = "sandbox")]
impl DnsLookup for SystemDnsLookup {
    fn lookup(
        self: Arc<Self>,
        host: String,
        port: u16,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> DnsLookupFuture {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                // `ToSocketAddrs` may remain live after the awaiting Tokio
                // runtime begins shutdown. The actual non-abortable blocking
                // closure therefore owns the process-wide permit.
                let _permit = permit;
                resolve_os_addresses(&host, port)
            })
            .await
            .unwrap_or(Err(FetchError::DnsResolutionFailed))
        })
    }
}

#[cfg(feature = "sandbox")]
struct RuntimeFetchResolver {
    runtime: tokio::runtime::Handle,
    budget: Arc<tokio::sync::Semaphore>,
    lookup: Arc<dyn DnsLookup>,
    timeout: Duration,
}

#[cfg(feature = "sandbox")]
impl RuntimeFetchResolver {
    fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            runtime,
            budget: process_dns_budget(),
            lookup: Arc::new(SystemDnsLookup),
            timeout: FETCH_DNS_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_lookup_for_test(
        runtime: tokio::runtime::Handle,
        budget: Arc<tokio::sync::Semaphore>,
        lookup: Arc<dyn DnsLookup>,
        timeout: Duration,
    ) -> Self {
        Self {
            runtime,
            budget,
            lookup,
            timeout,
        }
    }
}

#[cfg(feature = "sandbox")]
impl FetchResolver for RuntimeFetchResolver {
    fn resolve(
        &self,
        host: &str,
        port: u16,
        permission_bridge: &PermissionBridge,
    ) -> Result<Vec<SocketAddr>, FetchError> {
        if permission_bridge.is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        // `Url::host_str` brackets IPv6 literals; strip them as the native web tools do.
        let host = host.trim_matches(['[', ']']);
        if let Ok(address) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(address, port)]);
        }
        let bridge = permission_bridge.clone();
        let task_bridge = permission_bridge.clone();
        let host = host.to_string();
        let budget = self.budget.clone();
        let lookup = self.lookup.clone();
        let timeout_duration = self.timeout;
        self.runtime.block_on(async move {
            let lookup_call = async move {
                let permit = tokio::select! {
                    biased;
                    _ = task_bridge.cancelled() => return Err(FetchError::Cancelled),
                    permit = budget.acquire_owned() => {
                        permit.map_err(|_| FetchError::DnsResolutionFailed)?
                    }
                };
                if task_bridge.is_cancelled() {
                    return Err(FetchError::Cancelled);
                }

                // Dropping the caller's timeout/cancellation wait cannot abort
                // the lookup. `SystemDnsLookup` moves the permit into the
                // actual blocking OS resolver closure so runtime shutdown also
                // cannot release capacity early.
                let lookup_task = tokio::spawn(lookup.lookup(host, port, permit));
                tokio::select! {
                    biased;
                    _ = task_bridge.cancelled() => Err(FetchError::Cancelled),
                    result = lookup_task => {
                        result.unwrap_or(Err(FetchError::DnsResolutionFailed))
                    }
                }
            };
            tokio::select! {
                biased;
                _ = bridge.cancelled() => Err(FetchError::Cancelled),
                result = tokio::time::timeout(timeout_duration, lookup_call) => {
                    match result {
                        Ok(result) => result,
                        Err(_) => Err(FetchError::TimedOut),
                    }
                }
            }
        })
    }
}

#[cfg(feature = "sandbox")]
trait FetchSender: Send + Sync {
    fn send(
        &self,
        url: Url,
        request: &FetchRequest,
        addresses: &[SocketAddr],
        permission_bridge: &PermissionBridge,
    ) -> Result<FetchTransportOutcome, FetchError>;
}

#[cfg(feature = "sandbox")]
struct BoundFetchSender;

#[cfg(feature = "sandbox")]
impl FetchSender for BoundFetchSender {
    fn send(
        &self,
        url: Url,
        request: &FetchRequest,
        addresses: &[SocketAddr],
        permission_bridge: &PermissionBridge,
    ) -> Result<FetchTransportOutcome, FetchError> {
        let host = url.host_str().ok_or(FetchError::MissingHost)?;
        let proxy = crate::agent::tools::web_proxy::proxy_for_url(&url)?;
        // A proxied DNS name has no pinned addresses; the proxy resolves it.
        let resolved = (!addresses.is_empty()).then_some((host, addresses));
        // A 3xx is returned to the script (status + location); the script issues the next hop
        // as its own brokered effect, so every hop has its own intent record, URL and
        // destination screening and permission decision (spec: independent hop records).
        let transport =
            FetchTransport::with_proxy(FetchLimits::default(), resolved, proxy.as_deref())?
                .returning_redirects(true);
        transport.execute(url, request, || permission_bridge.is_cancelled())
    }
}

#[cfg(feature = "sandbox")]
struct FetchExecutor {
    policy: FetchPolicy,
    resolver: Arc<dyn FetchResolver>,
    sender: Arc<dyn FetchSender>,
    permission_bridge: PermissionBridge,
}

#[cfg(feature = "sandbox")]
struct PreparedFetchTarget {
    url: Url,
    addresses: Vec<SocketAddr>,
}

#[cfg(feature = "sandbox")]
struct PreparedFetchEffect {
    target: PreparedFetchTarget,
    request: FetchRequest,
    control: Arc<FetchCallControl>,
    deadline: Instant,
    redirect_mode: FetchRedirectMode,
}

#[cfg(feature = "sandbox")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FetchRedirectMode {
    Follow,
    DenyUnaudited,
}

#[cfg(feature = "sandbox")]
const FETCH_CALL_ACTIVE: u8 = 0;
#[cfg(feature = "sandbox")]
const FETCH_CALL_CANCELLED: u8 = 1;
#[cfg(feature = "sandbox")]
const FETCH_CALL_DISPATCHED: u8 = 2;
#[cfg(feature = "sandbox")]
const FETCH_CALL_FINISHED_BEFORE_DISPATCH: u8 = 3;
#[cfg(feature = "sandbox")]
const FETCH_CALL_FINISHED_AFTER_DISPATCH: u8 = 4;

#[cfg(feature = "sandbox")]
struct FetchCallControl {
    cancellation: PermCancellation,
    phase: AtomicU8,
}

#[cfg(feature = "sandbox")]
impl FetchCallControl {
    fn new() -> Self {
        Self {
            cancellation: PermCancellation::new(),
            phase: AtomicU8::new(FETCH_CALL_ACTIVE),
        }
    }

    fn begin_dispatch(&self) -> bool {
        loop {
            match self.phase.load(Ordering::Acquire) {
                FETCH_CALL_ACTIVE => {
                    if self
                        .phase
                        .compare_exchange(
                            FETCH_CALL_ACTIVE,
                            FETCH_CALL_DISPATCHED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        return true;
                    }
                }
                FETCH_CALL_DISPATCHED => return !self.cancellation.is_cancelled(),
                FETCH_CALL_CANCELLED
                | FETCH_CALL_FINISHED_BEFORE_DISPATCH
                | FETCH_CALL_FINISHED_AFTER_DISPATCH => return false,
                _ => unreachable!("fetch call entered an unknown phase"),
            }
        }
    }

    fn cancel(&self, before_dispatch: FetchError) -> FetchError {
        self.cancellation.cancel();
        match self.phase.compare_exchange(
            FETCH_CALL_ACTIVE,
            FETCH_CALL_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(FETCH_CALL_CANCELLED | FETCH_CALL_FINISHED_BEFORE_DISPATCH) => {
                before_dispatch
            }
            Err(FETCH_CALL_DISPATCHED | FETCH_CALL_FINISHED_AFTER_DISPATCH) => {
                FetchError::OutcomeUnknown
            }
            Err(_) => unreachable!("fetch call entered an unknown phase"),
        }
    }

    fn finish(&self) {
        loop {
            let current = self.phase.load(Ordering::Acquire);
            let finished = match current {
                FETCH_CALL_ACTIVE => FETCH_CALL_FINISHED_BEFORE_DISPATCH,
                FETCH_CALL_DISPATCHED => FETCH_CALL_FINISHED_AFTER_DISPATCH,
                FETCH_CALL_CANCELLED
                | FETCH_CALL_FINISHED_BEFORE_DISPATCH
                | FETCH_CALL_FINISHED_AFTER_DISPATCH => return,
                _ => unreachable!("fetch call entered an unknown phase"),
            };
            if self
                .phase
                .compare_exchange(current, finished, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }
}

#[cfg(feature = "sandbox")]
struct FetchCallCompletion(Arc<FetchCallControl>);

#[cfg(feature = "sandbox")]
impl Drop for FetchCallCompletion {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[cfg(feature = "sandbox")]
struct CancelFetchPrepareOnDrop(Option<Arc<FetchCallControl>>);

#[cfg(feature = "sandbox")]
impl CancelFetchPrepareOnDrop {
    fn new(control: Arc<FetchCallControl>) -> Self {
        Self(Some(control))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

#[cfg(feature = "sandbox")]
impl Drop for CancelFetchPrepareOnDrop {
    fn drop(&mut self) {
        if let Some(control) = self.0.take() {
            let _ = control.cancel(FetchError::Cancelled);
        }
    }
}

#[cfg(feature = "sandbox")]
impl FetchExecutor {
    #[cfg(test)]
    fn execute(&self, raw_url: &str, request: &FetchRequest) -> Result<FetchResult, FetchError> {
        self.execute_controlled(raw_url, request, Arc::new(FetchCallControl::new()))
    }

    #[cfg(test)]
    fn execute_controlled(
        &self,
        raw_url: &str,
        request: &FetchRequest,
        control: Arc<FetchCallControl>,
    ) -> Result<FetchResult, FetchError> {
        let prepared = self.prepare(
            raw_url,
            request.clone(),
            control.clone(),
            Instant::now() + FETCH_TOTAL_TIMEOUT,
        )?;
        self.execute_prepared(prepared)
    }

    #[cfg(test)]
    fn prepare(
        &self,
        raw_url: &str,
        request: FetchRequest,
        control: Arc<FetchCallControl>,
        deadline: Instant,
    ) -> Result<PreparedFetchEffect, FetchError> {
        let permission_bridge = self
            .permission_bridge
            .for_host_call(control.cancellation.clone());
        let target = self.prepare_target(raw_url, &permission_bridge)?;
        Ok(PreparedFetchEffect {
            target,
            request,
            control,
            deadline,
            redirect_mode: FetchRedirectMode::Follow,
        })
    }

    fn prepare_normalized(
        &self,
        url: Url,
        request: FetchRequest,
        control: Arc<FetchCallControl>,
        deadline: Instant,
    ) -> Result<PreparedFetchEffect, FetchError> {
        let permission_bridge = self
            .permission_bridge
            .for_host_call(control.cancellation.clone());
        let target = self.prepare_normalized_target(url, &permission_bridge)?;
        Ok(PreparedFetchEffect {
            target,
            request,
            control,
            deadline,
            redirect_mode: FetchRedirectMode::Follow,
        })
    }

    fn prepare_target(
        &self,
        raw_url: &str,
        permission_bridge: &PermissionBridge,
    ) -> Result<PreparedFetchTarget, FetchError> {
        let url = self.policy.authorize(raw_url)?;
        self.prepare_authorized_target(url, permission_bridge)
    }

    fn prepare_normalized_target(
        &self,
        url: Url,
        permission_bridge: &PermissionBridge,
    ) -> Result<PreparedFetchTarget, FetchError> {
        let url = self.policy.authorize_normalized(url)?;
        self.prepare_authorized_target(url, permission_bridge)
    }

    fn prepare_authorized_target(
        &self,
        url: Url,
        permission_bridge: &PermissionBridge,
    ) -> Result<PreparedFetchTarget, FetchError> {
        let host = url.host_str().ok_or(FetchError::MissingHost)?;
        let port = url.port_or_known_default().ok_or(FetchError::MissingPort)?;
        let addresses = if crate::agent::tools::web_proxy::proxied_dns_name(&url)? {
            // The environment proxy resolves the name: screen it, do not pin.
            crate::agent::tools::web_proxy::validate_proxied_host_name(host)?;
            Vec::new()
        } else {
            let mut addresses = self.resolver.resolve(host, port, permission_bridge)?;
            addresses.sort_unstable();
            addresses.dedup();
            validate_public_destinations(&addresses)?;
            addresses
        };
        let permission_key = fetch_permission_key(&url, &addresses);
        permission_bridge
            .check("js/fetch", &permission_key)
            .map_err(|error| FetchError::Permission(permission_service_error(error)))?;
        Ok(PreparedFetchTarget { url, addresses })
    }

    fn execute_prepared(
        &self,
        mut prepared: PreparedFetchEffect,
    ) -> Result<FetchResult, FetchError> {
        let control = prepared.control.clone();
        let _completion = FetchCallCompletion(control.clone());
        let permission_bridge = self
            .permission_bridge
            .for_host_call(control.cancellation.clone());
        for redirect_count in 0..=FETCH_MAX_REDIRECTS {
            let origin = fetch_origin(&prepared.target.url)?;
            if permission_bridge.is_cancelled() || !control.begin_dispatch() {
                return Err(FetchError::Cancelled);
            }
            match self.sender.send(
                prepared.target.url.clone(),
                &prepared.request,
                &prepared.target.addresses,
                &permission_bridge,
            )? {
                FetchTransportOutcome::Complete(result) => return Ok(result),
                FetchTransportOutcome::Redirect(redirect) => {
                    if prepared.redirect_mode == FetchRedirectMode::DenyUnaudited {
                        return Err(FetchError::UnauditedRedirectDenied);
                    }
                    if redirect_count == FETCH_MAX_REDIRECTS {
                        return Err(FetchError::TooManyRedirects);
                    }
                    let redirect = self.policy.authorize(redirect.as_str())?;
                    if prepared.request.method != reqwest::Method::GET {
                        return Err(FetchError::RedirectReplayDenied);
                    }
                    if !prepared.request.headers.is_empty() && origin != fetch_origin(&redirect)? {
                        return Err(FetchError::CrossOriginRedirectDenied);
                    }
                    prepared.target = self.prepare_target(redirect.as_str(), &permission_bridge)?;
                }
            }
        }
        Err(FetchError::TooManyRedirects)
    }
}

#[cfg(feature = "sandbox")]
fn fetch_permission_key(url: &Url, addresses: &[SocketAddr]) -> String {
    let destinations = if addresses.is_empty() {
        "via-proxy".to_owned()
    } else {
        addresses
            .iter()
            .map(SocketAddr::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    format!("{} destinations=[{destinations}]", url.as_str())
}

#[cfg(feature = "sandbox")]
#[cfg(test)]
impl<'js> IntoJs<'js> for FetchResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("status", self.status)?;
        object.set("text", self.text)?;
        Ok(object.into())
    }
}

#[cfg(all(feature = "sandbox", test))]
impl FetchRequest {
    #[cfg(test)]
    fn from_options(options: Option<&Object<'_>>) -> Result<Self, FetchError> {
        let Some(options) = options else {
            return Ok(Self::get());
        };
        for key in options.keys::<String>() {
            let key = key.map_err(|error| FetchError::InvalidOptions(error.to_string()))?;
            if !matches!(key.as_str(), "method" | "headers" | "body") {
                return Err(FetchError::InvalidOptions(format!(
                    "unsupported field '{key}'"
                )));
            }
        }

        let method = options
            .get::<_, Option<String>>("method")
            .map_err(|error| FetchError::InvalidOptions(error.to_string()))?
            .unwrap_or_else(|| "GET".to_string())
            .to_ascii_uppercase();
        let method = match method.as_str() {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            _ => {
                return Err(FetchError::InvalidOptions(
                    "method must be GET or POST".to_string(),
                ));
            }
        };

        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(object) = options
            .get::<_, Option<Object<'_>>>("headers")
            .map_err(|error| FetchError::InvalidOptions(error.to_string()))?
        {
            for property in object.props::<String, String>() {
                let (name, value) =
                    property.map_err(|error| FetchError::InvalidOptions(error.to_string()))?;
                let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| FetchError::InvalidOptions("invalid header name".to_string()))?;
                if is_forbidden_fetch_header(&name) {
                    return Err(FetchError::InvalidOptions(format!(
                        "header '{}' is controlled by the host",
                        name.as_str()
                    )));
                }
                let value = reqwest::header::HeaderValue::from_str(&value)
                    .map_err(|_| FetchError::InvalidOptions("invalid header value".to_string()))?;
                headers.append(name, value);
            }
        }

        let body = options
            .get::<_, Option<String>>("body")
            .map_err(|error| FetchError::InvalidOptions(error.to_string()))?
            .map(String::into_bytes);
        if method == reqwest::Method::GET && body.is_some() {
            return Err(FetchError::InvalidOptions(
                "GET requests cannot have a body".to_string(),
            ));
        }
        validate_header_limits(
            &headers,
            FETCH_REQUEST_HEADER_MAX_COUNT,
            FETCH_REQUEST_HEADER_MAX_BYTES,
            FetchError::RequestHeadersTooLarge,
        )?;
        if body
            .as_ref()
            .is_some_and(|body| body.len() > FETCH_REQUEST_BODY_MAX_BYTES)
        {
            return Err(FetchError::RequestBodyTooLarge);
        }

        Ok(Self {
            method,
            headers,
            body,
            accept: None,
            direct: false,
        })
    }
}

#[cfg(test)]
fn service_host_error(tool: &'static str, error: EffectServiceError) -> rquickjs::Error {
    let access = match tool {
        "js/read_file" | "js/read_files" => Some("read"),
        "js/write_file" => Some("write"),
        _ => None,
    };
    if let Some(access) = access {
        let reason = match error {
            EffectServiceError::FileNoConfiguredRoots => {
                Some("no roots are configured; unrestricted access requires an explicit opt-in")
            }
            EffectServiceError::FileInvalidConfiguration => {
                Some("the configured roots are invalid or ambiguous")
            }
            EffectServiceError::FileOutsideConfiguredRoots => {
                Some("the resolved target is outside the configured roots")
            }
            _ => None,
        };
        if let Some(reason) = reason {
            return rquickjs::Error::new_from_js_message(
                "file policy",
                tool,
                format!("JS file {access} denied: {reason}"),
            );
        }
    }
    rquickjs::Error::new_from_js_message("parent effect service", tool, error.to_string())
}

fn file_policy_service_error(reason: AllowPolicyReason) -> EffectServiceError {
    match reason {
        AllowPolicyReason::NoConfiguredRoots(_) => EffectServiceError::FileNoConfiguredRoots,
        AllowPolicyReason::InvalidConfiguration(_) => EffectServiceError::FileInvalidConfiguration,
        AllowPolicyReason::ProtectedGitAuthority => EffectServiceError::FileOutsideConfiguredRoots,
        AllowPolicyReason::OutsideConfiguredRoots(_) => {
            EffectServiceError::FileOutsideConfiguredRoots
        }
        AllowPolicyReason::InvalidTarget(_) => EffectServiceError::InvalidTarget,
        AllowPolicyReason::AmbiguousSymlink(_) => EffectServiceError::FinalSymlink,
    }
}

fn permission_service_error(error: PermissionBridgeError) -> EffectServiceError {
    match error {
        PermissionBridgeError::Denied(crate::extras::js::types::PermissionDenial::Policy(
            reason,
        )) if reason.contains("Doom loop: repeated identical tool call") => {
            EffectServiceError::DoomLoopDenied
        }
        PermissionBridgeError::Denied(_) => EffectServiceError::PermissionDenied,
        PermissionBridgeError::TimedOut => EffectServiceError::PermissionTimedOut,
        PermissionBridgeError::Cancelled => EffectServiceError::Cancelled,
        PermissionBridgeError::InvalidRequest(_)
        | PermissionBridgeError::RequestChannelClosed
        | PermissionBridgeError::ResponseChannelClosed
        | PermissionBridgeError::BackendFailure(_)
        | PermissionBridgeError::RejectedResponse(_) => EffectServiceError::BackendFailure,
    }
}

#[cfg(test)]
fn timeout_error(tool: &'static str) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("host call", tool, "execution timed out")
}

#[cfg(test)]
async fn timeout_host_call<T>(
    tool: &'static str,
    duration: Duration,
    call: impl Future<Output = rquickjs::Result<T>>,
) -> rquickjs::Result<T> {
    timeout(duration, call)
        .await
        .map_err(|_| timeout_error(tool))?
}

struct ResolvedReadTarget {
    path: PathBuf,
    identity: crate::fs::CheckedMetadata,
}

#[derive(Clone, Copy)]
enum WriteMode {
    Create,
    Replace,
}

struct ResolvedWriteTarget {
    path: PathBuf,
    /// Identity of the directory the file is created in, or, while `pending_dirs` is
    /// non-empty, of the canonical existing ancestor the missing directories hang from.
    parent_identity: crate::fs::CheckedMetadata,
    mode: WriteMode,
    /// Missing directory names between that ancestor and the file's parent, outermost first.
    /// They are created only at execution, after the permission decision on the final path.
    pending_dirs: Vec<std::ffi::OsString>,
}

impl ResolvedWriteTarget {
    /// The existing directory the target is anchored to.
    fn anchor(&self) -> Option<&Path> {
        self.path.ancestors().nth(1 + self.pending_dirs.len())
    }

    /// Creates the missing parent directories one component at a time (never following a
    /// symlink) and returns the target anchored to its real parent.
    async fn materialize_parents(mut self) -> Result<Self, EffectServiceError> {
        if self.pending_dirs.is_empty() {
            return Ok(self);
        }
        let anchor = self.anchor().ok_or(EffectServiceError::InvalidTarget)?;
        let current = crate::fs::stable_path_metadata(anchor)
            .await
            .map_err(file_path_error)?;
        crate::fs::ensure_same_file(anchor, &self.parent_identity, &current)
            .map_err(file_path_error)?;
        let mut directory = anchor.to_path_buf();
        for name in std::mem::take(&mut self.pending_dirs) {
            directory.push(name);
            match tokio::fs::create_dir(&directory).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(file_path_error(error)),
            }
            let metadata = tokio::fs::symlink_metadata(&directory)
                .await
                .map_err(file_path_error)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(EffectServiceError::InvalidTarget);
            }
        }
        self.parent_identity = crate::fs::stable_path_metadata(&directory)
            .await
            .map_err(file_path_error)?;
        Ok(self)
    }
}

fn absolute_lexical(base: &Path, path: &Path) -> PathBuf {
    crate::fs::absolute_lexical_from_base(base, path)
}

fn file_path_error(error: std::io::Error) -> EffectServiceError {
    if crate::fs::is_path_changed_error(&error) || crate::fs::is_stale_content_error(&error) {
        return EffectServiceError::TargetChanged;
    }
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            EffectServiceError::NotFound
        }
        std::io::ErrorKind::IsADirectory => EffectServiceError::IsDirectory,
        std::io::ErrorKind::InvalidInput => EffectServiceError::InvalidTarget,
        _ => EffectServiceError::BackendFailure,
    }
}

/// Where a JS file effect path resolves; see [`AllowConfig::effect_target`].
enum EffectTargetPath<'a> {
    /// Still relative after home expansion: resolved through the workspace
    /// capability as `relative`.
    Bound {
        workspace: &'a std::sync::Arc<crate::paths::WorkspaceBinding>,
        relative: PathBuf,
    },
    /// Absolute after home expansion, or no workspace is bound: the expanded
    /// path, resolved by the ambient path policy.
    Ambient(String),
}

fn permission_path(path: &Path) -> Result<String, EffectServiceError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or(EffectServiceError::InvalidTarget)
}

async fn resolve_read_target(
    base: &Path,
    path: &str,
) -> Result<ResolvedReadTarget, EffectServiceError> {
    let expanded = crate::fs::expand_tilde(path);
    let absolute = absolute_lexical(base, Path::new(&expanded));
    let canonical = tokio::fs::canonicalize(absolute)
        .await
        .map_err(file_path_error)?;
    permission_path(&canonical)?;
    let identity = crate::fs::stable_path_metadata(&canonical)
        .await
        .map_err(file_path_error)?;
    Ok(ResolvedReadTarget {
        path: canonical,
        identity,
    })
}

/// Text served to the script plus, when it is the complete current text, the fingerprint the
/// native `read` tool would record for it (see [`JsWriteGuard::record_full_read`]).
#[derive(Debug)]
struct ReadText {
    text: String,
    version: Option<ReadFingerprint>,
}

#[derive(Debug)]
struct ReadFingerprint {
    metadata: std::fs::Metadata,
    crc: u32,
}

/// Decodes what `read_file` serves: UTF-8 (a leading BOM is dropped) or BOM-marked UTF-16.
/// Any other byte sequence is `NotText` so the script is told what the file is instead of
/// getting a bare invalid target.
fn decode_effect_text(bytes: &[u8]) -> Result<String, EffectServiceError> {
    if let Some(decoded) = crate::agent::tools::text_encoding::decode_utf16_bom(bytes) {
        return decoded
            .map(|(text, _)| text)
            .map_err(|_| EffectServiceError::NotText);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| EffectServiceError::NotText)?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text).to_owned())
}

fn read_text_from_bytes(
    bytes: &[u8],
    metadata: std::fs::Metadata,
) -> Result<ReadText, EffectServiceError> {
    let text = decode_effect_text(bytes)?;
    // Only raw UTF-8 bytes can authorize an overwrite: a replacement of a UTF-16 file would
    // change its encoding, which the guard (like the native write tool) never allows blindly.
    let version = crate::agent::tools::write::full_text_fingerprint(bytes)
        .ok()
        .map(|(crc, _lines)| ReadFingerprint { metadata, crc });
    Ok(ReadText { text, version })
}

async fn read_approved_file(target: ResolvedReadTarget) -> Result<ReadText, EffectServiceError> {
    if !target.identity.is_file() {
        return Err(if target.identity.is_dir() {
            EffectServiceError::IsDirectory
        } else {
            EffectServiceError::InvalidTarget
        });
    }
    if target.identity.len() > READ_FILE_MAX_BYTES as u64 {
        return Err(EffectServiceError::OutputLimit);
    }
    let mut file = crate::fs::open_stable_file(&target.path)
        .await
        .map_err(file_path_error)?;
    let opened = crate::fs::checked_tokio_file_metadata(&file)
        .await
        .map_err(file_path_error)?;
    crate::fs::ensure_same_file(&target.path, &target.identity, &opened)
        .map_err(file_path_error)?;
    if !opened.is_file() {
        return Err(if opened.is_dir() {
            EffectServiceError::IsDirectory
        } else {
            EffectServiceError::InvalidTarget
        });
    }
    if opened.len() > READ_FILE_MAX_BYTES as u64 {
        return Err(EffectServiceError::OutputLimit);
    }

    let mut bytes = Vec::new();
    (&mut file)
        .take((READ_FILE_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(file_path_error)?;
    if bytes.len() > READ_FILE_MAX_BYTES {
        return Err(EffectServiceError::OutputLimit);
    }
    let metadata = file.metadata().await.map_err(file_path_error)?;
    read_text_from_bytes(&bytes, metadata)
}

/// Positions `file` at the start of its last `keep` lines by scanning backwards from EOF in
/// chunks. At most `READ_LINES_MAX_SCAN_BYTES` are examined, measured from the end; a tail whose
/// last `keep` lines are longer than that is `OutputLimit`, like a forward scan of that size.
/// A final newline terminates the last line and is not a separator, matching `read_lines_range`.
async fn seek_to_tail<F>(file: &mut F, keep: usize) -> Result<(), EffectServiceError>
where
    F: tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    const CHUNK: u64 = 64 * 1024;
    let len = file
        .seek(std::io::SeekFrom::End(0))
        .await
        .map_err(file_path_error)?;
    let mut start = 0u64;
    if keep > 0 {
        let mut position = len;
        let mut scanned = 0u64;
        let mut seen = 0usize;
        let mut buffer = vec![0u8; CHUNK as usize];
        'scan: while position > 0 {
            let size = position.min(CHUNK);
            position -= size;
            scanned += size;
            if scanned > READ_LINES_MAX_SCAN_BYTES {
                return Err(EffectServiceError::OutputLimit);
            }
            file.seek(std::io::SeekFrom::Start(position))
                .await
                .map_err(file_path_error)?;
            let chunk = &mut buffer[..size as usize];
            file.read_exact(chunk).await.map_err(file_path_error)?;
            for index in (0..chunk.len()).rev() {
                let absolute = position + index as u64;
                if chunk[index] == b'\n' && absolute + 1 != len {
                    seen += 1;
                    if seen == keep {
                        start = absolute + 1;
                        break 'scan;
                    }
                }
            }
        }
    }
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(file_path_error)?;
    Ok(())
}

/// Streams `count` lines starting at 1-based `from` (or the last `-from` lines when negative).
///
/// Bounded three ways: at most `READ_LINES_MAX_SCAN_BYTES` are scanned, each line is truncated
/// to `READ_LINES_MAX_LINE_BYTES`, and the returned text stops near `READ_FILE_MAX_BYTES`
/// (`eof` is then false so the caller can continue). A trailing `\r` is stripped and no phantom
/// empty line follows a final newline. Invalid UTF-8 is replaced rather than rejected.
async fn read_lines_range<R: tokio::io::AsyncBufRead + Unpin>(
    mut reader: R,
    from: i64,
    count: u32,
) -> Result<(Vec<String>, bool), EffectServiceError> {
    let count = count.min(READ_LINES_MAX_COUNT) as usize;
    let tail = from < 0;
    let keep = if tail {
        from.unsigned_abs() as usize
    } else {
        count
    }
    .min(count);
    let skip = if tail { 0 } else { (from - 1) as u64 };
    let mut out: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut out_bytes = 0usize;
    let mut line_no = 0u64;
    let mut scanned = 0u64;
    let mut current: Vec<u8> = Vec::new();
    let mut eof = false;
    let mut stopped = false;
    while !stopped {
        let chunk = reader.fill_buf().await.map_err(file_path_error)?;
        if chunk.is_empty() {
            eof = true;
            if current.is_empty() {
                break;
            }
        }
        let (take, complete) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (chunk.len(), false),
        };
        let room = READ_LINES_MAX_LINE_BYTES.saturating_sub(current.len());
        let end = if complete { take - 1 } else { take };
        current.extend_from_slice(&chunk[..end.min(room)]);
        reader.consume(take);
        scanned += take as u64;
        if scanned > READ_LINES_MAX_SCAN_BYTES {
            return Err(EffectServiceError::OutputLimit);
        }
        if !complete && !eof {
            continue;
        }
        line_no += 1;
        if current.last() == Some(&b'\r') {
            current.pop();
        }
        if line_no > skip {
            let text = String::from_utf8_lossy(&current).into_owned();
            out_bytes += text.len();
            out.push_back(text);
            if tail {
                while out.len() > keep || out_bytes > READ_FILE_MAX_BYTES {
                    out_bytes -= out.pop_front().map_or(0, |line| line.len());
                }
            } else if out.len() >= keep || out_bytes >= READ_FILE_MAX_BYTES {
                stopped = true;
            }
        }
        current.clear();
        if eof {
            break;
        }
    }
    if stopped && !eof {
        // Probe whether anything follows so `eof` is accurate when the range ends exactly there.
        eof = reader.fill_buf().await.map_err(file_path_error)?.is_empty();
    }
    Ok((out.into(), eof))
}

async fn resolve_write_target(
    base: &Path,
    path: &str,
) -> Result<ResolvedWriteTarget, EffectServiceError> {
    use std::path::Component;

    let expanded = crate::fs::expand_tilde(path);
    let absolute = absolute_lexical(base, Path::new(&expanded));
    let mut pending_dirs: Vec<std::ffi::OsString> = Vec::new();
    let (path, mode) = match tokio::fs::symlink_metadata(&absolute).await {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(EffectServiceError::FinalSymlink);
            }
            if !metadata.is_file() {
                return Err(if metadata.is_dir() {
                    EffectServiceError::IsDirectory
                } else {
                    EffectServiceError::InvalidTarget
                });
            }
            (
                tokio::fs::canonicalize(&absolute)
                    .await
                    .map_err(file_path_error)?,
                WriteMode::Replace,
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut ancestor = absolute.as_path();
            let mut missing = Vec::new();
            let canonical_parent = loop {
                match tokio::fs::canonicalize(ancestor).await {
                    Ok(canonical) => break canonical,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let name = ancestor
                            .file_name()
                            .ok_or(EffectServiceError::InvalidTarget)?;
                        missing.push(name.to_os_string());
                        ancestor = ancestor.parent().ok_or(EffectServiceError::InvalidTarget)?;
                    }
                    Err(error) => return Err(file_path_error(error)),
                }
            };
            // Every missing component must be a plain name; the directories are created at
            // execution time under the anchor (`ResolvedWriteTarget::materialize_parents`).
            missing.reverse();
            if missing.iter().any(|name| {
                Path::new(name)
                    .components()
                    .any(|component| !matches!(component, Component::Normal(_)))
            }) {
                return Err(EffectServiceError::InvalidTarget);
            }
            let mut path = canonical_parent.clone();
            path.extend(&missing);
            missing.pop();
            pending_dirs = missing;
            (path, WriteMode::Create)
        }
        Err(error) => return Err(file_path_error(error)),
    };
    permission_path(&path)?;
    let parent = path
        .ancestors()
        .nth(1 + pending_dirs.len())
        .ok_or(EffectServiceError::InvalidTarget)?;
    let parent_identity = crate::fs::stable_path_metadata(parent)
        .await
        .map_err(file_path_error)?;
    if !parent_identity.is_dir() {
        return Err(EffectServiceError::InvalidTarget);
    }
    Ok(ResolvedWriteTarget {
        path,
        parent_identity,
        mode,
        pending_dirs,
    })
}

#[cfg(test)]
async fn write_approved_file(
    target: ResolvedWriteTarget,
    content: String,
) -> Result<(), EffectServiceError> {
    write_approved_file_cancellable(
        target,
        content,
        None,
        crate::fs::AtomicWriteCancellation::default(),
    )
    .await
}

/// `base` is the digest of the preimage a guarded overwrite was authorized
/// against: a replacement publishes only while the target still holds exactly
/// those bytes. `None` keeps the unguarded identity-only check.
async fn write_approved_file_cancellable(
    target: ResolvedWriteTarget,
    content: String,
    base: Option<crate::fs::ContentDigest>,
    cancellation: crate::fs::AtomicWriteCancellation,
) -> Result<(), EffectServiceError> {
    match target.mode {
        WriteMode::Create => {
            let target = target.materialize_parents().await?;
            crate::fs::atomic_create_resolved_checked_cancellable(
                target.path,
                content.as_bytes(),
                target.parent_identity,
                cancellation,
            )
            .await
        }
        WriteMode::Replace => match base {
            Some(base) => {
                crate::fs::atomic_write_resolved_expecting_cancellable(
                    &target.path,
                    content.as_bytes(),
                    target.parent_identity,
                    base,
                    cancellation,
                )
                .await
            }
            None => {
                crate::fs::atomic_write_resolved_checked_cancellable(
                    target.path,
                    content.as_bytes(),
                    target.parent_identity,
                    cancellation,
                )
                .await
            }
        },
    }
    .map_err(file_path_error)
}

/// Parent-side file service. Its public contract is independent of QuickJS;
/// the legacy worker closure below is only a value/error adapter.
#[derive(Clone)]
pub(crate) struct FileEffectService {
    permission_bridge: PermissionBridge,
    allow_config: AllowConfig,
    timeout: Duration,
    write_guard: Option<JsWriteGuard>,
}

/// Session state that puts `write_file` under the same overwrite rules as the
/// native `write` tool: replacing an existing file needs a complete current
/// read, the exact preimage is checkpointed for `/rewind`, and the mutation
/// diff is published. Absent (tests, evals), `write_file` keeps the bare
/// permission-and-atomic-replace behaviour.
#[derive(Clone)]
pub(crate) struct JsWriteGuard {
    pub(crate) tracker: crate::agent::tools::ReadTracker,
    pub(crate) diff_options: crate::agent::tools::mutation_diff::DiffOptions,
    pub(crate) permission: Option<crate::permission::checker::PermCheck>,
    pub(crate) max_text_file_size: u64,
    /// Diffs recorded by this invocation's writes, drained by the tool.
    pub(crate) diffs:
        std::sync::Arc<std::sync::Mutex<Vec<crate::agent::tools::mutation_diff::MutationDiff>>>,
}

impl JsWriteGuard {
    fn authorize_overwrite(
        &self,
        key: &str,
        metadata: &std::fs::Metadata,
        current: &[u8],
    ) -> Result<(), EffectServiceError> {
        // An existing file that is not UTF-8 text can never be authorized by any read; say so
        // instead of sending the script into a read loop.
        let (crc, lines) = crate::agent::tools::write::full_text_fingerprint(current)
            .map_err(|_| EffectServiceError::NotText)?;
        if self
            .tracker
            .permits_full_overwrite(key, metadata, crc, lines)
        {
            Ok(())
        } else {
            Err(EffectServiceError::OverwriteNotAuthorized)
        }
    }

    /// A script that read the complete current bytes through the parent broker is not
    /// replacing the file blindly, so the read counts as the one the native `read` tool
    /// records. The window `usize::MAX` lines never collides with a native read's repeat check.
    fn record_full_read(&self, key: &str, fingerprint: &ReadFingerprint) {
        self.tracker
            .record_read(key, 0, usize::MAX, &fingerprint.metadata, fingerprint.crc);
    }

    fn read_preimage(
        &self,
        file: &mut std::fs::File,
    ) -> Result<(std::fs::Metadata, Vec<u8>), EffectServiceError> {
        use std::io::Read;
        let metadata = file.metadata().map_err(file_path_error)?;
        if metadata.len() > self.max_text_file_size {
            return Err(EffectServiceError::OverwriteNotAuthorized);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(self.max_text_file_size.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(file_path_error)?;
        if bytes.len() as u64 > self.max_text_file_size {
            return Err(EffectServiceError::OverwriteNotAuthorized);
        }
        Ok((metadata, bytes))
    }

    fn record_diff(
        &self,
        key: &str,
        before: Option<&str>,
        content: &str,
        before_digest: Option<&crate::fs::ContentDigest>,
        after_digest: &crate::fs::ContentDigest,
    ) {
        let diff = crate::agent::tools::mutation_diff::MutationDiff::replacement_with_digests(
            key,
            before,
            content,
            self.diff_options,
            before_digest.map(|digest| digest.hex()),
            after_digest.hex(),
        );
        if let Some(diff) = diff {
            self.diffs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(diff);
        }
    }

    fn preimage_visible(&self, key: &str, contained: bool) -> bool {
        self.diff_options.max_lines > 0
            && crate::agent::tools::mutation_diff::preimage_allowed(
                &self.permission,
                key,
                contained,
            )
    }
}

enum PreparedReadEffect {
    Path(ResolvedReadTarget),
    Bound {
        relative: PathBuf,
        file: std::fs::File,
    },
}

enum PreparedWriteEffect {
    Path(ResolvedWriteTarget),
    BoundCreate {
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        relative: PathBuf,
    },
    BoundReplace {
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        relative: PathBuf,
        expected: crate::fs::CheckedMetadata,
    },
}

impl FileEffectService {
    pub(crate) fn new(
        permission_bridge: PermissionBridge,
        allow_config: AllowConfig,
        timeout: Duration,
    ) -> Self {
        Self {
            permission_bridge,
            allow_config,
            timeout,
            write_guard: None,
        }
    }

    pub(crate) fn with_write_guard(mut self, guard: Option<JsWriteGuard>) -> Self {
        self.write_guard = guard;
        self
    }

    #[cfg(test)]
    pub(crate) async fn read(
        &self,
        path: &str,
        cancellation: PermCancellation,
    ) -> Result<String, EffectServiceError> {
        let bridge = self.permission_bridge.for_host_call(cancellation);
        let prepared = self.authorize_read(path, bridge.clone()).await?;
        self.execute_read(prepared, bridge).await
    }

    #[cfg(test)]
    async fn authorize_read(
        &self,
        path: &str,
        bridge: PermissionBridge,
    ) -> Result<PreparedReadEffect, EffectServiceError> {
        let call = async {
            self.allow_config
                .workspace_binding()
                .map(|workspace| workspace.validate())
                .transpose()
                .map_err(|_| EffectServiceError::TargetChanged)?;
            let path = match self.allow_config.effect_target(path) {
                EffectTargetPath::Bound {
                    workspace,
                    relative,
                } => {
                    let file = workspace
                        .open_relative(&relative)
                        .map_err(file_path_error)?;
                    if let AuthorizationDecision::Denied(reason) =
                        self.allow_config.authorize_bound_read(&relative)
                    {
                        return Err(file_policy_service_error(reason));
                    }
                    let logical = workspace
                        .logical_relative_path(&relative)
                        .map_err(file_path_error)?;
                    let permission_path = permission_path(&logical)?;
                    bridge
                        .check_bound_path_async("js/read_file", &permission_path)
                        .await
                        .map_err(permission_service_error)?;
                    return Ok(PreparedReadEffect::Bound { relative, file });
                }
                EffectTargetPath::Ambient(path) => path,
            };
            let effect_base = self.allow_config.effect_base();
            let target = resolve_read_target(&effect_base, &path)
                .await
                .map_err(|error| {
                    self.allow_config
                        .mask_outside_roots(&effect_base, &path, error)
                })?;
            if let AuthorizationDecision::Denied(reason) =
                self.allow_config.authorize_read(&target.path)
            {
                return Err(file_policy_service_error(reason));
            }
            let permission_path = permission_path(&target.path)?;
            bridge
                .check_path_async("js/read_file", &permission_path)
                .await
                .map_err(permission_service_error)?;
            Ok(PreparedReadEffect::Path(target))
        };
        tokio::select! {
            result = timeout(self.timeout, call) => result.map_err(|_| EffectServiceError::TimedOut)?,
            _ = bridge.cancelled() => Err(EffectServiceError::Cancelled),
        }
    }

    async fn execute_read(
        &self,
        prepared: PreparedReadEffect,
        bridge: PermissionBridge,
    ) -> Result<String, EffectServiceError> {
        let call = async {
            let (key, read) = match prepared {
                PreparedReadEffect::Path(target) => {
                    let key = target.path.to_string_lossy().into_owned();
                    (Some(key), read_approved_file(target).await?)
                }
                PreparedReadEffect::Bound { relative, file } => {
                    let key = self
                        .allow_config
                        .workspace_binding()
                        .and_then(|workspace| bound_write_key(workspace, &relative).ok());
                    (key, read_capability_file(file).await?)
                }
            };
            if let (Some(guard), Some(key), Some(version)) = (&self.write_guard, key, &read.version)
            {
                guard.record_full_read(&key, version);
            }
            Ok(read.text)
        };
        tokio::select! {
            result = timeout(self.timeout, call) => result.map_err(|_| EffectServiceError::TimedOut)?,
            _ = bridge.cancelled() => Err(EffectServiceError::Cancelled),
        }
    }

    async fn execute_read_lines(
        &self,
        prepared: PreparedReadEffect,
        from: i64,
        count: u32,
        bridge: PermissionBridge,
    ) -> Result<(Vec<String>, bool), EffectServiceError> {
        let call = async {
            let file = match prepared {
                PreparedReadEffect::Path(target) => {
                    if !target.identity.is_file() {
                        return Err(if target.identity.is_dir() {
                            EffectServiceError::IsDirectory
                        } else {
                            EffectServiceError::InvalidTarget
                        });
                    }
                    let file = crate::fs::open_stable_file(&target.path)
                        .await
                        .map_err(file_path_error)?;
                    let opened = crate::fs::checked_tokio_file_metadata(&file)
                        .await
                        .map_err(file_path_error)?;
                    crate::fs::ensure_same_file(&target.path, &target.identity, &opened)
                        .map_err(file_path_error)?;
                    if !opened.is_file() {
                        return Err(EffectServiceError::InvalidTarget);
                    }
                    file
                }
                PreparedReadEffect::Bound { file, .. } => {
                    let metadata = file.metadata().map_err(file_path_error)?;
                    if !metadata.is_file() {
                        return Err(if metadata.is_dir() {
                            EffectServiceError::IsDirectory
                        } else {
                            EffectServiceError::InvalidTarget
                        });
                    }
                    tokio::fs::File::from_std(file)
                }
            };
            let mut file = file;
            if from < 0 {
                // Tail read: find where the last lines begin by scanning backwards from EOF, so a
                // multi-GB log costs only the bytes of its final lines.
                let keep =
                    (from.unsigned_abs() as usize).min(count.min(READ_LINES_MAX_COUNT) as usize);
                seek_to_tail(&mut file, keep).await?;
            }
            read_lines_range(tokio::io::BufReader::new(file), from, count).await
        };
        tokio::select! {
            result = timeout(self.timeout, call) => result.map_err(|_| EffectServiceError::TimedOut)?,
            _ = bridge.cancelled() => Err(EffectServiceError::Cancelled),
        }
    }

    #[cfg(test)]
    pub(crate) async fn write(
        &self,
        path: &str,
        content: String,
        cancellation: PermCancellation,
    ) -> Result<(), EffectServiceError> {
        if content.len() > WRITE_FILE_MAX_BYTES {
            return Err(EffectServiceError::BodyLimit);
        }
        let bridge = self.permission_bridge.for_host_call(cancellation);
        let prepared = self.authorize_write(path, bridge.clone()).await?;
        self.execute_write(prepared, content, bridge).await
    }

    #[cfg(test)]
    async fn authorize_write(
        &self,
        path: &str,
        bridge: PermissionBridge,
    ) -> Result<PreparedWriteEffect, EffectServiceError> {
        let call = async {
            self.allow_config
                .workspace_binding()
                .map(|workspace| workspace.validate())
                .transpose()
                .map_err(|_| EffectServiceError::TargetChanged)?;
            let (workspace, relative) = match self.allow_config.effect_target(path) {
                EffectTargetPath::Bound {
                    workspace,
                    relative,
                } => (workspace, relative),
                EffectTargetPath::Ambient(path) => {
                    let effect_base = self.allow_config.effect_base();
                    let target = resolve_write_target(&effect_base, &path).await?;
                    if let AuthorizationDecision::Denied(reason) =
                        self.allow_config.authorize_write(&target.path)
                    {
                        return Err(file_policy_service_error(reason));
                    }
                    let permission_path = permission_path(&target.path)?;
                    bridge
                        .check_path_async("js/write_file", &permission_path)
                        .await
                        .map_err(permission_service_error)?;
                    return Ok(PreparedWriteEffect::Path(target));
                }
            };
            {
                if let AuthorizationDecision::Denied(reason) =
                    self.allow_config.authorize_bound_write(&relative)
                {
                    return Err(file_policy_service_error(reason));
                }
                let logical = workspace
                    .logical_relative_path(&relative)
                    .map_err(file_path_error)?;
                let permission_path = permission_path(&logical)?;
                bridge
                    .check_bound_path_async("js/write_file", &permission_path)
                    .await
                    .map_err(permission_service_error)?;
                let workspace = workspace.clone();
                match workspace.open_relative(&relative) {
                    Ok(file) => Ok(PreparedWriteEffect::BoundReplace {
                        workspace,
                        relative,
                        expected: crate::fs::checked_file_metadata(&file)
                            .map_err(file_path_error)?,
                    }),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let parent = relative
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .unwrap_or_else(|| Path::new("."));
                        ensure_bound_create_parent(&workspace, &relative, parent)?;
                        Ok(PreparedWriteEffect::BoundCreate {
                            workspace,
                            relative,
                        })
                    }
                    Err(error) => Err(file_path_error(error)),
                }
            }
        };
        tokio::select! {
            result = timeout(self.timeout, call) => result.map_err(|_| EffectServiceError::TimedOut)?,
            _ = bridge.cancelled() => Err(EffectServiceError::Cancelled),
        }
    }

    async fn execute_write(
        &self,
        prepared: PreparedWriteEffect,
        content: String,
        bridge: PermissionBridge,
    ) -> Result<(), EffectServiceError> {
        let guard = self.write_guard.clone();
        match prepared {
            PreparedWriteEffect::Path(target) => {
                let write_cancellation = crate::fs::AtomicWriteCancellation::default();
                let signal = write_cancellation.clone();
                let call = async {
                    match &guard {
                        Some(guard) => {
                            write_guarded_path(guard, target, content, write_cancellation).await
                        }
                        None => {
                            write_approved_file_cancellable(
                                target,
                                content,
                                None,
                                write_cancellation,
                            )
                            .await
                        }
                    }
                };
                await_mutating_effect_with_interrupt(&bridge, self.timeout, call, move || {
                    signal.cancel()
                })
                .await
            }
            PreparedWriteEffect::BoundCreate {
                workspace,
                relative,
            } => {
                let call = async move {
                    let Some(guard) = guard else {
                        return workspace
                            .create_relative_atomic(&relative, content.as_bytes())
                            .map_err(file_path_error);
                    };
                    let key = bound_write_key(&workspace, &relative)?;
                    let mut checkpoint = crate::session::file_checkpoints::prepare(
                        &workspace, &relative, None, true,
                    )
                    .await;
                    workspace
                        .create_relative_atomic(&relative, content.as_bytes())
                        .map_err(file_path_error)?;
                    crate::session::file_checkpoints::published();
                    let after = crate::fs::ContentDigest::of(content.as_bytes());
                    if let Some(checkpoint) = &mut checkpoint {
                        checkpoint.committed(&after, content.len());
                    }
                    guard.tracker.untrack_read_path(&key);
                    guard.record_diff(&key, None, &content, None, &after);
                    Ok(())
                };
                await_mutating_effect(&bridge, self.timeout, call).await
            }
            PreparedWriteEffect::BoundReplace {
                workspace,
                relative,
                expected,
            } => {
                let call = async move {
                    let Some(guard) = guard else {
                        return workspace
                            .replace_relative_atomic(&relative, content.as_bytes(), &expected)
                            .map_err(file_path_error);
                    };
                    let key = bound_write_key(&workspace, &relative)?;
                    let mut existing = workspace
                        .open_relative(&relative)
                        .map_err(file_path_error)?;
                    let (metadata, current) = guard.read_preimage(&mut existing)?;
                    drop(existing);
                    guard.authorize_overwrite(&key, &metadata, &current)?;
                    let base = crate::fs::ContentDigest::of(&current);
                    let before =
                        String::from_utf8(current).map_err(|_| EffectServiceError::NotText)?;
                    let preimage_ok = crate::agent::tools::mutation_diff::preimage_allowed(
                        &guard.permission,
                        &key,
                        true,
                    );
                    let mut checkpoint = crate::session::file_checkpoints::prepare(
                        &workspace,
                        &relative,
                        Some(crate::session::file_checkpoints::Preimage::new(
                            std::sync::Arc::<[u8]>::from(before.as_bytes()),
                            &base,
                        )),
                        preimage_ok,
                    )
                    .await;
                    workspace
                        .replace_relative_atomic_expecting(
                            &relative,
                            content.as_bytes(),
                            &expected,
                            &base,
                        )
                        .map_err(file_path_error)?;
                    crate::session::file_checkpoints::published();
                    let after = crate::fs::ContentDigest::of(content.as_bytes());
                    if let Some(checkpoint) = &mut checkpoint {
                        checkpoint.committed(&after, content.len());
                    }
                    guard.tracker.untrack_read_path(&key);
                    if guard.preimage_visible(&key, true)
                        && before.len() <= crate::agent::tools::mutation_diff::MAX_INPUT_BYTES
                    {
                        guard.record_diff(&key, Some(&before), &content, Some(&base), &after);
                    }
                    Ok(())
                };
                await_mutating_effect(&bridge, self.timeout, call).await
            }
        }
    }
}

/// A bound create may name directories that do not exist yet: `create_relative_atomic` makes
/// them through the workspace capability, one no-follow component at a time, after permission.
/// Here only an existing parent must open; a missing one is acceptable unless a component on
/// the way is a symlink, which is refused rather than followed.
fn ensure_bound_create_parent(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    parent: &Path,
) -> Result<(), EffectServiceError> {
    match workspace.open_dir_relative(parent) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if workspace.symlink_component(relative).is_some() {
                Err(EffectServiceError::InvalidTarget)
            } else {
                Ok(())
            }
        }
        Err(error) => Err(file_path_error(error)),
    }
}

/// A `read_files` item failed: report the closed code with the item's position in the script's
/// own array. Cancellation and deadlines stay whole-call failures.
fn read_files_item_failure(
    error: EffectServiceError,
    index: u32,
) -> Result<EffectResult, HostEffectError> {
    let error = HostEffectError::from(error);
    match error {
        HostEffectError::InvocationCancelled
        | HostEffectError::EffectTimedOut
        | HostEffectError::AskTimedOut
        | HostEffectError::OutcomeUnknown => Err(error),
        _ => Ok(EffectResult::Error(
            crate::extras::js::protocol::EffectError {
                code: error.wire_code(),
                index: Some(index),
                reason: None,
            },
        )),
    }
}

fn bound_write_key(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
) -> Result<String, EffectServiceError> {
    workspace
        .logical_relative_path(relative)
        .map(|logical| logical.to_string_lossy().into_owned())
        .map_err(file_path_error)
}

// A task-local seam exercises the production caller's digest forwarding
// without timing races or hooks in the filesystem implementation.
#[cfg(test)]
tokio::task_local! {
    static GUARDED_WRITE_PREPUBLICATION: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>>;
}

/// Guarded ambient-path write: same read-before-overwrite rule and diff as the
/// native `write` tool. Targets outside the bound workspace cannot be
/// checkpointed, which `/rewind` reports as an uncaptured change.
async fn write_guarded_path(
    guard: &JsWriteGuard,
    target: ResolvedWriteTarget,
    content: String,
    cancellation: crate::fs::AtomicWriteCancellation,
) -> Result<(), EffectServiceError> {
    let key = target.path.to_string_lossy().into_owned();
    let mut before = None;
    let mut base = None;
    if matches!(target.mode, WriteMode::Replace) {
        let mut existing = crate::fs::open_stable_file(&target.path)
            .await
            .map_err(file_path_error)?
            .into_std()
            .await;
        let (metadata, current) = guard.read_preimage(&mut existing)?;
        guard.authorize_overwrite(&key, &metadata, &current)?;
        base = Some(crate::fs::ContentDigest::of(&current));
        before = Some(String::from_utf8(current).map_err(|_| EffectServiceError::NotText)?);
    }
    crate::session::file_checkpoints::skipped();
    let after = crate::fs::ContentDigest::of(content.as_bytes());
    let recorded = content.clone();
    #[cfg(test)]
    let _ = GUARDED_WRITE_PREPUBLICATION.try_with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    write_approved_file_cancellable(target, content, base, cancellation).await?;
    crate::session::file_checkpoints::published();
    guard.tracker.untrack_read_path(&key);
    let show_before = before.as_deref().filter(|text| {
        text.len() <= crate::agent::tools::mutation_diff::MAX_INPUT_BYTES
            && guard.preimage_visible(&key, false)
    });
    if before.is_none() || show_before.is_some() {
        guard.record_diff(&key, show_before, &recorded, base.as_ref(), &after);
    }
    Ok(())
}

async fn read_capability_file(file: std::fs::File) -> Result<ReadText, EffectServiceError> {
    let metadata = file.metadata().map_err(file_path_error)?;
    if !metadata.is_file() {
        return Err(if metadata.is_dir() {
            EffectServiceError::IsDirectory
        } else {
            EffectServiceError::InvalidTarget
        });
    }
    if metadata.len() > READ_FILE_MAX_BYTES as u64 {
        return Err(EffectServiceError::OutputLimit);
    }
    let mut file = tokio::fs::File::from_std(file);
    let mut bytes = Vec::new();
    (&mut file)
        .take((READ_FILE_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(file_path_error)?;
    if bytes.len() > READ_FILE_MAX_BYTES {
        return Err(EffectServiceError::OutputLimit);
    }
    let metadata = file.metadata().await.map_err(file_path_error)?;
    read_text_from_bytes(&bytes, metadata)
}

/// Waits for an operation whose first poll can cross a mutation boundary.
///
/// Cancellation before polling is an exact abort. Once the operation is dispatched, cancellation
/// or deadline cannot prove whether the mutation committed and must therefore reconcile as
/// `OutcomeUnknown`; the future is dropped so no independently-owned async task is leaked.
pub(crate) async fn await_mutating_effect<T>(
    cancellation: &PermissionBridge,
    duration: Duration,
    call: impl Future<Output = Result<T, EffectServiceError>>,
) -> Result<T, EffectServiceError> {
    await_mutating_effect_with_interrupt(cancellation, duration, call, || {}).await
}

const MUTATION_CANCELLATION_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

async fn await_mutating_effect_with_interrupt<T>(
    cancellation: &PermissionBridge,
    duration: Duration,
    call: impl Future<Output = Result<T, EffectServiceError>>,
    interrupt: impl Fn(),
) -> Result<T, EffectServiceError> {
    if cancellation.is_cancelled() {
        return Err(EffectServiceError::Cancelled);
    }
    tokio::pin!(call);
    enum MutationWait<T> {
        Completed(Result<T, EffectServiceError>),
        Interrupted,
    }
    let wait = tokio::select! {
        biased;
        _ = cancellation.cancelled() => MutationWait::Interrupted,
        result = timeout(duration, &mut call) => {
            match result {
                Ok(result) => MutationWait::Completed(result),
                Err(_) => MutationWait::Interrupted,
            }
        }
    };
    match wait {
        MutationWait::Completed(result) => result,
        MutationWait::Interrupted => {
            interrupt();
            // The actual filesystem implementation uses a blocking worker. Retain its future long
            // enough to clean its owned temporary file. If the writer already won its atomic
            // publication decision, the syscall may finish later under this truthful unknown
            // outcome; cancellation which won that decision prevents publication entirely.
            let _ = timeout(MUTATION_CANCELLATION_DRAIN_TIMEOUT, &mut call).await;
            Err(EffectServiceError::OutcomeUnknown)
        }
    }
}

#[cfg(test)]
pub(crate) fn make_read_file(
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    allow_config: AllowConfig,
) -> impl Fn(String) -> rquickjs::Result<String> {
    let service = FileEffectService::new(permission_bridge, allow_config, STEP_TIMEOUT);
    move |path: String| {
        runtime
            .block_on(service.read(&path, PermCancellation::new()))
            .map_err(|error| service_host_error("js/read_file", error))
    }
}

#[cfg(test)]
pub(crate) fn make_write_file(
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    allow_config: AllowConfig,
) -> impl Fn(String, String) -> rquickjs::Result<()> {
    let service = FileEffectService::new(permission_bridge, allow_config, STEP_TIMEOUT);
    move |path: String, content: String| {
        runtime
            .block_on(service.write(&path, content, PermCancellation::new()))
            .map_err(|error| service_host_error("js/write_file", error))
    }
}

#[cfg(feature = "sandbox")]
pub(crate) struct FetchEffectService {
    executor: Arc<FetchExecutor>,
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    timeout: Duration,
}

#[cfg(feature = "sandbox")]
impl FetchEffectService {
    pub(crate) fn new(
        permission_bridge: PermissionBridge,
        runtime: tokio::runtime::Handle,
        policy: FetchPolicy,
        timeout: Duration,
    ) -> Self {
        let resolver = Arc::new(RuntimeFetchResolver::new(runtime.clone()));
        let executor = Arc::new(FetchExecutor {
            policy,
            resolver,
            sender: Arc::new(BoundFetchSender),
            permission_bridge: permission_bridge.clone(),
        });
        Self {
            executor,
            permission_bridge,
            runtime,
            timeout,
        }
    }

    #[cfg(test)]
    pub(crate) async fn execute(
        &self,
        url: String,
        request: FetchRequest,
        cancellation: PermCancellation,
    ) -> Result<FetchResult, FetchError> {
        let control = Arc::new(FetchCallControl::new());
        let prepared = self
            .authorize(url, request, cancellation.clone(), control.clone())
            .await?;
        self.execute_prepared(prepared, cancellation).await
    }

    #[cfg(test)]
    async fn authorize(
        &self,
        url: String,
        request: FetchRequest,
        cancellation: PermCancellation,
        control: Arc<FetchCallControl>,
    ) -> Result<PreparedFetchEffect, FetchError> {
        if cancellation.is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        let deadline = Instant::now() + self.timeout;
        let mut cancel_on_drop = CancelFetchPrepareOnDrop::new(control.clone());
        let task_control = control.clone();
        let executor = self.executor.clone();
        let call = self
            .runtime
            .spawn_blocking(move || executor.prepare(&url, request, task_control, deadline));
        let bridge = self.permission_bridge.for_host_call(cancellation);
        let prepared = await_fetch_prepare(&bridge, self.timeout, call, control).await?;
        cancel_on_drop.disarm();
        Ok(prepared)
    }

    async fn authorize_normalized(
        &self,
        url: Url,
        request: FetchRequest,
        cancellation: PermCancellation,
        control: Arc<FetchCallControl>,
        deadline: Instant,
    ) -> Result<PreparedFetchEffect, FetchError> {
        if cancellation.is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        let mut cancel_on_drop = CancelFetchPrepareOnDrop::new(control.clone());
        let task_control = control.clone();
        let executor = self.executor.clone();
        let call = self.runtime.spawn_blocking(move || {
            executor.prepare_normalized(url, request, task_control, deadline)
        });
        let bridge = self.permission_bridge.for_host_call(cancellation);
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(FetchError::TimedOut)?
            .min(self.timeout);
        let prepared = await_fetch_prepare(&bridge, remaining, call, control).await?;
        cancel_on_drop.disarm();
        Ok(prepared)
    }

    async fn execute_prepared(
        &self,
        prepared: PreparedFetchEffect,
        cancellation: PermCancellation,
    ) -> Result<FetchResult, FetchError> {
        let control = prepared.control.clone();
        let remaining = prepared
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(FetchError::TimedOut)?
            .min(self.timeout);
        let executor = self.executor.clone();
        let call = self
            .runtime
            .spawn_blocking(move || executor.execute_prepared(prepared));
        let bridge = self.permission_bridge.for_host_call(cancellation);
        await_fetch_host_call(&bridge, remaining, call, control).await
    }
}

#[cfg(feature = "sandbox")]
async fn await_fetch_prepare(
    permission_bridge: &PermissionBridge,
    duration: Duration,
    mut call: tokio::task::JoinHandle<Result<PreparedFetchEffect, FetchError>>,
    control: Arc<FetchCallControl>,
) -> Result<PreparedFetchEffect, FetchError> {
    tokio::select! {
        result = timeout(duration, &mut call) => match result {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(FetchError::RequestFailed("fetch executor task failed".to_string())),
            Err(_) => Err(control.cancel(FetchError::TimedOut)),
        },
        _ = permission_bridge.cancelled() => Err(control.cancel(FetchError::Cancelled)),
    }
}

#[cfg(feature = "sandbox")]
fn fetch_service_error(error: &FetchError) -> EffectServiceError {
    match error {
        FetchError::InvalidUrl
        | FetchError::SchemeDenied
        | FetchError::EmbeddedCredentials
        | FetchError::FragmentDenied
        | FetchError::MissingHost
        | FetchError::InvalidHost
        | FetchError::MissingPort
        | FetchError::InvalidOptions(_)
        | FetchError::InvalidRedirect => EffectServiceError::InvalidTarget,
        FetchError::InvalidOrigin
        | FetchError::OriginDenied
        | FetchError::DestinationDenied
        | FetchError::TooManyDestinations
        | FetchError::CrossOriginRedirectDenied
        | FetchError::RedirectReplayDenied
        | FetchError::UnauditedRedirectDenied => EffectServiceError::TargetDenied,
        FetchError::Permission(error) => *error,
        FetchError::Cancelled => EffectServiceError::Cancelled,
        FetchError::TimedOut => EffectServiceError::TimedOut,
        FetchError::RequestHeadersTooLarge | FetchError::RequestBodyTooLarge => {
            EffectServiceError::BodyLimit
        }
        FetchError::ResponseHeadersTooLarge | FetchError::ResponseBodyTooLarge => {
            EffectServiceError::OutputLimit
        }
        FetchError::InvalidUtf8 => EffectServiceError::InvalidBody,
        FetchError::OutcomeUnknown => EffectServiceError::OutcomeUnknown,
        FetchError::DnsResolutionFailed => EffectServiceError::DnsFailed,
        FetchError::TooManyRedirects
        | FetchError::ClientBuild(_)
        | FetchError::ProxyUnusable(_)
        | FetchError::RequestFailed(_)
        | FetchError::UnsupportedContentEncoding => EffectServiceError::BackendFailure,
    }
}

#[cfg(all(feature = "sandbox", test))]
fn make_fetch_with_timeout(
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    executor: Arc<FetchExecutor>,
    duration: Duration,
) -> impl for<'js> Fn(String, Opt<Object<'js>>) -> rquickjs::Result<FetchResult> {
    make_fetch_with_timeout_observed(permission_bridge, runtime, executor, duration, None)
}

#[cfg(all(feature = "sandbox", test))]
fn make_fetch_with_timeout_observed(
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    executor: Arc<FetchExecutor>,
    duration: Duration,
    wait_pending: Option<Arc<tokio::sync::Notify>>,
) -> impl for<'js> Fn(String, Opt<Object<'js>>) -> rquickjs::Result<FetchResult> {
    move |url: String, options: Opt<Object<'_>>| {
        let request = FetchRequest::from_options(options.0.as_ref()).map_err(fetch_host_error)?;
        let executor = executor.clone();
        let control = Arc::new(FetchCallControl::new());
        let task_control = control.clone();
        let fetch = runtime
            .spawn_blocking(move || executor.execute_controlled(&url, &request, task_control));
        block_on_fetch_host_call(
            &runtime,
            &permission_bridge,
            duration,
            fetch,
            control,
            wait_pending.as_deref(),
        )
        .map_err(fetch_host_error)
    }
}

#[cfg(all(feature = "sandbox", test))]
fn fetch_host_error(error: FetchError) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("network policy", "js/fetch", error.to_string())
}

#[cfg(all(feature = "sandbox", test))]
fn block_on_fetch_host_call(
    runtime: &tokio::runtime::Handle,
    permission_bridge: &PermissionBridge,
    duration: Duration,
    call: tokio::task::JoinHandle<Result<FetchResult, FetchError>>,
    control: Arc<FetchCallControl>,
    wait_pending: Option<&tokio::sync::Notify>,
) -> Result<FetchResult, FetchError> {
    let mut wait = std::pin::pin!(await_fetch_host_call(
        permission_bridge,
        duration,
        call,
        control,
    ));
    runtime.block_on(std::future::poll_fn(|cx| {
        let result = std::future::Future::poll(wait.as_mut(), cx);
        if result.is_pending()
            && let Some(pending) = wait_pending
        {
            // The actual outer timeout has now been polled and registered.
            // Sender dispatch alone can run before this host thread polls it.
            pending.notify_one();
        }
        result
    }))
}

#[cfg(feature = "sandbox")]
async fn await_fetch_host_call(
    permission_bridge: &PermissionBridge,
    duration: Duration,
    mut call: tokio::task::JoinHandle<Result<FetchResult, FetchError>>,
    control: Arc<FetchCallControl>,
) -> Result<FetchResult, FetchError> {
    enum WaitOutcome {
        Completed(Result<Result<FetchResult, FetchError>, tokio::task::JoinError>),
        TimedOut,
        Cancelled,
    }

    let outcome = tokio::select! {
        result = timeout(duration, &mut call) => match result {
            Ok(result) => WaitOutcome::Completed(result),
            Err(_) => WaitOutcome::TimedOut,
        },
        _ = permission_bridge.cancelled() => WaitOutcome::Cancelled,
    };
    match outcome {
        WaitOutcome::Completed(Ok(Err(error @ (FetchError::Cancelled | FetchError::TimedOut)))) => {
            Err(control.cancel(error))
        }
        WaitOutcome::Completed(Ok(result)) => result,
        WaitOutcome::Completed(Err(_)) => Err(FetchError::RequestFailed(
            "fetch executor task failed".to_string(),
        )),
        WaitOutcome::TimedOut | WaitOutcome::Cancelled => {
            let before_dispatch = if matches!(outcome, WaitOutcome::TimedOut) {
                FetchError::TimedOut
            } else {
                FetchError::Cancelled
            };
            let error = control.cancel(before_dispatch);
            if timeout(FETCH_CANCELLATION_DRAIN_TIMEOUT, &mut call)
                .await
                .is_err()
            {
                tokio::spawn(async move {
                    let _ = call.await;
                });
            }
            Err(error)
        }
    }
}

#[cfg(test)]
pub(crate) fn make_spawn(
    sandbox: Sandbox,
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
) -> impl Fn(String, Vec<String>) -> rquickjs::Result<SpawnResult> {
    make_spawn_with_timeout(sandbox, permission_bridge, runtime, STEP_TIMEOUT)
}

#[cfg(all(feature = "skills", test))]
pub(crate) fn make_propose_skill(
    proposal_host: ProposalHost,
) -> impl for<'js> Fn(Object<'js>) -> rquickjs::Result<String> {
    let service = ProposalEffectService::new(proposal_host);
    move |object: Object<'_>| {
        // Shape and canonical validation run before the session attempt budget
        // is touched: a malformed draft is the model's mistake to fix, not a
        // spent proposal attempt.
        let proposal = JsProposal::from_object(&object).map_err(proposal_host_error)?;
        let prepared = service
            .authorize_reserved(proposal)
            .map_err(proposal_host_error)?;
        let result = service
            .execute_prepared(prepared)
            .map_err(proposal_host_error)?;
        serde_json::to_string(&serde_json::json!({
            "id": result.skill_id,
            "proposal_id": result.proposal_id,
            "status": result.status,
            "report_id": result.report_id,
        }))
        .map_err(|_| proposal_host_error(ProposalError::StoreUnavailable))
    }
}

#[cfg(all(feature = "skills", test))]
fn proposal_host_error(error: ProposalError) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("proposal", "js/propose_skill", error.to_string())
}

#[cfg(all(feature = "skills", test))]
pub(crate) fn register_proposal_global(
    ctx: &Context,
    proposal_host: Option<ProposalHost>,
) -> rquickjs::Result<()> {
    if let Some(proposal_host) = proposal_host {
        ctx.with(|ctx| {
            ctx.globals().set(
                "propose_skill",
                Func::from(make_propose_skill(proposal_host)),
            )
        })?;
    }
    Ok(())
}

pub(crate) const SPAWN_STDOUT_MAX_BYTES: usize = 1024 * 1024;
pub(crate) const SPAWN_STDERR_MAX_BYTES: usize = 1024 * 1024;
const SPAWN_COMBINED_MAX_BYTES: usize = 1536 * 1024;
/// Per-stream bound on the JSON-encoded size of a decoded spawn stream. Raw caps alone do not
/// bound the wire frame: serde_json escapes control bytes as six-byte `\u00XX` sequences, so
/// 1.5 MiB of NUL output would encode to ~9 MiB and exceed the 8 MiB worker frame limit after the
/// command already executed. Two streams at this bound plus the response envelope stay well
/// below [`crate::extras::js::protocol::MAX_FRAME_BYTES`]; ordinary text (at most 2x escaping at
/// the raw caps) is never cut by it.
const SPAWN_STREAM_ENCODED_MAX_BYTES: usize = 3 * 1024 * 1024;

/// Parent-side structured process service. Permission identity and execution
/// consume the same program/argument vector; no shell-like joining occurs.
#[derive(Clone)]
pub(crate) struct SpawnEffectService {
    sandbox: Sandbox,
    permission_bridge: PermissionBridge,
    timeout: Duration,
}

struct PreparedSpawnEffect {
    /// Program as requested; its basename names the sealed snapshot inside the sandbox.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    program: String,
    executable: SpawnExecutableIdentity,
    arguments: Vec<String>,
    target: PreparedSpawnTarget,
    /// Validated `spawn` options; part of the permission subject the grant was bound to.
    options: SpawnOptions,
}

enum PreparedSpawnTarget {
    #[cfg(unix)]
    OpenedPath(std::fs::File),
    #[cfg(target_os = "linux")]
    SealedSnapshot(SealedExecutableSnapshot),
    #[cfg(not(unix))]
    Path,
}

#[cfg(target_os = "linux")]
struct SealedExecutableSnapshot {
    // Rust drops fields in declaration order, so the test witness observes the
    // descriptor only after the owned file has actually closed.
    file: std::fs::File,
    #[cfg(test)]
    drop_witness: Option<SnapshotDropWitness>,
}

#[cfg(target_os = "linux")]
impl SealedExecutableSnapshot {
    fn new(file: std::fs::File) -> Self {
        Self {
            file,
            #[cfg(test)]
            drop_witness: None,
        }
    }

    #[cfg(test)]
    fn observe_drop(&mut self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.drop_witness = Some(SnapshotDropWitness(observed.clone()));
        observed
    }
}

#[cfg(target_os = "linux")]
impl std::ops::Deref for SealedExecutableSnapshot {
    type Target = std::fs::File;

    fn deref(&self) -> &Self::Target {
        &self.file
    }
}

#[cfg(all(target_os = "linux", test))]
struct SnapshotDropWitness(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(all(target_os = "linux", test))]
impl Drop for SnapshotDropWitness {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

impl PreparedSpawnEffect {
    async fn capture_async(
        program: String,
        arguments: Vec<String>,
        immutable_snapshot: bool,
        deadline: Instant,
        cancellation: PermCancellation,
    ) -> Result<Self, EffectServiceError> {
        run_executable_preparation(deadline, cancellation, move |control| {
            Self::capture_controlled(&program, arguments, immutable_snapshot, &control)
        })
        .await
        .map_err(executable_preparation_service_error)?
    }

    fn capture_controlled(
        program: &str,
        arguments: Vec<String>,
        immutable_snapshot: bool,
        control: &ExecutablePreparationControl,
    ) -> Result<Self, EffectServiceError> {
        control
            .checkpoint()
            .map_err(executable_preparation_service_error)?;
        // On Linux the sealed snapshot below reads and hashes the executable and supplies the
        // pinned digest, so identity resolution skips its own full read.
        #[cfg(target_os = "linux")]
        let executable = if immutable_snapshot {
            resolve_program_identity_unhashed_controlled(program, control)?
        } else {
            resolve_program_identity_controlled(program, control)?
        };
        #[cfg(not(target_os = "linux"))]
        let executable = resolve_program_identity_controlled(program, control)?;
        if immutable_snapshot {
            #[cfg(target_os = "linux")]
            {
                let mut source = std::fs::File::open(executable.canonical_path())
                    .map_err(|_| EffectServiceError::InvalidTarget)?;
                control
                    .checkpoint()
                    .map_err(executable_preparation_service_error)?;
                let opened = source
                    .metadata()
                    .map_err(|_| EffectServiceError::InvalidTarget)?;
                let current = std::fs::symlink_metadata(executable.canonical_path())
                    .map_err(|_| EffectServiceError::InvalidTarget)?;
                if !opened.is_file()
                    || !executable.matches_metadata(&opened)
                    || !executable.matches_metadata(&current)
                {
                    return Err(EffectServiceError::TargetChanged);
                }
                let (snapshot, content) = create_sealed_executable_snapshot(&mut source, control)?;
                let executable = executable.with_content(content);
                return Ok(Self {
                    program: program.to_string(),
                    executable,
                    arguments,
                    target: PreparedSpawnTarget::SealedSnapshot(SealedExecutableSnapshot::new(
                        snapshot,
                    )),
                    options: SpawnOptions::default(),
                });
            }
            #[cfg(not(target_os = "linux"))]
            {
                return Err(EffectServiceError::BackendFailure);
            }
        }
        #[cfg(unix)]
        let target = {
            let file = std::fs::File::open(executable.canonical_path())
                .map_err(|_| EffectServiceError::InvalidTarget)?;
            control
                .checkpoint()
                .map_err(executable_preparation_service_error)?;
            let opened = file
                .metadata()
                .map_err(|_| EffectServiceError::InvalidTarget)?;
            let current = std::fs::symlink_metadata(executable.canonical_path())
                .map_err(|_| EffectServiceError::InvalidTarget)?;
            if !executable.matches_metadata(&opened)
                || !executable.matches_metadata(&current)
                || !opened.is_file()
            {
                return Err(EffectServiceError::TargetChanged);
            }
            PreparedSpawnTarget::OpenedPath(file)
        };
        #[cfg(not(unix))]
        let target = PreparedSpawnTarget::Path;
        Ok(Self {
            program: program.to_string(),
            executable,
            arguments,
            target,
            options: SpawnOptions::default(),
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    fn capture(
        program: &str,
        arguments: Vec<String>,
        immutable_snapshot: bool,
    ) -> Result<Self, EffectServiceError> {
        let control =
            ExecutablePreparationControl::new_for_test(Instant::now() + Duration::from_secs(30));
        Self::capture_controlled(program, arguments, immutable_snapshot, &control)
    }

    fn revalidate(&self) -> Result<(), EffectServiceError> {
        #[cfg(target_os = "linux")]
        if let PreparedSpawnTarget::SealedSnapshot(snapshot) = &self.target {
            return verify_executable_snapshot_seals(snapshot);
        }
        #[cfg(unix)]
        let current = std::fs::symlink_metadata(self.executable.canonical_path())
            .map_err(|_| EffectServiceError::TargetChanged)?;
        #[cfg(unix)]
        if !self.executable.matches_metadata(&current) {
            return Err(EffectServiceError::TargetChanged);
        }
        #[cfg(windows)]
        {
            let current = std::fs::File::open(self.executable.canonical_path())
                .map_err(|_| EffectServiceError::TargetChanged)?;
            if !self.executable.matches_file(&current) {
                return Err(EffectServiceError::TargetChanged);
            }
        }
        #[cfg(unix)]
        {
            #[cfg(target_os = "linux")]
            let file = match &self.target {
                PreparedSpawnTarget::OpenedPath(file) => file,
                PreparedSpawnTarget::SealedSnapshot(_) => {
                    return Err(EffectServiceError::TargetChanged);
                }
            };
            #[cfg(not(target_os = "linux"))]
            let PreparedSpawnTarget::OpenedPath(file) = &self.target;
            let opened = file
                .metadata()
                .map_err(|_| EffectServiceError::TargetChanged)?;
            if !self.executable.matches_metadata(&opened) {
                return Err(EffectServiceError::TargetChanged);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn create_sealed_executable_snapshot(
    source: &mut std::fs::File,
    control: &ExecutablePreparationControl,
) -> Result<(std::fs::File, crate::extras::js::broker::ExecutableContent), EffectServiceError> {
    create_sealed_executable_snapshot_named(source, control, c"mini-agent-spawn")
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn create_sealed_executable_snapshot_named(
    source: &mut std::fs::File,
    control: &ExecutablePreparationControl,
    name: &std::ffi::CStr,
) -> Result<(std::fs::File, crate::extras::js::broker::ExecutableContent), EffectServiceError> {
    use std::os::fd::FromRawFd;

    // SAFETY: `memfd_create` receives a live NUL-terminated name. On success this function
    // immediately assumes ownership of the returned descriptor through `File`.
    let raw_fd =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if raw_fd < 0 {
        return Err(EffectServiceError::BackendFailure);
    }
    // SAFETY: `raw_fd` is a newly-created owned descriptor and is transferred exactly once.
    let mut snapshot = unsafe { std::fs::File::from_raw_fd(raw_fd) };
    let content =
        copy_and_hash_executable_controlled(source, &mut snapshot, control).map_err(|error| {
            match error {
                ExecutableCopyError::Read => EffectServiceError::TargetChanged,
                ExecutableCopyError::Write => EffectServiceError::BackendFailure,
                ExecutableCopyError::TooLarge => EffectServiceError::OutputLimit,
                ExecutableCopyError::Cancelled => EffectServiceError::Cancelled,
                ExecutableCopyError::TimedOut => EffectServiceError::TimedOut,
            }
        })?;
    snapshot
        .seek(SeekFrom::Start(0))
        .map_err(|_| EffectServiceError::BackendFailure)?;
    let required = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: `fcntl` operates on the owned memfd and uses the documented sealing commands.
    if unsafe { libc::fcntl(raw_fd, libc::F_ADD_SEALS, required) } < 0 {
        return Err(EffectServiceError::BackendFailure);
    }
    verify_executable_snapshot_seals(&snapshot)?;
    Ok((snapshot, content))
}

fn executable_preparation_service_error(
    error: ExecutablePreparationWaitError,
) -> EffectServiceError {
    match error {
        ExecutablePreparationWaitError::Cancelled => EffectServiceError::Cancelled,
        ExecutablePreparationWaitError::TimedOut => EffectServiceError::TimedOut,
        ExecutablePreparationWaitError::WorkerFailed => EffectServiceError::BackendFailure,
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn verify_executable_snapshot_seals(snapshot: &std::fs::File) -> Result<(), EffectServiceError> {
    use std::os::fd::AsRawFd;

    let required = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: `fcntl(F_GET_SEALS)` only queries the owned descriptor.
    let seals = unsafe { libc::fcntl(snapshot.as_raw_fd(), libc::F_GET_SEALS) };
    if seals < 0 || seals & required != required {
        return Err(EffectServiceError::TargetChanged);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn provide_snapshot_fd(
    command: &mut SandboxCommand,
    snapshot: &std::fs::File,
) -> Result<(), EffectServiceError> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;

    const BWRAP_SNAPSHOT_FD: libc::c_int = 3;
    // Workspace setup installs fd 197 before this callback executes. The
    // sealed image itself may occupy that slot, so retain a non-reserved
    // duplicate now rather than copying whatever 197 holds after setup.
    let duplicate = unsafe { libc::fcntl(snapshot.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 200) };
    if duplicate < 0 {
        return Err(EffectServiceError::BackendFailure);
    }
    // SAFETY: fcntl returned one newly owned CLOEXEC descriptor.
    let source = unsafe { std::fs::File::from_raw_fd(duplicate) };
    // SAFETY: this callback uses only async-signal-safe dup2 between fork and
    // exec. The callback owns its exact sealed memfd duplicate until bwrap is spawned. fd 3 is an
    // input to bwrap's `--ro-bind-data`, not an inherited descriptor for the final process.
    unsafe {
        command.as_std_mut().pre_exec(move || {
            let source_fd = source.as_raw_fd();
            if libc::dup2(source_fd, BWRAP_SNAPSHOT_FD) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

/// Checks the shape and bounds of the `spawn` options and applies the shell tool's environment
/// rules: no loader-injection names, no credential-looking names, bounded values. Authority over
/// `cwd` (it must resolve inside the workspace) is checked by [`SpawnEffectService::validate_options`].
fn validate_spawn_options_shape(options: &SpawnOptions) -> Result<(), EffectServiceError> {
    if let Some(cwd) = &options.cwd
        && (cwd.is_empty() || cwd.contains('\0') || cwd.len() > EFFECT_PATH_MAX_BYTES)
    {
        return Err(EffectServiceError::InvalidTarget);
    }
    if options
        .stdin
        .as_ref()
        .is_some_and(|stdin| stdin.len() > SPAWN_STDIN_MAX_BYTES)
        || options
            .timeout_ms
            .is_some_and(|ms| ms == 0 || ms > SPAWN_TIMEOUT_MAX_MS)
    {
        return Err(EffectServiceError::InvalidTarget);
    }
    if options.env.len() > SPAWN_ENV_MAX_COUNT {
        return Err(EffectServiceError::InvalidTarget);
    }
    let mut policy = crate::sandbox::ShellEnvPolicy::default();
    let mut bytes = 0_usize;
    for variable in &options.env {
        bytes = bytes
            .saturating_add(variable.name.len())
            .saturating_add(variable.value.len());
        if bytes > SPAWN_ENV_MAX_BYTES
            || policy
                .set
                .insert(variable.name.clone(), variable.value.clone())
                .is_some()
        {
            return Err(EffectServiceError::InvalidTarget);
        }
    }
    policy
        .validate()
        .map_err(|_| EffectServiceError::InvalidTarget)
}

/// Closed signal name for a process that did not exit on its own.
#[cfg(unix)]
fn exit_signal_name(status: std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    let signal = status.signal()?;
    Some(
        match signal {
            1 => "SIGHUP",
            2 => "SIGINT",
            3 => "SIGQUIT",
            4 => "SIGILL",
            6 => "SIGABRT",
            8 => "SIGFPE",
            9 => "SIGKILL",
            11 => "SIGSEGV",
            13 => "SIGPIPE",
            14 => "SIGALRM",
            15 => "SIGTERM",
            _ => return Some(format!("SIG{signal}")),
        }
        .to_string(),
    )
}

#[cfg(not(unix))]
fn exit_signal_name(_status: std::process::ExitStatus) -> Option<String> {
    None
}

impl SpawnEffectService {
    /// Parent-side validation of `spawn` options beyond their shape.
    fn validate_options(&self, options: &SpawnOptions) -> Result<(), EffectServiceError> {
        validate_spawn_options_shape(options)?;
        // The AppContainer launcher takes neither a working directory, an environment nor stdin.
        #[cfg(windows)]
        if options.cwd.is_some() || !options.env.is_empty() || options.stdin.is_some() {
            return Err(EffectServiceError::InvalidTarget);
        }
        if let Some(cwd) = &options.cwd {
            self.sandbox
                .command_in_workdir(cwd, "true")
                .map_err(|_| EffectServiceError::InvalidTarget)?;
        }
        Ok(())
    }

    /// The sandbox that launches this call: the shared one, plus the validated model-supplied
    /// variables layered over any operator `shell-env`.
    #[cfg(unix)]
    fn launch_sandbox(&self, options: &SpawnOptions) -> Sandbox {
        if options.env.is_empty() {
            return self.sandbox.clone();
        }
        let mut policy = self.sandbox.shell_env_policy().clone();
        for variable in &options.env {
            policy
                .set
                .insert(variable.name.clone(), variable.value.clone());
        }
        self.sandbox.clone().with_shell_env(policy)
    }

    #[cfg(unix)]
    fn launch_script(&self, options: &SpawnOptions) -> Result<String, EffectServiceError> {
        const EXEC: &str = r#"exec "$0" "$@""#;
        match &options.cwd {
            Some(cwd) => self
                .sandbox
                .command_in_workdir(cwd, EXEC)
                .map_err(|_| EffectServiceError::InvalidTarget),
            None => Ok(EXEC.to_string()),
        }
    }

    pub(crate) fn new(
        sandbox: Sandbox,
        permission_bridge: PermissionBridge,
        timeout: Duration,
    ) -> Self {
        Self {
            // Brokered JS spawn never inherits the shell-only
            // `sandbox-network = "allow"` opt-in.
            sandbox: sandbox.with_network(crate::sandbox::SandboxNetwork::Deny),
            permission_bridge,
            timeout,
        }
    }

    #[cfg(test)]
    pub(crate) fn sandbox_network(&self) -> crate::sandbox::SandboxNetwork {
        self.sandbox.network()
    }

    #[cfg(test)]
    pub(crate) async fn execute(
        &self,
        program: &str,
        arguments: &[String],
        cancellation: PermCancellation,
    ) -> Result<SpawnResult, EffectServiceError> {
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(EffectServiceError::TimedOut)?;
        let preparation_cancellation = cancellation.clone();
        let bridge = self.permission_bridge.for_host_call(cancellation);
        let prepared = self
            .authorize(
                program,
                arguments,
                bridge.clone(),
                deadline,
                preparation_cancellation,
            )
            .await?;
        self.execute_prepared(prepared, bridge).await
    }

    #[cfg(test)]
    async fn authorize(
        &self,
        program: &str,
        arguments: &[String],
        bridge: PermissionBridge,
        deadline: Instant,
        cancellation: PermCancellation,
    ) -> Result<PreparedSpawnEffect, EffectServiceError> {
        if self.sandbox.policy() == SandboxPolicy::RequiredButUnavailable {
            return Err(EffectServiceError::BackendFailure);
        }
        #[cfg(feature = "hooks")]
        let (program, arguments) = {
            let gated = crate::extras::hooks::gate_brokered_pre_tool_use(
                "js_spawn",
                serde_json::json!({ "program": program, "arguments": arguments }),
            )
            .await
            .map_err(|reason| {
                tracing::warn!(reason, "hooks: js_spawn blocked by PreToolUse");
                EffectServiceError::PermissionDenied
            })?;
            let program = gated
                .get("program")
                .and_then(serde_json::Value::as_str)
                .ok_or(EffectServiceError::InvalidTarget)?
                .to_string();
            let arguments = gated
                .get("arguments")
                .and_then(serde_json::Value::as_array)
                .ok_or(EffectServiceError::InvalidTarget)?
                .iter()
                .map(|argument| {
                    argument
                        .as_str()
                        .map(ToOwned::to_owned)
                        .ok_or(EffectServiceError::InvalidTarget)
                })
                .collect::<Result<Vec<_>, _>>()?;
            (program, arguments)
        };
        #[cfg(not(feature = "hooks"))]
        let (program, arguments) = (program.to_string(), arguments.to_vec());
        if program.is_empty()
            || program.contains('\0')
            || arguments.iter().any(|arg| arg.contains('\0'))
            || (Path::new(&program).is_absolute() && !Path::new(&program).is_file())
        {
            return Err(EffectServiceError::InvalidTarget);
        }
        let subject = canonical_spawn_permission_subject(&program, &arguments)?;
        let policy_input = spawn_policy_input(&program, &arguments);
        bridge
            .check_structured_async("bash", &subject, policy_input)
            .await
            .map_err(permission_service_error)?;
        PreparedSpawnEffect::capture_async(
            program,
            arguments,
            self.sandbox.supports_immutable_executable_snapshot(),
            deadline,
            cancellation,
        )
        .await
    }

    #[cfg(not(any(unix, windows)))]
    async fn execute_prepared(
        &self,
        prepared: PreparedSpawnEffect,
        bridge: PermissionBridge,
    ) -> Result<SpawnResult, EffectServiceError> {
        prepared.revalidate()?;
        let _ = bridge;
        Err(EffectServiceError::BackendFailure)
    }

    #[cfg(any(unix, windows))]
    async fn execute_prepared(
        &self,
        prepared: PreparedSpawnEffect,
        bridge: PermissionBridge,
    ) -> Result<SpawnResult, EffectServiceError> {
        prepared.revalidate()?;
        // `wrap_command` stays the only launcher: `cwd` becomes the shell tool's validated
        // `workdir` prefix and `env` rides the sandbox's shell-environment layer, whose
        // injection and credential rules `validate_options` already applied.
        #[cfg(unix)]
        let launch_sandbox = self.launch_sandbox(&prepared.options);
        #[cfg(unix)]
        let launch_script = self.launch_script(&prepared.options)?;
        let stdin = prepared
            .options
            .stdin
            .as_ref()
            .map(|stdin| stdin.as_bytes().to_vec());
        let call_timeout = prepared.options.timeout_ms.map_or(self.timeout, |ms| {
            self.timeout.min(Duration::from_millis(u64::from(ms)))
        });

        #[cfg(windows)]
        let command = self
            .sandbox
            .wrap_direct_command(
                Path::new(prepared.executable.canonical_path()),
                &prepared.arguments,
            )
            .map_err(|_| EffectServiceError::BackendFailure)?;
        #[cfg(target_os = "linux")]
        let command = match &prepared.target {
            PreparedSpawnTarget::SealedSnapshot(snapshot) => {
                let mut command = self
                    .sandbox
                    .wrap_command_with_executable_snapshot(&prepared.program, &prepared.arguments)
                    .map_err(|_| EffectServiceError::BackendFailure)?;
                provide_snapshot_fd(&mut command, snapshot)?;
                command
            }
            PreparedSpawnTarget::OpenedPath(_) => {
                // This compatibility path is model-authored/direct only. Learned skills require
                // the sealed-snapshot branch and fail before permission/audit without it.
                let mut command = launch_sandbox
                    .wrap_command(&launch_script)
                    .map_err(|_| EffectServiceError::BackendFailure)?;
                command
                    .arg(prepared.executable.canonical_path())
                    .args(&prepared.arguments);
                command
            }
        };
        #[cfg(all(unix, not(target_os = "linux")))]
        let command = {
            // macOS has no fexecve/execveat equivalent and rejects exec through /dev/fd.
            // Learned-skill callers fail in `ensure_backend`; model-authored/direct callers keep
            // legacy availability with this immediately-preceding identity check and explicit
            // residual rename window between this check and exec.
            prepared.revalidate()?;
            let mut command = launch_sandbox
                .wrap_command(&launch_script)
                .map_err(|_| EffectServiceError::BackendFailure)?;
            command
                .arg(prepared.executable.canonical_path())
                .args(&prepared.arguments);
            command
        };
        let limits = CommandLimits {
            timeout: call_timeout,
            stdout_bytes: SPAWN_STDOUT_MAX_BYTES,
            stderr_bytes: SPAWN_STDERR_MAX_BYTES,
            combined_bytes: SPAWN_COMBINED_MAX_BYTES,
        };
        if bridge.is_cancelled() {
            return Err(EffectServiceError::Cancelled);
        }
        let process_cancellation = CommandCancellation::new();
        let mut execution = Box::pin(self.sandbox.output_built_command_with_limits_cancelled(
            command,
            limits,
            &process_cancellation,
            stdin,
        ));
        let output = tokio::select! {
            biased;
            _ = bridge.cancelled() => {
                process_cancellation.cancel();
                // The sandbox future resolves only after killing the complete process group and
                // reaping the direct child. Once startup began, filesystem/network effects from
                // that tree may already have happened, so cancellation is never reported as an
                // exact pre-effect abort.
                execution
                    .await
                    .map_err(|_| EffectServiceError::OutcomeUnknown)?;
                return Err(EffectServiceError::OutcomeUnknown);
            }
            result = &mut execution => result.map_err(|_| EffectServiceError::BackendFailure)?,
        };
        match output.status {
            CommandStatus::Cancelled => return Err(EffectServiceError::OutcomeUnknown),
            CommandStatus::Failed | CommandStatus::NotStarted => {
                return Err(EffectServiceError::BackendFailure);
            }
            CommandStatus::Completed
            | CommandStatus::TimedOut
            | CommandStatus::OutputLimitExceeded(_) => {}
        }
        let timed_out = output.status == CommandStatus::TimedOut;
        let stdout_truncated = matches!(
            output.status,
            CommandStatus::OutputLimitExceeded(CommandOutputLimit::Stdout)
                | CommandStatus::OutputLimitExceeded(CommandOutputLimit::Combined)
        );
        let stderr_truncated = matches!(
            output.status,
            CommandStatus::OutputLimitExceeded(CommandOutputLimit::Stderr)
                | CommandStatus::OutputLimitExceeded(CommandOutputLimit::Combined)
        );
        let (stdout, stdout_truncated) = bound_spawn_stream(&output.stdout, stdout_truncated);
        let (stderr, stderr_truncated) = bound_spawn_stream(&output.stderr, stderr_truncated);
        Ok(SpawnResult {
            stdout,
            stderr,
            code: output
                .exit_status
                .and_then(|status| status.code())
                .unwrap_or(-1),
            timed_out,
            stdout_truncated,
            stderr_truncated,
            signal: output.exit_status.and_then(exit_signal_name),
        })
    }
}

/// Decode captured process output without manufacturing U+FFFD when the byte cap splits an
/// otherwise-valid UTF-8 scalar at the end of the stream. Interior invalid bytes remain visibly
/// lossy, as before; only an incomplete trailing scalar caused by a reported truncation is dropped.
fn decode_spawn_stream(bytes: &[u8], truncated: bool) -> String {
    let visible = if truncated {
        &bytes[..complete_utf8_prefix_len(bytes)]
    } else {
        bytes
    };
    String::from_utf8_lossy(visible).into_owned()
}

/// Decode one captured stream and cut it at a character boundary so its JSON string encoding
/// never exceeds [`SPAWN_STREAM_ENCODED_MAX_BYTES`]. The returned flag is the byte-cap truncation
/// flag, additionally set when the escape-aware bound removed content.
fn bound_spawn_stream(bytes: &[u8], truncated: bool) -> (String, bool) {
    let mut text = decode_spawn_stream(bytes, truncated);
    // Two bytes for the enclosing quotes of the JSON string.
    let mut encoded = 2_usize;
    for (index, ch) in text.char_indices() {
        let next = encoded.saturating_add(json_escaped_char_len(ch));
        if next > SPAWN_STREAM_ENCODED_MAX_BYTES {
            text.truncate(index);
            return (text, true);
        }
        encoded = next;
    }
    (text, truncated)
}

/// Exact byte length serde_json emits for `ch` inside a JSON string.
const fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
        '\u{00}'..='\u{1f}' => 6,
        _ => ch.len_utf8(),
    }
}

fn complete_utf8_prefix_len(bytes: &[u8]) -> usize {
    let Some(mut lead) = bytes.len().checked_sub(1) else {
        return 0;
    };
    while lead > 0 && bytes[lead] & 0b1100_0000 == 0b1000_0000 {
        lead -= 1;
    }
    let width = match bytes[lead] {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 0,
    };
    let observed = bytes.len() - lead;
    if width > observed
        && bytes[lead + 1..]
            .iter()
            .all(|byte| byte & 0b1100_0000 == 0b1000_0000)
    {
        lead
    } else {
        bytes.len()
    }
}

enum DiscoveryAction {
    ListDir,
    Glob {
        matcher: Regex,
    },
    Grep {
        matcher: Regex,
        include: Option<(Regex, bool)>,
    },
}

impl DiscoveryAction {
    /// Permission tool name the discovery root is checked against.
    fn permission_tool(&self) -> &'static str {
        match self {
            Self::ListDir => "js/list_dir",
            Self::Glob { .. } => "js/glob",
            Self::Grep { .. } => "js/grep",
        }
    }
}

struct PreparedDiscoveryEffect {
    directory: BoundDirectory,
    relative: Option<PathBuf>,
    permission_path: PathBuf,
    output_base: PathBuf,
    action: DiscoveryAction,
}

fn compile_discovery_glob(pattern: &str) -> Result<Regex, HostEffectError> {
    if pattern.is_empty() || pattern.contains('\0') || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES {
        return Err(HostEffectError::InvalidTarget);
    }
    GrepTool::compile_include_glob(pattern)
        .map(|(matcher, _)| matcher)
        .map_err(|_| HostEffectError::InvalidTarget)
}

fn compile_discovery_grep(
    pattern: &str,
    options: &GrepOptions,
) -> Result<DiscoveryAction, HostEffectError> {
    if pattern.is_empty() || pattern.contains('\0') || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES {
        return Err(HostEffectError::InvalidTarget);
    }
    let matcher = RegexBuilder::new(pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|_| HostEffectError::InvalidTarget)?;
    let include = options
        .include
        .as_deref()
        .map(|pattern| {
            if pattern.is_empty()
                || pattern.contains('\0')
                || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES
            {
                return Err(HostEffectError::InvalidTarget);
            }
            GrepTool::compile_include_glob(pattern).map_err(|_| HostEffectError::InvalidTarget)
        })
        .transpose()?;
    Ok(DiscoveryAction::Grep { matcher, include })
}

/// Hide everything except the regular file `name` directly under the walk root
/// (directories are all hidden, so nothing below the root is visited).
fn only_file_filter(name: std::ffi::OsString) -> crate::agent::tools::find_files::PathFilter {
    std::sync::Arc::new(move |path: &Path, is_directory: bool| {
        is_directory || path.file_name() != Some(name.as_os_str())
    })
}

async fn prepare_discovery_root(
    file: &FileEffectService,
    path: &str,
    action: DiscoveryAction,
    include_ignored: bool,
    cancellation: PermCancellation,
) -> Result<(PreparedDiscoveryEffect, Option<String>), HostEffectError> {
    validate_effect_workspace(file, &cancellation).await?;
    let output_base = file.allow_config.effect_base();
    let tool = action.permission_tool();
    let expanded = match file.allow_config.effect_target(path) {
        EffectTargetPath::Bound {
            workspace,
            relative,
        } => {
            let logical = workspace
                .logical_relative_path(&relative)
                .map_err(file_path_error)?;
            let workspace_relative = workspace_relative_path(workspace.root(), &logical)?;
            let hidden = file
                .permission_bridge
                .walk_deny_filter(tool, Some(workspace.root()));
            let (root, walk_root, single_file) =
                match workspace.open_relative_directory_file(&relative) {
                    Ok(root) => (root, logical.clone(), None),
                    Err(error) => {
                        // mini-agent-6v01f: a grep `path` naming one regular file searches
                        // just that file. The same capability open `read_file` uses proves
                        // it is a regular file inside the workspace; the walk then runs over
                        // its capability-bound parent with every other entry hidden.
                        let name = match (&action, relative.file_name()) {
                            (DiscoveryAction::Grep { .. }, Some(name))
                                if workspace.open_regular_relative(&relative).is_ok() =>
                            {
                                name.to_owned()
                            }
                            _ => return Err(HostEffectError::from(file_path_error(error))),
                        };
                        let parent = relative.parent().unwrap_or(Path::new(""));
                        let root = workspace
                            .open_relative_directory_file(parent)
                            .map_err(file_path_error)?;
                        let parent_logical = workspace
                            .logical_relative_path(parent)
                            .map_err(file_path_error)?;
                        (root, parent_logical, Some(name))
                    }
                };
            // mini-agent-c1o7m: entries the tool's (and `read`'s) path deny
            // rules hide are skipped, and denied directories are pruned.
            let directory = BoundDirectory::from_file(&walk_root, root)
                .map_err(file_path_error)?
                .with_include_ignored(include_ignored)
                .with_hidden_filter(hidden);
            let directory = match single_file {
                Some(name) => directory.with_entry_filter(only_file_filter(name)),
                None => directory,
            };
            return Ok((
                PreparedDiscoveryEffect {
                    directory,
                    relative: Some(relative),
                    permission_path: logical,
                    output_base,
                    action,
                },
                workspace_relative,
            ));
        }
        EffectTargetPath::Ambient(expanded) => expanded,
    };

    let absolute = absolute_lexical(&output_base, Path::new(&expanded));
    let mask = |error| {
        file.allow_config
            .mask_outside_roots(&output_base, &expanded, error)
    };
    let canonical = tokio::select! {
        result = tokio::fs::canonicalize(absolute) => {
            result.map_err(|error| mask(file_path_error(error)))?
        }
        _ = cancellation.cancelled() => return Err(HostEffectError::InvocationCancelled),
    };
    let identity = tokio::select! {
        result = crate::fs::stable_path_metadata(&canonical) => {
            result.map_err(|error| mask(file_path_error(error)))?
        }
        _ = cancellation.cancelled() => return Err(HostEffectError::InvocationCancelled),
    };
    let hidden = file.permission_bridge.walk_deny_filter(tool, None);
    let (directory, single_file) = if identity.is_dir() {
        (
            BoundDirectory::open(&canonical, &identity).map_err(file_path_error)?,
            None,
        )
    } else if matches!(action, DiscoveryAction::Grep { .. }) && identity.is_file() {
        // mini-agent-6v01f: a single-file grep path; see the workspace-bound branch.
        let (Some(parent), Some(name)) = (canonical.parent(), canonical.file_name()) else {
            return Err(HostEffectError::InvalidTarget);
        };
        let parent_identity = tokio::select! {
            result = crate::fs::stable_path_metadata(parent) => result.map_err(file_path_error)?,
            _ = cancellation.cancelled() => return Err(HostEffectError::InvocationCancelled),
        };
        (
            BoundDirectory::open(parent, &parent_identity).map_err(file_path_error)?,
            Some(name.to_owned()),
        )
    } else {
        return Err(HostEffectError::InvalidTarget);
    };
    let directory = directory
        .with_include_ignored(include_ignored)
        .with_hidden_filter(hidden);
    let directory = match single_file {
        Some(name) => directory.with_entry_filter(only_file_filter(name)),
        None => directory,
    };
    let workspace_relative = workspace_relative_path(&output_base, &canonical)?;
    Ok((
        PreparedDiscoveryEffect {
            directory,
            relative: None,
            permission_path: canonical,
            output_base,
            action,
        },
        workspace_relative,
    ))
}

fn discovery_control_error(error: ExecutablePreparationWaitError) -> EffectServiceError {
    executable_preparation_service_error(error)
}

fn discovery_output_path(base: &Path, path: &Path) -> Result<String, EffectServiceError> {
    match workspace_relative_path(base, path).map_err(|_| EffectServiceError::InvalidTarget)? {
        Some(relative) => Ok(relative),
        None => permission_path(path),
    }
}

fn discovery_json_string_upper_bound(value: &str) -> usize {
    value.len().saturating_mul(6).saturating_add(2)
}

/// Length of `value`'s JSON encoding, counted without materializing it.
fn json_encoded_len<T: serde::Serialize>(value: &T) -> serde_json::Result<usize> {
    struct Counter(usize);

    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

/// Entries the walks of `directory` hid because of ignore rules; a closed count.
fn ignored_count(directory: &BoundDirectory) -> u32 {
    u32::try_from(directory.ignore_mode().pruned_count()).unwrap_or(u32::MAX)
}

fn execute_discovery(
    prepared: PreparedDiscoveryEffect,
    control: &ExecutablePreparationControl,
) -> Result<EffectResult, EffectServiceError> {
    control.checkpoint().map_err(discovery_control_error)?;
    match prepared.action {
        DiscoveryAction::ListDir => {
            let (entries, mut truncated) = prepared
                .directory
                .list_entries_bounded(DISCOVERY_MAX_RESULTS)
                .map_err(file_path_error)?;
            let mut result = Vec::with_capacity(entries.len());
            let mut bytes = 0_usize;
            for entry in entries {
                control.checkpoint().map_err(discovery_control_error)?;
                let Some(name) = entry.file_name.to_str().map(str::to_owned) else {
                    continue;
                };
                let next_bytes = discovery_json_string_upper_bound(&name).saturating_add(64);
                if bytes.saturating_add(next_bytes) > DISCOVERY_MAX_RESULT_BYTES {
                    truncated = true;
                    break;
                }
                bytes += next_bytes;
                result.push(DirectoryEntry {
                    name,
                    kind: if entry.is_symlink {
                        DirectoryEntryKind::Symlink
                    } else if entry.is_directory {
                        DirectoryEntryKind::Directory
                    } else {
                        DirectoryEntryKind::File
                    },
                    size: entry.size,
                });
            }
            result.sort_by(|left, right| left.name.cmp(&right.name));
            Ok(EffectResult::ListDir {
                entries: result,
                truncated,
                ignored: ignored_count(&prepared.directory),
            })
        }
        DiscoveryAction::Glob { matcher } => {
            let root = prepared.directory.approved_root().to_path_buf();
            let mut walker = prepared.directory.walker().map_err(file_path_error)?;
            let mut paths = Vec::with_capacity(64);
            let mut bytes = 0_usize;
            let mut visited = 0_usize;
            let mut truncated = false;
            for entry in &mut walker {
                control.checkpoint().map_err(discovery_control_error)?;
                visited += 1;
                if visited > DISCOVERY_MAX_VISITED_FILES {
                    truncated = true;
                    break;
                }
                let candidate = entry
                    .path
                    .strip_prefix(&root)
                    .unwrap_or(&entry.path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if !matcher.is_match(&candidate) {
                    continue;
                }
                let path = discovery_output_path(&prepared.output_base, &entry.path)?;
                let path_bytes = discovery_json_string_upper_bound(&path).saturating_add(8);
                if paths.len() == DISCOVERY_MAX_RESULTS
                    || bytes.saturating_add(path_bytes) > DISCOVERY_MAX_RESULT_BYTES
                {
                    truncated = true;
                    break;
                }
                bytes = bytes.saturating_add(path_bytes);
                paths.push(path);
            }
            paths.sort();
            drop(walker);
            Ok(EffectResult::Glob {
                paths,
                truncated,
                ignored: ignored_count(&prepared.directory),
            })
        }
        DiscoveryAction::Grep { matcher, include } => {
            let root = prepared.directory.approved_root().to_path_buf();
            let mut walker = prepared.directory.walker().map_err(file_path_error)?;
            let mut matches = Vec::with_capacity(64);
            let mut bytes = 0_usize;
            let mut visited = 0_usize;
            let mut truncated = false;
            let mut skipped = GrepSkipped::default();
            let mut stream_budget = crate::agent::tools::limits::current().search_max_bytes;
            'files: for entry in &mut walker {
                control.checkpoint().map_err(discovery_control_error)?;
                visited += 1;
                if visited > DISCOVERY_MAX_VISITED_FILES {
                    truncated = true;
                    break;
                }
                if let Some((include, path_aware)) = &include {
                    let candidate = if *path_aware {
                        entry
                            .path
                            .strip_prefix(&root)
                            .unwrap_or(&entry.path)
                            .to_string_lossy()
                            .replace('\\', "/")
                    } else {
                        entry.file_name.to_string_lossy().into_owned()
                    };
                    if !include.is_match(&candidate) {
                        continue;
                    }
                }
                if entry.metadata.len() > GREP_FILE_MAX_BYTES {
                    // Large text is streamed line by line, within one per-call byte budget
                    // shared with the native grep tool's `search_max_bytes`.
                    let path = discovery_output_path(&prepared.output_base, &entry.path)?;
                    match grep_stream_large_file(
                        entry.file,
                        &matcher,
                        &path,
                        &mut stream_budget,
                        &mut matches,
                        &mut bytes,
                        control,
                    )? {
                        GrepStreamOutcome::Searched { non_utf8 } => {
                            if non_utf8 {
                                skipped.non_utf8 = skipped.non_utf8.saturating_add(1);
                            }
                        }
                        GrepStreamOutcome::Utf16 => {
                            skipped.large = skipped.large.saturating_add(1);
                        }
                        GrepStreamOutcome::Binary => {
                            skipped.binary = skipped.binary.saturating_add(1);
                        }
                        GrepStreamOutcome::Unreadable => {
                            skipped.unreadable = skipped.unreadable.saturating_add(1);
                        }
                        GrepStreamOutcome::Truncated => {
                            truncated = true;
                            break 'files;
                        }
                    }
                    continue;
                }
                let capacity = usize::try_from(entry.metadata.len())
                    .unwrap_or(GREP_FILE_MAX_BYTES as usize)
                    .min(GREP_FILE_MAX_BYTES as usize);
                let mut data = Vec::with_capacity(capacity.saturating_add(1));
                if entry
                    .file
                    .take(GREP_FILE_MAX_BYTES.saturating_add(1))
                    .read_to_end(&mut data)
                    .is_err()
                {
                    skipped.unreadable = skipped.unreadable.saturating_add(1);
                    continue;
                }
                control.checkpoint().map_err(discovery_control_error)?;
                if data.len() as u64 > GREP_FILE_MAX_BYTES {
                    skipped.large = skipped.large.saturating_add(1);
                    continue;
                }
                if GrepTool::is_binary(&data) {
                    skipped.binary = skipped.binary.saturating_add(1);
                    continue;
                }
                // Decode lossily like the native grep tool: a Latin-1 or
                // Windows-1252 file is searched, with its invalid bytes
                // replaced, instead of silently contributing no matches.
                let content = String::from_utf8_lossy(&data);
                if matches!(content, std::borrow::Cow::Owned(_)) {
                    skipped.non_utf8 = skipped.non_utf8.saturating_add(1);
                }
                let path = discovery_output_path(&prepared.output_base, &entry.path)?;
                for (line_index, line) in content.lines().enumerate() {
                    let Some(found) = matcher.find(line) else {
                        continue;
                    };
                    let text = truncate_output_line(line, Some(found.range()));
                    let next_bytes = discovery_json_string_upper_bound(&path)
                        .saturating_add(discovery_json_string_upper_bound(&text))
                        .saturating_add(64);
                    if matches.len() == DISCOVERY_MAX_RESULTS
                        || bytes.saturating_add(next_bytes) > DISCOVERY_MAX_RESULT_BYTES
                    {
                        truncated = true;
                        break 'files;
                    }
                    bytes += next_bytes;
                    matches.push(GrepMatch {
                        path: path.clone(),
                        line: u64::try_from(line_index)
                            .unwrap_or(u64::MAX)
                            .saturating_add(1),
                        text,
                    });
                }
            }
            matches.sort_by(|left, right| {
                left.path
                    .cmp(&right.path)
                    .then_with(|| left.line.cmp(&right.line))
            });
            drop(walker);
            Ok(EffectResult::Grep {
                matches,
                truncated,
                skipped,
                ignored: ignored_count(&prepared.directory),
            })
        }
    }
}

enum GrepStreamOutcome {
    Searched {
        non_utf8: bool,
    },
    /// UTF-16 above the in-memory cap cannot be decoded without the whole file.
    Utf16,
    Binary,
    Unreadable,
    /// The result cap or the byte budget ended the search.
    Truncated,
}

/// Search a file above `GREP_FILE_MAX_BYTES` line by line with bounded memory (one line clipped
/// at `STREAM_MAX_LINE_BYTES`), charging bytes to `budget` and appending to `matches`.
fn grep_stream_large_file(
    mut file: std::fs::File,
    matcher: &regex::Regex,
    path: &str,
    budget: &mut u64,
    matches: &mut Vec<GrepMatch>,
    bytes: &mut usize,
    control: &ExecutablePreparationControl,
) -> Result<GrepStreamOutcome, EffectServiceError> {
    use std::io::Read as _;
    let mut sniff = Vec::with_capacity(8192);
    if (&mut file).take(8192).read_to_end(&mut sniff).is_err() {
        return Ok(GrepStreamOutcome::Unreadable);
    }
    *budget = budget.saturating_sub(sniff.len() as u64);
    if matches!(sniff.as_slice(), [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]) {
        return Ok(GrepStreamOutcome::Utf16);
    }
    if GrepTool::is_binary(&sniff) {
        return Ok(GrepStreamOutcome::Binary);
    }
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        std::io::Read::chain(std::io::Cursor::new(sniff), file),
    );
    let mut line = Vec::new();
    let mut line_number = 0_u64;
    let mut non_utf8 = false;
    loop {
        if line_number.is_multiple_of(4096) {
            control.checkpoint().map_err(discovery_control_error)?;
        }
        match crate::agent::tools::grep::read_capped_line(
            &mut reader,
            &mut line,
            crate::agent::tools::grep::STREAM_MAX_LINE_BYTES,
            budget,
        ) {
            Ok(crate::agent::tools::grep::LineRead::Eof) => break,
            Ok(crate::agent::tools::grep::LineRead::Partial) => {
                return Ok(GrepStreamOutcome::Truncated);
            }
            Ok(crate::agent::tools::grep::LineRead::Line) => {}
            Err(_) => return Ok(GrepStreamOutcome::Unreadable),
        }
        line_number += 1;
        let mut raw = line.as_slice();
        raw = raw.strip_suffix(b"\n").unwrap_or(raw);
        raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let text = String::from_utf8_lossy(raw);
        let Some(found) = matcher.find(&text) else {
            continue;
        };
        non_utf8 |= matches!(text, std::borrow::Cow::Owned(_));
        let shown = truncate_output_line(&text, Some(found.range()));
        let next_bytes = discovery_json_string_upper_bound(path)
            .saturating_add(discovery_json_string_upper_bound(&shown))
            .saturating_add(64);
        if matches.len() == DISCOVERY_MAX_RESULTS
            || bytes.saturating_add(next_bytes) > DISCOVERY_MAX_RESULT_BYTES
        {
            return Ok(GrepStreamOutcome::Truncated);
        }
        *bytes += next_bytes;
        matches.push(GrepMatch {
            path: path.to_string(),
            line: line_number,
            text: shown,
        });
    }
    Ok(GrepStreamOutcome::Searched { non_utf8 })
}

/// Concurrent items a batch effect runs at once.
pub(crate) const BATCH_PARALLELISM: usize = 4;

/// The brokered `call_tool` effect: dispatches one read-only tool through the agent's tool
/// server, bound late through a [`ToolBridge`].
pub(crate) struct CallToolEffectService {
    bridge: ToolBridge,
    timeout: Duration,
}

impl CallToolEffectService {
    pub(crate) fn new(bridge: ToolBridge, timeout: Duration) -> Self {
        Self { bridge, timeout }
    }

    /// `None` until the agent builder has bound the tool server.
    fn classify(&self, name: &str) -> Option<ToolAccess> {
        self.bridge.invoker().map(|invoker| invoker.classify(name))
    }

    async fn call(
        &self,
        name: &str,
        arguments_json: &str,
        cancellation: PermCancellation,
    ) -> Result<EffectResult, HostEffectError> {
        let invoker = self
            .bridge
            .invoker()
            .ok_or(HostEffectError::BackendFailure)?;
        // Re-check at execution: the registered set may have changed since validation.
        if invoker.classify(name) != ToolAccess::Allowed {
            return Err(HostEffectError::TargetDenied);
        }
        let outcome = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(HostEffectError::InvocationCancelled),
            result = timeout(self.timeout, invoker.invoke(name, arguments_json)) => {
                result.map_err(|_| HostEffectError::EffectTimedOut)?
            }
        };
        let (ok, text) = match outcome {
            Ok(text) => (true, text),
            Err(ToolInvokeFailure::Failed(message)) => (false, message),
            Err(ToolInvokeFailure::Retired) => return Err(HostEffectError::BackendFailure),
        };
        let (clipped, truncated) =
            crate::byte_text::clip_to_bytes(&text, CALL_TOOL_RESULT_MAX_BYTES);
        Ok(EffectResult::CallTool {
            ok,
            text: clipped.to_owned(),
            truncated,
        })
    }
}

/// Shape checks for a `call_tool` request, shared by the worker-facing validation.
fn validate_call_tool_request(name: &str, arguments_json: &str) -> Result<(), HostEffectError> {
    if name.is_empty()
        || name.len() > CALL_TOOL_NAME_MAX_BYTES
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
    {
        return Err(HostEffectError::InvalidTarget);
    }
    if arguments_json.len() > CALL_TOOL_ARGUMENTS_MAX_BYTES {
        return Err(HostEffectError::OutputLimit);
    }
    let Ok(serde_json::Value::Object(mut args)) = serde_json::from_str(arguments_json) else {
        return Err(HostEffectError::InvalidTarget);
    };
    // Leave ordinary argument errors to the tool and its hooks. The typed
    // tool checks again after any rewrite, before touching the job registry.
    if name == "job_status"
        && let Some(action) = args.remove("action")
        && let Ok(action) = serde_json::from_value::<crate::agent::tools::JobAction>(action)
        && !action.allowed_in_script()
    {
        return Err(HostEffectError::TargetDenied);
    }
    Ok(())
}

#[test]
fn call_tool_job_status_only_accepts_inspection() {
    for action in ["stop", "input"] {
        let args = serde_json::json!({"action":action}).to_string();
        assert_eq!(
            validate_call_tool_request("job_status", &args),
            Err(HostEffectError::TargetDenied)
        );
    }
    for args in [
        "{}",
        r#"{"action":"poll"}"#,
        r#"{"action":"wait"}"#,
        r#"{"action":"list"}"#,
    ] {
        assert_eq!(validate_call_tool_request("job_status", args), Ok(()));
    }
}

enum PreparedParentEffect {
    CallTool {
        name: String,
        arguments_json: String,
    },
    Read(PreparedReadEffect),
    ReadMany(Vec<PreparedReadEffect>),
    Discovery(PreparedDiscoveryEffect),
    Write {
        target: PreparedWriteEffect,
        content: String,
    },
    Result {
        json: String,
    },
    ScratchPut {
        key: String,
        json: String,
    },
    ScratchGet {
        key: String,
    },
    ScratchDelete {
        key: String,
    },
    ScratchKeys,
    Spawn(PreparedSpawnEffect),
    #[cfg(feature = "sandbox")]
    Fetch(PreparedFetchEffect),
    #[cfg(feature = "sandbox")]
    FetchPending {
        url: Url,
        request: FetchRequest,
        control: Arc<FetchCallControl>,
        deadline: Instant,
    },
    #[cfg(feature = "skills")]
    Proposal(PreparedProposalEffect),
}

/// Canonical text of the working directory and environment a spawn asked for; `None` when it set
/// neither. The audit only ever stores a keyed digest of it (mini-agent-nvnkx.328).
fn spawn_options_fingerprint(options: &SpawnOptions) -> Option<String> {
    if options.cwd.is_none() && options.env.is_empty() {
        return None;
    }
    let mut env: Vec<_> = options
        .env
        .iter()
        .map(|variable| (variable.name.as_str(), variable.value.as_str()))
        .collect();
    env.sort_unstable();
    let mut text = format!("cwd={}", options.cwd.as_deref().unwrap_or(""));
    for (name, value) in env {
        text.push('\0');
        text.push_str(name);
        text.push('=');
        text.push_str(value);
    }
    Some(text)
}

fn session_state_error(error: SessionStateError) -> HostEffectError {
    match error {
        SessionStateError::Invalid => HostEffectError::InvalidTarget,
        SessionStateError::TooLarge => HostEffectError::OutputLimit,
        SessionStateError::EntryLimit => HostEffectError::ScratchEntryLimit,
        SessionStateError::TotalBytesLimit => HostEffectError::ScratchByteLimit,
        SessionStateError::Unavailable => HostEffectError::BackendFailure,
    }
}

fn workspace_relative_path(base: &Path, target: &Path) -> Result<Option<String>, HostEffectError> {
    use std::path::Component;

    let Ok(relative) = target.strip_prefix(base) else {
        return Ok(None);
    };
    let mut components = Vec::new();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(HostEffectError::InvalidTarget);
        };
        let component = component
            .to_str()
            .ok_or(HostEffectError::InvalidTarget)?
            .nfc()
            .collect::<String>();
        if component.is_empty() {
            return Err(HostEffectError::InvalidTarget);
        }
        components.push(component);
    }
    if components.is_empty() {
        return Ok(None);
    }
    Ok(Some(components.join("/")))
}

/// Validates the retained workspace binding once for one effect, on the blocking pool so its
/// canonicalize/stat chain never stalls the executor (mini-agent-q3uvr). Bound-path opens after
/// this go through the retained capability descriptor, so one validation covers every item of a
/// multi-path effect.
async fn validate_effect_workspace(
    file: &FileEffectService,
    cancellation: &PermCancellation,
) -> Result<(), HostEffectError> {
    let Some(workspace) = file.allow_config.workspace_binding() else {
        return Ok(());
    };
    let workspace = workspace.clone();
    let validation = crate::agent::runner::spawn_blocking_scoped(move || workspace.validate());
    tokio::select! {
        result = validation => result
            .map_err(|_| HostEffectError::BackendFailure)?
            .map_err(|_| HostEffectError::from(EffectServiceError::TargetChanged)),
        _ = cancellation.cancelled() => Err(HostEffectError::InvocationCancelled),
    }
}

async fn prepare_parent_read(
    file: &FileEffectService,
    path: &str,
    cancellation: PermCancellation,
) -> Result<(PreparedReadEffect, Option<String>), HostEffectError> {
    let path = match file.allow_config.effect_target(path) {
        EffectTargetPath::Bound {
            workspace,
            relative,
        } => {
            let opened = workspace
                .open_relative(&relative)
                .map_err(file_path_error)?;
            let logical = workspace
                .logical_relative_path(&relative)
                .map_err(file_path_error)?;
            let workspace_relative = workspace_relative_path(workspace.root(), &logical)?;
            return Ok((
                PreparedReadEffect::Bound {
                    relative,
                    file: opened,
                },
                workspace_relative,
            ));
        }
        EffectTargetPath::Ambient(path) => path,
    };
    let effect_base = file.allow_config.effect_base();
    let target = tokio::select! {
        result = timeout(file.timeout, resolve_read_target(&effect_base, &path)) => {
            result.map_err(|_| HostEffectError::EffectTimedOut)?
                .map_err(|error| file.allow_config.mask_outside_roots(&effect_base, &path, error))
                .map_err(HostEffectError::from)?
        }
        _ = cancellation.cancelled() => {
            return Err(HostEffectError::InvocationCancelled);
        }
    };
    let workspace_relative = workspace_relative_path(&effect_base, &target.path)?;
    Ok((PreparedReadEffect::Path(target), workspace_relative))
}

/// Fails closed with `TargetChanged` unless `target.path` still names the file whose identity
/// was captured when it was resolved.
async fn ensure_read_target_unchanged(
    target: &ResolvedReadTarget,
) -> Result<(), EffectServiceError> {
    let current = crate::fs::stable_path_metadata(&target.path)
        .await
        .map_err(file_path_error)?;
    crate::fs::ensure_same_file(&target.path, &target.identity, &current).map_err(file_path_error)
}

/// Write counterpart of [`ensure_read_target_unchanged`]: the canonical parent directory must
/// still be the captured one and the final component must not have become a symlink.
async fn ensure_write_target_unchanged(
    target: &ResolvedWriteTarget,
) -> Result<(), EffectServiceError> {
    let parent = target.anchor().ok_or(EffectServiceError::InvalidTarget)?;
    let current = crate::fs::stable_path_metadata(parent)
        .await
        .map_err(file_path_error)?;
    crate::fs::ensure_same_file(parent, &target.parent_identity, &current)
        .map_err(file_path_error)?;
    match tokio::fs::symlink_metadata(&target.path).await {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(EffectServiceError::FinalSymlink),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(file_path_error(error)),
    }
}

async fn authorize_parent_read(
    file: &FileEffectService,
    target: &PreparedReadEffect,
    bridge: &PermissionBridge,
    tool: &str,
) -> Result<String, EffectServiceError> {
    match target {
        PreparedReadEffect::Path(target) => {
            // The path was canonicalized once in `resolve_read_target`. Re-prove that it is
            // still the same file (no-follow open + identity compare) instead of
            // canonicalizing it again; execution repeats the same identity check.
            ensure_read_target_unchanged(target).await?;
            if let AuthorizationDecision::Denied(reason) =
                file.allow_config.authorize_read_canonical(&target.path)
            {
                return Err(file_policy_service_error(reason));
            }
            let permission_path = permission_path(&target.path)?;
            bridge
                .check_path_async(tool, &permission_path)
                .await
                .map_err(permission_service_error)?;
            Ok(permission_path)
        }
        PreparedReadEffect::Bound { relative, .. } => {
            if let AuthorizationDecision::Denied(reason) =
                file.allow_config.authorize_bound_read(relative)
            {
                return Err(file_policy_service_error(reason));
            }
            let workspace = file
                .allow_config
                .workspace_binding()
                .ok_or(EffectServiceError::InvalidTarget)?;
            let logical = workspace
                .logical_relative_path(relative)
                .map_err(file_path_error)?;
            let permission_path = permission_path(&logical)?;
            bridge
                .check_bound_path_async(tool, &permission_path)
                .await
                .map_err(permission_service_error)?;
            Ok(permission_path)
        }
    }
}

/// Concrete implementation of the A11 parent effect seam. Authorization
/// stores a prepared, exact target; execution can only consume that target.
fn validate_effect_request_bounds(operation: &EffectOperation) -> Result<(), HostEffectError> {
    let path = match operation {
        EffectOperation::ReadFile { path }
        | EffectOperation::ReadLines { path, .. }
        | EffectOperation::ListDir { path, .. }
        | EffectOperation::Glob { path, .. }
        | EffectOperation::Grep { path, .. }
        | EffectOperation::WriteFile { path, .. } => Some(path),
        _ => None,
    };
    if path.is_some_and(|path| path.len() > EFFECT_PATH_MAX_BYTES) {
        return Err(HostEffectError::OutputLimit);
    }
    match operation {
        EffectOperation::Spawn {
            program, arguments, ..
        } if arguments.len() > SPAWN_ARGUMENT_MAX_COUNT
            || std::iter::once(program.len())
                .chain(arguments.iter().map(String::len))
                .try_fold(0_usize, usize::checked_add)
                .is_none_or(|bytes| bytes > SPAWN_ARGUMENTS_MAX_BYTES) =>
        {
            Err(HostEffectError::OutputLimit)
        }
        EffectOperation::Fetch { url, .. } if url.len() > FETCH_URL_MAX_BYTES => {
            Err(HostEffectError::OutputLimit)
        }
        _ => Ok(()),
    }
}

pub(crate) struct ParentHostEffectService {
    file: FileEffectService,
    spawn: SpawnEffectService,
    scratch: ScratchStore,
    call_tool: Option<CallToolEffectService>,
    #[cfg(feature = "sandbox")]
    fetch: Option<FetchEffectService>,
    #[cfg(feature = "skills")]
    proposal: Option<ProposalEffectService>,
    /// Target preparation produced by synchronous validation. This is kept separate from the
    /// authorization result so proposal canonicalization and target normalization can coexist.
    validated: Option<PreparedParentEffect>,
    authorized: Option<PreparedParentEffect>,
}

impl ParentHostEffectService {
    pub(crate) fn new(file: FileEffectService, spawn: SpawnEffectService) -> Self {
        Self {
            file,
            spawn,
            scratch: ScratchStore::default(),
            call_tool: None,
            #[cfg(feature = "sandbox")]
            fetch: None,
            #[cfg(feature = "skills")]
            proposal: None,
            validated: None,
            authorized: None,
        }
    }

    pub(crate) fn with_scratch_store(mut self, scratch: ScratchStore) -> Self {
        self.scratch = scratch;
        self
    }

    pub(crate) fn with_call_tool(mut self, service: CallToolEffectService) -> Self {
        self.call_tool = Some(service);
        self
    }

    #[cfg(feature = "sandbox")]
    pub(crate) fn with_fetch(mut self, fetch: FetchEffectService) -> Self {
        self.fetch = Some(fetch);
        self
    }

    #[cfg(feature = "skills")]
    pub(crate) fn with_proposal(mut self, proposal: ProposalEffectService) -> Self {
        self.proposal = Some(proposal);
        self
    }
}

/// The PreToolUse names and inputs a brokered effect is gated under, so a guard
/// written for the ordinary tool also sees the same action taken through a js
/// script: `writeFile` as `write`, `fetch` as `web_fetch`, and `spawn` as both
/// `js_spawn` and the canonical `bash` (mini-agent-nvnkx.335).
#[cfg(feature = "hooks")]
fn brokered_hook_gates(
    operation: &EffectOperation,
) -> Option<Vec<(std::borrow::Cow<'static, str>, serde_json::Value)>> {
    use std::borrow::Cow;
    match operation {
        EffectOperation::WriteFile { path, content } => Some(vec![(
            Cow::Borrowed("write"),
            serde_json::json!({ "path": path, "content": content }),
        )]),
        EffectOperation::Fetch { url, .. } => Some(vec![(
            Cow::Borrowed("web_fetch"),
            serde_json::json!({ "url": url }),
        )]),
        // `call_tool` is not gated here: it dispatches through the agent's tool server, whose
        // tools already run the PreToolUse/PostToolUse hooks exactly as for a model-issued call.
        EffectOperation::Spawn {
            program,
            arguments,
            options,
        } => {
            let mut js_spawn = serde_json::json!({ "program": program, "arguments": arguments });
            let command = if *options == SpawnOptions::default() {
                std::iter::once(program.as_str())
                    .chain(arguments.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                // The gates see what the options feed the program; hooks may deny, not rewrite.
                js_spawn["options"] = serde_json::json!({
                    "cwd": options.cwd,
                    "env": options.env.iter().map(|variable| variable.name.as_str()).collect::<Vec<_>>(),
                    "stdin": options.stdin,
                    "timeout_ms": options.timeout_ms,
                });
                spawn_policy_input_with(program, arguments, options)
            };
            Some(vec![
                (Cow::Borrowed("js_spawn"), js_spawn),
                (
                    Cow::Borrowed("bash"),
                    serde_json::json!({ "command": command }),
                ),
            ])
        }
        _ => None,
    }
}

/// Runs the PreToolUse gates of a brokered effect (see `brokered_hook_gates`).
/// The grant is bound to the original target, so a hook may deny but never
/// rewrite it.
#[cfg(feature = "hooks")]
async fn gate_brokered_effect_with_hooks(
    operation: &EffectOperation,
) -> Result<(), HostEffectError> {
    let Some(gates) = brokered_hook_gates(operation) else {
        return Ok(());
    };
    for (tool, original) in gates {
        let gated = crate::extras::hooks::gate_brokered_pre_tool_use(&tool, original.clone())
            .await
            .map_err(|reason| {
                tracing::warn!(reason, %tool, "hooks: brokered effect blocked by PreToolUse");
                HostEffectError::PermissionDenied
            })?;
        if gated != original {
            tracing::warn!(
                %tool,
                "hooks: brokered effect rewrite rejected because the grant is bound to the original target"
            );
            return Err(HostEffectError::InvalidTarget);
        }
    }
    Ok(())
}

/// Observation-only PostToolUse / PostToolUseFailure for a settled brokered
/// effect. The hooks see a bounded summary, never the effect's full output, and
/// cannot change what the script receives.
#[cfg(feature = "hooks")]
async fn dispatch_brokered_post_hooks(
    operation: &EffectOperation,
    result: &Result<EffectResult, HostEffectError>,
) {
    let Some(gates) = brokered_hook_gates(operation) else {
        return;
    };
    // `bash` is the canonical spawn name; the other effects have one entry.
    let (tool, input) = gates.into_iter().next_back().expect("one gate per effect");
    let outcome = match result {
        Ok(EffectResult::WriteFile) => Ok("file written".to_owned()),
        Ok(EffectResult::Fetch { status, body, .. }) => {
            Ok(format!("HTTP {status}, {} body bytes", body.len()))
        }
        Ok(EffectResult::Spawn {
            exit_code,
            timed_out,
            ..
        }) => Ok(format!("exit {exit_code}, timed out: {timed_out}")),
        Ok(_) => Ok("completed".to_owned()),
        Err(error) => Err(format!("brokered effect failed: {error:?}")),
    };
    crate::extras::hooks::dispatch_brokered_post_tool_use(&tool, input, outcome).await;
}

impl ParentHostEffectService {
    /// Runs one authorized, prepared effect. It only borrows the service immutably, so a batch
    /// can run several at once.
    async fn run_prepared(
        &self,
        prepared: PreparedParentEffect,
        operation: &EffectOperation,
        cancellation: PermCancellation,
    ) -> Result<EffectResult, HostEffectError> {
        match prepared {
            PreparedParentEffect::Read(target) => {
                let bridge = self.file.permission_bridge.for_host_call(cancellation);
                if let EffectOperation::ReadLines { from, count, .. } = operation {
                    let (lines, eof) = self
                        .file
                        .execute_read_lines(target, *from, *count, bridge)
                        .await
                        .map_err(HostEffectError::from)?;
                    return Ok(EffectResult::ReadLines { lines, eof });
                }
                let content = self
                    .file
                    .execute_read(target, bridge)
                    .await
                    .map_err(HostEffectError::from)?;
                Ok(EffectResult::ReadFile { content })
            }
            PreparedParentEffect::ReadMany(targets) => {
                let bridge = self.file.permission_bridge.for_host_call(cancellation);
                let mut contents = Vec::with_capacity(targets.len());
                let mut encoded_bytes = 2usize;
                for (index, target) in targets.into_iter().enumerate() {
                    let index = index as u32;
                    let content = match self.file.execute_read(target, bridge.clone()).await {
                        Ok(content) => content,
                        Err(error) => return read_files_item_failure(error, index),
                    };
                    let item_bytes =
                        json_encoded_len(&content).map_err(|_| HostEffectError::BackendFailure)?;
                    encoded_bytes = encoded_bytes
                        .checked_add(item_bytes)
                        .and_then(|bytes| bytes.checked_add(usize::from(!contents.is_empty())))
                        .ok_or(HostEffectError::OutputLimit)?;
                    if encoded_bytes > READ_FILES_MAX_RESULT_BYTES {
                        // `index` leading items fit within the aggregate cap.
                        return read_files_item_failure(EffectServiceError::OutputLimit, index);
                    }
                    contents.push(content);
                }
                Ok(EffectResult::ReadFiles { contents })
            }
            PreparedParentEffect::Discovery(target) => {
                let deadline = Instant::now()
                    .checked_add(self.file.timeout)
                    .ok_or(HostEffectError::EffectTimedOut)?;
                run_executable_preparation(deadline, cancellation, move |control| {
                    execute_discovery(target, &control)
                })
                .await
                .map_err(executable_preparation_service_error)
                .map_err(HostEffectError::from)?
                .map_err(HostEffectError::from)
            }
            PreparedParentEffect::Write { target, content } => {
                let bridge = self.file.permission_bridge.for_host_call(cancellation);
                self.file
                    .execute_write(target, content, bridge)
                    .await
                    .map_err(HostEffectError::from)?;
                Ok(EffectResult::WriteFile)
            }
            PreparedParentEffect::Result { json } => Ok(EffectResult::ResultAccepted { json }),
            PreparedParentEffect::ScratchPut { key, json } => {
                self.scratch.put(key, json).map_err(session_state_error)?;
                Ok(EffectResult::ScratchPut)
            }
            PreparedParentEffect::ScratchGet { key } => Ok(EffectResult::ScratchGet {
                json: self.scratch.get(&key).map_err(session_state_error)?,
            }),
            PreparedParentEffect::ScratchDelete { key } => Ok(EffectResult::ScratchDelete {
                existed: self.scratch.delete(&key).map_err(session_state_error)?,
            }),
            PreparedParentEffect::ScratchKeys => Ok(EffectResult::ScratchKeys {
                keys: self.scratch.keys().map_err(session_state_error)?,
            }),
            PreparedParentEffect::CallTool {
                name,
                arguments_json,
            } => {
                self.call_tool
                    .as_ref()
                    .ok_or(HostEffectError::BackendFailure)?
                    .call(&name, &arguments_json, cancellation)
                    .await
            }
            PreparedParentEffect::Spawn(target) => {
                let bridge = self.spawn.permission_bridge.for_host_call(cancellation);
                let result = self
                    .spawn
                    .execute_prepared(target, bridge)
                    .await
                    .map_err(HostEffectError::from)?;
                Ok(EffectResult::Spawn {
                    stdout: result.stdout,
                    stderr: result.stderr,
                    exit_code: result.code,
                    timed_out: result.timed_out,
                    stdout_truncated: result.stdout_truncated,
                    stderr_truncated: result.stderr_truncated,
                    signal: result.signal,
                })
            }
            #[cfg(feature = "sandbox")]
            PreparedParentEffect::Fetch(target) => {
                let fetch = self.fetch.as_ref().ok_or(HostEffectError::BackendFailure)?;
                let result = fetch
                    .execute_prepared(target, cancellation)
                    .await
                    .map_err(|error| HostEffectError::from(fetch_service_error(&error)))?;
                Ok(EffectResult::Fetch {
                    status: result.status,
                    body: result.text,
                    truncated: result.truncated,
                    lossy: result.lossy,
                    location: result.location,
                })
            }
            #[cfg(feature = "sandbox")]
            PreparedParentEffect::FetchPending { .. } => Err(HostEffectError::BackendFailure),
            #[cfg(feature = "skills")]
            PreparedParentEffect::Proposal(prepared) => {
                let proposal = self
                    .proposal
                    .as_ref()
                    .ok_or(HostEffectError::BackendFailure)?;
                let result = proposal
                    .execute_prepared_cancellable(prepared, cancellation)
                    .await
                    .map_err(HostEffectError::from)?;
                Ok(EffectResult::ProposalAccepted {
                    skill_id: result.skill_id,
                    proposal_id: result.proposal_id,
                    status: result.status,
                    report_id: result.report_id,
                })
            }
        }
    }

    /// [`Self::run_prepared`] followed by the observation-only PostToolUse hooks.
    async fn run_prepared_with_hooks(
        &self,
        prepared: PreparedParentEffect,
        operation: &EffectOperation,
        cancellation: PermCancellation,
    ) -> Result<EffectResult, HostEffectError> {
        let result = self.run_prepared(prepared, operation, cancellation).await;
        #[cfg(feature = "hooks")]
        dispatch_brokered_post_hooks(operation, &result).await;
        result
    }
}

impl ParentEffectService for ParentHostEffectService {
    fn discard_prepared(&mut self) {
        self.validated = None;
        self.authorized = None;
    }

    fn validate_target(
        &mut self,
        _authorized: &AuthorizedEffect,
        operation: &EffectOperation,
    ) -> Result<(), HostEffectError> {
        self.validated = None;
        self.authorized = None;
        validate_effect_request_bounds(operation)?;
        match operation {
            EffectOperation::ReadFile { path }
                if path.is_empty() || path.contains('\0') || path.len() > EFFECT_PATH_MAX_BYTES =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::ReadLines { path, from, count }
                if path.is_empty()
                    || path.contains('\0')
                    || *from == 0
                    || *count == 0
                    || *count > READ_LINES_MAX_COUNT =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::ReadFiles { paths }
                if paths.is_empty()
                    || paths
                        .iter()
                        .any(|path| path.is_empty() || path.contains('\0')) =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::ReadFiles { paths }
                if paths.len() > READ_FILES_MAX_PATHS
                    || paths
                        .iter()
                        .try_fold(0usize, |bytes, path| bytes.checked_add(path.len()))
                        .is_none_or(|bytes| bytes > READ_FILES_MAX_PATH_BYTES) =>
            {
                Err(HostEffectError::OutputLimit)
            }
            EffectOperation::ListDir { path, .. }
                if path.is_empty() || path.contains('\0') || path.len() > EFFECT_PATH_MAX_BYTES =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::Glob { path, pattern, .. }
                if path.is_empty()
                    || path.contains('\0')
                    || path.len() > EFFECT_PATH_MAX_BYTES
                    || pattern.is_empty()
                    || pattern.contains('\0')
                    || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::Grep {
                path,
                pattern,
                options,
            } if path.is_empty()
                || path.contains('\0')
                || path.len() > EFFECT_PATH_MAX_BYTES
                || pattern.is_empty()
                || pattern.contains('\0')
                || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES
                || options.include.as_ref().is_some_and(|include| {
                    include.is_empty()
                        || include.contains('\0')
                        || include.len() > DISCOVERY_PATTERN_MAX_BYTES
                }) =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::WriteFile { path, .. } if path.is_empty() || path.contains('\0') => {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::WriteFile { path, .. } if path.len() > EFFECT_PATH_MAX_BYTES => {
                Err(HostEffectError::OutputLimit)
            }
            EffectOperation::WriteFile { content, .. } if content.len() > WRITE_FILE_MAX_BYTES => {
                Err(HostEffectError::OutputLimit)
            }
            EffectOperation::Result { json } => {
                self.validated = Some(PreparedParentEffect::Result {
                    json: canonical_json(json, STRUCTURED_RESULT_MAX_BYTES)
                        .map_err(session_state_error)?,
                });
                Ok(())
            }
            EffectOperation::ScratchPut { key, json } => {
                validate_scratch_key(key).map_err(session_state_error)?;
                self.validated = Some(PreparedParentEffect::ScratchPut {
                    key: key.clone(),
                    json: canonical_json(json, SCRATCH_VALUE_MAX_BYTES)
                        .map_err(session_state_error)?,
                });
                Ok(())
            }
            EffectOperation::ScratchGet { key } => {
                validate_scratch_key(key).map_err(session_state_error)?;
                self.validated = Some(PreparedParentEffect::ScratchGet { key: key.clone() });
                Ok(())
            }
            EffectOperation::ScratchDelete { key } => {
                validate_scratch_key(key).map_err(session_state_error)?;
                self.validated = Some(PreparedParentEffect::ScratchDelete { key: key.clone() });
                Ok(())
            }
            EffectOperation::ScratchKeys => {
                self.validated = Some(PreparedParentEffect::ScratchKeys);
                Ok(())
            }
            EffectOperation::CallTool {
                name,
                arguments_json,
            } => {
                match self
                    .call_tool
                    .as_ref()
                    .and_then(|service| service.classify(name))
                {
                    Some(ToolAccess::Unknown) => return Err(HostEffectError::NotFound),
                    Some(ToolAccess::NotReadOnly) => return Err(HostEffectError::TargetDenied),
                    Some(ToolAccess::Allowed) | None => {}
                }
                validate_call_tool_request(name, arguments_json)?;
                self.validated = Some(PreparedParentEffect::CallTool {
                    name: name.clone(),
                    arguments_json: arguments_json.clone(),
                });
                Ok(())
            }
            EffectOperation::Spawn {
                program,
                arguments,
                options,
            } if program.is_empty()
                || program.contains('\0')
                || arguments.iter().any(|argument| argument.contains('\0'))
                || validate_spawn_options_shape(options).is_err() =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            // The options are model-global authority only; a learned-skill principal never
            // gets a working directory, environment or stdin, whatever its worker sends.
            #[cfg(any(test, feature = "skills"))]
            EffectOperation::Spawn { options, .. }
                if *options != SpawnOptions::default()
                    && matches!(_authorized.principal(), GrantPrincipal::Skill { .. }) =>
            {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::Spawn {
                program, arguments, ..
            } if arguments.len() > SPAWN_ARGUMENT_MAX_COUNT
                || std::iter::once(program.len())
                    .chain(arguments.iter().map(String::len))
                    .try_fold(0_usize, usize::checked_add)
                    .is_none_or(|bytes| bytes > SPAWN_ARGUMENTS_MAX_BYTES) =>
            {
                Err(HostEffectError::OutputLimit)
            }
            EffectOperation::Fetch { url, .. } if url.is_empty() || url.contains('\0') => {
                Err(HostEffectError::InvalidTarget)
            }
            EffectOperation::Fetch { url, .. } if url.len() > FETCH_URL_MAX_BYTES => {
                Err(HostEffectError::OutputLimit)
            }
            #[cfg(feature = "skills")]
            EffectOperation::ProposeSkill { draft } => {
                let proposal = self
                    .proposal
                    .as_ref()
                    .ok_or(HostEffectError::BackendFailure)?;
                // Validate first, then reserve. Reserving ahead of wire and
                // canonical validation let one oversized or malformed draft
                // burn one of the session's proposal attempts, which the
                // direct service path never did.
                let prepared =
                    proposal
                        .authorize_reserved(JsProposal::try_from(draft.clone()).map_err(
                            |error| HostEffectError::from(proposal_service_error(error)),
                        )?)
                        .map_err(|error| HostEffectError::from(proposal_service_error(error)))?;
                self.validated = Some(PreparedParentEffect::Proposal(prepared));
                Ok(())
            }
            #[cfg(not(feature = "skills"))]
            EffectOperation::ProposeSkill { .. } => Err(HostEffectError::BackendFailure),
            _ => Ok(()),
        }
    }

    fn ensure_backend(
        &mut self,
        _authorized: &AuthorizedEffect,
        operation: &EffectOperation,
    ) -> Result<(), HostEffectError> {
        match operation {
            #[cfg(feature = "sandbox")]
            EffectOperation::Fetch { .. } if self.fetch.is_none() => {
                Err(HostEffectError::BackendFailure)
            }
            #[cfg(not(feature = "sandbox"))]
            EffectOperation::Fetch { .. } => Err(HostEffectError::BackendFailure),
            EffectOperation::Spawn { .. }
                if self.spawn.sandbox.policy() == SandboxPolicy::RequiredButUnavailable =>
            {
                Err(HostEffectError::BackendFailure)
            }
            #[cfg(any(test, feature = "skills"))]
            EffectOperation::Spawn { .. }
                if matches!(_authorized.principal(), GrantPrincipal::Skill { .. })
                    && !self.spawn.sandbox.supports_immutable_executable_snapshot() =>
            {
                Err(HostEffectError::BackendFailure)
            }
            #[cfg(feature = "skills")]
            EffectOperation::ProposeSkill { .. } if self.proposal.is_none() => {
                Err(HostEffectError::BackendFailure)
            }
            #[cfg(not(feature = "skills"))]
            EffectOperation::ProposeSkill { .. } => Err(HostEffectError::BackendFailure),
            EffectOperation::CallTool { .. }
                if self
                    .call_tool
                    .as_ref()
                    .is_none_or(|service| service.classify("").is_none()) =>
            {
                Err(HostEffectError::BackendFailure)
            }
            _ => Ok(()),
        }
    }

    fn preauthorize<'a>(
        &'a mut self,
        _authorized: &'a AuthorizedEffect,
        operation: &'a EffectOperation,
        cancellation: PermCancellation,
    ) -> ParentEffectFuture<'a, Result<(), HostEffectError>> {
        Box::pin(async move {
            #[cfg(feature = "hooks")]
            gate_brokered_effect_with_hooks(operation).await?;
            let EffectOperation::Spawn {
                program,
                arguments,
                options,
            } = operation
            else {
                return Ok(());
            };
            let bridge = self.spawn.permission_bridge.for_host_call(cancellation);
            let subject = canonical_spawn_permission_subject_with(program, arguments, options)
                .map_err(HostEffectError::from)?;
            let policy_input = spawn_policy_input_with(program, arguments, options);
            bridge
                .check_structured_async("bash", &subject, policy_input)
                .await
                .map_err(permission_service_error)
                .map_err(HostEffectError::from)
        })
    }

    fn normalize_target<'a>(
        &'a mut self,
        _authorized: &'a AuthorizedEffect,
        operation: &'a EffectOperation,
        cancellation: PermCancellation,
    ) -> ParentEffectFuture<'a, Result<NormalizedTarget, HostEffectError>> {
        Box::pin(async move {
            self.authorized = None;
            if !matches!(
                operation,
                EffectOperation::ProposeSkill { .. }
                    | EffectOperation::Result { .. }
                    | EffectOperation::ScratchPut { .. }
                    | EffectOperation::ScratchGet { .. }
                    | EffectOperation::ScratchDelete { .. }
                    | EffectOperation::ScratchKeys
                    | EffectOperation::CallTool { .. }
            ) {
                self.validated = None;
            }
            match operation {
                EffectOperation::ReadFile { path } | EffectOperation::ReadLines { path, .. } => {
                    validate_effect_workspace(&self.file, &cancellation).await?;
                    let (target, workspace_relative) =
                        prepare_parent_read(&self.file, path, cancellation).await?;
                    self.validated = Some(PreparedParentEffect::Read(target));
                    Ok(NormalizedTarget::ReadFile { workspace_relative })
                }
                EffectOperation::ReadFiles { paths } => {
                    validate_effect_workspace(&self.file, &cancellation).await?;
                    let mut targets = Vec::with_capacity(paths.len());
                    let mut workspace_relative = Vec::with_capacity(paths.len());
                    for path in paths {
                        let (target, relative) =
                            prepare_parent_read(&self.file, path, cancellation.clone()).await?;
                        targets.push(target);
                        workspace_relative.push(relative);
                    }
                    self.validated = Some(PreparedParentEffect::ReadMany(targets));
                    Ok(NormalizedTarget::ReadFiles { workspace_relative })
                }
                EffectOperation::ListDir {
                    path,
                    include_ignored,
                } => {
                    let (prepared, workspace_relative) = prepare_discovery_root(
                        &self.file,
                        path,
                        DiscoveryAction::ListDir,
                        *include_ignored,
                        cancellation,
                    )
                    .await?;
                    self.validated = Some(PreparedParentEffect::Discovery(prepared));
                    Ok(NormalizedTarget::ReadFile { workspace_relative })
                }
                EffectOperation::Glob {
                    path,
                    pattern,
                    include_ignored,
                } => {
                    let action = DiscoveryAction::Glob {
                        matcher: compile_discovery_glob(pattern)?,
                    };
                    let (prepared, workspace_relative) = prepare_discovery_root(
                        &self.file,
                        path,
                        action,
                        *include_ignored,
                        cancellation,
                    )
                    .await?;
                    self.validated = Some(PreparedParentEffect::Discovery(prepared));
                    Ok(NormalizedTarget::ReadFile { workspace_relative })
                }
                EffectOperation::Grep {
                    path,
                    pattern,
                    options,
                } => {
                    let action = compile_discovery_grep(pattern, options)?;
                    let (prepared, workspace_relative) = prepare_discovery_root(
                        &self.file,
                        path,
                        action,
                        options.include_ignored,
                        cancellation,
                    )
                    .await?;
                    self.validated = Some(PreparedParentEffect::Discovery(prepared));
                    Ok(NormalizedTarget::ReadFile { workspace_relative })
                }
                EffectOperation::WriteFile { path, content } => {
                    validate_effect_workspace(&self.file, &cancellation).await?;
                    let path = match self.file.allow_config.effect_target(path) {
                        EffectTargetPath::Ambient(path) => path,
                        EffectTargetPath::Bound {
                            workspace,
                            relative,
                        } => {
                            let workspace = workspace.clone();
                            let logical = workspace
                                .logical_relative_path(&relative)
                                .map_err(file_path_error)?;
                            let workspace_relative =
                                workspace_relative_path(workspace.root(), &logical)?;
                            let target = match workspace.open_relative(&relative) {
                                Ok(file) => PreparedWriteEffect::BoundReplace {
                                    workspace,
                                    relative,
                                    expected: crate::fs::checked_file_metadata(&file)
                                        .map_err(file_path_error)?,
                                },
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    let parent = relative
                                        .parent()
                                        .filter(|parent| !parent.as_os_str().is_empty())
                                        .unwrap_or_else(|| Path::new("."));
                                    ensure_bound_create_parent(&workspace, &relative, parent)?;
                                    PreparedWriteEffect::BoundCreate {
                                        workspace,
                                        relative,
                                    }
                                }
                                Err(error) => {
                                    return Err(HostEffectError::from(file_path_error(error)));
                                }
                            };
                            self.validated = Some(PreparedParentEffect::Write {
                                target,
                                content: content.clone(),
                            });
                            return Ok(NormalizedTarget::WriteFile { workspace_relative });
                        }
                    };
                    let effect_base = self.file.allow_config.effect_base();
                    let target = tokio::select! {
                        result = timeout(
                            self.file.timeout,
                            resolve_write_target(&effect_base, &path),
                        ) => {
                            result.map_err(|_| HostEffectError::EffectTimedOut)?
                                .map_err(HostEffectError::from)?
                        }
                        _ = cancellation.cancelled() => {
                            return Err(HostEffectError::InvocationCancelled);
                        }
                    };
                    let workspace_relative = workspace_relative_path(&effect_base, &target.path)?;
                    self.validated = Some(PreparedParentEffect::Write {
                        target: PreparedWriteEffect::Path(target),
                        content: content.clone(),
                    });
                    Ok(NormalizedTarget::WriteFile { workspace_relative })
                }
                EffectOperation::Result { .. }
                | EffectOperation::ScratchPut { .. }
                | EffectOperation::ScratchGet { .. }
                | EffectOperation::ScratchDelete { .. }
                | EffectOperation::ScratchKeys
                    if matches!(
                        self.validated.as_ref(),
                        Some(
                            PreparedParentEffect::Result { .. }
                                | PreparedParentEffect::ScratchPut { .. }
                                | PreparedParentEffect::ScratchGet { .. }
                                | PreparedParentEffect::ScratchDelete { .. }
                                | PreparedParentEffect::ScratchKeys
                        )
                    ) =>
                {
                    Ok(NormalizedTarget::SessionState)
                }
                EffectOperation::Result { .. }
                | EffectOperation::ScratchPut { .. }
                | EffectOperation::ScratchGet { .. }
                | EffectOperation::ScratchDelete { .. }
                | EffectOperation::ScratchKeys => Err(HostEffectError::BackendFailure),
                EffectOperation::CallTool { .. }
                    if matches!(
                        self.validated.as_ref(),
                        Some(PreparedParentEffect::CallTool { .. })
                    ) =>
                {
                    Ok(NormalizedTarget::CallTool)
                }
                EffectOperation::CallTool { .. } => Err(HostEffectError::BackendFailure),
                EffectOperation::Spawn {
                    program,
                    arguments,
                    options,
                } => {
                    if program.is_empty()
                        || program.contains('\0')
                        || arguments.iter().any(|argument| argument.contains('\0'))
                    {
                        return Err(HostEffectError::InvalidTarget);
                    }
                    self.spawn
                        .validate_options(options)
                        .map_err(HostEffectError::from)?;
                    // A working directory or environment is applied through the shell launch
                    // (`Sandbox::wrap_command`), which the sealed-snapshot launcher does not
                    // take; the compatibility launch is model-authored only, as before.
                    let snapshot_available =
                        self.spawn.sandbox.supports_immutable_executable_snapshot()
                            && options.cwd.is_none()
                            && options.env.is_empty();
                    let deadline = Instant::now()
                        .checked_add(self.spawn.timeout)
                        .ok_or(HostEffectError::EffectTimedOut)?;
                    let prepared = PreparedSpawnEffect::capture_async(
                        program.clone(),
                        arguments.clone(),
                        snapshot_available,
                        deadline,
                        cancellation,
                    )
                    .await
                    .map_err(HostEffectError::from)?;
                    let mut prepared = prepared;
                    prepared.options = options.clone();
                    let resolved = prepared.executable.clone();
                    self.validated = Some(PreparedParentEffect::Spawn(prepared));
                    Ok(NormalizedTarget::Spawn {
                        program: program.nfc().collect(),
                        resolved_executable: resolved,
                    })
                }
                #[cfg(feature = "sandbox")]
                EffectOperation::Fetch {
                    url,
                    method,
                    headers,
                    body,
                } => {
                    let url = normalize_fetch_url(url, true)
                        .map_err(|error| HostEffectError::from(fetch_service_error(&error)))?;
                    let method_name = match method {
                        crate::extras::js::protocol::HttpMethod::Get => "GET",
                        crate::extras::js::protocol::HttpMethod::Post => "POST",
                    };
                    let headers = headers
                        .iter()
                        .map(|header| (header.name.clone(), header.value.clone()))
                        .collect::<Vec<_>>();
                    let request = FetchRequest::try_new(method_name, &headers, body.clone())
                        .map_err(|error| HostEffectError::from(fetch_service_error(&error)))?;
                    let control = Arc::new(FetchCallControl::new());
                    self.validated = Some(PreparedParentEffect::FetchPending {
                        url: url.clone(),
                        request,
                        control,
                        deadline: Instant::now()
                            + self
                                .fetch
                                .as_ref()
                                .map_or(STEP_TIMEOUT, |fetch| fetch.timeout),
                    });
                    Ok(NormalizedTarget::Fetch {
                        origin: url.origin().ascii_serialization(),
                        method: method_name.to_string(),
                    })
                }
                #[cfg(not(feature = "sandbox"))]
                EffectOperation::Fetch { .. } => Err(HostEffectError::BackendFailure),
                #[cfg(feature = "skills")]
                EffectOperation::ProposeSkill { .. }
                    if matches!(
                        self.validated.as_ref(),
                        Some(PreparedParentEffect::Proposal(_))
                    ) =>
                {
                    Ok(NormalizedTarget::ProposeSkill)
                }
                EffectOperation::ProposeSkill { .. } => Err(HostEffectError::BackendFailure),
                // The broker expands a batch into its items before the service sees any of them.
                EffectOperation::FetchAll { .. } | EffectOperation::SpawnAll { .. } => {
                    Err(HostEffectError::BackendFailure)
                }
            }
        })
    }

    fn authorize<'a>(
        &'a mut self,
        _authorized: &'a AuthorizedEffect,
        _operation: &'a EffectOperation,
        cancellation: PermCancellation,
    ) -> ParentEffectFuture<'a, Result<AuthorizedTarget, HostEffectError>> {
        Box::pin(async move {
            let prepared = self
                .validated
                .take()
                .ok_or(HostEffectError::BackendFailure)?;
            let (prepared, audit_target) = match prepared {
                PreparedParentEffect::Read(target) => {
                    let bridge = self.file.permission_bridge.for_host_call(cancellation);
                    let call = authorize_parent_read(&self.file, &target, &bridge, "js/read_file");
                    let canonical_path = tokio::select! {
                        result = timeout(self.file.timeout, call) => {
                            result.map_err(|_| HostEffectError::EffectTimedOut)?
                                .map_err(HostEffectError::from)?
                        }
                        _ = bridge.cancelled() => return Err(HostEffectError::InvocationCancelled),
                    };
                    (
                        PreparedParentEffect::Read(target),
                        AuthorizedTarget::ReadFile { canonical_path },
                    )
                }
                PreparedParentEffect::ReadMany(targets) => {
                    let bridge = self.file.permission_bridge.for_host_call(cancellation);
                    let call = async {
                        let mut canonical_paths = Vec::with_capacity(targets.len());
                        for target in &targets {
                            canonical_paths.push(
                                authorize_parent_read(&self.file, target, &bridge, "js/read_files")
                                    .await?,
                            );
                        }
                        Ok::<_, EffectServiceError>(canonical_paths)
                    };
                    let canonical_paths = tokio::select! {
                        result = timeout(self.file.timeout, call) => {
                            result.map_err(|_| HostEffectError::EffectTimedOut)?
                                .map_err(HostEffectError::from)?
                        }
                        _ = bridge.cancelled() => return Err(HostEffectError::InvocationCancelled),
                    };
                    (
                        PreparedParentEffect::ReadMany(targets),
                        AuthorizedTarget::ReadFiles { canonical_paths },
                    )
                }
                PreparedParentEffect::Discovery(target) => {
                    let bridge = self.file.permission_bridge.for_host_call(cancellation);
                    let tool = target.action.permission_tool();
                    let call = async {
                        if let Some(relative) = &target.relative {
                            if let AuthorizationDecision::Denied(reason) =
                                self.file.allow_config.authorize_bound_read(relative)
                            {
                                return Err(file_policy_service_error(reason));
                            }
                            let permission_path = permission_path(&target.permission_path)?;
                            bridge
                                .check_bound_path_async(tool, &permission_path)
                                .await
                                .map_err(permission_service_error)?;
                            Ok::<_, EffectServiceError>(permission_path)
                        } else {
                            // `permission_path` is the canonical root whose descriptor
                            // `BoundDirectory::open` already holds and every traversal uses.
                            if let AuthorizationDecision::Denied(reason) = self
                                .file
                                .allow_config
                                .authorize_read_canonical(&target.permission_path)
                            {
                                return Err(file_policy_service_error(reason));
                            }
                            let permission_path = permission_path(&target.permission_path)?;
                            bridge
                                .check_path_async(tool, &permission_path)
                                .await
                                .map_err(permission_service_error)?;
                            Ok(permission_path)
                        }
                    };
                    let canonical_path = tokio::select! {
                        result = timeout(self.file.timeout, call) => {
                            result.map_err(|_| HostEffectError::EffectTimedOut)?
                                .map_err(HostEffectError::from)?
                        }
                        _ = bridge.cancelled() => return Err(HostEffectError::InvocationCancelled),
                    };
                    (
                        PreparedParentEffect::Discovery(target),
                        AuthorizedTarget::ReadFile { canonical_path },
                    )
                }
                PreparedParentEffect::Write { target, content } => {
                    let bridge = self.file.permission_bridge.for_host_call(cancellation);
                    let call = async {
                        match &target {
                            PreparedWriteEffect::Path(target) => {
                                ensure_write_target_unchanged(target).await?;
                                if let AuthorizationDecision::Denied(reason) = self
                                    .file
                                    .allow_config
                                    .authorize_write_canonical(&target.path)
                                {
                                    return Err(file_policy_service_error(reason));
                                }
                                let permission_path = permission_path(&target.path)?;
                                bridge
                                    .check_path_async("js/write_file", &permission_path)
                                    .await
                                    .map_err(permission_service_error)?;
                                Ok::<_, EffectServiceError>(permission_path)
                            }
                            PreparedWriteEffect::BoundCreate { relative, .. }
                            | PreparedWriteEffect::BoundReplace { relative, .. } => {
                                if let AuthorizationDecision::Denied(reason) =
                                    self.file.allow_config.authorize_bound_write(relative)
                                {
                                    return Err(file_policy_service_error(reason));
                                }
                                let workspace = self
                                    .file
                                    .allow_config
                                    .workspace_binding()
                                    .ok_or(EffectServiceError::InvalidTarget)?;
                                let logical = workspace
                                    .logical_relative_path(relative)
                                    .map_err(file_path_error)?;
                                let permission_path = permission_path(&logical)?;
                                bridge
                                    .check_bound_path_async("js/write_file", &permission_path)
                                    .await
                                    .map_err(permission_service_error)?;
                                Ok(permission_path)
                            }
                        }
                    };
                    let canonical_path = tokio::select! {
                        result = timeout(self.file.timeout, call) => {
                            result.map_err(|_| HostEffectError::EffectTimedOut)?
                                .map_err(HostEffectError::from)?
                        }
                        _ = bridge.cancelled() => return Err(HostEffectError::InvocationCancelled),
                    };
                    (
                        PreparedParentEffect::Write { target, content },
                        AuthorizedTarget::WriteFile { canonical_path },
                    )
                }
                PreparedParentEffect::Result { json } => {
                    let encoded_bytes = json.len();
                    (
                        PreparedParentEffect::Result { json },
                        AuthorizedTarget::SessionState {
                            operation: "result",
                            key: None,
                            encoded_bytes,
                        },
                    )
                }
                PreparedParentEffect::ScratchPut { key, json } => {
                    let encoded_bytes = json.len();
                    (
                        PreparedParentEffect::ScratchPut {
                            key: key.clone(),
                            json,
                        },
                        AuthorizedTarget::SessionState {
                            operation: "scratch_put",
                            key: Some(key),
                            encoded_bytes,
                        },
                    )
                }
                PreparedParentEffect::ScratchGet { key } => (
                    PreparedParentEffect::ScratchGet { key: key.clone() },
                    AuthorizedTarget::SessionState {
                        operation: "scratch_get",
                        key: Some(key),
                        encoded_bytes: 0,
                    },
                ),
                PreparedParentEffect::ScratchDelete { key } => (
                    PreparedParentEffect::ScratchDelete { key: key.clone() },
                    AuthorizedTarget::SessionState {
                        operation: "scratch_delete",
                        key: Some(key),
                        encoded_bytes: 0,
                    },
                ),
                PreparedParentEffect::ScratchKeys => (
                    PreparedParentEffect::ScratchKeys,
                    AuthorizedTarget::SessionState {
                        operation: "scratch_keys",
                        key: None,
                        encoded_bytes: 0,
                    },
                ),
                PreparedParentEffect::CallTool {
                    name,
                    arguments_json,
                } => (
                    PreparedParentEffect::CallTool {
                        name: name.clone(),
                        arguments_json,
                    },
                    AuthorizedTarget::CallTool { tool_name: name },
                ),
                PreparedParentEffect::Spawn(target) => {
                    if self.spawn.sandbox.policy() == SandboxPolicy::RequiredButUnavailable {
                        return Err(HostEffectError::BackendFailure);
                    }
                    // Revalidate the sealed immutable version (or model-only compatibility
                    // identity) captured after the raw operation passed permission policy.
                    target.revalidate().map_err(HostEffectError::from)?;
                    let resolved_executable = target.executable.canonical_path().to_string();
                    let options_fingerprint = spawn_options_fingerprint(&target.options);
                    (
                        PreparedParentEffect::Spawn(target),
                        AuthorizedTarget::Spawn {
                            resolved_executable,
                            options_fingerprint,
                        },
                    )
                }
                #[cfg(feature = "sandbox")]
                PreparedParentEffect::FetchPending {
                    url,
                    request,
                    control,
                    deadline,
                } => {
                    let fetch = self.fetch.as_ref().ok_or(HostEffectError::BackendFailure)?;
                    let method = request.method.as_str().to_string();
                    let mut prepared = fetch
                        .authorize_normalized(url, request, cancellation, control, deadline)
                        .await
                        .map_err(|error| HostEffectError::from(fetch_service_error(&error)))?;
                    // Redirects are never followed inside one effect: the production sender
                    // returns a 3xx as a result, and any sender that still asks the executor
                    // to follow one is refused, so no hop is sent without its own intent.
                    prepared.redirect_mode = FetchRedirectMode::DenyUnaudited;
                    let normalized_url = prepared.target.url.as_str().to_string();
                    (
                        PreparedParentEffect::Fetch(prepared),
                        AuthorizedTarget::Fetch {
                            normalized_url,
                            method,
                        },
                    )
                }
                #[cfg(feature = "sandbox")]
                PreparedParentEffect::Fetch(_) => return Err(HostEffectError::BackendFailure),
                #[cfg(feature = "skills")]
                PreparedParentEffect::Proposal(prepared) => (
                    PreparedParentEffect::Proposal(prepared),
                    AuthorizedTarget::ProposeSkill,
                ),
            };
            self.authorized = Some(prepared);
            Ok(audit_target)
        })
    }

    fn execute<'a>(
        &'a mut self,
        _authorized: &'a AuthorizedEffect,
        operation: &'a EffectOperation,
        cancellation: PermCancellation,
    ) -> ParentEffectFuture<'a, Result<EffectResult, HostEffectError>> {
        Box::pin(async move {
            let result: Result<EffectResult, HostEffectError> = async move {
                let prepared = self
                    .authorized
                    .take()
                    .ok_or(HostEffectError::BackendFailure)?;
                self.run_prepared(prepared, operation, cancellation).await
            }
            .await;
            #[cfg(feature = "hooks")]
            dispatch_brokered_post_hooks(operation, &result).await;
            result
        })
    }
    fn take_prepared(&mut self) -> Option<PreparedEffect> {
        self.authorized
            .take()
            .map(|prepared| PreparedEffect(Box::new(prepared)))
    }

    fn execute_batch<'a>(
        &'a mut self,
        items: Vec<BatchExecution>,
        cancellation: PermCancellation,
    ) -> ParentEffectFuture<'a, Vec<Result<EffectResult, HostEffectError>>> {
        use futures::StreamExt;
        let service: &'a Self = self;
        Box::pin(async move {
            futures::stream::iter(items.into_iter().map(|item| {
                let cancellation = cancellation.clone();
                async move {
                    let BatchExecution {
                        operation,
                        prepared,
                    } = item;
                    match prepared.0.downcast::<PreparedParentEffect>() {
                        Ok(prepared) => {
                            service
                                .run_prepared_with_hooks(*prepared, &operation, cancellation)
                                .await
                        }
                        Err(_) => Err(HostEffectError::BackendFailure),
                    }
                }
            }))
            .buffered(BATCH_PARALLELISM)
            .collect::<Vec<_>>()
            .await
        })
    }
}

#[cfg(test)]
fn make_spawn_with_timeout(
    sandbox: Sandbox,
    permission_bridge: PermissionBridge,
    runtime: tokio::runtime::Handle,
    duration: Duration,
) -> impl Fn(String, Vec<String>) -> rquickjs::Result<SpawnResult> {
    let service = SpawnEffectService::new(sandbox, permission_bridge, duration);
    move |cmd: String, args: Vec<String>| {
        runtime
            .block_on(service.execute(&cmd, &args, PermCancellation::new()))
            .map_err(|error| service_host_error("js/spawn", error))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    #[cfg(feature = "sandbox")]
    use std::sync::Condvar;
    #[cfg(feature = "sandbox")]
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    #[cfg(any(unix, feature = "skills"))]
    use std::time::Instant;

    use super::*;
    #[cfg(feature = "sandbox")]
    use crate::extras::js::audit::AuditFailurePoint;
    #[cfg(any(feature = "sandbox", feature = "skills"))]
    use crate::extras::js::audit::AuditState;
    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    use crate::extras::js::audit::EffectAudit;
    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    use crate::extras::js::broker::{
        GrantPrincipal, HostCapability, InvocationBroker, InvocationGrant,
    };
    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    use crate::extras::js::protocol::{AdvisoryAttribution, EffectRequest, InvocationId};
    #[cfg(feature = "skills")]
    use crate::extras::js::skills::{CapabilityManifest, CapabilityScope, CapabilityTier};
    use crate::extras::js::tool::PermissionBridgeOwner;
    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    use crate::paths::AppPaths;
    use crate::permission::ask::{AskSender, UserDecision};
    use crate::permission::checker::{PermCheck, PermissionChecker};
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};

    #[test]
    fn json_escaped_char_len_matches_serde_json_encoding() {
        let samples = (0_u32..0x80)
            .filter_map(char::from_u32)
            .chain(['\u{7f}', 'é', '\u{2028}', '\u{fffd}', '😀']);
        for ch in samples {
            let encoded = serde_json::to_string(&ch.to_string()).unwrap();
            assert_eq!(
                json_escaped_char_len(ch) + 2,
                encoded.len(),
                "escape length mismatch for U+{:04X}",
                ch as u32
            );
        }
    }

    #[test]
    fn bound_spawn_stream_cuts_escape_heavy_output_at_its_encoded_budget() {
        let nul = vec![0_u8; SPAWN_STDOUT_MAX_BYTES];
        let (text, truncated) = bound_spawn_stream(&nul, false);
        assert!(truncated);
        let encoded = serde_json::to_string(&text).unwrap().len();
        assert!(encoded <= SPAWN_STREAM_ENCODED_MAX_BYTES, "{encoded}");
        assert!(encoded > SPAWN_STREAM_ENCODED_MAX_BYTES - 6, "{encoded}");

        // Ordinary text at the raw cap, even quote-heavy, is never cut by the encoded bound.
        let quotes = vec![b'"'; SPAWN_STDOUT_MAX_BYTES];
        let (text, truncated) = bound_spawn_stream(&quotes, false);
        assert!(!truncated);
        assert_eq!(text.len(), SPAWN_STDOUT_MAX_BYTES);
        let (_, truncated) = bound_spawn_stream(b"plain", true);
        assert!(truncated, "byte-cap truncation flag is preserved");
    }

    #[test]
    fn worst_case_spawn_response_encodes_below_the_worker_frame_limit() {
        use crate::extras::js::protocol::{
            BuildIdentity, EffectResponse, MAX_FRAME_BYTES, ParentFrame, WireFrame, write_frame,
        };

        // All-NUL (6x escaping) and all-invalid-UTF-8 (3-byte U+FFFD each) streams at both
        // per-stream raw caps; the combined cap is ignored here to over-approximate.
        for byte in [0_u8, 0x01, 0xff] {
            let (stdout, stdout_truncated) =
                bound_spawn_stream(&vec![byte; SPAWN_STDOUT_MAX_BYTES], true);
            let (stderr, stderr_truncated) =
                bound_spawn_stream(&vec![byte; SPAWN_STDERR_MAX_BYTES], true);
            let frame = WireFrame::invocation(
                BuildIdentity::current(),
                crate::extras::js::protocol::InvocationId::new(format!(
                    "invocation-{}",
                    "x".repeat(100)
                ))
                .unwrap(),
                u64::MAX - 1,
                ParentFrame::EffectResponse(EffectResponse {
                    effect_ordinal: u32::MAX,
                    result: EffectResult::Spawn {
                        stdout,
                        stderr,
                        exit_code: i32::MIN,
                        timed_out: true,
                        stdout_truncated,
                        stderr_truncated,
                        signal: None,
                    },
                    // Worst-case credit digits: the frame must still fit.
                    approval_wait_ms: u64::MAX,
                }),
            );
            let mut encoded = Vec::new();
            write_frame(&mut encoded, &frame)
                .unwrap_or_else(|error| panic!("byte {byte:#04x}: {error:?}"));
            assert!(
                encoded.len() < MAX_FRAME_BYTES,
                "byte {byte:#04x}: {}",
                encoded.len()
            );
        }
    }

    #[test]
    fn truncated_spawn_stream_drops_only_an_incomplete_trailing_utf8_scalar() {
        assert_eq!(decode_spawn_stream(b"ok \xf0\x9f", true), "ok ");
        assert_eq!(decode_spawn_stream(b"ok \xf0\x9f\x98\x80", true), "ok 😀");
        assert_eq!(
            decode_spawn_stream(b"bad \xff then \xe2\x82", true),
            "bad � then "
        );
    }

    #[test]
    fn untruncated_spawn_stream_keeps_lossy_decode_for_incomplete_bytes() {
        assert_eq!(decode_spawn_stream(b"ok \xf0\x9f", false), "ok �");
    }

    #[test]
    fn parent_rejects_oversized_effect_targets_before_permission_or_audit() {
        assert_eq!(
            validate_effect_request_bounds(&EffectOperation::ReadFile {
                path: "p".repeat(EFFECT_PATH_MAX_BYTES + 1),
            }),
            Err(HostEffectError::OutputLimit)
        );
        assert_eq!(
            validate_effect_request_bounds(&EffectOperation::Spawn {
                program: "tool".into(),
                arguments: vec!["x".into(); SPAWN_ARGUMENT_MAX_COUNT + 1],
                options: Default::default(),
            }),
            Err(HostEffectError::OutputLimit)
        );
        assert_eq!(
            validate_effect_request_bounds(&EffectOperation::Fetch {
                url: "u".repeat(FETCH_URL_MAX_BYTES + 1),
                method: crate::extras::js::protocol::HttpMethod::Get,
                headers: Vec::new(),
                body: None,
            }),
            Err(HostEffectError::OutputLimit)
        );
    }

    use crate::tests::support::temp::TempDir;

    /// Small size limits with timeouts that are incidental to the test.
    ///
    /// Size, encoding, redirect and cancellation tests must not depend on the
    /// local test server being scheduled within a few milliseconds, so the
    /// timeouts here are generous enough to survive heavy CPU contention.
    /// Tests that exercise a deadline use [`timeout_fetch_limits`] instead.
    #[cfg(feature = "sandbox")]
    fn test_fetch_limits() -> FetchLimits {
        FetchLimits {
            connect_timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(30),
            total_timeout: Duration::from_secs(60),
            request_header_max_bytes: 128,
            request_header_max_count: 8,
            request_body_max_bytes: 1024,
            response_header_max_bytes: 128,
            response_header_max_count: 8,
            response_body_max_bytes: 1024,
        }
    }

    /// Small size limits with deadlines that are the property under test.
    ///
    /// Stalled servers are synchronized so they provably do not respond
    /// before these deadlines fire, while the deadlines are long enough that
    /// a promptly answering server still completes under CPU contention.
    #[cfg(feature = "sandbox")]
    fn timeout_fetch_limits() -> FetchLimits {
        FetchLimits {
            connect_timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(1),
            total_timeout: Duration::from_secs(3),
            ..test_fetch_limits()
        }
    }

    #[cfg(feature = "sandbox")]
    fn serve_fetch_once(
        handler: impl FnOnce(std::net::TcpStream) + Send + 'static,
    ) -> (Url, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handler(stream);
        });
        (
            Url::parse(&format!("http://{address}/start")).unwrap(),
            thread,
        )
    }

    #[cfg(feature = "sandbox")]
    fn read_fetch_request(stream: &mut std::net::TcpStream) {
        use std::io::Read as _;

        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 512];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            assert!(request.len() <= 16 * 1024, "test request headers grew");
        }
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_returns_bounded_utf8_response() {
        use std::io::Write as _;

        let (url, server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .unwrap();
        });
        let transport = FetchTransport::new(None).unwrap();

        let result = transport
            .execute(url, &FetchRequest::get(), || false)
            .expect("bounded response should succeed");

        assert_eq!(
            result,
            FetchTransportOutcome::Complete(FetchResult {
                status: 200,
                text: "hello".to_string(),
                ..FetchResult::default()
            })
        );
        server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_binds_the_authorized_resolution_without_dns() {
        use std::io::Write as _;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nbound",
                )
                .unwrap();
        });
        let url = Url::parse(&format!("http://public.invalid:{}/", address.port())).unwrap();
        let transport = FetchTransport::new(Some(("public.invalid", &[address]))).unwrap();

        assert_eq!(
            transport.execute(url, &FetchRequest::get(), || false),
            Ok(FetchTransportOutcome::Complete(FetchResult {
                status: 200,
                text: "bound".to_string(),
                ..FetchResult::default()
            }))
        );
        server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_hands_redirect_to_authorization_layer() {
        use std::io::Write as _;

        let (url, server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        let expected = url.join("/next").unwrap();
        let transport = FetchTransport::with_limits(test_fetch_limits(), None).unwrap();

        let result = transport
            .execute(url, &FetchRequest::get(), || false)
            .expect("redirect response should be handed off");

        assert_eq!(result, FetchTransportOutcome::Redirect(expected));
        server.join().unwrap();

        let (not_modified_url, not_modified_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        assert_eq!(
            transport
                .execute(not_modified_url, &FetchRequest::get(), || false)
                .unwrap(),
            FetchTransportOutcome::Complete(FetchResult {
                status: 304,
                text: String::new(),
                ..FetchResult::default()
            })
        );
        not_modified_server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_can_return_a_redirect_to_the_script() {
        use std::io::Write as _;

        let (url, server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 301 Moved Permanently\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        let expected = url.join("/next").unwrap().to_string();
        let transport = FetchTransport::with_limits(test_fetch_limits(), None)
            .unwrap()
            .returning_redirects(true);
        let FetchTransportOutcome::Complete(result) = transport
            .execute(url, &FetchRequest::get(), || false)
            .expect("redirect is an ordinary result")
        else {
            panic!("expected a complete response");
        };
        assert_eq!(result.status, 301);
        assert_eq!(result.location.as_deref(), Some(expected.as_str()));
        assert!(result.text.is_empty());
        server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_dns_failure_has_its_own_code_and_hint() {
        assert_eq!(
            fetch_service_error(&FetchError::DnsResolutionFailed),
            EffectServiceError::DnsFailed
        );
        assert_eq!(
            HostEffectError::from(EffectServiceError::DnsFailed).wire_code(),
            crate::extras::js::protocol::EffectErrorCode::DnsFailed
        );
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_enforces_header_and_streaming_body_limits() {
        use std::io::Write as _;

        let (header_url, header_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            let response = format!(
                "HTTP/1.1 200 OK\r\nX-Large: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "x".repeat(256)
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let transport = FetchTransport::with_limits(test_fetch_limits(), None).unwrap();
        assert_eq!(
            transport.execute(header_url, &FetchRequest::get(), || false),
            Err(FetchError::ResponseHeadersTooLarge)
        );
        header_server.join().unwrap();

        let (length_url, length_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2048\r\nConnection: close\r\n\r\n")
                .unwrap();
            let _ = stream.write_all(&[b'y'; 2048]);
        });
        // A body over the limit is cut and flagged, not an error (mini-agent-nvnkx.327).
        let FetchTransportOutcome::Complete(cut) = transport
            .execute(length_url, &FetchRequest::get(), || false)
            .expect("oversized body is truncated")
        else {
            panic!("expected a complete response");
        };
        assert_eq!(cut.status, 200);
        assert_eq!(cut.text.len(), 1024);
        assert!(cut.truncated && !cut.lossy);
        length_server.join().unwrap();

        let (stream_url, stream_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            for _ in 0..32 {
                if stream
                    .write_all(b"80\r\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\r\n")
                    .is_err()
                {
                    break;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        });
        let FetchTransportOutcome::Complete(cut) = transport
            .execute(stream_url, &FetchRequest::get(), || false)
            .expect("oversized streamed body is truncated")
        else {
            panic!("expected a complete response");
        };
        assert_eq!(cut.text.len(), 1024);
        assert!(cut.truncated);
        stream_server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_bounds_slow_headers_and_body_then_recovers() {
        use std::io::Write as _;

        let transport = FetchTransport::with_limits(timeout_fetch_limits(), None).unwrap();
        let (release_headers_tx, release_headers_rx) = std::sync::mpsc::channel();
        let (slow_headers_url, slow_headers_server) = serve_fetch_once(move |mut stream| {
            read_fetch_request(&mut stream);
            let _ = release_headers_rx.recv_timeout(Duration::from_secs(60));
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let slow_headers = transport.execute(slow_headers_url, &FetchRequest::get(), || false);
        let _ = release_headers_tx.send(());
        assert_eq!(slow_headers, Err(FetchError::TimedOut));
        slow_headers_server.join().unwrap();

        let (release_body_tx, release_body_rx) = std::sync::mpsc::channel();
        let (slow_body_url, slow_body_server) = serve_fetch_once(move |mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n")
                .unwrap();
            stream.flush().unwrap();
            let _ = release_body_rx.recv_timeout(Duration::from_secs(60));
            let _ = stream.write_all(b"hello");
        });
        let slow_body = transport.execute(slow_body_url, &FetchRequest::get(), || false);
        let _ = release_body_tx.send(());
        assert_eq!(slow_body, Err(FetchError::TimedOut));
        slow_body_server.join().unwrap();

        let (endless_url, endless_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            // Trickle one byte every 10 ms until the client hangs up: each
            // read succeeds well inside the read timeout and the 1 KiB body
            // limit is not reached before the 3 s total deadline, so only the
            // total wall-clock bound can end the exchange.
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                if stream.write_all(b"1\r\nx\r\n").is_err() || stream.flush().is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert_eq!(
            transport.execute(endless_url, &FetchRequest::get(), || false),
            Err(FetchError::TimedOut)
        );
        endless_server.join().unwrap();

        let (recovery_url, recovery_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        assert_eq!(
            transport.execute(recovery_url, &FetchRequest::get(), || false),
            Ok(FetchTransportOutcome::Complete(FetchResult {
                status: 204,
                text: String::new(),
                ..FetchResult::default()
            }))
        );
        recovery_server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_rejects_encoding_malformed_utf8_and_response() {
        use std::io::Write as _;

        let transport = FetchTransport::with_limits(test_fetch_limits(), None).unwrap();
        let (encoded_url, encoded_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx",
                )
                .unwrap();
        });
        assert_eq!(
            transport.execute(encoded_url, &FetchRequest::get(), || false),
            Err(FetchError::UnsupportedContentEncoding)
        );
        encoded_server.join().unwrap();

        let (utf8_url, utf8_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n\xff\xfe",
                )
                .unwrap();
        });
        // Undeclared non-UTF-8 bytes decode lossily and say so (mini-agent-nvnkx.327).
        let FetchTransportOutcome::Complete(lossy) = transport
            .execute(utf8_url, &FetchRequest::get(), || false)
            .expect("binary body is decoded lossily")
        else {
            panic!("expected a complete response");
        };
        assert!(lossy.lossy && !lossy.truncated, "{lossy:?}");
        assert!(lossy.text.contains('\u{fffd}'));
        utf8_server.join().unwrap();

        // A declared charset is honoured and is not lossy.
        let (latin_url, latin_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Length: 3\r\nConnection: close\r\n\r\nna\xef",
                )
                .unwrap();
        });
        let FetchTransportOutcome::Complete(latin) = transport
            .execute(latin_url, &FetchRequest::get(), || false)
            .unwrap()
        else {
            panic!("expected a complete response");
        };
        assert_eq!(latin.text, "na\u{ef}");
        assert!(!latin.lossy);
        latin_server.join().unwrap();

        let (malformed_url, malformed_server) = serve_fetch_once(|mut stream| {
            read_fetch_request(&mut stream);
            stream.write_all(b"not-http\r\n\r\n").unwrap();
        });
        assert!(matches!(
            transport.execute(malformed_url, &FetchRequest::get(), || false),
            Err(FetchError::RequestFailed(_))
        ));
        malformed_server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_transport_rejects_request_limits_and_cancellation_before_io() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicBool, Ordering};

        let transport = FetchTransport::with_limits(test_fetch_limits(), None).unwrap();
        let url = Url::parse("https://example.com/").unwrap();
        let mut request = FetchRequest::get();
        request.body = Some(vec![0; 1025]);
        assert_eq!(
            transport.execute(url.clone(), &request, || false),
            Err(FetchError::RequestBodyTooLarge)
        );

        let mut request = FetchRequest::get();
        request.headers.insert(
            reqwest::header::HeaderName::from_static("x-large"),
            reqwest::header::HeaderValue::from_str(&"x".repeat(256)).unwrap(),
        );
        assert_eq!(
            transport.execute(url.clone(), &request, || false),
            Err(FetchError::RequestHeadersTooLarge)
        );
        assert_eq!(
            transport.execute(url, &FetchRequest::get(), || true),
            Err(FetchError::Cancelled)
        );

        let cancellation = Arc::new(AtomicBool::new(false));
        let server_cancellation = cancellation.clone();
        let (cancel_url, cancel_server) = serve_fetch_once(move |mut stream| {
            read_fetch_request(&mut stream);
            server_cancellation.store(true, Ordering::Release);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .unwrap();
        });
        assert_eq!(
            transport.execute(cancel_url, &FetchRequest::get(), || {
                cancellation.load(Ordering::Acquire)
            }),
            Err(FetchError::Cancelled)
        );
        cancel_server.join().unwrap();
    }

    #[cfg(feature = "sandbox")]
    #[derive(Default)]
    struct FakeFetchResolver {
        responses: Mutex<std::collections::VecDeque<Result<Vec<SocketAddr>, FetchError>>>,
    }

    #[cfg(feature = "sandbox")]
    impl FakeFetchResolver {
        fn new(responses: Vec<Result<Vec<SocketAddr>, FetchError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
            }
        }
    }

    #[cfg(feature = "sandbox")]
    impl FetchResolver for FakeFetchResolver {
        fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _permission_bridge: &PermissionBridge,
        ) -> Result<Vec<SocketAddr>, FetchError> {
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("fake resolver response exhausted")
        }
    }

    #[cfg(feature = "sandbox")]
    #[derive(Default)]
    struct BlockingDnsLookup {
        active: std::sync::atomic::AtomicUsize,
        max_active: std::sync::atomic::AtomicUsize,
        released: Mutex<bool>,
        wake: Condvar,
    }

    #[cfg(feature = "sandbox")]
    impl BlockingDnsLookup {
        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.wake.notify_all();
        }

        fn active(&self) -> usize {
            self.active.load(Ordering::Acquire)
        }

        fn max_active(&self) -> usize {
            self.max_active.load(Ordering::Acquire)
        }
    }

    #[cfg(feature = "sandbox")]
    impl DnsLookup for BlockingDnsLookup {
        fn lookup(
            self: Arc<Self>,
            _host: String,
            _port: u16,
            permit: tokio::sync::OwnedSemaphorePermit,
        ) -> DnsLookupFuture {
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    struct ActiveLookup(Arc<BlockingDnsLookup>);

                    impl Drop for ActiveLookup {
                        fn drop(&mut self) {
                            self.0.active.fetch_sub(1, Ordering::AcqRel);
                        }
                    }

                    let _permit = permit;
                    let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
                    self.max_active.fetch_max(active, Ordering::AcqRel);
                    let _active = ActiveLookup(self.clone());
                    let mut released = self.released.lock().unwrap();
                    while !*released {
                        released = self.wake.wait(released).unwrap();
                    }
                    Ok(vec![public_address()])
                })
                .await
                .unwrap_or(Err(FetchError::DnsResolutionFailed))
            })
        }
    }

    /// Upper bound for wall-clock "eventually" waits in the DNS budget tests. It only bounds
    /// how long a broken invariant takes to fail; a passing run returns as soon as the
    /// observed state is reached, so it is generous enough for a loaded parallel test run.
    #[cfg(feature = "sandbox")]
    const DNS_TEST_SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

    /// Resolver timeout for the recovery lookup in the DNS budget tests. Recovery must prove
    /// that capacity came back, not race a short wall-clock deadline: under a loaded parallel
    /// run, acquiring the permit, scheduling the lookup task and starting its blocking worker
    /// can exceed the 50 ms timeout the tests use to provoke `TimedOut`.
    #[cfg(feature = "sandbox")]
    const DNS_TEST_RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);

    #[cfg(feature = "sandbox")]
    async fn wait_for_dns_activity(lookup: &BlockingDnsLookup, expected: usize) {
        tokio::time::timeout(DNS_TEST_SETTLE_TIMEOUT, async {
            while lookup.active() != expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("DNS activity did not reach the expected count");
    }

    #[cfg(all(feature = "sandbox", feature = "multithread"))]
    fn wait_for_dns_activity_blocking(lookup: &BlockingDnsLookup, expected: usize) {
        let deadline = Instant::now() + DNS_TEST_SETTLE_TIMEOUT;
        while lookup.active() != expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(lookup.active(), expected);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_resolver_accepts_bracketed_ipv6_literals() {
        let resolver = RuntimeFetchResolver::new(tokio::runtime::Handle::current());
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let addresses = resolver
            .resolve("[2606:4700:4700::1111]", 443, &owner.bridge())
            .expect("bracketed IPv6 literal resolves without DNS");
        assert_eq!(
            addresses,
            vec![SocketAddr::new(
                "2606:4700:4700::1111".parse().unwrap(),
                443
            )]
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_dns_budget_is_shared_across_resolver_instances() {
        let first = RuntimeFetchResolver::new(tokio::runtime::Handle::current());
        let second = RuntimeFetchResolver::new(tokio::runtime::Handle::current());

        assert!(Arc::ptr_eq(&first.budget, &second.budget));
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_dns_timeout_has_a_process_wide_live_lookup_bound_and_recovers() {
        let budget = Arc::new(tokio::sync::Semaphore::new(2));
        let lookup = Arc::new(BlockingDnsLookup::default());
        let resolver = Arc::new(RuntimeFetchResolver::with_lookup_for_test(
            tokio::runtime::Handle::current(),
            budget.clone(),
            lookup.clone(),
            Duration::from_millis(50),
        ));
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);

        let calls = (0..6)
            .map(|_| {
                let resolver = resolver.clone();
                let bridge = owner.bridge();
                tokio::task::spawn_blocking(move || resolver.resolve("example.com", 443, &bridge))
            })
            .collect::<Vec<_>>();

        wait_for_dns_activity(&lookup, 2).await;
        for call in calls {
            assert_eq!(
                call.await.expect("DNS resolve task panicked"),
                Err(FetchError::TimedOut)
            );
        }
        assert_eq!(lookup.active(), 2);
        assert_eq!(lookup.max_active(), 2);
        assert_eq!(budget.available_permits(), 0);

        lookup.release();
        wait_for_dns_activity(&lookup, 0).await;
        tokio::time::timeout(DNS_TEST_SETTLE_TIMEOUT, async {
            while budget.available_permits() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("DNS permits were not released after lookup completion");
        assert_eq!(budget.available_permits(), 2);

        // Recovery shares the same budget and lookup; only the caller's timeout is widened so a
        // slow scheduler cannot turn recovered capacity into `TimedOut`.
        drop(resolver);
        let recovery_resolver = RuntimeFetchResolver::with_lookup_for_test(
            tokio::runtime::Handle::current(),
            budget.clone(),
            lookup.clone(),
            DNS_TEST_RECOVERY_TIMEOUT,
        );
        let bridge = owner.bridge();
        let recovered = tokio::task::spawn_blocking(move || {
            recovery_resolver.resolve("example.com", 443, &bridge)
        })
        .await
        .expect("recovery resolve task panicked");
        assert_eq!(recovered, Ok(vec![public_address()]));
    }

    #[cfg(all(feature = "sandbox", feature = "multithread"))]
    #[test]
    fn js_fetch_dns_runtime_shutdown_does_not_release_live_os_lookup_capacity() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let lookup = Arc::new(BlockingDnsLookup::default());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let resolver = Arc::new(RuntimeFetchResolver::with_lookup_for_test(
            runtime.handle().clone(),
            budget.clone(),
            lookup.clone(),
            Duration::from_secs(1),
        ));
        let runtime_context = runtime.enter();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        drop(runtime_context);
        let bridge = owner.bridge();
        let first = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resolver.resolve("first.example", 443, &bridge)
            }))
        });

        wait_for_dns_activity_blocking(&lookup, 1);
        runtime.shutdown_timeout(Duration::from_millis(10));
        assert_eq!(lookup.active(), 1);
        assert_eq!(budget.available_permits(), 0);

        let replacement = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let replacement_resolver = Arc::new(RuntimeFetchResolver::with_lookup_for_test(
            replacement.handle().clone(),
            budget.clone(),
            lookup.clone(),
            Duration::from_millis(50),
        ));
        let bridge = owner.bridge();
        let blocked_resolver = replacement_resolver.clone();
        let blocked =
            std::thread::spawn(move || blocked_resolver.resolve("second.example", 443, &bridge));
        assert_eq!(blocked.join().unwrap(), Err(FetchError::TimedOut));
        assert_eq!(lookup.active(), 1);
        assert_eq!(lookup.max_active(), 1);
        assert_eq!(budget.available_permits(), 0);

        lookup.release();
        wait_for_dns_activity_blocking(&lookup, 0);
        let _ = first.join();
        let deadline = Instant::now() + DNS_TEST_SETTLE_TIMEOUT;
        while budget.available_permits() != 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(budget.available_permits(), 1);

        // Recovery shares the replacement runtime, budget and lookup; only the caller's timeout
        // is widened so a slow scheduler cannot turn recovered capacity into `TimedOut`.
        drop(replacement_resolver);
        let recovery_resolver = RuntimeFetchResolver::with_lookup_for_test(
            replacement.handle().clone(),
            budget.clone(),
            lookup.clone(),
            DNS_TEST_RECOVERY_TIMEOUT,
        );
        let bridge = owner.bridge();
        let recovered =
            std::thread::spawn(move || recovery_resolver.resolve("third.example", 443, &bridge))
                .join()
                .unwrap();
        assert_eq!(recovered, Ok(vec![public_address()]));
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_dns_timeout_prevents_destination_io_until_late_lookup_finishes() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let lookup = Arc::new(BlockingDnsLookup::default());
        let resolver = Arc::new(RuntimeFetchResolver::with_lookup_for_test(
            tokio::runtime::Handle::current(),
            budget.clone(),
            lookup.clone(),
            Duration::from_millis(50),
        ));
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let sender = Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())]));
        let executor = FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver,
            sender: sender.clone(),
            permission_bridge: owner.bridge(),
        };
        let call = tokio::task::spawn_blocking(move || {
            executor.execute("https://example.com/", &FetchRequest::get())
        });

        wait_for_dns_activity(&lookup, 1).await;
        assert_eq!(
            call.await.expect("timed-out fetch task panicked"),
            Err(FetchError::TimedOut)
        );
        assert_eq!(sender.call_count(), 0);
        assert_eq!(lookup.active(), 1);
        assert_eq!(budget.available_permits(), 0);

        lookup.release();
        wait_for_dns_activity(&lookup, 0).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while budget.available_permits() != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("timed-out DNS lookup did not release its permit after completion");
        assert_eq!(sender.call_count(), 0);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_dns_cancellation_keeps_lookup_budgeted_and_prevents_destination_io() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let lookup = Arc::new(BlockingDnsLookup::default());
        let resolver = Arc::new(RuntimeFetchResolver::with_lookup_for_test(
            tokio::runtime::Handle::current(),
            budget.clone(),
            lookup.clone(),
            Duration::from_secs(1),
        ));
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let sender = Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())]));
        let executor = FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver,
            sender: sender.clone(),
            permission_bridge: owner.bridge(),
        };
        let call = tokio::task::spawn_blocking(move || {
            executor.execute("https://example.com/", &FetchRequest::get())
        });

        wait_for_dns_activity(&lookup, 1).await;
        owner.shutdown();
        assert_eq!(
            call.await.expect("cancelled fetch task panicked"),
            Err(FetchError::Cancelled)
        );
        assert_eq!(sender.call_count(), 0);
        assert_eq!(lookup.active(), 1);
        assert_eq!(budget.available_permits(), 0);

        lookup.release();
        wait_for_dns_activity(&lookup, 0).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while budget.available_permits() != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled DNS lookup did not release its permit after completion");
        assert_eq!(budget.available_permits(), 1);
    }

    #[cfg(feature = "sandbox")]
    #[derive(Default)]
    struct FakeFetchSender {
        responses: Mutex<std::collections::VecDeque<Result<FetchTransportOutcome, FetchError>>>,
        calls: Mutex<Vec<(Url, Vec<SocketAddr>)>>,
    }

    #[cfg(feature = "sandbox")]
    impl FakeFetchSender {
        fn new(responses: Vec<Result<FetchTransportOutcome, FetchError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    #[cfg(feature = "sandbox")]
    impl FetchSender for FakeFetchSender {
        fn send(
            &self,
            url: Url,
            _request: &FetchRequest,
            addresses: &[SocketAddr],
            _permission_bridge: &PermissionBridge,
        ) -> Result<FetchTransportOutcome, FetchError> {
            self.calls.lock().unwrap().push((url, addresses.to_vec()));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("fake sender response exhausted")
        }
    }

    #[cfg(feature = "sandbox")]
    struct BlockingFetchSender {
        started: Arc<tokio::sync::Notify>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }

    #[cfg(feature = "sandbox")]
    impl FetchSender for BlockingFetchSender {
        fn send(
            &self,
            _url: Url,
            _request: &FetchRequest,
            _addresses: &[SocketAddr],
            _permission_bridge: &PermissionBridge,
        ) -> Result<FetchTransportOutcome, FetchError> {
            self.started.notify_one();
            let (released, wake) = &*self.release;
            let mut released = released.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            Ok(completed_fetch())
        }
    }

    #[cfg(feature = "sandbox")]
    fn fetch_permission(action: Action) -> PermCheck {
        let config = PermissionConfig {
            js_fetch: Some(ToolPerm::Simple(action)),
            doom_loop: Some(Action::Allow),
            ..PermissionConfig::default()
        };
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(std::env::current_dir().unwrap()),
                Some(vec!["standard".to_string()]),
            )
            .expect("valid permission test configuration"),
        ))
    }

    #[cfg(feature = "sandbox")]
    fn public_address() -> SocketAddr {
        "93.184.216.34:443".parse().unwrap()
    }

    #[cfg(feature = "sandbox")]
    fn completed_fetch() -> FetchTransportOutcome {
        FetchTransportOutcome::Complete(FetchResult {
            status: 200,
            text: "ok".to_string(),
            ..FetchResult::default()
        })
    }

    #[cfg(feature = "sandbox")]
    fn brokered_fetch(
        directory: &TempDir,
        tag: &str,
        responses: Vec<Result<FetchTransportOutcome, FetchError>>,
    ) -> (
        InvocationBroker<ParentHostEffectService>,
        EffectRequest,
        Arc<FakeFetchSender>,
        PermissionBridgeOwner,
    ) {
        let owner =
            PermissionBridgeOwner::new(Some(fetch_permission(Action::Allow)), None, STEP_TIMEOUT);
        let sender = Arc::new(FakeFetchSender::new(responses));
        let fetch = FetchEffectService {
            executor: Arc::new(FetchExecutor {
                policy: FetchPolicy::from_settings(None, false),
                resolver: Arc::new(FakeFetchResolver::new(vec![
                    Ok(vec![public_address()]),
                    Ok(vec![public_address()]),
                ])),
                sender: sender.clone(),
                permission_bridge: owner.bridge(),
            }),
            permission_bridge: owner.bridge(),
            runtime: tokio::runtime::Handle::current(),
            timeout: Duration::from_secs(1),
        };
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        )
        .with_fetch(fetch);
        let invocation = InvocationId::new(format!("fetch-{tag}")).unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: format!("call-{tag}"),
            },
            BTreeSet::from([HostCapability::Fetch]),
            Instant::now() + Duration::from_secs(10),
        );
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation: EffectOperation::Fetch {
                url: "https://example.com/start".to_string(),
                method: crate::extras::js::protocol::HttpMethod::Get,
                headers: Vec::new(),
                body: None,
            },
            console: Vec::new(),
        };
        let audit_root = directory.path().join(format!("audit-{tag}"));
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let broker = InvocationBroker::new(
            invocation,
            vec![grant],
            BTreeSet::from([HostCapability::Fetch]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        (broker, request, sender, owner)
    }

    #[cfg(any(unix, feature = "sandbox", feature = "skills"))]
    #[tokio::test]
    async fn brokered_discovery_is_workspace_bound_filtered_bounded_and_audited() {
        let directory = TempDir::new("js-write-permission");
        let workspace_root = directory.path().join("workspace");
        std::fs::create_dir_all(workspace_root.join("src/nested")).unwrap();
        std::fs::create_dir_all(workspace_root.join("ignored")).unwrap();
        std::fs::write(workspace_root.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::write(
            workspace_root.join("src/main.rs"),
            "fn main() { let Needle = true; }\n",
        )
        .unwrap();
        let long_match = format!("{}needle{}\n", "a".repeat(600), "z".repeat(600));
        std::fs::write(workspace_root.join("src/nested/lib.rs"), long_match).unwrap();
        std::fs::write(workspace_root.join("src/readme.txt"), "needle\n").unwrap();
        std::fs::write(workspace_root.join("ignored/secret.rs"), "needle secret\n").unwrap();
        std::fs::create_dir_all(workspace_root.join("many")).unwrap();
        for index in 0..=DISCOVERY_MAX_RESULTS {
            std::fs::write(
                workspace_root.join(format!("many/{index:04}.txt")),
                "bounded\n",
            )
            .unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = directory.path().join("outside.rs");
            std::fs::write(&outside, "needle outside\n").unwrap();
            symlink(outside, workspace_root.join("src/escape.rs")).unwrap();
        }

        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap());
        let permission = host_permission(workspace_root.clone(), Action::Allow, Action::Allow);
        let owner = PermissionBridgeOwner::new(Some(permission), None, STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace_root).with_workspace_binding(workspace),
                Duration::from_secs(2),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(2),
            ),
        );
        let invocation = InvocationId::new("discovery-effects").unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: "discovery-call".into(),
            },
            BTreeSet::from([HostCapability::ReadFile]),
            Instant::now() + Duration::from_secs(10),
        );
        let audit_root = directory.path().join("audit-discovery");
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let mut broker = InvocationBroker::new(
            invocation,
            vec![grant.clone()],
            BTreeSet::from([HostCapability::ReadFile]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        let request = |effect_ordinal, operation| EffectRequest {
            effect_ordinal,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation,
            console: Vec::new(),
        };

        let listed = broker
            .dispatch(
                request(
                    0,
                    EffectOperation::ListDir {
                        path: "src".into(),
                        include_ignored: false,
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        let EffectResult::ListDir {
            entries, truncated, ..
        } = listed
        else {
            panic!("unexpected list result: {listed:?}");
        };
        assert!(!truncated);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            // `escape.rs` is a symlink: listed by name, never followed.
            vec!["escape.rs", "main.rs", "nested", "readme.txt"]
        );

        let globbed = broker
            .dispatch(
                request(
                    1,
                    EffectOperation::Glob {
                        path: ".".into(),
                        pattern: "**/*.rs".into(),
                        include_ignored: false,
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            globbed,
            EffectResult::Glob {
                paths: vec!["src/main.rs".into(), "src/nested/lib.rs".into()],
                truncated: false,
                ignored: 1,
            }
        );

        let searched = broker
            .dispatch(
                request(
                    2,
                    EffectOperation::Grep {
                        path: ".".into(),
                        pattern: "needle".into(),
                        options: GrepOptions {
                            include: Some("**/*.rs".into()),
                            case_sensitive: false,
                            include_ignored: false,
                        },
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        let EffectResult::Grep {
            matches, truncated, ..
        } = searched
        else {
            panic!("unexpected grep result: {searched:?}");
        };
        assert!(!truncated);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].path, "src/main.rs");
        assert_eq!(matches[0].line, 1);
        assert_eq!(matches[1].path, "src/nested/lib.rs");
        assert!(matches[1].text.contains("needle"));
        assert!(matches[1].text.chars().count() <= 502);
        assert!(
            matches
                .iter()
                .all(|matched| !matched.text.contains("secret"))
        );

        let capped = broker
            .dispatch(
                request(
                    3,
                    EffectOperation::Glob {
                        path: "many".into(),
                        pattern: "*.txt".into(),
                        include_ignored: false,
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        let EffectResult::Glob {
            paths, truncated, ..
        } = capped
        else {
            panic!("unexpected capped glob result: {capped:?}");
        };
        assert_eq!(paths.len(), DISCOVERY_MAX_RESULTS);
        assert!(truncated);
        assert!(serde_json::to_vec(&paths).unwrap().len() < DISCOVERY_MAX_RESULT_BYTES);

        let records = broker.audit_records_for_test();
        assert_eq!(records.len(), 8);
        assert!(
            records
                .iter()
                .all(|record| record.capability == "read_file")
        );
    }

    /// Broker over a workspace-bound file service for the mini-agent-c1o7m
    /// regressions. `root` holds the audit store, outside the workspace.
    #[cfg(unix)]
    fn bound_file_broker(
        root: &Path,
        workspace_root: &Path,
        permission: Option<PermCheck>,
        tag: &str,
    ) -> (
        InvocationBroker<ParentHostEffectService>,
        InvocationGrant,
        PermissionBridgeOwner,
    ) {
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(workspace_root).unwrap());
        let owner = PermissionBridgeOwner::new(permission, None, Duration::from_millis(200));
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(workspace_root).with_workspace_binding(workspace),
                Duration::from_secs(2),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(2),
            ),
        );
        let invocation = InvocationId::new(format!("c1o7m-{tag}")).unwrap();
        let capabilities = BTreeSet::from([HostCapability::ReadFile, HostCapability::WriteFile]);
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: format!("c1o7m-{tag}-call"),
            },
            capabilities.clone(),
            Instant::now() + Duration::from_secs(10),
        );
        let audit_root = root.join(format!("audit-{tag}"));
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let broker = InvocationBroker::new(
            invocation,
            vec![grant.clone()],
            capabilities,
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        (broker, grant, owner)
    }

    #[cfg(unix)]
    fn c1o7m_request(
        grant: &InvocationGrant,
        effect_ordinal: u32,
        operation: EffectOperation,
    ) -> EffectRequest {
        EffectRequest {
            effect_ordinal,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation,
            console: Vec::new(),
        }
    }

    // mini-agent-c1o7m: `$HOME/...` and `~/...` effect targets are decided
    // bound-vs-ambient from the expanded path, like the built-in file tools,
    // so a bound workspace never resolves (or gains) a literal `$HOME`.
    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_file_effects_resolve_home_paths_from_the_expanded_path() {
        let directory = TempDir::new("js-write-permission");
        let base = directory.path().canonicalize().unwrap();
        let workspace_root = base.join("workspace");
        let home = base.join("home");
        std::fs::create_dir_all(workspace_root.join("$FOO")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("in.txt"), "from home").unwrap();
        let _home = crate::paths::ScopedTestHome::set(&home);
        let (mut broker, grant, _owner) = bound_file_broker(&base, &workspace_root, None, "home");

        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        0,
                        EffectOperation::ReadFile {
                            path: "$HOME/in.txt".into(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::ReadFile {
                content: "from home".into(),
            })
        );
        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        1,
                        EffectOperation::ReadFiles {
                            paths: vec!["$HOME/in.txt".into(), "~/in.txt".into()],
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::ReadFiles {
                contents: vec!["from home".into(), "from home".into()],
            })
        );
        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        2,
                        EffectOperation::WriteFile {
                            path: "$HOME/out.txt".into(),
                            content: "to home".into(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::WriteFile)
        );
        assert_eq!(
            std::fs::read_to_string(home.join("out.txt")).unwrap(),
            "to home"
        );
        let listed = broker
            .dispatch(
                c1o7m_request(
                    &grant,
                    3,
                    EffectOperation::ListDir {
                        path: "$HOME".into(),
                        include_ignored: false,
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        let EffectResult::ListDir { entries, .. } = listed else {
            panic!("unexpected list result: {listed:?}");
        };
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["in.txt", "out.txt"]
        );
        // Discovery outside the workspace reports the absolute path it read.
        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        4,
                        EffectOperation::Glob {
                            path: "~".into(),
                            pattern: "in.*".into(),
                            include_ignored: false,
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::Glob {
                paths: vec![home.join("in.txt").to_string_lossy().into_owned()],
                truncated: false,
                ignored: 0,
            })
        );
        // An unexpanded `$FOO` component stays a literal workspace path.
        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        5,
                        EffectOperation::WriteFile {
                            path: "$FOO/x.txt".into(),
                            content: "literal".into(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::WriteFile)
        );
        assert_eq!(
            std::fs::read_to_string(workspace_root.join("$FOO/x.txt")).unwrap(),
            "literal"
        );
        assert!(!workspace_root.join("$HOME").exists());
        assert!(!workspace_root.join("~").exists());

        // The test-only service entry points share the same decision.
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap());
        let owner = PermissionBridgeOwner::new(None, None, Duration::from_millis(200));
        let service = FileEffectService::new(
            owner.bridge(),
            AllowConfig::unrestricted(&workspace_root).with_workspace_binding(workspace),
            Duration::from_secs(2),
        );
        assert_eq!(
            service
                .read("$HOME/in.txt", PermCancellation::new())
                .await
                .unwrap(),
            "from home"
        );
        service
            .write(
                "$HOME/service.txt",
                "service".into(),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("service.txt")).unwrap(),
            "service"
        );
        assert!(!workspace_root.join("$HOME").exists());
    }

    // mini-agent-c1o7m: an expanded home target leaves the workspace, so it is
    // checked by the ambient (absolute-path) policy, not the bound one.
    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_home_path_write_is_checked_against_the_ambient_policy() {
        let directory = TempDir::new("js-write-permission");
        let base = directory.path().canonicalize().unwrap();
        let workspace_root = base.join("workspace");
        let home = base.join("home");
        // A literal `$HOME` directory in the workspace: the pre-fix raw-path
        // gate would have written into it through the bound capability.
        std::fs::create_dir_all(workspace_root.join("$HOME")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let _home = crate::paths::ScopedTestHome::set(&home);
        let config = PermissionConfig {
            write: Some(ToolPerm::Granular(
                [
                    ("**".to_string(), Action::Allow),
                    (format!("{}/**", home.display()), Action::Deny),
                ]
                .into(),
            )),
            external_directory: Some([(format!("{}/**", home.display()), Action::Allow)].into()),
            doom_loop: Some(Action::Allow),
            ..PermissionConfig::default()
        };
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace_root.clone()),
                Some(vec!["standard".to_string()]),
            )
            .unwrap(),
        ));
        let (mut broker, grant, _owner) =
            bound_file_broker(&base, &workspace_root, Some(permission), "ambient");
        let denied = broker
            .dispatch(
                c1o7m_request(
                    &grant,
                    0,
                    EffectOperation::WriteFile {
                        path: "$HOME/blocked.txt".into(),
                        content: "no".into(),
                    },
                ),
                PermCancellation::new(),
            )
            .await;
        assert!(denied.is_err(), "absolute-path deny must apply: {denied:?}");
        assert!(!home.join("blocked.txt").exists());
        assert!(!workspace_root.join("$HOME/blocked.txt").exists());
        // Control: the same policy allows an ordinary workspace write.
        assert_eq!(
            broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        1,
                        EffectOperation::WriteFile {
                            path: "ok.txt".into(),
                            content: "yes".into(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await,
            Ok(EffectResult::WriteFile)
        );
    }

    // mini-agent-c1o7m: JS discovery (list_dir, glob, grep) skips entries the
    // `read` path deny rules hide, for workspace-bound and absolute roots.
    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_discovery_omits_read_denied_entries() {
        let directory = TempDir::new("js-write-permission");
        let base = directory.path().canonicalize().unwrap();
        let workspace_root = base.join("workspace");
        std::fs::create_dir_all(workspace_root.join("config/secrets")).unwrap();
        std::fs::write(
            workspace_root.join("config/secrets/key.txt"),
            "needle key\n",
        )
        .unwrap();
        std::fs::write(workspace_root.join("config/token.txt"), "needle token\n").unwrap();
        std::fs::write(workspace_root.join("config/app.txt"), "needle app\n").unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("config/secrets/**".to_string(), Action::Deny),
                    ("config/token.txt".to_string(), Action::Deny),
                ]
                .into(),
            )),
            doom_loop: Some(Action::Allow),
            ..PermissionConfig::default()
        };
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace_root.clone()),
                Some(vec!["standard".to_string()]),
            )
            .unwrap(),
        ));
        let (mut broker, grant, _owner) =
            bound_file_broker(&base, &workspace_root, Some(permission), "deny");
        let absolute = workspace_root.to_string_lossy().into_owned();
        let mut ordinal = 0;
        for root in [".", absolute.as_str()] {
            let config_root = if root == "." {
                "config".to_string()
            } else {
                format!("{root}/config")
            };
            let listed = broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        ordinal,
                        EffectOperation::ListDir {
                            path: config_root,
                            include_ignored: false,
                        },
                    ),
                    PermCancellation::new(),
                )
                .await
                .unwrap();
            ordinal += 1;
            let EffectResult::ListDir { entries, .. } = listed else {
                panic!("unexpected list result: {listed:?}");
            };
            let names = entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>();
            assert!(names.contains(&"app.txt"), "{root}: {names:?}");
            assert!(!names.contains(&"token.txt"), "{root}: {names:?}");

            let globbed = broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        ordinal,
                        EffectOperation::Glob {
                            path: root.into(),
                            pattern: "**/*.txt".into(),
                            include_ignored: false,
                        },
                    ),
                    PermCancellation::new(),
                )
                .await
                .unwrap();
            ordinal += 1;
            assert_eq!(
                globbed,
                EffectResult::Glob {
                    paths: vec!["config/app.txt".into()],
                    truncated: false,
                    ignored: 0,
                },
                "{root}"
            );

            let searched = broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        ordinal,
                        EffectOperation::Grep {
                            path: root.into(),
                            pattern: "needle".into(),
                            options: GrepOptions::default(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await
                .unwrap();
            ordinal += 1;
            let EffectResult::Grep { matches, .. } = searched else {
                panic!("unexpected grep result: {searched:?}");
            };
            assert_eq!(
                matches
                    .iter()
                    .map(|matched| matched.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["config/app.txt"],
                "{root}"
            );
        }
    }

    // mini-agent-6v01f: a single-file grep `path` reuses the read capability and deny
    // rules; directories, siblings, symlinks and denied files keep their old behavior.
    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_grep_accepts_a_single_file_path_under_read_rules() {
        let directory = TempDir::new("js-grep-file");
        let base = directory.path().canonicalize().unwrap();
        let workspace_root = base.join("workspace");
        std::fs::create_dir_all(workspace_root.join("config")).unwrap();
        std::fs::create_dir_all(workspace_root.join("private/sub")).unwrap();
        std::fs::write(
            workspace_root.join("private/sub/data.txt"),
            "needle private\n",
        )
        .unwrap();
        std::fs::write(workspace_root.join("config/app.txt"), "x\nneedle app\n").unwrap();
        std::fs::write(
            workspace_root.join("config/sibling.txt"),
            "needle sibling\n",
        )
        .unwrap();
        std::fs::write(workspace_root.join("config/token.txt"), "needle token\n").unwrap();
        std::fs::write(base.join("outside.txt"), "needle outside\n").unwrap();
        std::os::unix::fs::symlink(
            base.join("outside.txt"),
            workspace_root.join("config/link.txt"),
        )
        .unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("config/token.txt".to_string(), Action::Deny),
                    ("private".to_string(), Action::Deny),
                ]
                .into(),
            )),
            doom_loop: Some(Action::Allow),
            ..PermissionConfig::default()
        };
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace_root.clone()),
                Some(vec!["standard".to_string()]),
            )
            .unwrap(),
        ));
        let (mut broker, grant, _owner) =
            bound_file_broker(&base, &workspace_root, Some(permission), "gfile");
        let absolute = workspace_root.join("config/app.txt");
        let mut ordinal = 0;
        let mut grep = async |path: String| {
            let result = broker
                .dispatch(
                    c1o7m_request(
                        &grant,
                        ordinal,
                        EffectOperation::Grep {
                            path,
                            pattern: "needle".into(),
                            options: GrepOptions::default(),
                        },
                    ),
                    PermCancellation::new(),
                )
                .await;
            ordinal += 1;
            result
        };
        for path in [
            "config/app.txt".to_string(),
            absolute.to_string_lossy().into_owned(),
        ] {
            let Ok(EffectResult::Grep {
                matches, truncated, ..
            }) = grep(path.clone()).await
            else {
                panic!("{path}: single-file grep must succeed");
            };
            assert!(!truncated);
            assert_eq!(matches.len(), 1, "{path}");
            assert_eq!(matches[0].path, "config/app.txt", "{path}");
            assert_eq!(matches[0].line, 2);
        }
        // A read-denied file is refused or hidden, never searched; a symlink is never followed.
        for path in ["config/token.txt", "config/link.txt"] {
            match grep(path.into()).await {
                Err(_) => {}
                Ok(EffectResult::Grep { matches, .. }) => assert!(matches.is_empty(), "{path}"),
                Ok(other) => panic!("{path}: {other:?}"),
            }
        }
        // Exact denied directories stay pruned when requested directly or
        // through a descendant directory/file, including absolute spellings.
        for path in ["private", "private/sub", "private/sub/data.txt"] {
            for target in [
                path.to_owned(),
                workspace_root.join(path).to_string_lossy().into_owned(),
            ] {
                match grep(target.clone()).await {
                    Err(_) => {}
                    Ok(EffectResult::Grep { matches, .. }) => {
                        assert!(matches.is_empty(), "{target}: {matches:?}")
                    }
                    Ok(other) => panic!("{target}: {other:?}"),
                }
            }
        }
        assert!(grep("config/missing.txt".into()).await.is_err(), "missing");
        let Ok(EffectResult::Grep { matches, .. }) = grep("config".into()).await else {
            panic!("directory grep must still work");
        };
        assert_eq!(
            matches.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
            vec!["config/app.txt", "config/sibling.txt"]
        );
    }

    // mini-agent-azgi7: files a JS grep cannot search faithfully are counted, never silent.
    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_grep_counts_skipped_files_and_decodes_non_utf8_lossily() {
        let directory = TempDir::new("js-grep-skipped");
        let base = directory.path().canonicalize().unwrap();
        let workspace_root = base.join("workspace");
        std::fs::create_dir_all(workspace_root.join("src")).unwrap();
        // Latin-1: the match is before the invalid byte, so lossy decoding finds it.
        std::fs::write(workspace_root.join("src/latin1.txt"), b"needle caf\xe9\n").unwrap();
        std::fs::write(workspace_root.join("src/utf8.txt"), "needle ok\n").unwrap();
        std::fs::write(workspace_root.join("src/blob.bin"), b"needle\0\0").unwrap();
        // Over the in-memory cap but text: streamed, with its match found.
        let mut big_text = "filler line\n".repeat(GREP_FILE_MAX_BYTES as usize / 12 + 1);
        big_text.push_str("needle at the end\n");
        std::fs::write(workspace_root.join("src/big.txt"), big_text).unwrap();
        let (mut broker, grant, _owner) = bound_file_broker(&base, &workspace_root, None, "gskip");
        let result = broker
            .dispatch(
                c1o7m_request(
                    &grant,
                    0,
                    EffectOperation::Grep {
                        path: "src".into(),
                        pattern: "needle".into(),
                        options: GrepOptions::default(),
                    },
                ),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        let EffectResult::Grep {
            matches,
            truncated,
            skipped,
            ..
        } = result
        else {
            panic!("unexpected result");
        };
        assert!(!truncated);
        assert_eq!(
            matches.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
            vec!["src/big.txt", "src/latin1.txt", "src/utf8.txt"]
        );
        assert!(matches[1].text.contains("needle caf"));
        assert_eq!(
            skipped,
            GrepSkipped {
                large: 0,
                binary: 1,
                non_utf8: 1,
                unreadable: 0
            }
        );
    }

    #[cfg(feature = "skills")]
    fn scoped_host_broker(
        directory: &TempDir,
        tag: &str,
        service: ParentHostEffectService,
        scope: CapabilityScope,
        operation: EffectOperation,
        session_allows_capability: bool,
    ) -> (InvocationBroker<ParentHostEffectService>, EffectRequest) {
        let invocation = InvocationId::new(format!("scoped-{tag}")).unwrap();
        let principal = GrantPrincipal::Skill {
            artifact_id: format!("artifact-{tag}"),
            export: "run".to_string(),
            invocation_id: invocation.to_string(),
        };
        let grant = InvocationGrant::issue_scoped_skill_with_resolver(
            invocation.clone(),
            principal,
            CapabilityManifest::new(CapabilityTier::SideEffecting, vec![scope]).unwrap(),
            Instant::now() + Duration::from_secs(10),
            crate::extras::js::broker::resolve_program_identity,
        )
        .unwrap();
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution {
                artifact_id: Some(format!("artifact-{tag}")),
                export: Some("run".to_string()),
            },
            operation,
            console: Vec::new(),
        };
        let capability = match &request.operation {
            EffectOperation::ReadFile { .. }
            | EffectOperation::ReadFiles { .. }
            | EffectOperation::ReadLines { .. }
            | EffectOperation::ListDir { .. }
            | EffectOperation::Glob { .. }
            | EffectOperation::Grep { .. } => HostCapability::ReadFile,
            EffectOperation::WriteFile { .. } => HostCapability::WriteFile,
            EffectOperation::Fetch { .. } | EffectOperation::FetchAll { .. } => {
                HostCapability::Fetch
            }
            EffectOperation::Spawn { .. } | EffectOperation::SpawnAll { .. } => {
                HostCapability::Spawn
            }
            EffectOperation::Result { .. }
            | EffectOperation::ScratchPut { .. }
            | EffectOperation::ScratchGet { .. }
            | EffectOperation::ScratchDelete { .. }
            | EffectOperation::ScratchKeys => HostCapability::SessionState,
            EffectOperation::ProposeSkill { .. } => HostCapability::ProposeSkill,
            EffectOperation::CallTool { .. } => HostCapability::CallTool,
        };
        let audit_root = directory.path().join(format!("audit-{tag}"));
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let session_allowed = if session_allows_capability {
            BTreeSet::from([capability])
        } else {
            BTreeSet::new()
        };
        let broker = InvocationBroker::new(
            invocation,
            vec![grant],
            session_allowed,
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        (broker, request)
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn discovery_prefix_denial_precedes_permission_and_traversal() {
        let directory = TempDir::new("js-write-permission");
        let workspace_root = directory.path().join("workspace");
        std::fs::create_dir_all(workspace_root.join("allowed")).unwrap();
        std::fs::create_dir_all(workspace_root.join("denied")).unwrap();
        std::fs::write(workspace_root.join("denied/secret.txt"), "secret").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap());
        let permission = host_permission(workspace_root.clone(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace_root).with_workspace_binding(workspace),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "discovery-prefix-denied",
            service,
            CapabilityScope::ReadFile {
                workspace_prefixes: vec!["allowed".into()],
            },
            EffectOperation::Glob {
                path: "denied".into(),
                pattern: "*.txt".into(),
                include_ignored: false,
            },
            true,
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::ManifestDenied)
        );
        assert!(ask_rx.try_recv().is_err());
        assert_eq!(broker.audit_records_for_test().len(), 1);
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn read_files_checks_every_manifest_path_before_permission_or_execution() {
        let directory = TempDir::new("js-write-permission");
        let workspace_root = directory.path().join("workspace");
        std::fs::create_dir_all(workspace_root.join("allowed")).unwrap();
        std::fs::create_dir_all(workspace_root.join("denied")).unwrap();
        std::fs::write(workspace_root.join("allowed/public.txt"), "public").unwrap();
        std::fs::write(workspace_root.join("denied/secret.txt"), "secret").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap());
        let permission = host_permission(workspace_root.clone(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(2);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace_root).with_workspace_binding(workspace),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "read-files-prefix-denied",
            service,
            CapabilityScope::ReadFile {
                workspace_prefixes: vec!["allowed".into()],
            },
            EffectOperation::ReadFiles {
                paths: vec!["allowed/public.txt".into(), "denied/secret.txt".into()],
            },
            true,
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::ManifestDenied)
        );
        assert!(ask_rx.try_recv().is_err());
        assert_eq!(broker.audit_records_for_test().len(), 1);
    }

    #[cfg(all(feature = "skills", unix))]
    #[tokio::test]
    async fn unavailable_snapshot_backend_preserves_manifest_then_session_denial_order() {
        for (tag, declared_program, session_allows_capability, expected) in [
            (
                "manifest-before-backend",
                "true",
                true,
                HostEffectError::ManifestDenied,
            ),
            (
                "session-before-backend",
                "printf",
                false,
                HostEffectError::SessionDenied,
            ),
        ] {
            let directory = TempDir::new("js-write-permission");
            let permission =
                host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
            let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
            let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
            let service = ParentHostEffectService::new(
                FileEffectService::new(
                    owner.bridge(),
                    AllowConfig::unrestricted(directory.path()),
                    Duration::from_secs(1),
                ),
                SpawnEffectService::new(
                    Sandbox::new(false, "bwrap"),
                    owner.bridge(),
                    Duration::from_secs(1),
                ),
            );
            let (mut broker, request) = scoped_host_broker(
                &directory,
                tag,
                service,
                CapabilityScope::Spawn {
                    programs: vec![declared_program.to_string()],
                },
                EffectOperation::Spawn {
                    program: "printf".to_string(),
                    arguments: vec!["must-not-run".to_string()],
                    options: Default::default(),
                },
                session_allows_capability,
            );

            assert_eq!(
                broker.dispatch(request, PermCancellation::new()).await,
                Err(expected)
            );
            assert!(ask_rx.try_recv().is_err(), "denial reached permission");
            assert_eq!(broker.audit_records_for_test().len(), 1);
        }
    }

    #[cfg(all(feature = "skills", unix))]
    #[tokio::test]
    async fn scoped_capability_intersection_real_host_file_scope_is_symlink_and_race_safe() {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new("js-write-permission");
        let workspace = directory.path().join("workspace");
        let allowed = workspace.join("allowed");
        let denied = workspace.join("denied");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        let denied_target = denied.join("secret.txt");
        std::fs::write(&denied_target, "secret").unwrap();
        let escape_link = workspace.join("looks-allowed.txt");
        symlink(&denied_target, &escape_link).unwrap();

        let permission = host_permission(workspace.clone(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(2);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "symlink-denied",
            service,
            CapabilityScope::ReadFile {
                workspace_prefixes: vec!["allowed".to_string()],
            },
            EffectOperation::ReadFile {
                path: escape_link.to_string_lossy().into_owned(),
            },
            true,
        );
        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::ManifestDenied)
        );
        assert!(
            ask_rx.try_recv().is_err(),
            "manifest denial reached permission"
        );
        assert_eq!(broker.audit_records_for_test().len(), 1);

        let source = allowed.join("source.txt");
        let original = allowed.join("original.txt");
        std::fs::write(&source, "approved identity").unwrap();
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "race-denied",
            service,
            CapabilityScope::ReadFile {
                workspace_prefixes: vec!["allowed".to_string()],
            },
            EffectOperation::ReadFile {
                path: source.to_string_lossy().into_owned(),
            },
            true,
        );
        let dispatch = tokio::spawn(async move {
            let result = broker.dispatch(request, PermCancellation::new()).await;
            (result, broker)
        });
        let prompt = ask_rx
            .recv()
            .await
            .expect("read should request permission")
            .into_permission();
        std::fs::rename(&source, &original).unwrap();
        symlink(&denied_target, &source).unwrap();
        prompt.reply.send(UserDecision::AllowOnce).unwrap();
        let (result, broker) = dispatch.await.unwrap();
        assert_eq!(result, Err(HostEffectError::InvalidTarget));
        let records = broker.audit_records_for_test();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].state, AuditState::Intent);
        assert_eq!(records[1].state, AuditState::Completed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn brokered_spawn_prepares_the_executable_only_after_permission() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDir::new("js-write-permission");
        let executable = directory.path().join("approved-command");
        let replacement = directory.path().join("replacement-command");
        let marker = directory.path().join("spawned-version");
        let script = |label: &str| {
            format!(
                "#!/bin/sh\nprintf '%s' '{label}' > '{}'\n",
                marker.to_string_lossy()
            )
        };
        std::fs::write(&executable, script("approved")).unwrap();
        std::fs::write(&replacement, script("replacement")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700)).unwrap();

        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let invocation = InvocationId::new("spawn-ask-replacement").unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: "spawn-replacement".into(),
            },
            BTreeSet::from([HostCapability::Spawn]),
            Instant::now() + Duration::from_secs(10),
        );
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation: EffectOperation::Spawn {
                program: executable.to_string_lossy().into_owned(),
                arguments: vec![],
                options: Default::default(),
            },
            console: Vec::new(),
        };
        let audit_root = directory.path().join("audit-spawn-replacement");
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let mut broker = InvocationBroker::new(
            invocation,
            vec![grant],
            BTreeSet::from([HostCapability::Spawn]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        let dispatch = tokio::spawn(async move {
            let result = broker.dispatch(request, PermCancellation::new()).await;
            (result, broker)
        });
        let prompt = ask_rx
            .recv()
            .await
            .expect("spawn should request permission")
            .into_permission();
        std::fs::rename(&replacement, &executable).unwrap();
        prompt.reply.send(UserDecision::AllowOnce).unwrap();

        let (result, broker) = dispatch.await.unwrap();
        assert!(matches!(
            result,
            Ok(EffectResult::Spawn { exit_code: 0, .. })
        ));
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "replacement");
        assert_eq!(broker.audit_records_for_test().len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a real Linux bubblewrap backend"]
    async fn linux_spawn_executes_sealed_script_snapshot_after_in_place_overwrite() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDir::new("js-write-permission");
        let executable = directory.path().join("approved-command");
        std::fs::write(&executable, "#!/bin/sh\nprintf approved").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let prepared =
            PreparedSpawnEffect::capture(executable.to_string_lossy().as_ref(), Vec::new(), true)
                .unwrap();
        let PreparedSpawnTarget::SealedSnapshot(snapshot) = &prepared.target else {
            panic!("Linux immutable capture must produce a sealed snapshot");
        };
        verify_executable_snapshot_seals(snapshot).unwrap();
        let sandbox = Sandbox::new(true, "bwrap").with_shell("/definitely/not-a-shell");
        let mut command = sandbox
            .wrap_command_with_executable_snapshot(&prepared.program, &prepared.arguments)
            .unwrap();
        provide_snapshot_fd(&mut command, snapshot).unwrap();

        std::fs::write(&executable, "#!/bin/sh\nprintf replacement").unwrap();
        let output = sandbox
            .output_built_command_with_limits(
                command,
                CommandLimits {
                    timeout: Duration::from_secs(1),
                    stdout_bytes: 1024,
                    stderr_bytes: 1024,
                    combined_bytes: 2048,
                },
            )
            .await
            .unwrap();
        assert_eq!(output.status, CommandStatus::Completed);
        assert_eq!(output.stdout, b"approved");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a real Linux bubblewrap backend"]
    async fn linux_spawn_executes_sealed_elf_snapshot_without_a_shell() {
        let prepared = PreparedSpawnEffect::capture(
            "sh",
            vec![
                "-c".to_string(),
                "test ! -e /proc/self/fd/3 || exit 70; /bin/sh -c 'test ! -e /proc/self/fd/3' || exit 71; printf elf-snapshot".to_string(),
            ],
            true,
        )
        .unwrap();
        let PreparedSpawnTarget::SealedSnapshot(snapshot) = &prepared.target else {
            panic!("Linux immutable capture must produce a sealed snapshot");
        };
        let sandbox = Sandbox::new(true, "bwrap").with_shell("/definitely/not-a-shell");
        let mut command = sandbox
            .wrap_command_with_executable_snapshot(&prepared.program, &prepared.arguments)
            .unwrap();
        provide_snapshot_fd(&mut command, snapshot).unwrap();
        let output = sandbox
            .output_built_command_with_limits(
                command,
                CommandLimits {
                    timeout: Duration::from_secs(1),
                    stdout_bytes: 1024,
                    stderr_bytes: 1024,
                    combined_bytes: 2048,
                },
            )
            .await
            .unwrap();
        assert_eq!(output.status, CommandStatus::Completed);
        assert_eq!(output.stdout, b"elf-snapshot");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a real Linux bubblewrap backend"]
    async fn linux_spawn_multicall_utility_runs_from_sealed_snapshot() {
        let version = std::process::Command::new("printf")
            .arg("--version")
            .output();
        let is_uutils = version
            .map(|output| String::from_utf8_lossy(&output.stdout).contains("uutils"))
            .unwrap_or(false);
        if !is_uutils {
            eprintln!("skipping: PATH printf is not uutils coreutils");
            return;
        }
        let prepared =
            PreparedSpawnEffect::capture("printf", vec!["multicall-%s".into(), "ok".into()], true)
                .unwrap();
        let PreparedSpawnTarget::SealedSnapshot(snapshot) = &prepared.target else {
            panic!("Linux immutable capture must produce a sealed snapshot");
        };
        let sandbox = Sandbox::new(true, "bwrap").with_shell("/definitely/not-a-shell");
        let mut command = sandbox
            .wrap_command_with_executable_snapshot(&prepared.program, &prepared.arguments)
            .unwrap();
        provide_snapshot_fd(&mut command, snapshot).unwrap();
        let output = sandbox
            .output_built_command_with_limits(
                command,
                CommandLimits {
                    timeout: Duration::from_secs(5),
                    stdout_bytes: 1024,
                    stderr_bytes: 1024,
                    combined_bytes: 2048,
                },
            )
            .await
            .unwrap();
        assert_eq!(output.status, CommandStatus::Completed);
        assert_eq!(output.stdout, b"multicall-ok");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires native Linux namespaces and descriptor-capable bubblewrap"]
    #[allow(unsafe_code)]
    async fn linux_native_bound_snapshot_original_slot_197_keeps_image_and_closes_authority() {
        use crate::sandbox::linux_workspace_tests::{
            bound, plain_repository, protected_script, required_backend,
        };
        use std::os::fd::{AsRawFd, FromRawFd};
        required_backend();
        let owned = crate::tests::OwnedTestDirectory::new("bound-snapshot-native");
        let workspace = plain_repository(owned.path(), "repo");
        std::fs::write(workspace.join("README.md"), "original").unwrap();
        let cache = owned.path().join("runtime-cache");
        crate::fs::ensure_private_directory(&cache).unwrap();
        let mut script = protected_script(&workspace, &workspace);
        script.push_str("test ! -e /proc/self/fd/3 || exit 31; printf SNAPSHOT_IMAGE_PASS");
        // The primary immutable image is env (not a configured shell).
        let prepared = PreparedSpawnEffect::capture(
            "/usr/bin/env",
            vec!["/bin/sh".into(), "-c".into(), script],
            true,
        )
        .unwrap();
        let PreparedSpawnTarget::SealedSnapshot(original) = &prepared.target else {
            panic!("expected sealed Linux image");
        };
        // Do not clobber an existing parent-owned fd. A focused native row
        // owns its test process and forces the lowest available slot to 197.
        let descriptor = unsafe { libc::fcntl(original.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 197) };
        assert!(descriptor >= 0);
        let snapshot = unsafe { std::fs::File::from_raw_fd(descriptor) };
        assert_eq!(
            snapshot.as_raw_fd(),
            197,
            "native fixture must own reserved slot 197"
        );
        verify_executable_snapshot_seals(&snapshot).unwrap();
        let sandbox = bound(&workspace, &cache).with_shell("/definitely/not-a-shell");
        let mut command = sandbox
            .wrap_command_with_executable_snapshot(&prepared.program, &prepared.arguments)
            .unwrap();
        provide_snapshot_fd(&mut command, &snapshot).unwrap();
        let output = sandbox
            .output_built_command_with_limits(command, crate::sandbox::DEFAULT_COMMAND_LIMITS)
            .await
            .unwrap();
        assert_eq!(output.status, CommandStatus::Completed);
        assert!(
            output.exit_status.is_some_and(|status| status.success()),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"/workspace is literal output, not a replacement token\nNATIVE_REAL_PATH_PASSSNAPSHOT_IMAGE_PASS");
        assert_eq!(
            std::fs::read(workspace.join("created.txt")).unwrap(),
            b"shared"
        );
        verify_executable_snapshot_seals(&snapshot).unwrap();
    }

    /// mini-agent-wp7t6: control-byte output at the raw caps escapes six-fold on the wire. The
    /// executed command must come back as a truncated Spawn result whose response frame fits,
    /// never as an unframeable result that the supervisor would report as a protocol fault.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a real Linux bubblewrap backend"]
    async fn linux_spawn_escape_heavy_output_is_truncated_within_the_frame_limit() {
        use crate::extras::js::protocol::{
            BuildIdentity, EffectResponse, MAX_FRAME_BYTES, ParentFrame, WireFrame, write_frame,
        };

        let directory = TempDir::new("js-write-permission");
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Allow, Action::Allow);
        // Build the owner first so the channel's item type is inferred from
        // `PermissionBridgeOwner::new` before the approvals task uses it; this
        // test only compiles on Linux, where inference from the task alone failed.
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let approvals = tokio::spawn(async move {
            while let Some(prompt) = ask_rx.recv().await {
                let prompt = prompt.into_permission();
                let _ = prompt.reply.send(UserDecision::AllowOnce);
            }
        });
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(true, "bwrap"),
                owner.bridge(),
                Duration::from_secs(30),
            ),
        );
        let invocation = InvocationId::new("spawn-escape-heavy-output").unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: "spawn-escape-heavy-output".into(),
            },
            BTreeSet::from([HostCapability::Spawn]),
            Instant::now() + Duration::from_secs(60),
        );
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation: EffectOperation::Spawn {
                program: "sh".into(),
                arguments: vec![
                    "-c".into(),
                    "head -c 1048576 /dev/zero; head -c 600000 /dev/zero >&2".into(),
                ],
                options: Default::default(),
            },
            console: Vec::new(),
        };
        let audit_root = directory.path().join("audit-spawn-escape-heavy-output");
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let mut broker = InvocationBroker::new(
            invocation.clone(),
            vec![grant],
            BTreeSet::from([HostCapability::Spawn]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        let result = broker
            .dispatch(request, PermCancellation::new())
            .await
            .expect("escape-heavy spawn should complete");
        drop(broker);
        drop(owner);
        approvals.abort();

        let EffectResult::Spawn {
            stdout,
            stdout_truncated,
            ..
        } = &result
        else {
            panic!("expected a Spawn result, got {result:?}");
        };
        assert!(*stdout_truncated);
        assert!(!stdout.is_empty() && stdout.bytes().all(|byte| byte == 0));
        let frame = WireFrame::invocation(
            BuildIdentity::current(),
            invocation,
            1,
            ParentFrame::EffectResponse(EffectResponse {
                effect_ordinal: 0,
                result,
                approval_wait_ms: u64::MAX,
            }),
        );
        let mut encoded = Vec::new();
        write_frame(&mut encoded, &frame).expect("spawn response must fit one worker frame");
        assert!(encoded.len() < MAX_FRAME_BYTES);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a real Linux bubblewrap backend"]
    async fn linux_spawn_in_place_overwrite_during_ask_snapshots_post_authorization_bytes() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDir::new("js-write-permission");
        let executable = directory.path().join("approved-command");
        std::fs::write(&executable, "#!/bin/sh\nprintf original-snapshot").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(true, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let invocation = InvocationId::new("spawn-ask-in-place-overwrite").unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: "spawn-snapshot-overwrite".into(),
            },
            BTreeSet::from([HostCapability::Spawn]),
            Instant::now() + Duration::from_secs(10),
        );
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation: EffectOperation::Spawn {
                program: executable.to_string_lossy().into_owned(),
                arguments: vec![],
                options: Default::default(),
            },
            console: Vec::new(),
        };
        let audit_root = directory.path().join("audit-spawn-snapshot-overwrite");
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let mut broker = InvocationBroker::new(
            invocation,
            vec![grant],
            BTreeSet::from([HostCapability::Spawn]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();
        let dispatch = tokio::spawn(async move {
            let result = broker.dispatch(request, PermCancellation::new()).await;
            (result, broker)
        });
        let prompt = ask_rx
            .recv()
            .await
            .expect("spawn should block at Ask")
            .into_permission();
        // The canonical broker order authorizes the bounded raw argv before opening the target.
        // Bytes replaced while Ask is pending therefore become the post-authorization snapshot;
        // execution must use that sealed snapshot rather than reopening the path later.
        std::fs::write(&executable, "#!/bin/sh\nprintf replacement-bytes").unwrap();
        prompt.reply.send(UserDecision::AllowOnce).unwrap();
        let (result, broker) = dispatch.await.unwrap();
        assert!(matches!(
            result,
            Ok(EffectResult::Spawn { stdout, exit_code: 0, .. })
                if stdout == "replacement-bytes"
        ));
        assert_eq!(broker.audit_records_for_test().len(), 2);
    }

    #[cfg(target_os = "linux")]
    fn open_spawn_snapshot_count(name: &str) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                std::fs::read_link(entry.path())
                    .map(|target| target.to_string_lossy().contains(name))
                    .unwrap_or(false)
            })
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_oversized_snapshot_failure_closes_the_memfd() {
        let directory = TempDir::new("js-write-permission");
        let executable = directory.path().join("oversized-command");
        let file = std::fs::File::create(&executable).unwrap();
        file.set_len(crate::extras::js::broker::MAX_SPAWN_EXECUTABLE_BYTES + 1)
            .unwrap();
        drop(file);
        let mut source = std::fs::File::open(&executable).unwrap();
        let control =
            ExecutablePreparationControl::new_for_test(Instant::now() + Duration::from_secs(30));
        let name = "memfd:mini-agent-spawn-oversized-test";
        let before = open_spawn_snapshot_count(name);
        assert!(matches!(
            create_sealed_executable_snapshot_named(
                &mut source,
                &control,
                c"mini-agent-spawn-oversized-test"
            ),
            Err(EffectServiceError::OutputLimit)
        ));
        let after = open_spawn_snapshot_count(name);
        assert_eq!(after, before, "failed snapshot capture leaked a descriptor");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_bwrap_construction_failure_closes_snapshot_without_spawning() {
        let mut prepared = PreparedSpawnEffect::capture("printf", Vec::new(), true).unwrap();
        let PreparedSpawnTarget::SealedSnapshot(snapshot) = &mut prepared.target else {
            panic!("immutable capture must own a sealed snapshot");
        };
        let snapshot_dropped = snapshot.observe_drop();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let service = SpawnEffectService::new(
            Sandbox::new(true, "__unavailable_snapshot_backend__"),
            owner.bridge(),
            Duration::from_secs(1),
        );
        assert!(matches!(
            service.execute_prepared(prepared, owner.bridge()).await,
            Err(EffectServiceError::BackendFailure)
        ));
        assert!(
            snapshot_dropped.load(std::sync::atomic::Ordering::Acquire),
            "failed bwrap construction retained its sealed snapshot"
        );
    }

    #[cfg(all(feature = "skills", target_os = "linux"))]
    #[tokio::test]
    async fn learned_skill_spawn_fails_closed_on_linux_without_snapshot_backend() {
        let directory = TempDir::new("js-write-permission");
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "linux-disabled-spawn",
            service,
            CapabilityScope::Spawn {
                programs: vec!["printf".to_string()],
            },
            EffectOperation::Spawn {
                program: "printf".to_string(),
                arguments: vec!["denied".to_string()],
                options: Default::default(),
            },
            true,
        );
        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::BackendFailure)
        );
        assert!(ask_rx.try_recv().is_err());
        assert_eq!(broker.audit_records_for_test().len(), 1);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn model_authored_spawn_remains_available_without_identity_preserving_dispatch() {
        let directory = TempDir::new("js-write-permission");
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let invocation = InvocationId::new("model-spawn-non-preserving").unwrap();
        let grant = InvocationGrant::issue(
            invocation.clone(),
            GrantPrincipal::ModelAuthored {
                tool_call_id: "model-spawn".into(),
            },
            BTreeSet::from([HostCapability::Spawn]),
            Instant::now() + Duration::from_secs(10),
        );
        let request = EffectRequest {
            effect_ordinal: 0,
            grant_id: grant.grant_id().clone(),
            advisory: AdvisoryAttribution::default(),
            operation: EffectOperation::Spawn {
                program: "printf".into(),
                arguments: vec!["available".into()],
                options: Default::default(),
            },
            console: Vec::new(),
        };
        let audit_root = directory.path().join("audit-model-spawn");
        let audit = EffectAudit::open(
            AppPaths {
                config_dir: audit_root.join("config"),
                data_dir: audit_root.join("data"),
                local_data_dir: audit_root.join("local"),
                state_dir: audit_root.join("state"),
                cache_dir: audit_root.join("cache"),
                credentials_dir: audit_root.join("credentials"),
                project_dir: None,
            }
            .effect_audit(),
        )
        .unwrap();
        let mut broker = InvocationBroker::new(
            invocation,
            vec![grant],
            BTreeSet::from([HostCapability::Spawn]),
            service,
            Arc::new(Mutex::new(audit)),
        )
        .unwrap();

        let dispatch = tokio::spawn(async move {
            let result = broker.dispatch(request, PermCancellation::new()).await;
            (result, broker)
        });
        let prompt = ask_rx
            .recv()
            .await
            .expect("model spawn should reach Ask")
            .into_permission();
        prompt.reply.send(UserDecision::AllowOnce).unwrap();
        let (result, broker) = dispatch.await.unwrap();
        let result = result.unwrap();
        assert!(matches!(
            result,
            EffectResult::Spawn {
                stdout,
                exit_code: 0,
                ..
            } if stdout == "available"
        ));
        assert_eq!(broker.audit_records_for_test().len(), 2);
    }

    #[cfg(all(feature = "skills", target_os = "macos"))]
    #[tokio::test]
    async fn learned_skill_spawn_fails_closed_on_macos_before_permission() {
        let directory = TempDir::new("js-write-permission");
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "macos-spawn-denied",
            service,
            CapabilityScope::Spawn {
                programs: vec!["printf".into()],
            },
            EffectOperation::Spawn {
                program: "printf".into(),
                arguments: vec!["must-not-run".into()],
                options: Default::default(),
            },
            true,
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::BackendFailure)
        );
        assert!(ask_rx.try_recv().is_err());
        assert_eq!(broker.audit_records_for_test().len(), 1);
    }

    #[cfg(all(feature = "skills", windows))]
    #[tokio::test]
    async fn learned_skill_spawn_fails_closed_on_windows_before_permission() {
        let directory = TempDir::new("js-write-permission");
        let permission =
            host_permission(directory.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(Some(permission), Some(ask_tx), STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(directory.path()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "windows-spawn-denied",
            service,
            CapabilityScope::Spawn {
                programs: vec!["cmd".into()],
            },
            EffectOperation::Spawn {
                program: "cmd".into(),
                arguments: vec!["/C".into(), "exit".into(), "0".into()],
                options: Default::default(),
            },
            true,
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::BackendFailure)
        );
        assert!(ask_rx.try_recv().is_err());
        assert_eq!(broker.audit_records_for_test().len(), 1);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_brokered_fetch_redirect_has_no_unaudited_second_send() {
        let directory = TempDir::new("js-write-permission");
        let redirect = Url::parse("https://example.com/redirected").unwrap();
        let (mut broker, request, sender, _owner) = brokered_fetch(
            &directory,
            "redirect",
            vec![
                Ok(FetchTransportOutcome::Redirect(redirect)),
                Ok(completed_fetch()),
            ],
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::TargetDenied)
        );
        assert_eq!(
            sender.call_count(),
            1,
            "redirect send was not independently audited"
        );
        let records = broker.audit_records_for_test();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].state, AuditState::Intent);
        assert_eq!(records[1].state, AuditState::Completed);

        let (mut broker, request, sender, _owner) = brokered_fetch(
            &directory,
            "redirect-audit-failure",
            vec![Ok(FetchTransportOutcome::Redirect(
                Url::parse("https://example.com/redirected").unwrap(),
            ))],
        );
        broker.fail_next_audit_durability_for_test(AuditFailurePoint::Append);
        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::AuditFailure)
        );
        assert_eq!(
            sender.call_count(),
            0,
            "audit failure reached the redirect chain"
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_brokered_fetch_persists_real_outcome_unknown() {
        let directory = TempDir::new("js-write-permission");
        let (mut broker, request, sender, _owner) = brokered_fetch(
            &directory,
            "outcome-unknown",
            vec![Err(FetchError::OutcomeUnknown)],
        );

        assert_eq!(
            broker.dispatch(request, PermCancellation::new()).await,
            Err(HostEffectError::OutcomeUnknown)
        );
        assert_eq!(sender.call_count(), 1);
        let records = broker.audit_records_for_test();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].state, AuditState::Intent);
        assert_eq!(records[1].state, AuditState::OutcomeUnknown);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn worker_effect_cancellation_bounds_fetch_and_recovers_after_target_error() {
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let sender = Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())]));
        let service = FetchEffectService {
            executor: Arc::new(FetchExecutor {
                policy: FetchPolicy::from_settings(None, false),
                resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
                sender: sender.clone(),
                permission_bridge: owner.bridge(),
            }),
            permission_bridge: owner.bridge(),
            runtime: tokio::runtime::Handle::current(),
            timeout: Duration::from_secs(1),
        };

        assert_eq!(
            service
                .execute(
                    "not a url".to_string(),
                    FetchRequest::get(),
                    PermCancellation::new(),
                )
                .await,
            Err(FetchError::InvalidUrl)
        );
        let cancellation = PermCancellation::new();
        cancellation.cancel();
        assert_eq!(
            service
                .execute(
                    "https://example.com/".to_string(),
                    FetchRequest::get(),
                    cancellation,
                )
                .await,
            Err(FetchError::Cancelled)
        );
        assert_eq!(
            service
                .execute(
                    "https://example.com/".to_string(),
                    FetchRequest::get(),
                    PermCancellation::new(),
                )
                .await,
            Ok(FetchResult {
                status: 200,
                text: "ok".to_string(),
                ..FetchResult::default()
            })
        );
        assert_eq!(sender.call_count(), 1);
    }

    #[cfg(feature = "sandbox")]
    async fn run_fake_fetch(
        policy: FetchPolicy,
        resolution: Vec<Result<Vec<SocketAddr>, FetchError>>,
        responses: Vec<Result<FetchTransportOutcome, FetchError>>,
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        permission_timeout: Duration,
        raw_url: &str,
    ) -> (Result<FetchResult, FetchError>, Arc<FakeFetchSender>) {
        run_fake_fetch_request(
            policy,
            resolution,
            responses,
            permission,
            ask_tx,
            permission_timeout,
            raw_url,
            FetchRequest::get(),
        )
        .await
    }

    #[cfg(feature = "sandbox")]
    #[allow(clippy::too_many_arguments)]
    async fn run_fake_fetch_request(
        policy: FetchPolicy,
        resolution: Vec<Result<Vec<SocketAddr>, FetchError>>,
        responses: Vec<Result<FetchTransportOutcome, FetchError>>,
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        permission_timeout: Duration,
        raw_url: &str,
        request: FetchRequest,
    ) -> (Result<FetchResult, FetchError>, Arc<FakeFetchSender>) {
        let owner = PermissionBridgeOwner::new(Some(permission), ask_tx, permission_timeout);
        let sender = Arc::new(FakeFetchSender::new(responses));
        let executor = FetchExecutor {
            policy,
            resolver: Arc::new(FakeFetchResolver::new(resolution)),
            sender: sender.clone(),
            permission_bridge: owner.bridge(),
        };
        let raw_url = raw_url.to_string();
        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            executor.execute(&raw_url, &request)
        })
        .await
        .expect("fake fetch task panicked");
        (result, sender)
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_host_call_bounds_dispatched_request_and_leaves_js_context_usable() {
        use futures::FutureExt;
        let outer_timeout = Duration::from_secs(60);
        let (settled_tx, settled_rx) = tokio::sync::oneshot::channel();
        struct OwnedSender {
            sender: BlockingFetchSender,
            settled: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        }
        impl FetchSender for OwnedSender {
            fn send(
                &self,
                url: Url,
                request: &FetchRequest,
                addresses: &[SocketAddr],
                bridge: &PermissionBridge,
            ) -> Result<FetchTransportOutcome, FetchError> {
                let result = self.sender.send(url, request, addresses, bridge);
                if let Some(done) = self.settled.lock().unwrap().take() {
                    let _ = done.send(());
                }
                result
            }
        }
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let owner =
            PermissionBridgeOwner::new(Some(fetch_permission(Action::Allow)), None, STEP_TIMEOUT);
        let executor = Arc::new(FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
            sender: Arc::new(OwnedSender {
                sender: BlockingFetchSender {
                    started: started.clone(),
                    release: release.clone(),
                },
                settled: Mutex::new(Some(settled_tx)),
            }),
            permission_bridge: owner.bridge(),
        });
        let wait_pending = Arc::new(tokio::sync::Notify::new());
        let fetch = make_fetch_with_timeout_observed(
            owner.bridge(),
            tokio::runtime::Handle::current(),
            executor,
            outer_timeout,
            Some(wait_pending.clone()),
        );

        let mut host_call = Some(tokio::task::spawn_blocking(move || {
            let _owner = owner;
            let runtime = rquickjs::Runtime::new().expect("create QuickJS runtime");
            let context = Context::full(&runtime).expect("create QuickJS context");
            context.with(|ctx| {
                ctx.globals()
                    .set("fetch", Func::from(fetch))
                    .expect("install fetch host global");
                assert!(matches!(
                    ctx.eval::<(), _>("fetch('https://example.com/')"),
                    Err(rquickjs::Error::Exception)
                ));
                let error = ctx
                    .catch()
                    .as_exception()
                    .expect("fetch host error must be an exception")
                    .message()
                    .expect("fetch host error must have a message");
                let recovery = ctx
                    .eval::<i32, _>("6 * 7")
                    .expect("subsequent JS evaluation must remain usable");
                (error, recovery)
            })
        }));

        let scenario = std::panic::AssertUnwindSafe(async {
            tokio::time::timeout(Duration::from_secs(15), started.notified())
                .await
                .expect("blocked sender must start");
            tokio::time::timeout(Duration::from_secs(15), wait_pending.notified())
                .await
                .expect("outer fetch timeout must be registered before advancing time");
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::time::resume();
            let completed =
                tokio::time::timeout(Duration::from_secs(15), host_call.as_mut().unwrap())
                    .await
                    .expect("outer fetch timeout must settle while sender is held");
            host_call.take();
            let (error, recovery) = completed.expect("fetch host-call task panicked");
            assert!(
                !*release.0.lock().unwrap(),
                "sender must remain held through recovery"
            );
            assert!(
                error.contains(&FetchError::OutcomeUnknown.to_string()),
                "unexpected dispatched-fetch timeout error: {error}"
            );
            assert_eq!(recovery, 42);
        })
        .catch_unwind()
        .await;
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        if let Some(call) = host_call {
            let _ = call.await;
        }
        let settled = tokio::time::timeout(Duration::from_secs(15), settled_rx).await;
        if let Err(payload) = scenario {
            std::panic::resume_unwind(payload);
        }
        settled
            .expect("released sender did not settle")
            .expect("sender disappeared before settlement");
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn worker_effect_cancellation_bounds_fetch_permission_before_dispatch() {
        let outer_timeout = Duration::from_millis(25);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let owner = PermissionBridgeOwner::new(
            Some(fetch_permission(Action::Ask)),
            Some(ask_tx),
            STEP_TIMEOUT,
        );
        let sender = Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())]));
        let executor = Arc::new(FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
            sender: sender.clone(),
            permission_bridge: owner.bridge(),
        });
        let fetch = make_fetch_with_timeout(
            owner.bridge(),
            tokio::runtime::Handle::current(),
            executor.clone(),
            outer_timeout,
        );

        // Both the 25 ms outer timeout and the 250 ms cancellation drain run on this runtime's
        // clock. On wall-clock time a loaded parallel run could expire the outer timeout before
        // the executor thread even reached the permission prompt, or expire the drain before
        // the cancelled executor unwound. Pause virtual time before the host call starts: the
        // running blocking tasks inhibit auto-advance, so no timer fires until the test
        // advances it, and the executor is provably parked on the permission prompt first.
        tokio::time::pause();
        let mut host_call = tokio::task::spawn_blocking(move || {
            fetch("https://example.com/".to_string(), Opt(None))
                .expect_err("permission wait must exceed the outer timeout")
                .to_string()
        });
        let permission = ask_rx
            .recv()
            .await
            .expect("fetch must reach permission before its outer timeout")
            .into_permission();
        // The host-call thread arms the outer timer on its first poll, which can race with the
        // prompt above, so step virtual time one outer timeout at a time until the host call
        // settles. The total advance stays below the cancellation drain timeout, so the drain
        // can only end by the executor actually unwinding, never by its own timer.
        let max_steps =
            FETCH_CANCELLATION_DRAIN_TIMEOUT.as_millis() / outer_timeout.as_millis() - 1;
        let mut settled = None;
        for _ in 0..max_steps {
            tokio::time::advance(outer_timeout).await;
            let real_wait =
                tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(200)));
            tokio::select! {
                result = &mut host_call => {
                    settled = Some(result);
                    break;
                }
                _ = real_wait => {}
            }
        }
        tokio::time::resume();
        let error = settled
            .expect("outer timeout must return")
            .expect("fetch host-call task panicked");
        let retained_executor_after_timeout = Arc::strong_count(&executor);

        let _ = permission.reply.send(UserDecision::AllowOnce);
        tokio::time::timeout(Duration::from_secs(1), async {
            while Arc::strong_count(&executor) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("fetch executor did not finish after the permission resolved");

        assert!(error.contains(&FetchError::TimedOut.to_string()));
        assert_eq!(
            retained_executor_after_timeout, 1,
            "timed-out host call left a detached executor"
        );
        assert_eq!(
            sender.call_count(),
            0,
            "permission approved after timeout reached the network sender"
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn worker_effect_cancellation_marks_dispatched_fetch_outcome_unknown() {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let owner =
            PermissionBridgeOwner::new(Some(fetch_permission(Action::Allow)), None, STEP_TIMEOUT);
        let executor = Arc::new(FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
            sender: Arc::new(BlockingFetchSender {
                started: started.clone(),
                release: release.clone(),
            }),
            permission_bridge: owner.bridge(),
        });
        let fetch = make_fetch_with_timeout(
            owner.bridge(),
            tokio::runtime::Handle::current(),
            executor,
            FETCH_TOTAL_TIMEOUT,
        );
        let host_call = tokio::task::spawn_blocking(move || {
            fetch("https://example.com/".to_string(), Opt(None))
                .expect_err("cancelled fetch executor must not complete")
                .to_string()
        });

        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("blocked sender must start");
        owner.shutdown();
        let completed = tokio::time::timeout(Duration::from_secs(1), host_call).await;

        let (released, wake) = &*release;
        *released.lock().unwrap() = true;
        wake.notify_one();

        let error = completed
            .expect("fetch cancellation must bound the host call")
            .expect("fetch host-call task panicked");
        assert!(
            error.contains(&FetchError::OutcomeUnknown.to_string()),
            "unexpected dispatched-fetch cancellation error: {error}"
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn worker_effect_cancellation_maps_inner_fetch_timeout_by_dispatch_phase() {
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);

        let before_dispatch = Arc::new(FetchCallControl::new());
        let before_call = tokio::spawn(async { Err(FetchError::TimedOut) });
        assert_eq!(
            await_fetch_host_call(
                &owner.bridge(),
                Duration::from_secs(1),
                before_call,
                before_dispatch,
            )
            .await,
            Err(FetchError::TimedOut)
        );

        let after_dispatch = Arc::new(FetchCallControl::new());
        assert!(after_dispatch.begin_dispatch());
        after_dispatch.finish();
        let after_call = tokio::spawn(async { Err(FetchError::TimedOut) });
        assert_eq!(
            await_fetch_host_call(
                &owner.bridge(),
                Duration::from_secs(1),
                after_call,
                after_dispatch,
            )
            .await,
            Err(FetchError::OutcomeUnknown)
        );
        owner.shutdown();
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_host_call_preserves_completed_fetch() {
        let owner =
            PermissionBridgeOwner::new(Some(fetch_permission(Action::Allow)), None, STEP_TIMEOUT);
        let executor = Arc::new(FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
            sender: Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())])),
            permission_bridge: owner.bridge(),
        });
        let fetch = make_fetch_with_timeout(
            owner.bridge(),
            tokio::runtime::Handle::current(),
            executor,
            FETCH_TOTAL_TIMEOUT,
        );

        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            fetch("https://example.com/".to_string(), Opt(None))
        })
        .await
        .expect("fetch host-call task panicked")
        .expect("completed fetch must survive the outer host-call wrapper");

        assert_eq!(
            result,
            FetchResult {
                status: 200,
                text: "ok".to_string(),
                ..FetchResult::default()
            }
        );
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_ssrf_policy_rejects_special_ip_classes_and_mapped_forms() {
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "169.254.169.254",
            "168.63.129.16",
            "::ffff:168.63.129.16",
            "172.16.0.1",
            "192.168.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "64:ff9b::a00:1",
            "3fff::1",
            "5f00::1",
        ] {
            assert!(
                !is_public_ip(address.parse().unwrap()),
                "{address} must be denied"
            );
        }
        for address in ["8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(
                is_public_ip(address.parse().unwrap()),
                "{address} should be public"
            );
        }
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn js_fetch_ssrf_policy_normalizes_origins_and_rejects_ambiguous_urls() {
        let origins = vec!["https://example.com".to_string()];
        let policy = FetchPolicy::from_settings(Some(&origins), false);
        assert_eq!(
            policy.authorize("https://EXAMPLE.com:443/a?b=1").unwrap(),
            Url::parse("https://example.com/a?b=1").unwrap()
        );
        assert_eq!(
            policy.authorize("https://example.com.evil/a"),
            Err(FetchError::OriginDenied)
        );
        assert_eq!(
            policy.authorize("http://example.com/a"),
            Err(FetchError::SchemeDenied)
        );
        assert_eq!(
            policy.authorize("ftp://example.com/a"),
            Err(FetchError::SchemeDenied)
        );
        assert_eq!(
            policy.authorize("https://user:secret@example.com/a"),
            Err(FetchError::EmbeddedCredentials)
        );
        assert_eq!(
            policy.authorize("https://example.com/a#fragment"),
            Err(FetchError::FragmentDenied)
        );
        assert_eq!(
            policy.authorize("https://example.com./a"),
            Err(FetchError::InvalidHost)
        );

        let http_origins = vec!["http://example.com:8080".to_string()];
        let http_policy = FetchPolicy::from_settings(Some(&http_origins), true);
        assert!(http_policy.authorize("http://example.com:8080/a").is_ok());
        assert_eq!(
            http_policy.authorize("http://example.com/a"),
            Err(FetchError::OriginDenied)
        );
        assert_eq!(
            normalize_fetch_url("http://2130706433/", true)
                .unwrap()
                .host_str(),
            Some("127.0.0.1")
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn configured_fetch_alias_deny_prevents_actual_executor_dispatch() {
        let root = crate::tests::OwnedTestDirectory::new("permission-config-alias-fetch-effect");
        for key in ["fetch", "js/fetch"] {
            let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
                "permission-allow":{"js/fetch":["**"]},
                "permission-deny":{key:["https://example.com/**"]},
            }))
            .unwrap();
            let permission = Arc::new(Mutex::new(
                PermissionChecker::new(
                    &cfg.build_permission_config().unwrap(),
                    SecurityMode::Yolo,
                    Some(root.path().to_path_buf()),
                    None,
                )
                .unwrap(),
            ));
            let (result, sender) = run_fake_fetch(
                FetchPolicy::from_settings(None, false),
                vec![Ok(vec![public_address()])],
                vec![Ok(completed_fetch())],
                permission,
                None,
                STEP_TIMEOUT,
                "https://example.com/",
            )
            .await;
            assert!(
                matches!(result, Err(FetchError::Permission(_))),
                "{key}: {result:?}"
            );
            assert_eq!(sender.call_count(), 0, "{key}: deny must precede any send");
        }
        let cfg: crate::config::Config = serde_json::from_value(
            serde_json::json!({"permission-allow":{"fetch":["https://example.com/**"]}}),
        )
        .unwrap();
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &cfg.build_permission_config().unwrap(),
                SecurityMode::Standard,
                Some(root.path().to_path_buf()),
                None,
            )
            .unwrap(),
        ));
        let (result, sender) = run_fake_fetch(
            FetchPolicy::from_settings(None, false),
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            permission,
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert_eq!(result.unwrap().status, 200);
        assert_eq!(
            sender.call_count(),
            1,
            "positive alias must reach the same checked dispatch boundary"
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_ssrf_policy_denies_private_mixed_permission_and_rebinding_before_io() {
        let policy = FetchPolicy::from_settings(None, false);
        let private = "127.0.0.1:443".parse().unwrap();
        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![private])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert_eq!(result, Err(FetchError::DestinationDenied));
        assert_eq!(sender.call_count(), 0);

        let excessive_addresses = (1..=FETCH_MAX_DESTINATION_ADDRESSES + 1)
            .map(|last| {
                SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(8, 8, 8, u8::try_from(last).unwrap())),
                    443,
                )
            })
            .collect();
        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(excessive_addresses)],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert_eq!(result, Err(FetchError::TooManyDestinations));
        assert_eq!(sender.call_count(), 0);

        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![public_address(), private])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert_eq!(result, Err(FetchError::DestinationDenied));
        assert_eq!(sender.call_count(), 0);

        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Deny),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert!(matches!(result, Err(FetchError::Permission(_))));
        assert_eq!(sender.call_count(), 0);

        let redirect = Url::parse("https://example.com/again").unwrap();
        let (result, sender) = run_fake_fetch(
            policy,
            vec![Ok(vec![public_address()]), Ok(vec![private])],
            vec![Ok(FetchTransportOutcome::Redirect(redirect))],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert_eq!(result, Err(FetchError::DestinationDenied));
        assert_eq!(sender.call_count(), 1);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_ssrf_policy_reauthorizes_redirects_and_caps_loops() {
        let redirect = Url::parse("https://example.com/next").unwrap();
        let (result, sender) = run_fake_fetch(
            FetchPolicy::from_settings(None, false),
            vec![Ok(vec![public_address()]), Ok(vec![public_address()])],
            vec![
                Ok(FetchTransportOutcome::Redirect(redirect)),
                Ok(completed_fetch()),
            ],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/start",
        )
        .await;
        assert_eq!(
            result,
            Ok(FetchResult {
                status: 200,
                text: "ok".to_string(),
                ..FetchResult::default()
            })
        );
        assert_eq!(sender.call_count(), 2);

        let resolutions = (0..=FETCH_MAX_REDIRECTS)
            .map(|_| Ok(vec![public_address()]))
            .collect();
        let responses = (0..=FETCH_MAX_REDIRECTS)
            .map(|_| {
                Ok(FetchTransportOutcome::Redirect(
                    Url::parse("https://example.com/loop").unwrap(),
                ))
            })
            .collect();
        let (result, sender) = run_fake_fetch(
            FetchPolicy::from_settings(None, false),
            resolutions,
            responses,
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/loop",
        )
        .await;
        assert_eq!(result, Err(FetchError::TooManyRedirects));
        assert_eq!(sender.call_count(), FETCH_MAX_REDIRECTS + 1);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_ssrf_policy_does_not_replay_posts_or_leak_headers_across_origins() {
        let mut post = FetchRequest::get();
        post.method = reqwest::Method::POST;
        post.body = Some(b"mutation".to_vec());
        let (result, sender) = run_fake_fetch_request(
            FetchPolicy::from_settings(None, false),
            vec![Ok(vec![public_address()])],
            vec![Ok(FetchTransportOutcome::Redirect(
                Url::parse("https://example.com/after-post").unwrap(),
            ))],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/start",
            post,
        )
        .await;
        assert_eq!(result, Err(FetchError::RedirectReplayDenied));
        assert_eq!(sender.call_count(), 1);

        let mut request = FetchRequest::get();
        request.headers.insert(
            reqwest::header::HeaderName::from_static("x-api-key"),
            reqwest::header::HeaderValue::from_static("secret"),
        );
        let (result, sender) = run_fake_fetch_request(
            FetchPolicy::from_settings(None, false),
            vec![Ok(vec![public_address()])],
            vec![Ok(FetchTransportOutcome::Redirect(
                Url::parse("https://other.example/steal").unwrap(),
            ))],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/start",
            request,
        )
        .await;
        assert_eq!(result, Err(FetchError::CrossOriginRedirectDenied));
        assert_eq!(
            sender.call_count(),
            1,
            "redirect target must not reach DNS, permission, or transport"
        );
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_ssrf_policy_handles_allow_ask_timeout_and_channel_closure() {
        let policy = FetchPolicy::from_settings(None, false);
        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Allow),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(sender.call_count(), 1);

        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Ask),
            None,
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert!(matches!(result, Err(FetchError::Permission(_))));
        assert_eq!(sender.call_count(), 0);

        let (ask_tx, ask_rx) = tokio::sync::mpsc::channel(1);
        let (result, sender) = run_fake_fetch(
            policy.clone(),
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Ask),
            Some(ask_tx),
            Duration::from_millis(30),
            "https://example.com/",
        )
        .await;
        drop(ask_rx);
        assert!(matches!(
            result,
            Err(FetchError::Permission(
                EffectServiceError::PermissionTimedOut
            ))
        ));
        assert_eq!(sender.call_count(), 0);

        let (ask_tx, ask_rx) = tokio::sync::mpsc::channel(1);
        drop(ask_rx);
        let (result, sender) = run_fake_fetch(
            policy,
            vec![Ok(vec![public_address()])],
            vec![Ok(completed_fetch())],
            fetch_permission(Action::Ask),
            Some(ask_tx),
            STEP_TIMEOUT,
            "https://example.com/",
        )
        .await;
        assert!(matches!(
            result,
            Err(FetchError::Permission(EffectServiceError::BackendFailure))
        ));
        assert_eq!(sender.call_count(), 0);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn js_fetch_ssrf_policy_permission_key_contains_normalized_url_and_destinations() {
        let owner = PermissionBridgeOwner::new(
            Some(fetch_permission(Action::Ask)),
            {
                let (ask_tx, mut ask_rx) =
                    tokio::sync::mpsc::channel::<crate::permission::ask::UserRequest>(1);
                let approval = tokio::spawn(async move {
                    let request = ask_rx
                        .recv()
                        .await
                        .expect("fetch should ask permission")
                        .into_permission();
                    assert_eq!(request.tool.as_str(), "js/fetch");
                    assert_eq!(
                        request.input.as_str(),
                        "https://example.com/path destinations=[93.184.216.34:443]"
                    );
                    request
                        .reply
                        .send(UserDecision::AllowOnce)
                        .expect("fetch approval receiver dropped");
                });
                std::mem::drop(approval);
                Some(ask_tx)
            },
            STEP_TIMEOUT,
        );
        let sender = Arc::new(FakeFetchSender::new(vec![Ok(completed_fetch())]));
        let executor = FetchExecutor {
            policy: FetchPolicy::from_settings(None, false),
            resolver: Arc::new(FakeFetchResolver::new(vec![Ok(vec![public_address()])])),
            sender: sender.clone(),
            permission_bridge: owner.bridge(),
        };
        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            executor.execute("https://EXAMPLE.com:443/path", &FetchRequest::get())
        })
        .await
        .expect("fake fetch task panicked");

        assert_eq!(
            result,
            Ok(FetchResult {
                status: 200,
                text: "ok".to_string(),
                ..FetchResult::default()
            })
        );
        assert_eq!(sender.call_count(), 1);
    }

    fn expect_allowed(decision: AuthorizationDecision) -> PathBuf {
        match decision {
            AuthorizationDecision::Allowed(path) => path,
            AuthorizationDecision::Denied(reason) => panic!("expected allow, got {reason}"),
        }
    }

    fn expect_denied(
        decision: AuthorizationDecision,
        expected: AllowPolicyReason,
    ) -> AllowPolicyReason {
        match decision {
            AuthorizationDecision::Allowed(path) => {
                panic!("expected denial, allowed {}", path.display())
            }
            AuthorizationDecision::Denied(reason) => {
                assert_eq!(reason, expected);
                reason
            }
        }
    }

    #[test]
    fn js_file_allow_policy_uses_canonical_component_containment() {
        let temp = TempDir::new("js-write-permission");
        let safe = temp.path().join("safe");
        let sibling = temp.path().join("safe-evil");
        std::fs::create_dir_all(&safe).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let descendant = safe.join("child.txt");
        let sibling_file = sibling.join("secret.txt");
        std::fs::write(&descendant, "allowed").unwrap();
        std::fs::write(&sibling_file, "denied").unwrap();
        let roots = vec![safe.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);

        assert_eq!(
            expect_allowed(policy.authorize_read(&safe)),
            safe.canonicalize().unwrap()
        );
        assert_eq!(
            expect_allowed(policy.authorize_read(&descendant)),
            descendant.canonicalize().unwrap()
        );
        expect_denied(
            policy.authorize_read(&sibling_file),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
        expect_denied(
            policy.authorize_read(&safe.join("..").join("safe-evil").join("secret.txt")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
    }

    #[test]
    fn unresolvable_out_of_root_reads_are_masked_as_denied_but_in_root_misses_stay_not_found() {
        // mini-agent-pyzjc
        let temp = TempDir::new("js-mask-outside");
        let safe = temp.path().join("safe");
        std::fs::create_dir_all(&safe).unwrap();
        let safe = safe.canonicalize().unwrap();
        let roots = vec![safe.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(&safe, None, Some(&roots), Some(&roots), false, false);
        let mask = |path: &str, error| policy.mask_outside_roots(&safe, path, error);
        for path in [
            "/etc/passwd",
            "/proc/self/environ",
            "/definitely/missing/file",
            "../outside-missing.txt",
            "sub/../../escape",
        ] {
            for error in [
                EffectServiceError::NotFound,
                EffectServiceError::BackendFailure,
            ] {
                assert_eq!(
                    mask(path, error),
                    EffectServiceError::FileOutsideConfiguredRoots,
                    "{path}"
                );
            }
        }
        assert_eq!(
            mask("missing.txt", EffectServiceError::NotFound),
            EffectServiceError::NotFound
        );
        assert_eq!(
            mask("/etc/passwd", EffectServiceError::OutputLimit),
            EffectServiceError::OutputLimit
        );
    }

    #[test]
    fn canonical_authorization_decides_exactly_like_resolving_authorization() {
        let temp = TempDir::new("js-write-permission");
        let safe = temp.path().join("safe").canonicalize().unwrap_or_else(|_| {
            std::fs::create_dir_all(temp.path().join("safe")).unwrap();
            temp.path().join("safe").canonicalize().unwrap()
        });
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside = outside.canonicalize().unwrap();
        std::fs::write(safe.join("a.txt"), "a").unwrap();
        std::fs::write(outside.join("b.txt"), "b").unwrap();
        let roots = vec![safe.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);
        for target in [
            safe.join("a.txt"),
            safe.clone(),
            outside.join("b.txt"),
            outside.clone(),
        ] {
            assert_eq!(
                policy.authorize_read_canonical(&target),
                policy.authorize_read(&target),
                "read decision for {}",
                target.display()
            );
        }
        for target in [
            safe.join("a.txt"),
            safe.join("new.txt"),
            outside.join("new.txt"),
        ] {
            assert_eq!(
                policy.authorize_write_canonical(&target),
                policy.authorize_write(&target),
                "write decision for {}",
                target.display()
            );
        }
        // Non-canonical spellings are refused outright rather than re-resolved.
        for target in [
            safe.join("..").join("safe").join("a.txt"),
            PathBuf::from("relative.txt"),
        ] {
            assert!(matches!(
                policy.authorize_read_canonical(&target),
                AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(FileAccess::Read))
            ));
            assert!(matches!(
                policy.authorize_write_canonical(&target),
                AuthorizationDecision::Denied(AllowPolicyReason::InvalidTarget(FileAccess::Write))
            ));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_target_swapped_to_symlink_or_other_file_is_rejected_before_authorization() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let root = temp.path().canonicalize().unwrap();
        let target_path = root.join("target.txt");
        let other = root.join("other.txt");
        std::fs::write(&target_path, "approved").unwrap();
        std::fs::write(&other, "other").unwrap();

        let resolved = resolve_read_target(&root, "target.txt").await.unwrap();
        ensure_read_target_unchanged(&resolved)
            .await
            .expect("unchanged file keeps its identity");

        std::fs::remove_file(&target_path).unwrap();
        symlink(&other, &target_path).unwrap();
        assert_eq!(
            ensure_read_target_unchanged(&resolved).await,
            Err(EffectServiceError::TargetChanged),
            "a symlink swapped in after resolution must fail closed"
        );

        std::fs::remove_file(&target_path).unwrap();
        std::fs::write(&target_path, "replacement inode").unwrap();
        assert_eq!(
            ensure_read_target_unchanged(&resolved).await,
            Err(EffectServiceError::TargetChanged),
            "a different file at the same path must fail closed"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_target_swapped_to_symlink_or_other_parent_is_rejected_before_authorization() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("dir/file.txt"), "old").unwrap();
        std::fs::write(root.join("elsewhere.txt"), "elsewhere").unwrap();

        let resolved = resolve_write_target(&root, "dir/file.txt").await.unwrap();
        ensure_write_target_unchanged(&resolved).await.unwrap();

        std::fs::remove_file(root.join("dir/file.txt")).unwrap();
        symlink(root.join("elsewhere.txt"), root.join("dir/file.txt")).unwrap();
        assert_eq!(
            ensure_write_target_unchanged(&resolved).await,
            Err(EffectServiceError::FinalSymlink)
        );
        std::fs::remove_file(root.join("dir/file.txt")).unwrap();

        std::fs::rename(root.join("dir"), root.join("dir-retained")).unwrap();
        std::fs::create_dir_all(root.join("dir")).unwrap();
        assert_eq!(
            ensure_write_target_unchanged(&resolved).await,
            Err(EffectServiceError::TargetChanged),
            "a replaced parent directory must fail closed"
        );
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn read_files_validates_the_workspace_once_per_effect() {
        let directory = TempDir::new("js-write-permission");
        let workspace_root = directory.path().join("workspace");
        std::fs::create_dir_all(workspace_root.join("files")).unwrap();
        std::fs::write(workspace_root.join("files/a.txt"), "a").unwrap();
        std::fs::write(workspace_root.join("files/b.txt"), "b").unwrap();
        std::fs::write(workspace_root.join("files/c.txt"), "c").unwrap();
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap());
        let captured = workspace.validation_count();
        let permission = host_permission(workspace_root.clone(), Action::Allow, Action::Allow);
        let owner = PermissionBridgeOwner::new(Some(permission), None, STEP_TIMEOUT);
        let service = ParentHostEffectService::new(
            FileEffectService::new(
                owner.bridge(),
                AllowConfig::unrestricted(&workspace_root)
                    .with_workspace_binding(workspace.clone()),
                Duration::from_secs(1),
            ),
            SpawnEffectService::new(
                Sandbox::new(false, "bwrap"),
                owner.bridge(),
                Duration::from_secs(1),
            ),
        );
        let (mut broker, request) = scoped_host_broker(
            &directory,
            "read-files-validate-once",
            service,
            CapabilityScope::ReadFile {
                workspace_prefixes: vec!["files".into()],
            },
            EffectOperation::ReadFiles {
                paths: vec![
                    "files/a.txt".into(),
                    "files/b.txt".into(),
                    "files/c.txt".into(),
                ],
            },
            true,
        );
        broker
            .dispatch(request, PermCancellation::new())
            .await
            .expect("bound multi-file read is allowed");
        assert_eq!(
            workspace.validation_count() - captured,
            1,
            "three items share one workspace validation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn js_bound_allow_identity_does_not_follow_a_swapped_workspace_path() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let workspace = temp.path().join("workspace");
        let replacement = temp.path().join("replacement");
        let retained = temp.path().join("workspace-retained");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&replacement).unwrap();
        std::fs::write(workspace.join("sentinel.txt"), "original").unwrap();
        std::fs::write(replacement.join("sentinel.txt"), "replacement").unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let replacement = replacement.canonicalize().unwrap();
        let roots = vec![".".to_string()];
        let binding = Arc::new(crate::paths::WorkspaceBinding::capture(&workspace).unwrap());
        let policy =
            AllowConfig::from_settings(&workspace, None, Some(&roots), Some(&roots), false, false)
                .with_workspace_binding(binding);

        std::fs::rename(&workspace, &retained).unwrap();
        symlink(&replacement, &workspace).unwrap();
        expect_denied(
            policy.authorize_read(&workspace.join("sentinel.txt")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
        assert_eq!(
            expect_allowed(policy.authorize_bound_read(Path::new("sentinel.txt"))),
            workspace.join("sentinel.txt"),
            "capability-relative policy identity must remain the captured workspace"
        );

        std::fs::remove_file(&workspace).unwrap();
        std::fs::rename(&retained, &workspace).unwrap();
    }

    #[test]
    fn js_file_allow_policy_resolves_relative_roots_against_explicit_base() {
        let temp = TempDir::new("js-write-permission");
        let configured_base = temp.path().join("policy-base");
        let safe = configured_base.join("safe");
        std::fs::create_dir_all(&safe).unwrap();
        let source = safe.join("source.txt");
        std::fs::write(&source, "allowed").unwrap();
        let roots = vec!["safe".to_string()];
        let policy = AllowConfig::from_settings(
            temp.path(),
            Some("policy-base"),
            Some(&roots),
            Some(&roots),
            false,
            false,
        );

        assert_ne!(std::env::current_dir().unwrap(), configured_base);
        assert_eq!(
            expect_allowed(policy.authorize_read(&source)),
            source.canonicalize().unwrap()
        );
    }

    #[test]
    fn js_file_allow_policy_keeps_read_and_write_roots_separate() {
        let temp = TempDir::new("js-write-permission");
        let read_root = temp.path().join("read");
        let write_root = temp.path().join("write");
        std::fs::create_dir_all(&read_root).unwrap();
        std::fs::create_dir_all(&write_root).unwrap();
        let read_roots = vec![read_root.to_string_lossy().into_owned()];
        let write_roots = vec![write_root.to_string_lossy().into_owned()];
        let policy = AllowConfig::from_settings(
            temp.path(),
            None,
            Some(&read_roots),
            Some(&write_roots),
            false,
            false,
        );

        expect_allowed(policy.authorize_read(&read_root));
        expect_denied(
            policy.authorize_write(&read_root.join("new.txt")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Write),
        );
        expect_allowed(policy.authorize_write(&write_root.join("new.txt")));
        expect_denied(
            policy.authorize_read(&write_root),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
    }

    #[test]
    fn js_file_allow_policy_nonexistent_write_uses_nearest_canonical_parent() {
        let temp = TempDir::new("js-write-permission");
        let safe = temp.path().join("safe");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&safe).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = vec![safe.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, None, Some(&roots), false, false);

        assert_eq!(
            expect_allowed(policy.authorize_write(&safe.join("missing/child/file.txt"))),
            safe.canonicalize().unwrap().join("missing/child/file.txt")
        );
        expect_denied(
            policy.authorize_write(&safe.join("../outside/escaped.txt")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Write),
        );
    }

    #[test]
    fn js_file_allow_policy_empty_malformed_and_ambiguous_settings_deny() {
        let temp = TempDir::new("js-write-permission");
        let empty = Vec::new();
        let empty_policy =
            AllowConfig::from_settings(temp.path(), None, Some(&empty), Some(&empty), false, false);
        expect_denied(
            empty_policy.authorize_read(temp.path()),
            AllowPolicyReason::NoConfiguredRoots(FileAccess::Read),
        );

        let malformed = vec!["missing-root".to_string()];
        let malformed_policy = AllowConfig::from_settings(
            temp.path(),
            None,
            Some(&malformed),
            Some(&malformed),
            false,
            false,
        );
        expect_denied(
            malformed_policy.authorize_read(temp.path()),
            AllowPolicyReason::InvalidConfiguration(FileAccess::Read),
        );

        let valid = vec![temp.path().to_string_lossy().into_owned()];
        let ambiguous =
            AllowConfig::from_settings(temp.path(), None, Some(&valid), Some(&valid), true, true);
        expect_denied(
            ambiguous.authorize_read(temp.path()),
            AllowPolicyReason::InvalidConfiguration(FileAccess::Read),
        );
    }

    #[test]
    fn js_default_read_policy_is_the_bound_workspace_and_writes_stay_denied() {
        let temp = TempDir::new("js-default-read");
        let workspace = temp.path().join("ws");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(workspace.join("Cargo.toml"), "x").unwrap();
        std::fs::write(outside.join("hosts"), "y").unwrap();
        let binding =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(&workspace).unwrap());

        let policy = AllowConfig::from_settings(&workspace, None, None, None, false, false)
            .with_workspace_binding(binding.clone());
        expect_allowed(policy.authorize_read(&workspace.join("Cargo.toml")));
        expect_denied(
            policy.authorize_read(&outside.join("hosts")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
        expect_denied(
            policy.authorize_write(&workspace.join("new.txt")),
            AllowPolicyReason::NoConfiguredRoots(FileAccess::Write),
        );

        // `js-read-roots = []` stays the explicit opt-out.
        let empty = Vec::new();
        let opted_out =
            AllowConfig::from_settings(&workspace, None, Some(&empty), None, false, false)
                .with_workspace_binding(binding);
        expect_denied(
            opted_out.authorize_read(&workspace.join("Cargo.toml")),
            AllowPolicyReason::NoConfiguredRoots(FileAccess::Read),
        );
    }

    #[test]
    fn js_file_allow_policy_requires_explicit_unrestricted_opt_in() {
        let temp = TempDir::new("js-write-permission");
        let denied = AllowConfig::from_settings(temp.path(), None, None, None, false, false);
        expect_denied(
            denied.authorize_read(temp.path()),
            AllowPolicyReason::NoConfiguredRoots(FileAccess::Read),
        );

        let unrestricted = AllowConfig::unrestricted(temp.path());
        expect_allowed(unrestricted.authorize_read(temp.path()));
        expect_allowed(unrestricted.authorize_write(&temp.path().join("missing/file.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn js_file_allow_policy_defines_symlink_behavior() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let safe = temp.path().join("safe");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&safe).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let inside_file = safe.join("inside.txt");
        let outside_file = outside.join("outside.txt");
        std::fs::write(&inside_file, "inside").unwrap();
        std::fs::write(&outside_file, "outside").unwrap();
        let inside_link = safe.join("inside-link");
        let escape_link = safe.join("escape-link");
        let dangling_link = safe.join("dangling-link");
        let parent_link = safe.join("parent-link");
        symlink(&inside_file, &inside_link).unwrap();
        symlink(&outside_file, &escape_link).unwrap();
        symlink(safe.join("missing"), &dangling_link).unwrap();
        symlink(&outside, &parent_link).unwrap();
        let roots = vec![safe.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);

        assert_eq!(
            expect_allowed(policy.authorize_read(&inside_link)),
            inside_file.canonicalize().unwrap()
        );
        expect_denied(
            policy.authorize_read(&escape_link),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Read),
        );
        expect_denied(
            policy.authorize_read(&dangling_link),
            AllowPolicyReason::InvalidTarget(FileAccess::Read),
        );
        expect_denied(
            policy.authorize_write(&inside_link),
            AllowPolicyReason::AmbiguousSymlink(FileAccess::Write),
        );
        expect_denied(
            policy.authorize_write(&parent_link.join("new.txt")),
            AllowPolicyReason::OutsideConfiguredRoots(FileAccess::Write),
        );
    }

    #[cfg(unix)]
    #[test]
    fn js_file_allow_policy_rejects_alternate_separator_spelling() {
        let temp = TempDir::new("js-write-permission");
        let roots = vec![temp.path().to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);

        expect_denied(
            policy.authorize_write(Path::new(r"safe\..\outside.txt")),
            AllowPolicyReason::InvalidTarget(FileAccess::Write),
        );
    }

    fn standard_permission(working_dir: PathBuf) -> PermCheck {
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::default(),
                SecurityMode::Standard,
                Some(working_dir),
                Some(vec!["standard".to_string()]),
            )
            .expect("valid permission test configuration"),
        ))
    }

    fn host_permission(working_dir: PathBuf, action: Action, doom_loop: Action) -> PermCheck {
        let config = PermissionConfig {
            bash: Some(ToolPerm::Simple(action)),
            read: Some(ToolPerm::Simple(action)),
            write: Some(ToolPerm::Simple(action)),
            doom_loop: Some(doom_loop),
            ..PermissionConfig::default()
        };
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(working_dir),
                Some(vec!["standard".to_string()]),
            )
            .expect("valid permission test configuration"),
        ))
    }

    #[tokio::test]
    async fn windows_workspace_authority_native_and_js_relative_gold_eiffel() {
        use rig::tool::Tool;

        let temp = TempDir::new("js-write-permission");
        let ambient_target = std::env::current_dir().unwrap().join("gold-eiffel.js");
        assert!(
            !ambient_target.exists(),
            "test requires a clean ambient path"
        );
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(temp.path()).unwrap());
        let permission = host_permission(temp.path().to_path_buf(), Action::Allow, Action::Allow);
        let native_write =
            crate::agent::tools::WriteTool::new(Some(permission.clone()), None, None)
                .with_workspace_binding(workspace.clone());
        native_write
            .call(crate::agent::tools::WriteArgs {
                path: "gold-eiffel.js".to_string(),
                content: "export const source = 'native';\n".to_string(),
                overwrite: false,
            })
            .await
            .unwrap();
        let native_read =
            crate::agent::tools::ReadTool::new(Some(permission.clone()), None, None, 100)
                .with_workspace_binding(workspace.clone());
        let native_output = native_read
            .call(crate::agent::tools::ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: "gold-eiffel.js".to_string(),
                offset: None,
                limit: None,
            })
            .await
            .unwrap();
        assert!(native_output.contains("source = 'native'"));

        let owner = PermissionBridgeOwner::new(Some(permission), None, STEP_TIMEOUT);
        let service = FileEffectService::new(
            owner.bridge(),
            AllowConfig::unrestricted(temp.path()).with_workspace_binding(workspace),
            Duration::from_secs(1),
        );
        service
            .write(
                "gold-eiffel.js",
                "export const source = 'js';\n".to_string(),
                PermCancellation::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            service
                .read("gold-eiffel.js", PermCancellation::new())
                .await
                .unwrap(),
            "export const source = 'js';\n"
        );
        assert!(
            !ambient_target.exists(),
            "relative native/JS writes escaped to process CWD"
        );
    }

    async fn call_read_file(
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        path: PathBuf,
    ) -> Result<String, String> {
        call_read_file_with_policy(
            permission,
            ask_tx,
            path,
            AllowConfig::unrestricted(&std::env::current_dir().unwrap()),
        )
        .await
    }

    async fn call_read_file_with_policy(
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        path: PathBuf,
        allow_config: AllowConfig,
    ) -> Result<String, String> {
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(Some(permission), ask_tx, STEP_TIMEOUT);
        let bridge = owner.bridge();
        tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_read_file(bridge, runtime, allow_config)(path.to_string_lossy().into_owned())
                .map_err(|error| error.to_string())
        })
        .await
        .expect("read_file test task panicked")
    }

    #[tokio::test]
    async fn js_file_allow_policy_denies_before_mandatory_permission() {
        let temp = TempDir::new("js-write-permission");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let source = workspace.join("source.txt");
        std::fs::write(&source, "must not be read").unwrap();
        let policy = AllowConfig::from_settings(&workspace, None, None, None, false, false);
        let permission = host_permission(workspace, Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);

        let error = call_read_file_with_policy(permission, Some(ask_tx), source, policy)
            .await
            .expect_err("empty read policy must deny");

        assert!(error.contains("JS file read denied: no roots are configured"));
        assert!(
            ask_rx.try_recv().is_err(),
            "policy denial reached the permission service"
        );
    }

    async fn call_write_file(
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        path: PathBuf,
        content: &'static str,
    ) -> Result<(), String> {
        call_write_file_with_policy(
            permission,
            ask_tx,
            path,
            content,
            AllowConfig::unrestricted(&std::env::current_dir().unwrap()),
        )
        .await
    }

    async fn call_write_file_with_policy(
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        path: PathBuf,
        content: &'static str,
        allow_config: AllowConfig,
    ) -> Result<(), String> {
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(Some(permission), ask_tx, STEP_TIMEOUT);
        let bridge = owner.bridge();
        tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_write_file(bridge, runtime, allow_config)(
                path.to_string_lossy().into_owned(),
                content.to_string(),
            )
            .map_err(|error| error.to_string())
        })
        .await
        .expect("write_file test task panicked")
    }

    #[tokio::test]
    async fn js_file_allow_enforcement_narrows_allowed_permissions_for_reads_and_writes() {
        let temp = TempDir::new("js-write-permission");
        let allowed_root = temp.path().join("safe");
        let sibling_root = temp.path().join("safe-evil");
        std::fs::create_dir_all(&allowed_root).unwrap();
        std::fs::create_dir_all(&sibling_root).unwrap();
        let allowed_source = allowed_root.join("source.txt");
        let denied_source = sibling_root.join("source.txt");
        std::fs::write(&allowed_source, "allowed").unwrap();
        std::fs::write(&denied_source, "must stay private").unwrap();
        let roots = vec![allowed_root.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);
        let permission = host_permission(temp.path().to_path_buf(), Action::Allow, Action::Allow);

        assert_eq!(
            call_read_file_with_policy(permission.clone(), None, allowed_source, policy.clone(),)
                .await
                .expect("in-root read should succeed"),
            "allowed"
        );
        let read_error =
            call_read_file_with_policy(permission.clone(), None, denied_source, policy.clone())
                .await
                .expect_err("an allowed permission must not override the read roots");
        assert!(
            read_error.contains("outside the configured roots"),
            "unexpected read policy error: {read_error}"
        );

        let allowed_target = allowed_root.join("created.txt");
        call_write_file_with_policy(
            permission.clone(),
            None,
            allowed_target.clone(),
            "created safely",
            policy.clone(),
        )
        .await
        .expect("in-root write should succeed");
        assert_eq!(
            std::fs::read_to_string(allowed_target).unwrap(),
            "created safely"
        );

        let denied_target = sibling_root.join("must-not-exist.txt");
        let write_error = call_write_file_with_policy(
            permission,
            None,
            denied_target.clone(),
            "must not escape",
            policy,
        )
        .await
        .expect_err("an allowed permission must not override the write roots");
        assert!(
            write_error.contains("outside the configured roots"),
            "unexpected write policy error: {write_error}"
        );
        assert!(
            !denied_target.exists(),
            "policy-denied write created an out-of-root file"
        );
    }

    #[tokio::test]
    async fn write_file_creates_missing_parent_directories_inside_the_write_roots_only() {
        let temp = TempDir::new("js-write-parents");
        let allowed_root = temp.path().join("safe");
        let sibling_root = temp.path().join("safe-evil");
        std::fs::create_dir_all(&allowed_root).unwrap();
        std::fs::create_dir_all(&sibling_root).unwrap();
        let roots = vec![allowed_root.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);
        let permission = host_permission(temp.path().to_path_buf(), Action::Allow, Action::Allow);

        let nested = allowed_root.join("out/report/summary.json");
        call_write_file_with_policy(
            permission.clone(),
            None,
            nested.clone(),
            "{}",
            policy.clone(),
        )
        .await
        .expect("a missing chain inside the write root is created");
        assert_eq!(std::fs::read_to_string(&nested).unwrap(), "{}");

        let outside = sibling_root.join("a/b/c.txt");
        let error = call_write_file_with_policy(permission, None, outside, "no", policy)
            .await
            .expect_err("the same chain outside the write roots is denied");
        assert!(error.contains("outside the configured roots"), "{error}");
        assert!(
            !sibling_root.join("a").exists(),
            "a denied write must not create directories"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_allow_enforcement_revalidates_after_permission_wait() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let allowed_root = temp.path().join("safe");
        let write_parent = allowed_root.join("write-parent");
        let outside_root = temp.path().join("outside");
        std::fs::create_dir_all(&write_parent).unwrap();
        std::fs::create_dir_all(&outside_root).unwrap();
        let source = allowed_root.join("source.txt");
        let original_source = allowed_root.join("original-source.txt");
        let outside_source = outside_root.join("outside.txt");
        std::fs::write(&source, "approved identity").unwrap();
        std::fs::write(&outside_source, "must not be read").unwrap();
        let roots = vec![allowed_root.to_string_lossy().into_owned()];
        let policy =
            AllowConfig::from_settings(temp.path(), None, Some(&roots), Some(&roots), false, false);
        let permission = host_permission(temp.path().to_path_buf(), Action::Ask, Action::Allow);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);

        let read = tokio::spawn(call_read_file_with_policy(
            permission.clone(),
            Some(ask_tx.clone()),
            source.clone(),
            policy.clone(),
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("read should request permission")
            .into_permission();
        std::fs::rename(&source, &original_source).unwrap();
        symlink(&outside_source, &source).unwrap();
        request
            .reply
            .send(UserDecision::AllowOnce)
            .expect("read permission request receiver dropped");
        let read_error = read
            .await
            .expect("read task panicked")
            .expect_err("swapped read target must fail");
        assert!(
            read_error.contains("Path changed after permission check"),
            "unexpected read swap error: {read_error}"
        );

        let target = write_parent.join("created.txt");
        let original_parent = allowed_root.join("original-write-parent");
        let outside_target = outside_root.join("created.txt");
        let write = tokio::spawn(call_write_file_with_policy(
            permission,
            Some(ask_tx),
            target,
            "must not escape",
            policy,
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("write should request permission")
            .into_permission();
        std::fs::rename(&write_parent, &original_parent).unwrap();
        symlink(&outside_root, &write_parent).unwrap();
        request
            .reply
            .send(UserDecision::AllowOnce)
            .expect("write permission request receiver dropped");
        let write_error = write
            .await
            .expect("write task panicked")
            .expect_err("swapped write parent must fail");
        assert!(
            !write_error.is_empty(),
            "swapped write parent returned an empty error"
        );
        assert!(
            !outside_target.exists(),
            "swapped parent redirected the policy-approved write"
        );
    }

    async fn call_spawn(
        permission: PermCheck,
        ask_tx: Option<AskSender>,
        cmd: &'static str,
        args: Vec<String>,
    ) -> Result<SpawnResult, String> {
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(Some(permission), ask_tx, STEP_TIMEOUT);
        let bridge = owner.bridge();
        tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_spawn(Sandbox::new(false, "bwrap"), bridge, runtime)(cmd.to_string(), args)
                .map_err(|error| error.to_string())
        })
        .await
        .expect("spawn test task panicked")
    }

    #[tokio::test]
    async fn js_file_host_permissions_host_call_timeout_reports_execution_timed_out() {
        for tool in ["js/read_file", "js/write_file"] {
            let error = timeout_host_call(
                tool,
                Duration::from_millis(1),
                std::future::pending::<rquickjs::Result<()>>(),
            )
            .await
            .expect_err("pending host call should time out");

            assert!(
                error.to_string().contains("execution timed out"),
                "unexpected {tool} timeout error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn js_file_host_permissions_read_allows_paths_within_working_directory() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let source = working_dir.join("source.txt");
        std::fs::write(&source, "allowed").unwrap();

        let contents = call_read_file(standard_permission(working_dir), None, source)
            .await
            .expect("workspace read should be allowed");

        assert_eq!(contents, "allowed");
    }

    #[tokio::test]
    async fn js_file_hosts_resolve_relative_paths_against_the_selected_workspace() {
        let temp = TempDir::new("js-write-permission");
        let workspace = temp.path().join("selected-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("source.txt"), "selected").unwrap();
        let policy = AllowConfig::unrestricted(&workspace);

        let contents = call_read_file_with_policy(
            standard_permission(workspace.clone()),
            None,
            PathBuf::from("source.txt"),
            policy.clone(),
        )
        .await
        .expect("relative read should use the selected workspace");
        assert_eq!(contents, "selected");

        call_write_file_with_policy(
            standard_permission(workspace.clone()),
            None,
            PathBuf::from("created.txt"),
            "created",
            policy,
        )
        .await
        .expect("relative write should use the selected workspace");
        assert_eq!(
            std::fs::read_to_string(workspace.join("created.txt")).unwrap(),
            "created"
        );
    }

    #[tokio::test]
    async fn js_file_host_permissions_read_ask_uses_exact_canonical_permission_key() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let source = external_dir.join("source.txt");
        std::fs::write(&source, "approved").unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);

        let read = tokio::spawn(call_read_file(
            standard_permission(working_dir),
            Some(ask_tx),
            source.clone(),
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("read should request permission")
            .into_permission();
        assert_eq!(request.tool.as_str(), "js/read_file");
        assert_eq!(
            request.input.as_str(),
            source.canonicalize().unwrap().to_string_lossy().as_ref()
        );
        request
            .reply
            .send(UserDecision::AllowOnce)
            .expect("permission request receiver dropped");

        assert_eq!(
            read.await
                .expect("read task panicked")
                .expect("approved read should succeed"),
            "approved"
        );
    }

    #[tokio::test]
    async fn js_file_host_permissions_read_rejects_oversized_and_non_utf8_content() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let oversized = working_dir.join("oversized.txt");
        let non_utf8 = working_dir.join("non-utf8.txt");
        std::fs::write(&oversized, vec![b'x'; READ_FILE_MAX_BYTES + 1]).unwrap();
        std::fs::write(&non_utf8, [0xff, 0xff]).unwrap();

        let error = call_read_file(standard_permission(working_dir.clone()), None, oversized)
            .await
            .expect_err("oversized read should fail");
        assert!(
            error.contains("resource limit"),
            "unexpected error: {error}"
        );

        let error = call_read_file(standard_permission(working_dir), None, non_utf8)
            .await
            .expect_err("non-UTF-8 read should fail");
        assert!(
            error.contains("not UTF-8 text"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn js_file_host_permissions_read_denies_external_path_without_response() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let source = external_dir.join("secret.txt");
        std::fs::write(&source, "secret").unwrap();

        let error = call_read_file(standard_permission(working_dir), None, source)
            .await
            .expect_err("external read should require permission");

        assert!(
            error.contains("Permission denied"),
            "unexpected permission error: {error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_host_permissions_read_denies_relative_parent_traversal() {
        let working_dir = std::env::current_dir().unwrap();
        let path = PathBuf::from("../".repeat(32)).join("etc/passwd");

        let error = call_read_file(standard_permission(working_dir), None, path)
            .await
            .expect_err("relative traversal should require permission");

        assert!(
            error.contains("Permission denied"),
            "unexpected permission error: {error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_host_permissions_read_denies_symlink_escape() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let external_source = external_dir.join("secret.txt");
        let allowed_link = working_dir.join("source-link.txt");
        std::fs::write(&external_source, "secret").unwrap();
        symlink(&external_source, &allowed_link).unwrap();

        let error = call_read_file(standard_permission(working_dir), None, allowed_link)
            .await
            .expect_err("symlinked external read should require permission");

        assert!(
            error.contains("Permission denied"),
            "unexpected permission error: {error}"
        );
    }

    #[tokio::test]
    async fn js_file_host_permissions_write_allows_paths_within_working_directory() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let target = working_dir.join("created.txt");

        call_write_file(
            standard_permission(working_dir),
            None,
            target.clone(),
            "allowed",
        )
        .await
        .expect("workspace write should be allowed");

        assert_eq!(std::fs::read_to_string(target).unwrap(), "allowed");
    }

    #[tokio::test]
    async fn js_file_host_permissions_write_rejects_oversized_content_before_mutation() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let target = working_dir.join("oversized.txt");
        let runtime = tokio::runtime::Handle::current();
        let owner =
            PermissionBridgeOwner::new(Some(standard_permission(working_dir)), None, STEP_TIMEOUT);
        let bridge = owner.bridge();
        let target_for_call = target.clone();
        let allow_config = AllowConfig::unrestricted(&std::env::current_dir().unwrap());

        let error = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_write_file(bridge, runtime, allow_config)(
                target_for_call.to_string_lossy().into_owned(),
                "x".repeat(WRITE_FILE_MAX_BYTES + 1),
            )
            .expect_err("oversized write should fail")
            .to_string()
        })
        .await
        .expect("write task panicked");

        assert!(
            error.contains("resource limit"),
            "unexpected error: {error}"
        );
        assert!(!target.exists(), "oversized write created the target");
    }

    #[tokio::test]
    async fn js_file_host_permissions_write_denies_external_path_without_response() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let target = external_dir.join("denied.txt");

        let error = call_write_file(
            standard_permission(working_dir),
            None,
            target.clone(),
            "forbidden",
        )
        .await
        .expect_err("external write should require permission");

        assert!(
            error.to_string().contains("Permission denied"),
            "unexpected permission error: {error}"
        );
        assert!(!target.exists(), "denied external target was written");
    }

    #[tokio::test]
    async fn js_file_host_permissions_write_prompts_for_external_directory() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let target = external_dir.join("approved.txt");
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);

        let write = tokio::spawn(call_write_file(
            standard_permission(working_dir),
            Some(ask_tx),
            target.clone(),
            "approved",
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("external write should request permission")
            .into_permission();
        assert_eq!(request.tool.as_str(), "js/write_file");
        let expected_target = target
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(target.file_name().unwrap());
        assert_eq!(
            request.input.as_str(),
            expected_target.to_string_lossy().as_ref()
        );
        request
            .reply
            .send(UserDecision::AllowOnce)
            .expect("permission request receiver dropped");

        write
            .await
            .expect("write task panicked")
            .expect("approved external write should succeed");
        assert_eq!(std::fs::read_to_string(target).unwrap(), "approved");
    }

    #[tokio::test]
    async fn js_file_host_permissions_use_js_tool_names_and_honor_denial() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let source = working_dir.join("source.txt");
        let target = working_dir.join("target.txt");
        std::fs::write(&source, "secret").unwrap();
        let permission = host_permission(working_dir, Action::Ask, Action::Deny);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);

        let read = tokio::spawn(call_read_file(
            permission.clone(),
            Some(ask_tx.clone()),
            source.clone(),
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("read should request permission")
            .into_permission();
        assert_eq!(request.tool, "js/read_file");
        assert_eq!(
            request.input.as_str(),
            source.canonicalize().unwrap().to_string_lossy().as_ref()
        );
        request
            .reply
            .send(UserDecision::Deny)
            .expect("read permission request receiver dropped");
        let error = read
            .await
            .expect("read task panicked")
            .expect_err("denied read must fail");
        assert!(error.contains("Permission denied by user"));

        let write = tokio::spawn(call_write_file(
            permission.clone(),
            Some(ask_tx.clone()),
            target.clone(),
            "forbidden",
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("write should request permission")
            .into_permission();
        assert_eq!(request.tool, "js/write_file");
        let expected_target = target
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(target.file_name().unwrap());
        assert_eq!(
            request.input.as_str(),
            expected_target.to_string_lossy().as_ref()
        );
        request
            .reply
            .send(UserDecision::Deny)
            .expect("write permission request receiver dropped");
        let error = write
            .await
            .expect("write task panicked")
            .expect_err("denied write must fail");
        assert!(error.contains("Permission denied by user"));
        assert!(!target.exists(), "denied write created the target");

        let spawn = tokio::spawn(call_spawn(
            permission,
            Some(ask_tx),
            "touch",
            vec![target.to_string_lossy().into_owned()],
        ));
        let request = ask_rx
            .recv()
            .await
            .expect("spawn should request permission")
            .into_permission();
        assert_eq!(request.tool, "bash");
        assert_eq!(
            request.input,
            canonical_spawn_permission_subject("touch", &[target.to_string_lossy().into_owned()])
                .unwrap()
        );
        request
            .reply
            .send(UserDecision::Deny)
            .expect("spawn permission request receiver dropped");
        let error = spawn
            .await
            .expect("spawn task panicked")
            .expect_err("denied spawn must fail");
        assert!(error.contains("Permission denied by user"));
        assert!(!target.exists(), "denied spawn created the target");
    }

    #[tokio::test]
    async fn spawn_restricted_command_is_denied_before_execution() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let target = working_dir.join("must-not-exist.txt");
        let permission = host_permission(working_dir, Action::Deny, Action::Deny);

        let error = call_spawn(
            permission,
            None,
            "touch",
            vec![target.to_string_lossy().into_owned()],
        )
        .await
        .expect_err("restricted spawn must fail");

        assert!(
            error.contains("Permission denied"),
            "unexpected permission error: {error}"
        );
        assert!(!target.exists(), "denied spawn created the target");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_preserves_output_and_exit_code_through_sandbox_wrapper() {
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let bridge = owner.bridge();
        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_spawn(Sandbox::new(false, "bwrap"), bridge, runtime)(
                "sh".to_string(),
                vec![
                    "-c".to_string(),
                    "printf stdout; printf stderr >&2; exit 7".to_string(),
                ],
            )
        })
        .await
        .expect("spawn output test task panicked")
        .expect("wrapped spawn should succeed");

        assert_eq!(result.stdout, "stdout");
        assert_eq!(result.stderr, "stderr");
        assert_eq!(result.code, 7);
    }

    #[cfg(feature = "sandbox")]
    #[tokio::test]
    async fn spawn_requested_unavailable_sandbox_starts_no_child() {
        let marker = std::env::current_dir().unwrap().join(format!(
            ".mini-agent-js-spawn-unavailable-{}",
            uuid::Uuid::new_v4()
        ));
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let bridge = owner.bridge();
        let marker_arg = marker.to_string_lossy().into_owned();
        let error = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_spawn(
                Sandbox::new(true, "__mini_agent_unavailable_sandbox__"),
                bridge,
                runtime,
            )("touch".to_string(), vec![marker_arg])
            .expect_err("unavailable required sandbox must deny JS spawn")
            .to_string()
        })
        .await
        .expect("spawn sandbox integration test task panicked");

        assert!(
            error.contains("unavailable"),
            "sandbox denial should explain backend unavailability: {error}"
        );
        let started = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(
            !started,
            "JS spawn must not start a child when required isolation is unavailable"
        );
    }

    #[cfg(all(feature = "sandbox", target_os = "macos"))]
    #[tokio::test]
    async fn spawn_uses_real_macos_seatbelt_write_boundary() {
        let sandbox = Sandbox::new(true, "seatbelt");
        if sandbox.policy() == SandboxPolicy::RequiredButUnavailable {
            crate::sandbox::skip_unusable_real_sandbox_test(
                "real macOS JS spawn test cannot run because Seatbelt preflight is denied",
            );
            return;
        }
        let outside_marker = std::env::current_dir()
            .unwrap()
            .parent()
            .expect("test repository must not be filesystem root")
            .join(format!(
                ".mini-agent-js-spawn-seatbelt-denied-{}",
                uuid::Uuid::new_v4()
            ));
        let script = format!(
            "if touch '{}' 2>/dev/null; then exit 10; fi; printf JS_SPAWN_SEATBELT_PASS",
            outside_marker.to_string_lossy().replace('\'', "'\"'\"'")
        );
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let bridge = owner.bridge();
        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            make_spawn(sandbox, bridge, runtime)("bash".to_string(), vec!["-c".to_string(), script])
                .expect("Seatbelt-wrapped JS spawn should complete")
        })
        .await
        .expect("spawn Seatbelt integration test task panicked");

        let escaped = outside_marker.exists();
        let _ = std::fs::remove_file(&outside_marker);
        assert_eq!(result.code, 0, "unexpected stderr: {}", result.stderr);
        assert_eq!(result.stdout, "JS_SPAWN_SEATBELT_PASS");
        assert!(!escaped, "JS spawn escaped the Seatbelt write boundary");
    }

    #[tokio::test]
    async fn js_file_host_permissions_repeated_reads_trigger_doom_loop_detection() {
        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();
        let source = working_dir.join("source.txt");
        std::fs::write(&source, "allowed").unwrap();
        let permission = host_permission(working_dir, Action::Allow, Action::Deny);

        for _ in 0..2 {
            let contents = call_read_file(permission.clone(), None, source.clone())
                .await
                .expect("first two reads should be allowed");
            assert_eq!(contents, "allowed");
        }

        let error = call_read_file(permission, None, source)
            .await
            .expect_err("third identical read should trigger doom-loop denial");
        assert!(
            error.contains("Doom loop: repeated identical tool call"),
            "unexpected doom-loop error: {error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_host_permissions_write_rejects_broken_final_symlink() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let external_target = external_dir.join("created-through-link.txt");
        let allowed_link = working_dir.join("safe-link.txt");
        symlink(&external_target, &allowed_link).unwrap();

        let error = call_write_file(
            standard_permission(working_dir),
            None,
            allowed_link,
            "forbidden",
        )
        .await
        .expect_err("final symlink should be rejected");

        assert!(
            error.to_string().contains("does not follow final symlinks"),
            "unexpected permission error: {error}"
        );
        assert!(
            !external_target.exists(),
            "permission denial must happen before the symlink target is written"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_host_permissions_write_denies_symlinked_parent_escape() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let working_dir = temp.path().join("workspace");
        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&working_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();
        let linked_dir = working_dir.join("linked-dir");
        symlink(&external_dir, &linked_dir).unwrap();
        let allowed_path = linked_dir.join("created-through-parent-link.txt");
        let external_target = external_dir.join("created-through-parent-link.txt");

        let error = call_write_file(
            standard_permission(working_dir),
            None,
            allowed_path,
            "forbidden",
        )
        .await
        .expect_err("external target beneath symlinked parent should require permission");

        assert!(
            error.to_string().contains("Permission denied"),
            "unexpected permission error: {error}"
        );
        assert!(
            !external_target.exists(),
            "permission denial must happen before the symlinked parent target is written"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn js_file_host_permissions_reject_target_and_parent_swaps() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("js-write-permission");
        let workspace = temp.path().join("workspace");
        let parent = workspace.join("parent");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let source = workspace.join("source.txt");
        let original = workspace.join("original.txt");
        std::fs::write(&source, "approved identity").unwrap();
        let approved_read = resolve_read_target(&workspace, source.to_str().unwrap())
            .await
            .expect("resolve read target");
        std::fs::rename(&source, &original).unwrap();
        std::fs::write(&source, "replacement").unwrap();
        let error = read_approved_file(approved_read)
            .await
            .expect_err("replaced read target must fail");
        assert!(
            error
                .to_string()
                .contains("Path changed after permission check"),
            "unexpected read swap error: {error}"
        );

        let target = parent.join("created.txt");
        let external_target = external.join("created.txt");
        let approved_write = resolve_write_target(&workspace, target.to_str().unwrap())
            .await
            .expect("resolve write target");
        let original_parent = workspace.join("original-parent");
        std::fs::rename(&parent, &original_parent).unwrap();
        symlink(&external, &parent).unwrap();
        let error = write_approved_file(approved_write, "must not escape".to_string())
            .await
            .expect_err("swapped parent must fail");
        assert!(!error.to_string().is_empty(), "parent swap error was empty");
        assert!(
            !external_target.exists(),
            "parent swap redirected the approved write"
        );
    }

    #[tokio::test]
    async fn guarded_absolute_write_preserves_the_authorized_preimage_at_publication() {
        use rig::tool::Tool;
        let temp = TempDir::new_canonical("js-guarded-write-caller");
        let file = temp.path().join("doc.txt");
        for changed in [false, true] {
            std::fs::write(&file, "aaaa").unwrap();
            let tracker = crate::agent::tools::ReadTracker::new(true);
            crate::agent::tools::ReadTool::new_with_tracker(None, None, None, 100, tracker.clone())
                .call(crate::agent::tools::ReadArgs {
                    path: file.to_string_lossy().into_owned(),
                    ..Default::default()
                })
                .await
                .unwrap();
            let diffs = Arc::new(Mutex::new(Vec::new()));
            let guard = JsWriteGuard {
                tracker,
                diff_options: Default::default(),
                permission: None,
                max_text_file_size: 1024,
                diffs: diffs.clone(),
            };
            let target = resolve_write_target(temp.path(), file.to_str().unwrap())
                .await
                .unwrap();
            let changed_file = file.clone();
            let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
                if changed {
                    // Same-length, same-inode mutation after authorization.
                    std::fs::write(changed_file, "bbbb").unwrap();
                }
            });
            let result = GUARDED_WRITE_PREPUBLICATION
                .scope(
                    std::cell::RefCell::new(Some(hook)),
                    write_guarded_path(
                        &guard,
                        target,
                        "model".into(),
                        crate::fs::AtomicWriteCancellation::default(),
                    ),
                )
                .await;
            if changed {
                assert!(
                    matches!(result, Err(EffectServiceError::TargetChanged)),
                    "{result:?}"
                );
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "bbbb");
                assert!(
                    diffs.lock().unwrap().is_empty(),
                    "rejected write published a diff"
                );
            } else {
                result.unwrap();
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "model");
                assert_eq!(diffs.lock().unwrap().len(), 1);
            }
        }
    }

    /// A guarded overwrite publishes only against the preimage it authorized:
    /// a same-length in-place change after the guard must not be replaced.
    #[tokio::test]
    async fn approved_replace_with_base_rejects_a_changed_target() {
        let temp = TempDir::new("js-write-base");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let file = workspace.join("doc.txt");
        std::fs::write(&file, "aaaa").unwrap();
        let base = crate::fs::ContentDigest::of(b"aaaa");
        let target = resolve_write_target(&workspace, file.to_str().unwrap())
            .await
            .expect("resolve write target");
        assert!(matches!(target.mode, WriteMode::Replace));
        // Another process edits the file after the overwrite guard ran.
        std::fs::write(&file, "bbbb").unwrap();
        let error = write_approved_file_cancellable(
            target,
            "model".to_string(),
            Some(base),
            crate::fs::AtomicWriteCancellation::default(),
        )
        .await
        .expect_err("changed preimage must not be overwritten");
        assert!(
            matches!(error, EffectServiceError::TargetChanged),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "bbbb");
        // An unchanged preimage still replaces.
        let target = resolve_write_target(&workspace, file.to_str().unwrap())
            .await
            .unwrap();
        write_approved_file_cancellable(
            target,
            "model".to_string(),
            Some(crate::fs::ContentDigest::of(b"bbbb")),
            crate::fs::AtomicWriteCancellation::default(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "model");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_timeout_reports_execution_timed_out() {
        let runtime = tokio::runtime::Handle::current();
        let owner = PermissionBridgeOwner::new(None, None, STEP_TIMEOUT);
        let bridge = owner.bridge();
        // The effect timeout is also the absolute wall-clock deadline for executable
        // preparation (PATH resolution, identity checks and the sealed snapshot copy on a
        // bounded, process-wide pool of preparation slots shared with concurrently running
        // spawn tests). A 25 ms budget let a loaded parallel run expire that deadline before
        // the process ever started, which correctly reports `effect timed out` instead of the
        // execution timeout this test proves. Keep a budget preparation always meets while the
        // child still outlives it by an order of magnitude, so only the process deadline fires.
        let spawn_timeout = Duration::from_secs(2);
        let result = tokio::task::spawn_blocking(move || {
            let _owner = owner;
            let spawn = make_spawn_with_timeout(
                Sandbox::new(false, "bwrap"),
                bridge,
                runtime,
                spawn_timeout,
            );
            spawn("sleep".to_string(), vec!["60".to_string()])
                .expect("spawn should return Ok with timed_out=true, not Err")
        })
        .await
        .expect("spawn timeout test task panicked");

        assert!(
            result.timed_out,
            "timed_out must be true when deadline expires"
        );
        assert_eq!(result.code, -1, "timed-out process has no exit code");
    }

    #[tokio::test]
    async fn read_lines_tail_seeks_from_the_end_of_a_file_over_the_scan_limit() {
        use std::io::{Seek, Write};
        let directory = TempDir::new("js-read-lines-tail");
        let path = directory.path().join("big.log");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            // A sparse file larger than the forward-scan limit, then a few real lines.
            file.seek(std::io::SeekFrom::Start(
                READ_LINES_MAX_SCAN_BYTES + 4 * 1024 * 1024,
            ))
            .unwrap();
            file.write_all(b"\nalpha\r\nbeta\ngamma\ndelta\n").unwrap();
        }
        let tail = |from: i64, count: u32| {
            let path = path.clone();
            async move {
                let mut file = tokio::fs::File::open(path).await.unwrap();
                let keep = (from.unsigned_abs() as usize).min(count as usize);
                super::seek_to_tail(&mut file, keep).await.unwrap();
                super::read_lines_range(tokio::io::BufReader::new(file), from, count)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            tail(-3, 100).await,
            (vec!["beta".into(), "gamma".into(), "delta".into()], true)
        );
        assert_eq!(tail(-1, 100).await, (vec!["delta".into()], true));
        assert_eq!(
            tail(-2, 100).await.0,
            vec!["gamma".to_string(), "delta".to_string()]
        );
        // Forward reads of the same file still hit the scan limit.
        let file = tokio::fs::File::open(&path).await.unwrap();
        assert_eq!(
            super::read_lines_range(tokio::io::BufReader::new(file), 1, 5)
                .await
                .unwrap_err(),
            EffectServiceError::OutputLimit
        );
    }

    #[tokio::test]
    async fn read_lines_tail_seek_matches_the_streaming_tail_on_small_inputs() {
        let cases: [&[u8]; 6] = [
            b"",
            b"a",
            b"a\n",
            b"a\nb\nc",
            b"a\r\nb\r\nc\r\n",
            b"\n\n\nx\n\n",
        ];
        for data in cases {
            for keep in 1..6i64 {
                let mut cursor = std::io::Cursor::new(data.to_vec());
                super::seek_to_tail(&mut cursor, keep as usize)
                    .await
                    .unwrap();
                let seeked = super::read_lines_range(
                    tokio::io::BufReader::new(&data[cursor.position() as usize..]),
                    -keep,
                    100,
                )
                .await
                .unwrap();
                let streamed = super::read_lines_range(tokio::io::BufReader::new(data), -keep, 100)
                    .await
                    .unwrap();
                assert_eq!(seeked, streamed, "{data:?} keep={keep}");
            }
        }
    }

    #[tokio::test]
    async fn read_lines_range_streams_head_tail_and_bounds_long_lines() {
        let data: &[u8] = b"one\r\ntwo\nthree\n";
        let run = |from: i64, count: u32| async move {
            super::read_lines_range(tokio::io::BufReader::new(data), from, count)
                .await
                .unwrap()
        };
        assert_eq!(
            run(1, 10).await,
            (vec!["one".into(), "two".into(), "three".into()], true)
        );
        assert_eq!(run(2, 1).await, (vec!["two".into()], false));
        assert_eq!(
            run(-2, 10).await,
            (vec!["two".into(), "three".into()], true)
        );
        assert_eq!(run(9, 1).await, (Vec::<String>::new(), true));
        // A final line without a newline is still a line; empty input has none.
        let (lines, eof) = super::read_lines_range(tokio::io::BufReader::new(&b"a\nb"[..]), 1, 5)
            .await
            .unwrap();
        assert_eq!((lines, eof), (vec!["a".into(), "b".into()], true));
        let (lines, _) = super::read_lines_range(tokio::io::BufReader::new(&b""[..]), 1, 5)
            .await
            .unwrap();
        assert!(lines.is_empty());
        // Over-long lines are truncated but still counted as one line.
        let mut long = vec![b'z'; READ_LINES_MAX_LINE_BYTES * 3];
        long.extend_from_slice(b"\nnext\n");
        let (lines, _) = super::read_lines_range(tokio::io::BufReader::new(&long[..]), 1, 5)
            .await
            .unwrap();
        assert_eq!(lines[0].len(), READ_LINES_MAX_LINE_BYTES);
        assert_eq!(lines[1], "next");
    }
}

#[cfg(all(test, feature = "hooks", unix))]
mod brokered_hook_gate_tests {
    use super::*;
    use crate::extras::hooks::dispatcher::HookDispatcher;
    use crate::extras::hooks::settings::{HookGroup, HookHandler, HookTrust, HooksConfig};

    fn exit_two_on(matcher: &str) -> HooksConfig {
        let mut config = HooksConfig::new();
        config.insert(
            "PreToolUse".into(),
            vec![HookGroup {
                matcher: Some(matcher.into()),
                hooks: vec![HookHandler {
                    kind: "command".into(),
                    command: Some("/bin/sh".into()),
                    args: Some(vec!["-c".into(), "echo blocked >&2; exit 2".into()]),
                    timeout: Some(10),
                    is_async: false,
                    condition: None,
                    once: false,
                    trust: HookTrust::Trusted,
                    env: Default::default(),
                }],
            }],
        );
        config
    }

    #[tokio::test]
    async fn write_fetch_and_spawn_effects_are_gated_under_their_tool_names() {
        let _guard = crate::tests::fake_model::dispatcher_guard::acquire();
        let write = EffectOperation::WriteFile {
            path: "a.txt".into(),
            content: "x".into(),
        };
        let fetch = EffectOperation::Fetch {
            url: "https://example.invalid/".into(),
            method: crate::extras::js::protocol::HttpMethod::Get,
            headers: Vec::new(),
            body: None,
        };
        let spawn = EffectOperation::Spawn {
            program: "ls".into(),
            arguments: vec!["-l".into()],
            options: Default::default(),
        };
        let reads = EffectOperation::ReadFile {
            path: "a.txt".into(),
        };
        for (matcher, denied) in [
            ("write", [true, false, false]),
            ("web_fetch", [false, true, false]),
            ("bash", [false, false, true]),
            ("js_spawn", [false, false, true]),
        ] {
            crate::extras::hooks::init_dispatcher(
                HookDispatcher::from_config(&exit_two_on(matcher)).unwrap(),
            );
            for (operation, expect_denied) in [&write, &fetch, &spawn].into_iter().zip(denied) {
                let result = gate_brokered_effect_with_hooks(operation).await;
                if expect_denied {
                    assert!(
                        matches!(result, Err(HostEffectError::PermissionDenied)),
                        "{matcher}: {operation:?}"
                    );
                } else {
                    assert!(result.is_ok(), "{matcher}: {operation:?}");
                }
            }
            // Reads are not hook-gated effects.
            assert!(gate_brokered_effect_with_hooks(&reads).await.is_ok());
        }
    }
}
