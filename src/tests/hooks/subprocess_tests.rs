use crate::extras::hooks::settings::HookTrust;
use crate::extras::hooks::subprocess::{
    HookLimits, HookPolicy, HookStatus, OutputLimit, build_hook_invocation, run_hook,
    run_hook_with_limits, run_hook_with_policy_at_root,
};
use std::collections::BTreeMap;
use std::time::Instant;
use tokio::time::Duration;

fn limits(stdout_bytes: usize, stderr_bytes: usize, combined_bytes: usize) -> HookLimits {
    HookLimits {
        stdout_bytes,
        stderr_bytes,
        combined_bytes,
    }
}

fn shell_args(script: impl Into<String>) -> Vec<String> {
    vec!["-c".to_string(), script.into()]
}

#[cfg(unix)]
fn unique_temp_path(name: &str) -> std::path::PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mini-agent-hook-subprocess-{name}-{}-{nonce}",
        std::process::id()
    ))
}

#[cfg(unix)]
fn bound_context(
    project: &std::path::Path,
) -> (
    crate::extras::hooks::HookCtx,
    crate::extras::hooks::dispatcher::HookExecutionRootLease,
) {
    use crate::extras::hooks::HookCtx;
    use crate::extras::hooks::dispatcher::HookDispatcher;
    let dispatcher =
        HookDispatcher::from_config_with_backend_and_root(&Default::default(), "unused", project)
            .unwrap();
    dispatcher
        .policy_context(&HookCtx {
            session_id: "subprocess-policy-test".into(),
            session_path: String::new(),
            cwd: project.to_string_lossy().into_owned(),
            permission_mode: "standard".into(),
        })
        .unwrap()
}

#[test]
fn build_hook_invocation_requires_args() {
    let error = build_hook_invocation("echo hi", None).unwrap_err();
    assert!(error.contains("requires an `args` field"));
}

#[test]
fn build_hook_invocation_uses_exec_form_when_args_present() {
    let extra = vec!["hello".to_string(), "world".to_string()];
    let (program, args) = build_hook_invocation("echo", Some(&extra)).unwrap();
    assert_eq!(program, "echo");
    assert_eq!(args, vec!["hello".to_string(), "world".to_string()]);
}

#[test]
fn build_hook_invocation_accepts_empty_args() {
    let extra = Vec::new();
    let (program, args) = build_hook_invocation("echo", Some(&extra)).unwrap();
    assert_eq!(program, "echo");
    assert!(args.is_empty());
}

#[tokio::test]
async fn hook_subprocess_limits_normal_hook_preserves_stdin_and_exit_code() {
    let args = Vec::new();
    let output = run_hook_with_limits(
        "cat",
        Some(&args),
        b"hello",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(64, 64, 128),
    )
    .await;
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(output.stdout, b"hello");
    assert_eq!(output.status, HookStatus::Completed);
}

#[tokio::test]
async fn run_hook_reports_nonzero_exit_code() {
    let args = shell_args("exit 7");
    let output = run_hook(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
    )
    .await;
    assert_eq!(output.exit_code, Some(7));
    assert_eq!(output.status, HookStatus::Completed);
}

#[test]
fn sandbox_wrapper_setup_failure_is_policy_denied_before_hook_start() {
    for (backend, stderr) in [
        ("bwrap", b"bwrap: Creating new namespace failed".as_slice()),
        (
            "seatbelt",
            b"sandbox_apply: Operation not permitted".as_slice(),
        ),
        ("zerobox", b"zerobox: failed to enter sandbox".as_slice()),
    ] {
        let policy = HookPolicy::new(HookTrust::Sandboxed, backend, BTreeMap::new());
        let output = crate::extras::hooks::subprocess::HookOutput {
            started: true,
            exit_code: Some(1),
            stdout: b"untrusted partial output".to_vec(),
            stderr: stderr.to_vec(),
            status: HookStatus::Completed,
            diagnostics: policy.diagnostics(),
        };

        let output = policy.classify_completed_output_for_test(output);

        assert_eq!(output.status, HookStatus::PolicyDenied, "{backend}");
        assert!(!output.started, "{backend}");
        assert_eq!(output.exit_code, None, "{backend}");
        assert!(output.stdout.is_empty(), "{backend}");
        assert_eq!(
            output.stderr, b"sandbox wrapper failed before hook launch readiness",
            "{backend}"
        );
    }
}

