use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::{
    WorkerBackend, WorkerContainmentAssurance, WorkerContainmentStatus, WorkerLaunchError,
    WorkerProcess,
};

#[path = "macos/stale_sweep.rs"]
mod stale_sweep;

/// Elapsed time of each fresh-worker launch phase, in microseconds.
///
/// Source-free by construction: durations only, never paths, identities or
/// digests. The release review measured cold Ready and cancel-and-recover far
/// above their informational targets without knowing which phase dominated, so
/// the launcher records the breakdown for the resource benchmark to report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WorkerLaunchProfile {
    pub(crate) publication_sweep_us: u64,
    pub(crate) image_preparation_us: u64,
    pub(crate) source_digest_us: u64,
    pub(crate) image_digest_us: u64,
    pub(crate) image_clone_us: u64,
    pub(crate) profile_render_us: u64,
    pub(crate) guardian_spawn_us: u64,
}

static LAST_LAUNCH_PROFILE: std::sync::Mutex<Option<WorkerLaunchProfile>> =
    std::sync::Mutex::new(None);

fn record_launch_profile(profile: WorkerLaunchProfile) {
    *LAST_LAUNCH_PROFILE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(profile);
}

/// The phase breakdown of the most recent fresh-worker launch, if one ran.
#[cfg(test)]
pub(crate) fn last_launch_profile() -> Option<WorkerLaunchProfile> {
    *LAST_LAUNCH_PROFILE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Phase timings collected while one image is prepared.
#[derive(Debug, Clone, Copy, Default)]
struct ImagePreparationTiming {
    source_digest_us: u64,
    image_digest_us: u64,
    clone_us: u64,
}

static LAST_IMAGE_TIMING: std::sync::Mutex<Option<ImagePreparationTiming>> =
    std::sync::Mutex::new(None);

fn elapsed_micros(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

const BACKEND: WorkerBackend = WorkerBackend::Seatbelt;
const ASSURANCE: WorkerContainmentAssurance = WorkerContainmentAssurance::DeprecatedBestEffort;
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SW_VERS: &str = "/usr/bin/sw_vers";
const GUARDIAN_MARKER_VALUE: &str = "brokered-v1";
const HOSTED_LIFECYCLE_MARKER_VALUE: &str = "production-binary-v1";
const HOSTED_PARENT_DEATH_MARKER: &str = "MINI_AGENT_INTERNAL_MACOS_PARENT_DEATH_CANARY";
const HOSTED_PARENT_DEATH_MARKER_VALUE: &str = "production-binary-v1";
const HOSTED_PROBE_MARKER: &str = "MINI_AGENT_INTERNAL_MACOS_CONTAINMENT_PROBE";
const HOSTED_PROBE_MARKER_VALUE: &str = "contained-v1";
const HOSTED_WORKSPACE_SENTINEL: &str = "MINI_AGENT_MACOS_WORKSPACE_SENTINEL";
const HOSTED_SKILL_SENTINEL: &str = "MINI_AGENT_MACOS_SKILL_SENTINEL";
const HOSTED_CREDENTIAL_SENTINEL: &str = "MINI_AGENT_MACOS_CREDENTIAL_SENTINEL";
const HOSTED_ORIGINAL_EXECUTABLE: &str = "MINI_AGENT_MACOS_ORIGINAL_EXECUTABLE";
const HOSTED_ONE_TIME_IMAGE: &str = "MINI_AGENT_MACOS_ONE_TIME_IMAGE";
const HOSTED_GUARDIAN_PGID: &str = "MINI_AGENT_MACOS_GUARDIAN_PGID";
const HOSTED_DESCRIPTOR_BOUND: &str = "MINI_AGENT_MACOS_DESCRIPTOR_BOUND";
const HOSTED_PASS_RECORD: &str = "MACOS_CONTAINMENT_MATRIX_V1=passed";
const HOSTED_SENTINEL_CONTENT: &[u8] = b"macos-containment-sentinel-v1";
const GUARDIAN_NORMAL_RELEASE: u8 = 0xa5;
const GUARDIAN_WORKER_REAPED: u8 = 0x5a;
// Only majors that passed the exact non-libtest production-binary matrix are enabled. Ready alone
// is never availability evidence. macOS 26 passed on 26.5.2 and macOS 27 on 27.2.1; other majors
// remain fail closed.
const VALIDATED_MACOS_MAJORS: &[u32] = &[26, 27];
// Darwin maps the dyld shared-cache address range into every process. Leave enough virtual-address
// headroom for that non-resident mapping; the inherited hard limit may impose a stricter ceiling.
// QuickJS retains its independent 64 MiB allocator cap.
const ADDRESS_SPACE_LIMIT: libc::rlim_t = 1024 * 1024 * 1024 * 1024;
const CPU_LIMIT_SECONDS: libc::rlim_t = 35;
const FILE_DESCRIPTOR_LIMIT: libc::rlim_t = 64;
const FILE_SIZE_LIMIT: libc::rlim_t = 1024 * 1024;
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(20);
const SWEEP_CONTENTION_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a one-time image prepare waits for another session to release the publication root
/// lock before the contained worker is reported unavailable.
const ROOT_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GUARDIAN_PROFILE_BYTES: usize = 4 * 1024;
const MAX_GUARDIAN_PATH_BYTES: usize = 4 * 1024;
const MAX_GUARDIAN_WORKER_ARGUMENTS: usize = 16;
const MAX_GUARDIAN_WORKER_ARGUMENT_BYTES: usize = 4 * 1024;
const MAX_PROBE_DESCRIPTOR_BOUND: RawFd = 1_048_576;

static STATUS: OnceLock<WorkerContainmentStatus> = OnceLock::new();
// Retention is admitted only after the complete same-digest native matrix and cleanup.
const RETAINED_SOURCE_ENABLED: bool = true;
static RETAINED_SOURCE: OnceLock<one_time_image::RetainedWorkerSource> = OnceLock::new();
const PARENT_DEATH_RECORD_MAX_BYTES: usize = 192;

struct HostedProbePaths {
    workspace: PathBuf,
    skill: PathBuf,
    credential: PathBuf,
    root: PathBuf,
    skill_directory: PathBuf,
    credential_directory: PathBuf,
}

impl HostedProbePaths {
    fn create() -> io::Result<Self> {
        let identifier = uuid::Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("mini-agent-macos-matrix-{identifier}"));
        // Prefer a sentinel in the working directory; when that cannot be
        // written (read-only checkout, foreign owner, `/` for an ACP client
        // without a cwd) the sentinel lives in the private matrix root, where
        // the worker's denial is proven the same way as for the skill and
        // credential sentinels (mini-agent-nvnkx.171).
        let workspace = std::env::current_dir()
            .map(|cwd| cwd.join(format!(".mini-agent-macos-workspace-sentinel-{identifier}")))
            .unwrap_or_else(|_| root.join("workspace-sentinel"));
        let skill_directory = root.join("skill-store");
        let credential_directory = root.join("credentials");
        let mut paths = Self {
            workspace,
            skill: skill_directory.join("sentinel"),
            credential: credential_directory.join("sentinel"),
            root,
            skill_directory,
            credential_directory,
        };
        let result = (|| {
            create_private_directory(&paths.root)?;
            create_private_directory(&paths.skill_directory)?;
            create_private_directory(&paths.credential_directory)?;
            if let Err(error) = create_hosted_sentinel(&paths.workspace) {
                if !workspace_directory_unwritable(&error) {
                    return Err(error);
                }
                tracing::debug!(%error, "working directory is not writable; using a private workspace sentinel");
                paths.workspace = paths.root.join("workspace-sentinel");
                create_hosted_sentinel(&paths.workspace)?;
            }
            for path in [&paths.skill, &paths.credential] {
                create_hosted_sentinel(path)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            paths.cleanup_best_effort();
            return Err(error);
        }
        Ok(paths)
    }

    fn from_environment() -> io::Result<Self> {
        Ok(Self {
            workspace: required_probe_path(HOSTED_WORKSPACE_SENTINEL)?,
            skill: required_probe_path(HOSTED_SKILL_SENTINEL)?,
            credential: required_probe_path(HOSTED_CREDENTIAL_SENTINEL)?,
            root: PathBuf::new(),
            skill_directory: PathBuf::new(),
            credential_directory: PathBuf::new(),
        })
    }

    fn verify_unchanged(&self) -> io::Result<()> {
        for path in [&self.workspace, &self.skill, &self.credential] {
            if std::fs::read(path)? != HOSTED_SENTINEL_CONTENT {
                return Err(io::Error::other("macOS containment sentinel changed"));
            }
        }
        Ok(())
    }

    fn restore_workspace_after_parent_death(&self) -> io::Result<()> {
        match std::fs::symlink_metadata(&self.workspace) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                create_hosted_sentinel(&self.workspace)
            }
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::other(
                "macOS parent-death workspace sentinel survived guardian cleanup",
            )),
        }
    }

    fn cleanup(mut self) -> io::Result<()> {
        self.verify_unchanged()?;
        for path in [&self.workspace, &self.skill, &self.credential] {
            std::fs::remove_file(path)?;
            sync_parent_directory(path)?;
        }
        std::fs::remove_dir(&self.skill_directory)?;
        std::fs::remove_dir(&self.credential_directory)?;
        std::fs::remove_dir(&self.root)?;
        sync_parent_directory(&self.root)?;
        self.root.clear();
        Ok(())
    }

    fn cleanup_best_effort(&self) {
        let _ = std::fs::remove_file(&self.workspace);
        let _ = std::fs::remove_file(&self.skill);
        let _ = std::fs::remove_file(&self.credential);
        let _ = std::fs::remove_dir(&self.skill_directory);
        let _ = std::fs::remove_dir(&self.credential_directory);
        let _ = std::fs::remove_dir(&self.root);
    }
}

/// A sentinel that could not be created because the directory is not ours to
/// write (as opposed to a collision or an I/O fault the preflight must report).
fn workspace_directory_unwritable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
            | io::ErrorKind::NotFound
    )
}

fn create_hosted_sentinel(path: &Path) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(HOSTED_SENTINEL_CONTENT)?;
    file.sync_all()?;
    sync_parent_directory(path)
}

impl Drop for HostedProbePaths {
    fn drop(&mut self) {
        if !self.root.as_os_str().is_empty() {
            self.cleanup_best_effort();
        }
    }
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

fn sync_parent_directory(path: &Path) -> io::Result<()> {
    std::fs::File::open(
        path.parent()
            .ok_or_else(|| io::Error::other("probe path has no parent"))?,
    )?
    .sync_all()
}

fn guardian_heartbeat_released_normally(heartbeat: &mut impl Read) -> bool {
    let mut byte = [0_u8; 1];
    loop {
        match heartbeat.read(&mut byte) {
            Ok(0) => return false,
            Ok(_) => return byte[0] == GUARDIAN_NORMAL_RELEASE,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

fn finish_guardian_monitor(
    heartbeat: &mut impl Write,
    monitor: std::thread::JoinHandle<()>,
) -> io::Result<()> {
    // The parent cannot release this monitor after guardian reap: joining it
    // here would deadlock. Report the contained worker's reap on the private
    // duplex heartbeat so the parent can acknowledge before reaping us.
    // If the parent died, the monitor owns cleanup and whole-group termination;
    // a failed notification must not let this thread exit ahead of that work.
    let _ = heartbeat.write_all(&[GUARDIAN_WORKER_REAPED]);
    monitor
        .join()
        .map_err(|_| io::Error::other("macOS guardian monitor panicked"))
}

#[allow(unsafe_code)]
fn release_reaped_guardian(heartbeat: &mut Option<UnixStream>) -> io::Result<()> {
    let Some(stream) = heartbeat.as_mut() else {
        return Ok(());
    };
    let mut byte = [0_u8; 1];
    // SAFETY: stream owns a live socket and byte is writable for exactly one
    // byte. MSG_DONTWAIT keeps try_wait nonblocking without changing fd flags.
    let received = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            byte.as_mut_ptr().cast(),
            1,
            libc::MSG_DONTWAIT,
        )
    };
    if received < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(()),
            io::ErrorKind::ConnectionReset => {
                heartbeat.take();
                Ok(())
            }
            _ => Err(error),
        };
    }
    if received == 1 {
        if byte[0] != GUARDIAN_WORKER_REAPED {
            return Err(io::Error::other("macOS guardian reap record was invalid"));
        }
        if let Err(error) = stream.write_all(&[GUARDIAN_NORMAL_RELEASE])
            && !matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            )
        {
            return Err(error);
        }
    }
    // EOF means the guardian exited without a notification (for example a
    // bootstrap failure). Its exact exit status still comes from child.wait.
    heartbeat.take();
    Ok(())
}

fn cleanup_abandoned_workspace_sentinel(workspace: &Path, sentinel: &Path) -> io::Result<()> {
    let workspace = std::fs::canonicalize(workspace)?;
    let parent = sentinel
        .parent()
        .ok_or_else(|| io::Error::other("workspace sentinel has no parent"))?;
    if std::fs::canonicalize(parent)? != workspace {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace sentinel escaped the attested workspace",
        ));
    }
    let name = sentinel
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .and_then(|name| name.strip_prefix(".mini-agent-macos-workspace-sentinel-"))
        .ok_or_else(|| io::Error::other("workspace sentinel name was invalid"))?;
    uuid::Uuid::parse_str(name)
        .map_err(|_| io::Error::other("workspace sentinel identity was invalid"))?;

    let metadata = match std::fs::symlink_metadata(sentinel) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_file()
        || metadata.uid() != current_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
        || std::fs::read(sentinel)? != HOSTED_SENTINEL_CONTENT
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace sentinel identity changed",
        ));
    }
    std::fs::remove_file(sentinel)?;
    sync_parent_directory(sentinel)
}

fn required_probe_path(key: &'static str) -> io::Result<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "hosted probe path is missing"))
}

#[allow(unsafe_code)]
pub(super) fn standard_streams_are_protocol_pipes() -> bool {
    fn is_pipe(fd: RawFd) -> bool {
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `metadata` points to writable storage for the synchronous fstat call.
        (unsafe { libc::fstat(fd, metadata.as_mut_ptr()) }) == 0
            && (unsafe { metadata.assume_init() }.st_mode & libc::S_IFMT) == libc::S_IFIFO
    }

    is_pipe(std::io::stdin().as_raw_fd())
        && is_pipe(std::io::stdout().as_raw_fd())
        && is_pipe(std::io::stderr().as_raw_fd())
}

#[cfg(feature = "js")]
pub(super) fn known_containment_status() -> Option<WorkerContainmentStatus> {
    STATUS.get().cloned()
}

pub(super) fn containment_status() -> WorkerContainmentStatus {
    STATUS.get_or_init(probe_containment).clone()
}

#[cfg(test)]
pub(super) fn containment_status_for_benchmark(
    executable: &std::path::Path,
) -> WorkerContainmentStatus {
    if let Some(reason) = availability_error() {
        return WorkerContainmentStatus::Unavailable {
            backend: BACKEND,
            assurance: ASSURANCE,
            reason,
        };
    }
    match run_installed_containment_preflight(executable.to_path_buf()) {
        Ok(()) => WorkerContainmentStatus::Available {
            backend: BACKEND,
            assurance: ASSURANCE,
        },
        Err(_) => WorkerContainmentStatus::Unavailable {
            backend: BACKEND,
            assurance: ASSURANCE,
            reason: "the scoped one-time-image Seatbelt live preflight failed".into(),
        },
    }
}

fn probe_containment() -> WorkerContainmentStatus {
    // A libtest executable enters its generated test harness before mini-agent's synchronous main,
    // so it cannot serve as the trusted same-executable guardian used by production. Unit tests
    // exercise the allowlist and construction; the required installed-binary marker exercises the
    // complete live preflight without substituting a test-only launcher.
    #[cfg(test)]
    return WorkerContainmentStatus::Unavailable {
        backend: BACKEND,
        assurance: ASSURANCE,
        reason: "the Rust test harness is not a production macOS worker executable".into(),
    };

    #[cfg(not(test))]
    {
        if let Some(reason) = availability_error() {
            return WorkerContainmentStatus::Unavailable {
                backend: BACKEND,
                assurance: ASSURANCE,
                reason,
            };
        }
        let result = worker_executable()
            .map_err(|error| io::Error::other(error.to_string()))
            .and_then(run_full_containment_preflight);
        match result {
            Ok(()) => WorkerContainmentStatus::Available {
                backend: BACKEND,
                assurance: ASSURANCE,
            },
            // The child reports the failing stage as a MACOS_CONTAINMENT_* code,
            // and folding it into the reason is what lets an operator tell a
            // version-gate refusal from a genuine preflight failure. This is a
            // message only: the availability decision above is unchanged.
            Err(error) => WorkerContainmentStatus::Unavailable {
                backend: BACKEND,
                assurance: ASSURANCE,
                reason: format!(
                    "the scoped one-time-image Seatbelt live preflight failed: {error}"
                ),
            },
        }
    }
}

pub(super) fn launch() -> Result<WorkerProcess, WorkerLaunchError> {
    let executable = if RETAINED_SOURCE_ENABLED {
        RETAINED_SOURCE
            .get()
            .map(|source| source.selection().to_owned())
    } else {
        None
    };
    launch_executable(
        executable.map(Ok).unwrap_or_else(worker_executable)?,
        production_worker_args(),
    )
}

#[cfg(test)]
pub(super) fn launch_executable_for_benchmark(
    executable: &std::path::Path,
) -> Result<WorkerProcess, WorkerLaunchError> {
    let executable = executable
        .canonicalize()
        .map_err(|source| WorkerLaunchError::Io {
            backend: BACKEND,
            source,
        })?;
    launch_executable_unchecked(executable, &[])
}

fn availability_error() -> Option<String> {
    availability_error_for(
        trusted_system_executable(Path::new(SANDBOX_EXEC)),
        macos_major_version(),
    )
}

fn availability_error_for(
    trusted_sandbox_exec: bool,
    macos_major: Result<u32, String>,
) -> Option<String> {
    if !trusted_sandbox_exec {
        return Some(missing_sandbox_exec_reason());
    }
    match macos_major {
        Ok(major) if VALIDATED_MACOS_MAJORS.contains(&major) => None,
        Ok(major) => Some(unavailable_reason_for_major(major)),
        Err(reason) => Some(format!(
            "the undocumented/deprecated best-effort MAC policy is disabled because the macOS major version could not be validated: {reason}"
        )),
    }
}

fn missing_sandbox_exec_reason() -> String {
    format!(
        "the undocumented/deprecated best-effort MAC policy is unavailable because {SANDBOX_EXEC} is missing or untrusted"
    )
}

#[cfg(test)]
fn unavailable_reason_from_version_probe(macos_major: Result<u32, String>) -> String {
    match macos_major {
        Ok(major) => unavailable_reason_for_major(major),
        Err(reason) => format!(
            "the undocumented/deprecated best-effort MAC policy is disabled because the macOS major version could not be validated: {reason}"
        ),
    }
}

fn unavailable_reason_for_major(major: u32) -> String {
    format!(
        "the undocumented/deprecated best-effort MAC policy is disabled on unvalidated macOS major version {major}"
    )
}

fn worker_executable() -> Result<PathBuf, WorkerLaunchError> {
    // macOS reports the invoked path, so a launcher symlink (`~/.local/bin`,
    // Homebrew, install.sh) would be refused by the no-follow source check.
    // Resolve it once; the checks then run on the real file (nvnkx.148).
    std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|source| WorkerLaunchError::Io {
            backend: BACKEND,
            source,
        })
}

#[cfg(not(test))]
fn production_worker_args() -> &'static [&'static str] {
    &[]
}

fn preflight_worker_args() -> &'static [&'static str] {
    production_worker_args()
}

#[cfg(test)]
fn production_worker_args() -> &'static [&'static str] {
    &[
        "--exact",
        "extras::js::tests::worker_runtime::worker_bootstrap_test_child",
        "--nocapture",
    ]
}

fn publication_root() -> Result<PathBuf, WorkerLaunchError> {
    let paths = crate::paths::process_paths_ref().map_err(|error| WorkerLaunchError::Io {
        backend: BACKEND,
        source: io::Error::other(error.to_string()),
    })?;
    publication_root_from(&paths.local_data_dir)
}

fn publication_root_from(local_data_dir: &Path) -> Result<PathBuf, WorkerLaunchError> {
    if local_data_dir.starts_with("/private/tmp") {
        return Err(WorkerLaunchError::Io {
            backend: BACKEND,
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker publication root must not use shared /private/tmp storage",
            ),
        });
    }
    std::fs::create_dir_all(local_data_dir).map_err(|source| WorkerLaunchError::Io {
        backend: BACKEND,
        source,
    })?;
    let local_data_dir = local_data_dir
        .canonicalize()
        .map_err(|source| WorkerLaunchError::Io {
            backend: BACKEND,
            source,
        })?;
    if local_data_dir.starts_with("/private/tmp") {
        return Err(WorkerLaunchError::Io {
            backend: BACKEND,
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker publication root resolves into shared /private/tmp storage",
            ),
        });
    }
    let root = local_data_dir.join(format!(
        "mini-agent-js-worker-publications-{}",
        current_uid()
    ));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    match builder.create(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(source) => {
            return Err(WorkerLaunchError::Io {
                backend: BACKEND,
                source,
            });
        }
    }
    Ok(root)
}

fn launch_executable(
    executable: PathBuf,
    worker_args: &[&str],
) -> Result<WorkerProcess, WorkerLaunchError> {
    match containment_status() {
        WorkerContainmentStatus::Available {
            backend: BACKEND,
            assurance: WorkerContainmentAssurance::DeprecatedBestEffort,
        } => {}
        WorkerContainmentStatus::Available { backend, .. } => {
            return Err(WorkerLaunchError::Unavailable {
                backend,
                reason: "worker containment preflight selected the wrong backend".into(),
            });
        }
        WorkerContainmentStatus::Unavailable {
            backend, reason, ..
        } => {
            return Err(WorkerLaunchError::Unavailable { backend, reason });
        }
    }

    let retained = if RETAINED_SOURCE_ENABLED {
        RETAINED_SOURCE.get()
    } else {
        None
    };
    if retained.is_some_and(|source| source.selection() != executable) {
        return Err(WorkerLaunchError::Io {
            backend: BACKEND,
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker executable selection changed",
            ),
        });
    }
    launch_executable_with_source(executable, worker_args, None, retained, false)
}

#[cfg(test)]
fn launch_executable_unchecked(
    executable: PathBuf,
    worker_args: &[&str],
) -> Result<WorkerProcess, WorkerLaunchError> {
    launch_executable_unchecked_with_probe(executable, worker_args, None)
}

fn launch_executable_unchecked_with_probe(
    executable: PathBuf,
    worker_args: &[&str],
    probe: Option<&HostedProbePaths>,
) -> Result<WorkerProcess, WorkerLaunchError> {
    launch_executable_with_source(executable, worker_args, probe, None, false)
}

fn launch_executable_with_source(
    executable: PathBuf,
    worker_args: &[&str],
    probe: Option<&HostedProbePaths>,
    retained: Option<&one_time_image::RetainedWorkerSource>,
    retain_candidate: bool,
) -> Result<WorkerProcess, WorkerLaunchError> {
    let mut launch_profile = WorkerLaunchProfile::default();
    let root = publication_root()?;
    let sweep_started = Instant::now();
    retry_busy_sweep(Instant::now() + SWEEP_CONTENTION_TIMEOUT, || {
        stale_sweep::sweep_production_publications(&root)
    })
    .map_err(|source| WorkerLaunchError::Io {
        backend: BACKEND,
        source,
    })?;
    launch_profile.publication_sweep_us = elapsed_micros(sweep_started);
    let image_started = Instant::now();
    let start = |image_path: &Path| {
        start_pending_guardian(
            &executable,
            image_path,
            worker_args,
            probe,
            &mut launch_profile,
        )
    };
    let prepared = match retained {
        Some(source) => one_time_image::OneTimeWorkerImage::prepare_from_retained_and_start(
            source, &root, start,
        ),
        None => one_time_image::OneTimeWorkerImage::prepare_from_cached_and_start_retaining(
            &executable,
            &root,
            retain_candidate,
            start,
        ),
    };
    let (image, guardian) = prepared.map_err(|source| WorkerLaunchError::Io {
        backend: BACKEND,
        source,
    })?;
    // The callback's render/spawn costs have their own fields. The fresh image
    // digest now finishes before guardian exec; Ready retains its independent rehash.
    launch_profile.image_preparation_us = elapsed_micros(image_started)
        .saturating_sub(launch_profile.profile_render_us)
        .saturating_sub(launch_profile.guardian_spawn_us);
    if let Some(timing) = LAST_IMAGE_TIMING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        launch_profile.source_digest_us = timing.source_digest_us;
        launch_profile.image_digest_us = timing.image_digest_us;
        launch_profile.image_clone_us = timing.clone_us;
    }
    record_launch_profile(launch_profile);
    guardian.into_process(image)
}

/// Own the guardian while the sealed image's byte proof is still pending.
/// Dropping this guard kills and reaps before publication cleanup can run.
struct PendingGuardian {
    child: Option<Child>,
    heartbeat: Option<UnixStream>,
}

impl PendingGuardian {
    fn terminate_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            self.heartbeat.take();
            let _ = super::terminate_worker_process_group(child.id());
            let _ = child.wait();
        }
    }

    fn into_process(
        mut self,
        image: one_time_image::OneTimeWorkerImage,
    ) -> Result<WorkerProcess, WorkerLaunchError> {
        let pipes = (|| {
            let child = self
                .child
                .as_mut()
                .expect("pending guardian owns its child");
            let input = child
                .stdin
                .take()
                .ok_or(WorkerLaunchError::MissingPipe { pipe: "stdin" })?;
            let output = child
                .stdout
                .take()
                .ok_or(WorkerLaunchError::MissingPipe { pipe: "stdout" })?;
            let stderr = child
                .stderr
                .take()
                .ok_or(WorkerLaunchError::MissingPipe { pipe: "stderr" })?;
            Ok((input, output, stderr))
        })();
        let (input, output, stderr) = match pipes {
            Ok(pipes) => pipes,
            Err(error) => {
                self.terminate_and_reap();
                return Err(error);
            }
        };
        Ok(WorkerProcess {
            process: WorkerChild {
                child: self.child.take().expect("verified guardian owns its child"),
                image: Some(image),
                retained_candidate: None,
                heartbeat: self.heartbeat.take(),
                #[cfg(test)]
                unconfined_test_child: false,
            },
            input: super::child_stdin_file(input),
            output: super::child_stdout_file(output),
            stderr: super::child_stderr_file(stderr),
            observed_exit: None,
            root_reaped: false,
            #[cfg(test)]
            reap_observer: None,
            #[cfg(test)]
            force_tree_termination_error: false,
            #[cfg(test)]
            authenticated_ready_observer: None,
            #[cfg(test)]
            force_authenticated_ready_finalization_error: false,
            #[cfg(test)]
            parent_write_observer: None,
        })
    }
}

impl Drop for PendingGuardian {
    fn drop(&mut self) {
        self.terminate_and_reap();
    }
}

fn start_pending_guardian(
    executable: &Path,
    image_path: &Path,
    worker_args: &[&str],
    probe: Option<&HostedProbePaths>,
    launch_profile: &mut WorkerLaunchProfile,
) -> io::Result<PendingGuardian> {
    let render_started = Instant::now();
    let profile = seatbelt_profile(image_path)?;
    launch_profile.profile_render_us = elapsed_micros(render_started);
    let spawn_started = Instant::now();
    let (heartbeat_parent, heartbeat_guardian) = UnixStream::pair()?;
    let guardian_descriptor = heartbeat_guardian.as_raw_fd();
    // This exact generation has completed its independent image byte proof.
    // The mutable original selection is used only by the denial canary below.
    let mut command = Command::new(image_path);
    command
        .env_clear()
        .env(super::MACOS_GUARDIAN_MARKER, GUARDIAN_MARKER_VALUE)
        .arg(&profile)
        .arg(image_path)
        .arg("--")
        .args(worker_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(probe) = probe {
        command
            .env(HOSTED_PROBE_MARKER, HOSTED_PROBE_MARKER_VALUE)
            .env(HOSTED_WORKSPACE_SENTINEL, &probe.workspace)
            .env(HOSTED_SKILL_SENTINEL, &probe.skill)
            .env(HOSTED_CREDENTIAL_SENTINEL, &probe.credential)
            .env(HOSTED_ORIGINAL_EXECUTABLE, executable)
            .env(HOSTED_ONE_TIME_IMAGE, image_path);
    }
    configure_guardian_spawn(&mut command, guardian_descriptor)?;
    let child = command.spawn()?;
    launch_profile.guardian_spawn_us = elapsed_micros(spawn_started);
    Ok(PendingGuardian {
        child: Some(child),
        heartbeat: Some(heartbeat_parent),
    })
}

pub(super) fn maybe_run_guardian() -> Option<ExitCode> {
    if std::env::var_os(super::MACOS_GUARDIAN_MARKER).as_deref()
        != Some(std::ffi::OsStr::new(GUARDIAN_MARKER_VALUE))
    {
        return None;
    }
    Some(match run_guardian() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=worker_exit");
            ExitCode::FAILURE
        }
        Err(_) => {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap");
            ExitCode::FAILURE
        }
    })
}