#[test]
fn sandbox_readiness_signal_is_removed_before_interpreting_hook_output() {
    let policy = HookPolicy::new(HookTrust::Sandboxed, "bwrap", BTreeMap::new());
    let mut stderr = crate::sandbox::HOOK_SANDBOX_READY_MARKER.to_vec();
    stderr.extend_from_slice(b"hook reason");
    let output = crate::extras::hooks::subprocess::HookOutput {
        started: true,
        exit_code: Some(2),
        stdout: Vec::new(),
        stderr,
        status: HookStatus::Completed,
        diagnostics: policy.diagnostics(),
    };

    let output = policy.classify_completed_output_for_test(output);

    assert!(output.started);
    assert_eq!(output.status, HookStatus::Completed);
    assert_eq!(output.exit_code, Some(2));
    assert_eq!(output.stderr, b"hook reason");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn seatbelt_readiness_distinguishes_missing_target_from_started_hook() {
    // Hook preparation runs on a blocking thread and derives its Seatbelt
    // cache and private paths from the test process environment.
    let _process_env = crate::tests::ScopedProcessEnv::set(&[]);
    let policy = HookPolicy::new(HookTrust::Sandboxed, "seatbelt", BTreeMap::new());
    let (ctx, lease) = bound_context(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
    let args = vec!["hook-started".to_string()];
    let started = run_hook_with_policy_at_root(
        "/bin/echo",
        Some(&args),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;
    assert_eq!(
        started.status,
        HookStatus::Completed,
        "successful Seatbelt control: {:?}, stderr: {}",
        started.diagnostics,
        String::from_utf8_lossy(&started.stderr),
    );
    assert!(started.started);
    assert_eq!(started.exit_code, Some(0));
    assert_eq!(started.stdout, b"hook-started\n");

    // An absolute target bypasses PATH lookup, reaching the actual contained
    // readiness launcher, which must reject it before marking the hook started.
    let missing =
        std::path::Path::new(&ctx.cwd).join(format!("missing-hook-{}", uuid::Uuid::new_v4()));
    assert!(!missing.exists());
    let output = run_hook_with_policy_at_root(
        missing.to_str().unwrap(),
        Some(&[]),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(
        output.status,
        HookStatus::PolicyDenied,
        "missing-target Seatbelt control: {:?}, stderr: {}",
        output.diagnostics,
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(!output.started);
    assert_eq!(output.exit_code, None);
    assert_eq!(
        output.stderr,
        b"sandbox wrapper failed before hook launch readiness"
    );
}

#[tokio::test]
async fn hook_subprocess_limits_stdout_fill_does_not_deadlock() {
    let args = shell_args("dd if=/dev/zero bs=1024 count=128 2>/dev/null");
    let started = Instant::now();
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(256 * 1024, 256 * 1024, 300 * 1024),
    )
    .await;

    assert_eq!(output.status, HookStatus::Completed);
    assert_eq!(output.stdout.len(), 128 * 1024);
    assert!(output.stderr.is_empty());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn hook_subprocess_limits_stderr_fill_does_not_deadlock() {
    let args = shell_args("dd if=/dev/zero bs=1024 count=128 >&2 2>/dev/null");
    let started = Instant::now();
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(256 * 1024, 256 * 1024, 300 * 1024),
    )
    .await;

    assert_eq!(output.status, HookStatus::Completed);
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr.len(), 128 * 1024);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn hook_subprocess_limits_stdout_cap_is_a_hard_failure() {
    let args =
        shell_args("i=0; while [ \"$i\" -lt 1000 ]; do printf 0123456789; i=$((i + 1)); done");
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(256, 1024, 2048),
    )
    .await;

    assert_eq!(
        output.status,
        HookStatus::OutputLimitExceeded(OutputLimit::Stdout)
    );
    assert_eq!(output.stdout.len(), 256);
    assert!(output.stderr.len() <= 1024);
    assert!(output.stdout.len() + output.stderr.len() <= 2048);
}

#[tokio::test]
async fn hook_subprocess_limits_stderr_cap_is_a_hard_failure() {
    let args =
        shell_args("i=0; while [ \"$i\" -lt 1000 ]; do printf 0123456789 >&2; i=$((i + 1)); done");
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(1024, 256, 2048),
    )
    .await;

    assert_eq!(
        output.status,
        HookStatus::OutputLimitExceeded(OutputLimit::Stderr)
    );
    assert!(output.stdout.len() <= 1024);
    assert_eq!(output.stderr.len(), 256);
    assert!(output.stdout.len() + output.stderr.len() <= 2048);
}

#[tokio::test]
async fn hook_subprocess_limits_mixed_fill_enforces_combined_cap() {
    let args = shell_args(
        "i=0; while [ \"$i\" -lt 1000 ]; do \
         printf 0123456789; printf 0123456789 >&2; i=$((i + 1)); done",
    );
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
        limits(1024, 1024, 512),
    )
    .await;

    assert_eq!(
        output.status,
        HookStatus::OutputLimitExceeded(OutputLimit::Combined)
    );
    assert!(output.stdout.len() <= 1024);
    assert!(output.stderr.len() <= 1024);
    assert_eq!(output.stdout.len() + output.stderr.len(), 512);
}

#[tokio::test]
async fn hook_subprocess_limits_infinite_process_times_out_promptly() {
    let args = shell_args("sleep 10");
    let started = Instant::now();
    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_millis(100),
        super::TEST_WORKING_DIR,
        limits(64, 64, 128),
    )
    .await;

    assert_eq!(output.status, HookStatus::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// mini-agent-8cxmy: a timed-out trusted Windows hook is ended with its
/// descendants through its kill-on-close Job, instead of first waiting ~4 s
/// for an AppContainer helper cancellation event it can never create.
#[cfg(windows)]
#[tokio::test]
async fn hook_subprocess_windows_trusted_timeout_ends_tree_without_helper_wait() {
    let system32 = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").expect("Windows provides SystemRoot"),
    )
    .join("System32");
    let cmd = system32.join("cmd.exe");
    // The hook environment is explicit and has no PATH, so name the
    // descendant by absolute path. `ping` outlives `cmd` unless the tree dies.
    let args = vec![
        "/d".to_string(),
        "/c".to_string(),
        format!("{} -n 30 127.0.0.1", system32.join("PING.EXE").display()),
    ];
    let started = Instant::now();
    let output = run_hook(
        &cmd.to_string_lossy(),
        Some(&args),
        b"",
        Duration::from_millis(300),
        super::TEST_WORKING_DIR,
    )
    .await;

    assert_eq!(output.status, HookStatus::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "trusted hook termination waited {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_limits_forked_descendant_is_terminated() {
    // The descendant must exist before the timeout for this to test its
    // cleanup. On a loaded host 250 ms may pass before the hook even forks
    // it; such an attempt proves nothing, so retry with a doubled timeout
    // until the descendant has recorded its complete pid line.
    let mut recorded = None;
    for attempt in 0..6u32 {
        let pid_file = unique_temp_path(&format!("descendant-pid-{attempt}"));
        let command = format!(
            "sh -c 'echo $$ > \"{}\"; while :; do sleep 1; done' & wait",
            pid_file.display()
        );
        let args = shell_args(command);

        let output = run_hook_with_limits(
            "sh",
            Some(&args),
            b"",
            Duration::from_millis(250) * 2u32.pow(attempt),
            super::TEST_WORKING_DIR,
            limits(64, 64, 128),
        )
        .await;
        assert_eq!(output.status, HookStatus::TimedOut);

        let text = std::fs::read_to_string(&pid_file).unwrap_or_default();
        let _ = std::fs::remove_file(&pid_file);
        if let Some(pid) = text
            .strip_suffix('\n')
            .and_then(|pid| pid.parse::<u32>().ok())
        {
            recorded = Some(pid);
            break;
        }
    }
    let descendant_pid = recorded.expect("forked helper never started before the hook timeout");
    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(descendant_pid) && Instant::now() < cleanup_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !process_is_alive(descendant_pid),
        "forked hook descendant {descendant_pid} survived process-group cleanup"
    );
}

/// A hook whose leader exits normally while a descendant that closed its
/// inherited pipes lingers: the completion path runs after the leader is
/// reaped, must still end the descendant through its live group, and reports
/// the hook as completed (mini-agent-7xrej.1).
#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_normal_completion_terminates_lingering_descendant() {
    let pid_file = unique_temp_path("lingering-descendant-pid");
    let command = format!(
        "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"",
        pid_file.display()
    );
    let args = shell_args(command);

    let output = run_hook_with_limits(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(30),
        super::TEST_WORKING_DIR,
        limits(64, 64, 128),
    )
    .await;
    assert_eq!(output.status, HookStatus::Completed);
    assert_eq!(output.exit_code, Some(0));

    let text = std::fs::read_to_string(&pid_file).unwrap();
    let _ = std::fs::remove_file(&pid_file);
    let descendant_pid: u32 = text.trim().parse().unwrap();
    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(descendant_pid) && Instant::now() < cleanup_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !process_is_alive(descendant_pid),
        "lingering hook descendant {descendant_pid} survived post-reap cleanup"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_async_cancellation_terminates_descendants() {
    let project = unique_temp_path("cancel-project");
    std::fs::create_dir_all(&project).unwrap();
    let pid_file = project.join("descendant-pid");
    let command = format!(
        "sh -c 'echo $$ > \"{}\"; while :; do sleep 1; done' & wait",
        pid_file.display()
    );
    let args = shell_args(command);
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", BTreeMap::new());
    let project_text = project.to_string_lossy().into_owned();
    let task = tokio::spawn(async move {
        let (ctx, lease) = bound_context(std::path::Path::new(&project_text));
        run_hook_with_policy_at_root(
            "sh",
            Some(&args),
            b"",
            Duration::from_secs(30),
            &ctx.cwd,
            &policy,
            &lease,
        )
        .await
    });

    // A file can exist before its contents are written, so wait for a
    // complete pid line rather than for the path. This is readiness polling
    // only; the budget covers process start-up on a heavily loaded host.
    let ready_deadline = Instant::now() + Duration::from_secs(15);
    let descendant_pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Some(pid) = text.strip_suffix('\n').and_then(|pid| pid.parse().ok())
        {
            break pid;
        }
        assert!(
            Instant::now() < ready_deadline,
            "descendant should start before cancellation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    task.abort();
    let _ = task.await;

    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(descendant_pid) && Instant::now() < cleanup_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!process_is_alive(descendant_pid));
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[tokio::test]
async fn run_hook_exposes_mini_agent_project_dir_env_var() {
    let project = std::env::temp_dir().join(format!(
        "mini-agent-hook-workspace-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&project).unwrap();
    let args = vec![
        "-c".to_string(),
        "printf '%s\\n%s' \"$MINI_AGENT_PROJECT_DIR\" \"$PWD\"".to_string(),
    ];
    let output = run_hook(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        project.to_str().unwrap(),
    )
    .await;
    assert_eq!(output.exit_code, Some(0));
    let lines = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<_> = lines.lines().collect();
    assert_eq!(
        lines[0],
        project.canonicalize().unwrap().display().to_string()
    );
    assert_eq!(
        std::path::Path::new(lines[1]).canonicalize().unwrap(),
        project.canonicalize().unwrap()
    );
    let _ = std::fs::remove_dir_all(project);
}

#[tokio::test]
async fn run_hook_rejects_shell_metacharacters_without_args() {
    let marker = std::env::temp_dir().join(format!(
        "mini-agent-hook-subprocess-injection-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let command = format!("echo safe; touch {}", marker.display());

    let output = run_hook(
        &command,
        None,
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
    )
    .await;

    assert_eq!(output.exit_code, None);
    assert_eq!(output.status, HookStatus::PolicyDenied);
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires an `args` field"));
    assert!(!marker.exists());
}

#[tokio::test]
async fn run_hook_exec_form_bypasses_the_shell() {
    // In exec form the arg is passed literally to the program, with no shell
    // metacharacter expansion (a shell would expand "$HOME" or "*").
    let args = vec!["$HOME literally".to_string()];
    let output = run_hook(
        "echo",
        Some(&args),
        b"",
        Duration::from_secs(2),
        super::TEST_WORKING_DIR,
    )
    .await;
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "$HOME literally"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_sets_project_cwd_and_minimal_explicit_environment() {
    let project = unique_temp_path("policy-project");
    std::fs::create_dir_all(&project).unwrap();
    let mut env = BTreeMap::new();
    env.insert("HOOK_EXPLICIT".to_string(), "visible".to_string());
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", env);
    let args = shell_args(
        "printf '%s|%s|%s|%s' \"$PWD\" \"$MINI_AGENT_PROJECT_DIR\" \"$HOOK_EXPLICIT\" \"${CARGO_MANIFEST_DIR-unset}\"",
    );

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::Completed);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "{}|{}|visible|unset",
            project.canonicalize().unwrap().display(),
            project.canonicalize().unwrap().display()
        )
    );
    assert_eq!(output.diagnostics.environment, "minimal-explicit");
    assert_eq!(output.diagnostics.filesystem, "ambient-trusted-bypass");
    assert_eq!(output.diagnostics.network, "ambient-trusted-bypass");
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_unavailable_sandbox_denies_before_child_creation() {
    let project = unique_temp_path("policy-denied-project");
    std::fs::create_dir_all(&project).unwrap();
    let marker = project.join("must-not-exist");
    let args = shell_args(format!("touch {}", marker.display()));
    let policy = HookPolicy::new(
        HookTrust::Sandboxed,
        "__mini_agent_missing_hook_sandbox__",
        BTreeMap::new(),
    );

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::PolicyDenied);
    assert_eq!(output.exit_code, None);
    assert!(!marker.exists());
    assert_eq!(
        output.diagnostics.containment,
        "requested-but-unavailable; launch-denied"
    );
    assert_eq!(output.diagnostics.filesystem, "none; launch-denied");
    assert_eq!(output.diagnostics.network, "none; launch-denied");
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_rejects_reserved_environment_override() {
    let project = unique_temp_path("policy-invalid-env");
    std::fs::create_dir_all(&project).unwrap();
    let mut env = BTreeMap::new();
    env.insert(
        "mini_agent_project_dir".to_string(),
        "/attacker-controlled".to_string(),
    );
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", env);

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "true",
        Some(&[]),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::PolicyDenied);
    assert!(String::from_utf8_lossy(&output.stderr).contains("reserved environment key"));
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_rejects_case_colliding_environment_keys() {
    let project = unique_temp_path("policy-colliding-env");
    std::fs::create_dir_all(&project).unwrap();
    let env = [
        ("TOKEN".to_string(), "one".to_string()),
        ("token".to_string(), "two".to_string()),
    ]
    .into_iter()
    .collect();
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", env);

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "true",
        Some(&[]),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::PolicyDenied);
    assert!(String::from_utf8_lossy(&output.stderr).contains("collide case-insensitively"));
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_resolves_relative_program_from_project_without_rewriting_argv() {
    use std::os::unix::fs::PermissionsExt;

    let project = unique_temp_path("policy-relative-program");
    std::fs::create_dir_all(&project).unwrap();
    let script = project.join("show-argv.sh");
    std::fs::write(&script, "#!/bin/sh\nprintf '%s' \"$1\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let args = vec!["literal $HOME ; *".to_string()];
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", BTreeMap::new());

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "./show-argv.sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::Completed);
    assert_eq!(output.stdout, b"literal $HOME ; *");
    let _ = std::fs::remove_dir_all(project);
}

#[cfg(unix)]
#[tokio::test]
async fn hook_subprocess_policy_denies_relative_program_escape() {
    use std::os::unix::fs::PermissionsExt;

    let parent = unique_temp_path("policy-relative-escape");
    let project = parent.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let script = parent.join("outside.sh");
    std::fs::write(&script, "#!/bin/sh\ntouch escaped\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let policy = HookPolicy::new(HookTrust::Trusted, "unused", BTreeMap::new());

    let (ctx, lease) = bound_context(&project);
    let output = run_hook_with_policy_at_root(
        "../outside.sh",
        Some(&[]),
        b"",
        Duration::from_secs(2),
        &ctx.cwd,
        &policy,
        &lease,
    )
    .await;

    assert_eq!(output.status, HookStatus::PolicyDenied);
    assert!(!project.join("escaped").exists());
    let _ = std::fs::remove_dir_all(parent);
}

/// Regression for mini-agent-fw5i2: the Windows AppContainer backend has no
/// direct-exec hook path, so an available AppContainer must be reported to
/// sandboxed hooks as requested-but-unavailable instead of
/// required-and-available followed by a misleading `bwrap` launch failure.
#[test]
fn hook_containment_reports_unsupported_backends_as_unavailable() {
    use crate::extras::hooks::subprocess::effective_hook_policy;
    use crate::sandbox::{SandboxPolicy, hook_containment_supported};

    assert!(!hook_containment_supported("appcontainer"));
    assert!(!hook_containment_supported("restricted-token"));
    for backend in ["bwrap", "seatbelt", "zerobox"] {
        assert_eq!(hook_containment_supported(backend), cfg!(unix), "{backend}");
    }

    assert_eq!(
        effective_hook_policy(SandboxPolicy::RequiredAndAvailable, false),
        SandboxPolicy::RequiredButUnavailable
    );
    assert_eq!(
        effective_hook_policy(SandboxPolicy::RequiredAndAvailable, true),
        SandboxPolicy::RequiredAndAvailable
    );
    assert_eq!(
        effective_hook_policy(SandboxPolicy::Disabled, false),
        SandboxPolicy::Disabled
    );

    let policy = HookPolicy::new(HookTrust::Sandboxed, "appcontainer", BTreeMap::new());
    assert_eq!(
        policy.diagnostics().containment,
        "requested-but-unavailable; launch-denied"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn handlers_of_one_event_share_one_project_dir_canonicalization() {
    use crate::extras::hooks::subprocess::ProjectDirMemo;

    let project = unique_temp_path("dir-memo-project");
    std::fs::create_dir_all(&project).unwrap();
    let project_text = project.to_string_lossy().into_owned();
    let (ctx, lease) = bound_context(std::path::Path::new(&project_text));
    let args = shell_args("exit 0".to_string());
    let memo = std::sync::Arc::new(ProjectDirMemo::default());
    for _ in 0..3 {
        let policy = HookPolicy::new(HookTrust::Trusted, "unused", BTreeMap::new())
            .with_project_dir_memo(memo.clone());
        let output = run_hook_with_policy_at_root(
            "sh",
            Some(&args),
            b"",
            Duration::from_secs(10),
            &ctx.cwd,
            &policy,
            &lease,
        )
        .await;
        assert_eq!(output.exit_code, Some(0));
    }
    assert_eq!(memo.resolutions(), 1, "three handlers, one canonicalize");
    let _ = std::fs::remove_dir_all(&project);
}

#[cfg(unix)]
#[tokio::test]
async fn nvnkx337_hook_completes_when_process_exits_despite_inherited_pipes() {
    let args = shell_args("sleep 30 & echo '{}'");
    let started = Instant::now();
    let output = run_hook(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(5),
        std::env::temp_dir().to_str().unwrap(),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(
        matches!(output.status, HookStatus::Completed),
        "{:?}",
        output.status
    );
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "{}");
}

#[cfg(unix)]
#[tokio::test]
async fn nvnkx181_hook_child_sees_claude_project_dir() {
    let project = unique_temp_path("claude-project-dir");
    std::fs::create_dir_all(&project).unwrap();
    let args = shell_args("printf '%s|%s' \"$CLAUDE_PROJECT_DIR\" \"$MINI_AGENT_PROJECT_DIR\"");
    let output = run_hook(
        "sh",
        Some(&args),
        b"",
        Duration::from_secs(2),
        project.to_str().unwrap(),
    )
    .await;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (claude, mini) = text.split_once('|').expect("two values");
    assert!(!claude.is_empty());
    assert_eq!(claude, mini);
    let _ = std::fs::remove_dir_all(&project);
}