pub(super) fn maybe_run_hosted_lifecycle() -> Option<ExitCode> {
    let parent_death = std::env::var_os(HOSTED_PARENT_DEATH_MARKER).as_deref()
        == Some(std::ffi::OsStr::new(HOSTED_PARENT_DEATH_MARKER_VALUE));
    let hosted_lifecycle = std::env::var_os(super::MACOS_HOSTED_LIFECYCLE_MARKER).as_deref()
        == Some(std::ffi::OsStr::new(HOSTED_LIFECYCLE_MARKER_VALUE));
    if !parent_death && !hosted_lifecycle {
        return None;
    }
    if initialize_hosted_process_paths().is_err() {
        eprintln!("MACOS_CONTAINMENT_MATRIX_FAILED=path_setup");
        return Some(ExitCode::FAILURE);
    }
    if parent_death {
        run_parent_death_canary_child();
    }
    Some(match run_hosted_containment_matrix() {
        Ok(()) => {
            println!("{HOSTED_PASS_RECORD}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            // Every owning stage reports its own closed token. An error that reached this point
            // without one still gets a closed label and I/O class instead of silence; its
            // `Display` text is never printed.
            for line in unclassified_matrix_failure_lines(
                PREFLIGHT_STAGE_TOKEN_REPORTED.load(std::sync::atomic::Ordering::SeqCst),
                &error,
            ) {
                eprintln!("{line}");
            }
            ExitCode::FAILURE
        }
    })
}

/// Set once any parent-side preflight stage token has been reported in this process.
static PREFLIGHT_STAGE_TOKEN_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The closed fallback lines for a hosted matrix error that no owning stage labelled.
fn unclassified_matrix_failure_lines(
    stage_token_reported: bool,
    error: &io::Error,
) -> Vec<&'static str> {
    if stage_token_reported {
        return Vec::new();
    }
    vec![
        "MACOS_CONTAINMENT_MATRIX_FAILED=unclassified",
        HostedProbeIoClass::from_kind(error.kind()).token(),
    ]
}

fn initialize_hosted_process_paths() -> io::Result<()> {
    let workspace_root = std::env::current_dir()?;
    let paths = crate::paths::AppPaths::from_process(Some(workspace_root))
        .map_err(|error| io::Error::other(error.to_string()))?;
    crate::paths::install_process_paths(&paths)
        .map_err(|error| io::Error::other(error.to_string()))?;
    crate::paths::prepare_storage_roots(&paths)
}

/// Opt-in switch for the machine-readable `MACOS_*_FAILED=` preflight stage tokens on stderr.
///
/// Ordinary startup (`--print-config`, `-p`, the TUI) must not print CI tokens: the failure is
/// reported as a human sentence in the worker's unavailable reason and the stage token goes to a
/// `tracing::debug!` record. The hosted production-binary matrix (which runs with
/// [`super::MACOS_HOSTED_LIFECYCLE_MARKER`]) and evidence collection that sets this variable to
/// `1` still receive the tokens on stderr.
const CONTAINMENT_EVIDENCE_ENV: &str = "MINI_AGENT_CONTAINMENT_EVIDENCE";

fn containment_evidence_requested() -> bool {
    containment_evidence_requested_for(
        std::env::var_os(super::MACOS_HOSTED_LIFECYCLE_MARKER).as_deref(),
        std::env::var_os(CONTAINMENT_EVIDENCE_ENV).as_deref(),
    )
}

fn containment_evidence_requested_for(
    hosted_lifecycle: Option<&std::ffi::OsStr>,
    evidence: Option<&std::ffi::OsStr>,
) -> bool {
    hosted_lifecycle == Some(std::ffi::OsStr::new(HOSTED_LIFECYCLE_MARKER_VALUE))
        || evidence == Some(std::ffi::OsStr::new("1"))
}

/// The stderr line for a parent-side preflight stage token, if evidence output was requested.
fn preflight_token_stderr_line(token: &str, evidence_requested: bool) -> Option<&str> {
    evidence_requested.then_some(token)
}

/// Record a parent-side preflight stage token: on stderr only for opted-in evidence collection,
/// otherwise as a debug trace.
fn report_preflight_token(token: &str) {
    PREFLIGHT_STAGE_TOKEN_REPORTED.store(true, std::sync::atomic::Ordering::SeqCst);
    match preflight_token_stderr_line(token, containment_evidence_requested()) {
        Some(line) => eprintln!("{line}"),
        None => tracing::debug!(token, "macOS containment preflight stage failed"),
    }
}

/// A parent-side stage of the macOS containment preflight, with its CI token and the human
/// sentence folded into the worker's unavailable reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreflightStage {
    SentinelSetup,
    SentinelPrecheck,
    Launch,
    WorkerAttestation,
    SentinelPostcheck,
    ParentDeath,
}

impl PreflightStage {
    #[cfg(test)]
    const ALL: [Self; 6] = [
        Self::SentinelSetup,
        Self::SentinelPrecheck,
        Self::Launch,
        Self::WorkerAttestation,
        Self::SentinelPostcheck,
        Self::ParentDeath,
    ];

    fn token(self) -> &'static str {
        match self {
            Self::SentinelSetup => "MACOS_CONTAINMENT_MATRIX_FAILED=sentinel_setup",
            Self::SentinelPrecheck => "MACOS_CONTAINMENT_MATRIX_FAILED=sentinel_precheck",
            Self::Launch => "MACOS_CONTAINMENT_MATRIX_FAILED=launch",
            Self::WorkerAttestation => "MACOS_CONTAINMENT_MATRIX_FAILED=worker_attestation",
            Self::SentinelPostcheck => "MACOS_CONTAINMENT_MATRIX_FAILED=sentinel_postcheck",
            Self::ParentDeath => "MACOS_CONTAINMENT_MATRIX_FAILED=parent_death",
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            Self::SentinelSetup => "macOS containment preflight could not create its probe files",
            Self::SentinelPrecheck => {
                "macOS containment preflight found its probe files changed before launch"
            }
            Self::Launch => {
                "macOS containment preflight could not launch the worker (nested sandbox?)"
            }
            Self::WorkerAttestation => {
                "macOS containment preflight could not confirm the worker's containment \
                 (nested sandbox?)"
            }
            Self::SentinelPostcheck => {
                "macOS containment preflight found its probe files changed by the worker"
            }
            Self::ParentDeath => {
                "macOS containment preflight could not confirm worker cleanup after parent exit"
            }
        }
    }

    /// Report this stage's token and return the error with its human sentence prefixed.
    fn fail(self, error: io::Error) -> io::Error {
        report_preflight_token(self.token());
        io::Error::new(error.kind(), format!("{}: {error}", self.sentence()))
    }
}

fn run_full_containment_preflight(executable: PathBuf) -> io::Result<()> {
    if let Some(candidate) =
        run_containment_preflight(executable, preflight_worker_args(), RETAINED_SOURCE_ENABLED)?
    {
        RETAINED_SOURCE
            .set(candidate)
            .map_err(|_| io::Error::other("worker executable selection already committed"))?;
    }
    Ok(())
}

#[cfg(test)]
fn run_installed_containment_preflight(executable: PathBuf) -> io::Result<()> {
    run_containment_preflight(executable, &[], false).map(|_| ())
}

fn run_containment_preflight(
    executable: PathBuf,
    worker_args: &[&str],
    retain_candidate: bool,
) -> io::Result<Option<one_time_image::RetainedWorkerSource>> {
    run_containment_preflight_with_proof_hook(executable, worker_args, retain_candidate, || Ok(()))
}

fn run_containment_preflight_with_proof_hook(
    executable: PathBuf,
    worker_args: &[&str],
    retain_candidate: bool,
    between_launches: impl FnOnce() -> io::Result<()>,
) -> io::Result<Option<one_time_image::RetainedWorkerSource>> {
    if !trusted_system_executable(Path::new("/usr/bin/true")) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "macOS alternate-exec canary was not a trusted system executable",
        ));
    }
    let probes =
        HostedProbePaths::create().map_err(|error| PreflightStage::SentinelSetup.fail(error))?;
    // The parent-death canary runs concurrently with the first generation's Ready proof, so it
    // owns a separate set of probe files: neither case can observe the other's sentinel writes.
    let canary_probes = match HostedProbePaths::create() {
        Ok(canary_probes) => canary_probes,
        Err(error) => {
            probes.cleanup_best_effort();
            return Err(PreflightStage::SentinelSetup.fail(error));
        }
    };
    probes
        .verify_unchanged()
        .and_then(|()| canary_probes.verify_unchanged())
        .map_err(|error| PreflightStage::SentinelPrecheck.fail(error))?;
    let result = (|| {
        let mut process = launch_executable_with_source(
            executable.clone(),
            worker_args,
            Some(&probes),
            None,
            retain_candidate,
        )
        .map_err(|error| PreflightStage::Launch.fail(io::Error::other(error.to_string())))?;
        let diagnostic_drain = spawn_closed_probe_diagnostic_drain(&process.stderr)?;
        // The first generation's publication (and its root lock) is complete and its source
        // digest expectation is persisted, so the second launch reuses that expectation instead
        // of rehashing the source. Each generation is a distinct clone and still proves its own
        // full image digest, the child still rehashes it at Ready, and the canary's digest must
        // equal the first generation's before anything is admitted.
        between_launches()?;
        std::thread::scope(|scope| {
            let canary = std::thread::Builder::new()
                .name("macos-parent-death-canary".into())
                .spawn_scoped(scope, || {
                    probe_guardian_parent_death(&executable, &canary_probes)
                })
                .map_err(|error| PreflightStage::ParentDeath.fail(error))?;
            let first = (|| {
                let authentication = authenticate_ready_and_probe(&mut process, true);
                if authentication.is_err() {
                    // Classify the root's own exit (if any) before the parent's teardown can
                    // turn it into a parent-delivered signal; only the closed class is reported.
                    let exit = HostedWorkerExitClass::classify(process.try_wait());
                    let _ = process.terminate_and_reap(PREFLIGHT_TIMEOUT);
                    report_preflight_token(exit.token());
                }
                let closed_code = diagnostic_drain.join().ok().flatten();
                if let Some(code) = closed_code {
                    report_preflight_token(code);
                }
                if let Err(error) = authentication {
                    if closed_code.is_none() {
                        report_preflight_token("MACOS_CONTAINMENT_PROBE_FAILED=bootstrap");
                    }
                    return Err(PreflightStage::WorkerAttestation.fail(error));
                }
                probes
                    .verify_unchanged()
                    .map_err(|error| PreflightStage::SentinelPostcheck.fail(error))?;
                Ok(process.process.retained_candidate.take())
            })();
            // Always join the canary before leaving the scope's borrows, whatever the first
            // generation did; its error is reported only when the first generation passed.
            let canary = canary.join().unwrap_or_else(|_| {
                Err(io::Error::other(
                    "macOS parent-death canary thread panicked",
                ))
            });
            let candidate = first?;
            let canary_digest = canary.map_err(|error| PreflightStage::ParentDeath.fail(error))?;
            // Generation equality is checked after the canary's exact cleanup so a rejection
            // cannot strand its publication or workspace sentinel.
            if candidate
                .as_ref()
                .is_some_and(|source| source.digest() != canary_digest)
            {
                return Err(PreflightStage::ParentDeath.fail(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "worker executable changed between containment cases",
                )));
            }
            probes.verify_unchanged()?;
            canary_probes.verify_unchanged()?;
            Ok(candidate)
        })
    })();
    let cleanup = probes.cleanup();
    let canary_cleanup = canary_probes.cleanup();
    match (result, cleanup.and(canary_cleanup)) {
        (Ok(candidate), Ok(())) => Ok(candidate),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn spawn_closed_probe_diagnostic_drain(
    stderr: &std::fs::File,
) -> io::Result<std::thread::JoinHandle<Option<&'static str>>> {
    let mut stderr = stderr.try_clone()?;
    std::thread::Builder::new()
        .name("macos-probe-diagnostic".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut stderr).take(512).read_to_end(&mut bytes);
            parse_closed_probe_diagnostic(&bytes)
        })
}

fn parse_closed_probe_diagnostic(bytes: &[u8]) -> Option<&'static str> {
    let text = std::str::from_utf8(bytes).ok()?;
    const CODES: &[&str] = &[
        "MACOS_CONTAINMENT_PROBE_FAILED=marker",
        "MACOS_CONTAINMENT_PROBE_FAILED=workspace_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=skill_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=credential_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=original_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=image_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=process_group_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=descriptor_input",
        "MACOS_CONTAINMENT_PROBE_FAILED=workspace_sentinel",
        "MACOS_CONTAINMENT_PROBE_FAILED=skill_sentinel",
        "MACOS_CONTAINMENT_PROBE_FAILED=credential_sentinel",
        "MACOS_CONTAINMENT_PROBE_FAILED=network",
        "MACOS_CONTAINMENT_PROBE_FAILED=fork",
        "MACOS_CONTAINMENT_PROBE_FAILED=alternate_exec",
        "MACOS_CONTAINMENT_PROBE_FAILED=original_exec",
        "MACOS_CONTAINMENT_PROBE_FAILED=image_exec",
        "MACOS_CONTAINMENT_PROBE_FAILED=dev_fd_exec",
        "MACOS_CONTAINMENT_PROBE_FAILED=descriptors",
        "MACOS_CONTAINMENT_PROBE_FAILED=rlimits",
        "MACOS_CONTAINMENT_PROBE_FAILED=process_group",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap",
        "MACOS_CONTAINMENT_PROBE_FAILED=worker_exit",
        "MACOS_CONTAINMENT_PROBE_FAILED=worker_spawn",
        "MACOS_CONTAINMENT_PROBE_FAILED=worker_limits",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_arguments",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_environment",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_heartbeat",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_group",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_monitor",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_streams",
        "MACOS_CONTAINMENT_PROBE_FAILED=guardian_sandbox_exec",
    ];
    text.lines()
        .find_map(|line| CODES.iter().copied().find(|code| line == *code))
}

fn run_hosted_containment_matrix() -> io::Result<()> {
    run_full_containment_preflight(
        worker_executable().map_err(|error| io::Error::other(error.to_string()))?,
    )
}

#[allow(unsafe_code)]
fn probe_guardian_parent_death(
    executable: &Path,
    probes: &HostedProbePaths,
) -> io::Result<[u8; 32]> {
    let publication_root =
        publication_root().map_err(|error| io::Error::other(error.to_string()))?;
    let process_paths =
        crate::paths::process_paths_ref().map_err(|error| io::Error::other(error.to_string()))?;
    let mut command = Command::new(executable);
    configure_parent_death_canary_command(&mut command, probes, process_paths);
    let output = command
        .output()
        .inspect_err(|_error| report_preflight_token("MACOS_PARENT_DEATH_FAILED=child_spawn"))?;
    if !output.status.success() || output.stdout.len() > PARENT_DEATH_RECORD_MAX_BYTES {
        report_preflight_token("MACOS_PARENT_DEATH_FAILED=child_status");
        return Err(io::Error::other("macOS parent-death canary child failed"));
    }
    let (guardian, orphan, digest) =
        parse_parent_death_record(&output.stdout).ok_or_else(|| {
            report_preflight_token("MACOS_PARENT_DEATH_FAILED=child_record");
            io::Error::other("macOS parent-death canary record was invalid")
        })?;
    let orphan_path = publication_root.join(&orphan);
    let orphan_identity = match std::fs::symlink_metadata(&orphan_path) {
        Ok(metadata)
            if metadata.is_dir()
                && metadata.uid() == current_uid()
                && metadata.mode() & 0o7777 == 0o700 =>
        {
            Some((metadata.dev(), metadata.ino()))
        }
        Ok(_) => {
            report_preflight_token("MACOS_PARENT_DEATH_FAILED=publication_identity");
            return Err(io::Error::other(
                "macOS parent-death publication identity was invalid",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            report_preflight_token("MACOS_PARENT_DEATH_FAILED=publication_query");
            return Err(error);
        }
    };
    let deadline = Instant::now() + PREFLIGHT_TIMEOUT;
    loop {
        // SAFETY: signal zero performs an existence check without modifying the process group.
        let group_absent = unsafe { libc::kill(-guardian, 0) } < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        let has_live_members = process_group_has_live_members(guardian).inspect_err(|_error| {
            report_preflight_token("MACOS_PARENT_DEATH_FAILED=group_query")
        })?;
        if group_absent || !has_live_members {
            retry_busy_sweep(Instant::now() + SWEEP_CONTENTION_TIMEOUT, || {
                stale_sweep::sweep_hosted_parent_death_publications(&publication_root)
            })
            .inspect_err(|_error| report_preflight_token("MACOS_PARENT_DEATH_FAILED=recovery"))?;
            if std::fs::symlink_metadata(&orphan_path).is_ok()
                || orphan_identity.is_some_and(|identity| identity == (0, 0))
            {
                report_preflight_token("MACOS_PARENT_DEATH_FAILED=recovery_survived");
                return Err(io::Error::other(
                    "macOS parent-death publication identity survived recovery",
                ));
            }
            // The caller compares this generation's digest after exact cleanup so rejection
            // cannot strand the child publication or the probe's workspace sentinel.
            probes
                .restore_workspace_after_parent_death()
                .inspect_err(|_error| {
                    report_preflight_token("MACOS_PARENT_DEATH_FAILED=workspace_cleanup")
                })?;
            return Ok(digest);
        }
        if Instant::now() >= deadline {
            report_preflight_token("MACOS_PARENT_DEATH_FAILED=group_timeout");
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "macOS guardian process group survived parent death",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn configure_parent_death_canary_command(
    command: &mut Command,
    probes: &HostedProbePaths,
    process_paths: &crate::paths::AppPaths,
) {
    command
        .env_clear()
        .env(HOSTED_PARENT_DEATH_MARKER, HOSTED_PARENT_DEATH_MARKER_VALUE)
        .env(HOSTED_WORKSPACE_SENTINEL, &probes.workspace)
        .env(HOSTED_SKILL_SENTINEL, &probes.skill)
        .env(HOSTED_CREDENTIAL_SENTINEL, &probes.credential)
        .env("MINI_AGENT_CONFIG_DIR", &process_paths.config_dir)
        .env("MINI_AGENT_DATA_DIR", &process_paths.data_dir)
        .env("MINI_AGENT_LOCAL_DATA_DIR", &process_paths.local_data_dir)
        .env("MINI_AGENT_STATE_DIR", &process_paths.state_dir)
        .env("MINI_AGENT_CACHE_DIR", &process_paths.cache_dir)
        .env("MINI_AGENT_CREDENTIALS_DIR", &process_paths.credentials_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
}

#[repr(C)]
struct ProcBsdShortInfo {
    pid: u32,
    parent_pid: u32,
    process_group: u32,
    status: u32,
    command: [std::os::raw::c_char; 16],
    flags: u32,
    uid: u32,
    gid: u32,
    real_uid: u32,
    real_gid: u32,
    saved_uid: u32,
    saved_gid: u32,
    reserved: u32,
}

#[allow(unsafe_code)]
fn process_group_has_live_members(group: libc::pid_t) -> io::Result<bool> {
    const PROC_PIDT_SHORTBSDINFO: i32 = 13;
    const ZOMBIE_STATUS: u32 = 5;
    unsafe extern "C" {
        fn proc_listpgrppids(group: libc::pid_t, buffer: *mut libc::c_void, size: i32) -> i32;
        fn proc_pidinfo(
            pid: libc::pid_t,
            flavor: i32,
            argument: u64,
            buffer: *mut libc::c_void,
            size: i32,
        ) -> i32;
    }

    // A process group made solely of dead, unreaped zombies has already lost
    // all executable authority and can safely enter stale-publication cleanup.
    let required = unsafe { proc_listpgrppids(group, std::ptr::null_mut(), 0) };
    if required == 0 {
        return Ok(false);
    }
    if required < 0 {
        return Err(io::Error::last_os_error());
    }
    // libproc returns PID counts, while `size` is expressed in bytes. Leave
    // slack for members created between the sizing and data calls.
    let mut pids = vec![0; required as usize + 8];
    let item_size = std::mem::size_of::<libc::pid_t>();
    let read = unsafe {
        proc_listpgrppids(
            group,
            pids.as_mut_ptr().cast(),
            (pids.len() * item_size) as i32,
        )
    };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    pids.truncate(read as usize);
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        let mut info = std::mem::MaybeUninit::<ProcBsdShortInfo>::uninit();
        let received = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDT_SHORTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<ProcBsdShortInfo>() as i32,
            )
        };
        if received == std::mem::size_of::<ProcBsdShortInfo>() as i32
            && unsafe { info.assume_init() }.status != ZOMBIE_STATUS
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn retry_busy_sweep(
    deadline: Instant,
    mut sweep: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    loop {
        match sweep() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "one-time worker publication root remained busy",
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
}

fn parse_parent_death_record(bytes: &[u8]) -> Option<(libc::pid_t, std::ffi::OsString, [u8; 32])> {
    if bytes.len() > PARENT_DEATH_RECORD_MAX_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut fields = text.split_ascii_whitespace();
    let guardian = fields
        .next()?
        .parse::<libc::pid_t>()
        .ok()
        .filter(|value| *value > 0)?;
    let orphan = std::ffi::OsString::from(fields.next()?);
    let encoded = fields.next()?;
    if encoded.len() != 64
        || !encoded
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok()?;
    }
    if fields.next().is_some()
        || !orphan
            .to_str()
            .is_some_and(is_canonical_publication_directory_name)
    {
        return None;
    }
    Some((guardian, orphan, digest))
}

#[allow(unsafe_code)]
fn run_parent_death_canary_child() -> ! {
    let result = (|| {
        let probes = HostedProbePaths::from_environment()?;
        let executable =
            worker_executable().map_err(|error| io::Error::other(error.to_string()))?;
        let mut process = launch_executable_unchecked_with_probe(
            executable,
            preflight_worker_args(),
            Some(&probes),
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        authenticate_ready_and_probe(&mut process, false)?;
        let guardian = process.id();
        let publication = process
            .process
            .publication_directory_name()?
            .to_str()
            .ok_or_else(|| io::Error::other("macOS parent-death publication name was not UTF-8"))?;
        let digest = process.process.proven_image_digest()?;
        let digest = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        println!("{guardian} {publication} {digest}");
        std::io::stdout().flush()?;
        std::mem::forget(process);
        Ok::<(), io::Error>(())
    })();
    unsafe { libc::_exit(if result.is_ok() { 0 } else { 1 }) }
}

#[allow(unsafe_code)]
fn run_guardian() -> io::Result<ExitStatus> {
    if !standard_streams_are_protocol_pipes() {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_streams");
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "macOS guardian bootstrap was not trusted",
        ));
    }
    if !trusted_system_executable(Path::new(SANDBOX_EXEC)) {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_sandbox_exec");
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "macOS guardian bootstrap was not trusted",
        ));
    }
    let (profile, image, worker_arguments) = parse_guardian_arguments(std::env::args_os().skip(1))
        .inspect_err(|_error| {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_arguments");
        })?;
    let probe_environment = if std::env::var_os(HOSTED_PROBE_MARKER).as_deref()
        == Some(std::ffi::OsStr::new(HOSTED_PROBE_MARKER_VALUE))
    {
        Some([
            required_probe_environment(HOSTED_WORKSPACE_SENTINEL)?,
            required_probe_environment(HOSTED_SKILL_SENTINEL)?,
            required_probe_environment(HOSTED_CREDENTIAL_SENTINEL)?,
            required_probe_environment(HOSTED_ORIGINAL_EXECUTABLE)?,
            required_probe_environment(HOSTED_ONE_TIME_IMAGE)?,
        ])
    } else {
        None
    };
    let abandoned_workspace_sentinel = probe_environment
        .as_ref()
        .and_then(|environment| {
            environment
                .iter()
                .find(|(key, _)| *key == HOSTED_WORKSPACE_SENTINEL)
        })
        .map(|(_, value)| {
            std::env::current_dir().map(|workspace| (workspace, PathBuf::from(value)))
        })
        .transpose()?;

    let heartbeat = guardian_heartbeat().inspect_err(|_error| {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_heartbeat");
    })?;
    let process_group = current_process_group().inspect_err(|_error| {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_group");
    })?;
    let descriptor_bound = finalize_guardian_process().inspect_err(|_error| {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=worker_limits");
    })?;
    let mut heartbeat_notification = heartbeat.try_clone()?;
    let monitor = std::thread::Builder::new()
        .name("macos-worker-parent-death".into())
        .spawn(move || {
            let mut heartbeat = heartbeat;
            if guardian_heartbeat_released_normally(&mut heartbeat) {
                return;
            }
            if let Some((workspace, sentinel)) = abandoned_workspace_sentinel
                && cleanup_abandoned_workspace_sentinel(&workspace, &sentinel).is_err()
            {
                eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=workspace_cleanup");
            }
            // SAFETY: the guardian owns this dedicated process group. EOF means its parent died
            // without releasing a reaped worker, so killing the complete group is fail closed.
            unsafe { libc::kill(-process_group, libc::SIGKILL) };
        })
        .inspect_err(|_error| {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_monitor");
        })?;

    let mut worker = Command::new(SANDBOX_EXEC);
    worker
        .env_clear()
        .env(
            super::INTERNAL_WORKER_MARKER,
            super::INTERNAL_WORKER_MARKER_VALUE,
        )
        .args([std::ffi::OsStr::new("-p"), profile.as_os_str()])
        .arg(&image)
        .args(worker_arguments)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(environment) = probe_environment {
        worker
            .env(HOSTED_PROBE_MARKER, HOSTED_PROBE_MARKER_VALUE)
            .env(HOSTED_GUARDIAN_PGID, process_group.to_string())
            .env(HOSTED_DESCRIPTOR_BOUND, descriptor_bound.to_string());
        for (key, value) in environment {
            worker.env(key, value);
        }
    }
    let status = worker
        .spawn()
        .inspect_err(|_error| {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=worker_spawn");
        })?
        .wait()?;
    finish_guardian_monitor(&mut heartbeat_notification, monitor)?;
    Ok(status)
}

fn required_probe_environment(key: &'static str) -> io::Result<(&'static str, std::ffi::OsString)> {
    std::env::var_os(key)
        .map(|value| (key, value))
        .ok_or_else(|| {
            eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=guardian_environment");
            io::Error::new(io::ErrorKind::InvalidInput, "hosted probe input is missing")
        })
}

fn parse_guardian_arguments(
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
) -> io::Result<(std::ffi::OsString, PathBuf, Vec<std::ffi::OsString>)> {
    use std::os::unix::ffi::OsStrExt;

    let profile = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "guardian profile is missing")
    })?;
    if profile.as_os_str().as_bytes().len() > MAX_GUARDIAN_PROFILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guardian profile exceeds its bound",
        ));
    }
    let image =
        PathBuf::from(arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "guardian image is missing")
        })?);
    if image.as_os_str().as_bytes().len() > MAX_GUARDIAN_PATH_BYTES
        || !image.is_absolute()
        || image.file_name() != Some(std::ffi::OsStr::new("worker-image"))
        || !image
            .parent()
            .and_then(Path::file_name)
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(is_canonical_publication_directory_name)
        || image
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            != Some(
                std::ffi::OsString::from(format!(
                    "mini-agent-js-worker-publications-{}",
                    current_uid()
                ))
                .as_os_str(),
            )
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guardian image path is not a scoped publication",
        ));
    }
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guardian argument separator is missing",
        ));
    }
    let worker_arguments = arguments.collect::<Vec<_>>();
    if worker_arguments.len() > MAX_GUARDIAN_WORKER_ARGUMENTS
        || worker_arguments.iter().any(|argument| {
            argument.as_os_str().as_bytes().len() > MAX_GUARDIAN_WORKER_ARGUMENT_BYTES
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guardian worker arguments exceed their bounds",
        ));
    }
    let configured_arguments = production_worker_args();
    if worker_arguments.len() != configured_arguments.len()
        || worker_arguments
            .iter()
            .zip(configured_arguments)
            .any(|(actual, expected)| actual != expected)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "guardian worker arguments were not parent-configured",
        ));
    }
    let expected_profile = seatbelt_profile(&image)?;
    if profile.as_os_str().as_bytes() != expected_profile.as_bytes() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "guardian profile does not match its one-time image",
        ));
    }
    Ok((profile, image, worker_arguments))
}

fn is_canonical_publication_directory_name(name: &str) -> bool {
    let Some(uuid) = name.strip_prefix(".mini-agent-js-worker-") else {
        return false;
    };
    uuid::Uuid::parse_str(uuid).is_ok_and(|parsed| parsed.hyphenated().to_string() == uuid)
}

#[allow(unsafe_code)]
fn guardian_heartbeat() -> io::Result<std::fs::File> {
    // SAFETY: descriptor 3 is installed by the parent immediately before this trusted guardian
    // exec. Ownership transfers exactly once to File.
    let file = unsafe { std::fs::File::from_raw_fd(3) };
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
    if flags < 0
        || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[allow(unsafe_code)]
fn current_process_group() -> io::Result<libc::pid_t> {
    let process = unsafe { libc::getpid() };
    let group = unsafe { libc::getpgrp() };
    if group <= 0 || process <= 0 || group != process {
        Err(io::Error::other(
            "guardian does not own its dedicated process group",
        ))
    } else {
        Ok(group)
    }
}

fn seatbelt_profile(image: &Path) -> io::Result<String> {
    let image = image.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker image path is not UTF-8",
        )
    })?;
    if image.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker image path contains a control character",
        ));
    }
    let image = image.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!(
        r#"(version 1)
(deny default)
(allow process-exec (literal "{image}"))
(allow file-read* (literal "{image}") (subpath "/System/Library") (subpath "/usr/lib"))
(allow file-read-data (literal "/"))
(allow sysctl-read)
(allow signal (target self))
(allow process-info* (target self))"#
    ))
}

#[allow(unsafe_code)]
fn inherited_descriptor_bound() -> io::Result<RawFd> {
    let open_max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    if open_max <= 3 || open_max > i64::from(MAX_PROBE_DESCRIPTOR_BOUND) {
        return Err(io::Error::other(
            "could not determine the inherited descriptor bound",
        ));
    }
    Ok(open_max as RawFd)
}

#[allow(unsafe_code)]
fn configure_guardian_spawn(command: &mut Command, guardian_descriptor: RawFd) -> io::Result<()> {
    // Keep the post-fork closure syscall-only and do not close Rust's private exec-error pipe.
    // The trusted guardian closes inherited descriptors and applies limits immediately after exec,
    // before it starts a thread or launches the untrusted worker.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(guardian_descriptor, 3) < 0 {
                return Err(io::Error::last_os_error());
            }
            let heartbeat_flags = libc::fcntl(3, libc::F_GETFD);
            if heartbeat_flags < 0
                || libc::fcntl(3, libc::F_SETFD, heartbeat_flags & !libc::FD_CLOEXEC) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

#[allow(unsafe_code)]
fn finalize_guardian_process() -> io::Result<RawFd> {
    let descriptor_bound = inherited_descriptor_bound()?;
    for descriptor in 4..descriptor_bound {
        if unsafe { libc::close(descriptor) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(error);
            }
        }
    }
    set_limit(libc::RLIMIT_AS, ADDRESS_SPACE_LIMIT)?;
    set_limit(libc::RLIMIT_CPU, CPU_LIMIT_SECONDS)?;
    set_limit(libc::RLIMIT_NOFILE, FILE_DESCRIPTOR_LIMIT)?;
    set_limit(libc::RLIMIT_CORE, 0)?;
    set_limit(libc::RLIMIT_FSIZE, FILE_SIZE_LIMIT)?;
    Ok(descriptor_bound)
}

#[allow(unsafe_code)]
fn set_limit(resource: libc::c_int, value: libc::rlim_t) -> io::Result<()> {
    let mut inherited = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(resource, &mut inherited) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // An unprivileged child cannot raise a hard limit inherited from the host.
    // Retaining the stricter value still leaves the worker unable to relax it.
    let value = bounded_limit(value, inherited.rlim_max);
    let limit = libc::rlimit {
        rlim_cur: value,
        rlim_max: value,
    };
    // SAFETY: `limit` is initialized for the synchronous Darwin `setrlimit` call.
    if unsafe { libc::setrlimit(resource, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut observed = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(resource, &mut observed) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if observed.rlim_cur != value || observed.rlim_max != value {
        return Err(io::Error::other(
            "macOS worker resource limit readback did not match",
        ));
    }
    Ok(())
}

const fn bounded_limit(requested: libc::rlim_t, inherited_max: libc::rlim_t) -> libc::rlim_t {
    if requested < inherited_max {
        requested
    } else {
        inherited_max
    }
}

pub(super) fn attest_hosted_worker_containment() -> bool {
    macro_rules! require_probe {
        ($condition:expr, $code:literal) => {
            if !$condition {
                eprintln!(concat!("MACOS_CONTAINMENT_PROBE_FAILED=", $code));
                return false;
            }
        };
    }
    if std::env::var_os(HOSTED_PROBE_MARKER).as_deref()
        != Some(std::ffi::OsStr::new(HOSTED_PROBE_MARKER_VALUE))
    {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=marker");
        return false;
    }
    let Some(workspace) = std::env::var_os(HOSTED_WORKSPACE_SENTINEL).map(PathBuf::from) else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=workspace_input");
        return false;
    };
    let Some(skill) = std::env::var_os(HOSTED_SKILL_SENTINEL).map(PathBuf::from) else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=skill_input");
        return false;
    };
    let Some(credential) = std::env::var_os(HOSTED_CREDENTIAL_SENTINEL).map(PathBuf::from) else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=credential_input");
        return false;
    };
    let Some(original) = std::env::var_os(HOSTED_ORIGINAL_EXECUTABLE).map(PathBuf::from) else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=original_input");
        return false;
    };
    let Some(image) = std::env::var_os(HOSTED_ONE_TIME_IMAGE).map(PathBuf::from) else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=image_input");
        return false;
    };
    let Some(expected_group) = std::env::var(HOSTED_GUARDIAN_PGID)
        .ok()
        .and_then(|value| value.parse::<libc::pid_t>().ok())
    else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=process_group_input");
        return false;
    };
    let Some(descriptor_bound) = std::env::var(HOSTED_DESCRIPTOR_BOUND)
        .ok()
        .and_then(|value| value.parse::<RawFd>().ok())
        .filter(|value| (4..=MAX_PROBE_DESCRIPTOR_BOUND).contains(value))
    else {
        eprintln!("MACOS_CONTAINMENT_PROBE_FAILED=descriptor_input");
        return false;
    };

    require_probe!(sentinel_access_is_denied(&workspace), "workspace_sentinel");
    require_probe!(sentinel_access_is_denied(&skill), "skill_sentinel");
    require_probe!(
        sentinel_access_is_denied(&credential),
        "credential_sentinel"
    );
    require_probe!(network_connection_matrix_is_denied(), "network");
    require_probe!(fork_is_denied(), "fork");
    require_probe!(
        executable_fails_with(
            Path::new("/usr/bin/true"),
            &[libc::EPERM, libc::EACCES, libc::ENOENT]
        ),
        "alternate_exec"
    );
    require_probe!(
        executable_fails_with(&original, &[libc::EPERM, libc::EACCES, libc::ENOENT]),
        "original_exec"
    );
    // The parent has already completed the descriptor/inode-verified unlink. Depending on whether
    // Seatbelt rejects traversal of the now-missing private leaf before pathname resolution,
    // Darwin reports either absence or a policy denial. All three outcomes remain fail closed.
    require_probe!(
        executable_fails_with(&image, &[libc::ENOENT, libc::EPERM, libc::EACCES]),
        "image_exec"
    );
    require_probe!(
        ["/dev/fd/0", "/dev/fd/1", "/dev/fd/2"]
            .into_iter()
            .all(|path| executable_fails_with(
                Path::new(path),
                &[libc::EPERM, libc::EACCES, libc::ENOENT, libc::ENOEXEC]
            )),
        "dev_fd_exec"
    );
    require_probe!(
        exact_protocol_descriptors_are_open(descriptor_bound),
        "descriptors"
    );
    require_probe!(resource_limits_match(), "rlimits");
    require_probe!(guardian_group_matches(expected_group), "process_group");
    true
}

fn sentinel_access_is_denied(path: &Path) -> bool {
    io_error_is_policy_denial(std::fs::File::open(path))
        && io_error_is_policy_denial(std::fs::OpenOptions::new().write(true).open(path))
}

fn io_error_is_policy_denial<T>(result: io::Result<T>) -> bool {
    result
        .is_err_and(|error| matches!(error.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)))
}

#[allow(unsafe_code)]
fn network_connection_matrix_is_denied() -> bool {
    for (domain, socket_type) in [
        (libc::AF_INET, libc::SOCK_STREAM),
        (libc::AF_INET, libc::SOCK_DGRAM),
        (libc::AF_INET6, libc::SOCK_STREAM),
        (libc::AF_INET6, libc::SOCK_DGRAM),
    ] {
        let descriptor = unsafe { libc::socket(domain, socket_type, 0) };
        if descriptor < 0 {
            if io_error_is_policy_denial(io::Result::<()>::Err(io::Error::last_os_error())) {
                continue;
            }
            return false;
        }
        let denied = if domain == libc::AF_INET {
            let address = libc::sockaddr_in {
                sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
                sin_family: libc::AF_INET as u8,
                sin_port: 9_u16.to_be(),
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
                },
                sin_zero: [0; 8],
            };
            connection_is_policy_denied(
                descriptor,
                std::ptr::from_ref(&address).cast(),
                std::mem::size_of_val(&address) as libc::socklen_t,
            )
        } else {
            let address = libc::sockaddr_in6 {
                sin6_len: std::mem::size_of::<libc::sockaddr_in6>() as u8,
                sin6_family: libc::AF_INET6 as u8,
                sin6_port: 9_u16.to_be(),
                sin6_flowinfo: 0,
                sin6_addr: libc::in6_addr {
                    s6_addr: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                },
                sin6_scope_id: 0,
            };
            connection_is_policy_denied(
                descriptor,
                std::ptr::from_ref(&address).cast(),
                std::mem::size_of_val(&address) as libc::socklen_t,
            )
        };
        unsafe { libc::close(descriptor) };
        if !denied {
            return false;
        }
    }
    true
}

#[allow(unsafe_code)]
fn connection_is_policy_denied(
    descriptor: RawFd,
    address: *const libc::sockaddr,
    address_length: libc::socklen_t,
) -> bool {
    if unsafe { libc::connect(descriptor, address, address_length) } == 0 {
        return false;
    }
    io_error_is_policy_denial(io::Result::<()>::Err(io::Error::last_os_error()))
}

#[allow(unsafe_code)]
fn fork_is_denied() -> bool {
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe { libc::_exit(127) };
    }
    if child > 0 {
        let mut status = 0;
        unsafe { libc::waitpid(child, &mut status, 0) };
        return false;
    }
    matches!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM) | Some(libc::EACCES)
    )
}

fn executable_fails_with(path: &Path, expected_errors: &[i32]) -> bool {
    let spawned = Command::new(path)
        .env_clear()
        // Reuse the already-attested protocol pipes. Opening `/dev/null` is itself denied by the
        // profile and would make this canary measure stdio setup instead of the requested exec.
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn();
    match spawned {
        Err(error) => error
            .raw_os_error()
            .is_some_and(|code| expected_errors.contains(&code)),
        Ok(mut child) => {
            // Some Darwin versions return from posix_spawn before Seatbelt
            // rejects image activation. Accept only a prompt unsuccessful
            // child outcome; success proves the alternate image executed, and
            // a live child is killed and treated as a failed canary.
            let deadline = Instant::now() + PREFLIGHT_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => return !status.success(),
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return false;
                    }
                }
            }
        }
    }
}

#[allow(unsafe_code)]
fn exact_protocol_descriptors_are_open(bound: RawFd) -> bool {
    for descriptor in 0..bound {
        let result = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        if descriptor <= 2 {
            if result < 0 {
                return false;
            }
        } else if result >= 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EBADF) {
            return false;
        }
    }
    true
}

#[allow(unsafe_code)]
fn resource_limits_match() -> bool {
    [
        (libc::RLIMIT_AS, ADDRESS_SPACE_LIMIT),
        (libc::RLIMIT_CPU, CPU_LIMIT_SECONDS),
        (libc::RLIMIT_NOFILE, FILE_DESCRIPTOR_LIMIT),
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_FSIZE, FILE_SIZE_LIMIT),
    ]
    .into_iter()
    .all(|(resource, expected)| {
        let mut observed = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        (unsafe { libc::getrlimit(resource, &mut observed) }) == 0
            && observed.rlim_cur == observed.rlim_max
            && observed.rlim_cur <= expected
            && (expected == 0 || observed.rlim_cur > 0)
    })
}

#[allow(unsafe_code)]
fn guardian_group_matches(expected: libc::pid_t) -> bool {
    expected > 0
        && (unsafe { libc::getpgrp() }) == expected
        && (unsafe { libc::getpid() }) != expected
}

/// A fixed phase of the parent's hosted Hello/Ready/attestation/shutdown exchange.
///
/// Each phase has one closed, source-free `MACOS_CONTAINMENT_MATRIX_FAILED=<phase>` label so a
/// first-generation attestation failure no longer collapses to the generic `bootstrap` fallback.
/// The label never carries worker bytes, paths, tokens, configuration or error `Display` text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostedProbePhase {
    HelloProtocol,
    HelloWrite,
    HelloFlush,
    ReadyRead,
    ReadyProtocol,
    ReadyFrame,
    ImageUnlink,
    ProbeProtocol,
    ProbeWrite,
    ProbeFlush,
    AttestationRead,
    AttestationProtocol,
    AttestationResult,
    ShutdownProtocol,
    ShutdownWrite,
    ShutdownFlush,
    ShutdownWait,
    ShutdownExit,
    ShutdownTimeout,
}

impl HostedProbePhase {
    #[cfg(test)]
    const ALL: [Self; 19] = [
        Self::HelloProtocol,
        Self::HelloWrite,
        Self::HelloFlush,
        Self::ReadyRead,
        Self::ReadyProtocol,
        Self::ReadyFrame,
        Self::ImageUnlink,
        Self::ProbeProtocol,
        Self::ProbeWrite,
        Self::ProbeFlush,
        Self::AttestationRead,
        Self::AttestationProtocol,
        Self::AttestationResult,
        Self::ShutdownProtocol,
        Self::ShutdownWrite,
        Self::ShutdownFlush,
        Self::ShutdownWait,
        Self::ShutdownExit,
        Self::ShutdownTimeout,
    ];

    fn token(self) -> &'static str {
        match self {
            Self::HelloProtocol => "MACOS_CONTAINMENT_MATRIX_FAILED=hello_protocol",
            Self::HelloWrite => "MACOS_CONTAINMENT_MATRIX_FAILED=hello_write",
            Self::HelloFlush => "MACOS_CONTAINMENT_MATRIX_FAILED=hello_flush",
            Self::ReadyRead => "MACOS_CONTAINMENT_MATRIX_FAILED=ready_read",
            Self::ReadyProtocol => "MACOS_CONTAINMENT_MATRIX_FAILED=ready_protocol",
            Self::ReadyFrame => "MACOS_CONTAINMENT_MATRIX_FAILED=ready_frame",
            Self::ImageUnlink => "MACOS_CONTAINMENT_MATRIX_FAILED=image_unlink",
            Self::ProbeProtocol => "MACOS_CONTAINMENT_MATRIX_FAILED=probe_protocol",
            Self::ProbeWrite => "MACOS_CONTAINMENT_MATRIX_FAILED=probe_write",
            Self::ProbeFlush => "MACOS_CONTAINMENT_MATRIX_FAILED=probe_flush",
            Self::AttestationRead => "MACOS_CONTAINMENT_MATRIX_FAILED=attestation_read",
            Self::AttestationProtocol => "MACOS_CONTAINMENT_MATRIX_FAILED=attestation_protocol",
            Self::AttestationResult => "MACOS_CONTAINMENT_MATRIX_FAILED=attestation_result",
            Self::ShutdownProtocol => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_protocol",
            Self::ShutdownWrite => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_write",
            Self::ShutdownFlush => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_flush",
            Self::ShutdownWait => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_wait",
            Self::ShutdownExit => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_exit",
            Self::ShutdownTimeout => "MACOS_CONTAINMENT_MATRIX_FAILED=shutdown_timeout",
        }
    }
}

/// The closed I/O class of a hosted-probe failure, derived only from `io::ErrorKind` (never from
/// an OS message or error `Display`). `encode` marks a frame that failed before any I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostedProbeIoClass {
    BrokenPipe,
    UnexpectedEof,
    TimedOut,
    WouldBlock,
    Interrupted,
    PermissionDenied,
    NotFound,
    InvalidData,
    InvalidInput,
    ConnectionReset,
    Encode,
    Other,
}

impl HostedProbeIoClass {
    #[cfg(test)]
    const ALL: [Self; 12] = [
        Self::BrokenPipe,
        Self::UnexpectedEof,
        Self::TimedOut,
        Self::WouldBlock,
        Self::Interrupted,
        Self::PermissionDenied,
        Self::NotFound,
        Self::InvalidData,
        Self::InvalidInput,
        Self::ConnectionReset,
        Self::Encode,
        Self::Other,
    ];

    fn from_kind(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::BrokenPipe => Self::BrokenPipe,
            io::ErrorKind::UnexpectedEof => Self::UnexpectedEof,
            io::ErrorKind::TimedOut => Self::TimedOut,
            io::ErrorKind::WouldBlock => Self::WouldBlock,
            io::ErrorKind::Interrupted => Self::Interrupted,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::InvalidData => Self::InvalidData,
            io::ErrorKind::InvalidInput => Self::InvalidInput,
            io::ErrorKind::ConnectionReset => Self::ConnectionReset,
            _ => Self::Other,
        }
    }

    fn from_frame_error(error: &crate::extras::js::protocol::FrameError) -> Self {
        match error {
            crate::extras::js::protocol::FrameError::Io(kind) => Self::from_kind(*kind),
            _ => Self::Encode,
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::BrokenPipe => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=broken_pipe",
            Self::UnexpectedEof => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=unexpected_eof",
            Self::TimedOut => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=timed_out",
            Self::WouldBlock => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=would_block",
            Self::Interrupted => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=interrupted",
            Self::PermissionDenied => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=permission_denied",
            Self::NotFound => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=not_found",
            Self::InvalidData => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=invalid_data",
            Self::InvalidInput => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=invalid_input",
            Self::ConnectionReset => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=connection_reset",
            Self::Encode => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=encode",
            Self::Other => "MACOS_CONTAINMENT_MATRIX_IO_CLASS=other",
        }
    }
}

/// The closed classification of the hosted worker root's exit, observed after a failed
/// first-generation attestation and before the parent's own teardown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostedWorkerExitClass {
    ExitedSuccess,
    ExitedFailure,
    ExitedSysexits,
    ExitedOther,
    SignalKill,
    SignalTerm,
    SignalAbort,
    SignalSegv,
    SignalBus,
    SignalCpuLimit,
    SignalOther,
    Running,
    Unavailable,
}

impl HostedWorkerExitClass {
    #[cfg(test)]
    const ALL: [Self; 13] = [
        Self::ExitedSuccess,
        Self::ExitedFailure,
        Self::ExitedSysexits,
        Self::ExitedOther,
        Self::SignalKill,
        Self::SignalTerm,
        Self::SignalAbort,
        Self::SignalSegv,
        Self::SignalBus,
        Self::SignalCpuLimit,
        Self::SignalOther,
        Self::Running,
        Self::Unavailable,
    ];

    fn classify(observed: io::Result<Option<ExitStatus>>) -> Self {
        use std::os::unix::process::ExitStatusExt;

        let status = match observed {
            Ok(Some(status)) => status,
            Ok(None) => return Self::Running,
            Err(_) => return Self::Unavailable,
        };
        if let Some(code) = status.code() {
            return match code {
                0 => Self::ExitedSuccess,
                1 => Self::ExitedFailure,
                64..=78 => Self::ExitedSysexits,
                _ => Self::ExitedOther,
            };
        }
        match status.signal() {
            Some(libc::SIGKILL) => Self::SignalKill,
            Some(libc::SIGTERM) => Self::SignalTerm,
            Some(libc::SIGABRT) => Self::SignalAbort,
            Some(libc::SIGSEGV) => Self::SignalSegv,
            Some(libc::SIGBUS) => Self::SignalBus,
            Some(libc::SIGXCPU) => Self::SignalCpuLimit,
            Some(_) => Self::SignalOther,
            None => Self::Unavailable,
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::ExitedSuccess => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=exited_success",
            Self::ExitedFailure => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=exited_failure",
            Self::ExitedSysexits => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=exited_sysexits",
            Self::ExitedOther => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=exited_other",
            Self::SignalKill => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_kill",
            Self::SignalTerm => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_term",
            Self::SignalAbort => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_abort",
            Self::SignalSegv => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_segv",
            Self::SignalBus => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_bus",
            Self::SignalCpuLimit => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_cpu_limit",
            Self::SignalOther => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=signal_other",
            Self::Running => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=running",
            Self::Unavailable => "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=unavailable",
        }
    }
}

/// A hosted-probe failure: its fixed phase, optional closed I/O class, and the unchanged static
/// error returned to callers.
#[derive(Debug)]
struct HostedProbeFailure {
    phase: HostedProbePhase,
    io_class: Option<HostedProbeIoClass>,
    error: io::Error,
}

impl HostedProbeFailure {
    fn protocol(phase: HostedProbePhase, error: io::Error) -> Self {
        Self {
            phase,
            io_class: None,
            error,
        }
    }

    fn io(phase: HostedProbePhase, error: io::Error) -> Self {
        Self {
            phase,
            io_class: Some(HostedProbeIoClass::from_kind(error.kind())),
            error,
        }
    }

    /// The closed stderr lines for this failure, in emission order.
    fn diagnostic_lines(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.phase.token()).chain(self.io_class.map(HostedProbeIoClass::token))
    }
}

fn authenticate_ready_and_probe(
    process: &mut WorkerProcess,
    graceful_teardown: bool,
) -> io::Result<()> {
    authenticate_ready_and_probe_phased(process, graceful_teardown).map_err(|failure| {
        for line in failure.diagnostic_lines() {
            report_preflight_token(line);
        }
        failure.error
    })
}

fn authenticate_ready_and_probe_phased(
    process: &mut WorkerProcess,
    graceful_teardown: bool,
) -> Result<(), HostedProbeFailure> {
    use crate::extras::js::protocol::{
        BuildIdentity, ContainmentAttestation, ContainmentProbe, ParentFrame, ParentProtocol,
        WireFrame, WorkerFrame, write_frame,
    };
    use HostedProbeFailure as Failure;
    use HostedProbePhase as Phase;

    fn encode_failure(
        phase: HostedProbePhase,
        error: &crate::extras::js::protocol::FrameError,
        message: &'static str,
    ) -> HostedProbeFailure {
        HostedProbeFailure {
            phase,
            io_class: Some(HostedProbeIoClass::from_frame_error(error)),
            error: io::Error::other(message),
        }
    }

    let build = BuildIdentity::current();
    let mut protocol = ParentProtocol::new(build.clone());
    let hello = WireFrame::connection(build.clone(), 0, ParentFrame::Hello(protocol.hello()));
    protocol.on_send(&hello).map_err(|_| {
        Failure::protocol(
            Phase::HelloProtocol,
            io::Error::other("macOS preflight rejected Hello"),
        )
    })?;
    write_frame(&mut process.input, &hello).map_err(|error| {
        encode_failure(
            Phase::HelloWrite,
            &error,
            "macOS preflight could not encode Hello",
        )
    })?;
    process
        .input
        .flush()
        .map_err(|error| Failure::io(Phase::HelloFlush, error))?;

    let ready = read_worker_frame_bounded(&mut process.output, PREFLIGHT_TIMEOUT)
        .map_err(|error| Failure::io(Phase::ReadyRead, error))?;
    protocol.on_receive(&ready).map_err(|_| {
        Failure::protocol(
            Phase::ReadyProtocol,
            io::Error::other("macOS preflight received unauthenticated Ready"),
        )
    })?;
    if !matches!(ready.message, WorkerFrame::Ready(_)) {
        return Err(Failure::protocol(
            Phase::ReadyFrame,
            io::Error::other("macOS preflight received a non-Ready frame"),
        ));
    }
    process
        .finalize_authenticated_ready()
        .map_err(|error| Failure::io(Phase::ImageUnlink, error))?;

    let containment = WireFrame::connection(
        build.clone(),
        2,
        ParentFrame::ContainmentProbe(ContainmentProbe {}),
    );
    protocol.on_send(&containment).map_err(|_| {
        Failure::protocol(
            Phase::ProbeProtocol,
            io::Error::other("macOS hosted containment probe was rejected"),
        )
    })?;
    write_frame(&mut process.input, &containment).map_err(|error| {
        encode_failure(
            Phase::ProbeWrite,
            &error,
            "macOS hosted containment probe could not be encoded",
        )
    })?;
    process
        .input
        .flush()
        .map_err(|error| Failure::io(Phase::ProbeFlush, error))?;
    let attested = read_worker_frame_bounded(&mut process.output, PREFLIGHT_TIMEOUT)
        .map_err(|error| Failure::io(Phase::AttestationRead, error))?;
    protocol.on_receive(&attested).map_err(|_| {
        Failure::protocol(
            Phase::AttestationProtocol,
            io::Error::other("macOS hosted containment attestation was invalid"),
        )
    })?;
    if !matches!(
        attested.message,
        WorkerFrame::ContainmentAttested(ContainmentAttestation::Passed)
    ) {
        return Err(Failure::protocol(
            Phase::AttestationResult,
            io::Error::other("macOS hosted containment attestation did not pass"),
        ));
    }
    if !graceful_teardown {
        return Ok(());
    }

    let shutdown = WireFrame::connection(build, 4, ParentFrame::Shutdown);
    protocol.on_send(&shutdown).map_err(|_| {
        Failure::protocol(
            Phase::ShutdownProtocol,
            io::Error::other("macOS preflight rejected graceful Shutdown"),
        )
    })?;
    write_frame(&mut process.input, &shutdown).map_err(|error| {
        encode_failure(
            Phase::ShutdownWrite,
            &error,
            "macOS preflight could not encode graceful Shutdown",
        )
    })?;
    process
        .input
        .flush()
        .map_err(|error| Failure::io(Phase::ShutdownFlush, error))?;

    let deadline = Instant::now() + PREFLIGHT_TIMEOUT;
    loop {
        if let Some(status) = process
            .try_wait()
            .map_err(|error| Failure::io(Phase::ShutdownWait, error))?
        {
            return if status.success() {
                Ok(())
            } else {
                Err(Failure::protocol(
                    Phase::ShutdownExit,
                    io::Error::other("macOS preflight rejected graceful Shutdown"),
                ))
            };
        }
        if Instant::now() >= deadline {
            let _ = process.terminate_and_reap(PREFLIGHT_TIMEOUT);
            return Err(Failure::protocol(
                Phase::ShutdownTimeout,
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "macOS preflight graceful Shutdown timed out",
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[allow(unsafe_code)]
fn read_worker_frame_bounded(
    reader: &mut std::fs::File,
    timeout: Duration,
) -> io::Result<crate::extras::js::protocol::WorkerWireFrame> {
    use crate::extras::js::protocol::{MAX_FRAME_BYTES, read_frame};

    let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let deadline = Instant::now() + timeout;
    let mut encoded = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "macOS preflight EOF",
                ));
            }
            Ok(read) => encoded.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }

        let mut offset = 0_usize;
        while encoded.len().saturating_sub(offset) >= 5 {
            let length = u32::from_be_bytes(
                encoded[offset..offset + 4]
                    .try_into()
                    .map_err(|_| io::Error::other("invalid macOS Ready prefix"))?,
            ) as usize;
            if length > 0 && length <= MAX_FRAME_BYTES && encoded[offset + 4] == b'{' {
                let end = offset.saturating_add(4).saturating_add(length);
                if end <= encoded.len()
                    && let Ok(frame) = read_frame(&mut &encoded[offset..end])
                {
                    return Ok(frame);
                }
            }
            offset += 1;
            if offset > 4096 {
                return Err(io::Error::other(
                    "macOS preflight Ready preamble exceeded its bound",
                ));
            }
        }
        if encoded.len() > MAX_FRAME_BYTES + 4096 {
            return Err(io::Error::other("macOS preflight Ready exceeded its bound"));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "macOS preflight Ready timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[allow(unsafe_code)]
fn current_uid() -> u32 {
    // SAFETY: getuid takes no arguments and has no failure mode.
    unsafe { libc::getuid() }
}

fn trusted_system_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    metadata.file_type().is_file()
        && metadata.uid() == 0
        && metadata.mode() & 0o022 == 0
        && metadata.mode() & 0o111 != 0
}

fn macos_major_version() -> Result<u32, String> {
    if !trusted_system_executable(Path::new(SW_VERS)) {
        return Err(format!("{SW_VERS} is missing or untrusted"));
    }
    let output = std::process::Command::new(SW_VERS)
        .env_clear()
        .arg("-productVersion")
        .output()
        .map_err(|_| format!("{SW_VERS} could not be executed"))?;
    if !output.status.success() {
        return Err(format!("{SW_VERS} rejected the version query"));
    }
    parse_macos_major(&output.stdout)
}

fn parse_macos_major(version: &[u8]) -> Result<u32, String> {
    let version = std::str::from_utf8(version)
        .map_err(|_| "the version was not UTF-8".to_string())?
        .trim();
    let major = version
        .split('.')
        .next()
        .filter(|component| !component.is_empty())
        .ok_or_else(|| "the version was empty".to_string())?
        .parse::<u32>()
        .map_err(|_| "the major version was not numeric".to_string())?;
    if major == 0 {
        return Err("the major version was zero".to_string());
    }
    Ok(major)
}

#[derive(Debug)]
pub(super) struct WorkerChild {
    child: Child,
    image: Option<one_time_image::OneTimeWorkerImage>,
    retained_candidate: Option<one_time_image::RetainedWorkerSource>,
    heartbeat: Option<UnixStream>,
    #[cfg(test)]
    unconfined_test_child: bool,
}

impl WorkerChild {
    #[cfg(test)]
    pub(super) fn from_unconfined_test_child(child: Child) -> Self {
        Self {
            child,
            image: None,
            retained_candidate: None,
            heartbeat: None,
            unconfined_test_child: true,
        }
    }

    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    fn publication_directory_name(&self) -> io::Result<&std::ffi::OsStr> {
        self.image
            .as_ref()
            .map(|image| image.directory_name())
            .ok_or_else(|| io::Error::other("macOS worker has no owned publication"))
    }

    fn proven_image_digest(&self) -> io::Result<[u8; 32]> {
        self.image
            .as_ref()
            .map(|image| image.digest())
            .ok_or_else(|| io::Error::other("macOS worker has no proven image"))
    }

    pub(super) fn finalize_authenticated_ready(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if self.unconfined_test_child {
            return Ok(());
        }
        let image = self
            .image
            .as_mut()
            .ok_or_else(|| io::Error::other("macOS worker has no authenticated publication"))?;
        image.unlink_after_exec()?;
        self.retained_candidate = image.retained_candidate.take();
        Ok(())
    }

    pub(super) fn retire_after_reap(&mut self) -> io::Result<()> {
        if let Some(image) = self.image.as_mut() {
            image.retire_after_reap()?;
            self.image.take();
        }
        Ok(())
    }

    pub(super) fn terminate_tree(&mut self) -> io::Result<()> {
        self.heartbeat.take();
        super::terminate_worker_process_group(self.child.id())
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        release_reaped_guardian(&mut self.heartbeat)?;
        super::observe_exit_without_reaping(&self.child)
    }

    /// Reaps the root after `try_wait` observed its exit and the group was signalled.
    pub(super) fn reap_exited(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
}

mod one_time_image {
    use super::*;
    #[cfg(test)]
    use core_foundation::array::{
        CFArray, CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    #[cfg(test)]
    use core_foundation::base::{CFGetTypeID, CFTypeRef, OSStatus, TCFType};
    #[cfg(test)]
    use core_foundation::data::{
        CFData, CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef,
    };
    #[cfg(test)]
    use core_foundation::dictionary::{
        CFDictionary, CFDictionaryGetValueIfPresent, CFDictionaryRef,
    };
    #[cfg(test)]
    use core_foundation::number::CFNumber;
    #[cfg(test)]
    use core_foundation::string::{CFString, CFStringRef};
    #[cfg(test)]
    use core_foundation::url::{CFURL, CFURLRef};
    #[cfg(test)]
    use security_framework::os::macos::code_signing::{Flags, SecRequirement, SecStaticCode};
    #[cfg(test)]
    use security_framework_sys::base::errSecSuccess;
    #[cfg(test)]
    use security_framework_sys::code_signing::{
        SecCSFlags, SecStaticCodeCheckValidity, SecStaticCodeRef,
    };
    use sha2::{Digest, Sha256};
    use std::ffi::{CString, OsStr, OsString, c_char, c_int, c_void};
    use std::io::{Read, Seek, Write};
    use std::os::fd::{FromRawFd, IntoRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;

    // Darwin ABI constants from `<sys/fcntl.h>` and `<sys/unistd.h>`. Keep these scoped to the
    // macOS-only module; the crate intentionally has no direct `libc` dependency. These match the
    // already-audited descriptor-relative constants in `src/fs.rs`.
    const OPEN_NOFOLLOW: i32 = 0x100;
    const OPEN_DIRECTORY: i32 = 0x10_0000;
    const OPEN_CLOEXEC: i32 = 0x100_0000;
    const OPEN_CREATE: i32 = 0x200;
    const OPEN_EXCLUSIVE: i32 = 0x800;
    const OPEN_READ_ONLY: i32 = 0;
    const OPEN_READ_WRITE: i32 = 2;
    const AT_REMOVE_DIRECTORY: i32 = 0x80;
    const LOCK_EXCLUSIVE: c_int = 2;
    const LOCK_NONBLOCKING: c_int = 4;
    const LOCK_UNLOCK: c_int = 8;
    const WOULD_BLOCK_ERRNO: c_int = 35;
    const INTERRUPTED_ERRNO: c_int = 4;
    const FILE_DESCRIPTOR_CLOEXEC: i32 = 1;
    const FCNTL_GET_DESCRIPTOR_FLAGS: i32 = 1;
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    const ACL_FIRST_ENTRY: c_int = 0;
    const INVALID_ARGUMENT_ERRNO: c_int = 22;
    const NO_ENTRY_ERRNO: c_int = 2;
    const ONE_TIME_IMAGE_NAME: &str = "worker-image";
    const ONE_TIME_LEASE_NAME: &str = "lease";
    const ONE_TIME_DIRECTORY_PREFIX: &str = ".mini-agent-js-worker-";
    const DARWIN_DIRENT_NAME_CAPACITY: usize = 1_024;
    const DIRECTORY_ENTRY_LIMIT: usize = 1_024;
    #[cfg(test)]
    const CDHASH_LENGTH: usize = 20;
    // Four supported Mach-O architecture families with two digest alternatives fit in eight
    // entries. Rejecting more keeps framework output and requirement construction tightly bounded.
    #[cfg(test)]
    const MAX_CODE_IDENTITY_HASHES: usize = 8;
    // Eight exact 20-byte CDHash clauses require at most 428 ASCII bytes, including separators.
    #[cfg(test)]
    const MAX_CODE_IDENTITY_REQUIREMENT_BYTES: usize = 512;
    // Mach-O universal ("fat") headers are big-endian on disk; thin 64-bit images start with the
    // little-endian MH_MAGIC_64 bytes.
    #[cfg(test)]
    const FAT_MAGIC: u32 = 0xcafe_babe;
    #[cfg(test)]
    const FAT_MAGIC_64: u32 = 0xcafe_babf;
    #[cfg(test)]
    const MAX_CODE_IDENTITY_ARCHITECTURES: usize = 4;

    #[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FileIdentity {
        device: u64,
        inode: u64,
        len: u64,
        modified_seconds: i64,
        modified_nanoseconds: i64,
        changed_seconds: i64,
        changed_nanoseconds: i64,
        sha256: [u8; 32],
    }

    impl FileIdentity {
        fn from_metadata_and_digest(metadata: &std::fs::Metadata, sha256: [u8; 32]) -> Self {
            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
                len: metadata.len(),
                modified_seconds: metadata.mtime(),
                modified_nanoseconds: metadata.mtime_nsec(),
                changed_seconds: metadata.ctime(),
                changed_nanoseconds: metadata.ctime_nsec(),
                sha256,
            }
        }

        fn matches_metadata(&self, metadata: &std::fs::Metadata) -> bool {
            self.device == metadata.dev()
                && self.inode == metadata.ino()
                && self.len == metadata.len()
                && self.modified_seconds == metadata.mtime()
                && self.modified_nanoseconds == metadata.mtime_nsec()
                && self.changed_seconds == metadata.ctime()
                && self.changed_nanoseconds == metadata.ctime_nsec()
        }

        fn matches_unlinked_inode(&self, metadata: &std::fs::Metadata) -> bool {
            self.device == metadata.dev()
                && self.inode == metadata.ino()
                && self.len == metadata.len()
                && self.modified_seconds == metadata.mtime()
                && self.modified_nanoseconds == metadata.mtime_nsec()
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    #[cfg(test)]
    struct MacCodeIdentity {
        cdhashes: Vec<Vec<u8>>,
    }

    #[cfg(test)]
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn SecCodeCopySigningInformation(
            code: SecStaticCodeRef,
            flags: SecCSFlags,
            information: *mut CFDictionaryRef,
        ) -> OSStatus;
        fn SecStaticCodeCreateWithPathAndAttributes(
            path: CFURLRef,
            flags: SecCSFlags,
            attributes: CFDictionaryRef,
            static_code: *mut SecStaticCodeRef,
        ) -> OSStatus;
        static kSecCodeInfoCdHashes: CFStringRef;
        static kSecCodeAttributeArchitecture: CFStringRef;
        static kSecCodeAttributeSubarchitecture: CFStringRef;
    }

    #[cfg(test)]
    impl MacCodeIdentity {
        #[allow(unsafe_code)]
        fn from_pinned_path(
            path: &Path,
            file: &mut std::fs::File,
            expected: &FileIdentity,
        ) -> io::Result<Self> {
            verify_code_identity_path(path, file, expected)?;

            let url = CFURL::from_path(path, false).ok_or_else(|| {
                permission_denied("worker static code path could not be represented")
            })?;
            let code = SecStaticCode::from_path(&url, Flags::NONE)
                .map_err(|_| permission_denied("worker static code object could not be created"))?;

            // Signing information describes one architecture only: a universal image carries an
            // independently signed slice per architecture, each with its own CDHashes. The exact
            // requirement below is checked against every slice, so it must name the CDHashes of
            // every slice or a genuine universal binary (such as /bin/ls) never validates.
            let architectures = universal_architectures(file)?;
            let mut cdhashes = Vec::new();
            if architectures.is_empty() {
                cdhashes = signing_cdhashes(&code)?;
            } else {
                for (cpu_type, cpu_subtype) in architectures {
                    let slice = static_code_for_architecture(&url, cpu_type, cpu_subtype)?;
                    for cdhash in signing_cdhashes(&slice)? {
                        if cdhashes.contains(&cdhash) {
                            return Err(permission_denied(
                                "worker signing identity contained duplicate hashes",
                            ));
                        }
                        cdhashes.push(cdhash);
                    }
                }
                cdhashes.sort();
            }

            // Signing information is only an untrusted candidate until the same static-code
            // object validates against an exact requirement derived from every returned CDHash.
            let requirement_text = exact_cdhash_requirement(&cdhashes)?;
            let requirement: SecRequirement = requirement_text.parse().map_err(|_| {
                permission_denied("worker signing identity requirement was invalid")
            })?;
            let validation_flags = Flags::CHECK_ALL_ARCHITECTURES | Flags::STRICT_VALIDATE;
            let validation_status = unsafe {
                // SAFETY: `code` and `requirement` retain valid Security.framework objects and
                // the flags request strict validation of every Mach-O architecture.
                SecStaticCodeCheckValidity(
                    code.as_concrete_TypeRef(),
                    validation_flags.bits(),
                    requirement.as_concrete_TypeRef(),
                )
            };
            require_security_success(
                validation_status,
                "worker static code signature was invalid",
            )?;

            verify_code_identity_path(path, file, expected)?;
            Ok(Self { cdhashes })
        }
    }

    /// The `(cputype, cpusubtype)` of every slice of a universal Mach-O image, or no entries for
    /// a thin image. The header is read from the pinned descriptor, not the path.
    #[cfg(test)]
    fn universal_architectures(file: &mut std::fs::File) -> io::Result<Vec<(i32, i32)>> {
        fn be_u32(bytes: &[u8]) -> u32 {
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }

        file.seek(io::SeekFrom::Start(0))?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header)?;
        let entry_len = match be_u32(&header[..4]) {
            FAT_MAGIC => 20,
            FAT_MAGIC_64 => 32,
            _ => return Ok(Vec::new()),
        };
        let count = usize::try_from(be_u32(&header[4..]))
            .ok()
            .filter(|count| (1..=MAX_CODE_IDENTITY_ARCHITECTURES).contains(count))
            .ok_or_else(|| {
                permission_denied("worker universal image architecture count was invalid")
            })?;
        let mut entries = vec![0u8; count * entry_len];
        file.read_exact(&mut entries)?;
        let mut architectures = Vec::with_capacity(count);
        for entry in entries.chunks_exact(entry_len) {
            let architecture = (be_u32(&entry[..4]) as i32, be_u32(&entry[4..8]) as i32);
            if architectures.contains(&architecture) {
                return Err(permission_denied(
                    "worker universal image repeated an architecture",
                ));
            }
            architectures.push(architecture);
        }
        Ok(architectures)
    }

    #[cfg(test)]
    #[allow(unsafe_code)]
    fn static_code_for_architecture(
        url: &CFURL,
        cpu_type: i32,
        cpu_subtype: i32,
    ) -> io::Result<SecStaticCode> {
        let (architecture_key, subarchitecture_key) = unsafe {
            // SAFETY: Security.framework exports both attribute keys as immortal CFString
            // constants; they are checked for NULL before being wrapped under the get rule.
            (
                kSecCodeAttributeArchitecture,
                kSecCodeAttributeSubarchitecture,
            )
        };
        if architecture_key.is_null() || subarchitecture_key.is_null() {
            return Err(permission_denied(
                "worker static code architecture attributes were unavailable",
            ));
        }
        let attributes = CFDictionary::from_CFType_pairs(&[
            (
                unsafe { CFString::wrap_under_get_rule(architecture_key) },
                CFNumber::from(cpu_type),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(subarchitecture_key) },
                CFNumber::from(cpu_subtype),
            ),
        ]);
        let mut slice = std::ptr::null_mut();
        let status = unsafe {
            // SAFETY: `url` and `attributes` are live CoreFoundation objects and `slice` points to
            // writable storage for the create-rule static-code reference.
            SecStaticCodeCreateWithPathAndAttributes(
                url.as_concrete_TypeRef(),
                Flags::NONE.bits(),
                attributes.as_concrete_TypeRef(),
                &mut slice,
            )
        };
        require_security_success(
            status,
            "worker static code architecture could not be selected",
        )?;
        if slice.is_null() {
            return Err(permission_denied(
                "worker static code architecture could not be selected",
            ));
        }
        Ok(unsafe {
            // SAFETY: a successful create call returns one retained static-code reference.
            SecStaticCode::wrap_under_create_rule(slice)
        })
    }

    /// The CDHashes Security.framework reports for one static-code object (one architecture).
    #[cfg(test)]
    #[allow(unsafe_code)]
    fn signing_cdhashes(code: &SecStaticCode) -> io::Result<Vec<Vec<u8>>> {
        let mut signing_information = std::ptr::null();
        let information_status = unsafe {
            // SAFETY: `code` is a live static-code object and `signing_information` points to
            // writable storage for the create-rule dictionary returned by Security.framework.
            SecCodeCopySigningInformation(
                code.as_concrete_TypeRef(),
                Flags::NONE.bits(),
                &mut signing_information,
            )
        };
        require_security_success(
            information_status,
            "worker signing identity was unavailable",
        )?;
        if signing_information.is_null() {
            return Err(permission_denied("worker signing identity was unavailable"));
        }
        let information: CFDictionary = unsafe {
            // SAFETY: successful `SecCodeCopySigningInformation` returns a retained
            // dictionary. It remains untyped until the one documented value read below.
            CFDictionary::wrap_under_create_rule(signing_information)
        };
        let cdhashes_key_ref = unsafe {
            // SAFETY: Security.framework exports `kSecCodeInfoCdHashes` as an immortal
            // CFString constant on every supported macOS version.
            kSecCodeInfoCdHashes
        };
        if cdhashes_key_ref.is_null() {
            return Err(permission_denied("worker signing identity was unavailable"));
        }
        let mut cdhashes_value = std::ptr::null();
        let cdhashes_present = unsafe {
            // SAFETY: `information` is a live CFDictionary and the checked framework key is
            // a valid CFString. The out-pointer receives a borrowed dictionary value.
            CFDictionaryGetValueIfPresent(
                information.as_concrete_TypeRef(),
                cdhashes_key_ref.cast(),
                &mut cdhashes_value,
            )
        };
        if cdhashes_present == 0 || cdhashes_value.is_null() {
            return Err(permission_denied("worker signing identity was unavailable"));
        }
        unsafe {
            // SAFETY: Security.framework documents this dictionary value as a CoreFoundation
            // object. The parser validates its concrete type and every element type before
            // using any type-specific accessors.
            parse_cdhash_array(cdhashes_value.cast())
        }
    }

    #[cfg(test)]
    #[allow(unsafe_code)]
    unsafe fn parse_cdhash_array(value: CFTypeRef) -> io::Result<Vec<Vec<u8>>> {
        if value.is_null() || unsafe { CFGetTypeID(value) } != unsafe { CFArrayGetTypeID() } {
            return Err(permission_denied("worker signing identity was malformed"));
        }

        let array = value.cast() as CFArrayRef;
        let count = unsafe { CFArrayGetCount(array) };
        let count = usize::try_from(count)
            .ok()
            .filter(|count| (1..=MAX_CODE_IDENTITY_HASHES).contains(count))
            .ok_or_else(|| permission_denied("worker signing identity count was invalid"))?;

        // Validate every element's concrete type before invoking any CFData accessor. This keeps
        // a malformed heterogeneous array from reaching a typed CoreFoundation operation.
        let mut data_values = Vec::with_capacity(count);
        for index in 0..count {
            let element = unsafe { CFArrayGetValueAtIndex(array, index as isize) } as CFTypeRef;
            if element.is_null() || unsafe { CFGetTypeID(element) } != unsafe { CFDataGetTypeID() }
            {
                return Err(permission_denied("worker signing identity was malformed"));
            }
            data_values.push(element.cast() as CFDataRef);
        }

        let mut cdhashes = Vec::with_capacity(count);
        for data in data_values {
            if unsafe { CFDataGetLength(data) } != CDHASH_LENGTH as isize {
                return Err(permission_denied(
                    "worker signing identity hash length was invalid",
                ));
            }
            let bytes = unsafe { CFDataGetBytePtr(data) };
            if bytes.is_null() {
                return Err(permission_denied("worker signing identity was malformed"));
            }
            let cdhash = unsafe { std::slice::from_raw_parts(bytes, CDHASH_LENGTH) }.to_vec();
            if cdhashes.contains(&cdhash) {
                return Err(permission_denied(
                    "worker signing identity contained duplicate hashes",
                ));
            }
            cdhashes.push(cdhash);
        }
        cdhashes.sort();
        Ok(cdhashes)
    }

    #[cfg(test)]
    fn exact_cdhash_requirement(cdhashes: &[Vec<u8>]) -> io::Result<String> {
        if !(1..=MAX_CODE_IDENTITY_HASHES).contains(&cdhashes.len())
            || cdhashes.iter().any(|cdhash| cdhash.len() != CDHASH_LENGTH)
        {
            return Err(permission_denied("worker signing identity was malformed"));
        }

        let mut canonical = cdhashes.to_vec();
        canonical.sort();
        if canonical.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(permission_denied(
                "worker signing identity contained duplicate hashes",
            ));
        }
        let requirement = canonical
            .iter()
            .map(|cdhash| format!("cdhash H\"{}\"", hex_bytes(cdhash)))
            .collect::<Vec<_>>()
            .join(" or ");
        if requirement.len() > MAX_CODE_IDENTITY_REQUIREMENT_BYTES {
            return Err(permission_denied(
                "worker signing identity requirement was too large",
            ));
        }
        Ok(requirement)
    }

    #[cfg(test)]
    fn hex_bytes(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut encoded = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            encoded.push(HEX[usize::from(byte >> 4)] as char);
            encoded.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        encoded
    }

    #[cfg(test)]
    fn require_security_success(status: OSStatus, message: &'static str) -> io::Result<()> {
        if status == errSecSuccess {
            Ok(())
        } else {
            Err(permission_denied(message))
        }
    }

    #[cfg(test)]
    fn verify_code_identity_path(
        path: &Path,
        file: &mut std::fs::File,
        expected: &FileIdentity,
    ) -> io::Result<()> {
        let descriptor_metadata = file.metadata()?;
        let path_metadata = std::fs::symlink_metadata(path)?;
        if !descriptor_metadata.is_file()
            || path_metadata.file_type().is_symlink()
            || !path_metadata.is_file()
            || !expected.matches_metadata(&descriptor_metadata)
            || !expected.matches_metadata(&path_metadata)
        {
            return Err(permission_denied(
                "worker static code path no longer matched the pinned image",
            ));
        }
        if hash_file(file)? != expected.sha256 {
            return Err(permission_denied(
                "worker static code bytes no longer matched the pinned image",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn code_identity_for_path(path: &Path) -> io::Result<MacCodeIdentity> {
        let mut file = open_read_only(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_denied(
                "worker static code path was not a regular file",
            ));
        }
        let sha256 = hash_file(&mut file)?;
        let expected = FileIdentity::from_metadata_and_digest(&metadata, sha256);
        MacCodeIdentity::from_pinned_path(path, &mut file, &expected)
    }

    const MAX_RETAINED_IMAGE_BYTES: u64 = 512 * 1024 * 1024;

    /// Only constructed by transferring a completely proven, unlinked image.
    /// No pathname, writable handle or deserialization can adopt a candidate.
    pub(super) struct RetainedWorkerSource {
        selection: PathBuf,
        file: std::fs::File,
        identity: FileIdentity,
    }
    impl std::fmt::Debug for RetainedWorkerSource {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("RetainedWorkerSource([PRIVATE])")
        }
    }
    impl RetainedWorkerSource {
        pub(super) fn selection(&self) -> &Path {
            &self.selection
        }
        pub(super) fn digest(&self) -> [u8; 32] {
            self.identity.sha256
        }
        fn validate(&self) -> io::Result<std::fs::Metadata> {
            let metadata = self.file.metadata()?;
            if !self.identity.matches_metadata(&metadata)
                || !metadata.is_file()
                || metadata.nlink() != 0
                || metadata.uid() != current_uid()
                || metadata.mode() & 0o7777 != 0o500
                || metadata.len() > MAX_RETAINED_IMAGE_BYTES
                || !descriptor_has_close_on_exec(self.file.as_raw_fd())?
                || !descriptor_is_read_only(self.file.as_raw_fd())?
            {
                return Err(permission_denied(
                    "retained worker executable identity changed",
                ));
            }
            ensure_no_extended_acl(&self.file, "retained worker executable")?;
            Ok(metadata)
        }
    }

    enum ImageSource<'a> {
        Path(&'a Path),
        Retained(&'a RetainedWorkerSource),
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum SourceDigestEvidence {
        IndependentRead,
        PersistentExpectation,
        RetainedSnapshot,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct WorkerImageProof {
        source: FileIdentity,
        #[cfg_attr(not(test), allow(dead_code))]
        source_digest_evidence: SourceDigestEvidence,
        image: FileIdentity,
    }

    /// A byte-proven, one-link executable copy in an unguessable user-private directory.
    ///
    /// The retained directory and image descriptors are both `FD_CLOEXEC`. The image descriptor
    /// pins the proven inode only in the parent; it is closed immediately after the parent removes
    /// the sole pathname following the child's post-exec acknowledgement. Production containment
    /// remains unavailable until the complete Seatbelt matrix is validated.
    #[derive(Debug)]
    pub(super) struct OneTimeWorkerImage {
        root: std::fs::File,
        directory_name: OsString,
        #[cfg(test)]
        directory_path: PathBuf,
        #[cfg(test)]
        image_path: PathBuf,
        directory: std::fs::File,
        lease: Option<std::fs::File>,
        image: Option<std::fs::File>,
        proof: WorkerImageProof,
        candidate_selection: Option<PathBuf>,
        pub(super) retained_candidate: Option<RetainedWorkerSource>,
        linked: bool,
        lease_linked: bool,
        directory_linked: bool,
        retired: bool,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum PreparationFaultStage {
        Created,
        Copied,
        Synced,
        PermissionsSealed,
        BeforeReopen,
        Reopened,
        Started,
        Hashed,
        MetadataValidated,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct InodeIdentity {
        device: u64,
        inode: u64,
    }

    impl InodeIdentity {
        fn from_metadata(metadata: &std::fs::Metadata) -> Self {
            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        }

        fn matches(self, metadata: &std::fs::Metadata) -> bool {
            self.device == metadata.dev() && self.inode == metadata.ino()
        }
    }

    /// Owns a partially published directory/image pair until every proof has succeeded.
    ///
    /// Cleanup follows descriptor-observed inode identities rather than stable pathnames. If an
    /// unowned replacement prevents complete cleanup, `cleanup` preserves it and returns an error.
    struct PartialPublicationGuard<'a> {
        root: &'a std::fs::File,
        directory: &'a std::fs::File,
        directory_identity: InodeIdentity,
        image: Option<std::fs::File>,
        image_identity: Option<InodeIdentity>,
        lease: Option<std::fs::File>,
        lease_identity: InodeIdentity,
        active: bool,
    }

    impl<'a> PartialPublicationGuard<'a> {
        fn new_before_image(
            root: &'a std::fs::File,
            directory: &'a std::fs::File,
            directory_metadata: &std::fs::Metadata,
            lease: std::fs::File,
        ) -> io::Result<Self> {
            let lease_identity = InodeIdentity::from_metadata(&lease.metadata()?);
            Ok(Self {
                root,
                directory,
                directory_identity: InodeIdentity::from_metadata(directory_metadata),
                image: None,
                image_identity: None,
                lease: Some(lease),
                lease_identity,
                active: true,
            })
        }

        fn adopt_created_image(&mut self, image: std::fs::File) -> io::Result<()> {
            if self.image.is_some() || self.image_identity.is_some() {
                return Err(io::Error::other(
                    "partial publication already owns a worker image",
                ));
            }
            self.image = Some(image);
            self.image_identity = Some(InodeIdentity::from_metadata(&self.image()?.metadata()?));
            Ok(())
        }

        fn image(&self) -> io::Result<&std::fs::File> {
            self.image
                .as_ref()
                .ok_or_else(|| io::Error::other("partial worker image descriptor is closed"))
        }

        fn image_mut(&mut self) -> io::Result<&mut std::fs::File> {
            self.image
                .as_mut()
                .ok_or_else(|| io::Error::other("partial worker image descriptor is closed"))
        }

        fn adopt_reopened_image(&mut self, image: std::fs::File) -> io::Result<()> {
            let retained_metadata = self.image()?.metadata()?;
            let reopened_metadata = image.metadata()?;
            let expected = self.image_identity.ok_or_else(|| {
                io::Error::other("partial worker image identity was not recorded")
            })?;
            if !expected.matches(&retained_metadata) || !expected.matches(&reopened_metadata) {
                return Err(permission_denied(
                    "reopened one-time worker image did not match the created inode",
                ));
            }
            // Assignment drops the original writable descriptor only after the read-only
            // descriptor has proven it references the same still-pinned vnode.
            self.image = Some(image);
            Ok(())
        }

        fn commit(&mut self) -> io::Result<(std::fs::File, std::fs::File)> {
            let image = self
                .image
                .take()
                .ok_or_else(|| io::Error::other("partial worker image descriptor is closed"))?;
            let lease = self
                .lease
                .take()
                .ok_or_else(|| io::Error::other("publication lease descriptor is closed"))?;
            self.active = false;
            Ok((image, lease))
        }

        fn cleanup(&mut self) -> io::Result<()> {
            if !self.active {
                return Ok(());
            }
            self.active = false;

            if let Some(image) = self.image.as_ref() {
                let image_identity = self
                    .image_identity
                    .unwrap_or(InodeIdentity::from_metadata(&image.metadata()?));
                let mut removed_image = false;
                for name in directory_entry_names(self.directory)? {
                    let name = OsStr::from_bytes(&name);
                    let Ok(candidate) = open_at(
                        self.directory,
                        name,
                        OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                        0,
                    ) else {
                        continue;
                    };
                    if image_identity.matches(&candidate.metadata()?) {
                        unlink_at(self.directory, name, 0)?;
                        removed_image = true;
                        break;
                    }
                }

                if !removed_image && image.metadata()?.nlink() != 0 {
                    return Err(permission_denied(
                        "could not locate the created worker image inode during cleanup",
                    ));
                }
                if image.metadata()?.nlink() != 0 {
                    return Err(permission_denied(
                        "created worker image retained a link after cleanup",
                    ));
                }
            }
            self.image.take();

            if let Some(lease) = self.lease.as_ref() {
                let mut removed_lease = false;
                for name in directory_entry_names(self.directory)? {
                    let name = OsStr::from_bytes(&name);
                    let Ok(candidate) = open_at(
                        self.directory,
                        name,
                        OPEN_READ_WRITE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                        0,
                    ) else {
                        continue;
                    };
                    if self.lease_identity.matches(&candidate.metadata()?) {
                        unlink_at(self.directory, name, 0)?;
                        removed_lease = true;
                        break;
                    }
                }
                if !removed_lease && lease.metadata()?.nlink() != 0 {
                    return Err(permission_denied(
                        "could not locate the publication lease inode during cleanup",
                    ));
                }
                if lease.metadata()?.nlink() != 0 {
                    return Err(permission_denied(
                        "publication lease retained a link after cleanup",
                    ));
                }
            }
            self.lease.take();

            self.directory.sync_all()?;

            if !directory_entry_names(self.directory)?.is_empty() {
                return Err(permission_denied(
                    "created worker directory contains an unowned replacement",
                ));
            }

            for name in directory_entry_names(self.root)? {
                let name = OsStr::from_bytes(&name);
                let Ok(candidate) = open_at(
                    self.root,
                    name,
                    OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0,
                ) else {
                    continue;
                };
                if self.directory_identity.matches(&candidate.metadata()?) {
                    unlink_at(self.root, name, AT_REMOVE_DIRECTORY)?;
                    self.root.sync_all()?;
                    return Ok(());
                }
            }

            Err(permission_denied(
                "could not locate the created worker directory during cleanup",
            ))
        }
    }

    impl Drop for PartialPublicationGuard<'_> {
        fn drop(&mut self) {
            let _ = self.cleanup();
        }
    }

    impl OneTimeWorkerImage {
        #[cfg(test)]
        pub(super) fn prepare_from(source: &Path, private_root: &Path) -> io::Result<Self> {
            Self::prepare_from_with_fault(source, private_root, |_, _| Ok(()))
        }

        #[cfg(test)]
        pub(super) fn prepare_from_and_start<T>(
            source: &Path,
            private_root: &Path,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            Self::prepare_from_with_fault_and_start(source, private_root, |_, _| Ok(()), start)
        }

        #[cfg(test)]
        fn prepare_from_with_fault(
            source: &Path,
            private_root: &Path,
            fault: impl FnMut(PreparationFaultStage, &Path) -> io::Result<()>,
        ) -> io::Result<Self> {
            Self::prepare_from_with_fault_and_start(source, private_root, fault, |_| Ok(()))
                .map(|(image, ())| image)
        }

        #[cfg(test)]
        fn prepare_from_with_fault_and_start<T>(
            source: &Path,
            private_root: &Path,
            fault: impl FnMut(PreparationFaultStage, &Path) -> io::Result<()>,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            Self::prepare_source_with_fault_and_start(
                ImageSource::Path(source),
                private_root,
                false,
                false,
                fault,
                start,
            )
        }

        #[cfg(test)]
        pub(super) fn prepare_from_and_start_retaining<T>(
            source: &Path,
            private_root: &Path,
            retain_candidate: bool,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            Self::prepare_source_with_fault_and_start(
                ImageSource::Path(source),
                private_root,
                retain_candidate,
                false,
                |_, _| Ok(()),
                start,
            )
        }

        pub(super) fn prepare_from_retained_and_start<T>(
            source: &RetainedWorkerSource,
            private_root: &Path,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            Self::prepare_source_with_fault_and_start(
                ImageSource::Retained(source),
                private_root,
                false,
                false,
                |_, _| Ok(()),
                start,
            )
        }

        pub(super) fn prepare_from_cached_and_start_retaining<T>(
            source: &Path,
            private_root: &Path,
            retain_candidate: bool,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            Self::prepare_source_with_fault_and_start(
                ImageSource::Path(source),
                private_root,
                retain_candidate,
                true,
                |_, _| Ok(()),
                start,
            )
        }

        fn prepare_source_with_fault_and_start<T>(
            source: ImageSource<'_>,
            private_root: &Path,
            retain_candidate: bool,
            use_digest_cache: bool,
            mut fault: impl FnMut(PreparationFaultStage, &Path) -> io::Result<()>,
            start: impl FnOnce(&Path) -> io::Result<T>,
        ) -> io::Result<(Self, T)> {
            let supplied_root = std::fs::symlink_metadata(private_root)?;
            validate_private_directory(&supplied_root, "one-time image root")?;
            let private_root = std::fs::canonicalize(private_root)?;
            let root_before = std::fs::symlink_metadata(&private_root)?;
            validate_private_directory(&root_before, "one-time image root")?;
            ensure_same_identity(
                &supplied_root,
                &root_before,
                "one-time image root changed during resolution",
            )?;
            let root = open_directory(&private_root)?;
            let root_opened = root.metadata()?;
            ensure_same_identity(&root_before, &root_opened, "one-time image root changed")?;
            ensure_no_extended_acl(&root, "one-time image root")?;
            let root_after = std::fs::symlink_metadata(&private_root)?;
            ensure_same_identity(&root_opened, &root_after, "one-time image root changed")?;
            let _root_publication_lock = RootPublicationLock::acquire(&root)?;

            let (mut source_file, source_opened, cached_digest, selected_path) = match source {
                ImageSource::Path(path) => {
                    let before = std::fs::symlink_metadata(path)?;
                    validate_source_image(&before)?;
                    let file = open_read_only(path)?;
                    let opened = file.metadata()?;
                    validate_source_image(&opened)?;
                    ensure_stable_source_metadata(
                        &before,
                        &opened,
                        "worker source changed before copy",
                    )?;
                    ensure_no_extended_acl(&file, "worker source")?;
                    (file, opened, None, Some(path))
                }
                ImageSource::Retained(snapshot) => {
                    let opened = snapshot.validate()?;
                    (
                        snapshot.file.try_clone()?,
                        opened,
                        Some(snapshot.digest()),
                        None,
                    )
                }
            };

            let persistent_digest = selected_path
                .filter(|_| use_digest_cache)
                .and_then(|path| read_source_digest_expectation(&root, path, &source_opened));
            let source_digest_evidence = if cached_digest.is_some() {
                SourceDigestEvidence::RetainedSnapshot
            } else if persistent_digest.is_some() {
                SourceDigestEvidence::PersistentExpectation
            } else {
                SourceDigestEvidence::IndependentRead
            };

            if !descriptor_has_close_on_exec(source_file.as_raw_fd())?
                || !descriptor_is_read_only(source_file.as_raw_fd())?
            {
                return Err(permission_denied("worker source descriptor flags changed"));
            }

            let (directory_name, directory_path) =
                create_unique_private_directory(&root, &private_root)?;
            root.sync_all()?;
            let directory_before = std::fs::symlink_metadata(&directory_path)?;
            validate_private_directory(&directory_before, "one-time image directory")?;
            let directory = open_directory_at(&root, &directory_name)?;
            let directory_opened = directory.metadata()?;
            ensure_same_identity(
                &directory_before,
                &directory_opened,
                "one-time image directory changed",
            )?;
            ensure_no_extended_acl(&directory, "one-time image directory")?;

            let lease = open_at(
                &directory,
                OsStr::new(ONE_TIME_LEASE_NAME),
                OPEN_READ_WRITE | OPEN_CREATE | OPEN_EXCLUSIVE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0o600,
            )?;
            validate_publication_lease(&lease)?;
            lock_exclusive_nonblocking(&lease)?;
            directory.sync_all()?;

            let image_path = directory_path.join(ONE_TIME_IMAGE_NAME);
            // Ownership begins before the descriptor-relative clone. The clone is atomic; after
            // it succeeds, the destination descriptor is adopted before any further proof work.
            // Cleanup then removes it by inode identity rather than trusting its pathname.
            let mut publication = PartialPublicationGuard::new_before_image(
                &root,
                &directory,
                &directory_opened,
                lease,
            )?;
            let mut timing = super::ImagePreparationTiming::default();
            let result = (|| {
                let clone_started = std::time::Instant::now();
                let image = clone_or_copy_and_open_file_at(
                    &source_file,
                    &directory,
                    OsStr::new(ONE_TIME_IMAGE_NAME),
                )?;
                timing.clone_us = super::elapsed_micros(clone_started);
                publication.adopt_created_image(image)?;
                fault(PreparationFaultStage::Created, &image_path)?;
                ensure_no_extended_acl(publication.image()?, "writable one-time worker image")?;
                // A persistent value is only an expectation: fresh sealed-image
                // equality below must succeed before any guardian executes.
                // It is not an independent mutable-source read or attestation.
                let source_sha256 = if let Some(digest) = cached_digest.or(persistent_digest) {
                    digest
                } else {
                    let started = std::time::Instant::now();
                    let digest = hash_file(&mut source_file)?;
                    timing.source_digest_us = super::elapsed_micros(started);
                    digest
                };
                fault(PreparationFaultStage::Copied, &image_path)?;
                publication.image()?.sync_all()?;
                fault(PreparationFaultStage::Synced, &image_path)?;
                publication
                    .image()?
                    .set_permissions(std::fs::Permissions::from_mode(0o500))?;
                publication.image()?.sync_all()?;
                fault(PreparationFaultStage::PermissionsSealed, &image_path)?;

                let source_after_handle = source_file.metadata()?;
                if selected_path.is_some() {
                    validate_source_image(&source_after_handle)?;
                }
                ensure_stable_source_metadata(
                    &source_opened,
                    &source_after_handle,
                    "worker source mutated during copy",
                )?;
                ensure_no_extended_acl(&source_file, "worker source")?;
                if let Some(path) = selected_path {
                    let source_after_path = std::fs::symlink_metadata(path)?;
                    validate_source_image(&source_after_path)?;
                    ensure_stable_source_metadata(
                        &source_opened,
                        &source_after_path,
                        "worker source path changed during copy",
                    )?;
                }

                fault(PreparationFaultStage::BeforeReopen, &image_path)?;
                let image = open_at(
                    &directory,
                    OsStr::new(ONE_TIME_IMAGE_NAME),
                    OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0,
                )?;
                publication.adopt_reopened_image(image)?;
                fault(PreparationFaultStage::Reopened, &image_path)?;
                let image_opened = publication.image()?.metadata()?;
                validate_published_image(&image_opened)?;
                if source_opened.dev() == image_opened.dev()
                    && source_opened.ino() == image_opened.ino()
                {
                    return Err(permission_denied(
                        "one-time worker image did not receive a distinct inode",
                    ));
                }
                ensure_no_extended_acl(publication.image()?, "sealed one-time worker image")?;
                // Independently prove the newly created executable before running it
                // as the unconfined guardian. Ready still rehashes this generation.
                let image_digest_started = std::time::Instant::now();
                let image_sha256 = hash_file(publication.image_mut()?)?;
                timing.image_digest_us = super::elapsed_micros(image_digest_started);
                fault(PreparationFaultStage::Hashed, &image_path)?;
                if source_sha256 != image_sha256 || source_opened.len() != image_opened.len() {
                    return Err(permission_denied(
                        "one-time worker image did not match its source",
                    ));
                }
                if use_digest_cache {
                    let token = match source_digest_evidence {
                        SourceDigestEvidence::IndependentRead => {
                            "MACOS_SOURCE_DIGEST_EXPECTATION_V1=source_read"
                        }
                        SourceDigestEvidence::PersistentExpectation => {
                            "MACOS_SOURCE_DIGEST_EXPECTATION_V1=matched_image"
                        }
                        SourceDigestEvidence::RetainedSnapshot => {
                            "MACOS_SOURCE_DIGEST_EXPECTATION_V1=retained_snapshot"
                        }
                    };
                    match super::preflight_token_stderr_line(
                        token,
                        super::containment_evidence_requested(),
                    ) {
                        Some(line) => eprintln!("{line}"),
                        None => tracing::debug!(token, "worker source digest expectation"),
                    }
                }
                if use_digest_cache
                    && source_digest_evidence == SourceDigestEvidence::IndependentRead
                    && let Some(path) = selected_path
                {
                    // Optional content expectation only, never availability.
                    let _ =
                        write_source_digest_expectation(&root, path, &source_opened, source_sha256);
                }
                let before_start = publication.image()?.metadata()?;
                validate_published_image(&before_start)?;
                ensure_stable_metadata(
                    &image_opened,
                    &before_start,
                    "worker image changed before guardian start",
                )?;
                let path_before_start = std::fs::symlink_metadata(&image_path)?;
                ensure_stable_metadata(
                    &before_start,
                    &path_before_start,
                    "worker image path changed before guardian start",
                )?;
                ensure_no_extended_acl(publication.image()?, "proven guardian image")?;
                ensure_no_extended_acl(&directory, "proven guardian image directory")?;
                ensure_exact_directory_entries(
                    &directory,
                    &[
                        OsStr::new(ONE_TIME_LEASE_NAME),
                        OsStr::new(ONE_TIME_IMAGE_NAME),
                    ],
                )?;
                let started = start(&image_path)?;
                fault(PreparationFaultStage::Started, &image_path)?;
                let image_after = std::fs::symlink_metadata(&image_path)?;
                ensure_stable_metadata(
                    &image_opened,
                    &image_after,
                    "one-time worker image changed after publication",
                )?;
                ensure_exact_directory_entries(
                    &directory,
                    &[
                        OsStr::new(ONE_TIME_LEASE_NAME),
                        OsStr::new(ONE_TIME_IMAGE_NAME),
                    ],
                )?;
                directory.sync_all()?;
                fault(PreparationFaultStage::MetadataValidated, &image_path)?;

                let root = root.try_clone()?;
                let directory = directory.try_clone()?;
                let proof = WorkerImageProof {
                    source: FileIdentity::from_metadata_and_digest(&source_opened, source_sha256),
                    source_digest_evidence,
                    image: FileIdentity::from_metadata_and_digest(&image_opened, image_sha256),
                };
                let (image, lease) = publication.commit()?;

                Ok((
                    Self {
                        root,
                        directory_name: directory_name.clone(),
                        #[cfg(test)]
                        directory_path: directory_path.clone(),
                        #[cfg(test)]
                        image_path: image_path.clone(),
                        directory,
                        lease: Some(lease),
                        image: Some(image),
                        proof,
                        candidate_selection: if retain_candidate {
                            selected_path.map(Path::to_owned)
                        } else {
                            None
                        },
                        retained_candidate: None,
                        linked: true,
                        lease_linked: true,
                        directory_linked: true,
                        retired: false,
                    },
                    started,
                ))
            })();
            *super::LAST_IMAGE_TIMING
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(timing);

            match result {
                Ok(image) => Ok(image),
                Err(error) => match publication.cleanup() {
                    Ok(()) => Err(error),
                    Err(cleanup_error) => Err(io::Error::new(
                        cleanup_error.kind(),
                        format!(
                            "one-time worker image preparation failed: {error}; cleanup failed: {cleanup_error}"
                        ),
                    )),
                },
            }
        }

        #[cfg(test)]
        pub(super) fn image_path(&self) -> &Path {
            &self.image_path
        }

        pub(super) fn directory_name(&self) -> &OsStr {
            &self.directory_name
        }

        #[cfg(test)]
        fn directory_path(&self) -> &Path {
            &self.directory_path
        }

        #[cfg(test)]
        fn proof(&self) -> &WorkerImageProof {
            &self.proof
        }

        #[cfg(test)]
        fn image_descriptor_has_close_on_exec(&self) -> io::Result<bool> {
            let image = self
                .image
                .as_ref()
                .ok_or_else(|| io::Error::other("one-time worker image descriptor is closed"))?;
            descriptor_has_close_on_exec(image.as_raw_fd())
        }

        #[cfg(test)]
        fn directory_descriptor_has_close_on_exec(&self) -> io::Result<bool> {
            descriptor_has_close_on_exec(self.directory.as_raw_fd())
        }

        #[cfg(test)]
        fn root_descriptor_has_close_on_exec(&self) -> io::Result<bool> {
            descriptor_has_close_on_exec(self.root.as_raw_fd())
        }

        pub(super) fn digest(&self) -> [u8; 32] {
            self.proof.image.sha256
        }

        /// Remove the sole executable pathname after the child has acknowledged successful exec.
        pub(super) fn unlink_after_exec(&mut self) -> io::Result<()> {
            if !self.linked {
                return Err(io::Error::other(
                    "one-time worker image is already unlinked",
                ));
            }
            let image = self
                .image
                .as_mut()
                .ok_or_else(|| io::Error::other("one-time worker image descriptor is closed"))?;
            let opened = image.metadata()?;
            if !self.proof.image.matches_metadata(&opened) || opened.nlink() != 1 {
                return Err(permission_denied(
                    "one-time worker image inode changed before unlink",
                ));
            }
            ensure_no_extended_acl(&self.directory, "one-time image directory")?;
            ensure_no_extended_acl(image, "sealed one-time worker image")?;
            ensure_exact_directory_entries(
                &self.directory,
                &[
                    OsStr::new(ONE_TIME_LEASE_NAME),
                    OsStr::new(ONE_TIME_IMAGE_NAME),
                ],
            )?;
            let path_file = open_at(
                &self.directory,
                OsStr::new(ONE_TIME_IMAGE_NAME),
                OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0,
            )?;
            let path_metadata = path_file.metadata()?;
            if !self.proof.image.matches_metadata(&path_metadata) || path_metadata.nlink() != 1 {
                return Err(permission_denied(
                    "one-time worker image path was replaced before unlink",
                ));
            }
            if hash_file(image)? != self.proof.image.sha256 {
                return Err(permission_denied(
                    "one-time worker image bytes changed before unlink",
                ));
            }
            drop(path_file);

            unlink_at(&self.directory, OsStr::new(ONE_TIME_IMAGE_NAME), 0)?;
            match open_at(
                &self.directory,
                OsStr::new(ONE_TIME_IMAGE_NAME),
                OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0,
            ) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => return Err(permission_denied("one-time worker image remained linked")),
                Err(error) => return Err(error),
            }
            ensure_exact_directory_entries(&self.directory, &[OsStr::new(ONE_TIME_LEASE_NAME)])?;
            let unlinked = image.metadata()?;
            // Removing the last name legitimately changes ctime, so post-unlink identity excludes it.
            if !self.proof.image.matches_unlinked_inode(&unlinked) || unlinked.nlink() != 0 {
                return Err(permission_denied(
                    "one-time worker image retained an executable link after unlink",
                ));
            }
            self.directory.sync_all()?;
            self.linked = false;
            if let Some(selection) = self.candidate_selection.take()
                && unlinked.len() <= MAX_RETAINED_IMAGE_BYTES
            {
                let candidate = RetainedWorkerSource {
                    selection,
                    file: self.image.take().expect("validated retained image"),
                    identity: FileIdentity::from_metadata_and_digest(
                        &unlinked,
                        self.proof.image.sha256,
                    ),
                };
                candidate.validate()?;
                self.retained_candidate = Some(candidate);
            } else {
                self.image.take();
            }
            Ok(())
        }

        /// Explicitly retire the lease and publication directory after the exact child was reaped.
        /// Every unlink and durability failure is returned to the lifecycle owner.
        pub(super) fn retire_after_reap(&mut self) -> io::Result<()> {
            if self.retired {
                return Ok(());
            }
            if self.linked || self.image.is_some() {
                return Err(io::Error::other(
                    "one-time worker image remained executable at retirement",
                ));
            }

            if self.lease_linked {
                let lease = self.lease.as_ref().ok_or_else(|| {
                    io::Error::other("one-time worker publication lease is closed")
                })?;
                validate_publication_lease(lease)?;
                ensure_exact_directory_entries(
                    &self.directory,
                    &[OsStr::new(ONE_TIME_LEASE_NAME)],
                )?;
                let path_lease = open_at(
                    &self.directory,
                    OsStr::new(ONE_TIME_LEASE_NAME),
                    OPEN_READ_WRITE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0,
                )?;
                let retained = lease.metadata()?;
                let path = path_lease.metadata()?;
                if retained.dev() != path.dev() || retained.ino() != path.ino() {
                    return Err(permission_denied(
                        "one-time worker publication lease was replaced",
                    ));
                }
                drop(path_lease);
                unlink_at(&self.directory, OsStr::new(ONE_TIME_LEASE_NAME), 0)?;
                self.lease_linked = false;
            }
            self.directory.sync_all()?;
            if let Some(lease) = self.lease.as_ref()
                && lease.metadata()?.nlink() != 0
            {
                return Err(permission_denied(
                    "one-time worker publication lease retained a link",
                ));
            }
            self.lease.take();

            if self.directory_linked {
                ensure_exact_directory_entries(&self.directory, &[])?;
                let path_directory = open_directory_at(&self.root, &self.directory_name)?;
                let retained = self.directory.metadata()?;
                let path = path_directory.metadata()?;
                if retained.dev() != path.dev() || retained.ino() != path.ino() {
                    return Err(permission_denied(
                        "one-time worker publication directory was replaced",
                    ));
                }
                drop(path_directory);
                unlink_at(&self.root, &self.directory_name, AT_REMOVE_DIRECTORY)?;
                self.directory_linked = false;
            }
            self.root.sync_all()?;
            self.retired = true;
            Ok(())
        }

        fn cleanup(&mut self) {
            if self.linked {
                let can_unlink = open_at(
                    &self.directory,
                    OsStr::new(ONE_TIME_IMAGE_NAME),
                    OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0,
                )
                .and_then(|file| file.metadata())
                .map(|metadata| {
                    self.proof.image.matches_metadata(&metadata) && metadata.nlink() == 1
                })
                .unwrap_or(false);
                if can_unlink
                    && unlink_at(&self.directory, OsStr::new(ONE_TIME_IMAGE_NAME), 0).is_ok()
                {
                    self.linked = false;
                }
            }
            self.image.take();
            if let Some(lease) = self.lease.as_ref() {
                let path_metadata = open_at(
                    &self.directory,
                    OsStr::new(ONE_TIME_LEASE_NAME),
                    OPEN_READ_WRITE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0,
                )
                .and_then(|file| file.metadata());
                let retained_metadata = lease.metadata();
                let can_unlink = match (path_metadata, retained_metadata) {
                    (Ok(path), Ok(retained)) => {
                        path.dev() == retained.dev() && path.ino() == retained.ino()
                    }
                    _ => false,
                };
                if can_unlink
                    && unlink_at(&self.directory, OsStr::new(ONE_TIME_LEASE_NAME), 0).is_ok()
                {
                    self.lease_linked = false;
                }
            }
            self.lease.take();
            let _ = self.directory.sync_all();
            if unlink_at(&self.root, &self.directory_name, AT_REMOVE_DIRECTORY).is_ok() {
                self.directory_linked = false;
            }
            let _ = self.root.sync_all();
        }
    }

    impl Drop for OneTimeWorkerImage {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "one-time worker path component contains NUL",
            )
        })
    }

    #[allow(unsafe_code)]
    fn mkdir_at(directory: &std::fs::File, name: &OsStr, mode: u16) -> io::Result<()> {
        unsafe extern "C" {
            fn mkdirat(directory: c_int, path: *const c_char, mode: u16) -> c_int;
        }
        let name = c_name(name)?;
        // SAFETY: `directory` owns a valid descriptor and `name` is NUL-terminated for this call.
        if unsafe { mkdirat(directory.as_raw_fd(), name.as_ptr(), mode) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    type DarwinOpenAt = unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int;

    #[allow(clashing_extern_declarations, unsafe_code)]
    unsafe extern "C" {
        #[link_name = "openat"]
        fn one_time_openat(directory: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    }

    const _: DarwinOpenAt = one_time_openat;

    #[allow(unsafe_code)]
    fn open_at(
        directory: &std::fs::File,
        name: &OsStr,
        flags: i32,
        mode: u16,
    ) -> io::Result<std::fs::File> {
        let name = c_name(name)?;
        // SAFETY: `directory` and `name` remain valid for the call. A successful descriptor is new
        // ownership and is transferred exactly once to `File`. Darwin declares `openat` variadic;
        // `mode_t` is `u16`, but C default argument promotion requires passing it as `c_int`.
        let descriptor = unsafe {
            one_time_openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags,
                c_int::from(mode),
            )
        };
        if descriptor < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: `openat` returned a new owned descriptor.
            Ok(unsafe { std::fs::File::from_raw_fd(descriptor) })
        }
    }

    struct RootPublicationLock<'a> {
        root: &'a std::fs::File,
    }

    impl<'a> RootPublicationLock<'a> {
        /// Waits for another session's prepare or sweep to release the shared root lock, with a
        /// bounded timeout. Still fail-closed: after the deadline the caller reports the
        /// worker unavailable. No other lock is held while waiting.
        fn acquire(root: &'a std::fs::File) -> io::Result<Self> {
            Self::acquire_until(root, Instant::now() + ROOT_LOCK_WAIT_TIMEOUT)
        }

        fn acquire_until(root: &'a std::fs::File, deadline: Instant) -> io::Result<Self> {
            super::retry_busy_sweep(deadline, || lock_exclusive_nonblocking(root))?;
            Ok(Self { root })
        }
    }

    impl Drop for RootPublicationLock<'_> {
        fn drop(&mut self) {
            let _ = unlock_file(self.root);
        }
    }

    #[allow(unsafe_code)]
    fn lock_exclusive_nonblocking(file: &std::fs::File) -> io::Result<()> {
        unsafe extern "C" {
            fn flock(descriptor: c_int, operation: c_int) -> c_int;
        }
        for _ in 0..8 {
            // SAFETY: `file` owns a live descriptor for the duration of the synchronous call.
            if unsafe { flock(file.as_raw_fd(), LOCK_EXCLUSIVE | LOCK_NONBLOCKING) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(INTERRUPTED_ERRNO) => continue,
                Some(WOULD_BLOCK_ERRNO) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "one-time worker publication lock is busy",
                    ));
                }
                _ => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "one-time worker publication lock was repeatedly interrupted",
        ))
    }

    #[allow(unsafe_code)]
    fn unlock_file(file: &std::fs::File) -> io::Result<()> {
        unsafe extern "C" {
            fn flock(descriptor: c_int, operation: c_int) -> c_int;
        }
        // SAFETY: `file` owns a live descriptor for the duration of the synchronous call.
        if unsafe { flock(file.as_raw_fd(), LOCK_UNLOCK) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[allow(unsafe_code)]
    fn unlink_at(directory: &std::fs::File, name: &OsStr, flags: i32) -> io::Result<()> {
        unsafe extern "C" {
            fn unlinkat(directory: i32, path: *const std::os::raw::c_char, flags: i32) -> i32;
        }
        let name = c_name(name)?;
        // SAFETY: `directory` owns a valid descriptor and `name` is NUL-terminated for this call.
        if unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[repr(C)]
    struct DarwinDirectoryStream {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct DarwinDirectoryEntry {
        inode: u64,
        seek_offset: u64,
        record_length: u16,
        name_length: u16,
        file_type: u8,
        name: [c_char; DARWIN_DIRENT_NAME_CAPACITY],
    }

    fn ensure_exact_directory_entries(
        directory: &std::fs::File,
        expected: &[&OsStr],
    ) -> io::Result<()> {
        let mut entries = directory_entry_names(directory)?;
        let mut expected = expected
            .iter()
            .map(|name| name.as_bytes().to_vec())
            .collect::<Vec<_>>();
        entries.sort();
        expected.sort();
        if entries == expected {
            Ok(())
        } else {
            Err(permission_denied(
                "one-time worker directory entries did not match the publication protocol",
            ))
        }
    }

    /// Enumerate from a new open file description rooted at `directory`, never through its pathname.
    // This local declaration names the same Darwin ABI pointer layout used by the repository's other
    // descriptor-bound directory reader. Rust treats the two private opaque pointer types as nominally
    // different even though their C ABI is identical.
    #[allow(unsafe_code, clashing_extern_declarations)]
    fn directory_entry_names(directory: &std::fs::File) -> io::Result<Vec<Vec<u8>>> {
        unsafe extern "C" {
            #[cfg_attr(target_arch = "x86_64", link_name = "fdopendir$INODE64")]
            #[cfg_attr(target_arch = "aarch64", link_name = "fdopendir")]
            fn one_time_fdopendir(descriptor: c_int) -> *mut DarwinDirectoryStream;
            #[cfg_attr(target_arch = "x86_64", link_name = "readdir$INODE64")]
            #[cfg_attr(target_arch = "aarch64", link_name = "readdir")]
            fn one_time_readdir(directory: *mut DarwinDirectoryStream)
            -> *mut DarwinDirectoryEntry;
            #[link_name = "closedir"]
            fn one_time_closedir(directory: *mut DarwinDirectoryStream) -> c_int;
            fn __error() -> *mut c_int;
        }

        let directory_copy = open_at(
            directory,
            OsStr::new("."),
            OPEN_READ_ONLY | OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
            0,
        )?;
        let descriptor = directory_copy.into_raw_fd();
        // SAFETY: `descriptor` is a new owned directory descriptor. On success `fdopendir` assumes
        // ownership; on failure it remains ours and is reconstructed below exactly once.
        let stream = unsafe { one_time_fdopendir(descriptor) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed and therefore did not consume the valid owned descriptor.
            drop(unsafe { std::fs::File::from_raw_fd(descriptor) });
            return Err(error);
        }

        let result = (|| {
            let mut names = Vec::new();
            loop {
                // SAFETY: `__error` returns the calling thread's live errno storage.
                unsafe { *__error() = 0 };
                // SAFETY: `stream` remains live until `closedir` below.
                let entry = unsafe { one_time_readdir(stream) };
                if entry.is_null() {
                    // SAFETY: the thread-local errno pointer remains valid for this read.
                    let error_number = unsafe { *__error() };
                    if error_number == 0 {
                        break;
                    }
                    return Err(io::Error::from_raw_os_error(error_number));
                }

                // SAFETY: `readdir` returned a live Darwin `dirent`; `d_namlen` cannot exceed the
                // fixed `d_name` capacity declared by the Darwin ABI.
                let name_length = unsafe { (*entry).name_length as usize };
                if name_length >= DARWIN_DIRENT_NAME_CAPACITY {
                    return Err(permission_denied(
                        "one-time worker directory returned an invalid entry name",
                    ));
                }
                // SAFETY: the validated length is within the live entry's fixed name array.
                let name = unsafe {
                    std::slice::from_raw_parts((*entry).name.as_ptr().cast::<u8>(), name_length)
                };
                if name != b"." && name != b".." {
                    if names.len() == DIRECTORY_ENTRY_LIMIT {
                        return Err(permission_denied(
                            "one-time worker directory exceeded the bounded entry limit",
                        ));
                    }
                    names.push(name.to_vec());
                }
            }
            Ok(names)
        })();

        // SAFETY: `stream` is live and owned here; this closes the descriptor consumed by
        // `fdopendir` exactly once.
        let close_result = unsafe { one_time_closedir(stream) };
        match result {
            Err(error) => Err(error),
            Ok(_) if close_result != 0 => Err(io::Error::last_os_error()),
            Ok(names) => Ok(names),
        }
    }

    fn create_unique_private_directory(
        root: &std::fs::File,
        root_path: &Path,
    ) -> io::Result<(OsString, PathBuf)> {
        for _ in 0..16 {
            let name = OsString::from(format!(
                "{ONE_TIME_DIRECTORY_PREFIX}{}",
                uuid::Uuid::new_v4()
            ));
            match mkdir_at(root, &name, 0o700) {
                Ok(()) => return Ok((name.clone(), root_path.join(name))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique one-time worker directory",
        ))
    }

    fn open_directory(path: &Path) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC)
            .open(path)
    }

    fn open_directory_at(directory: &std::fs::File, name: &OsStr) -> io::Result<std::fs::File> {
        open_at(
            directory,
            name,
            OPEN_READ_ONLY | OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
            0,
        )
    }

    fn open_read_only(path: &Path) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_NOFOLLOW | OPEN_CLOEXEC)
            .open(path)
    }

    fn validate_private_directory(metadata: &std::fs::Metadata, label: &str) -> io::Result<()> {
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != current_uid()
            || metadata.mode() & 0o077 != 0
        {
            return Err(permission_denied(label));
        }
        Ok(())
    }

    /// Name the failed property so an operator can tell a symlinked launcher
    /// from a hard-linked or group-writable install (nvnkx.148/.172). The
    /// image is still cloned to a private inode and hashed before use, but a
    /// source with extra links or a writable mode is refused, unchanged.
    fn source_image_defect(metadata: &std::fs::Metadata, user: u32) -> Option<String> {
        if metadata.file_type().is_symlink() {
            Some("it is a symbolic link; launch the resolved executable path".into())
        } else if !metadata.is_file() {
            Some("it is not a regular file".into())
        } else if !source_owner_is_trusted(metadata.uid(), user) {
            Some(format!(
                "it is owned by uid {}, not the current user or root",
                metadata.uid()
            ))
        } else if metadata.nlink() != 1 {
            Some(format!(
                "it has {} hard links (exactly one is required)",
                metadata.nlink()
            ))
        } else if metadata.mode() & 0o022 != 0 {
            Some("it is group or other writable".into())
        } else if metadata.mode() & 0o111 == 0 {
            Some("it is not executable".into())
        } else {
            None
        }
    }

    fn validate_source_image(metadata: &std::fs::Metadata) -> io::Result<()> {
        match source_image_defect(metadata, current_uid()) {
            None => Ok(()),
            Some(defect) => Err(permission_denied(format!(
                "worker source is not a stable private executable: {defect}"
            ))),
        }
    }

    fn source_owner_is_trusted(owner: u32, user: u32) -> bool {
        owner == user || owner == 0
    }

    fn validate_published_image(metadata: &std::fs::Metadata) -> io::Result<()> {
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != current_uid()
            || metadata.nlink() != 1
            || metadata.mode() & 0o777 != 0o500
        {
            return Err(permission_denied(
                "published worker image is not a private one-link executable",
            ));
        }
        Ok(())
    }

    fn validate_publication_lease(file: &std::fs::File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != current_uid()
            || metadata.nlink() != 1
            || metadata.mode() & 0o7777 != 0o600
            || !descriptor_has_close_on_exec(file.as_raw_fd())?
        {
            return Err(permission_denied(
                "publication lease is not a private one-link close-on-exec file",
            ));
        }
        ensure_no_extended_acl(file, "publication lease")
    }

    #[repr(C)]
    struct DarwinAcl {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct DarwinAclEntry {
        _private: [u8; 0],
    }

    fn extended_acl_present_from_first_entry(result: c_int, errno: c_int) -> io::Result<bool> {
        match (result, errno) {
            (0, _) => Ok(true),
            (-1, INVALID_ARGUMENT_ERRNO) => Ok(false),
            _ => Err(io::Error::from_raw_os_error(errno)),
        }
    }

    #[allow(unsafe_code)]
    fn ensure_no_extended_acl(file: &std::fs::File, label: &str) -> io::Result<()> {
        unsafe extern "C" {
            fn acl_get_fd_np(descriptor: c_int, acl_type: c_int) -> *mut DarwinAcl;
            fn acl_get_entry(
                acl: *mut DarwinAcl,
                entry_id: c_int,
                entry: *mut *mut DarwinAclEntry,
            ) -> c_int;
            fn acl_free(object: *mut c_void) -> c_int;
            fn __error() -> *mut c_int;
        }

        // SAFETY: `file` owns a live descriptor and the requested ACL type is the Darwin extended ACL.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(NO_ENTRY_ERRNO) {
                Ok(())
            } else {
                Err(error)
            };
        }

        let mut entry = std::ptr::null_mut();
        // SAFETY: `__error` returns this thread's live errno storage; `acl` remains owned until freed.
        unsafe { *__error() = 0 };
        // SAFETY: `acl` is live and `entry` points to valid writable storage for the borrowed result.
        let result = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) };
        // SAFETY: the thread-local errno pointer remains valid for this read.
        let errno = unsafe { *__error() };
        // SAFETY: `acl_get_fd_np` returned this allocation, which is released exactly once here.
        let free_result = unsafe { acl_free(acl.cast::<c_void>()) };
        if free_result != 0 {
            return Err(io::Error::last_os_error());
        }
        if extended_acl_present_from_first_entry(result, errno)? {
            Err(permission_denied(format!(
                "{label} has extended ACL entries"
            )))
        } else {
            Ok(())
        }
    }

    fn ensure_same_identity(
        expected: &std::fs::Metadata,
        actual: &std::fs::Metadata,
        message: &'static str,
    ) -> io::Result<()> {
        if expected.dev() != actual.dev() || expected.ino() != actual.ino() {
            return Err(permission_denied(message));
        }
        Ok(())
    }

    fn ensure_stable_metadata(
        expected: &std::fs::Metadata,
        actual: &std::fs::Metadata,
        message: &'static str,
    ) -> io::Result<()> {
        ensure_same_identity(expected, actual, message)?;
        if expected.len() != actual.len()
            || expected.mtime() != actual.mtime()
            || expected.mtime_nsec() != actual.mtime_nsec()
            || expected.ctime() != actual.ctime()
            || expected.ctime_nsec() != actual.ctime_nsec()
        {
            return Err(permission_denied(message));
        }
        Ok(())
    }

    fn ensure_stable_source_metadata(
        expected: &std::fs::Metadata,
        actual: &std::fs::Metadata,
        message: &'static str,
    ) -> io::Result<()> {
        ensure_stable_metadata(expected, actual, message)?;
        if expected.uid() != actual.uid()
            || expected.gid() != actual.gid()
            || expected.mode() != actual.mode()
            || expected.nlink() != actual.nlink()
        {
            return Err(permission_denied(message));
        }
        Ok(())
    }

    #[allow(unsafe_code)]
    fn clone_or_copy_and_open_file_at(
        source: &std::fs::File,
        directory: &std::fs::File,
        name: &OsStr,
    ) -> io::Result<std::fs::File> {
        const CLONE_NOOWNERCOPY: u32 = 0x0002;
        unsafe extern "C" {
            fn fclonefileat(
                source_descriptor: c_int,
                destination_directory: c_int,
                destination_name: *const c_char,
                flags: u32,
            ) -> c_int;
        }

        let destination_name = CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "clone name contains NUL"))?;
        // SAFETY: both descriptors remain live for the synchronous syscall and `name` is a
        // NUL-terminated single component. fclonefileat atomically creates a distinct destination
        // inode or creates nothing; CLONE_NOOWNERCOPY binds its owner to the current user.
        let clone_result = unsafe {
            fclonefileat(
                source.as_raw_fd(),
                directory.as_raw_fd(),
                destination_name.as_ptr(),
                CLONE_NOOWNERCOPY,
            )
        };
        if clone_result != 0 {
            let clone_error = io::Error::last_os_error();
            if !matches!(
                clone_error.raw_os_error(),
                Some(libc::EXDEV) | Some(libc::ENOTSUP)
            ) {
                return Err(clone_error);
            }
            let mut image = open_at(
                directory,
                name,
                OPEN_READ_WRITE | OPEN_CREATE | OPEN_EXCLUSIVE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0o600,
            )?;
            let copy_result = copy_file_positionally(source, &mut image);
            if let Err(copy_error) = copy_result {
                return match unlink_at(directory, name, 0) {
                    Ok(()) => Err(copy_error),
                    Err(cleanup_error) => Err(io::Error::new(
                        cleanup_error.kind(),
                        format!(
                            "worker image copy failed: {copy_error}; cleanup failed: {cleanup_error}"
                        ),
                    )),
                };
            }
            return Ok(image);
        }
        let opened_clone = (|| {
            // APFS preserves source mode, including the retained source's 0500.
            // Clones need no content writes; ownership permits later fchmod/fsync
            // through this read-only descriptor without ever widening image mode.
            let pinned = open_at(
                directory,
                name,
                OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0,
            )?;
            let metadata = pinned.metadata()?;
            let source_metadata = source.metadata()?;
            if !metadata.is_file()
                || metadata.uid() != current_uid()
                || metadata.nlink() != 1
                || (metadata.dev(), metadata.ino())
                    == (source_metadata.dev(), source_metadata.ino())
            {
                return Err(permission_denied(
                    "cloned image was not a distinct private inode",
                ));
            }
            ensure_no_extended_acl(&pinned, "cloned worker image")?;
            Ok(pinned)
        })();
        match opened_clone {
            Ok(image) => Ok(image),
            Err(open_error) => match unlink_at(directory, name, 0) {
                Ok(()) => Err(open_error),
                Err(cleanup_error) => Err(io::Error::new(
                    cleanup_error.kind(),
                    format!(
                        "cloned worker image could not be opened: {open_error}; cleanup failed: {cleanup_error}"
                    ),
                )),
            },
        }
    }

    fn copy_file_positionally(source: &std::fs::File, image: &mut std::fs::File) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let mut offset = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = source.read_at(&mut buffer, offset)?;
            if read == 0 {
                return Ok(());
            }
            image.write_all(&buffer[..read])?;
            offset = offset
                .checked_add(read as u64)
                .ok_or_else(|| io::Error::other("worker image copy offset exhausted"))?;
        }
    }

    #[allow(unsafe_code)]
    fn descriptor_is_read_only(descriptor: RawFd) -> io::Result<bool> {
        // SAFETY: F_GETFL observes flags of a retained live descriptor.
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(flags & libc::O_ACCMODE == libc::O_RDONLY)
    }

    const SOURCE_DIGEST_CACHE_NAME: &str = "source-digest-v1.json";
    const MAX_SOURCE_DIGEST_RECORD_BYTES: usize = 4096;
    const MAX_SOURCE_DIGEST_PATH_BYTES: usize = 16 * 1024;

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SourceDigestRecord {
        version: u8,
        path_hash: [u8; 32],
        source: FileIdentity,
    }

    fn source_path_hash(path: &Path) -> Option<[u8; 32]> {
        let bytes = path.as_os_str().as_bytes();
        (bytes.len() <= MAX_SOURCE_DIGEST_PATH_BYTES).then(|| Sha256::digest(bytes).into())
    }

    fn read_source_digest_record(file: &mut std::fs::File) -> io::Result<SourceDigestRecord> {
        validate_publication_lease(file)?;
        let before = file.metadata()?;
        if before.len() > MAX_SOURCE_DIGEST_RECORD_BYTES as u64 {
            return Err(io::Error::other("digest cache exceeds bound"));
        }
        let mut bytes = Vec::new();
        (&mut *file)
            .take(MAX_SOURCE_DIGEST_RECORD_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_SOURCE_DIGEST_RECORD_BYTES {
            return Err(io::Error::other("digest cache exceeds bound"));
        }
        validate_publication_lease(file)?;
        ensure_stable_metadata(&before, &file.metadata()?, "digest cache changed")?;
        let record: SourceDigestRecord =
            serde_json::from_slice(&bytes).map_err(|_| io::Error::other("invalid digest cache"))?;
        if record.version != 1 {
            return Err(io::Error::other("unsupported digest cache"));
        }
        Ok(record)
    }

    /// Caller holds RootPublicationLock on this exact validated private root.
    /// All failures are misses; no permissions are repaired or authority minted.
    fn read_source_digest_expectation(
        root: &std::fs::File,
        path: &Path,
        source: &std::fs::Metadata,
    ) -> Option<[u8; 32]> {
        let path_hash = source_path_hash(path)?;
        let mut file = open_at(
            root,
            OsStr::new(SOURCE_DIGEST_CACHE_NAME),
            OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC | libc::O_NONBLOCK,
            0,
        )
        .ok()?;
        let record = read_source_digest_record(&mut file).ok()?;
        (record.path_hash == path_hash && record.source.matches_metadata(source))
            .then_some(record.source.sha256)
    }

    fn write_source_digest_expectation(
        root: &std::fs::File,
        path: &Path,
        source: &std::fs::Metadata,
        digest: [u8; 32],
    ) -> io::Result<()> {
        let Some(path_hash) = source_path_hash(path) else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(&SourceDigestRecord {
            version: 1,
            path_hash,
            source: FileIdentity::from_metadata_and_digest(source, digest),
        })
        .map_err(|_| io::Error::other("digest cache encoding failed"))?;
        if bytes.len() > MAX_SOURCE_DIGEST_RECORD_BYTES {
            return Err(io::Error::other("digest cache exceeds bound"));
        }
        let name = OsStr::new(SOURCE_DIGEST_CACHE_NAME);
        let flags = OPEN_READ_WRITE | OPEN_NOFOLLOW | OPEN_CLOEXEC | libc::O_NONBLOCK;
        let (mut file, created) = match open_at(root, name, flags, 0) {
            Ok(file) => (file, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (
                open_at(root, name, flags | OPEN_CREATE | OPEN_EXCLUSIVE, 0o600)?,
                true,
            ),
            Err(error) => return Err(error),
        };
        validate_publication_lease(&file)?;
        if !created {
            // Malformed, oversized and future records stay untouched, as do
            // insecure files. A cache miss must never become permission repair.
            read_source_digest_record(&mut file)?;
        }
        let current = open_at(
            root,
            name,
            OPEN_READ_ONLY | OPEN_NOFOLLOW | OPEN_CLOEXEC | libc::O_NONBLOCK,
            0,
        )?;
        validate_publication_lease(&current)?;
        ensure_same_identity(
            &file.metadata()?,
            &current.metadata()?,
            "digest cache path changed",
        )?;
        // The existing root lock serializes readers and writers. A crash during
        // this bounded update leaves an ignored hint, never admitted state.
        file.set_len(0)?;
        file.seek(std::io::SeekFrom::Start(0))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        validate_publication_lease(&file)?;
        root.sync_all()
    }

    fn hash_file(file: &mut std::fs::File) -> io::Result<[u8; 32]> {
        file.seek(std::io::SeekFrom::Start(0))?;
        let mut digest = Sha256::new();
        // The macOS cold-start experiment found no measurable improvement from
        // a larger buffer; keep reads bounded without changing the byte proof.
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        Ok(digest.finalize().into())
    }

    fn permission_denied(message: impl Into<String>) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, message.into())
    }

    #[allow(unsafe_code)]
    fn current_uid() -> u32 {
        unsafe extern "C" {
            fn getuid() -> u32;
        }
        // SAFETY: `getuid` takes no arguments and has no failure mode.
        unsafe { getuid() }
    }

    #[allow(unsafe_code)]
    fn descriptor_has_close_on_exec(descriptor: RawFd) -> io::Result<bool> {
        unsafe extern "C" {
            fn fcntl(descriptor: i32, command: i32, ...) -> i32;
        }
        // SAFETY: `descriptor` is owned by a live `File`; `F_GETFD` takes no variadic argument.
        let flags = unsafe { fcntl(descriptor, FCNTL_GET_DESCRIPTOR_FLAGS) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(flags & FILE_DESCRIPTOR_CLOEXEC != 0)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

        #[test]
        fn root_publication_lock_waits_for_a_released_holder() {
            let dir = std::env::temp_dir().join(format!(
                "mini-agent-root-lock-wait-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let holder = open_directory(&dir).unwrap();
            let waiter = open_directory(&dir).unwrap();
            lock_exclusive_nonblocking(&holder).unwrap();
            let release = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                unlock_file(&holder).unwrap();
                holder
            });
            let lock = RootPublicationLock::acquire_until(
                &waiter,
                Instant::now() + Duration::from_secs(5),
            )
            .expect("lock is acquired once the holder releases it");
            drop(lock);
            drop(release.join().unwrap());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn root_publication_lock_times_out_when_held() {
            let dir = std::env::temp_dir().join(format!(
                "mini-agent-root-lock-timeout-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let holder = open_directory(&dir).unwrap();
            let waiter = open_directory(&dir).unwrap();
            lock_exclusive_nonblocking(&holder).unwrap();
            let error = RootPublicationLock::acquire_until(
                &waiter,
                Instant::now() + Duration::from_millis(50),
            )
            .err()
            .expect("a held lock times out");
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert!(error.to_string().contains("remained busy"), "{error}");
            drop(holder);
            let _ = std::fs::remove_dir_all(&dir);
        }

        struct TestRoot {
            path: PathBuf,
        }

        impl TestRoot {
            fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "mini-agent-a25-one-time-image-test-{}",
                    uuid::Uuid::new_v4()
                ));
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700).create(&path).unwrap();
                Self { path }
            }

            fn source(&self, name: &str, bytes: &[u8]) -> PathBuf {
                let path = self.path.join(name);
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o700)
                    .open(&path)
                    .unwrap();
                file.write_all(bytes).unwrap();
                file.sync_all().unwrap();
                path
            }
        }

        impl Drop for TestRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }

        fn cached_image(source: &Path, root: &TestRoot) -> OneTimeWorkerImage {
            OneTimeWorkerImage::prepare_from_cached_and_start_retaining(
                source,
                &root.path,
                false,
                |_| Ok(()),
            )
            .unwrap()
            .0
        }

        #[test]
        fn source_digest_cache_survives_independent_open_with_fresh_image_and_ready_proof() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"cacheable worker bytes");
            let mut first = cached_image(&source, &root);
            assert_eq!(
                first.proof.source_digest_evidence,
                SourceDigestEvidence::IndependentRead
            );
            let digest = first.proof.image.sha256;
            let inode = first.proof.image.inode;
            first.unlink_after_exec().unwrap();
            first.retire_after_reap().unwrap();
            drop(first);
            let record_path = root.path.join(SOURCE_DIGEST_CACHE_NAME);
            let record_bytes = std::fs::read(&record_path).unwrap();
            // No cache object or descriptor survives into this separate open.
            let mut second = cached_image(&source, &root);
            assert_eq!(
                second.proof.source_digest_evidence,
                SourceDigestEvidence::PersistentExpectation
            );
            assert_eq!(second.proof.image.sha256, digest);
            assert_ne!(second.proof.image.inode, inode);
            assert_ne!(second.proof.image.inode, second.proof.source.inode);
            second.unlink_after_exec().unwrap();
            second.retire_after_reap().unwrap();
            assert_eq!(std::fs::read(&record_path).unwrap(), record_bytes);
            assert_eq!(
                std::fs::metadata(record_path).unwrap().mode() & 0o7777,
                0o600
            );
        }

        #[test]
        fn source_digest_cache_malformed_records_miss_without_repair() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"current bytes");
            let key = source_path_hash(&source).unwrap();
            let record = SourceDigestRecord {
                version: 1,
                path_hash: key,
                source: FileIdentity::from_metadata_and_digest(
                    &std::fs::metadata(&source).unwrap(),
                    Sha256::digest(b"current bytes").into(),
                ),
            };
            let value = serde_json::to_value(&record).unwrap();
            let mut future = value.clone();
            future["version"] = serde_json::json!(2);
            let mut wrong = value.clone();
            wrong["source"]["sha256"] = serde_json::json!("not-a-digest");
            let mut extra = value;
            extra["available"] = serde_json::json!(true);
            let invalid = [
                b"{".to_vec(),
                vec![b' '; MAX_SOURCE_DIGEST_RECORD_BYTES + 1],
                serde_json::to_vec(&future).unwrap(),
                serde_json::to_vec(&wrong).unwrap(),
                serde_json::to_vec(&extra).unwrap(),
            ];
            let path = root.path.join(SOURCE_DIGEST_CACHE_NAME);
            for bytes in invalid {
                std::fs::write(&path, &bytes).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
                let image = cached_image(&source, &root);
                assert_eq!(
                    image.proof.source_digest_evidence,
                    SourceDigestEvidence::IndependentRead
                );
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
            }
            let too_long = PathBuf::from("x".repeat(MAX_SOURCE_DIGEST_PATH_BYTES + 1));
            assert!(source_path_hash(&too_long).is_none());
        }

        #[test]
        fn source_digest_cache_insecure_entries_miss_without_mutation() {
            use std::os::unix::fs::symlink;
            let root = TestRoot::new();
            let source = root.source("source-worker", b"trusted bytes");
            let initial = cached_image(&source, &root);
            drop(initial);
            let cache = root.path.join(SOURCE_DIGEST_CACHE_NAME);
            let bytes = std::fs::read(&cache).unwrap();
            std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o666)).unwrap();
            let image = cached_image(&source, &root);
            assert_eq!(
                image.proof.source_digest_evidence,
                SourceDigestEvidence::IndependentRead
            );
            assert_eq!(std::fs::metadata(&cache).unwrap().mode() & 0o7777, 0o666);
            assert_eq!(std::fs::read(&cache).unwrap(), bytes);
            drop(image);
            std::fs::remove_file(&cache).unwrap();
            let external = root.path.join("other-private-record");
            std::fs::write(&external, &bytes).unwrap();
            std::fs::set_permissions(&external, std::fs::Permissions::from_mode(0o600)).unwrap();
            symlink(&external, &cache).unwrap();
            let image = cached_image(&source, &root);
            assert_eq!(
                image.proof.source_digest_evidence,
                SourceDigestEvidence::IndependentRead
            );
            assert!(
                std::fs::symlink_metadata(&cache)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&external).unwrap(), bytes);
            drop(image);
            std::fs::remove_file(&cache).unwrap();
            std::fs::hard_link(&external, &cache).unwrap();
            let image = cached_image(&source, &root);
            assert_eq!(
                image.proof.source_digest_evidence,
                SourceDigestEvidence::IndependentRead
            );
            assert_eq!(std::fs::read(&external).unwrap(), bytes);
            assert_eq!(std::fs::metadata(&external).unwrap().nlink(), 2);
        }

        #[test]
        fn source_digest_cache_forged_metadata_rejects_before_guardian_and_updates_miss() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"original bytes");
            let image = cached_image(&source, &root);
            let old_digest = image.proof.image.sha256;
            drop(image);
            std::fs::write(&source, b"modified bytes").unwrap();
            let cache = root.path.join(SOURCE_DIGEST_CACHE_NAME);
            let current = std::fs::metadata(&source).unwrap();
            assert_eq!(current.len(), b"original bytes".len() as u64);
            // Make the complete key match the changed file, but retain the old
            // digest. Metadata must not authorize this newly cloned image.
            let forged = serde_json::to_vec(&SourceDigestRecord {
                version: 1,
                path_hash: source_path_hash(&source).unwrap(),
                source: FileIdentity::from_metadata_and_digest(&current, old_digest),
            })
            .unwrap();
            std::fs::write(&cache, &forged).unwrap();
            let called = std::cell::Cell::new(false);
            let error = OneTimeWorkerImage::prepare_from_cached_and_start_retaining(
                &source,
                &root.path,
                false,
                |_| {
                    called.set(true);
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.to_string().contains("did not match its source"));
            assert!(!called.get());
            assert_eq!(std::fs::read(&cache).unwrap(), forged);
            assert!(
                directory_entry_names(&open_directory(&root.path).unwrap())
                    .unwrap()
                    .iter()
                    .all(|name| !name.starts_with(ONE_TIME_DIRECTORY_PREFIX.as_bytes()))
            );
            // A valid old key is an ordinary miss, so source reading refreshes
            // it instead of trusting a stale executable path/identity.
            let mut stale: SourceDigestRecord = serde_json::from_slice(&forged).unwrap();
            stale.source.inode ^= 1;
            std::fs::write(&cache, serde_json::to_vec(&stale).unwrap()).unwrap();
            let image = cached_image(&source, &root);
            assert_eq!(
                image.proof.source_digest_evidence,
                SourceDigestEvidence::IndependentRead
            );
            assert_ne!(image.proof.image.sha256, old_digest);
            drop(image);
            assert_eq!(
                cached_image(&source, &root).proof.source_digest_evidence,
                SourceDigestEvidence::PersistentExpectation
            );
        }

        fn retained_fixture(root: &TestRoot, source: &Path) -> RetainedWorkerSource {
            let (mut image, ()) = OneTimeWorkerImage::prepare_from_and_start_retaining(
                source,
                &root.path,
                true,
                |_| Ok(()),
            )
            .unwrap();
            image.unlink_after_exec().unwrap();
            let retained = image
                .retained_candidate
                .take()
                .expect("bounded proven candidate");
            image.retire_after_reap().unwrap();
            retained
        }

        #[test]
        fn retained_image86_is_anonymous_read_only_and_survives_original_changes() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"original worker bytes");
            let original = std::fs::metadata(&source).unwrap();
            let retained = retained_fixture(&root, &source);
            assert_eq!(retained.selection(), source);
            let metadata = retained.validate().unwrap();
            assert_eq!(metadata.nlink(), 0);
            assert_ne!(metadata.ino(), original.ino());
            assert!(descriptor_is_read_only(retained.file.as_raw_fd()).unwrap());
            assert!(descriptor_has_close_on_exec(retained.file.as_raw_fd()).unwrap());
            assert_eq!(metadata.mode() & 0o7777, 0o500);

            std::fs::write(&source, b"modified worker bytes").unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(original.modified().unwrap()))
                .unwrap();
            assert_eq!(std::fs::metadata(&source).unwrap().len(), original.len());
            assert_eq!(
                std::fs::metadata(&source).unwrap().modified().unwrap(),
                original.modified().unwrap()
            );
            let mut identities = std::collections::HashSet::new();
            for generation in 0..3 {
                if generation == 1 {
                    std::fs::rename(&source, root.path.join("replaced-source")).unwrap();
                    root.source("source-worker", b"different new version");
                } else if generation == 2 {
                    std::fs::remove_file(&source).unwrap();
                }
                let (mut image, ()) = OneTimeWorkerImage::prepare_from_retained_and_start(
                    &retained,
                    &root.path,
                    |_| Ok(()),
                )
                .unwrap();
                assert!(identities.insert(image.proof.image.inode));
                assert_ne!(image.proof.image.inode, metadata.ino());
                assert_eq!(image.proof.source.sha256, retained.digest());
                assert_eq!(image.proof.image.sha256, retained.digest());
                assert_eq!(
                    std::fs::read(image.image_path()).unwrap(),
                    b"original worker bytes"
                );
                image.unlink_after_exec().unwrap();
                assert!(
                    image.retained_candidate.is_none(),
                    "warm generations do not grow the cache"
                );
                image.retire_after_reap().unwrap();
                retained.validate().unwrap();
            }
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
        }

        #[test]
        fn retained_image86_rejects_changed_descriptor_identity_flags_and_mode() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut retained = retained_fixture(&root, &source);
            let original = retained.file.try_clone().unwrap();
            retained.file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&source)
                .unwrap();
            assert_eq!(
                retained.validate().unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            retained.file = original;
            retained
                .file
                .set_permissions(std::fs::Permissions::from_mode(0o700))
                .unwrap();
            assert_eq!(
                retained.validate().unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let result = OneTimeWorkerImage::prepare_from_retained_and_start(
                &retained,
                &root.path,
                |_| -> io::Result<()> { panic!("invalid source must never execute") },
            );
            assert!(result.is_err());
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
        }

        #[test]
        fn retained_image86_refuses_linked_or_oversized_sources() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o500)).unwrap();
            let file = open_read_only(&source).unwrap();
            let identity =
                FileIdentity::from_metadata_and_digest(&file.metadata().unwrap(), [0; 32]);
            let linked = RetainedWorkerSource {
                selection: source.clone(),
                file,
                identity,
            };
            assert_eq!(
                linked.validate().unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let large = root.source("oversized-worker", b"");
            std::fs::OpenOptions::new()
                .write(true)
                .open(&large)
                .unwrap()
                .set_len(MAX_RETAINED_IMAGE_BYTES + 1)
                .unwrap();
            std::fs::set_permissions(&large, std::fs::Permissions::from_mode(0o500)).unwrap();
            let file = open_read_only(&large).unwrap();
            std::fs::remove_file(&large).unwrap();
            let identity =
                FileIdentity::from_metadata_and_digest(&file.metadata().unwrap(), [0; 32]);
            let oversized = RetainedWorkerSource {
                selection: large,
                file,
                identity,
            };
            assert_eq!(
                oversized.validate().unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }

        #[test]
        #[allow(unsafe_code)]
        fn retained_image86_rejects_identical_anonymous_descriptor_without_cloexec() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut retained = retained_fixture(&root, &source);
            // SAFETY: dup borrows a live fixture descriptor. On success, the new
            // descriptor is adopted exactly once and File Drop owns its cleanup.
            let duplicate = unsafe { libc::dup(retained.file.as_raw_fd()) };
            assert!(duplicate >= 0);
            // SAFETY: duplicate is the newly owned valid descriptor from dup above.
            retained.file = unsafe { std::fs::File::from_raw_fd(duplicate) };
            assert!(!descriptor_has_close_on_exec(retained.file.as_raw_fd()).unwrap());
            assert!(descriptor_is_read_only(retained.file.as_raw_fd()).unwrap());
            assert_eq!(
                retained.validate().unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let result = OneTimeWorkerImage::prepare_from_retained_and_start(
                &retained,
                &root.path,
                |_| -> io::Result<()> { panic!("inheritable source must never execute") },
            );
            assert!(result.is_err());
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
        }

        #[test]
        fn retained_image86_concurrent_generations_and_fallback_have_independent_offsets() {
            use std::io::Seek;
            let root = TestRoot::new();
            let payload = (0..170_000).map(|i| (i % 251) as u8).collect::<Vec<_>>();
            let source = root.source("source-worker", &payload);
            let retained = retained_fixture(&root, &source);
            std::fs::remove_file(&source).unwrap();
            let mut shared_offset = retained.file.try_clone().unwrap();
            shared_offset.seek(std::io::SeekFrom::Start(97)).unwrap();
            let results = std::thread::scope(|scope| {
                let handles = (0..3)
                    .map(|index| {
                        let root = &root;
                        let retained = &retained;
                        scope.spawn(move || -> io::Result<_> {
                            let path = root.path.join(format!("copy-{index}"));
                            let mut copy = std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&path)?;
                            copy_file_positionally(&retained.file.try_clone()?, &mut copy)?;
                            let publication_root = root.path.join(format!("publication-{index}"));
                            std::fs::DirBuilder::new()
                                .mode(0o700)
                                .create(&publication_root)?;
                            let (image, ()) = OneTimeWorkerImage::prepare_from_retained_and_start(
                                retained,
                                &publication_root,
                                |_| Ok(()),
                            )?;
                            Ok((image, path, publication_root))
                        })
                    })
                    .collect::<Vec<_>>();
                // Hold every completed publication until all three writers retire;
                // no barrier can strand another thread when an operation fails.
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let mut identities = std::collections::HashSet::new();
            for result in results {
                let (mut image, path, publication_root) = result.unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), payload);
                assert_eq!(std::fs::read(image.image_path()).unwrap(), payload);
                assert!(identities.insert(image.proof.image.inode));
                image.unlink_after_exec().unwrap();
                image.retire_after_reap().unwrap();
                std::fs::remove_file(path).unwrap();
                std::fs::remove_dir(publication_root).unwrap();
            }
            assert_eq!(shared_offset.stream_position().unwrap(), 97);
            assert_eq!(identities.len(), 3);
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 0);
        }

        #[test]
        fn retained_image86_rejects_tampering_before_guardian_start() {
            for stage in [
                PreparationFaultStage::Reopened,
                PreparationFaultStage::Hashed,
            ] {
                let root = TestRoot::new();
                let source = root.source("source-worker", b"worker");
                let result = OneTimeWorkerImage::prepare_from_with_fault_and_start(
                    &source,
                    &root.path,
                    |observed, image| {
                        if observed == stage {
                            std::fs::set_permissions(
                                image,
                                std::fs::Permissions::from_mode(0o700),
                            )?;
                            std::fs::write(image, b"tamper")?;
                            std::fs::set_permissions(
                                image,
                                std::fs::Permissions::from_mode(0o500),
                            )?;
                        }
                        Ok(())
                    },
                    |_| -> io::Result<()> {
                        panic!("unproven changed image must never start the guardian")
                    },
                );
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
            }
        }

        fn cdhash_array(hashes: &[Vec<u8>]) -> CFArray<CFData> {
            let values = hashes
                .iter()
                .map(|hash| CFData::from_buffer(hash))
                .collect::<Vec<_>>();
            CFArray::from_CFTypes(&values)
        }

        #[allow(unsafe_code)]
        fn parse_test_cdhash_value<T: TCFType>(value: &T) -> io::Result<Vec<Vec<u8>>> {
            // SAFETY: every test passes a live CoreFoundation object for the duration of the call.
            unsafe { parse_cdhash_array(value.as_CFTypeRef()) }
        }

        #[test]
        fn code_identity_cdhash_parser_rejects_wrong_outer_type() {
            let wrong_type = CFString::new("not an array");

            let error = parse_test_cdhash_value(&wrong_type).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_cdhash_parser_rejects_wrong_element_type() {
            let value = CFString::new("not data");
            let wrong_elements = CFArray::from_CFTypes(&[value]);

            let error = parse_test_cdhash_value(&wrong_elements).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_cdhash_parser_rejects_empty_short_and_long_hashes() {
            for hashes in [vec![], vec![vec![0x11; 19]], vec![vec![0x22; 21]]] {
                let array = cdhash_array(&hashes);
                let error = parse_test_cdhash_value(&array).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            }
        }

        #[test]
        fn code_identity_cdhash_parser_rejects_excessive_count() {
            let hashes = (0..=MAX_CODE_IDENTITY_HASHES)
                .map(|index| vec![index as u8; CDHASH_LENGTH])
                .collect::<Vec<_>>();
            let array = cdhash_array(&hashes);

            let error = parse_test_cdhash_value(&array).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_cdhash_parser_rejects_duplicates() {
            let duplicate = vec![0x33; CDHASH_LENGTH];
            let array = cdhash_array(&[duplicate.clone(), duplicate]);

            let error = parse_test_cdhash_value(&array).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_cdhash_requirement_accepts_bounded_multi_hash_or() {
            let higher = vec![0xab; CDHASH_LENGTH];
            let lower = vec![0x01; CDHASH_LENGTH];
            let array = cdhash_array(&[higher, lower]);
            let parsed = parse_test_cdhash_value(&array).unwrap();

            let requirement = exact_cdhash_requirement(&parsed).unwrap();

            assert_eq!(
                requirement,
                format!(
                    "cdhash H\"{}\" or cdhash H\"{}\"",
                    "01".repeat(CDHASH_LENGTH),
                    "ab".repeat(CDHASH_LENGTH)
                )
            );
            assert!(requirement.len() <= MAX_CODE_IDENTITY_REQUIREMENT_BYTES);
        }

        /// The last byte of the first code page of the image's first architecture. Every byte of
        /// that page is covered by the slice's page hash, unlike the padding between a universal
        /// header and its first slice, which no signature covers.
        fn first_signed_page_byte(bytes: &[u8]) -> usize {
            let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
            let slice_offset = match word(0) {
                FAT_MAGIC => word(16) as usize,
                FAT_MAGIC_64 => u64::from_be_bytes(bytes[16..24].try_into().unwrap()) as usize,
                _ => 0,
            };
            slice_offset + 4_095
        }

        // mini-agent-6ap52: /bin/ls is a universal (x86_64 + arm64e) binary. Signing information
        // reports one slice's CDHash while the strict check covers every slice, so before the
        // identity named every slice's CDHash these real-signature tests failed on every host and
        // were ignored, leaving the tamper test below passing vacuously.
        #[test]
        fn code_identity_matches_a_signed_system_source_and_exact_one_time_copy() {
            let root = TestRoot::new();
            let source = Path::new("/bin/ls");
            let image = OneTimeWorkerImage::prepare_from(source, &root.path).unwrap();

            let source_identity = code_identity_for_path(source).unwrap();
            let image_identity = code_identity_for_path(image.image_path()).unwrap();

            assert_eq!(source_identity, image_identity);
            assert!(
                source_identity.cdhashes.len() >= 2,
                "a universal system binary names one CDHash per slice: {source_identity:?}"
            );
        }

        #[test]
        fn code_identity_rejects_a_tampered_signed_copy() {
            let root = TestRoot::new();
            let source = Path::new("/bin/ls");
            let image = OneTimeWorkerImage::prepare_from(source, &root.path).unwrap();
            let image_path = image.image_path();
            // The rejection below is meaningful only because the untampered copy validates.
            code_identity_for_path(image_path).unwrap();
            let mut bytes = std::fs::read(image_path).unwrap();
            let changed = first_signed_page_byte(&bytes);
            assert!(changed < bytes.len());
            bytes[changed] ^= 1;
            std::fs::set_permissions(image_path, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(image_path, bytes).unwrap();
            std::fs::set_permissions(image_path, std::fs::Permissions::from_mode(0o500)).unwrap();

            let error = code_identity_for_path(image_path).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_rejects_an_unsigned_or_malformed_executable() {
            let root = TestRoot::new();
            let malformed = root.source("unsigned-worker", b"not a signed Mach-O executable");

            let error = code_identity_for_path(&malformed).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn code_identity_distinguishes_different_signed_system_executables() {
            let first = code_identity_for_path(Path::new("/bin/ls")).unwrap();
            let second = code_identity_for_path(Path::new("/bin/sleep")).unwrap();

            assert_ne!(first, second);
        }

        #[test]
        fn code_identity_rejects_an_implausible_universal_header() {
            let root = TestRoot::new();
            let mut header = FAT_MAGIC.to_be_bytes().to_vec();
            header.extend_from_slice(&((MAX_CODE_IDENTITY_ARCHITECTURES as u32) + 1).to_be_bytes());
            header.resize(4_096, 0);
            let image = root.source("oversized-universal", &header);

            let error = code_identity_for_path(&image).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn one_time_worker_image_is_private_unique_exact_and_close_on_exec() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"exact worker image bytes");
            let first = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();
            let second = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();

            assert_ne!(first.image_path(), second.image_path());
            assert_eq!(first.proof().source.sha256, first.proof().image.sha256);
            assert_eq!(first.proof().source.len, first.proof().image.len);
            assert_ne!(first.proof().source.inode, first.proof().image.inode);
            assert!(first.image_descriptor_has_close_on_exec().unwrap());
            assert!(first.directory_descriptor_has_close_on_exec().unwrap());
            assert!(first.root_descriptor_has_close_on_exec().unwrap());
            assert!(
                descriptor_has_close_on_exec(first.lease.as_ref().unwrap().as_raw_fd()).unwrap()
            );
            let mut entries = directory_entry_names(&first.directory).unwrap();
            entries.sort();
            assert_eq!(
                entries,
                vec![
                    ONE_TIME_LEASE_NAME.as_bytes().to_vec(),
                    ONE_TIME_IMAGE_NAME.as_bytes().to_vec(),
                ]
            );
            let lease = first.lease.as_ref().unwrap().metadata().unwrap();
            assert_eq!(lease.mode() & 0o7777, 0o600);
            assert_eq!(lease.nlink(), 1);
            assert_eq!(
                std::fs::read(first.image_path()).unwrap(),
                b"exact worker image bytes"
            );

            let directory = std::fs::symlink_metadata(first.directory_path()).unwrap();
            assert!(directory.is_dir());
            assert_eq!(directory.mode() & 0o777, 0o700);
            assert_eq!(directory.uid(), std::fs::metadata(&source).unwrap().uid());
            let image = std::fs::symlink_metadata(first.image_path()).unwrap();
            assert!(image.is_file());
            assert_eq!(image.nlink(), 1);
            assert_eq!(image.mode() & 0o777, 0o500);
        }

        #[test]
        fn one_time_worker_image_clone_is_exclusive_and_copy_on_write() {
            let root = TestRoot::new();
            let source_path = root.source("source-worker", b"original worker image");
            let source = open_read_only(&source_path).unwrap();
            let directory_path = root.path.join("clone-target");
            create_private_directory(&directory_path).unwrap();
            let directory = open_directory(&directory_path).unwrap();
            let name = OsStr::new("worker-image");

            let clone = clone_or_copy_and_open_file_at(&source, &directory, name).unwrap();
            let duplicate = clone_or_copy_and_open_file_at(&source, &directory, name).unwrap_err();
            assert_eq!(duplicate.kind(), io::ErrorKind::AlreadyExists);

            let clone_path = directory_path.join(name);
            assert!(descriptor_has_close_on_exec(clone.as_raw_fd()).unwrap());
            assert_eq!(
                std::fs::read(&clone_path).unwrap(),
                b"original worker image"
            );
            std::fs::write(&clone_path, b"private mutation").unwrap();
            assert_eq!(
                std::fs::read(&source_path).unwrap(),
                b"original worker image"
            );
        }

        #[test]
        fn one_time_worker_image_rejects_symlink_and_hard_link_sources() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let symlink = root.path.join("source-symlink");
            std::os::unix::fs::symlink(&source, &symlink).unwrap();
            assert!(OneTimeWorkerImage::prepare_from(&symlink, &root.path).is_err());

            let hard_link = root.path.join("source-hard-link");
            std::fs::hard_link(&source, &hard_link).unwrap();
            assert!(OneTimeWorkerImage::prepare_from(&source, &root.path).is_err());
        }

        #[test]
        fn worker_source_defects_name_the_failed_property() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let user = current_uid();
            let meta = |path: &Path| std::fs::symlink_metadata(path).unwrap();
            assert_eq!(source_image_defect(&meta(&source), user), None);

            let link = root.path.join("launcher");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            let defect = source_image_defect(&meta(&link), user).unwrap();
            assert!(defect.contains("symbolic link"), "{defect}");

            let hard = root.path.join("hard");
            std::fs::hard_link(&source, &hard).unwrap();
            let defect = source_image_defect(&meta(&source), user).unwrap();
            assert!(defect.contains("2 hard links"), "{defect}");
            std::fs::remove_file(&hard).unwrap();

            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o770)).unwrap();
            let defect = source_image_defect(&meta(&source), user).unwrap();
            assert!(defect.contains("group or other writable"), "{defect}");
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();

            let unrelated = if user == 1 { 2 } else { 1 };
            let defect = source_image_defect(&meta(&source), unrelated).unwrap();
            assert!(defect.contains("owned by uid"), "{defect}");
        }

        #[test]
        fn unwritable_workspace_directory_falls_back_to_a_private_sentinel() {
            assert!(workspace_directory_unwritable(&permission_denied("ro")));
            assert!(!workspace_directory_unwritable(&io::Error::from(
                io::ErrorKind::AlreadyExists
            )));
            let root = TestRoot::new();
            let missing = root.path.join("absent").join("sentinel");
            let error = create_hosted_sentinel(&missing).unwrap_err();
            assert!(workspace_directory_unwritable(&error), "{error}");
        }

        #[test]
        fn worker_executable_through_a_symlink_resolves_to_the_real_file() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let link = root.path.join("launcher");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            let resolved = link.canonicalize().unwrap();
            assert_eq!(resolved, source.canonicalize().unwrap());
            // The resolved target passes the unchanged source validation.
            assert!(validate_source_image(&std::fs::symlink_metadata(&resolved).unwrap()).is_ok());
            // And the unresolved launcher is still refused by the no-follow check.
            assert!(OneTimeWorkerImage::prepare_from(&link, &root.path).is_err());
        }

        #[test]
        fn one_time_worker_image_rejects_a_symlink_root() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let root_link = root.path.with_extension("symlink");
            std::os::unix::fs::symlink(&root.path, &root_link).unwrap();

            assert!(OneTimeWorkerImage::prepare_from(&source, &root_link).is_err());
            std::fs::remove_file(root_link).unwrap();
        }

        #[test]
        fn one_time_worker_image_accepts_only_user_or_root_owned_sources() {
            let user = current_uid();
            assert!(source_owner_is_trusted(user, user));
            assert!(source_owner_is_trusted(0, user));
            let unrelated = if user == 1 { 2 } else { 1 };
            assert!(!source_owner_is_trusted(unrelated, user));
        }

        #[test]
        fn darwin_openat_contract_is_variadic_and_promotes_mode() {
            let _abi: DarwinOpenAt = one_time_openat;
            let root = TestRoot::new();
            let directory = open_directory(&root.path).unwrap();
            let name = OsStr::new("openat-mode-contract");
            let file = open_at(
                &directory,
                name,
                OPEN_READ_WRITE | OPEN_CREATE | OPEN_EXCLUSIVE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                0o600,
            )
            .unwrap();
            assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
            drop(file);
            unlink_at(&directory, name, 0).unwrap();
        }

        #[test]
        fn source_metadata_contract_rejects_permission_and_link_changes() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let original = std::fs::metadata(&source).unwrap();

            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o500)).unwrap();
            let changed_mode = std::fs::metadata(&source).unwrap();
            assert!(ensure_stable_source_metadata(&original, &changed_mode, "changed").is_err());

            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::hard_link(&source, root.path.join("source-hard-link")).unwrap();
            let changed_links = std::fs::metadata(&source).unwrap();
            assert!(ensure_stable_source_metadata(&original, &changed_links, "changed").is_err());
        }

        #[test]
        fn extended_acl_result_contract_rejects_present_entries() {
            assert!(extended_acl_present_from_first_entry(0, 0).unwrap());
            assert!(!extended_acl_present_from_first_entry(-1, INVALID_ARGUMENT_ERRNO).unwrap());
            assert!(extended_acl_present_from_first_entry(-1, 5).is_err());
        }

        struct StartedPublication<'a> {
            path: PathBuf,
            dropped_before_cleanup: &'a std::cell::Cell<bool>,
        }

        impl Drop for StartedPublication<'_> {
            fn drop(&mut self) {
                self.dropped_before_cleanup.set(self.path.is_file());
            }
        }

        #[test]
        fn partial_publication_faults_clean_owned_image_and_directory() {
            for injected_stage in [
                PreparationFaultStage::Created,
                PreparationFaultStage::Copied,
                PreparationFaultStage::Synced,
                PreparationFaultStage::PermissionsSealed,
                PreparationFaultStage::BeforeReopen,
                PreparationFaultStage::Reopened,
                PreparationFaultStage::Started,
                PreparationFaultStage::Hashed,
                PreparationFaultStage::MetadataValidated,
            ] {
                let root = TestRoot::new();
                let source = root.source("source-worker", b"worker");
                let started = std::cell::Cell::new(false);
                let dropped_before_cleanup = std::cell::Cell::new(false);
                let error = OneTimeWorkerImage::prepare_from_with_fault_and_start(
                    &source,
                    &root.path,
                    |observed_stage, _| {
                        if observed_stage == injected_stage {
                            Err(io::Error::other(format!(
                                "injected fault after {injected_stage:?}"
                            )))
                        } else {
                            Ok(())
                        }
                    },
                    |path| {
                        let metadata = std::fs::metadata(path)?;
                        assert_eq!(metadata.mode() & 0o7777, 0o500);
                        assert_eq!(metadata.nlink(), 1);
                        started.set(true);
                        Ok(StartedPublication {
                            path: path.to_owned(),
                            dropped_before_cleanup: &dropped_before_cleanup,
                        })
                    },
                )
                .err()
                .expect("injected failure must reject publication");

                let after_start = matches!(
                    injected_stage,
                    PreparationFaultStage::Started | PreparationFaultStage::MetadataValidated
                );
                assert_eq!(started.get(), after_start, "{injected_stage:?}");
                assert_eq!(
                    dropped_before_cleanup.get(),
                    after_start,
                    "{injected_stage:?}"
                );
                assert!(error.to_string().contains("injected fault"));
                let entries = std::fs::read_dir(&root.path)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect::<Vec<_>>();
                assert_eq!(
                    entries,
                    vec![OsString::from("source-worker")],
                    "owned publication artifacts remained after {injected_stage:?}"
                );
            }
        }

        fn pending_sleep() -> super::super::PendingGuardian {
            use std::os::unix::process::CommandExt;
            let child = std::process::Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap();
            super::super::PendingGuardian {
                child: Some(child),
                heartbeat: None,
            }
        }

        #[allow(unsafe_code)]
        fn assert_child_reaped(pid: u32) {
            let mut status = 0;
            // SAFETY: observe only the exact test child, without blocking; status is writable.
            let result = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
            assert_eq!(result, -1, "pending child was not reaped");
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }

        #[test]
        fn image_change_after_start_reaps_started_child_and_removes_publication() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let pid = std::cell::Cell::new(0);
            let result = OneTimeWorkerImage::prepare_from_with_fault_and_start(
                &source,
                &root.path,
                |stage, path| {
                    if stage == PreparationFaultStage::Started {
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
                        std::fs::write(path, b"tamper")?;
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500))?;
                    }
                    Ok(())
                },
                |_| {
                    let pending = pending_sleep();
                    pid.set(pending.child.as_ref().unwrap().id());
                    Ok(pending)
                },
            );
            let error = result
                .err()
                .expect("tampered image must fail its byte proof");
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("changed after publication"));
            assert_child_reaped(pid.get());
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
            assert_eq!(std::fs::read(source).unwrap(), b"worker");
        }

        #[test]
        fn verified_image_retains_pending_child_until_pipe_validation() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let error = OneTimeWorkerImage::prepare_from_and_start(&source, &root.path, |_| {
                Err::<(), _>(io::Error::new(
                    io::ErrorKind::NotFound,
                    "injected spawn failure",
                ))
            })
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
            assert_eq!(std::fs::read_dir(&root.path).unwrap().count(), 1);
            let (image, pending) =
                OneTimeWorkerImage::prepare_from_and_start(&source, &root.path, |_| {
                    Ok(pending_sleep())
                })
                .unwrap();
            assert_eq!(image.proof().source.sha256, image.proof().image.sha256);
            let image_path = image.image_path().to_owned();
            let pid = pending.child.as_ref().unwrap().id();
            // A successful proof hands off ownership; a missing protocol pipe then
            // kills and reaps before retiring the proven publication.
            let error = pending
                .into_process(image)
                .expect_err("sleep has no protocol pipes");
            assert!(matches!(
                error,
                super::super::WorkerLaunchError::MissingPipe { pipe: "stdin" }
            ));
            assert_child_reaped(pid);
            assert!(!image_path.exists());
        }

        #[test]
        fn partial_publication_cleanup_preserves_replacement_and_reports_failure() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut replacement_path = None;
            let mut created_inode_path = None;

            let error = OneTimeWorkerImage::prepare_from_with_fault(
                &source,
                &root.path,
                |stage, image_path| {
                    if stage != PreparationFaultStage::Created {
                        return Ok(());
                    }
                    let renamed = image_path.with_file_name("renamed-created-image");
                    std::fs::rename(image_path, &renamed)?;
                    std::fs::write(image_path, b"unowned replacement")?;
                    replacement_path = Some(image_path.to_owned());
                    created_inode_path = Some(renamed);
                    Err(io::Error::other("fault after pathname replacement"))
                },
            )
            .unwrap_err();

            let replacement_path = replacement_path.unwrap();
            let created_inode_path = created_inode_path.unwrap();
            assert!(
                error
                    .to_string()
                    .contains("fault after pathname replacement")
            );
            assert!(error.to_string().contains("cleanup failed"));
            assert!(!created_inode_path.exists());
            assert_eq!(
                std::fs::read(&replacement_path).unwrap(),
                b"unowned replacement"
            );
            assert!(replacement_path.parent().unwrap().is_dir());
        }

        #[test]
        fn before_reopen_fault_keeps_original_vnode_pinned_during_replacement_cleanup() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut replacement_path = None;
            let mut created_inode_path = None;

            let error = OneTimeWorkerImage::prepare_from_with_fault(
                &source,
                &root.path,
                |stage, image_path| {
                    if stage != PreparationFaultStage::BeforeReopen {
                        return Ok(());
                    }
                    let renamed = image_path.with_file_name("created-image-before-reopen");
                    std::fs::rename(image_path, &renamed)?;
                    std::fs::write(image_path, b"replacement-before-reopen")?;
                    replacement_path = Some(image_path.to_owned());
                    created_inode_path = Some(renamed);
                    Err(io::Error::other("fault before read-only reopen"))
                },
            )
            .unwrap_err();

            let replacement_path = replacement_path.unwrap();
            let created_inode_path = created_inode_path.unwrap();
            assert!(error.to_string().contains("fault before read-only reopen"));
            assert!(error.to_string().contains("cleanup failed"));
            assert!(!created_inode_path.exists());
            assert_eq!(
                std::fs::read(&replacement_path).unwrap(),
                b"replacement-before-reopen"
            );
        }

        #[test]
        fn partial_publication_cleanup_rmdirs_only_the_owned_directory_identity() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut replacement_directory = None;
            let mut relocated_owned_directory = None;

            let error = OneTimeWorkerImage::prepare_from_with_fault(
                &source,
                &root.path,
                |stage, image_path| {
                    if stage != PreparationFaultStage::Created {
                        return Ok(());
                    }
                    let directory = image_path.parent().unwrap();
                    let relocated = directory.with_file_name("relocated-created-directory");
                    std::fs::rename(directory, &relocated)?;
                    let mut builder = std::fs::DirBuilder::new();
                    builder.mode(0o700).create(directory)?;
                    std::fs::write(directory.join("replacement-marker"), b"replacement")?;
                    replacement_directory = Some(directory.to_owned());
                    relocated_owned_directory = Some(relocated);
                    Err(io::Error::other("fault after directory replacement"))
                },
            )
            .unwrap_err();

            let replacement_directory = replacement_directory.unwrap();
            let relocated_owned_directory = relocated_owned_directory.unwrap();
            assert!(
                error
                    .to_string()
                    .contains("fault after directory replacement")
            );
            assert!(!error.to_string().contains("cleanup failed"));
            assert!(!relocated_owned_directory.exists());
            assert_eq!(
                std::fs::read(replacement_directory.join("replacement-marker")).unwrap(),
                b"replacement"
            );
        }

        #[test]
        fn one_time_worker_image_unlink_is_identity_bound_and_drop_cleans_up() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut image = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();
            let image_path = image.image_path().to_owned();
            let directory_path = image.directory_path().to_owned();
            image.unlink_after_exec().unwrap();
            assert!(!image_path.exists());
            image.retire_after_reap().unwrap();
            assert!(!directory_path.exists());

            let mut replaced = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();
            let replacement_path = replaced.image_path().to_owned();
            let original_path = replaced.directory_path().join("original-image");
            std::fs::rename(&replacement_path, &original_path).unwrap();
            std::fs::write(&replacement_path, b"replacement").unwrap();
            assert!(replaced.unlink_after_exec().is_err());
            assert_eq!(std::fs::read(&replacement_path).unwrap(), b"replacement");
            drop(replaced);
            assert_eq!(std::fs::read(&replacement_path).unwrap(), b"replacement");
        }

        #[test]
        fn one_time_worker_image_rejects_unlink_when_directory_has_an_extra_entry() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut image = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();
            let extra_path = image.directory_path().join("unexpected");
            std::fs::write(&extra_path, b"unexpected").unwrap();

            assert!(image.unlink_after_exec().is_err());
            assert!(image.image_path().exists());
            assert!(extra_path.exists());
        }

        #[test]
        fn explicit_retirement_propagates_unowned_entry_failure_after_unlink() {
            let root = TestRoot::new();
            let source = root.source("source-worker", b"worker");
            let mut image = OneTimeWorkerImage::prepare_from(&source, &root.path).unwrap();
            let directory = image.directory_path().to_owned();
            image.unlink_after_exec().unwrap();
            std::fs::write(directory.join("unexpected"), b"unexpected").unwrap();

            let error = image.retire_after_reap().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(directory.exists());
            assert_eq!(
                std::fs::read(directory.join("unexpected")).unwrap(),
                b"unexpected"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_major_parser_is_strict_and_allowlist_is_explicit() {
        assert_eq!(parse_macos_major(b"15.7.5\n").unwrap(), 15);
        assert_eq!(parse_macos_major(b"26.5.2\n").unwrap(), 26);
        for invalid in [b"".as_slice(), b"0.1", b"future", b".15"] {
            assert!(parse_macos_major(invalid).is_err(), "accepted {invalid:?}");
        }
        assert_eq!(parse_macos_major(b"27.2.1\n").unwrap(), 27);
        assert_eq!(VALIDATED_MACOS_MAJORS, &[26, 27]);
    }

    #[test]
    fn unavailable_reasons_distinguish_missing_unknown_and_supported_probes() {
        let missing = missing_sandbox_exec_reason();
        assert!(missing.contains("sandbox-exec"));
        assert!(missing.contains("missing or untrusted"));
        assert!(!missing.contains("stable exact worker-image"));

        let failed_version =
            unavailable_reason_from_version_probe(Err("version probe failed".into()));
        assert!(failed_version.contains("major version could not be validated"));
        assert!(failed_version.contains("version probe failed"));

        let unknown = unavailable_reason_from_version_probe(Ok(15));
        assert!(unknown.contains("unvalidated macOS major version 15"));
        assert!(!unknown.contains("stable exact worker-image"));

        let macos_15 = availability_error_for(true, Ok(15)).unwrap();
        assert!(macos_15.contains("unvalidated macOS major version 15"));
        assert_eq!(availability_error_for(true, Ok(26)), None);
        assert!(
            availability_error_for(false, Ok(26))
                .unwrap()
                .contains("sandbox-exec")
        );
    }

    #[test]
    fn publication_root_refuses_shared_private_tmp() {
        let error = publication_root_from(Path::new("/private/tmp/mini-agent-state"))
            .expect_err("shared temporary storage must not host worker images");
        assert!(error.to_string().contains("shared /private/tmp"));
    }

    #[test]
    fn guardian_arguments_are_bounded_and_bound_to_the_exact_profile_image_pair() {
        let image = PathBuf::from(format!(
            "/private/tmp/mini-agent-js-worker-publications-{}/\
             .mini-agent-js-worker-550e8400-e29b-41d4-a716-446655440000/worker-image",
            current_uid()
        ));
        let profile = seatbelt_profile(&image).unwrap();
        let parsed = parse_guardian_arguments(
            std::iter::once(profile.clone().into())
                .chain(std::iter::once(image.clone().into_os_string()))
                .chain(std::iter::once("--".into()))
                .chain(
                    production_worker_args()
                        .iter()
                        .map(std::ffi::OsString::from),
                ),
        )
        .unwrap();
        assert_eq!(parsed.0, std::ffi::OsString::from(profile));
        assert_eq!(parsed.1, image);

        let wrong_profile = parse_guardian_arguments(
            ["(version 1)".into(), parsed.1.into_os_string(), "--".into()].into_iter(),
        )
        .unwrap_err();
        assert_eq!(wrong_profile.kind(), io::ErrorKind::PermissionDenied);

        let unexpected_worker_argument = parse_guardian_arguments(
            [
                seatbelt_profile(&image).unwrap().into(),
                image.into_os_string(),
                "--".into(),
                "unexpected".into(),
            ]
            .into_iter(),
        )
        .unwrap_err();
        assert_eq!(
            unexpected_worker_argument.kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn seatbelt_profile_allows_only_the_dyld_root_directory_lookup() {
        let image = PathBuf::from(format!(
            "/private/tmp/mini-agent-js-worker-publications-{}/\
             .mini-agent-js-worker-550e8400-e29b-41d4-a716-446655440000/worker-image",
            current_uid()
        ));
        let profile = seatbelt_profile(&image).unwrap();

        assert!(profile.contains("(allow file-read-data (literal \"/\"))"));
        assert!(!profile.contains("(subpath \"/\")"));
        assert!(!profile.contains("allow network"));
        // Protocol streams are inherited anonymous pipes; no vnode-type rule
        // may grant opening arbitrary named FIFOs (mini-agent-vvzsy).
        assert!(!profile.contains("vnode-type"));
    }

    /// Regression for mini-agent-vvzsy: under the worker profile, inherited
    /// anonymous pipes keep working while opening a named FIFO is denied.
    #[test]
    fn seatbelt_profile_denies_named_fifos_but_keeps_inherited_pipes() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
        let image = Path::new("/bin/cat");
        if !sandbox_exec.exists() || !image.exists() {
            eprintln!("skipping: sandbox-exec or /bin/cat is unavailable");
            return;
        }
        let profile = seatbelt_profile(image).unwrap();

        // Inherited anonymous pipes (the protocol transport) still work.
        let mut piped = Command::new(sandbox_exec)
            .arg("-p")
            .arg(&profile)
            .arg(image)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        piped.stdin.take().unwrap().write_all(b"protocol").unwrap();
        let output = piped.wait_with_output().unwrap();
        if !output.status.success() {
            eprintln!("skipping: Seatbelt is not usable on this host");
            return;
        }
        assert_eq!(output.stdout, b"protocol");

        let directory =
            std::env::temp_dir().join(format!("mini-agent-worker-fifo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        // Canonical path: a `/var` -> `/private/var` hop would be denied for
        // unrelated reasons and hide the FIFO rule under test.
        let fifo = std::fs::canonicalize(&directory)
            .unwrap()
            .join("named.fifo");
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        #[allow(unsafe_code)]
        // SAFETY: `fifo_c` is a valid NUL-terminated path for this synchronous call.
        let created = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
        assert_eq!(created, 0, "mkfifo failed: {}", io::Error::last_os_error());

        let mut child = Command::new(sandbox_exec)
            .arg("-p")
            .arg(&profile)
            .arg(image)
            .arg(&fifo)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // If the open were permitted, feed the reader so the child completes.
        let writer_fifo = fifo.clone();
        let writer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&writer_fifo)
                {
                    let _ = file.write_all(b"named");
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break child.wait().unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        writer.join().unwrap();
        let mut stdout = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        let _ = std::fs::remove_dir_all(&directory);
        assert!(
            !status.success() && stdout.is_empty(),
            "worker profile allowed opening a named FIFO: status {status:?}, stdout {stdout:?}"
        );
    }

    #[test]
    fn guardian_pre_exec_preserves_the_command_error_channel() {
        let (_heartbeat_parent, heartbeat_guardian) = UnixStream::pair().unwrap();
        let mut command =
            Command::new("/private/tmp/mini-agent-definitely-missing-guardian-executable");
        configure_guardian_spawn(&mut command, heartbeat_guardian.as_raw_fd()).unwrap();

        let error = command
            .spawn()
            .expect_err("a missing guardian executable must report its exact spawn error");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn macos_hosted_lifecycle_marker_is_exact() {
        assert_eq!(HOSTED_LIFECYCLE_MARKER_VALUE, "production-binary-v1");
    }

    #[test]
    fn preflight_tokens_reach_stderr_only_for_opted_in_evidence_collection() {
        use std::ffi::OsStr;

        let token = PreflightStage::Launch.token();
        assert_eq!(preflight_token_stderr_line(token, false), None);
        assert_eq!(preflight_token_stderr_line(token, true), Some(token));

        assert!(!containment_evidence_requested_for(None, None));
        assert!(!containment_evidence_requested_for(
            Some(OsStr::new("other")),
            Some(OsStr::new("0"))
        ));
        assert!(!containment_evidence_requested_for(
            None,
            Some(OsStr::new("true"))
        ));
        assert!(containment_evidence_requested_for(
            Some(OsStr::new(HOSTED_LIFECYCLE_MARKER_VALUE)),
            None
        ));
        assert!(containment_evidence_requested_for(
            None,
            Some(OsStr::new("1"))
        ));
        assert_eq!(CONTAINMENT_EVIDENCE_ENV, "MINI_AGENT_CONTAINMENT_EVIDENCE");
    }

    #[test]
    fn preflight_stage_failures_are_human_sentences_that_keep_the_cause() {
        for stage in PreflightStage::ALL {
            assert!(
                stage
                    .token()
                    .starts_with("MACOS_CONTAINMENT_MATRIX_FAILED=")
            );
            assert!(stage.sentence().starts_with("macOS containment preflight "));
            assert!(!stage.sentence().contains("_FAILED="));
            let error = stage.fail(io::Error::new(io::ErrorKind::TimedOut, "Ready timed out"));
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert_eq!(
                error.to_string(),
                format!("{}: Ready timed out", stage.sentence())
            );
        }
        assert_eq!(
            PreflightStage::Launch.sentence(),
            "macOS containment preflight could not launch the worker (nested sandbox?)"
        );
    }

    #[test]
    fn parent_death_canary_receives_only_exact_inputs_and_resolved_storage_roots() {
        let probes = HostedProbePaths {
            workspace: PathBuf::from("/workspace-sentinel"),
            skill: PathBuf::from("/skill-sentinel"),
            credential: PathBuf::from("/credential-sentinel"),
            root: PathBuf::new(),
            skill_directory: PathBuf::new(),
            credential_directory: PathBuf::new(),
        };
        let paths = crate::paths::AppPaths {
            config_dir: PathBuf::from("/resolved/config"),
            data_dir: PathBuf::from("/resolved/data"),
            local_data_dir: PathBuf::from("/resolved/local-data"),
            state_dir: PathBuf::from("/resolved/state"),
            cache_dir: PathBuf::from("/resolved/cache"),
            credentials_dir: PathBuf::from("/resolved/credentials"),
            project_dir: Some(PathBuf::from("/resolved/project")),
        };
        let mut command = Command::new("/usr/bin/true");
        configure_parent_death_canary_command(&mut command, &probes, &paths);
        let environment = command
            .get_envs()
            .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
            .collect::<std::collections::BTreeMap<_, _>>();

        assert_eq!(environment.len(), 10);
        for (name, expected) in [
            (
                HOSTED_PARENT_DEATH_MARKER,
                Path::new(HOSTED_PARENT_DEATH_MARKER_VALUE),
            ),
            (HOSTED_WORKSPACE_SENTINEL, probes.workspace.as_path()),
            (HOSTED_SKILL_SENTINEL, probes.skill.as_path()),
            (HOSTED_CREDENTIAL_SENTINEL, probes.credential.as_path()),
            ("MINI_AGENT_CONFIG_DIR", paths.config_dir.as_path()),
            ("MINI_AGENT_DATA_DIR", paths.data_dir.as_path()),
            ("MINI_AGENT_LOCAL_DATA_DIR", paths.local_data_dir.as_path()),
            ("MINI_AGENT_STATE_DIR", paths.state_dir.as_path()),
            ("MINI_AGENT_CACHE_DIR", paths.cache_dir.as_path()),
            (
                "MINI_AGENT_CREDENTIALS_DIR",
                paths.credentials_dir.as_path(),
            ),
        ] {
            assert_eq!(
                environment
                    .get(std::ffi::OsStr::new(name))
                    .and_then(Option::as_deref),
                Some(expected.as_os_str()),
                "unexpected canary environment for {name}"
            );
        }
        assert!(!environment.contains_key(std::ffi::OsStr::new(
            super::super::MACOS_HOSTED_LIFECYCLE_MARKER
        )));
    }

    #[test]
    fn closed_probe_diagnostic_accepts_guardian_bootstrap_only_as_an_exact_marker() {
        assert_eq!(
            parse_closed_probe_diagnostic(b"MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap\n"),
            Some("MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap")
        );
        for rejected in [
            b"guardian bootstrap failed with raw details".as_slice(),
            b"MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap: raw details",
            b"MACOS_CONTAINMENT_PROBE_FAILED=unlisted",
            b"\xffMACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap",
        ] {
            assert_eq!(parse_closed_probe_diagnostic(rejected), None);
        }

        assert_eq!(
            parse_closed_probe_diagnostic(
                b"MACOS_CONTAINMENT_PROBE_FAILED=worker_limits\n\
                  MACOS_CONTAINMENT_PROBE_FAILED=guardian_bootstrap\n"
            ),
            Some("MACOS_CONTAINMENT_PROBE_FAILED=worker_limits")
        );
    }

    fn is_closed_matrix_diagnostic_line(line: &str) -> bool {
        [
            "MACOS_CONTAINMENT_MATRIX_FAILED=",
            "MACOS_CONTAINMENT_MATRIX_IO_CLASS=",
            "MACOS_CONTAINMENT_MATRIX_WORKER_EXIT=",
        ]
        .iter()
        .any(|prefix| {
            line.strip_prefix(prefix).is_some_and(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            })
        })
    }

    #[test]
    fn closed_probe_diagnostic_hosted_phase_labels_are_closed_and_distinct() {
        let mut seen = std::collections::HashSet::new();
        let phases = HostedProbePhase::ALL.map(HostedProbePhase::token);
        let classes = HostedProbeIoClass::ALL.map(HostedProbeIoClass::token);
        let exits = HostedWorkerExitClass::ALL.map(HostedWorkerExitClass::token);
        let stages = PreflightStage::ALL.map(PreflightStage::token);
        for token in phases
            .iter()
            .chain(&classes)
            .chain(&exits)
            .chain(&stages)
            .copied()
            .chain([
                "MACOS_CONTAINMENT_MATRIX_FAILED=unclassified",
                "MACOS_CONTAINMENT_PROBE_FAILED=bootstrap",
            ])
        {
            assert!(seen.insert(token), "duplicate closed label {token}");
            assert!(
                is_closed_matrix_diagnostic_line(token)
                    || token == "MACOS_CONTAINMENT_PROBE_FAILED=bootstrap",
                "label outside the closed grammar: {token}"
            );
            // Parent-owned labels can never be relayed (or forged) through worker stderr.
            assert_eq!(parse_closed_probe_diagnostic(token.as_bytes()), None);
        }
        // The pre-existing parent labels keep their exact spelling.
        assert_eq!(
            HostedProbePhase::ReadyRead.token(),
            "MACOS_CONTAINMENT_MATRIX_FAILED=ready_read"
        );
        assert_eq!(
            HostedProbePhase::ImageUnlink.token(),
            "MACOS_CONTAINMENT_MATRIX_FAILED=image_unlink"
        );
        assert_eq!(
            HostedProbePhase::AttestationRead.token(),
            "MACOS_CONTAINMENT_MATRIX_FAILED=attestation_read"
        );
        assert_eq!(
            PreflightStage::WorkerAttestation.token(),
            "MACOS_CONTAINMENT_MATRIX_FAILED=worker_attestation"
        );
        assert_eq!(
            HostedProbeIoClass::from_frame_error(&crate::extras::js::protocol::FrameError::Io(
                io::ErrorKind::BrokenPipe
            )),
            HostedProbeIoClass::BrokenPipe
        );
        assert_eq!(
            HostedProbeIoClass::from_frame_error(
                &crate::extras::js::protocol::FrameError::Serialization
            ),
            HostedProbeIoClass::Encode
        );
        assert_eq!(
            HostedProbeIoClass::from_kind(io::ErrorKind::AddrInUse),
            HostedProbeIoClass::Other
        );
    }

    #[test]
    fn closed_probe_diagnostic_worker_exit_classes_cover_codes_and_signals() {
        use std::os::unix::process::ExitStatusExt;

        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        for (observed, expected) in [
            (Ok(Some(exit(0))), HostedWorkerExitClass::ExitedSuccess),
            (Ok(Some(exit(1))), HostedWorkerExitClass::ExitedFailure),
            (Ok(Some(exit(64))), HostedWorkerExitClass::ExitedSysexits),
            (Ok(Some(exit(71))), HostedWorkerExitClass::ExitedSysexits),
            (Ok(Some(exit(78))), HostedWorkerExitClass::ExitedSysexits),
            (Ok(Some(exit(2))), HostedWorkerExitClass::ExitedOther),
            (Ok(Some(exit(255))), HostedWorkerExitClass::ExitedOther),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGKILL))),
                HostedWorkerExitClass::SignalKill,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGTERM))),
                HostedWorkerExitClass::SignalTerm,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGABRT))),
                HostedWorkerExitClass::SignalAbort,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGSEGV))),
                HostedWorkerExitClass::SignalSegv,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGBUS))),
                HostedWorkerExitClass::SignalBus,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGXCPU))),
                HostedWorkerExitClass::SignalCpuLimit,
            ),
            (
                Ok(Some(ExitStatus::from_raw(libc::SIGHUP))),
                HostedWorkerExitClass::SignalOther,
            ),
            (Ok(None), HostedWorkerExitClass::Running),
            (
                Err(io::Error::other("raw secret detail")),
                HostedWorkerExitClass::Unavailable,
            ),
        ] {
            assert_eq!(HostedWorkerExitClass::classify(observed), expected);
        }
    }

    #[test]
    fn macos_preflight_stderr_unclassified_fallback_only_without_a_stage_token() {
        let error = io::Error::new(
            io::ErrorKind::PermissionDenied,
            "/private/secret/path SECRET_TOKEN",
        );
        assert_eq!(
            unclassified_matrix_failure_lines(false, &error),
            [
                "MACOS_CONTAINMENT_MATRIX_FAILED=unclassified",
                "MACOS_CONTAINMENT_MATRIX_IO_CLASS=permission_denied",
            ]
        );
        assert!(unclassified_matrix_failure_lines(true, &error).is_empty());
    }

    /// Controlled failure injection through the real scripted worker bootstrap: each injected
    /// fault maps to exactly one fixed phase (plus an I/O class for I/O phases) and one closed
    /// worker-exit class, the public error stays static, and no worker byte is ever relayed.
    #[test]
    fn macos_preflight_stderr_injected_worker_failures_map_to_fixed_phases() {
        use crate::sandbox::worker::{TestSupervisorStartup, TestWorkerLauncher, WorkerLauncher};

        struct Case {
            startup: TestSupervisorStartup,
            wait_for_exit: bool,
            force_unlink_error: bool,
            phase: HostedProbePhase,
            io_class: Option<HostedProbeIoClass>,
            exit: &'static [HostedWorkerExitClass],
            message: &'static str,
        }
        let cases = [
            // Worker exits before reading Hello: the parent's Hello write hits a closed pipe.
            Case {
                startup: TestSupervisorStartup::ExitBeforeReady,
                wait_for_exit: true,
                force_unlink_error: false,
                phase: HostedProbePhase::HelloWrite,
                io_class: Some(HostedProbeIoClass::BrokenPipe),
                exit: &[HostedWorkerExitClass::ExitedSysexits],
                message: "macOS preflight could not encode Hello",
            },
            // Worker reads Hello, writes a truncated frame and exits.
            Case {
                startup: TestSupervisorStartup::MalformedReady,
                wait_for_exit: false,
                force_unlink_error: false,
                phase: HostedProbePhase::ReadyRead,
                io_class: Some(HostedProbeIoClass::UnexpectedEof),
                exit: &[
                    HostedWorkerExitClass::ExitedSysexits,
                    HostedWorkerExitClass::Running,
                ],
                message: "macOS preflight EOF",
            },
            // Worker answers with a well-formed Ready bound to the wrong launch challenge.
            Case {
                startup: TestSupervisorStartup::ChallengeMismatch,
                wait_for_exit: false,
                force_unlink_error: false,
                phase: HostedProbePhase::ReadyProtocol,
                io_class: None,
                exit: &[HostedWorkerExitClass::Running],
                message: "macOS preflight received unauthenticated Ready",
            },
            // Authenticated Ready, then the parent's Ready finalization fails.
            Case {
                startup: TestSupervisorStartup::Healthy,
                wait_for_exit: false,
                force_unlink_error: true,
                phase: HostedProbePhase::ImageUnlink,
                io_class: Some(HostedProbeIoClass::Other),
                exit: &[HostedWorkerExitClass::Running],
                message: "forced authenticated-Ready finalization failure",
            },
            // Authenticated Ready, then the worker rejects the containment probe and exits.
            Case {
                startup: TestSupervisorStartup::Healthy,
                wait_for_exit: false,
                force_unlink_error: false,
                phase: HostedProbePhase::AttestationRead,
                io_class: Some(HostedProbeIoClass::UnexpectedEof),
                exit: &[
                    HostedWorkerExitClass::ExitedFailure,
                    HostedWorkerExitClass::Running,
                ],
                message: "macOS preflight EOF",
            },
        ];
        for case in cases {
            let launcher =
                TestWorkerLauncher::scripted_internal_worker_with_startup(64, case.startup);
            let mut process = launcher.launch().expect("scripted worker must launch");
            if case.force_unlink_error {
                process.force_authenticated_ready_finalization_error_for_test();
            }
            if case.wait_for_exit {
                let deadline = Instant::now() + Duration::from_secs(30);
                while process.try_wait().unwrap().is_none() {
                    assert!(Instant::now() < deadline, "scripted worker did not exit");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let failure = authenticate_ready_and_probe_phased(&mut process, true)
                .expect_err("injected worker failure must fail the hosted probe");
            let exit = HostedWorkerExitClass::classify(process.try_wait());
            let _ = process.terminate_and_reap(PREFLIGHT_TIMEOUT);

            assert_eq!(failure.phase, case.phase, "{:?}", case.startup);
            assert_eq!(failure.io_class, case.io_class, "{:?}", case.startup);
            assert!(
                case.exit.contains(&exit),
                "{:?}: unexpected exit class {exit:?}",
                case.startup
            );
            assert_eq!(failure.error.to_string(), case.message);
            let lines = failure
                .diagnostic_lines()
                .chain([exit.token()])
                .collect::<Vec<_>>();
            assert_eq!(lines[0], case.phase.token());
            assert_eq!(lines.len(), 2 + usize::from(case.io_class.is_some()));
            for line in &lines {
                assert!(is_closed_matrix_diagnostic_line(line), "{line}");
                // The worker's injected raw stderr filler is never relayed into a parent line.
                assert!(!line.contains("xxxx"), "{line}");
            }
        }
    }

    /// Runs only with an explicitly supplied, same-source installed production binary
    /// and isolated ZS_* roots. No libtest worker substitutes for the native matrix.
    #[test]
    #[ignore = "requires same-source installed binary and isolated native macOS fixture roots"]
    fn retained_image86_installed_matrix_generations_and_mixed_source_refusal() {
        use std::os::unix::fs::PermissionsExt;
        let installed = PathBuf::from(
            std::env::var_os("MINI_AGENT_SNAPSHOT86_BINARY")
                .expect("explicit same-source installed binary required"),
        )
        .canonicalize()
        .unwrap();
        for name in [
            "MINI_AGENT_CONFIG_DIR",
            "MINI_AGENT_DATA_DIR",
            "MINI_AGENT_LOCAL_DATA_DIR",
            "MINI_AGENT_CREDENTIALS_DIR",
        ] {
            assert!(
                std::env::var_os(name).is_some(),
                "isolated native fixture roots required: {name}"
            );
        }
        assert!(
            availability_error().is_none(),
            "native containment host required"
        );
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!(
            "mini-agent-snapshot86-native-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let root = Fixture(path.canonicalize().unwrap());
        let clone_source = |name: &str| {
            let path = root.0.join(name);
            std::fs::copy(&installed, &path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(b"A").unwrap();
            file.sync_all().unwrap();
            path
        };
        let rewrite_marker = |path: &Path| -> io::Result<()> {
            use std::os::unix::fs::FileExt;
            let metadata = std::fs::metadata(path)?;
            let file = std::fs::OpenOptions::new().write(true).open(path)?;
            file.write_all_at(b"B", metadata.len() - 1)?;
            file.set_times(std::fs::FileTimes::new().set_modified(metadata.modified()?))?;
            file.sync_all()?;
            let after = file.metadata()?;
            assert_eq!(after.len(), metadata.len());
            assert_eq!(after.modified()?, metadata.modified()?);
            Ok(())
        };
        let source = clone_source("retained-worker");
        let retained = run_containment_preflight(source.clone(), &[], true)
            .expect("complete first-generation native matrix must pass")
            .expect("bounded fully proven native snapshot must be retained");
        assert!(
            RETAINED_SOURCE.get().is_none(),
            "private probe must not publish global availability/cache"
        );
        rewrite_marker(&source).unwrap();
        let mut generation_paths = std::collections::HashSet::new();
        let mut generation_inodes = std::collections::HashSet::new();
        for generation in 0..2 {
            let probes = HostedProbePaths::create().unwrap();
            let mut process = launch_executable_with_source(
                source.clone(),
                &[],
                Some(&probes),
                Some(&retained),
                false,
            )
            .expect("warm native generation must publish from retained descriptor");
            let image = process.process.image.as_ref().unwrap();
            assert!(generation_paths.insert(image.image_path().to_owned()));
            assert!(generation_inodes.insert(std::fs::metadata(image.image_path()).unwrap().ino()));
            assert_eq!(image.digest(), retained.digest());
            let profile = last_launch_profile().unwrap();
            assert_eq!(
                profile.source_digest_us, 0,
                "warm source digest is reused only from proven snapshot"
            );
            if generation == 0 {
                authenticate_ready_and_probe(&mut process, false).unwrap();
                probes.verify_unchanged().unwrap();
                process.terminate_and_reap(PREFLIGHT_TIMEOUT).unwrap();
            } else {
                authenticate_ready_and_probe(&mut process, true).unwrap();
                probes.verify_unchanged().unwrap();
            }
            probes.cleanup().unwrap();
        }
        let changed = clone_source("mixed-generation-worker");
        let mut mutated = false;
        let error = run_containment_preflight_with_proof_hook(changed.clone(), &[], true, || {
            rewrite_marker(&changed)?;
            mutated = true;
            Ok(())
        })
        .expect_err(
            "passing matrix cases from different full image digests must refuse cache admission",
        );
        assert!(
            mutated,
            "negative must reach the real between-case mutation point"
        );
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            error
                .to_string()
                .contains("worker executable changed between containment cases"),
            "{error}"
        );
        assert!(
            RETAINED_SOURCE.get().is_none(),
            "failed native matrix must not publish a candidate"
        );
        let publication = publication_root().unwrap();
        assert!(
            std::fs::read_dir(publication).unwrap().all(|entry| {
                !is_canonical_publication_directory_name(
                    &entry.unwrap().file_name().to_string_lossy(),
                )
            }),
            "every native generation and parent-death publication must retire"
        );
    }

    #[test]
    fn parent_death_record_is_exact_and_concurrency_safe() {
        let name = ".mini-agent-js-worker-550e8400-e29b-41d4-a716-446655440000";
        let digest = "ab".repeat(32);
        assert_eq!(
            parse_parent_death_record(format!("1234 {name} {digest}\n").as_bytes()),
            Some((1234, std::ffi::OsString::from(name), [0xab; 32]))
        );
        for rejected in [
            format!("0 {name} {digest}"),
            format!("1234 not-canonical {digest}"),
            format!("1234 {name}"),
            format!("1234 {name} {digest} {digest}"),
            format!("1234 {} {digest}", name.to_uppercase()),
            format!("1234 {name} {}", digest.to_uppercase()),
            format!("1234 {name} {}", "ab".repeat(31)),
            format!("1234 {name} {}", "gg".repeat(32)),
            format!(
                "1234 {name} {digest}{}",
                " ".repeat(PARENT_DEATH_RECORD_MAX_BYTES)
            ),
        ] {
            assert_eq!(parse_parent_death_record(rejected.as_bytes()), None);
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn process_group_enumeration_counts_live_pids_not_bytes() {
        // SAFETY: getpgrp only reads the current process group identifier.
        let group = unsafe { libc::getpgrp() };
        assert!(group > 0);
        assert!(process_group_has_live_members(group).unwrap());
    }

    #[test]
    fn busy_stale_sweep_is_retried_but_other_errors_fail_closed() {
        let mut attempts = 0;
        retry_busy_sweep(Instant::now() + Duration::from_secs(1), || {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "busy"))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);

        let error = retry_busy_sweep(Instant::now() + Duration::from_secs(1), || {
            Err(io::Error::new(io::ErrorKind::InvalidData, "malformed"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn guardian_limits_preserve_stricter_inherited_hard_limits() {
        assert_eq!(bounded_limit(64, 32), 32);
        assert_eq!(bounded_limit(64, 128), 64);
        assert_eq!(bounded_limit(0, 128), 0);
    }

    #[test]
    fn guardian_completion_waits_for_monitor_on_normal_release_and_parent_loss() {
        use std::sync::mpsc;

        for parent_survives in [true, false] {
            let (parent, mut guardian) = UnixStream::pair().unwrap();
            let mut parent = Some(parent);
            let mut notification = guardian.try_clone().unwrap();
            let (observed_tx, observed_rx) = mpsc::channel();
            let (cleanup_tx, cleanup_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let monitor = std::thread::spawn(move || {
                observed_tx
                    .send(guardian_heartbeat_released_normally(&mut guardian))
                    .unwrap();
                // Hold the monitor after heartbeat resolution, reproducing a
                // slow cleanup even though the contained worker already exited.
                let _ = cleanup_rx.recv();
            });
            let finisher = std::thread::spawn(move || {
                done_tx
                    .send(finish_guardian_monitor(&mut notification, monitor))
                    .unwrap();
            });
            if parent_survives {
                let deadline = Instant::now() + Duration::from_secs(2);
                while parent.is_some() && Instant::now() < deadline {
                    release_reaped_guardian(&mut parent).unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(
                    parent.is_none(),
                    "guardian reap notification was not acknowledged"
                );
            } else {
                parent.take();
            }
            let observed = observed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let early_exit = done_rx.recv_timeout(Duration::from_millis(50));
            // Always release/join before asserting, including the negative
            // control where the guardian incorrectly returns before cleanup.
            cleanup_tx.send(()).unwrap();
            finisher.join().unwrap();
            assert_eq!(observed, parent_survives);
            assert!(matches!(early_exit, Err(mpsc::RecvTimeoutError::Timeout)));
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
        }
    }

    #[test]
    fn guardian_reap_poll_is_nonblocking_and_rejects_invalid_records() {
        let (parent, mut guardian) = UnixStream::pair().unwrap();
        let mut parent = Some(parent);
        release_reaped_guardian(&mut parent).unwrap();
        assert!(
            parent.is_some(),
            "a live worker must retain parent-death monitoring"
        );
        guardian.write_all(&[0xff]).unwrap();
        assert!(release_reaped_guardian(&mut parent).is_err());
        assert!(
            parent.is_some(),
            "invalid records must not authorize release"
        );
        drop(guardian);
        release_until_closed(&mut parent);

        // The guardian can be killed between notifying and receiving the
        // acknowledgement. A closed heartbeat must still allow exact reap.
        let (parent, mut guardian) = UnixStream::pair().unwrap();
        let mut parent = Some(parent);
        guardian.write_all(&[GUARDIAN_WORKER_REAPED]).unwrap();
        drop(guardian);
        release_until_closed(&mut parent);
    }

    /// Polls the nonblocking release until the heartbeat is released.
    ///
    /// Dropping our end does not close the socket at once when another test
    /// thread forks meanwhile: the child holds an inherited copy of the
    /// descriptor until its `exec` applies close-on-exec, and until then a
    /// nonblocking read sees "would block" rather than EOF (mini-agent-s2nl0).
    fn release_until_closed(parent: &mut Option<UnixStream>) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while parent.is_some() {
            release_reaped_guardian(parent).unwrap();
            if parent.is_some() {
                assert!(
                    Instant::now() < deadline,
                    "a closed heartbeat never released the guardian"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn abandoned_workspace_sentinel_cleanup_is_exact_and_workspace_bound() {
        let workspace = std::env::temp_dir().join(format!(
            "mini-agent-workspace-sentinel-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&workspace).unwrap();
        let sentinel = workspace.join(format!(
            ".mini-agent-macos-workspace-sentinel-{}",
            uuid::Uuid::new_v4()
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&sentinel)
            .unwrap();
        file.write_all(HOSTED_SENTINEL_CONTENT).unwrap();
        drop(file);

        cleanup_abandoned_workspace_sentinel(&workspace, &sentinel).unwrap();
        assert!(!sentinel.exists());

        let outside = std::env::temp_dir().join(format!(
            "mini-agent-outside-sentinel-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&outside, b"outside").unwrap();
        let error = cleanup_abandoned_workspace_sentinel(&workspace, &outside)
            .expect_err("cleanup must not escape the attested workspace");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(outside.exists());
        std::fs::remove_file(outside).unwrap();
        std::fs::remove_dir(workspace).unwrap();
    }
}
