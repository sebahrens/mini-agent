//! Synchronous bootstrap and fresh-runtime execution for the brokered JavaScript worker.
//!
//! Every request owns its QuickJS [`Runtime`] and [`Context`]. Neither is stored in worker state,
//! and every JavaScript value is converted to a bounded, closed Rust protocol value before the
//! terminal frame is written. The only global installed here is a bounded `console`; authority
//! globals and module loaders are deliberately absent.

use std::io::Write;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::prelude::Opt;
use rquickjs::promise::PromiseState;
use rquickjs::{
    Context, Ctx, Error, Exception, Function, IntoJs, Module, Object, Persistent, Value,
    WriteOptions,
};

use super::memory::Runtime;
use super::protocol::{
    AdvisoryAttribution, BuildIdentity, ConsoleLevel, ConsoleRecord, DenialReason, Diagnostic,
    DiagnosticClass, DiagnosticStage, DirectoryEntry, DirectoryEntryKind, EffectErrorCode,
    EffectOperation, EffectRequest, EffectResponse, EffectResult, GrepMatch, GrepOptions,
    GrepSkipped, JsDiagnosticHint, JsErrorCode, JsExceptionClass, MAX_CONSOLE_BYTES,
    MAX_CONSOLE_RECORD_BYTES, MAX_CONSOLE_RECORDS, MAX_RESULT_BYTES, ModelEffectProfile,
    ParentFrame, ParentWireFrame, ProtocolError, ProtocolFault, ProtocolFaultCode, ProtocolStage,
    RunStep, ScriptRole, SpawnEnvVar, SpawnOptions, StepOutcome, StepResult,
    VERIFICATION_LOADER_VERSION, VerificationCaseResult, VerificationResult, VerifyArtifact,
    WireFrame, WorkerFrame, WorkerProtocol, WorkerWireFrame, read_frame, source_position_is_valid,
    write_frame,
};
#[cfg(feature = "sandbox")]
use super::protocol::{HttpHeader, HttpMethod};
#[cfg(feature = "skills")]
use super::protocol::{
    InvocationId, MAX_SKILL_ARTIFACTS_PER_STEP, MAX_SKILL_CALLS_PER_STEP,
    MAX_SKILL_CAPABILITY_GRANTS_PER_STEP, MAX_SKILL_EXPORTS_PER_ARTIFACT, SkillCallRequest,
    SkillCallResponse, SkillInvocationGrant,
};
use super::session::{SCRATCH_KEY_MAX_BYTES, SCRATCH_VALUE_MAX_BYTES, STRUCTURED_RESULT_MAX_BYTES};
#[cfg(feature = "sandbox")]
use super::types::FETCH_URL_MAX_BYTES;
use super::types::{
    DISCOVERY_PATTERN_MAX_BYTES, EFFECT_PATH_MAX_BYTES, READ_FILES_MAX_PATH_BYTES,
    READ_FILES_MAX_PATHS, READ_LINES_MAX_COUNT, READ_LINES_MAX_SCAN_BYTES,
    SPAWN_ARGUMENT_MAX_COUNT, SPAWN_ARGUMENTS_MAX_BYTES, SPAWN_ENV_MAX_COUNT,
    SPAWN_STDIN_MAX_BYTES, SPAWN_TIMEOUT_MAX_MS, STACK_LIMIT, STEP_TIMEOUT, WRITE_FILE_MAX_BYTES,
};
#[cfg(feature = "skills")]
use crate::extras::js::skills::capability::{InvocationAuthorization, InvocationCapabilityRuntime};
#[cfg(feature = "skills")]
use crate::extras::js::skills::telemetry::{SkillEvent, SkillEventKind, stable_invocation_id};
use crate::sandbox::worker::{
    INTERNAL_WORKER_MARKER, INTERNAL_WORKER_MARKER_VALUE, finalize_internal_worker,
    is_internal_worker_marker_present, standard_streams_are_protocol_pipes,
};

const EXIT_FAILURE: i32 = 1;
const MAX_PENDING_JOBS: usize = 10_000;
const MAX_VERIFICATION_CASES: usize = 4_096;
const MAX_VERIFICATION_CASE_ID_BYTES: usize = 128;
#[cfg(feature = "sandbox")]
const FETCH_REQUEST_HEADER_MAX_COUNT: usize = 64;
#[cfg(feature = "sandbox")]
const FETCH_REQUEST_HEADER_MAX_BYTES: usize = 16 * 1024;
#[cfg(feature = "sandbox")]
const FETCH_REQUEST_BODY_MAX_BYTES: usize = 256 * 1024;

type ModelEffectDispatcher = Rc<dyn Fn(EffectOperation) -> EffectResult>;
type WorkerEffectDispatcher = Arc<
    dyn Fn(super::protocol::GrantId, AdvisoryAttribution, EffectOperation) -> EffectResult
        + Send
        + Sync,
>;
#[cfg(feature = "skills")]
type WorkerSkillCallAuthorizer =
    Arc<dyn Fn(String, String, u32) -> Result<SkillInvocationGrant, ()> + Send + Sync>;

#[cfg(feature = "skills")]
#[derive(Clone)]
struct WorkerEventMetadata {
    skill_id: String,
    export_name: String,
    turn_id: String,
    tool_call_id: String,
}

#[cfg(feature = "skills")]
#[derive(Default)]
struct WorkerEventState {
    events: Vec<SkillEvent>,
    pending: std::collections::HashMap<String, (WorkerEventMetadata, Instant)>,
}

#[cfg(feature = "skills")]
impl WorkerEventState {
    fn injected(&mut self, skill_id: String, turn_id: String, tool_call_id: String) {
        self.events.push(worker_event(
            skill_id,
            turn_id,
            tool_call_id,
            None,
            None,
            SkillEventKind::Injected,
            None,
            None,
            None,
        ));
    }

    fn start(&mut self, id: String, metadata: WorkerEventMetadata, shape: String) {
        self.pending
            .insert(id.clone(), (metadata.clone(), Instant::now()));
        self.events.push(worker_event(
            metadata.skill_id,
            metadata.turn_id,
            metadata.tool_call_id,
            Some(id),
            Some(metadata.export_name),
            SkillEventKind::Invoked,
            None,
            None,
            Some(shape),
        ));
    }

    fn terminal(&mut self, id: &str, success: bool) {
        let Some((metadata, started)) = self.pending.remove(id) else {
            return;
        };
        self.events.push(worker_event(
            metadata.skill_id,
            metadata.turn_id,
            metadata.tool_call_id,
            Some(id.to_string()),
            Some(metadata.export_name),
            if success {
                SkillEventKind::Returned
            } else {
                SkillEventKind::Threw
            },
            Some(if success { "fulfilled" } else { "exception" }.into()),
            Some(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64),
            None,
        ));
    }

    fn finalize_pending(&mut self, outcome: &StepOutcome) {
        let pending = self.pending.keys().cloned().collect::<Vec<_>>();
        for id in pending {
            let Some((metadata, started)) = self.pending.remove(&id) else {
                continue;
            };
            let (kind, code) = match outcome {
                StepOutcome::Timeout => (SkillEventKind::TimedOut, "step_timeout"),
                StepOutcome::OutOfMemory => (SkillEventKind::Oom, "step_oom"),
                _ => (SkillEventKind::Threw, "step_failed"),
            };
            self.events.push(worker_event(
                metadata.skill_id,
                metadata.turn_id,
                metadata.tool_call_id,
                Some(id),
                Some(metadata.export_name),
                kind,
                Some(code.into()),
                Some(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64),
                None,
            ));
        }
    }
}

#[cfg(feature = "skills")]
#[allow(clippy::too_many_arguments)]
fn worker_event(
    skill_id: String,
    turn_id: String,
    tool_call_id: String,
    invocation_id: Option<String>,
    export_name: Option<String>,
    kind: SkillEventKind,
    outcome: Option<String>,
    latency_us: Option<u64>,
    argument_shape: Option<String>,
) -> SkillEvent {
    SkillEvent {
        invocation_id,
        skill_id,
        turn_id,
        tool_call_id: Some(tool_call_id),
        kind,
        export_name,
        outcome,
        latency_us,
        retrieval_score: None,
        retrieval_rank: None,
        query_fingerprint: None,
        index_generation: 0,
        evidence_complete: false,
        production: false,
        argument_shape,
        created_at: 0,
    }
}

struct WorkerSpawnResult {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
    stdout_truncated: bool,
    stderr_truncated: bool,
    signal: Option<String>,
}

impl<'js> IntoJs<'js> for WorkerSpawnResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("stdout", self.stdout)?;
        object.set("stderr", self.stderr)?;
        object.set("code", self.code)?;
        object.set("timed_out", self.timed_out)?;
        object.set("stdout_truncated", self.stdout_truncated)?;
        object.set("stderr_truncated", self.stderr_truncated)?;
        if let Some(signal) = self.signal {
            object.set("signal", signal)?;
        }
        Ok(object.into())
    }
}

#[cfg(feature = "sandbox")]
struct WorkerFetchResult {
    status: u16,
    text: String,
    truncated: bool,
    lossy: bool,
    location: Option<String>,
}

#[cfg(feature = "sandbox")]
impl<'js> IntoJs<'js> for WorkerFetchResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("status", self.status)?;
        object.set("text", self.text)?;
        object.set("truncated", self.truncated)?;
        object.set("lossy", self.lossy)?;
        if let Some(location) = self.location {
            object.set("location", location)?;
        }
        Ok(object.into())
    }
}

struct WorkerDirectoryEntry(DirectoryEntry);

impl<'js> IntoJs<'js> for WorkerDirectoryEntry {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("name", self.0.name)?;
        object.set(
            "kind",
            match self.0.kind {
                DirectoryEntryKind::File => "file",
                DirectoryEntryKind::Directory => "directory",
                DirectoryEntryKind::Symlink => "symlink",
            },
        )?;
        object.set("size", self.0.size)?;
        Ok(object.into())
    }
}

struct WorkerListDirResult {
    entries: Vec<DirectoryEntry>,
    truncated: bool,
    ignored: u32,
}

impl<'js> IntoJs<'js> for WorkerListDirResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set(
            "entries",
            self.entries
                .into_iter()
                .map(WorkerDirectoryEntry)
                .collect::<Vec<_>>(),
        )?;
        object.set("truncated", self.truncated)?;
        object.set("ignored", self.ignored)?;
        Ok(object.into())
    }
}

struct WorkerGlobResult {
    paths: Vec<String>,
    truncated: bool,
    ignored: u32,
}

impl<'js> IntoJs<'js> for WorkerGlobResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("paths", self.paths)?;
        object.set("truncated", self.truncated)?;
        object.set("ignored", self.ignored)?;
        Ok(object.into())
    }
}

struct WorkerGrepMatch(GrepMatch);

impl<'js> IntoJs<'js> for WorkerGrepMatch {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("path", self.0.path)?;
        object.set("line", self.0.line)?;
        object.set("text", self.0.text)?;
        Ok(object.into())
    }
}

struct WorkerReadLinesResult {
    lines: Vec<String>,
    eof: bool,
}

impl<'js> IntoJs<'js> for WorkerReadLinesResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("lines", self.lines)?;
        object.set("eof", self.eof)?;
        Ok(object.into())
    }
}

/// `from` is a 1-based line number, or negative for "the last -from lines"; `count` defaults to
/// the maximum and is required to be a positive integer otherwise.
fn parse_read_lines_range(from: f64, count: Option<f64>) -> Result<(i64, u32), EffectErrorCode> {
    let whole = |value: f64| value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15;
    if !whole(from) || from == 0.0 {
        return Err(EffectErrorCode::InvalidTarget);
    }
    let count = match count {
        None => READ_LINES_MAX_COUNT,
        Some(count) if whole(count) && count >= 1.0 => {
            if count > f64::from(READ_LINES_MAX_COUNT) {
                return Err(EffectErrorCode::TooLarge);
            }
            count as u32
        }
        Some(_) => return Err(EffectErrorCode::InvalidTarget),
    };
    Ok((from as i64, count))
}

struct WorkerGrepResult {
    matches: Vec<GrepMatch>,
    truncated: bool,
    skipped: GrepSkipped,
    ignored: u32,
}

impl<'js> IntoJs<'js> for WorkerGrepResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set(
            "matches",
            self.matches
                .into_iter()
                .map(WorkerGrepMatch)
                .collect::<Vec<_>>(),
        )?;
        object.set("truncated", self.truncated)?;
        object.set("ignored", self.ignored)?;
        let skipped = Object::new(ctx.clone())?;
        skipped.set("large", self.skipped.large)?;
        skipped.set("binary", self.skipped.binary)?;
        skipped.set("non_utf8", self.skipped.non_utf8)?;
        skipped.set("unreadable", self.skipped.unreadable)?;
        object.set("skipped", skipped)?;
        Ok(object.into())
    }
}

/// Pure (effect-free) helpers: `splitLines(text)` and `json_exact(text)`; see `pure_helpers.js`.
const PURE_HELPERS_JS: &str = include_str!("pure_helpers.js");

fn install_model_effect_globals(
    context: &Context,
    effects: ModelEffectDispatcher,
    spawn_available: bool,
    profile: ModelEffectProfile,
) -> rquickjs::Result<()> {
    context.with(|ctx| {
        let read_effects = effects.clone();
        let read_file = Function::new(ctx.clone(), move |ctx: Ctx<'_>, path: String| {
            validate_path(&path).map_err(|code| effect_error(&ctx, "read_file", code))?;
            super::memory::ensure_healthy(&ctx)?;
            match read_effects(EffectOperation::ReadFile { path }) {
                EffectResult::ReadFile { content } => Ok(content),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "read_file", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        let read_many_effects = effects.clone();
        let read_files = Function::new(ctx.clone(), move |ctx: Ctx<'_>, paths: Vec<String>| {
            if paths.len() > READ_FILES_MAX_PATHS {
                return Err(effect_error_detail(
                    &ctx,
                    "read_files",
                    EffectErrorCode::TooLarge,
                    Some("limit 256 paths per call; split into batches of 256"),
                ));
            }
            validate_read_files_paths(&paths)
                .map_err(|code| effect_error(&ctx, "read_files", code))?;
            super::memory::ensure_healthy(&ctx)?;
            match read_many_effects(EffectOperation::ReadFiles { paths }) {
                EffectResult::ReadFiles { contents } => Ok(contents),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "read_files", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        let read_lines_effects = effects.clone();
        let read_lines = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, path: String, from: f64, count: Opt<f64>| {
                validate_path(&path).map_err(|code| effect_error(&ctx, "read_lines", code))?;
                let (from, count) = parse_read_lines_range(from, count.0)
                    .map_err(|code| effect_error(&ctx, "read_lines", code))?;
                super::memory::ensure_healthy(&ctx)?;
                match read_lines_effects(EffectOperation::ReadLines { path, from, count }) {
                    EffectResult::ReadLines { lines, eof } => {
                        Ok(WorkerReadLinesResult { lines, eof })
                    }
                    EffectResult::Error(error) => {
                        Err(effect_error_from(&ctx, "read_lines", &error))
                    }
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        let list_effects = effects.clone();
        let list_dir = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, path: Opt<String>, options: Opt<Object<'_>>| {
                let path = path.0.unwrap_or_else(|| ".".to_string());
                validate_path(&path).map_err(|code| effect_error(&ctx, "list_dir", code))?;
                let include_ignored = parse_include_ignored_option(options.0.as_ref())
                    .map_err(|code| effect_error(&ctx, "list_dir", code))?;
                super::memory::ensure_healthy(&ctx)?;
                match list_effects(EffectOperation::ListDir {
                    path,
                    include_ignored,
                }) {
                    EffectResult::ListDir {
                        entries,
                        truncated,
                        ignored,
                    } => Ok(WorkerListDirResult {
                        entries,
                        truncated,
                        ignored,
                    }),
                    EffectResult::Error(error) => Err(effect_error_from(&ctx, "list_dir", &error)),
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        let glob_effects = effects.clone();
        let glob = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, pattern: String, options: Opt<Object<'_>>| {
                validate_discovery_pattern(&pattern)
                    .map_err(|code| effect_error(&ctx, "glob", code))?;
                let (path, include_ignored) = parse_glob_options(options.0.as_ref())
                    .map_err(|code| effect_error(&ctx, "glob", code))?;
                super::memory::ensure_healthy(&ctx)?;
                match glob_effects(EffectOperation::Glob {
                    path,
                    pattern,
                    include_ignored,
                }) {
                    EffectResult::Glob {
                        paths,
                        truncated,
                        ignored,
                    } => Ok(WorkerGlobResult {
                        paths,
                        truncated,
                        ignored,
                    }),
                    EffectResult::Error(error) => Err(effect_error_from(&ctx, "glob", &error)),
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        let grep_effects = effects.clone();
        let grep = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, pattern: String, options: Opt<Object<'_>>| {
                validate_discovery_pattern(&pattern)
                    .map_err(|code| effect_error(&ctx, "grep", code))?;
                let (path, options) = parse_grep_options(options.0.as_ref())
                    .map_err(|code| effect_error(&ctx, "grep", code))?;
                super::memory::ensure_healthy(&ctx)?;
                match grep_effects(EffectOperation::Grep {
                    path,
                    pattern,
                    options,
                }) {
                    EffectResult::Grep {
                        matches,
                        truncated,
                        skipped,
                        ignored,
                    } => Ok(WorkerGrepResult {
                        matches,
                        truncated,
                        skipped,
                        ignored,
                    }),
                    EffectResult::Error(error) => Err(effect_error_from(&ctx, "grep", &error)),
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        let write_effects = effects.clone();
        let write_file = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, path: String, content: String| {
                validate_path(&path).map_err(|code| effect_error(&ctx, "write_file", code))?;
                if content.len() > WRITE_FILE_MAX_BYTES {
                    return Err(effect_error(&ctx, "write_file", EffectErrorCode::TooLarge));
                }
                super::memory::ensure_healthy(&ctx)?;
                match write_effects(EffectOperation::WriteFile { path, content }) {
                    EffectResult::WriteFile => Ok(()),
                    EffectResult::Error(error) => {
                        Err(effect_error_from(&ctx, "write_file", &error))
                    }
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        #[cfg(feature = "sandbox")]
        let fetch = {
            let fetch_effects = effects.clone();
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, url: String, options: Opt<Object<'_>>| {
                    if url.is_empty() || url.contains('\0') || url.len() > FETCH_URL_MAX_BYTES {
                        return Err(effect_error(&ctx, "fetch", EffectErrorCode::InvalidTarget));
                    }
                    let (method, headers, body) = parse_fetch_options(options.0.as_ref())?;
                    super::memory::ensure_healthy(&ctx)?;
                    match fetch_effects(EffectOperation::Fetch {
                        url,
                        method,
                        headers,
                        body,
                    }) {
                        EffectResult::Fetch {
                            status,
                            body,
                            truncated,
                            lossy,
                            location,
                        } => Ok(WorkerFetchResult {
                            status,
                            text: body,
                            truncated,
                            lossy,
                            location,
                        }),
                        EffectResult::Error(error) => Err(effect_error_from(&ctx, "fetch", &error)),
                        _ => Err(rquickjs::Error::Unknown),
                    }
                },
            )?
        };
        ctx.globals().set("read_file", read_file)?;
        ctx.eval::<(), _>(PURE_HELPERS_JS)?;
        super::pack::install(&ctx)?;
        ctx.globals().set("read_lines", read_lines)?;
        ctx.globals().set("list_dir", list_dir)?;
        ctx.globals().set("grep", grep)?;
        if profile == ModelEffectProfile::Full {
            ctx.globals().set("read_files", read_files)?;
            ctx.globals().set("glob", glob)?;
            ctx.globals().set("write_file", write_file)?;
        }
        if profile == ModelEffectProfile::Full && spawn_available {
            let spawn_effects = effects.clone();
            let spawn = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>,
                      program: String,
                      arguments: Vec<String>,
                      options: Opt<Object<'_>>| {
                    validate_spawn(&program, &arguments)
                        .map_err(|code| effect_error(&ctx, "spawn", code))?;
                    let options = parse_spawn_options(options.0.as_ref())
                        .map_err(|code| effect_error(&ctx, "spawn", code))?;
                    super::memory::ensure_healthy(&ctx)?;
                    match spawn_effects(EffectOperation::Spawn {
                        program,
                        arguments,
                        options,
                    }) {
                        EffectResult::Spawn {
                            stdout,
                            stderr,
                            exit_code,
                            timed_out,
                            stdout_truncated,
                            stderr_truncated,
                            signal,
                        } => Ok(WorkerSpawnResult {
                            stdout,
                            stderr,
                            code: exit_code,
                            timed_out,
                            stdout_truncated,
                            stderr_truncated,
                            signal,
                        }),
                        EffectResult::Error(error) => Err(effect_error_from(&ctx, "spawn", &error)),
                        _ => Err(rquickjs::Error::Unknown),
                    }
                },
            )?;
            ctx.globals().set("spawn", spawn)?;
        }
        #[cfg(feature = "sandbox")]
        if profile == ModelEffectProfile::Full {
            ctx.globals().set("fetch", fetch)?;
        }
        Ok(())
    })
}

/// Result of `call_tool`: the tool's output (or its own error message when `ok` is false).
struct WorkerCallToolResult {
    ok: bool,
    text: String,
    truncated: bool,
}

impl<'js> IntoJs<'js> for WorkerCallToolResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let object = Object::new(ctx.clone())?;
        object.set("ok", self.ok)?;
        object.set("text", self.text)?;
        object.set("truncated", self.truncated)?;
        Ok(object.into())
    }
}

/// One item of a batch result as the script sees it: the usual result object, or
/// `{error: code, message}` for a denied or failed item.
enum WorkerBatchItem {
    #[cfg(feature = "sandbox")]
    Fetch(WorkerFetchResult),
    Spawn(WorkerSpawnResult),
    Error {
        code: &'static str,
        message: String,
    },
}

impl<'js> IntoJs<'js> for WorkerBatchItem {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        match self {
            #[cfg(feature = "sandbox")]
            Self::Fetch(result) => result.into_js(ctx),
            Self::Spawn(result) => result.into_js(ctx),
            Self::Error { code, message } => {
                let object = Object::new(ctx.clone())?;
                object.set("error", code)?;
                object.set("message", message)?;
                Ok(object.into())
            }
        }
    }
}

struct WorkerBatchResult(Vec<WorkerBatchItem>);

impl<'js> IntoJs<'js> for WorkerBatchResult {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let array = rquickjs::Array::new(ctx.clone())?;
        for (index, item) in self.0.into_iter().enumerate() {
            array.set(index, item.into_js(ctx)?)?;
        }
        Ok(array.into_value())
    }
}

fn batch_item_error(tool: &str, error: &super::protocol::EffectError) -> WorkerBatchItem {
    let (message, code) = effect_error_text(tool, error);
    WorkerBatchItem::Error { code, message }
}

/// Wraps the Rust `call_tool` dispatcher so the script's argument object is serialized by the
/// realm's own JSON before it reaches the parent (which re-validates it as a JSON object).
const CALL_TOOL_WRAPPER_JS: &str = "(function (dispatch) {\
  const stringify = JSON.stringify;\
  const isArray = Array.isArray;\
  return function call_tool(name, args) {\
    let json = '{}';\
    if (args !== undefined && args !== null) {\
      if (typeof args !== 'object' || isArray(args)) throw new TypeError('call_tool: args must be an object');\
      json = stringify(args);\
      if (typeof json !== 'string') json = '{}';\
    }\
    return dispatch(name, json);\
  };\
})";

/// Globals beyond the base set: `call_tool` (when the parent bound a tool server) and the batch
/// effects `fetch_all` / `spawn_all`, present exactly when `fetch` / `spawn` are. Each sends one
/// typed request; the parent authorizes it per item and under the same grant.
fn install_extended_effect_globals(
    context: &Context,
    effects: ModelEffectDispatcher,
    spawn_available: bool,
    call_tool_available: bool,
) -> rquickjs::Result<()> {
    context.with(|ctx| {
        if call_tool_available {
            let call_effects = effects.clone();
            let dispatch = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, name: String, arguments_json: String| {
                    if name.is_empty()
                        || name.len() > super::protocol::CALL_TOOL_NAME_MAX_BYTES
                        || name.contains('\0')
                    {
                        return Err(effect_error(
                            &ctx,
                            "call_tool",
                            EffectErrorCode::InvalidTarget,
                        ));
                    }
                    if arguments_json.len() > super::protocol::CALL_TOOL_ARGUMENTS_MAX_BYTES {
                        return Err(effect_error(&ctx, "call_tool", EffectErrorCode::TooLarge));
                    }
                    super::memory::ensure_healthy(&ctx)?;
                    match call_effects(EffectOperation::CallTool {
                        name,
                        arguments_json,
                    }) {
                        EffectResult::CallTool {
                            ok,
                            text,
                            truncated,
                        } => Ok(WorkerCallToolResult {
                            ok,
                            text,
                            truncated,
                        }),
                        EffectResult::Error(error) => {
                            Err(effect_error_from(&ctx, "call_tool", &error))
                        }
                        _ => Err(rquickjs::Error::Unknown),
                    }
                },
            )?;
            let wrapper: Function = ctx.eval(CALL_TOOL_WRAPPER_JS)?;
            let call_tool: Function = wrapper.call((dispatch,))?;
            ctx.globals().set("call_tool", call_tool)?;
        }
        #[cfg(feature = "sandbox")]
        {
            let fetch_effects = effects.clone();
            let fetch_all = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, requests: Vec<Object<'_>>| {
                    if requests.is_empty() || requests.len() > super::protocol::MAX_BATCH_ITEMS {
                        return Err(effect_error(
                            &ctx,
                            "fetch_all",
                            EffectErrorCode::InvalidTarget,
                        ));
                    }
                    let mut items = Vec::with_capacity(requests.len());
                    for request in &requests {
                        let url = request
                            .get::<_, Option<String>>("url")
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        if url.is_empty() || url.contains('\0') || url.len() > FETCH_URL_MAX_BYTES {
                            return Err(effect_error(
                                &ctx,
                                "fetch_all",
                                EffectErrorCode::InvalidTarget,
                            ));
                        }
                        let (method, headers, body) =
                            parse_fetch_options_with(Some(request), true)?;
                        items.push(super::protocol::FetchBatchItem {
                            url,
                            method,
                            headers,
                            body,
                        });
                    }
                    super::memory::ensure_healthy(&ctx)?;
                    match fetch_effects(EffectOperation::FetchAll { requests: items }) {
                        EffectResult::FetchAll { items } => {
                            let mut converted = Vec::with_capacity(items.len());
                            for item in items {
                                converted.push(match item {
                                    EffectResult::Fetch {
                                        status,
                                        body,
                                        truncated,
                                        lossy,
                                        location,
                                    } => WorkerBatchItem::Fetch(WorkerFetchResult {
                                        status,
                                        text: body,
                                        truncated,
                                        lossy,
                                        location,
                                    }),
                                    EffectResult::Error(error) => batch_item_error("fetch", &error),
                                    _ => return Err(rquickjs::Error::Unknown),
                                });
                            }
                            Ok(WorkerBatchResult(converted))
                        }
                        EffectResult::Error(error) => {
                            Err(effect_error_from(&ctx, "fetch_all", &error))
                        }
                        _ => Err(rquickjs::Error::Unknown),
                    }
                },
            )?;
            ctx.globals().set("fetch_all", fetch_all)?;
        }
        if spawn_available {
            let spawn_effects = effects.clone();
            let spawn_all = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, commands: Vec<Object<'_>>| {
                    if commands.is_empty() || commands.len() > super::protocol::MAX_BATCH_ITEMS {
                        return Err(effect_error(
                            &ctx,
                            "spawn_all",
                            EffectErrorCode::InvalidTarget,
                        ));
                    }
                    let mut items = Vec::with_capacity(commands.len());
                    for command in &commands {
                        for key in command.keys::<String>() {
                            let key = key?;
                            if !matches!(key.as_str(), "program" | "args" | "options") {
                                return Err(effect_error(
                                    &ctx,
                                    "spawn_all",
                                    EffectErrorCode::InvalidTarget,
                                ));
                            }
                        }
                        let program = command
                            .get::<_, Option<String>>("program")
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        let arguments = command
                            .get::<_, Option<Vec<String>>>("args")
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        validate_spawn(&program, &arguments)
                            .map_err(|code| effect_error(&ctx, "spawn_all", code))?;
                        let options = command
                            .get::<_, Option<Object<'_>>>("options")
                            .ok()
                            .flatten();
                        let options = parse_spawn_options(options.as_ref())
                            .map_err(|code| effect_error(&ctx, "spawn_all", code))?;
                        items.push(super::protocol::SpawnBatchItem {
                            program,
                            arguments,
                            options,
                        });
                    }
                    super::memory::ensure_healthy(&ctx)?;
                    match spawn_effects(EffectOperation::SpawnAll { commands: items }) {
                        EffectResult::SpawnAll { items } => {
                            let mut converted = Vec::with_capacity(items.len());
                            for item in items {
                                converted.push(match item {
                                    EffectResult::Spawn {
                                        stdout,
                                        stderr,
                                        exit_code,
                                        timed_out,
                                        stdout_truncated,
                                        stderr_truncated,
                                        signal,
                                    } => WorkerBatchItem::Spawn(WorkerSpawnResult {
                                        stdout,
                                        stderr,
                                        code: exit_code,
                                        timed_out,
                                        stdout_truncated,
                                        stderr_truncated,
                                        signal,
                                    }),
                                    EffectResult::Error(error) => batch_item_error("spawn", &error),
                                    _ => return Err(rquickjs::Error::Unknown),
                                });
                            }
                            Ok(WorkerBatchResult(converted))
                        }
                        EffectResult::Error(error) => {
                            Err(effect_error_from(&ctx, "spawn_all", &error))
                        }
                        _ => Err(rquickjs::Error::Unknown),
                    }
                },
            )?;
            ctx.globals().set("spawn_all", spawn_all)?;
        }
        Ok(())
    })
}

fn install_session_state_globals(
    context: &Context,
    effects: ModelEffectDispatcher,
    result_wrapper: Persistent<Function<'static>>,
    scratch_put_wrapper: Persistent<Function<'static>>,
    scratch_get_wrapper: Persistent<Function<'static>>,
) -> rquickjs::Result<()> {
    context.with(|ctx| {
        let result_effects = effects.clone();
        let result_dispatch = Function::new(ctx.clone(), move |ctx: Ctx<'_>, json: String| {
            if json.len() > STRUCTURED_RESULT_MAX_BYTES {
                return Err(effect_error(&ctx, "result", EffectErrorCode::TooLarge));
            }
            super::memory::ensure_healthy(&ctx)?;
            match result_effects(EffectOperation::Result { json }) {
                EffectResult::ResultAccepted { .. } => Ok(()),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "result", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        let result: Function = result_wrapper.restore(&ctx)?.call((result_dispatch,))?;

        let put_effects = effects.clone();
        let scratch_put_dispatch = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String, json: String| {
                validate_scratch_key_worker(&key)
                    .map_err(|code| effect_error(&ctx, "scratch_put", code))?;
                if json.len() > SCRATCH_VALUE_MAX_BYTES {
                    return Err(effect_error(&ctx, "scratch_put", EffectErrorCode::TooLarge));
                }
                super::memory::ensure_healthy(&ctx)?;
                match put_effects(EffectOperation::ScratchPut { key, json }) {
                    EffectResult::ScratchPut => Ok(()),
                    EffectResult::Error(error) => {
                        Err(effect_error_from(&ctx, "scratch_put", &error))
                    }
                    _ => Err(rquickjs::Error::Unknown),
                }
            },
        )?;
        let scratch_put: Function = scratch_put_wrapper
            .restore(&ctx)?
            .call((scratch_put_dispatch,))?;

        let get_effects = effects.clone();
        let scratch_get_dispatch = Function::new(ctx.clone(), move |ctx: Ctx<'_>, key: String| {
            validate_scratch_key_worker(&key)
                .map_err(|code| effect_error(&ctx, "scratch_get", code))?;
            super::memory::ensure_healthy(&ctx)?;
            match get_effects(EffectOperation::ScratchGet { key }) {
                EffectResult::ScratchGet { json } => Ok(json),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "scratch_get", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        let scratch_get: Function = scratch_get_wrapper
            .restore(&ctx)?
            .call((scratch_get_dispatch,))?;

        let delete_effects = effects.clone();
        let scratch_delete = Function::new(ctx.clone(), move |ctx: Ctx<'_>, key: String| {
            validate_scratch_key_worker(&key)
                .map_err(|code| effect_error(&ctx, "scratch_delete", code))?;
            super::memory::ensure_healthy(&ctx)?;
            match delete_effects(EffectOperation::ScratchDelete { key }) {
                EffectResult::ScratchDelete { existed } => Ok(existed),
                EffectResult::Error(error) => {
                    Err(effect_error_from(&ctx, "scratch_delete", &error))
                }
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        let scratch_keys = Function::new(ctx.clone(), move |ctx: Ctx<'_>| {
            super::memory::ensure_healthy(&ctx)?;
            match effects(EffectOperation::ScratchKeys) {
                EffectResult::ScratchKeys { keys } => Ok(keys),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "scratch_keys", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;

        ctx.globals().set("result", result)?;
        ctx.globals().set("scratch_put", scratch_put)?;
        ctx.globals().set("scratch_get", scratch_get)?;
        ctx.globals().set("scratch_delete", scratch_delete)?;
        ctx.globals().set("scratch_keys", scratch_keys)?;
        Ok(())
    })
}

fn validate_scratch_key_worker(key: &str) -> Result<(), EffectErrorCode> {
    if key.is_empty()
        || key.len() > SCRATCH_KEY_MAX_BYTES
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(EffectErrorCode::InvalidTarget);
    }
    Ok(())
}

#[cfg(feature = "skills")]
fn install_proposal_global(
    context: &Context,
    effects: ModelEffectDispatcher,
) -> rquickjs::Result<()> {
    context.with(|ctx| {
        let propose_skill = Function::new(ctx.clone(), move |ctx: Ctx<'_>, draft: Object<'_>| {
            let proposal = super::skills::proposal::JsProposal::from_object(&draft)
                .map_err(|_| effect_error(&ctx, "propose_skill", EffectErrorCode::InvalidTarget))?;
            super::memory::ensure_healthy(&ctx)?;
            match effects(EffectOperation::ProposeSkill {
                draft: proposal.into(),
            }) {
                EffectResult::ProposalAccepted {
                    skill_id,
                    proposal_id,
                    status,
                    report_id,
                } => serde_json::to_string(&serde_json::json!({
                    "id": skill_id,
                    "proposal_id": proposal_id,
                    "status": status.as_str(),
                    "report_id": report_id,
                }))
                .map_err(|_| effect_error(&ctx, "propose_skill", EffectErrorCode::BackendFailure)),
                EffectResult::Error(error) => Err(effect_error_from(&ctx, "propose_skill", &error)),
                _ => Err(rquickjs::Error::Unknown),
            }
        })?;
        ctx.globals().set("propose_skill", propose_skill)
    })
}

fn validate_path(path: &str) -> Result<(), EffectErrorCode> {
    if path.is_empty() || path.contains('\0') || path.len() > EFFECT_PATH_MAX_BYTES {
        Err(EffectErrorCode::InvalidTarget)
    } else {
        Ok(())
    }
}

fn validate_read_files_paths(paths: &[String]) -> Result<(), EffectErrorCode> {
    if paths.is_empty() {
        return Err(EffectErrorCode::InvalidTarget);
    }
    if paths.len() > READ_FILES_MAX_PATHS {
        return Err(EffectErrorCode::TooLarge);
    }
    let mut total = 0_usize;
    for path in paths {
        validate_path(path)?;
        total = total
            .checked_add(path.len())
            .ok_or(EffectErrorCode::TooLarge)?;
        if total > READ_FILES_MAX_PATH_BYTES {
            return Err(EffectErrorCode::TooLarge);
        }
    }
    Ok(())
}

fn validate_discovery_pattern(pattern: &str) -> Result<(), EffectErrorCode> {
    if pattern.is_empty() || pattern.contains('\0') || pattern.len() > DISCOVERY_PATTERN_MAX_BYTES {
        Err(EffectErrorCode::InvalidTarget)
    } else {
        Ok(())
    }
}

/// `list_dir(path, {include_ignored?})`: the only option; unknown keys are refused.
fn parse_include_ignored_option(options: Option<&Object<'_>>) -> Result<bool, EffectErrorCode> {
    let Some(options) = options else {
        return Ok(false);
    };
    for key in options.keys::<String>() {
        let key = key.map_err(|_| EffectErrorCode::InvalidTarget)?;
        if key != "include_ignored" {
            return Err(EffectErrorCode::InvalidTarget);
        }
    }
    Ok(options
        .get::<_, Option<bool>>("include_ignored")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or(false))
}

fn parse_glob_options(options: Option<&Object<'_>>) -> Result<(String, bool), EffectErrorCode> {
    let Some(options) = options else {
        return Ok((".".to_string(), false));
    };
    for key in options.keys::<String>() {
        let key = key.map_err(|_| EffectErrorCode::InvalidTarget)?;
        if !matches!(key.as_str(), "path" | "include_ignored") {
            return Err(EffectErrorCode::InvalidTarget);
        }
    }
    let path = options
        .get::<_, Option<String>>("path")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or_else(|| ".".to_string());
    validate_path(&path)?;
    let include_ignored = options
        .get::<_, Option<bool>>("include_ignored")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or(false);
    Ok((path, include_ignored))
}

fn parse_grep_options(
    options: Option<&Object<'_>>,
) -> Result<(String, GrepOptions), EffectErrorCode> {
    let Some(options) = options else {
        return Ok((".".to_string(), GrepOptions::default()));
    };
    for key in options.keys::<String>() {
        let key = key.map_err(|_| EffectErrorCode::InvalidTarget)?;
        if !matches!(
            key.as_str(),
            "path" | "include" | "case_sensitive" | "include_ignored"
        ) {
            return Err(EffectErrorCode::InvalidTarget);
        }
    }
    let path = options
        .get::<_, Option<String>>("path")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or_else(|| ".".to_string());
    validate_path(&path)?;
    let include = options
        .get::<_, Option<String>>("include")
        .map_err(|_| EffectErrorCode::InvalidTarget)?;
    if let Some(include) = &include {
        validate_discovery_pattern(include)?;
    }
    let case_sensitive = options
        .get::<_, Option<bool>>("case_sensitive")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or(true);
    let include_ignored = options
        .get::<_, Option<bool>>("include_ignored")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
        .unwrap_or(false);
    Ok((
        path,
        GrepOptions {
            include,
            case_sensitive,
            include_ignored,
        },
    ))
}

fn validate_spawn(program: &str, arguments: &[String]) -> Result<(), EffectErrorCode> {
    if program.is_empty()
        || program.contains('\0')
        || arguments.len() > SPAWN_ARGUMENT_MAX_COUNT
        || arguments.iter().any(|argument| argument.contains('\0'))
    {
        return Err(EffectErrorCode::InvalidTarget);
    }
    let total_bytes = arguments.iter().try_fold(program.len(), |total, argument| {
        total.checked_add(argument.len())
    });
    if total_bytes.is_none_or(|total| total > SPAWN_ARGUMENTS_MAX_BYTES) {
        Err(EffectErrorCode::TooLarge)
    } else {
        Ok(())
    }
}

/// `spawn(program, args, {cwd?, env?, stdin?, timeout_ms?})`. Shape checks only; the parent
/// re-validates every field and decides authority (cwd root, env names, bounds).
fn parse_spawn_options(options: Option<&Object<'_>>) -> Result<SpawnOptions, EffectErrorCode> {
    let Some(options) = options else {
        return Ok(SpawnOptions::default());
    };
    for key in options.keys::<String>() {
        let key = key.map_err(|_| EffectErrorCode::InvalidTarget)?;
        if !matches!(key.as_str(), "cwd" | "env" | "stdin" | "timeout_ms") {
            return Err(EffectErrorCode::InvalidTarget);
        }
    }
    let cwd = options
        .get::<_, Option<String>>("cwd")
        .map_err(|_| EffectErrorCode::InvalidTarget)?;
    if let Some(cwd) = &cwd {
        validate_path(cwd)?;
    }
    let mut env = Vec::new();
    if let Some(object) = options
        .get::<_, Option<Object<'_>>>("env")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
    {
        for property in object.props::<String, String>() {
            let (name, value) = property.map_err(|_| EffectErrorCode::InvalidTarget)?;
            if env.len() == SPAWN_ENV_MAX_COUNT {
                return Err(EffectErrorCode::TooLarge);
            }
            env.push(SpawnEnvVar { name, value });
        }
    }
    let stdin = options
        .get::<_, Option<String>>("stdin")
        .map_err(|_| EffectErrorCode::InvalidTarget)?;
    if stdin
        .as_ref()
        .is_some_and(|stdin| stdin.len() > SPAWN_STDIN_MAX_BYTES)
    {
        return Err(EffectErrorCode::TooLarge);
    }
    let timeout_ms = match options
        .get::<_, Option<f64>>("timeout_ms")
        .map_err(|_| EffectErrorCode::InvalidTarget)?
    {
        None => None,
        Some(value)
            if value.fract() == 0.0 && (1.0..=f64::from(SPAWN_TIMEOUT_MAX_MS)).contains(&value) =>
        {
            Some(value as u32)
        }
        Some(_) => return Err(EffectErrorCode::InvalidTarget),
    };
    Ok(SpawnOptions {
        cwd,
        env,
        stdin,
        timeout_ms,
    })
}

#[cfg(feature = "sandbox")]
fn parse_fetch_options(
    options: Option<&Object<'_>>,
) -> rquickjs::Result<(HttpMethod, Vec<HttpHeader>, Option<String>)> {
    parse_fetch_options_with(options, false)
}

/// `allow_url` admits the `url` key of a `fetch_all` item (read separately by the caller).
#[cfg(feature = "sandbox")]
fn parse_fetch_options_with(
    options: Option<&Object<'_>>,
    allow_url: bool,
) -> rquickjs::Result<(HttpMethod, Vec<HttpHeader>, Option<String>)> {
    let Some(options) = options else {
        return Ok((HttpMethod::Get, Vec::new(), None));
    };
    for key in options.keys::<String>() {
        let key = key?;
        if !(matches!(key.as_str(), "method" | "headers" | "body") || allow_url && key == "url") {
            return Err(rquickjs::Error::new_from_js_message(
                "fetch options",
                "fetch",
                format!("unsupported field '{key}'"),
            ));
        }
    }
    let method = options
        .get::<_, Option<String>>("method")?
        .unwrap_or_else(|| "GET".into())
        .to_ascii_uppercase();
    let method = match method.as_str() {
        "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        _ => {
            return Err(rquickjs::Error::new_from_js_message(
                "fetch options",
                "fetch",
                "method must be GET or POST",
            ));
        }
    };
    let mut headers = Vec::new();
    let mut header_bytes = 0_usize;
    if let Some(object) = options.get::<_, Option<Object<'_>>>("headers")? {
        for property in object.props::<String, String>() {
            let (name, value) = property?;
            if headers.len() == FETCH_REQUEST_HEADER_MAX_COUNT {
                return Err(fetch_options_error(
                    "request headers exceed the configured limit",
                ));
            }
            reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| fetch_options_error("invalid header name"))?;
            reqwest::header::HeaderValue::from_str(&value)
                .map_err(|_| fetch_options_error("invalid header value"))?;
            header_bytes = header_bytes
                .checked_add(name.len())
                .and_then(|total| total.checked_add(value.len()))
                .ok_or_else(|| {
                    fetch_options_error("request headers exceed the configured limit")
                })?;
            if header_bytes > FETCH_REQUEST_HEADER_MAX_BYTES {
                return Err(fetch_options_error(
                    "request headers exceed the configured limit",
                ));
            }
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "proxy-connection"
                    | "upgrade"
                    | "te"
                    | "proxy-authorization"
                    | "authorization"
                    | "cookie"
                    | "forwarded"
                    | "x-forwarded-for"
                    | "x-forwarded-host"
                    | "x-forwarded-proto"
                    | "x-real-ip"
                    | "via"
            ) {
                return Err(fetch_options_error(format!(
                    "header '{lower}' is controlled by the host"
                )));
            }
            headers.push(HttpHeader { name, value });
        }
    }
    let body = options.get::<_, Option<String>>("body")?;
    if body
        .as_ref()
        .is_some_and(|body| body.len() > FETCH_REQUEST_BODY_MAX_BYTES)
    {
        return Err(rquickjs::Error::new_from_js_message(
            "fetch options",
            "fetch",
            "request body exceeds the configured limit",
        ));
    }
    if method == HttpMethod::Get && body.is_some() {
        return Err(rquickjs::Error::new_from_js_message(
            "fetch options",
            "fetch",
            "GET requests cannot have a body",
        ));
    }
    Ok((method, headers, body))
}

#[cfg(feature = "sandbox")]
fn fetch_options_error(message: impl Into<String>) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("fetch options", "fetch", message.into())
}

pub(super) fn effect_error_from(
    ctx: &Ctx<'_>,
    tool: &str,
    error: &super::protocol::EffectError,
) -> rquickjs::Error {
    let (message, code) = effect_error_text(tool, error);
    throw_effect_exception(ctx, &message, code, error.index)
}

/// The exact message and closed `code` a direct effect global throws for `error`.
/// Skill boundaries reuse it so a denial reads the same wherever it surfaces.
pub(super) fn effect_error_text(
    tool: &str,
    error: &super::protocol::EffectError,
) -> (String, &'static str) {
    let detail = match error.reason {
        Some(DenialReason::NoConfiguredRoots) if tool == "write_file" => {
            Some("no js-write-roots configured")
        }
        Some(DenialReason::NoConfiguredRoots) => Some("no js-read-roots configured"),
        Some(DenialReason::OutsideRoots) if tool == "write_file" => {
            Some("outside configured roots; path is outside the allowed write roots")
        }
        Some(DenialReason::OutsideRoots) => {
            Some("outside configured roots; path is outside the allowed read roots")
        }
        Some(DenialReason::PermissionDenied) => Some("permission denied"),
        Some(DenialReason::ScratchEntryLimit) => Some(
            "the scratch store already holds 128 entries; remove one with scratch_delete(key) (list them with scratch_keys())",
        ),
        Some(DenialReason::ScratchByteLimit) => Some(
            "the scratch store would exceed its 4 MiB total; remove entries with scratch_delete(key) (list them with scratch_keys())",
        ),
        Some(DenialReason::UnreadOverwrite) => Some(
            "existing file was not fully read in this session; read the whole current file with the read tool first, or write a new path",
        ),
        None => None,
    };
    effect_error_message(tool, error.code, detail)
}

/// Model-facing remedy for a known effect failure: names the limit or the alternative to try.
/// Static text only; never derived from the script, its paths or file contents.
fn effect_hint(tool: &str, code: &str) -> Option<String> {
    let fixed = |text: &str| Some(text.to_owned());
    match (tool, code) {
        ("read_file", "too_large") => {
            fixed("limit 1 MiB; use read_lines(path, from, count) or grep() for large files")
        }
        ("read_lines", "too_large") => Some(format!(
            "count max {READ_LINES_MAX_COUNT}, scan max {} MiB per call; read a smaller from/count range or use grep()",
            READ_LINES_MAX_SCAN_BYTES / (1024 * 1024)
        )),
        ("read_files", "too_large") => fixed(
            "limits: 256 paths, 1 MiB per file, 6 MiB total; read fewer files per call or use grep()",
        ),
        ("write_file", "too_large") => fixed("limit 1 MiB per write"),
        ("write_file", "not_found" | "invalid_target") => fixed(
            "parent directories are created for you; check the path is inside the write roots and no component is a symlink or a file",
        ),
        ("write_file", "not_text") => fixed(
            "the existing file is not UTF-8 text, so write_file cannot replace it; write a new path or use the shell tool",
        ),
        ("read_file" | "read_files", "not_text") => fixed(
            "not UTF-8 text (UTF-16 with a BOM is decoded); use read_lines() or grep(), which decode lossily",
        ),
        ("read_files", "invalid_target" | "not_found" | "is_directory" | "denied") => fixed(
            "e.index is the position of the failing path in the array; drop it or read it with read_file()",
        ),
        ("fetch", "too_large") => fixed(
            "request failed before a body was returned (headers or request over their limits); oversized bodies are cut and flagged truncated",
        ),
        ("fetch", "invalid_target") => fixed(
            "url must be an absolute http(s) URL; custom headers must not be host-controlled ones",
        ),
        ("fetch", "dns_failed") => {
            fixed("the host name did not resolve; check the spelling of the URL's host")
        }
        ("fetch", "backend_failure") => fixed(
            "transport error, TLS failure, timeout or unsupported Content-Encoding; retry once or use another URL",
        ),
        ("fetch", "denied") => fixed(
            "the URL, its resolved address or a permission rule was refused; redirects are returned as status 3xx with location, not followed",
        ),
        ("spawn", "invalid_target" | "denied") => fixed(
            "check program, cwd (must be inside the workspace) and env names (no secrets, no LD_/DYLD_ names)",
        ),
        ("spawn", "too_large") => Some(format!(
            "causes: program binary over {} MiB, or more than {SPAWN_ARGUMENT_MAX_COUNT} arguments; use the shell tool instead",
            crate::extras::js::broker::MAX_SPAWN_EXECUTABLE_BYTES / (1024 * 1024)
        )),
        ("grep", "invalid_target" | "not_found") => {
            fixed("path must be an existing directory or regular file; use include to filter files")
        }
        ("glob" | "list_dir", "invalid_target" | "not_found") => {
            fixed("path must be a directory; use include for files, or read_file")
        }
        _ => None,
    }
}

fn effect_error(ctx: &Ctx<'_>, tool: &'static str, code: EffectErrorCode) -> rquickjs::Error {
    effect_error_detail(ctx, tool, code, None)
}

fn effect_error_detail(
    ctx: &Ctx<'_>,
    tool: &'static str,
    code: EffectErrorCode,
    detail: Option<&str>,
) -> rquickjs::Error {
    let (message, code) = effect_error_message(tool, code, detail);
    throw_effect_exception(ctx, &message, code, None)
}

fn effect_error_message(
    tool: &str,
    code: EffectErrorCode,
    detail: Option<&str>,
) -> (String, &'static str) {
    let code = match code {
        EffectErrorCode::Denied => "denied",
        EffectErrorCode::CapabilityDenied => "capability_denied",
        EffectErrorCode::InvalidTarget => "invalid_target",
        EffectErrorCode::NotFound => "not_found",
        EffectErrorCode::IsDirectory => "is_directory",
        EffectErrorCode::Cancelled => "cancelled",
        EffectErrorCode::TimedOut => "timed_out",
        EffectErrorCode::TooLarge => "too_large",
        EffectErrorCode::BackendFailure => "backend_failure",
        EffectErrorCode::AuditFailure => "audit_failure",
        EffectErrorCode::OutcomeUnknown => "outcome_unknown",
        EffectErrorCode::NotText => "not_text",
        EffectErrorCode::DnsFailed => "dns_failed",
    };
    let hint = effect_hint(tool, code);
    let message = match (detail, hint) {
        (Some(detail), _) => format!("js/{tool}: {code} ({detail})"),
        (None, Some(hint)) => format!("{tool}: {code} ({hint})"),
        (None, None) => format!("{tool}: {code}"),
    };
    (message, code)
}

/// A fresh `Error` carrying `message` as an own, non-enumerable data property.
///
/// `Exception::from_message` assigns `message` through the prototype chain. quickjs-ng creates
/// the error without an own `message`, so inside a hardened skill realm (frozen
/// `Error.prototype`) that assignment would be refused. Defining the own property works in
/// every realm and matches the shape of a script-created error.
#[allow(unsafe_code)]
pub(super) fn new_error_exception<'js>(
    ctx: &Ctx<'js>,
    message: &str,
) -> rquickjs::Result<Exception<'js>> {
    // SAFETY: `JS_NewError` returns an owned value of this context, or the exception marker.
    let raw = unsafe { rquickjs::qjs::JS_NewError(ctx.as_raw().as_ptr()) };
    if unsafe { rquickjs::qjs::JS_IsException(raw) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: ownership of `raw` transfers to the `Value`, which releases it on drop.
    let value = unsafe { Value::from_raw(ctx.clone(), raw) };
    let object = value.into_object().ok_or(rquickjs::Error::Unknown)?;
    object.prop(
        "message",
        rquickjs::object::Property::from(message)
            .writable()
            .configurable(),
    )?;
    Exception::from_object(object).ok_or(rquickjs::Error::Unknown)
}

fn throw_effect_exception(
    ctx: &Ctx<'_>,
    message: &str,
    code: &'static str,
    index: Option<u32>,
) -> rquickjs::Error {
    let Ok(exception) = new_error_exception(ctx, message) else {
        return rquickjs::Error::Unknown;
    };
    if exception.as_object().prop("code", code).is_err() {
        return rquickjs::Error::Unknown;
    }
    // Position in the script's own request array, never target data.
    if let Some(index) = index
        && exception.as_object().prop("index", index).is_err()
    {
        return rquickjs::Error::Unknown;
    }
    exception.throw()
}

#[cfg(test)]
mod effect_error_tests {
    use super::*;

    #[test]
    fn spawn_too_large_hint_names_causes_and_shell_alternative() {
        let hint = effect_hint("spawn", "too_large").expect("spawn too_large hint");
        assert!(hint.contains("64 MiB"), "{hint}");
        assert!(hint.contains("4096 arguments"), "{hint}");
        assert!(hint.contains("shell tool"), "{hint}");
        assert!(effect_hint("spawn", "timed_out").is_none());
    }

    #[test]
    fn effect_dispatch_rejects_caught_oom_without_waiting_for_an_interrupt() {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        let calls = Rc::new(std::cell::Cell::new(0));
        let observed = calls.clone();
        let effects = Rc::new(move |_| {
            observed.set(observed.get() + 1);
            EffectResult::ReadFile {
                content: "ok".into(),
            }
        }) as ModelEffectDispatcher;
        install_model_effect_globals(&context, effects, false, ModelEffectProfile::Full).unwrap();
        context.with(|ctx| {
            assert_eq!(ctx.eval::<String, _>("read_file('before')").unwrap(), "ok");
            // Deliberately no interrupt handler: the dispatch boundary must independently refuse
            // an effect once an allocation has failed, without waiting for the next poll.
            // quickjs-ng (rquickjs 0.15) makes the out-of-memory InternalError uncatchable, so a
            // script's own try/catch can no longer swallow it and run on; the host takes the
            // exception instead and the same context is then asked for an effect.
            assert!(matches!(
                ctx.eval::<bool, _>("try { new ArrayBuffer(128 * 1024 * 1024); } catch (_) {} try { read_file('after'); } catch (_) {} true"),
                Err(rquickjs::Error::Exception)
            ));
            assert!(ctx.catch().is_object());
            assert!(ctx.eval::<String, _>("read_file('after')").is_err());
            let _ = ctx.catch();
        });
        assert_eq!(calls.get(), 1);
        assert!(runtime.allocation_failed());
    }

    #[test]
    fn read_only_profile_installs_only_the_three_read_effect_globals() {
        let runtime = Runtime::new().expect("create runtime");
        let context = Context::full(&runtime).expect("create context");
        let effects = Rc::new(|_| -> EffectResult {
            panic!("global-shape test must not dispatch an effect")
        }) as ModelEffectDispatcher;
        install_model_effect_globals(&context, effects, true, ModelEffectProfile::ReadOnly)
            .expect("install read-only effect globals");

        let observed = context
            .with(|ctx| {
                ctx.eval::<String, _>(
                    "JSON.stringify({\
                       read_file: typeof read_file, \
                       list_dir: typeof list_dir, \
                       grep: typeof grep, \
                       read_files: typeof read_files, \
                       glob: typeof glob, \
                       write_file: typeof write_file, \
                       fetch: typeof fetch, \
                       spawn: typeof spawn, \
                       result: typeof result, \
                       scratch_put: typeof scratch_put, \
                       scratch_get: typeof scratch_get\
                     })",
                )
            })
            .expect("inspect read-only globals");
        let observed: serde_json::Value = serde_json::from_str(&observed).unwrap();
        for name in ["read_file", "list_dir", "grep"] {
            assert_eq!(observed[name], "function", "{name}");
        }
        for name in [
            "read_files",
            "glob",
            "write_file",
            "fetch",
            "spawn",
            "result",
            "scratch_put",
            "scratch_get",
        ] {
            assert_eq!(observed[name], "undefined", "{name}");
        }
    }

    #[test]
    fn discovery_globals_return_typed_bounded_shapes_and_forward_options() {
        let runtime = Runtime::new().expect("create runtime");
        let context = Context::full(&runtime).expect("create context");
        let observed_operations = Rc::new(std::cell::RefCell::new(Vec::new()));
        let calls = observed_operations.clone();
        let effects = Rc::new(move |operation: EffectOperation| {
            calls.borrow_mut().push(operation.clone());
            match operation {
                EffectOperation::ListDir { .. } => EffectResult::ListDir {
                    entries: vec![DirectoryEntry {
                        name: "src".into(),
                        kind: DirectoryEntryKind::Directory,
                        size: 0,
                    }],
                    truncated: false,
                    ignored: 0,
                },
                EffectOperation::Glob { .. } => EffectResult::Glob {
                    paths: vec!["src/main.rs".into()],
                    truncated: true,
                    ignored: 0,
                },
                EffectOperation::Grep { .. } => EffectResult::Grep {
                    matches: vec![GrepMatch {
                        path: "src/main.rs".into(),
                        line: 7,
                        text: "let needle = true;".into(),
                    }],
                    truncated: false,
                    skipped: GrepSkipped::default(),
                    ignored: 0,
                },
                _ => EffectResult::Error(super::super::protocol::EffectError::new(
                    EffectErrorCode::BackendFailure,
                )),
            }
        }) as ModelEffectDispatcher;
        install_model_effect_globals(&context, effects, true, ModelEffectProfile::Full)
            .expect("install effect globals");

        let value = context
            .with(|ctx| {
                ctx.eval::<String, _>(
                    "JSON.stringify({\
                       list: list_dir(), \
                       globbed: glob('**/*.rs', {path: 'src'}), \
                       matches: grep('needle', {path: 'src', include: '*.rs', case_sensitive: false}), \
                       defaults: grep('Needle')\
                     })",
                )
            })
            .expect("execute discovery globals");
        let value: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(value["list"]["entries"][0]["kind"], "directory");
        assert_eq!(value["globbed"]["paths"][0], "src/main.rs");
        assert_eq!(value["globbed"]["truncated"], true);
        assert_eq!(value["matches"]["matches"][0]["line"], 7);

        assert_eq!(
            *observed_operations.borrow(),
            vec![
                EffectOperation::ListDir {
                    path: ".".into(),
                    include_ignored: false,
                },
                EffectOperation::Glob {
                    path: "src".into(),
                    pattern: "**/*.rs".into(),
                    include_ignored: false,
                },
                EffectOperation::Grep {
                    path: "src".into(),
                    pattern: "needle".into(),
                    options: GrepOptions {
                        include: Some("*.rs".into()),
                        case_sensitive: false,
                        include_ignored: false,
                    },
                },
                EffectOperation::Grep {
                    path: ".".into(),
                    pattern: "Needle".into(),
                    options: GrepOptions::default(),
                },
            ]
        );
    }

    #[test]
    fn invalid_discovery_options_fail_before_dispatch() {
        let runtime = Runtime::new().expect("create runtime");
        let context = Context::full(&runtime).expect("create context");
        let calls = Rc::new(std::cell::Cell::new(0));
        let observed = calls.clone();
        let effects = Rc::new(move |_| {
            observed.set(observed.get() + 1);
            EffectResult::Error(super::super::protocol::EffectError::new(
                EffectErrorCode::BackendFailure,
            ))
        }) as ModelEffectDispatcher;
        install_model_effect_globals(&context, effects, true, ModelEffectProfile::Full)
            .expect("install effect globals");

        let code = context
            .with(|ctx| {
                ctx.eval::<String, _>(
                    "try { grep('x', {path: '.', surprise: true}) } \
                     catch (error) { error.code }",
                )
            })
            .expect("catch validation error");
        assert_eq!(code, "invalid_target");
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn denial_reasons_extend_the_message_without_changing_the_code() {
        for (reason, tool, expected) in [
            (
                DenialReason::NoConfiguredRoots,
                "read_file",
                "js/read_file: denied (no js-read-roots configured)",
            ),
            (
                DenialReason::NoConfiguredRoots,
                "write_file",
                "js/write_file: denied (no js-write-roots configured)",
            ),
            (
                DenialReason::OutsideRoots,
                "read_file",
                "js/read_file: denied (outside configured roots; path is outside the allowed read roots)",
            ),
        ] {
            let runtime = Runtime::new().expect("create runtime");
            let context = Context::full(&runtime).expect("create context");
            let effects = Rc::new(move |_| {
                EffectResult::Error(super::super::protocol::EffectError::denied(reason))
            }) as ModelEffectDispatcher;
            install_model_effect_globals(&context, effects, true, ModelEffectProfile::Full)
                .expect("install effect globals");
            let observed = context
                .with(|ctx| {
                    ctx.eval::<String, _>(format!(
                        "try {{ {tool}('fixture', 'x'); 'no' }} catch (e) {{ e.message + '|' + e.code }}"
                    ))
                })
                .expect("catch denial");
            assert_eq!(observed, format!("{expected}|denied"));
        }
    }

    #[test]
    fn parent_effect_failures_are_plain_errors_with_stable_codes() {
        for (code, expected) in [
            (EffectErrorCode::Denied, "denied"),
            (EffectErrorCode::NotFound, "not_found"),
            (EffectErrorCode::IsDirectory, "is_directory"),
            (EffectErrorCode::TooLarge, "too_large"),
        ] {
            let runtime = Runtime::new().expect("create runtime");
            let context = Context::full(&runtime).expect("create context");
            let effects = Rc::new(move |_| {
                EffectResult::Error(super::super::protocol::EffectError::new(code))
            }) as ModelEffectDispatcher;
            install_model_effect_globals(&context, effects, true, ModelEffectProfile::Full)
                .expect("install effect globals");

            let observed = context
                .with(|ctx| {
                    ctx.eval::<String, _>(
                        "Object.defineProperty(Error.prototype, 'code', { \
                           configurable: true, get() { return 'poisoned' }, \
                           set() { throw new Error('prototype setter called') } \
                         }); \
                         try { read_file('fixture'); 'not-thrown' } catch (error) { \
                         JSON.stringify({ \
                           isError: error instanceof Error, \
                           ownsCode: Object.prototype.hasOwnProperty.call(error, 'code'), \
                           name: error.name, \
                           message: error.message, \
                           code: error.code \
                         }) \
                         }",
                    )
                })
                .expect("catch parent effect error");
            let observed: serde_json::Value =
                serde_json::from_str(&observed).expect("parse caught error fields");

            assert_eq!(observed["isError"], true);
            assert_eq!(observed["ownsCode"], true);
            assert_eq!(observed["name"], "Error");
            let hint = if expected == "too_large" {
                " (limit 1 MiB; use read_lines(path, from, count) or grep() for large files)"
            } else {
                ""
            };
            assert_eq!(observed["message"], format!("read_file: {expected}{hint}"));
            assert_eq!(observed["code"], expected);
        }
    }

    #[test]
    fn local_size_validation_uses_too_large() {
        assert_eq!(
            validate_spawn("program", &["x".repeat(SPAWN_ARGUMENTS_MAX_BYTES)]),
            Err(EffectErrorCode::TooLarge)
        );
    }
}

/// Worker-owned revocation boundary for all invocation capabilities tied to one fresh runtime.
/// Dropping it covers timeout, protocol cancellation, panic unwinding, and worker recycle paths.
#[cfg(feature = "skills")]
pub(crate) struct WorkerCapabilityLifecycle {
    capabilities: InvocationCapabilityRuntime,
}

#[cfg(feature = "skills")]
impl WorkerCapabilityLifecycle {
    pub(crate) fn new(capabilities: InvocationCapabilityRuntime) -> Self {
        Self { capabilities }
    }
}

#[cfg(feature = "skills")]
impl Drop for WorkerCapabilityLifecycle {
    fn drop(&mut self) {
        self.capabilities.recycle();
    }
}

const CONSOLE_WRAPPER_SOURCE: &str = r#"
(emit => {
    const string = String;
    const stringify = JSON.stringify;
    const uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
    const slice = uncurryThis(String.prototype.slice);
    const charCodeAt = uncurryThis(String.prototype.charCodeAt);
    const maximum = 8192;
    function take(value, budget) {
        let bytes = 0;
        let end = 0;
        for (let index = 0; index < value.length; index += 1) {
            const unit = charCodeAt(value, index);
            let cost;
            if (unit <= 0x7f) cost = 1;
            else if (unit <= 0x7ff) cost = 2;
            else if (unit >= 0xd800 && unit <= 0xdbff && index + 1 < value.length) {
                const next = charCodeAt(value, index + 1);
                if (next >= 0xdc00 && next <= 0xdfff) { cost = 4; index += 1; }
                else cost = 3;
            } else cost = 3;
            if (bytes + cost > budget) break;
            bytes += cost;
            end = index + 1;
        }
        return slice(value, 0, end);
    }
    function byteLength(value) {
        let bytes = 0;
        for (let index = 0; index < value.length; index += 1) {
            const unit = charCodeAt(value, index);
            if (unit <= 0x7f) bytes += 1;
            else if (unit <= 0x7ff) bytes += 2;
            else if (unit >= 0xd800 && unit <= 0xdbff && index + 1 < value.length) {
                const next = charCodeAt(value, index + 1);
                if (next >= 0xdc00 && next <= 0xdfff) { bytes += 4; index += 1; }
                else bytes += 3;
            } else bytes += 3;
        }
        return bytes;
    }
    function render(value) {
        if (value === null || typeof value !== "object") return string(value);
        let encoded;
        try { encoded = stringify(value); } catch (_) {}
        let fallback;
        try { fallback = string(value); } catch (_) {
            return typeof encoded === "string" ? encoded : "<unprintable>";
        }
        if (typeof encoded === "string" && (encoded !== "{}" || fallback === "[object Object]")) {
            return encoded;
        }
        return fallback;
    }
    return (...values) => {
        let text = "";
        let remaining = maximum;
        let truncated = false;
        for (let index = 0; index < values.length; index += 1) {
            const part = render(values[index]);
            if (index !== 0) {
                if (remaining === 0) { truncated = true; break; }
                text += " ";
                remaining -= 1;
            }
            const bounded = take(part, remaining);
            text += bounded;
            remaining -= byteLength(bounded);
            if (bounded.length !== part.length) {
                truncated = true;
                break;
            }
        }
        emit(text, truncated);
    };
})
"#;

/// Bounds a string completion value to `MAX_RESULT_BYTES` (65536) UTF-8
/// bytes. An oversized string is cut at a code-point boundary and ends with a
/// visible marker that states its full size and the cap, so the model never
/// receives silently truncated text and never loses the whole value.
const STRING_GATE_SOURCE: &str = r#"
(() => {
    const uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
    const charCodeAt = uncurryThis(String.prototype.charCodeAt);
    const slice = uncurryThis(String.prototype.slice);
    const LIMIT = 65536;
    const BUDGET = LIMIT - 512;
    return value => {
        let bytes = 0;
        let cut = -1;
        let shown = 0;
        for (let index = 0; index < value.length; index += 1) {
            const unit = charCodeAt(value, index);
            let width;
            let pair = false;
            if (unit <= 0x7f) width = 1;
            else if (unit <= 0x7ff) width = 2;
            else if (unit >= 0xd800 && unit <= 0xdbff && index + 1 < value.length) {
                const next = charCodeAt(value, index + 1);
                if (next >= 0xdc00 && next <= 0xdfff) { width = 4; pair = true; }
                else width = 3;
            } else width = 3;
            if (cut < 0 && bytes + width > BUDGET) { cut = index; shown = bytes; }
            bytes += width;
            if (pair) index += 1;
        }
        if (bytes <= LIMIT) return value;
        return slice(value, 0, cut) + "\n[... js result truncated: " + bytes +
            " UTF-8 bytes in total, the first " + shown +
            " shown; returned values are capped at 65536 bytes. Return a narrower projection or a slice, use result() for structured data up to 256 KiB, or keep the value with scratch_put and read it in parts ...]";
    };
})()
"#;

const ASYNC_COMPLETION_VALUE_SOURCE: &str = r#"
(() => {
    const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
    return completion => {
        const descriptor = getOwnPropertyDescriptor(completion, "value");
        if (!descriptor || !("value" in descriptor)) throw 0;
        return descriptor.value;
    };
})()
"#;

const MODEL_SCRIPT_NAME: &str = "mini-agent-model.js";
const EXCEPTION_INSPECTOR_SOURCE: &str = r#"
(() => {
    const uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
    const charCodeAt = uncurryThis(String.prototype.charCodeAt);
    const indexOf = uncurryThis(String.prototype.indexOf);
    const isError = Error.isError;
    const getPrototypeOf = Object.getPrototypeOf;
    const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
    const syntaxPrototype = SyntaxError.prototype;
    const typePrototype = TypeError.prototype;
    const referencePrototype = ReferenceError.prototype;
    const rangePrototype = RangeError.prototype;
    const internalPrototype = InternalError.prototype;
    const modelMarker = "mini-agent-model.js:";
    const maxStackCharacters = 16384;
    const maxMessageCharacters = 1024;
    const slice = uncurryThis(String.prototype.slice);
    // quickjs-ng keeps an Error's stack in its internal slot and exposes it through this
    // Error.prototype accessor. Capture the pristine engine getter before any model code runs.
    const stackDescriptor = getOwnPropertyDescriptor(Error.prototype, "stack");
    const stackGetter =
        stackDescriptor && typeof stackDescriptor.get === "function"
            ? uncurryThis(stackDescriptor.get)
            : undefined;

    function ownData(object, key) {
        const descriptor = getOwnPropertyDescriptor(object, key);
        if (!descriptor || !("value" in descriptor)) return undefined;
        return descriptor.value;
    }

    // An own data property is used as-is. Only when the value has no own `stack` at all is the
    // engine's internal stack read, through the captured getter and never a user-defined one.
    function errorStack(error) {
        if (getOwnPropertyDescriptor(error, "stack")) return ownData(error, "stack");
        if (stackGetter === undefined) return undefined;
        try {
            return stackGetter(error);
        } catch (_) {
            return undefined;
        }
    }

    function decimal(text, start, end) {
        if (start === end) return 0;
        let value = 0;
        for (let index = start; index < end; index += 1) {
            const digit = charCodeAt(text, index) - 48;
            if (digit < 0 || digit > 9) return 0;
            value = value * 10 + digit;
            if (value > 4294967295) return 0;
        }
        return value;
    }

    function modelLocation(stack) {
        if (typeof stack !== "string" || stack.length > maxStackCharacters) return [0, 0];
        let searchFrom = 0;
        while (searchFrom < stack.length) {
            const marker = indexOf(stack, modelMarker, searchFrom);
            if (marker < 0) return [0, 0];
            const before = marker === 0 ? 0 : charCodeAt(stack, marker - 1);
            if (marker !== 0 && before !== 32 && before !== 40) {
                searchFrom = marker + modelMarker.length;
                continue;
            }
            const lineStart = marker + modelMarker.length;
            const separator = indexOf(stack, ":", lineStart);
            if (separator < 0) return [0, 0];
            let end = separator + 1;
            while (end < stack.length) {
                const code = charCodeAt(stack, end);
                if (code < 48 || code > 57) break;
                end += 1;
            }
            const terminator = end === stack.length ? 0 : charCodeAt(stack, end);
            if (terminator !== 0 && terminator !== 10 && terminator !== 13 && terminator !== 41) {
                searchFrom = marker + modelMarker.length;
                continue;
            }
            const line = decimal(stack, lineStart, separator);
            const column = decimal(stack, separator + 1, end);
            if (line !== 0 && column !== 0) return [line, column];
            searchFrom = marker + modelMarker.length;
        }
        return [0, 0];
    }

    return value => {
        // Error.isError is an engine class check and does not run Proxy traps or user getters.
        if (!isError(value)) return [5, false, 0, 0, ""];
        const prototype = getPrototypeOf(value);
        let kind = 5;
        if (prototype === syntaxPrototype) kind = 0;
        else if (prototype === typePrototype) kind = 1;
        else if (prototype === referencePrototype) kind = 2;
        else if (prototype === rangePrototype) kind = 3;
        else if (prototype === internalPrototype) kind = 4;

        const message = ownData(value, "message");
        const stackLimit =
            kind === 3 && message === "Maximum call stack size exceeded";
        const location = modelLocation(errorStack(value));
        const text = typeof message === "string" ? slice(message, 0, maxMessageCharacters) : "";
        return [kind, stackLimit, location[0], location[1], text];
    };
})()
"#;

pub(super) const STRICT_CLONE_SOURCE: &str = r#"
(() => {
    const uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
    const getPrototypeOf = Object.getPrototypeOf;
    const setPrototypeOf = Object.setPrototypeOf;
    const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
    const create = Object.create;
    const defineProperty = Object.defineProperty;
    const ownKeys = Reflect.ownKeys;
    const isArray = Array.isArray;
    const stringify = JSON.stringify;
    const objectPrototype = Object.prototype;
    const arrayPrototype = Array.prototype;
    const finite = Number.isFinite;
    const safeInteger = Number.isSafeInteger;
    const integer = Number.isInteger;
    const number = Number;
    const string = String;
    const charCodeAt = uncurryThis(String.prototype.charCodeAt);
    const SetCtor = Set;
    const setAdd = uncurryThis(Set.prototype.add);
    const setHas = uncurryThis(Set.prototype.has);
    const setDelete = uncurryThis(Set.prototype.delete);
    const maxDepth = 64;
    const maxNodes = 10000;
    const maxBytes = 65536;

    function utf8Bytes(text) {
        let bytes = 0;
        for (let index = 0; index < text.length; index += 1) {
            const unit = charCodeAt(text, index);
            if (unit <= 0x7f) bytes += 1;
            else if (unit <= 0x7ff) bytes += 2;
            else if (unit >= 0xd800 && unit <= 0xdbff && index + 1 < text.length) {
                const next = charCodeAt(text, index + 1);
                if (next >= 0xdc00 && next <= 0xdfff) { bytes += 4; index += 1; }
                else bytes += 3;
            } else bytes += 3;
            if (bytes > maxBytes) throw 0;
        }
        return bytes;
    }

    return function strictClone(candidate) {
        // Reflect.ownKeys creates an engine Array before its length can be budgeted. Reject
        // numeric Array-prototype pollution up to and including the accepted key budget first,
        // so construction cannot dispatch an attacker setter along any accepted path.
        for (let index = 0; index <= maxNodes; index += 1) {
            if (getOwnPropertyDescriptor(arrayPrototype, string(index)) !== undefined) throw 0;
        }
        let nodes = 0;
        let bytes = 0;
        const active = new SetCtor();

        function clone(value, depth) {
            if (depth > maxDepth || ++nodes > maxNodes) throw 0;
            if (value === null || typeof value === "boolean") return value;
            if (typeof value === "number") {
                if (!finite(value)) throw 0;
                return value;
            }
            if (typeof value === "string") {
                bytes += utf8Bytes(value);
                if (bytes > maxBytes) throw 0;
                return value;
            }
            if (typeof value !== "object" || setHas(active, value)) throw 0;

            setAdd(active, value);
            const keys = ownKeys(value);
            if (keys.length > maxNodes - nodes) throw 0;
            let copy;
            if (isArray(value)) {
                const length = value.length;
                if (!safeInteger(length) || length < 0 || length > maxNodes - nodes) throw 0;
                if (keys.length !== length + 1) throw 0;
                copy = [];
                setPrototypeOf(copy, null);
                for (let index = 0; index < length; index += 1) {
                    const key = string(index);
                    const descriptor = getOwnPropertyDescriptor(value, key);
                    if (!descriptor || !descriptor.enumerable || !("value" in descriptor)) throw 0;
                    defineProperty(copy, key, {
                        value: clone(descriptor.value, depth + 1),
                        enumerable: true,
                        configurable: true,
                        writable: true,
                    });
                }
                const lengthDescriptor = getOwnPropertyDescriptor(value, "length");
                if (!lengthDescriptor || !("value" in lengthDescriptor)) throw 0;
                for (let keyIndex = 0; keyIndex < keys.length; keyIndex += 1) {
                    const key = keys[keyIndex];
                    if (key === "length") continue;
                    if (typeof key !== "string") throw 0;
                    const index = number(key);
                    if (!integer(index) || index < 0 || index >= length || string(index) !== key) throw 0;
                }
            } else {
                const prototype = getPrototypeOf(value);
                if (prototype !== objectPrototype && prototype !== null) throw 0;
                copy = create(null);
                for (let keyIndex = 0; keyIndex < keys.length; keyIndex += 1) {
                    const key = keys[keyIndex];
                    if (typeof key !== "string") throw 0;
                    bytes += utf8Bytes(key);
                    if (bytes > maxBytes) throw 0;
                    const descriptor = getOwnPropertyDescriptor(value, key);
                    if (!descriptor || !descriptor.enumerable || !("value" in descriptor)) throw 0;
                    defineProperty(copy, key, {
                        value: clone(descriptor.value, depth + 1),
                        enumerable: true,
                        configurable: true,
                        writable: true,
                    });
                }
            }
            setDelete(active, value);
            return copy;
        }

        const encoded = stringify(clone(candidate, 0));
        if (utf8Bytes(encoded) > maxBytes) throw 0;
        return encoded;
    };
})()
"#;

const TRUSTED_BOOTSTRAP_MODULE_NAME: &str = "mini-agent:trusted-bootstrap";
static TRUSTED_BOOTSTRAP_BYTECODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();

fn trusted_bootstrap_source() -> String {
    let session_json_clone = STRICT_CLONE_SOURCE
        .replace("const maxNodes = 10000;", "const maxNodes = 100000;")
        .replace("const maxBytes = 65536;", "const maxBytes = 1048576;");
    format!(
        "export const strictClone = {STRICT_CLONE_SOURCE};\n\
         export const sessionJsonClone = {session_json_clone};\n\
         export const modelResultClone = sessionJsonClone;\n\
         const sessionJsonParse = JSON.parse;\n\
         export const sessionResultWrapper = dispatch => value => dispatch(sessionJsonClone(value));\n\
         export const scratchPutWrapper = dispatch => (key, value) => dispatch(key, sessionJsonClone(value));\n\
         export const scratchGetWrapper = dispatch => key => {{ const encoded = dispatch(key); return encoded == null ? null : sessionJsonParse(encoded); }};\n\
         export const consoleWrapper = {CONSOLE_WRAPPER_SOURCE};\n\
         export const stringGate = {STRING_GATE_SOURCE};\n\
         export const exceptionInspector = {EXCEPTION_INSPECTOR_SOURCE};\n\
         export const asyncCompletionValue = {ASYNC_COMPLETION_VALUE_SOURCE};"
    )
}

fn compile_trusted_bootstrap_bytecode() -> rquickjs::Result<Vec<u8>> {
    let runtime = Runtime::new()?;
    runtime.set_max_stack_size(STACK_LIMIT);
    let deadline = Instant::now() + STEP_TIMEOUT;
    runtime.set_interrupt_handler(Some(Box::new(move || deadline_passed(deadline))));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        Module::declare(
            ctx,
            TRUSTED_BOOTSTRAP_MODULE_NAME,
            trusted_bootstrap_source(),
        )?
        .write(WriteOptions::default())
    })
}

fn trusted_bootstrap_bytecode() -> Option<&'static [u8]> {
    TRUSTED_BOOTSTRAP_BYTECODE
        .get_or_init(|| compile_trusted_bootstrap_bytecode().ok())
        .as_deref()
}

struct TrustedBootstrapFunctions {
    strict_clone: Persistent<Function<'static>>,
    /// Model completion values may encode up to 1 MiB; the parent-visible
    /// value is then cut to `MAX_RESULT_BYTES` with a size marker.
    model_result_clone: Persistent<Function<'static>>,
    session_result_wrapper: Persistent<Function<'static>>,
    scratch_put_wrapper: Persistent<Function<'static>>,
    scratch_get_wrapper: Persistent<Function<'static>>,
    console_wrapper: Persistent<Function<'static>>,
    string_gate: Persistent<Function<'static>>,
    exception_inspector: Persistent<Function<'static>>,
    async_completion_value: Persistent<Function<'static>>,
}

#[allow(unsafe_code)]
fn load_trusted_bootstrap_functions(
    context: &Context,
    bytecode: &[u8],
) -> rquickjs::Result<TrustedBootstrapFunctions> {
    context.with(|ctx| {
        // SAFETY: these bytes are compiled once in this process from the
        // trusted constants above, with the same linked QuickJS ABI, and are
        // never accepted from disk, IPC, model output, or any other input.
        let module = unsafe { Module::load(ctx.clone(), bytecode)? };
        let (module, evaluation) = module.eval()?;
        evaluation.finish::<()>()?;
        let clone = module.get::<_, Function>("strictClone")?;
        let model_result_clone = module.get::<_, Function>("modelResultClone")?;
        let session_result_wrapper = module.get::<_, Function>("sessionResultWrapper")?;
        let scratch_put_wrapper = module.get::<_, Function>("scratchPutWrapper")?;
        let scratch_get_wrapper = module.get::<_, Function>("scratchGetWrapper")?;
        let console_wrapper = module.get::<_, Function>("consoleWrapper")?;
        let string_gate = module.get::<_, Function>("stringGate")?;
        let exception_inspector = module.get::<_, Function>("exceptionInspector")?;
        let async_completion_value = module.get::<_, Function>("asyncCompletionValue")?;
        Ok(TrustedBootstrapFunctions {
            strict_clone: Persistent::save(&ctx, clone),
            model_result_clone: Persistent::save(&ctx, model_result_clone),
            session_result_wrapper: Persistent::save(&ctx, session_result_wrapper),
            scratch_put_wrapper: Persistent::save(&ctx, scratch_put_wrapper),
            scratch_get_wrapper: Persistent::save(&ctx, scratch_get_wrapper),
            console_wrapper: Persistent::save(&ctx, console_wrapper),
            string_gate: Persistent::save(&ctx, string_gate),
            exception_inspector: Persistent::save(&ctx, exception_inspector),
            async_completion_value: Persistent::save(&ctx, async_completion_value),
        })
    })
}

#[cfg(test)]
mod trusted_bootstrap_bytecode_tests {
    use super::*;

    const BENCHMARK_WARMUPS: usize = 5;
    const BENCHMARK_SAMPLES: usize = 50;

    fn configure_benchmark_runtime() -> rquickjs::Result<(Runtime, Context)> {
        let runtime = Runtime::new()?;
        runtime.set_max_stack_size(STACK_LIMIT);
        let deadline = Instant::now() + STEP_TIMEOUT;
        runtime.set_interrupt_handler(Some(Box::new(move || deadline_passed(deadline))));
        let context = Context::full(&runtime)?;
        Ok((runtime, context))
    }

    fn evaluate_trusted_bootstrap_source() -> rquickjs::Result<()> {
        let (_runtime, context) = configure_benchmark_runtime()?;
        context.with(|ctx| {
            let (module, evaluation) = Module::declare(
                ctx,
                TRUSTED_BOOTSTRAP_MODULE_NAME,
                trusted_bootstrap_source(),
            )?
            .eval()?;
            evaluation.finish::<()>()?;
            let _: Function = module.get("strictClone")?;
            let _: Function = module.get("sessionResultWrapper")?;
            let _: Function = module.get("scratchPutWrapper")?;
            let _: Function = module.get("scratchGetWrapper")?;
            let _: Function = module.get("consoleWrapper")?;
            let _: Function = module.get("stringGate")?;
            let _: Function = module.get("exceptionInspector")?;
            let _: Function = module.get("asyncCompletionValue")?;
            Ok(())
        })
    }

    #[test]
    fn session_clone_bootstrap_contains_the_declared_expanded_limits() {
        let source = trusted_bootstrap_source();
        assert_eq!(source.matches("const maxNodes = 100000;").count(), 1);
        assert_eq!(source.matches("const maxBytes = 1048576;").count(), 1);
        assert!(source.contains("export const sessionResultWrapper"));
        assert!(source.contains("export const scratchPutWrapper"));
        assert!(source.contains("export const scratchGetWrapper"));
        assert!(source.contains("export const consoleWrapper"));
    }

    fn load_trusted_bootstrap_bytecode_for_benchmark(bytecode: &[u8]) -> rquickjs::Result<()> {
        let (_runtime, context) = configure_benchmark_runtime()?;
        let _ = load_trusted_bootstrap_functions(&context, bytecode)?;
        Ok(())
    }

    fn percentile_microseconds(samples: &[Duration], percentile: usize) -> f64 {
        assert!(!samples.is_empty());
        assert!((1..=100).contains(&percentile));
        let mut ordered = samples.to_vec();
        ordered.sort_unstable();
        let rank = (ordered.len() * percentile).div_ceil(100);
        ordered[rank.saturating_sub(1)].as_secs_f64() * 1_000_000.0
    }

    #[test]
    fn configured_step_timeouts_are_bounded_and_never_clamped() {
        let base = ExecutionLimits {
            timeout: STEP_TIMEOUT,
            max_pending_jobs: 7,
        };
        assert_eq!(step_limits(base, None).unwrap().timeout, STEP_TIMEOUT);
        let raised = step_limits(base, Some(120_000)).unwrap();
        assert_eq!(raised.timeout, Duration::from_secs(120));
        assert_eq!(raised.max_pending_jobs, 7);
        assert!(step_limits(base, Some(0)).is_err());
        assert!(step_limits(base, Some(999)).is_err());
        assert!(step_limits(base, Some(300_001)).is_err());
        assert!(step_limits(base, Some(300_000)).is_ok());
    }

    #[test]
    fn oversized_encoded_results_are_cut_for_the_model_and_rejected_for_verification() {
        let small = "{\"a\":1}".to_string();
        assert_eq!(
            bound_encoded_result(small.clone(), ScriptRole::Model),
            Some(small)
        );
        let exact = format!("\"{}\"", "z".repeat(MAX_RESULT_BYTES - 2));
        assert_eq!(
            bound_encoded_result(exact.clone(), ScriptRole::Model).as_deref(),
            Some(exact.as_str())
        );
        let over = format!("\"{}\"", "é".repeat(MAX_RESULT_BYTES));
        let bounded = bound_encoded_result(over.clone(), ScriptRole::Model).unwrap();
        assert!(bounded.len() <= MAX_RESULT_BYTES);
        assert!(bounded.contains(&format!("the JSON value is {} bytes", over.len())));
        assert_eq!(bound_encoded_result(over, ScriptRole::EmbeddedTest), None);
    }

    #[test]
    fn trusted_bootstrap_bytecode_loads_into_distinct_fresh_runtimes() {
        let bytecode = compile_trusted_bootstrap_bytecode().expect("compile trusted bootstrap");

        for expected in ["{\"runtime\":1}", "{\"runtime\":2}"] {
            let runtime = Runtime::new().expect("create fresh runtime");
            runtime.set_max_stack_size(STACK_LIMIT);
            let deadline = Instant::now() + STEP_TIMEOUT;
            runtime.set_interrupt_handler(Some(Box::new(move || deadline_passed(deadline))));
            let context = Context::full(&runtime).expect("create fresh context");
            let functions =
                load_trusted_bootstrap_functions(&context, &bytecode).expect("load bytecode");

            context.with(|ctx| {
                let clone = functions
                    .strict_clone
                    .clone()
                    .restore(&ctx)
                    .expect("restore strict clone");
                let string_gate = functions
                    .string_gate
                    .clone()
                    .restore(&ctx)
                    .expect("restore string gate");
                let exception_inspector = functions
                    .exception_inspector
                    .clone()
                    .restore(&ctx)
                    .expect("restore exception inspector");
                let async_completion_value = functions
                    .async_completion_value
                    .clone()
                    .restore(&ctx)
                    .expect("restore async completion extractor");
                let value: Object = ctx.eval(format!("({expected})")).expect("create value");
                let encoded: String = clone.call((value,)).expect("clone value");
                assert_eq!(encoded, expected);
                let gated: String = string_gate.call((expected,)).expect("gate string");
                assert_eq!(gated, expected);
                let metadata: rquickjs::prelude::List<(u8, bool, u32, u32, String)> =
                    exception_inspector.call((42,)).expect("inspect primitive");
                assert_eq!(metadata.0, (5, false, 0, 0, String::new()));
                let completion: Object = ctx.eval("({value: 42})").expect("create completion");
                let completion_value: i32 = async_completion_value
                    .call((completion,))
                    .expect("extract completion value");
                assert_eq!(completion_value, 42);
            });
        }
    }

    #[test]
    fn bootstrap_benchmark_percentiles_use_nearest_rank() {
        let samples = [
            Duration::from_micros(1),
            Duration::from_micros(2),
            Duration::from_micros(3),
            Duration::from_micros(4),
            Duration::from_micros(100),
        ];
        assert_eq!(percentile_microseconds(&samples, 50), 3.0);
        assert_eq!(percentile_microseconds(&samples, 95), 100.0);
    }

    #[test]
    #[ignore = "run explicitly for bounded trusted-bootstrap before/after measurements"]
    fn trusted_bootstrap_latency_benchmark() {
        assert_eq!(
            std::env::var("MINI_AGENT_JS_BOOTSTRAP_BENCH").as_deref(),
            Ok("1"),
            "set MINI_AGENT_JS_BOOTSTRAP_BENCH=1 for an intentional benchmark run"
        );
        let bytecode = compile_trusted_bootstrap_bytecode().expect("compile trusted bootstrap");
        let mut source_samples = Vec::with_capacity(BENCHMARK_SAMPLES);
        let mut bytecode_samples = Vec::with_capacity(BENCHMARK_SAMPLES);

        println!(
            "trusted bootstrap benchmark: {} warmups + {} samples per path",
            BENCHMARK_WARMUPS, BENCHMARK_SAMPLES
        );
        for iteration in 0..(BENCHMARK_WARMUPS + BENCHMARK_SAMPLES) {
            let (source_elapsed, bytecode_elapsed) = if iteration % 2 == 0 {
                let source_started = Instant::now();
                evaluate_trusted_bootstrap_source().expect("evaluate trusted bootstrap source");
                let source_elapsed = source_started.elapsed();

                let bytecode_started = Instant::now();
                load_trusted_bootstrap_bytecode_for_benchmark(&bytecode)
                    .expect("load trusted bootstrap bytecode");
                (source_elapsed, bytecode_started.elapsed())
            } else {
                let bytecode_started = Instant::now();
                load_trusted_bootstrap_bytecode_for_benchmark(&bytecode)
                    .expect("load trusted bootstrap bytecode");
                let bytecode_elapsed = bytecode_started.elapsed();

                let source_started = Instant::now();
                evaluate_trusted_bootstrap_source().expect("evaluate trusted bootstrap source");
                (source_started.elapsed(), bytecode_elapsed)
            };

            if iteration >= BENCHMARK_WARMUPS {
                source_samples.push(source_elapsed);
                bytecode_samples.push(bytecode_elapsed);
            }
        }

        println!(
            "TRUSTED_BOOTSTRAP_BENCHMARK source_eval_p50_us={:.1} source_eval_p95_us={:.1} bytecode_p50_us={:.1} bytecode_p95_us={:.1}",
            percentile_microseconds(&source_samples, 50),
            percentile_microseconds(&source_samples, 95),
            percentile_microseconds(&bytecode_samples, 50),
            percentile_microseconds(&bytecode_samples, 95),
        );
    }
}

/// Milliseconds of parent-measured user-approval wait credited to the current step.
///
/// The parent owns the clock: it reports this only on an effect response, for time it spent
/// awaiting an approval it initiated, and it enforces the hard overall bound by killing the
/// worker regardless of what this process believes. The worker never computes or extends the
/// value on its own. Reset at the start of every step so it cannot carry across requests.
static APPROVAL_CREDIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Cap on the credit this process will accept in total, a sanity bound independent of the
/// parent's own (authoritative) cap.
const MAX_APPROVAL_CREDIT_MS: u64 = super::types::MAX_STEP_TIMEOUT_SECS * 1000;

fn reset_approval_credit() {
    APPROVAL_CREDIT_MS.store(0, Ordering::Release);
}

fn credit_approval_wait(milliseconds: u64) {
    if milliseconds == 0 {
        return;
    }
    let _ = APPROVAL_CREDIT_MS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |credited| {
        Some(
            credited
                .saturating_add(milliseconds)
                .min(MAX_APPROVAL_CREDIT_MS),
        )
    });
}

/// Whether `deadline`, extended by any parent-credited approval wait, has passed.
fn deadline_passed(deadline: Instant) -> bool {
    let credit = Duration::from_millis(APPROVAL_CREDIT_MS.load(Ordering::Acquire));
    Instant::now() >= deadline.checked_add(credit).unwrap_or(deadline)
}

#[derive(Clone, Copy)]
struct ExecutionLimits {
    timeout: Duration,
    max_pending_jobs: usize,
}

/// Apply a parent-configured step deadline. A value outside the configurable
/// bounds is a protocol violation, never silently clamped.
fn step_limits(limits: ExecutionLimits, timeout_ms: Option<u64>) -> Result<ExecutionLimits, ()> {
    let Some(timeout_ms) = timeout_ms else {
        return Ok(limits);
    };
    let bounds =
        super::types::MIN_STEP_TIMEOUT_SECS * 1000..=super::types::MAX_STEP_TIMEOUT_SECS * 1000;
    if !bounds.contains(&timeout_ms) {
        return Err(());
    }
    Ok(ExecutionLimits {
        timeout: Duration::from_millis(timeout_ms),
        ..limits
    })
}

impl ExecutionLimits {
    fn current() -> Self {
        #[cfg(test)]
        {
            let timeout = std::env::var("MINI_AGENT_TEST_WORKER_TIMEOUT_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| *value > 0)
                .map(Duration::from_millis)
                .unwrap_or(STEP_TIMEOUT);
            let max_pending_jobs = std::env::var("MINI_AGENT_TEST_WORKER_MAX_PENDING_JOBS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(MAX_PENDING_JOBS);
            Self {
                timeout,
                max_pending_jobs,
            }
        }
        #[cfg(not(test))]
        Self {
            timeout: STEP_TIMEOUT,
            max_pending_jobs: MAX_PENDING_JOBS,
        }
    }
}

#[derive(Clone)]
struct ClosedFailure {
    outcome: StepOutcome,
    diagnostic: Diagnostic,
}

impl ClosedFailure {
    fn error(code: JsErrorCode, stage: DiagnosticStage, role: ScriptRole) -> Self {
        let class = match code {
            JsErrorCode::Syntax => DiagnosticClass::Syntax,
            JsErrorCode::Exception => DiagnosticClass::Exception,
            JsErrorCode::StackLimit | JsErrorCode::JobLimit | JsErrorCode::EffectLimit => {
                DiagnosticClass::ResourceLimit
            }
            JsErrorCode::InvalidResult | JsErrorCode::Unsettled => DiagnosticClass::Contract,
            JsErrorCode::Internal => DiagnosticClass::Internal,
        };
        Self {
            outcome: StepOutcome::Error(code),
            diagnostic: diagnostic(class, stage, role),
        }
    }

    fn timeout(stage: DiagnosticStage, role: ScriptRole) -> Self {
        Self {
            outcome: StepOutcome::Timeout,
            diagnostic: diagnostic(DiagnosticClass::ResourceLimit, stage, role),
        }
    }

    fn out_of_memory(stage: DiagnosticStage, role: ScriptRole) -> Self {
        Self {
            outcome: StepOutcome::OutOfMemory,
            diagnostic: diagnostic(DiagnosticClass::ResourceLimit, stage, role),
        }
    }

    fn javascript_exception(
        inspected: InspectedException,
        stage: DiagnosticStage,
        role: ScriptRole,
    ) -> Self {
        let (code, class) = if inspected.stack_limit {
            (JsErrorCode::StackLimit, DiagnosticClass::ResourceLimit)
        } else if inspected.class == JsExceptionClass::SyntaxError {
            (JsErrorCode::Syntax, DiagnosticClass::Syntax)
        } else {
            (JsErrorCode::Exception, DiagnosticClass::Exception)
        };
        Self {
            outcome: StepOutcome::Error(code),
            diagnostic: Diagnostic {
                class,
                stage,
                script_role: role,
                exception_class: Some(inspected.class),
                line: inspected.line,
                column: inspected.column,
                hint: if role == ScriptRole::Model {
                    inspected.hint
                } else {
                    None
                },
            },
        }
    }
}

fn diagnostic(class: DiagnosticClass, stage: DiagnosticStage, role: ScriptRole) -> Diagnostic {
    Diagnostic {
        class,
        stage,
        script_role: role,
        exception_class: None,
        line: None,
        column: None,
        hint: None,
    }
}

#[derive(Clone)]
struct InspectedException {
    class: JsExceptionClass,
    stack_limit: bool,
    line: Option<u32>,
    column: Option<u32>,
    hint: Option<JsDiagnosticHint>,
}

struct ExceptionDiagnostics<'a> {
    inspector: &'a Persistent<Function<'static>>,
    model_source: Option<&'a str>,
}

impl ExceptionDiagnostics<'_> {
    fn inspect<'js>(&self, ctx: &Ctx<'js>, thrown: Value<'js>) -> InspectedException {
        let fallback = InspectedException {
            class: JsExceptionClass::Other,
            stack_limit: false,
            line: None,
            column: None,
            hint: None,
        };
        let result = self.inspector.clone().restore(ctx).and_then(|inspector| {
            inspector.call::<_, rquickjs::prelude::List<(u8, bool, u32, u32, String)>>((thrown,))
        });
        let rquickjs::prelude::List((class, stack_limit, line, column, message)) = match result {
            Ok(result) => result,
            Err(error) => {
                if matches!(error, Error::Exception) {
                    let _ = ctx.catch();
                }
                return fallback;
            }
        };
        let class = match class {
            0 => JsExceptionClass::SyntaxError,
            1 => JsExceptionClass::TypeError,
            2 => JsExceptionClass::ReferenceError,
            3 => JsExceptionClass::RangeError,
            4 => JsExceptionClass::InternalError,
            5 => JsExceptionClass::Other,
            _ => return fallback,
        };
        let location = self.model_source.and_then(|source| {
            source_position_is_valid(source, line, column).then_some((line, column))
        });
        let location = match (class, location, self.model_source) {
            (JsExceptionClass::SyntaxError, Some((line, column)), Some(source)) => {
                Some((line, refine_syntax_column(source, line, column, &message)))
            }
            _ => location,
        };
        InspectedException {
            class,
            stack_limit,
            line: location.map(|location| location.0),
            column: location.map(|location| location.1),
            // Only a closed hint crosses the wire; the inspected text stays in this worker.
            hint: if stack_limit {
                None
            } else {
                JsDiagnosticHint::from_exception(class, &message)
            },
        }
    }
}

/// QuickJS reports the right line but always column 1 for parse errors (`let x = ;` is 1:1).
/// For `unexpected token ... 'X'` messages, recover the column when the quoted token occurs
/// exactly once on that line; otherwise keep the engine's value rather than guess. The result
/// is a 1-based character column within the line, never beyond what
/// [`source_position_is_valid`] accepts.
fn refine_syntax_column(source: &str, line: u32, column: u32, message: &str) -> u32 {
    if column != 1 || !message.starts_with("unexpected token") {
        return column;
    }
    let Some(token) = message
        .strip_suffix('\'')
        .and_then(|rest| rest.rsplit_once(": '"))
        .map(|(_, token)| token)
        .filter(|token| !token.is_empty())
    else {
        return column;
    };
    let Some(text) = source.split('\n').nth(line.saturating_sub(1) as usize) else {
        return column;
    };
    let mut hits = text.match_indices(token);
    match (hits.next(), hits.next()) {
        (Some((offset, _)), None) => u32::try_from(text[..offset].chars().count() + 1)
            .ok()
            .filter(|refined| source_position_is_valid(source, line, *refined))
            .unwrap_or(column),
        _ => column,
    }
}

fn classify_thrown_exception<'js>(
    ctx: &Ctx<'js>,
    thrown: Value<'js>,
    deadline: Instant,
    interrupted: &AtomicBool,
    stage: DiagnosticStage,
    role: ScriptRole,
    diagnostics: &ExceptionDiagnostics<'_>,
) -> ClosedFailure {
    if super::memory::allocation_failed(ctx) {
        return ClosedFailure::out_of_memory(stage, role);
    }
    let inspected = diagnostics.inspect(ctx, thrown);
    if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
        ClosedFailure::timeout(stage, role)
    } else {
        ClosedFailure::javascript_exception(inspected, stage, role)
    }
}

/// Enter internal-worker mode when and only when the reserved launcher marker is present.
pub(crate) fn maybe_run_internal_worker() -> Option<ExitCode> {
    if !is_internal_worker_marker_present() {
        return None;
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os(INTERNAL_WORKER_MARKER).as_deref()
        == Some(std::ffi::OsStr::new(
            crate::sandbox::worker::LINUX_PREFLIGHT_MARKER_VALUE,
        ))
    {
        return Some(
            if standard_streams_are_protocol_pipes() && finalize_internal_worker().is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            },
        );
    }
    Some(if run_marked_worker() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn run_marked_worker() -> i32 {
    if std::env::var_os(INTERNAL_WORKER_MARKER).as_deref()
        != Some(std::ffi::OsStr::new(INTERNAL_WORKER_MARKER_VALUE))
    {
        return EXIT_FAILURE;
    }
    if !standard_streams_are_protocol_pipes() {
        return EXIT_FAILURE;
    }

    if bootstrap(std::io::stdin(), std::io::stdout()).is_ok() {
        0
    } else {
        EXIT_FAILURE
    }
}

#[cfg(feature = "skills")]
#[derive(Clone)]
struct CachedSkillArtifact {
    artifact: Arc<super::skills::SkillArtifact>,
    bytecode: Arc<super::realm::CompiledArtifactBytecode>,
}

#[cfg(feature = "skills")]
const MAX_SKILL_SOURCE_BYTES_PER_STEP: usize = 64 * 1024;
#[cfg(feature = "skills")]
const MAX_SKILL_BYTECODE_CACHE_BYTES: usize = 4 * 1024 * 1024;

#[cfg(feature = "skills")]
#[derive(Default)]
struct WorkerSkillCache {
    turn_id: Option<String>,
    artifacts: std::collections::HashMap<String, CachedSkillArtifact>,
}

#[cfg(feature = "skills")]
#[derive(Debug)]
enum SkillCacheError {
    Artifact,
    Protocol,
}

#[cfg(feature = "skills")]
impl WorkerSkillCache {
    fn resolve(
        &mut self,
        request: &mut RunStep,
    ) -> Result<Vec<CachedSkillArtifact>, SkillCacheError> {
        if !request.artifacts.is_empty() && !request.cached_artifact_ids.is_empty() {
            return Err(SkillCacheError::Protocol);
        }
        if request.artifacts.is_empty() && request.cached_artifact_ids.is_empty() {
            if !request.turn_id.is_empty()
                && self.turn_id.as_deref() != Some(request.turn_id.as_str())
            {
                self.turn_id = Some(request.turn_id.clone());
                self.artifacts.clear();
            }
            return Ok(Vec::new());
        }
        if request.turn_id.is_empty() {
            return Err(SkillCacheError::Protocol);
        }
        if !request.artifacts.is_empty() {
            let artifacts = std::mem::take(&mut request.artifacts);
            validate_skill_artifacts_bounds(&artifacts).map_err(|_| SkillCacheError::Artifact)?;
            let mut next = std::collections::HashMap::with_capacity(artifacts.len());
            let mut ordered = Vec::with_capacity(artifacts.len());
            let mut bytecode_bytes = 0_usize;
            for artifact in artifacts {
                if next.contains_key(&artifact.id) {
                    return Err(SkillCacheError::Artifact);
                }
                let bytecode = super::realm::compile_artifact_bytecode(&artifact)
                    .map_err(|_| SkillCacheError::Artifact)?;
                bytecode_bytes = bytecode_bytes
                    .checked_add(bytecode.len())
                    .ok_or(SkillCacheError::Artifact)?;
                if bytecode_bytes > MAX_SKILL_BYTECODE_CACHE_BYTES {
                    return Err(SkillCacheError::Artifact);
                }
                let id = artifact.id.clone();
                let cached = CachedSkillArtifact {
                    artifact: Arc::new(artifact),
                    bytecode: Arc::new(bytecode),
                };
                next.insert(id, cached.clone());
                ordered.push(cached);
            }
            self.turn_id = Some(request.turn_id.clone());
            self.artifacts = next;
            return Ok(ordered);
        }

        if self.turn_id.as_deref() != Some(request.turn_id.as_str())
            || request.cached_artifact_ids.len() > MAX_SKILL_ARTIFACTS_PER_STEP
        {
            return Err(SkillCacheError::Protocol);
        }
        let identities = std::mem::take(&mut request.cached_artifact_ids);
        let mut seen = std::collections::HashSet::with_capacity(identities.len());
        let mut ordered = Vec::with_capacity(identities.len());
        for identity in identities {
            if !seen.insert(identity.clone()) {
                return Err(SkillCacheError::Protocol);
            }
            ordered.push(
                self.artifacts
                    .get(&identity)
                    .cloned()
                    .ok_or(SkillCacheError::Protocol)?,
            );
        }
        Ok(ordered)
    }
}

fn bootstrap<R: std::io::Read + Send + 'static, W: Write + Send + 'static>(
    mut input: R,
    mut output: W,
) -> Result<(), ()> {
    let build = BuildIdentity::current();
    let limits = ExecutionLimits::current();
    let mut protocol = WorkerProtocol::new(build.clone());

    let hello: ParentWireFrame = read_frame(&mut input).map_err(|_| ())?;
    if !matches!(hello.message, ParentFrame::Hello(_)) {
        return Err(());
    }
    if let Err(error) = protocol.on_receive(&hello) {
        let code = match error {
            ProtocolError::VersionMismatch { .. } => ProtocolFaultCode::VersionMismatch,
            ProtocolError::BuildMismatch { .. } => ProtocolFaultCode::BuildMismatch,
            _ => return Err(()),
        };
        let fault = WireFrame {
            // Echo the parent's connection identity so it can authenticate and classify the
            // fault even though this worker belongs to an older in-place installation.
            protocol_version: hello.protocol_version,
            build_id: hello.build_id,
            invocation_id: None,
            sequence: hello.sequence.checked_add(1).ok_or(())?,
            message: WorkerFrame::ProtocolFault(ProtocolFault {
                code,
                stage: ProtocolStage::Handshake,
            }),
        };
        write_terminal(&mut output, &fault)?;
        return Err(());
    }

    finalize_internal_worker().map_err(|_| ())?;
    // Compile trusted, static helpers before advertising readiness. Request
    // runtimes load these bytes but remain fresh and request-local.
    trusted_bootstrap_bytecode().ok_or(())?;

    let ready: WorkerWireFrame = WireFrame::connection(
        build.clone(),
        1,
        WorkerFrame::Ready(protocol.ready().map_err(|_| ())?),
    );
    protocol.on_send(&ready).map_err(|_| ())?;
    write_terminal(&mut output, &ready)?;

    let transport = Arc::new(Mutex::new(WorkerTransport {
        input,
        output,
        protocol,
    }));
    #[cfg(feature = "skills")]
    let mut skill_cache = WorkerSkillCache::default();

    loop {
        let request: ParentWireFrame = {
            let mut transport = transport.lock().map_err(|_| ())?;
            let request = read_frame(&mut transport.input).map_err(|_| ())?;
            transport.protocol.on_receive(&request).map_err(|_| ())?;
            request
        };
        let invocation_id = request.invocation_id.clone();
        let mut sequence = request.sequence.checked_add(1).ok_or(())?;
        let message = match request.message {
            ParentFrame::RunStep(step) => {
                #[cfg(feature = "skills")]
                if !run_step_authority_shape_is_valid(&step) {
                    return write_invocation_protocol_fault(
                        &transport,
                        &build,
                        invocation_id.ok_or(())?,
                        sequence,
                    );
                }
                #[cfg(feature = "skills")]
                let (step, artifacts) = {
                    let mut step = step;
                    let artifacts = match skill_cache.resolve(&mut step) {
                        Ok(artifacts) => artifacts,
                        Err(SkillCacheError::Artifact) => {
                            return write_skill_cache_failure(
                                &transport,
                                &build,
                                invocation_id.ok_or(())?,
                                sequence,
                            );
                        }
                        Err(SkillCacheError::Protocol) => return Err(()),
                    };
                    (step, artifacts)
                };
                let (result, terminal_sequence) = execute_brokered_run_step(
                    step,
                    #[cfg(feature = "skills")]
                    artifacts,
                    limits,
                    transport.clone(),
                    build.clone(),
                    invocation_id.clone().ok_or(())?,
                    sequence,
                )?;
                sequence = terminal_sequence;
                WorkerFrame::StepResult(result)
            }
            ParentFrame::VerifyArtifact(request) => {
                WorkerFrame::VerificationResult(execute_verification(request, limits))
            }
            ParentFrame::ContainmentProbe(probe) => {
                #[cfg(target_os = "windows")]
                {
                    if !crate::sandbox::worker::attest_windows_containment(&probe) {
                        return Err(());
                    }
                    WorkerFrame::ContainmentAttested(
                        super::protocol::ContainmentAttestation::Passed,
                    )
                }
                #[cfg(target_os = "macos")]
                {
                    let _ = probe;
                    if !crate::sandbox::worker::attest_macos_hosted_containment() {
                        return Err(());
                    }
                    WorkerFrame::ContainmentAttested(
                        super::protocol::ContainmentAttestation::Passed,
                    )
                }
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                {
                    let _ = probe;
                    return Err(());
                }
            }
            ParentFrame::Shutdown => return Ok(()),
            ParentFrame::Hello(_) | ParentFrame::EffectResponse(_) => return Err(()),
            #[cfg(feature = "skills")]
            ParentFrame::SkillCallResponse(_) => return Err(()),
        };
        let response = WireFrame {
            protocol_version: super::protocol::PROTOCOL_VERSION,
            build_id: build.clone(),
            invocation_id,
            sequence,
            message,
        };
        let mut transport = transport.lock().map_err(|_| ())?;
        transport.protocol.on_send(&response).map_err(|_| ())?;
        write_terminal(&mut transport.output, &response)?;
    }
}

#[cfg(feature = "skills")]
fn write_invocation_protocol_fault<R: std::io::Read, W: Write>(
    transport: &Arc<Mutex<WorkerTransport<R, W>>>,
    build: &BuildIdentity,
    invocation_id: InvocationId,
    sequence: u64,
) -> Result<(), ()> {
    let response = WireFrame::invocation(
        build.clone(),
        invocation_id,
        sequence,
        WorkerFrame::ProtocolFault(ProtocolFault {
            code: ProtocolFaultCode::InvalidState,
            stage: ProtocolStage::Invocation,
        }),
    );
    let mut transport = transport.lock().map_err(|_| ())?;
    transport.protocol.on_send(&response).map_err(|_| ())?;
    write_terminal(&mut transport.output, &response)
}

#[cfg(feature = "skills")]
fn write_skill_cache_failure<R: std::io::Read, W: Write>(
    transport: &Arc<Mutex<WorkerTransport<R, W>>>,
    build: &BuildIdentity,
    invocation_id: InvocationId,
    sequence: u64,
) -> Result<(), ()> {
    let response = WireFrame::invocation(
        build.clone(),
        invocation_id,
        sequence,
        WorkerFrame::StepResult(StepResult {
            outcome: StepOutcome::Error(JsErrorCode::Internal),
            console: Vec::new(),
            diagnostic: Some(Diagnostic {
                class: DiagnosticClass::Internal,
                stage: DiagnosticStage::Initialization,
                script_role: ScriptRole::SkillSource,
                exception_class: None,
                line: None,
                column: None,
                hint: None,
            }),
            skill_events: Vec::new(),
            evidence_complete: false,
        }),
    );
    let mut transport = transport.lock().map_err(|_| ())?;
    transport.protocol.on_send(&response).map_err(|_| ())?;
    write_terminal(&mut transport.output, &response)
}

fn write_terminal(output: &mut impl Write, frame: &WorkerWireFrame) -> Result<(), ()> {
    write_frame(output, frame).map_err(|_| ())?;
    output.flush().map_err(|_| ())
}

#[cfg(test)]
mod bootstrap_handshake_tests {
    use std::io::{Cursor, Write};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::extras::js::protocol::ParentProtocol;

    #[derive(Clone, Default)]
    struct SharedOutput(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedOutput {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn build_mismatch_emits_authenticated_handshake_fault_before_exit() {
        let parent_build = BuildIdentity::new("1.8.0+in-place-upgrade").unwrap();
        let parent_protocol = ParentProtocol::new(parent_build.clone());
        let hello = WireFrame::connection(
            parent_build.clone(),
            0,
            ParentFrame::Hello(parent_protocol.hello()),
        );
        let mut input = Vec::new();
        write_frame(&mut input, &hello).unwrap();
        let sink = SharedOutput::default();

        assert!(bootstrap(Cursor::new(input), sink.clone()).is_err());
        let bytes = sink.0.lock().unwrap().clone();
        let fault: WorkerWireFrame = read_frame(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(fault.protocol_version, hello.protocol_version);
        assert_eq!(fault.build_id, parent_build);
        assert_eq!(fault.sequence, 1);
        assert_eq!(fault.invocation_id, None);
        assert_eq!(
            fault.message,
            WorkerFrame::ProtocolFault(ProtocolFault {
                code: ProtocolFaultCode::BuildMismatch,
                stage: ProtocolStage::Handshake,
            })
        );
    }
}

fn execute_brokered_run_step<R: std::io::Read + Send + 'static, W: Write + Send + 'static>(
    request: RunStep,
    #[cfg(feature = "skills")] artifacts: Vec<CachedSkillArtifact>,
    limits: ExecutionLimits,
    transport: Arc<Mutex<WorkerTransport<R, W>>>,
    build: BuildIdentity,
    invocation_id: super::protocol::InvocationId,
    sequence: u64,
) -> Result<(StepResult, u64), ()> {
    let model_grant_id = request.model_grant_id.clone();
    let limits = step_limits(limits, request.timeout_ms)?;
    reset_approval_credit();
    let ordinal = Arc::new(std::sync::atomic::AtomicU32::new(0));
    #[cfg(feature = "skills")]
    let skill_request_ordinal = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let sequence = Arc::new(Mutex::new(sequence));
    let protocol_failed = Arc::new(AtomicBool::new(false));
    let effect_limit_reached = Arc::new(AtomicBool::new(false));
    let terminal_requested = Arc::new(AtomicBool::new(false));
    let terminal_result = Arc::new(Mutex::new(None::<String>));
    // Console records are streamed with each effect request (as a delta) so a parent-side
    // deadline kill, which discards this process before a terminal frame, keeps the progress.
    let console_stream: Arc<Mutex<Vec<ConsoleRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let console_streamed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wire_dispatcher: WorkerEffectDispatcher = {
        let console_stream = console_stream.clone();
        let console_streamed = console_streamed.clone();
        let effect_build = build.clone();
        let effect_invocation_id = invocation_id.clone();
        let ordinal = ordinal.clone();
        let sequence = sequence.clone();
        let protocol_failed = protocol_failed.clone();
        let effect_limit_reached = effect_limit_reached.clone();
        let terminal_requested = terminal_requested.clone();
        let terminal_result = terminal_result.clone();
        let transport = transport.clone();
        Arc::new(move |grant_id, advisory, operation| {
            if protocol_failed.load(Ordering::Acquire) {
                return backend_failure();
            }
            if terminal_requested.load(Ordering::Acquire) {
                // The parent accepted a terminal `result()` and moved the invocation to its
                // terminal state; it would deny every later effect after appending a fsynced
                // denial record. Deny locally instead: no wire frame, no audit churn, and no
                // effect ordinal consumed, so a post-result loop can never exhaust the quota and
                // turn the accepted structured result into an effect-limit error.
                return EffectResult::Error(super::protocol::EffectError::new(
                    EffectErrorCode::Denied,
                ));
            }
            // `result()` owns one extra slot past the quota (mini-agent-nsjvk): a script that
            // hits the effect limit can still hand back what it gathered from its catch block.
            let is_result = matches!(&operation, EffectOperation::Result { .. });
            let attempted = ordinal.load(Ordering::Acquire);
            let quota = super::protocol::MAX_EFFECTS_PER_STEP;
            if attempted > quota || (attempted == quota && !is_result) {
                // Quota exhaustion is an ordinary closed step result. Never emit a further
                // effect frame or poison the transport: the parent remains in the Running state
                // and can accept the terminal result with the first 256 effects accounted for.
                effect_limit_reached.store(true, Ordering::Release);
                return backend_failure();
            }
            let effect_ordinal = ordinal.fetch_add(1, Ordering::AcqRel);
            let console = {
                let records = console_stream
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let already = console_streamed.swap(records.len(), Ordering::AcqRel);
                records.get(already..).unwrap_or_default().to_vec()
            };
            let request = EffectRequest {
                effect_ordinal,
                grant_id,
                advisory,
                operation,
                console,
            };
            let requested_terminal_result =
                matches!(&request.operation, EffectOperation::Result { .. });
            let result = transport.lock().map_err(|_| ()).and_then(|mut transport| {
                transport.round_trip(request, &effect_build, &effect_invocation_id, &sequence)
            });
            match result {
                Ok(result) => {
                    if requested_terminal_result
                        && let EffectResult::ResultAccepted { json } = &result
                    {
                        let mut accepted = terminal_result
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if accepted.is_none() {
                            *accepted = Some(json.clone());
                            terminal_requested.store(true, Ordering::Release);
                        }
                    }
                    if matches!(
                        &result,
                        EffectResult::Error(super::protocol::EffectError {
                            code: EffectErrorCode::OutcomeUnknown,
                            ..
                        })
                    ) {
                        protocol_failed.store(true, Ordering::Release);
                    }
                    result
                }
                Err(()) => {
                    protocol_failed.store(true, Ordering::Release);
                    backend_failure()
                }
            }
        })
    };
    let model_dispatcher = model_grant_id.map(|grant_id| {
        let dispatcher = wire_dispatcher.clone();
        Rc::new(move |operation| {
            dispatcher(grant_id.clone(), AdvisoryAttribution::default(), operation)
        }) as ModelEffectDispatcher
    });
    #[cfg(feature = "skills")]
    let skill_call_authorizer = {
        let skill_request_ordinal = skill_request_ordinal.clone();
        let sequence = sequence.clone();
        let protocol_failed = protocol_failed.clone();
        let transport = transport.clone();
        let build = build.clone();
        let invocation_id = invocation_id.clone();
        Arc::new(
            move |artifact_id: String, export_name: String, call_ordinal: u32| {
                if protocol_failed.load(Ordering::Acquire) {
                    return Err(());
                }
                let request_ordinal = skill_request_ordinal.fetch_add(1, Ordering::AcqRel);
                if request_ordinal >= MAX_SKILL_CALLS_PER_STEP {
                    protocol_failed.store(true, Ordering::Release);
                    return Err(());
                }
                let request = SkillCallRequest {
                    request_ordinal,
                    artifact_id,
                    export_name,
                    call_ordinal,
                };
                let result = transport.lock().map_err(|_| ()).and_then(|mut transport| {
                    transport.skill_call_round_trip(request, &build, &invocation_id, &sequence)
                });
                if result.is_err() {
                    protocol_failed.store(true, Ordering::Release);
                }
                result
            },
        )
            as Arc<dyn Fn(String, String, u32) -> Result<SkillInvocationGrant, ()> + Send + Sync>
    };
    let mut terminal = execute_run_step(
        request,
        #[cfg(feature = "skills")]
        artifacts,
        limits,
        model_dispatcher,
        wire_dispatcher,
        terminal_requested,
        console_stream,
        #[cfg(feature = "skills")]
        skill_call_authorizer,
    );
    if protocol_failed.load(Ordering::Acquire) {
        Err(())
    } else {
        let accepted_structured_result = terminal_result.lock().map_err(|_| ())?.take();
        let structured_result_accepted = accepted_structured_result.is_some();
        if let Some(json) = accepted_structured_result {
            terminal.outcome =
                StepOutcome::Structured(serde_json::from_str(&json).map_err(|_| ())?);
            terminal.diagnostic = None;
        }
        // An accepted `result()` holds a parent receipt; the step outcome must match it exactly.
        // Effect-quota exhaustion never overrides it (the parent would reject the mismatch as a
        // protocol violation and discard the accepted value).
        if effect_limit_reached.load(Ordering::Acquire)
            && structured_result_accepted
            && terminal.console.len() < MAX_CONSOLE_RECORDS
        {
            terminal.console.push(ConsoleRecord {
                level: ConsoleLevel::Warn,
                text: format!(
                    "effect limit ({} per call) was reached; the result() you set is returned, but the script did not finish its reads",
                    super::protocol::MAX_EFFECTS_PER_STEP
                ),
                truncated: false,
            });
        }
        if effect_limit_reached.load(Ordering::Acquire) && !structured_result_accepted {
            #[cfg(feature = "skills")]
            {
                terminal.evidence_complete = false;
            }
            if matches!(
                &terminal.outcome,
                StepOutcome::Value(_)
                    | StepOutcome::Structured(_)
                    | StepOutcome::Void
                    | StepOutcome::Error(JsErrorCode::Exception)
            ) {
                terminal.outcome = StepOutcome::Error(JsErrorCode::EffectLimit);
                terminal.diagnostic = Some(Diagnostic {
                    class: DiagnosticClass::ResourceLimit,
                    stage: DiagnosticStage::Evaluation,
                    script_role: ScriptRole::Model,
                    exception_class: None,
                    line: None,
                    column: None,
                    hint: None,
                });
            }
        }
        Ok((terminal, *sequence.lock().map_err(|_| ())?))
    }
}

struct WorkerTransport<R, W> {
    input: R,
    output: W,
    protocol: WorkerProtocol,
}

impl<R: std::io::Read, W: Write> WorkerTransport<R, W> {
    fn round_trip(
        &mut self,
        request: EffectRequest,
        build: &BuildIdentity,
        invocation_id: &super::protocol::InvocationId,
        sequence: &Mutex<u64>,
    ) -> Result<EffectResult, ()> {
        let request_ordinal = request.effect_ordinal;
        let frame = WireFrame::invocation(
            build.clone(),
            invocation_id.clone(),
            *sequence.lock().map_err(|_| ())?,
            WorkerFrame::EffectRequest(Box::new(request)),
        );
        self.protocol.on_send(&frame).map_err(|_| ())?;
        write_terminal(&mut self.output, &frame)?;
        {
            let mut sequence = sequence.lock().map_err(|_| ())?;
            *sequence = sequence.checked_add(1).ok_or(())?;
        }
        let response: ParentWireFrame = read_frame(&mut self.input).map_err(|_| ())?;
        self.protocol.on_receive(&response).map_err(|_| ())?;
        {
            let mut sequence = sequence.lock().map_err(|_| ())?;
            *sequence = sequence.checked_add(1).ok_or(())?;
        }
        match response.message {
            ParentFrame::EffectResponse(EffectResponse {
                effect_ordinal,
                result,
                approval_wait_ms,
            }) if effect_ordinal == request_ordinal => {
                credit_approval_wait(approval_wait_ms);
                Ok(result)
            }
            _ => Err(()),
        }
    }

    #[cfg(feature = "skills")]
    fn skill_call_round_trip(
        &mut self,
        request: SkillCallRequest,
        build: &BuildIdentity,
        invocation_id: &super::protocol::InvocationId,
        sequence: &Mutex<u64>,
    ) -> Result<SkillInvocationGrant, ()> {
        let frame = WireFrame::invocation(
            build.clone(),
            invocation_id.clone(),
            *sequence.lock().map_err(|_| ())?,
            WorkerFrame::SkillCallRequest(request.clone()),
        );
        self.protocol.on_send(&frame).map_err(|_| ())?;
        write_terminal(&mut self.output, &frame)?;
        {
            let mut sequence = sequence.lock().map_err(|_| ())?;
            *sequence = sequence.checked_add(1).ok_or(())?;
        }
        let response: ParentWireFrame = read_frame(&mut self.input).map_err(|_| ())?;
        self.protocol.on_receive(&response).map_err(|_| ())?;
        {
            let mut sequence = sequence.lock().map_err(|_| ())?;
            *sequence = sequence.checked_add(1).ok_or(())?;
        }
        match response.message {
            ParentFrame::SkillCallResponse(SkillCallResponse {
                request_ordinal,
                authorization: Some(authorization),
            }) if request_ordinal == request.request_ordinal => Ok(authorization),
            _ => Err(()),
        }
    }
}

fn backend_failure() -> EffectResult {
    EffectResult::Error(super::protocol::EffectError::new(
        EffectErrorCode::BackendFailure,
    ))
}

#[cfg(feature = "skills")]
fn prepare_bound_exports(
    request: &RunStep,
    artifacts: &[CachedSkillArtifact],
    capabilities: &InvocationCapabilityRuntime,
    events: Arc<Mutex<WorkerEventState>>,
    authorize_call: WorkerSkillCallAuthorizer,
) -> Result<
    std::collections::HashMap<
        String,
        std::collections::HashMap<String, super::realm::BoundExportInvocation>,
    >,
    (),
> {
    use std::collections::{HashMap, HashSet};

    validate_skill_cached_artifacts_bounds(artifacts)?;
    if artifacts.is_empty() {
        return Ok(HashMap::new());
    }
    if request.turn_id.is_empty() || request.tool_call_id.is_empty() {
        return Err(());
    }
    let mut prepared = HashMap::new();
    let mut seen_artifacts = HashSet::new();
    for cached in artifacts {
        let artifact = cached.artifact.as_ref();
        if !seen_artifacts.insert(artifact.id.clone()) {
            return Err(());
        }
        let mut exports = HashMap::new();
        for export in &artifact.exports {
            let metadata = WorkerEventMetadata {
                skill_id: artifact.id.clone(),
                export_name: export.name.clone(),
                turn_id: request.turn_id.clone(),
                tool_call_id: request.tool_call_id.clone(),
            };
            let call_authorizer = authorize_call.clone();
            let call_capabilities = capabilities.clone();
            let call_manifest = artifact.capability.clone();
            let call_artifact_id = artifact.id.clone();
            let call_export_name = export.name.clone();
            let call_turn_id = request.turn_id.clone();
            let call_tool_call_id = request.tool_call_id.clone();
            let authorize = Arc::new(move |call_ordinal: u32| {
                let issued = call_authorizer(
                    call_artifact_id.clone(),
                    call_export_name.clone(),
                    call_ordinal,
                )?;
                let expected_invocation = stable_invocation_id(
                    &call_turn_id,
                    &call_tool_call_id,
                    &call_artifact_id,
                    &call_export_name,
                    call_ordinal,
                );
                if issued.artifact_id != call_artifact_id
                    || issued.export_name != call_export_name
                    || issued.invocation_id.as_str() != expected_invocation
                {
                    return Err(());
                }
                let authorization = InvocationAuthorization::new(
                    issued.invocation_id,
                    call_artifact_id.clone(),
                    call_export_name.clone(),
                    call_manifest.clone(),
                    issued
                        .grants
                        .into_iter()
                        .map(|grant| (grant.capability, grant.grant_id)),
                )
                .map_err(|_| ())?;
                let invocation_id = expected_invocation;
                let handle = call_capabilities.prepare(authorization).map_err(|_| ())?;
                Ok((handle, invocation_id))
            });
            let start_events = events.clone();
            let start_metadata = metadata.clone();
            let on_start = Arc::new(move |id: String, shape: String| {
                let shape = if shape.len()
                    <= crate::extras::js::skills::telemetry::MAX_ARGUMENT_SHAPE_BYTES
                {
                    shape
                } else {
                    r#"{"truncated":true}"#.to_string()
                };
                start_events.lock().map_err(|_| ())?.start(
                    id.clone(),
                    start_metadata.clone(),
                    shape,
                );
                Ok(())
            });
            let terminal_events = events.clone();
            let on_terminal = Arc::new(move |invocation_id: String, success: bool| {
                terminal_events
                    .lock()
                    .map_err(|_| ())?
                    .terminal(&invocation_id, success);
                Ok(())
            });
            exports.insert(
                export.name.clone(),
                super::realm::BoundExportInvocation {
                    authorize,
                    on_start,
                    on_terminal,
                },
            );
        }
        prepared.insert(artifact.id.clone(), exports);
    }
    Ok(prepared)
}

#[cfg(feature = "skills")]
fn validate_skill_artifacts_bounds(artifacts: &[super::skills::SkillArtifact]) -> Result<(), ()> {
    validate_skill_artifact_refs(artifacts.len(), artifacts.iter())
}

#[cfg(feature = "skills")]
fn validate_skill_artifact_refs<'a>(
    count: usize,
    artifacts: impl IntoIterator<Item = &'a super::skills::SkillArtifact>,
) -> Result<(), ()> {
    if count > MAX_SKILL_ARTIFACTS_PER_STEP {
        return Err(());
    }
    let mut expected_grants = 0_usize;
    let mut source_bytes = 0_usize;
    for artifact in artifacts {
        source_bytes = source_bytes.checked_add(artifact.source.len()).ok_or(())?;
        if source_bytes > MAX_SKILL_SOURCE_BYTES_PER_STEP {
            return Err(());
        }
        if artifact.exports.len() > MAX_SKILL_EXPORTS_PER_ARTIFACT {
            return Err(());
        }
        expected_grants = expected_grants
            .checked_add(
                artifact
                    .exports
                    .len()
                    .checked_mul(artifact.capability.grants.len())
                    .ok_or(())?,
            )
            .ok_or(())?;
        if expected_grants > MAX_SKILL_CAPABILITY_GRANTS_PER_STEP {
            return Err(());
        }
    }
    Ok(())
}

#[cfg(feature = "skills")]
fn validate_skill_cached_artifacts_bounds(artifacts: &[CachedSkillArtifact]) -> Result<(), ()> {
    validate_skill_artifact_refs(
        artifacts.len(),
        artifacts.iter().map(|cached| cached.artifact.as_ref()),
    )
}

#[cfg(all(test, feature = "skills"))]
mod skill_authority_bound_tests {
    use super::*;
    use crate::extras::js::protocol::GrantId;
    use crate::extras::js::skills::{
        CapabilityManifest, CapabilityScope, CapabilityTier, SkillArtifact, SkillExport,
    };

    #[test]
    fn read_only_steps_reject_proposal_authority() {
        let grant = GrantId::new(uuid::Uuid::new_v4()).unwrap();
        let mut request = RunStep::new("1".into()).with_proposal_grant(grant);
        request.model_effect_profile = ModelEffectProfile::ReadOnly;
        assert!(!run_step_authority_shape_is_valid(&request));

        request.model_effect_profile = ModelEffectProfile::Full;
        assert!(run_step_authority_shape_is_valid(&request));
    }

    fn artifact(export_count: usize, capability: CapabilityManifest) -> SkillArtifact {
        SkillArtifact::new(
            "function unused() { return 0; }".into(),
            "worker cardinality fixture".into(),
            vec![],
            (0..export_count)
                .map(|index| SkillExport {
                    name: format!("export_{index}"),
                    signature: format!("export_{index}()"),
                })
                .collect(),
            vec!["true".into()],
            capability,
        )
        .unwrap()
    }

    #[test]
    fn worker_rejects_artifact_export_and_total_grant_overflow_before_preparation() {
        let pure = artifact(1, CapabilityManifest::pure());
        assert!(
            validate_skill_artifacts_bounds(&vec![pure; MAX_SKILL_ARTIFACTS_PER_STEP + 1]).is_err()
        );

        let too_many_exports = artifact(
            MAX_SKILL_EXPORTS_PER_ARTIFACT + 1,
            CapabilityManifest::pure(),
        );
        assert!(validate_skill_artifacts_bounds(&[too_many_exports]).is_err());

        let four_grants = CapabilityManifest::new(
            CapabilityTier::SideEffecting,
            vec![
                CapabilityScope::ReadFile {
                    workspace_prefixes: vec!["Cargo.toml".into()],
                },
                CapabilityScope::WriteFile {
                    workspace_prefixes: vec!["target".into()],
                },
                CapabilityScope::Fetch {
                    origins: vec!["https://example.test".into()],
                    methods: vec![crate::extras::js::skills::HttpMethod::Get],
                },
                CapabilityScope::Spawn {
                    programs: vec!["printf".into()],
                },
            ],
        )
        .unwrap();
        let grant_heavy = artifact(MAX_SKILL_EXPORTS_PER_ARTIFACT, four_grants);
        let artifact_count =
            MAX_SKILL_CAPABILITY_GRANTS_PER_STEP / (MAX_SKILL_EXPORTS_PER_ARTIFACT * 4) + 1;
        assert!(validate_skill_artifacts_bounds(&vec![grant_heavy; artifact_count]).is_err());
    }

    #[test]
    fn worker_cache_resolves_ordered_ids_only_within_the_same_turn() {
        let first = artifact(1, CapabilityManifest::pure());
        let first_id = first.id.clone();
        let mut cache = WorkerSkillCache::default();
        let mut initial = RunStep::new("1".into()).with_skills(
            vec![first],
            "cache-turn".into(),
            "cache-call-1".into(),
        );
        let compiled = cache.resolve(&mut initial).unwrap();
        assert_eq!(compiled.len(), 1);
        assert!(initial.artifacts.is_empty());
        assert!(!compiled[0].bytecode.is_empty());

        let mut reference = RunStep::new("1".into());
        reference.turn_id = "cache-turn".into();
        reference.tool_call_id = "cache-call-2".into();
        reference.cached_artifact_ids = vec![first_id.clone()];
        let reused = cache.resolve(&mut reference).unwrap();
        assert!(Arc::ptr_eq(&compiled[0].bytecode, &reused[0].bytecode));

        let mut stale = RunStep::new("1".into());
        stale.turn_id = "different-turn".into();
        stale.tool_call_id = "cache-call-3".into();
        stale.cached_artifact_ids = vec![first_id];
        assert!(cache.resolve(&mut stale).is_err());
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_run_step(
    request: RunStep,
    #[cfg(feature = "skills")] artifacts: Vec<CachedSkillArtifact>,
    limits: ExecutionLimits,
    effects: Option<ModelEffectDispatcher>,
    _wire_effects: WorkerEffectDispatcher,
    terminal_requested: Arc<AtomicBool>,
    console: Arc<Mutex<Vec<ConsoleRecord>>>,
    #[cfg(feature = "skills")] authorize_skill_call: WorkerSkillCallAuthorizer,
) -> StepResult {
    #[cfg(feature = "skills")]
    if !run_step_authority_shape_is_valid(&request) {
        return StepResult {
            outcome: StepOutcome::Error(JsErrorCode::Internal),
            console: Vec::new(),
            diagnostic: Some(Diagnostic {
                class: DiagnosticClass::Internal,
                stage: DiagnosticStage::Initialization,
                script_role: ScriptRole::Model,
                exception_class: None,
                line: None,
                column: None,
                hint: None,
            }),
            skill_events: Vec::new(),
            evidence_complete: false,
        };
    }
    #[cfg(feature = "skills")]
    let event_state = Arc::new(Mutex::new(WorkerEventState::default()));
    #[cfg(feature = "skills")]
    let capability_runtime = {
        let effects = _wire_effects.clone();
        InvocationCapabilityRuntime::new(move |effect| {
            Ok(effects(
                effect.request.grant_id,
                effect.request.advisory,
                effect.request.operation,
            ))
        })
    };
    #[cfg(feature = "skills")]
    let _capability_lifecycle = WorkerCapabilityLifecycle::new(capability_runtime.clone());
    #[cfg(feature = "skills")]
    let bindings = match prepare_bound_exports(
        &request,
        &artifacts,
        &capability_runtime,
        event_state.clone(),
        authorize_skill_call,
    ) {
        Ok(bindings) => bindings,
        Err(()) => {
            return StepResult {
                outcome: StepOutcome::Error(JsErrorCode::Internal),
                console: Vec::new(),
                diagnostic: Some(Diagnostic {
                    class: DiagnosticClass::Internal,
                    stage: DiagnosticStage::Initialization,
                    script_role: ScriptRole::SkillSource,
                    exception_class: None,
                    line: None,
                    column: None,
                    hint: None,
                }),
                skill_events: Vec::new(),
                evidence_complete: false,
            };
        }
    };
    #[cfg(feature = "skills")]
    let proposal_effects = request.proposal_grant_id.clone().map(|grant_id| {
        let effects = _wire_effects;
        Rc::new(move |operation| {
            effects(grant_id.clone(), AdvisoryAttribution::default(), operation)
        }) as ModelEffectDispatcher
    });
    let execution = execute_fresh_step(
        &request.code,
        ScriptRole::Model,
        limits,
        console.clone(),
        effects,
        terminal_requested,
        request.spawn_available,
        request.call_tool_available,
        request.model_effect_profile,
        #[cfg(feature = "skills")]
        proposal_effects,
        #[cfg(feature = "skills")]
        &artifacts,
        #[cfg(feature = "skills")]
        &bindings,
        #[cfg(feature = "skills")]
        &capability_runtime,
        #[cfg(feature = "skills")]
        event_state.clone(),
        #[cfg(feature = "skills")]
        &request.turn_id,
        #[cfg(feature = "skills")]
        &request.tool_call_id,
    );
    let console = console
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    #[cfg(feature = "skills")]
    {
        let outcome = match &execution {
            Ok(outcome) => outcome,
            Err(failure) => &failure.outcome,
        };
        if let Ok(mut state) = event_state.lock() {
            state.finalize_pending(outcome);
        }
    }
    #[cfg(feature = "skills")]
    let skill_events = event_state
        .lock()
        .map(|state| state.events.clone())
        .unwrap_or_default();
    match execution {
        Ok(outcome) => StepResult {
            outcome,
            console,
            diagnostic: None,
            #[cfg(feature = "skills")]
            skill_events,
            #[cfg(feature = "skills")]
            evidence_complete: true,
        },
        Err(failure) => StepResult {
            outcome: failure.outcome,
            console,
            diagnostic: Some(failure.diagnostic),
            #[cfg(feature = "skills")]
            skill_events,
            #[cfg(feature = "skills")]
            evidence_complete: true,
        },
    }
}

#[cfg(feature = "skills")]
fn run_step_authority_shape_is_valid(request: &RunStep) -> bool {
    request.model_effect_profile == ModelEffectProfile::Full || request.proposal_grant_id.is_none()
}

// These arguments are the complete per-request security context and keeping them
// explicit makes fresh-runtime construction and capability binding auditable.
#[allow(clippy::too_many_arguments)]
fn execute_fresh_step(
    source: &str,
    role: ScriptRole,
    limits: ExecutionLimits,
    console: Arc<Mutex<Vec<ConsoleRecord>>>,
    effects: Option<ModelEffectDispatcher>,
    terminal_requested: Arc<AtomicBool>,
    spawn_available: bool,
    call_tool_available: bool,
    model_effect_profile: ModelEffectProfile,
    #[cfg(feature = "skills")] proposal_effects: Option<ModelEffectDispatcher>,
    #[cfg(feature = "skills")] artifacts: &[CachedSkillArtifact],
    #[cfg(feature = "skills")] bindings: &std::collections::HashMap<
        String,
        std::collections::HashMap<String, super::realm::BoundExportInvocation>,
    >,
    #[cfg(feature = "skills")] capability_runtime: &InvocationCapabilityRuntime,
    #[cfg(feature = "skills")] event_state: Arc<Mutex<WorkerEventState>>,
    #[cfg(feature = "skills")] turn_id: &str,
    #[cfg(feature = "skills")] tool_call_id: &str,
) -> Result<StepOutcome, ClosedFailure> {
    let runtime = Runtime::new().map_err(|error| initialization_failure(error, role))?;
    let result = (|| {
        runtime.set_max_stack_size(STACK_LIMIT);
        let deadline = Instant::now() + limits.timeout;
        let interrupted = Arc::new(AtomicBool::new(false));
        let interrupt_flag = interrupted.clone();
        let terminal_interrupt = terminal_requested.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let expired = deadline_passed(deadline);
            if expired {
                interrupt_flag.store(true, Ordering::Relaxed);
            }
            expired || terminal_interrupt.load(Ordering::Acquire)
        })));

        let context =
            Context::full(&runtime).map_err(|error| initialization_failure(error, role))?;
        let bytecode = trusted_bootstrap_bytecode().ok_or_else(|| {
            ClosedFailure::error(JsErrorCode::Internal, DiagnosticStage::Initialization, role)
        })?;
        let functions = load_trusted_bootstrap_functions(&context, bytecode).map_err(|error| {
            classify_error(
                &context,
                error,
                deadline,
                &interrupted,
                DiagnosticStage::Initialization,
                role,
            )
        })?;
        install_console(&context, console, functions.console_wrapper.clone()).map_err(|error| {
            classify_error(
                &context,
                error,
                deadline,
                &interrupted,
                DiagnosticStage::Initialization,
                role,
            )
        })?;
        if let Some(effects) = effects {
            if model_effect_profile == ModelEffectProfile::Full {
                install_session_state_globals(
                    &context,
                    effects.clone(),
                    functions.session_result_wrapper.clone(),
                    functions.scratch_put_wrapper.clone(),
                    functions.scratch_get_wrapper.clone(),
                )
                .map_err(|error| {
                    classify_error(
                        &context,
                        error,
                        deadline,
                        &interrupted,
                        DiagnosticStage::Initialization,
                        role,
                    )
                })?;
            }
            if model_effect_profile == ModelEffectProfile::Full {
                install_extended_effect_globals(
                    &context,
                    effects.clone(),
                    spawn_available,
                    call_tool_available,
                )
                .map_err(|error| {
                    classify_error(
                        &context,
                        error,
                        deadline,
                        &interrupted,
                        DiagnosticStage::Initialization,
                        role,
                    )
                })?;
            }
            install_model_effect_globals(&context, effects, spawn_available, model_effect_profile)
                .map_err(|error| {
                    classify_error(
                        &context,
                        error,
                        deadline,
                        &interrupted,
                        DiagnosticStage::Initialization,
                        role,
                    )
                })?;
        }
        #[cfg(feature = "skills")]
        if model_effect_profile == ModelEffectProfile::Full
            && let Some(proposal_effects) = proposal_effects
        {
            install_proposal_global(&context, proposal_effects).map_err(|error| {
                classify_error(
                    &context,
                    error,
                    deadline,
                    &interrupted,
                    DiagnosticStage::Initialization,
                    role,
                )
            })?;
        }
        let clone = if role == ScriptRole::Model {
            functions.model_result_clone
        } else {
            functions.strict_clone
        };
        let string_gate = functions.string_gate;
        let exception_inspector = functions.exception_inspector;
        let async_completion_value = functions.async_completion_value;
        let exception_diagnostics = ExceptionDiagnostics {
            inspector: &exception_inspector,
            model_source: (role == ScriptRole::Model).then_some(source),
        };
        #[cfg(feature = "skills")]
        let mut loaded_artifacts = Vec::with_capacity(artifacts.len());
        #[cfg(feature = "skills")]
        for cached in artifacts {
            let artifact = cached.artifact.as_ref();
            let artifact_bindings = bindings.get(&artifact.id).cloned().ok_or_else(|| {
                ClosedFailure::error(
                    JsErrorCode::Internal,
                    DiagnosticStage::Initialization,
                    ScriptRole::SkillSource,
                )
            })?;
            let loaded = super::realm::load_artifact_with_bound_exports_bytecode(
                &runtime,
                &context,
                artifact,
                &cached.bytecode,
                capability_runtime.clone(),
                artifact_bindings,
            )
            .map_err(|_| {
                ClosedFailure::error(
                    JsErrorCode::Internal,
                    DiagnosticStage::Initialization,
                    ScriptRole::SkillSource,
                )
            })?;
            loaded_artifacts.push(loaded);
            event_state
                .lock()
                .map_err(|_| {
                    ClosedFailure::error(
                        JsErrorCode::Internal,
                        DiagnosticStage::Initialization,
                        ScriptRole::SkillSource,
                    )
                })?
                .injected(
                    artifact.id.clone(),
                    turn_id.to_string(),
                    tool_call_id.to_string(),
                );
        }
        let value = evaluate(
            &context,
            source,
            &runtime,
            deadline,
            &interrupted,
            role,
            &exception_diagnostics,
        )?;
        let mut remaining_jobs = limits.max_pending_jobs;
        drain_jobs(
            &runtime,
            deadline,
            &interrupted,
            &mut remaining_jobs,
            role,
            &exception_diagnostics,
        )?;
        settle_and_convert(
            &runtime,
            &context,
            value,
            clone,
            string_gate,
            async_completion_value,
            deadline,
            &interrupted,
            role,
            &exception_diagnostics,
        )
    })();
    if runtime.allocation_failed() {
        Err(ClosedFailure::out_of_memory(
            DiagnosticStage::Evaluation,
            role,
        ))
    } else {
        result
    }
}

fn install_console(
    context: &Context,
    records: Arc<Mutex<Vec<ConsoleRecord>>>,
    wrapper: Persistent<Function<'static>>,
) -> rquickjs::Result<()> {
    context.with(|ctx| {
        let console = Object::new(ctx.clone())?;
        let wrapper = wrapper.restore(&ctx)?;
        for (name, level) in [
            ("log", ConsoleLevel::Log),
            ("info", ConsoleLevel::Log),
            ("debug", ConsoleLevel::Log),
            ("warn", ConsoleLevel::Warn),
            ("error", ConsoleLevel::Error),
        ] {
            let records = records.clone();
            let emit = Function::new(ctx.clone(), move |text: String, truncated: bool| {
                record_console(&records, level, text, truncated);
            })?;
            let function: Function = wrapper.clone().call((emit,))?;
            console.set(name, function)?;
        }
        ctx.globals().set("console", console)
    })
}

fn record_console(
    records: &Arc<Mutex<Vec<ConsoleRecord>>>,
    level: ConsoleLevel,
    text: String,
    already_truncated: bool,
) {
    let mut records = records
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if records.len() >= MAX_CONSOLE_RECORDS {
        if let Some(last) = records.last_mut() {
            last.truncated = true;
        }
        return;
    }
    let used = records
        .iter()
        .map(|record| record.text.len())
        .sum::<usize>();
    let available = MAX_CONSOLE_BYTES.saturating_sub(used);
    if available == 0 {
        if let Some(last) = records.last_mut() {
            last.truncated = true;
        }
        return;
    }
    let maximum = available.min(MAX_CONSOLE_RECORD_BYTES);
    let bounded = crate::byte_text::clip_to_bytes(&text, maximum).0.to_owned();
    records.push(ConsoleRecord {
        level,
        truncated: already_truncated || bounded.len() < text.len(),
        text: bounded,
    });
}

fn evaluate(
    context: &Context,
    source: &str,
    runtime: &Runtime,
    deadline: Instant,
    interrupted: &AtomicBool,
    role: ScriptRole,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> Result<Persistent<Value<'static>>, ClosedFailure> {
    let result = context
        .with(|ctx| {
            let filename = if role == ScriptRole::Model {
                MODEL_SCRIPT_NAME
            } else {
                "mini-agent-verification.js"
            };
            let mut options = EvalOptions::default();
            options.filename = Some(filename.to_string());
            options.promise = role == ScriptRole::Model;
            ctx.eval_with_options::<Value, _>(source, options)
                .map(|value| Persistent::save(&ctx, value))
        })
        .map_err(|error| {
            context.with(|ctx| {
                classify_ctx_error(
                    &ctx,
                    error,
                    deadline,
                    interrupted,
                    DiagnosticStage::Evaluation,
                    role,
                    Some(exception_diagnostics),
                )
            })
        });
    if runtime.allocation_failed() {
        Err(ClosedFailure::out_of_memory(
            DiagnosticStage::Evaluation,
            role,
        ))
    } else {
        result
    }
}

fn drain_jobs(
    runtime: &Runtime,
    deadline: Instant,
    interrupted: &AtomicBool,
    remaining_jobs: &mut usize,
    role: ScriptRole,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> Result<(), ClosedFailure> {
    loop {
        if runtime.allocation_failed() {
            return Err(ClosedFailure::out_of_memory(
                DiagnosticStage::JobDrain,
                role,
            ));
        }
        if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
            return Err(ClosedFailure::timeout(DiagnosticStage::JobDrain, role));
        }
        if *remaining_jobs == 0 {
            return if runtime.is_job_pending() {
                Err(ClosedFailure::error(
                    JsErrorCode::JobLimit,
                    DiagnosticStage::JobDrain,
                    role,
                ))
            } else {
                Ok(())
            };
        }
        let step = runtime.execute_pending_job(|ctx| {
            let allocation_failed = runtime.allocation_failed();
            if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
                let _ = ctx.catch();
                ClosedFailure::timeout(DiagnosticStage::JobDrain, role)
            } else if allocation_failed {
                let _ = ctx.catch();
                ClosedFailure::out_of_memory(DiagnosticStage::JobDrain, role)
            } else {
                let thrown = ctx.catch();
                classify_thrown_exception(
                    ctx,
                    thrown,
                    deadline,
                    interrupted,
                    DiagnosticStage::JobDrain,
                    role,
                    exception_diagnostics,
                )
            }
        });
        match step {
            Ok(true) => *remaining_jobs -= 1,
            Ok(false) => return Ok(()),
            Err(failure) => return Err(failure),
        }
    }
}

// Settlement receives the already-captured runtime guards as separate values so
// no reusable QuickJS state can be hidden in a context object.
#[allow(clippy::too_many_arguments)]
fn settle_and_convert(
    runtime: &Runtime,
    context: &Context,
    value: Persistent<Value<'static>>,
    clone: Persistent<Function<'static>>,
    string_gate: Persistent<Function<'static>>,
    async_completion_value: Persistent<Function<'static>>,
    deadline: Instant,
    interrupted: &AtomicBool,
    role: ScriptRole,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> Result<StepOutcome, ClosedFailure> {
    const MAX_PROMISE_UNWRAPS: usize = 64;

    context.with(|ctx| {
        let mut value = value.restore(&ctx).map_err(|error| {
            classify_ctx_error(
                &ctx,
                error,
                deadline,
                interrupted,
                DiagnosticStage::ResultConversion,
                role,
                Some(exception_diagnostics),
            )
        })?;
        let mut unwrap_async_completion = role == ScriptRole::Model;
        let mut promise_unwraps = 0_usize;
        loop {
            if let Some(promise) = value.as_promise() {
                if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
                    return Err(ClosedFailure::timeout(
                        DiagnosticStage::ResultConversion,
                        role,
                    ));
                }
                if runtime.allocation_failed() {
                    return Err(ClosedFailure::out_of_memory(
                        DiagnosticStage::ResultConversion,
                        role,
                    ));
                }
                if promise_unwraps >= MAX_PROMISE_UNWRAPS {
                    return Err(ClosedFailure::error(
                        JsErrorCode::JobLimit,
                        DiagnosticStage::ResultConversion,
                        role,
                    ));
                }
                promise_unwraps += 1;
                value = match promise.state() {
                    PromiseState::Resolved => promise
                        .result::<Value>()
                        .and_then(Result::ok)
                        .ok_or_else(|| {
                            ClosedFailure::error(
                                JsErrorCode::Internal,
                                DiagnosticStage::ResultConversion,
                                role,
                            )
                        })?,
                    PromiseState::Rejected => {
                        let rejected = promise.result::<Value>();
                        if runtime.allocation_failed() {
                            if matches!(rejected, Some(Err(Error::Exception))) {
                                let _ = ctx.catch();
                            }
                            return Err(ClosedFailure::out_of_memory(
                                DiagnosticStage::Evaluation,
                                role,
                            ));
                        }
                        let Some(Err(error)) = rejected else {
                            return Err(ClosedFailure::error(
                                JsErrorCode::Internal,
                                DiagnosticStage::Evaluation,
                                role,
                            ));
                        };
                        return Err(classify_ctx_error(
                            &ctx,
                            error,
                            deadline,
                            interrupted,
                            DiagnosticStage::Evaluation,
                            role,
                            Some(exception_diagnostics),
                        ));
                    }
                    PromiseState::Pending => {
                        return Err(ClosedFailure::error(
                            JsErrorCode::Unsettled,
                            DiagnosticStage::JobDrain,
                            role,
                        ));
                    }
                };
                continue;
            }
            if unwrap_async_completion {
                unwrap_async_completion = false;
                let extractor = async_completion_value.clone().restore(&ctx).map_err(|_| {
                    ClosedFailure::error(
                        JsErrorCode::Internal,
                        DiagnosticStage::ResultConversion,
                        role,
                    )
                })?;
                value = extractor.call((value,)).map_err(|error| {
                    if matches!(error, Error::Exception) {
                        let _ = ctx.catch();
                    }
                    if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
                        ClosedFailure::timeout(DiagnosticStage::ResultConversion, role)
                    } else if runtime.allocation_failed() {
                        ClosedFailure::out_of_memory(DiagnosticStage::ResultConversion, role)
                    } else {
                        ClosedFailure::error(
                            JsErrorCode::Internal,
                            DiagnosticStage::ResultConversion,
                            role,
                        )
                    }
                })?;
                continue;
            }
            break;
        }
        convert_value(
            &ctx,
            value,
            clone,
            string_gate,
            deadline,
            interrupted,
            role,
            exception_diagnostics,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn convert_value<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    clone: Persistent<Function<'static>>,
    string_gate: Persistent<Function<'static>>,
    deadline: Instant,
    interrupted: &AtomicBool,
    role: ScriptRole,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> Result<StepOutcome, ClosedFailure> {
    if value.is_undefined() || value.is_null() {
        return Ok(StepOutcome::Void);
    }
    if value.is_string() {
        let string_gate = string_gate.restore(ctx).map_err(|error| {
            classify_ctx_error(
                ctx,
                error,
                deadline,
                interrupted,
                DiagnosticStage::ResultConversion,
                role,
                Some(exception_diagnostics),
            )
        })?;
        let bounded = string_gate.call::<_, String>((value,)).map_err(|error| {
            let failure = classify_ctx_error(
                ctx,
                error,
                deadline,
                interrupted,
                DiagnosticStage::ResultConversion,
                role,
                Some(exception_diagnostics),
            );
            match failure.outcome {
                StepOutcome::Timeout | StepOutcome::OutOfMemory => failure,
                _ => ClosedFailure::error(
                    JsErrorCode::InvalidResult,
                    DiagnosticStage::ResultConversion,
                    role,
                ),
            }
        })?;
        return Ok(StepOutcome::Value(bounded));
    }
    let primitive = if let Some(value) = value.as_int() {
        Some(value.to_string())
    } else if let Some(value) = value.as_float() {
        value.is_finite().then(|| value.to_string())
    } else {
        value.as_bool().map(|value| value.to_string())
    };
    if let Some(primitive) = primitive {
        return if primitive.len() <= MAX_RESULT_BYTES {
            Ok(StepOutcome::Value(primitive))
        } else {
            Err(ClosedFailure::error(
                JsErrorCode::InvalidResult,
                DiagnosticStage::ResultConversion,
                role,
            ))
        };
    }
    if !value.is_object() {
        return Err(ClosedFailure::error(
            JsErrorCode::InvalidResult,
            DiagnosticStage::ResultConversion,
            role,
        ));
    }
    let clone = clone.restore(ctx).map_err(|error| {
        classify_ctx_error(
            ctx,
            error,
            deadline,
            interrupted,
            DiagnosticStage::ResultConversion,
            role,
            Some(exception_diagnostics),
        )
    })?;
    let encoded = clone.call::<_, String>((value,)).map_err(|error| {
        let failure = classify_ctx_error(
            ctx,
            error,
            deadline,
            interrupted,
            DiagnosticStage::ResultConversion,
            role,
            Some(exception_diagnostics),
        );
        match failure.outcome {
            StepOutcome::Timeout | StepOutcome::OutOfMemory => failure,
            _ => ClosedFailure::error(
                JsErrorCode::InvalidResult,
                DiagnosticStage::ResultConversion,
                role,
            ),
        }
    })?;
    bound_encoded_result(encoded, role)
        .map(StepOutcome::Value)
        .ok_or_else(|| {
            ClosedFailure::error(
                JsErrorCode::InvalidResult,
                DiagnosticStage::ResultConversion,
                role,
            )
        })
}

/// Bound a JSON-encoded completion value. A model step's oversized value is
/// cut on a character boundary with a marker naming its size and the cap
/// (the text is then no longer valid JSON, and says so); verification roles
/// keep the strict contract and fail.
fn bound_encoded_result(encoded: String, role: ScriptRole) -> Option<String> {
    if encoded.len() <= MAX_RESULT_BYTES {
        return Some(encoded);
    }
    if role != ScriptRole::Model {
        return None;
    }
    let marker = format!(
        "\n[... js result truncated: the JSON value is {} bytes, the first {{shown}} shown (no longer valid JSON); returned values are capped at {} bytes. Return a narrower projection, use result() for structured data up to 256 KiB, or keep it with scratch_put and read it in parts ...]",
        encoded.len(),
        MAX_RESULT_BYTES
    );
    let mut end = MAX_RESULT_BYTES - marker.len() - 16;
    while !encoded.is_char_boundary(end) {
        end -= 1;
    }
    let mut bounded = encoded[..end].to_string();
    bounded.push_str(&marker.replace("{shown}", &end.to_string()));
    debug_assert!(bounded.len() <= MAX_RESULT_BYTES);
    Some(bounded)
}

fn initialization_failure(error: Error, role: ScriptRole) -> ClosedFailure {
    if matches!(error, Error::Allocation) {
        ClosedFailure::out_of_memory(DiagnosticStage::Initialization, role)
    } else {
        ClosedFailure::error(JsErrorCode::Internal, DiagnosticStage::Initialization, role)
    }
}

fn classify_error(
    context: &Context,
    error: Error,
    deadline: Instant,
    interrupted: &AtomicBool,
    stage: DiagnosticStage,
    role: ScriptRole,
) -> ClosedFailure {
    context.with(|ctx| classify_ctx_error(&ctx, error, deadline, interrupted, stage, role, None))
}

fn classify_ctx_error(
    ctx: &Ctx<'_>,
    error: Error,
    deadline: Instant,
    interrupted: &AtomicBool,
    stage: DiagnosticStage,
    role: ScriptRole,
    exception_diagnostics: Option<&ExceptionDiagnostics<'_>>,
) -> ClosedFailure {
    if super::memory::allocation_failed(ctx) {
        if matches!(error, Error::Exception) {
            let _ = ctx.catch();
        }
        return ClosedFailure::out_of_memory(stage, role);
    }
    if interrupted.load(Ordering::Relaxed) || deadline_passed(deadline) {
        if matches!(error, Error::Exception) {
            let _ = ctx.catch();
        }
        return ClosedFailure::timeout(stage, role);
    }
    if matches!(error, Error::Allocation) {
        return ClosedFailure::out_of_memory(stage, role);
    }
    if !matches!(error, Error::Exception) {
        return ClosedFailure::error(JsErrorCode::Internal, stage, role);
    }

    let thrown = ctx.catch();
    exception_diagnostics.map_or_else(
        || ClosedFailure::error(JsErrorCode::Exception, stage, role),
        |diagnostics| {
            classify_thrown_exception(ctx, thrown, deadline, interrupted, stage, role, diagnostics)
        },
    )
}

#[cfg(feature = "skills")]
fn execute_verification(request: VerifyArtifact, limits: ExecutionLimits) -> VerificationResult {
    if request.cases.is_empty()
        || request.cases.len() > MAX_VERIFICATION_CASES
        || request.cases.iter().any(|case| {
            case.case_id.is_empty()
                || case.case_id.len() > MAX_VERIFICATION_CASE_ID_BYTES
                || case.script.len() > MAX_RESULT_BYTES
        })
    {
        return VerificationResult {
            passed: false,
            cases: Vec::new(),
            loader_version: VERIFICATION_LOADER_VERSION,
        };
    }
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(_) => return failed_skill_verification(&request, DiagnosticClass::Internal),
    };
    runtime.set_max_stack_size(STACK_LIMIT);
    let deadline = Instant::now() + limits.timeout;
    let interrupted = Arc::new(AtomicBool::new(false));
    let interrupt_flag = interrupted.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let expired = deadline_passed(deadline);
        if expired {
            interrupt_flag.store(true, Ordering::Relaxed);
        }
        expired
    })));

    let mut results = Vec::with_capacity(request.cases.len());
    let transcript_budget = super::skills::fakes::VerificationTranscriptBudget::new();
    let mut transcript_calls_remaining = super::skills::fakes::VERIFICATION_TRANSCRIPT_MAX_CALLS;
    let mut terminal = None;
    for (case_index, case) in request.cases.iter().enumerate() {
        if let Some(diagnostic) = terminal.clone() {
            results.push(failed_case(case.case_id.clone(), diagnostic));
            continue;
        }
        if runtime.is_job_pending() {
            let diagnostic = diagnostic(
                DiagnosticClass::Contract,
                DiagnosticStage::JobDrain,
                verification_case_role(&case.kind),
            );
            terminal = Some(diagnostic.clone());
            results.push(failed_case(case.case_id.clone(), diagnostic));
            continue;
        }
        let mut result = execute_isolated_skill_verification_case(
            &runtime,
            &request.artifact,
            case,
            case_index,
            deadline,
            &interrupted,
            limits.max_pending_jobs,
            transcript_budget.clone(),
        );
        if transcript_budget.exceeded() {
            let limit_diagnostic = diagnostic(
                DiagnosticClass::Contract,
                DiagnosticStage::Verification,
                verification_case_role(&case.kind),
            );
            result = failed_case(case.case_id.clone(), limit_diagnostic.clone());
            terminal = Some(limit_diagnostic);
        }
        if result.transcript.call_count() > transcript_calls_remaining {
            if result.passed {
                result = failed_case(
                    case.case_id.clone(),
                    diagnostic(
                        DiagnosticClass::Contract,
                        DiagnosticStage::Verification,
                        verification_case_role(&case.kind),
                    ),
                );
            }
            result
                .transcript
                .limit_call_count(&mut transcript_calls_remaining);
        } else {
            transcript_calls_remaining -= result.transcript.call_count();
        }
        if runtime.allocation_failed()
            && result
                .diagnostic
                .as_ref()
                .is_none_or(|d| d.class != DiagnosticClass::ResourceLimit)
        {
            result.passed = false;
            result.diagnostic = Some(diagnostic(
                DiagnosticClass::ResourceLimit,
                DiagnosticStage::Verification,
                verification_case_role(&case.kind),
            ));
        }
        if result.diagnostic.as_ref().is_some_and(|diagnostic| {
            diagnostic.class == DiagnosticClass::ResourceLimit
                || diagnostic.stage == DiagnosticStage::JobDrain
        }) {
            terminal = result.diagnostic.clone();
        }
        results.push(result);
    }
    VerificationResult {
        passed: results.iter().all(|case| case.passed),
        cases: results,
        loader_version: VERIFICATION_LOADER_VERSION,
    }
}

#[cfg(feature = "skills")]
fn verification_case_role(kind: &super::protocol::VerificationCaseKind) -> ScriptRole {
    use super::protocol::VerificationCaseKind;
    match kind {
        VerificationCaseKind::Embedded => ScriptRole::EmbeddedTest,
        VerificationCaseKind::Mutation { .. } => ScriptRole::MutationTest,
        VerificationCaseKind::Inherited => ScriptRole::InheritedTest,
        VerificationCaseKind::HeldOut { .. } => ScriptRole::HeldOutTest,
    }
}

#[cfg(feature = "skills")]
#[allow(clippy::too_many_arguments)]
fn execute_isolated_skill_verification_case(
    runtime: &Runtime,
    artifact: &super::skills::SkillArtifact,
    case: &super::protocol::VerificationCase,
    case_index: usize,
    deadline: Instant,
    interrupted: &AtomicBool,
    max_pending_jobs: usize,
    transcript_budget: super::skills::fakes::VerificationTranscriptBudget,
) -> VerificationCaseResult {
    use super::protocol::VerificationCaseKind;
    use super::skills::fakes::{FakeHostGlobals, FakeTranscript};

    let role = verification_case_role(&case.kind);
    let fakes =
        FakeHostGlobals::with_transcript_budget(artifact.capability.clone(), transcript_budget);
    if let VerificationCaseKind::HeldOut {
        fake_files,
        fake_spawns,
        fake_fetches,
        ..
    } = &case.kind
        && (fake_files.len() > 32
            || fake_files.iter().any(|(path, contents)| {
                path.is_empty() || path.len() > 4 * 1024 || contents.len() > 64 * 1024
            })
            || fake_files
                .iter()
                .any(|(path, contents)| fakes.seed_file(path, contents).is_err())
            || fake_spawns
                .iter()
                .any(|fixture| fakes.seed_spawn(fixture).is_err())
            || fake_fetches
                .iter()
                .any(|fixture| fakes.seed_fetch(fixture).is_err()))
    {
        return VerificationCaseResult {
            case_id: case.case_id.clone(),
            passed: false,
            diagnostic: Some(diagnostic(
                DiagnosticClass::Contract,
                DiagnosticStage::Initialization,
                role,
            )),
            transcript: FakeTranscript::default(),
        };
    }
    let dispatch_fakes = fakes.clone();
    let manifest = artifact.capability.clone();
    let capabilities = InvocationCapabilityRuntime::new(move |effect| {
        execute_verification_fake(&manifest, &dispatch_fakes, effect.request.operation)
    });
    let bindings = match prepare_verification_bindings(artifact, &capabilities, case_index) {
        Ok(bindings) => bindings,
        Err(()) => {
            return VerificationCaseResult {
                case_id: case.case_id.clone(),
                passed: false,
                diagnostic: Some(diagnostic(
                    DiagnosticClass::Internal,
                    DiagnosticStage::Initialization,
                    role,
                )),
                transcript: fakes.transcript().bounded_for_wire(),
            };
        }
    };
    let context = match Context::full(runtime) {
        Ok(context) => context,
        Err(_) => {
            return VerificationCaseResult {
                case_id: case.case_id.clone(),
                passed: false,
                diagnostic: Some(diagnostic(
                    DiagnosticClass::Internal,
                    DiagnosticStage::Initialization,
                    role,
                )),
                transcript: fakes.transcript().bounded_for_wire(),
            };
        }
    };
    let Some(bytecode) = trusted_bootstrap_bytecode() else {
        return VerificationCaseResult {
            case_id: case.case_id.clone(),
            passed: false,
            diagnostic: Some(diagnostic(
                DiagnosticClass::Internal,
                DiagnosticStage::Initialization,
                role,
            )),
            transcript: fakes.transcript().bounded_for_wire(),
        };
    };
    let exception_inspector = match load_trusted_bootstrap_functions(&context, bytecode) {
        Ok(functions) => functions.exception_inspector,
        Err(_) => {
            return VerificationCaseResult {
                case_id: case.case_id.clone(),
                passed: false,
                diagnostic: Some(diagnostic(
                    DiagnosticClass::Internal,
                    DiagnosticStage::Initialization,
                    role,
                )),
                transcript: fakes.transcript().bounded_for_wire(),
            };
        }
    };
    let exception_diagnostics = ExceptionDiagnostics {
        inspector: &exception_inspector,
        model_source: None,
    };
    let mutation = match &case.kind {
        VerificationCaseKind::Mutation {
            export_name,
            mutation,
        } => Some((export_name.as_str(), *mutation)),
        _ => None,
    };
    let loaded = match super::realm::load_artifact_with_bound_exports_for_verification(
        runtime,
        &context,
        artifact,
        capabilities.clone(),
        bindings,
        mutation,
    ) {
        Ok(loaded) => loaded,
        Err(error) => {
            // Realm errors are deliberately closed, so preserve the worker-owned
            // interrupt flag before translating the loader's error category.
            let class = if runtime.allocation_failed() || interrupted.load(Ordering::Relaxed) {
                DiagnosticClass::ResourceLimit
            } else {
                match error {
                    super::realm::RealmError::Identity
                    | super::realm::RealmError::InvalidExport
                    | super::realm::RealmError::DuplicateExport
                    | super::realm::RealmError::ExportCollision
                    | super::realm::RealmError::MissingExport
                    | super::realm::RealmError::PendingInitializationJobs => {
                        DiagnosticClass::Contract
                    }
                    super::realm::RealmError::Initialization
                    | super::realm::RealmError::PrivateLibraryCompilation
                    | super::realm::RealmError::PrivateLibraryBytecodeLoad
                    | super::realm::RealmError::PrivateLibraryModuleEvaluation
                    | super::realm::RealmError::PrivateLibraryExportLookup
                    | super::realm::RealmError::PrivateLibraryFactoryExecution
                    | super::realm::RealmError::WrapperInstallation => DiagnosticClass::Exception,
                }
            };
            return VerificationCaseResult {
                case_id: case.case_id.clone(),
                passed: false,
                diagnostic: Some(diagnostic(
                    class,
                    DiagnosticStage::Initialization,
                    ScriptRole::SkillSource,
                )),
                transcript: fakes.transcript().bounded_for_wire(),
            };
        }
    };
    if runtime.allocation_failed() {
        return failed_case(
            case.case_id.clone(),
            diagnostic(
                DiagnosticClass::ResourceLimit,
                DiagnosticStage::Initialization,
                ScriptRole::SkillSource,
            ),
        );
    }
    let mut remaining_jobs = max_pending_jobs;
    let mut result = match &case.kind {
        VerificationCaseKind::Embedded | VerificationCaseKind::Inherited => {
            execute_verification_case(
                runtime,
                &context,
                case.case_id.clone(),
                &case.script,
                role,
                deadline,
                interrupted,
                &mut remaining_jobs,
                &exception_diagnostics,
            )
            .0
        }
        VerificationCaseKind::HeldOut { expected, .. } => execute_held_out_verification_case(
            runtime,
            &context,
            case,
            expected,
            deadline,
            interrupted,
            &mut remaining_jobs,
            &exception_diagnostics,
        ),
        VerificationCaseKind::Mutation { .. } => execute_mutation_verification_case(
            runtime,
            &context,
            artifact,
            &case.case_id,
            deadline,
            interrupted,
            &mut remaining_jobs,
            &exception_diagnostics,
        ),
    };
    drop(loaded);
    drop(context);
    if runtime.is_job_pending() && result.passed {
        result = failed_case(
            case.case_id.clone(),
            diagnostic(DiagnosticClass::Contract, DiagnosticStage::JobDrain, role),
        );
    }
    let transcript = fakes.transcript();
    if transcript.exceeds_wire_call_limit() && result.passed {
        result = failed_case(
            case.case_id.clone(),
            diagnostic(
                DiagnosticClass::Contract,
                DiagnosticStage::Verification,
                role,
            ),
        );
    }
    result.transcript = transcript.bounded_for_wire();
    result
}

#[cfg(feature = "skills")]
fn prepare_verification_bindings(
    artifact: &super::skills::SkillArtifact,
    capabilities: &InvocationCapabilityRuntime,
    case_index: usize,
) -> Result<std::collections::HashMap<String, super::realm::BoundExportInvocation>, ()> {
    use std::collections::HashMap;

    let mut bindings = HashMap::with_capacity(artifact.exports.len());
    for (export_index, export) in artifact.exports.iter().enumerate() {
        let capabilities = capabilities.clone();
        let artifact_id = artifact.id.clone();
        let export_name = export.name.clone();
        let manifest = artifact.capability.clone();
        let authorize = Arc::new(move |call_ordinal: u32| {
            let invocation = format!("verify-{case_index}-{export_index}-{call_ordinal}");
            let invocation_id =
                super::protocol::InvocationId::new(invocation.clone()).map_err(|_| ())?;
            let authorization = InvocationAuthorization::new(
                invocation_id,
                artifact_id.clone(),
                export_name.clone(),
                manifest.clone(),
                manifest.grants.iter().map(|scope| {
                    (
                        scope.capability(),
                        super::protocol::GrantId::new(uuid::Uuid::new_v4())
                            .expect("random verification grant is non-nil"),
                    )
                }),
            )
            .map_err(|_| ())?;
            let handle = capabilities.prepare(authorization).map_err(|_| ())?;
            Ok((handle, invocation))
        });
        bindings.insert(
            export.name.clone(),
            super::realm::BoundExportInvocation {
                authorize,
                on_start: Arc::new(|_, _| Ok(())),
                on_terminal: Arc::new(|_, _| Ok(())),
            },
        );
    }
    Ok(bindings)
}

#[cfg(feature = "skills")]
fn execute_verification_fake(
    manifest: &super::skills::CapabilityManifest,
    fakes: &super::skills::fakes::FakeHostGlobals,
    operation: EffectOperation,
) -> Result<EffectResult, super::skills::capability::CapabilityError> {
    use super::skills::capability::CapabilityError;
    if !verification_scope_allows(manifest, &operation) {
        return Err(CapabilityError::DispatchDenied);
    }
    match operation {
        EffectOperation::ReadFile { path } => fakes
            .read_file(&path)
            .map(|content| EffectResult::ReadFile { content })
            .map_err(|_| CapabilityError::DispatchDenied),
        EffectOperation::ReadFiles { paths } => paths
            .iter()
            .map(|path| fakes.read_file(path))
            .collect::<Result<Vec<_>, _>>()
            .map(|contents| EffectResult::ReadFiles { contents })
            .map_err(|_| CapabilityError::DispatchDenied),
        // Skills do not get the ranged read; verification fakes only model whole-file reads.
        EffectOperation::ReadLines { .. }
        | EffectOperation::ListDir { .. }
        | EffectOperation::Glob { .. }
        | EffectOperation::Grep { .. } => Err(CapabilityError::DispatchDenied),
        EffectOperation::WriteFile { path, content } => fakes
            .write_file(&path, &content)
            .map(|()| EffectResult::WriteFile)
            .map_err(|_| CapabilityError::DispatchDenied),
        EffectOperation::Spawn {
            program, arguments, ..
        } => fakes
            .spawn(&program, &arguments)
            .map(|response| EffectResult::Spawn {
                stdout: response.stdout,
                stderr: response.stderr,
                exit_code: response.code,
                timed_out: response.timed_out,
                stdout_truncated: response.stdout_truncated,
                stderr_truncated: response.stderr_truncated,
                signal: None,
            })
            .map_err(|_| CapabilityError::DispatchDenied),
        EffectOperation::Fetch { url, method, .. } => {
            let method = match method {
                super::protocol::HttpMethod::Get => "GET",
                super::protocol::HttpMethod::Post => "POST",
            };
            fakes
                .fetch(&url, method)
                .map(|response| EffectResult::Fetch {
                    status: response.status,
                    body: response.body,
                    truncated: false,
                    lossy: false,
                    location: None,
                })
                .map_err(|_| CapabilityError::DispatchDenied)
        }
        EffectOperation::Result { .. }
        | EffectOperation::ScratchPut { .. }
        | EffectOperation::ScratchGet { .. }
        | EffectOperation::ScratchDelete { .. }
        | EffectOperation::ScratchKeys
        | EffectOperation::CallTool { .. }
        | EffectOperation::FetchAll { .. }
        | EffectOperation::SpawnAll { .. }
        | EffectOperation::ProposeSkill { .. } => Err(CapabilityError::DispatchDenied),
    }
}

#[cfg(feature = "skills")]
fn verification_scope_allows(
    manifest: &super::skills::CapabilityManifest,
    operation: &EffectOperation,
) -> bool {
    use super::skills::{CapabilityScope, HostCapability, HttpMethod as SkillHttpMethod};
    match operation {
        EffectOperation::ReadFile { path }
        | EffectOperation::ReadLines { path, .. }
        | EffectOperation::ListDir { path, .. }
        | EffectOperation::Glob { path, .. }
        | EffectOperation::Grep { path, .. } => manifest
            .scope(HostCapability::ReadFile)
            .and_then(|scope| match scope {
                CapabilityScope::ReadFile { workspace_prefixes } => Some(workspace_prefixes),
                _ => None,
            })
            .is_some_and(|prefixes| {
                prefixes
                    .iter()
                    .any(|prefix| virtual_path_in_scope(prefix, path))
            }),
        EffectOperation::ReadFiles { paths } => manifest
            .scope(HostCapability::ReadFile)
            .and_then(|scope| match scope {
                CapabilityScope::ReadFile { workspace_prefixes } => Some(workspace_prefixes),
                _ => None,
            })
            .is_some_and(|prefixes| {
                paths.iter().all(|path| {
                    prefixes
                        .iter()
                        .any(|prefix| virtual_path_in_scope(prefix, path))
                })
            }),
        EffectOperation::WriteFile { path, .. } => manifest
            .scope(HostCapability::WriteFile)
            .and_then(|scope| match scope {
                CapabilityScope::WriteFile { workspace_prefixes } => Some(workspace_prefixes),
                _ => None,
            })
            .is_some_and(|prefixes| {
                prefixes
                    .iter()
                    .any(|prefix| virtual_path_in_scope(prefix, path))
            }),
        EffectOperation::Spawn { program, .. } => manifest
            .scope(HostCapability::Spawn)
            .and_then(|scope| match scope {
                CapabilityScope::Spawn { programs } => Some(programs),
                _ => None,
            })
            .is_some_and(|programs| programs.contains(program)),
        EffectOperation::Fetch { url, method, .. } => {
            let Ok(url) = reqwest::Url::parse(url) else {
                return false;
            };
            let origin = url.origin().ascii_serialization();
            manifest
                .scope(HostCapability::Fetch)
                .and_then(|scope| match scope {
                    CapabilityScope::Fetch { origins, methods } => Some((origins, methods)),
                    _ => None,
                })
                .is_some_and(|(origins, methods)| {
                    origins.contains(&origin)
                        && methods.iter().any(|allowed| {
                            matches!(
                                (allowed, method),
                                (SkillHttpMethod::Get, super::protocol::HttpMethod::Get)
                                    | (SkillHttpMethod::Post, super::protocol::HttpMethod::Post)
                            )
                        })
                })
        }
        EffectOperation::Result { .. }
        | EffectOperation::ScratchPut { .. }
        | EffectOperation::ScratchGet { .. }
        | EffectOperation::ScratchDelete { .. }
        | EffectOperation::ScratchKeys
        | EffectOperation::CallTool { .. }
        | EffectOperation::FetchAll { .. }
        | EffectOperation::SpawnAll { .. }
        | EffectOperation::ProposeSkill { .. } => false,
    }
}

#[cfg(feature = "skills")]
fn virtual_path_in_scope(prefix: &str, path: &str) -> bool {
    !path.starts_with('/')
        && !path.split('/').any(|component| component == "..")
        && (path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/')))
}

#[cfg(feature = "skills")]
#[allow(clippy::too_many_arguments)]
fn execute_held_out_verification_case(
    runtime: &Runtime,
    context: &Context,
    case: &super::protocol::VerificationCase,
    expected: &super::protocol::VerificationExpectedValue,
    deadline: Instant,
    interrupted: &AtomicBool,
    remaining_jobs: &mut usize,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> VerificationCaseResult {
    let role = ScriptRole::HeldOutTest;
    let outcome = evaluate(
        context,
        &case.script,
        runtime,
        deadline,
        interrupted,
        role,
        exception_diagnostics,
    )
    .and_then(|value| {
        drain_jobs(
            runtime,
            deadline,
            interrupted,
            remaining_jobs,
            role,
            exception_diagnostics,
        )?;
        context.with(|ctx| {
            let value = value.restore(&ctx).map_err(|error| {
                classify_ctx_error(
                    &ctx,
                    error,
                    deadline,
                    interrupted,
                    DiagnosticStage::Verification,
                    role,
                    Some(exception_diagnostics),
                )
            })?;
            verification_expected_matches(expected, &value)
                .then_some(())
                .ok_or_else(|| {
                    ClosedFailure::error(
                        JsErrorCode::InvalidResult,
                        DiagnosticStage::Verification,
                        role,
                    )
                })
        })
    });
    match outcome {
        Ok(()) => VerificationCaseResult {
            case_id: case.case_id.clone(),
            passed: true,
            diagnostic: None,
            transcript: Default::default(),
        },
        Err(failure) => failed_case(case.case_id.clone(), failure.diagnostic),
    }
}

#[cfg(feature = "skills")]
fn verification_expected_matches(
    expected: &super::protocol::VerificationExpectedValue,
    actual: &Value<'_>,
) -> bool {
    use super::protocol::VerificationExpectedValue;
    match expected {
        VerificationExpectedValue::Boolean(expected) => actual.as_bool() == Some(*expected),
        VerificationExpectedValue::String(expected) => actual
            .as_string()
            .and_then(|value| value.to_string().ok())
            .is_some_and(|actual| actual == *expected),
        VerificationExpectedValue::Integer(expected) => actual
            .as_float()
            .or_else(|| actual.as_int().map(f64::from))
            .is_some_and(|actual| {
                actual.is_finite()
                    && actual.fract() == 0.0
                    && actual as i128 == i128::from(*expected)
            }),
        VerificationExpectedValue::Float(expected) => actual
            .as_float()
            .or_else(|| actual.as_int().map(f64::from))
            .is_some_and(|actual| actual == *expected),
        VerificationExpectedValue::Null => actual.is_null(),
    }
}

#[cfg(feature = "skills")]
#[allow(clippy::too_many_arguments)]
fn execute_mutation_verification_case(
    runtime: &Runtime,
    context: &Context,
    artifact: &super::skills::SkillArtifact,
    case_id: &str,
    deadline: Instant,
    interrupted: &AtomicBool,
    remaining_jobs: &mut usize,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> VerificationCaseResult {
    for test in &artifact.tests {
        let (result, terminal) = execute_verification_case(
            runtime,
            context,
            case_id.to_string(),
            test,
            ScriptRole::MutationTest,
            deadline,
            interrupted,
            remaining_jobs,
            exception_diagnostics,
        );
        if !result.passed {
            if terminal {
                return result;
            }
            return VerificationCaseResult {
                case_id: case_id.to_string(),
                passed: true,
                diagnostic: None,
                transcript: Default::default(),
            };
        }
    }
    failed_case(
        case_id.to_string(),
        diagnostic(
            DiagnosticClass::Contract,
            DiagnosticStage::Verification,
            ScriptRole::MutationTest,
        ),
    )
}

#[cfg(feature = "skills")]
fn failed_skill_verification(
    request: &VerifyArtifact,
    class: DiagnosticClass,
) -> VerificationResult {
    let diagnostic = diagnostic(
        class,
        DiagnosticStage::Initialization,
        ScriptRole::SkillSource,
    );
    VerificationResult {
        passed: false,
        cases: request
            .cases
            .iter()
            .map(|case| failed_case(case.case_id.clone(), diagnostic.clone()))
            .collect(),
        loader_version: VERIFICATION_LOADER_VERSION,
    }
}

#[cfg(not(feature = "skills"))]
fn execute_verification(request: VerifyArtifact, limits: ExecutionLimits) -> VerificationResult {
    let case_count = request
        .artifact
        .tests
        .len()
        .saturating_add(request.cases.len());
    if case_count > MAX_VERIFICATION_CASES
        || request
            .cases
            .iter()
            .any(|case| case.case_id.len() > MAX_VERIFICATION_CASE_ID_BYTES)
    {
        return VerificationResult {
            passed: false,
            cases: Vec::new(),
            loader_version: VERIFICATION_LOADER_VERSION,
        };
    }
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(_) => return failed_verification(&request, DiagnosticClass::Internal),
    };
    runtime.set_max_stack_size(STACK_LIMIT);
    let deadline = Instant::now() + limits.timeout;
    let interrupted = Arc::new(AtomicBool::new(false));
    let interrupt_flag = interrupted.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let expired = deadline_passed(deadline);
        if expired {
            interrupt_flag.store(true, Ordering::Relaxed);
        }
        expired
    })));
    let context = match Context::full(&runtime) {
        Ok(context) => context,
        Err(_) => return failed_verification(&request, DiagnosticClass::Internal),
    };
    if context
        .with(|ctx| {
            Object::new(ctx.clone()).and_then(|exports| ctx.globals().set("exports", exports))
        })
        .is_err()
    {
        return failed_verification(&request, DiagnosticClass::Internal);
    }
    let Some(bytecode) = trusted_bootstrap_bytecode() else {
        return failed_verification(&request, DiagnosticClass::Internal);
    };
    let exception_inspector = match load_trusted_bootstrap_functions(&context, bytecode) {
        Ok(functions) => functions.exception_inspector,
        Err(_) => return failed_verification(&request, DiagnosticClass::Internal),
    };
    let exception_diagnostics = ExceptionDiagnostics {
        inspector: &exception_inspector,
        model_source: None,
    };

    let mut remaining_jobs = limits.max_pending_jobs;
    let source = evaluate(
        &context,
        &request.artifact.source,
        &runtime,
        deadline,
        &interrupted,
        ScriptRole::SkillSource,
        &exception_diagnostics,
    )
    .and_then(|value| {
        drain_jobs(
            &runtime,
            deadline,
            &interrupted,
            &mut remaining_jobs,
            ScriptRole::SkillSource,
            &exception_diagnostics,
        )?;
        ensure_source_settled(
            &runtime,
            &context,
            value,
            deadline,
            &interrupted,
            &exception_diagnostics,
        )
    });
    if let Err(failure) = source {
        return failed_verification_with(&request, failure.diagnostic);
    }

    let mut cases = Vec::with_capacity(request.artifact.tests.len() + request.cases.len());
    let mut terminal_diagnostic: Option<Diagnostic> = None;
    for (index, script) in request.artifact.tests.iter().enumerate() {
        let case_id = format!("embedded-{index}");
        if let Some(diagnostic) = &terminal_diagnostic {
            cases.push(failed_case(case_id, diagnostic.clone()));
        } else {
            let (case, terminal) = execute_verification_case(
                &runtime,
                &context,
                case_id,
                script,
                ScriptRole::EmbeddedTest,
                deadline,
                &interrupted,
                &mut remaining_jobs,
                &exception_diagnostics,
            );
            if terminal {
                terminal_diagnostic = case.diagnostic.clone();
            }
            cases.push(case);
        }
    }
    for case in &request.cases {
        if let Some(diagnostic) = &terminal_diagnostic {
            cases.push(failed_case(case.case_id.clone(), diagnostic.clone()));
        } else {
            let (result, terminal) = execute_verification_case(
                &runtime,
                &context,
                case.case_id.clone(),
                &case.script,
                ScriptRole::HeldOutTest,
                deadline,
                &interrupted,
                &mut remaining_jobs,
                &exception_diagnostics,
            );
            if terminal {
                terminal_diagnostic = result.diagnostic.clone();
            }
            cases.push(result);
        }
    }
    VerificationResult {
        passed: cases.iter().all(|case| case.passed),
        cases,
        loader_version: VERIFICATION_LOADER_VERSION,
    }
}

#[cfg(not(feature = "skills"))]
fn ensure_source_settled(
    runtime: &Runtime,
    context: &Context,
    value: Persistent<Value<'static>>,
    deadline: Instant,
    interrupted: &AtomicBool,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> Result<(), ClosedFailure> {
    let allocation_failed = runtime.allocation_failed();
    context.with(|ctx| {
        let value = value.restore(&ctx).map_err(|error| {
            classify_ctx_error(
                &ctx,
                error,
                deadline,
                interrupted,
                DiagnosticStage::Verification,
                ScriptRole::SkillSource,
                Some(exception_diagnostics),
            )
        })?;
        let Some(promise) = value.as_promise() else {
            return Ok(());
        };
        match promise.state() {
            PromiseState::Resolved => match promise.result::<Value>() {
                Some(Ok(_)) => Ok(()),
                _ => Err(ClosedFailure::error(
                    JsErrorCode::Internal,
                    DiagnosticStage::Verification,
                    ScriptRole::SkillSource,
                )),
            },
            PromiseState::Rejected => {
                let rejected = promise.result::<Value>();
                if allocation_failed {
                    if matches!(rejected, Some(Err(Error::Exception))) {
                        let _ = ctx.catch();
                    }
                    Err(ClosedFailure::out_of_memory(
                        DiagnosticStage::Verification,
                        ScriptRole::SkillSource,
                    ))
                } else if let Some(Err(error)) = rejected {
                    Err(classify_ctx_error(
                        &ctx,
                        error,
                        deadline,
                        interrupted,
                        DiagnosticStage::Verification,
                        ScriptRole::SkillSource,
                        Some(exception_diagnostics),
                    ))
                } else {
                    Err(ClosedFailure::error(
                        JsErrorCode::Internal,
                        DiagnosticStage::Verification,
                        ScriptRole::SkillSource,
                    ))
                }
            }
            PromiseState::Pending => Err(ClosedFailure::error(
                JsErrorCode::JobLimit,
                DiagnosticStage::JobDrain,
                ScriptRole::SkillSource,
            )),
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_verification_case(
    runtime: &Runtime,
    context: &Context,
    case_id: String,
    script: &str,
    role: ScriptRole,
    deadline: Instant,
    interrupted: &AtomicBool,
    remaining_jobs: &mut usize,
    exception_diagnostics: &ExceptionDiagnostics<'_>,
) -> (VerificationCaseResult, bool) {
    let result = evaluate(
        context,
        script,
        runtime,
        deadline,
        interrupted,
        role,
        exception_diagnostics,
    )
    .and_then(|value| {
        drain_jobs(
            runtime,
            deadline,
            interrupted,
            remaining_jobs,
            role,
            exception_diagnostics,
        )?;
        let allocation_failed = runtime.allocation_failed();
        context.with(|ctx| {
            let mut value = value.restore(&ctx).map_err(|error| {
                classify_ctx_error(
                    &ctx,
                    error,
                    deadline,
                    interrupted,
                    DiagnosticStage::Verification,
                    role,
                    Some(exception_diagnostics),
                )
            })?;
            if let Some(promise) = value.as_promise() {
                value = match promise.state() {
                    PromiseState::Resolved => promise
                        .result::<Value>()
                        .and_then(Result::ok)
                        .ok_or_else(|| {
                            ClosedFailure::error(
                                JsErrorCode::Internal,
                                DiagnosticStage::Verification,
                                role,
                            )
                        })?,
                    PromiseState::Rejected => {
                        let rejected = promise.result::<Value>();
                        if allocation_failed {
                            if matches!(rejected, Some(Err(Error::Exception))) {
                                let _ = ctx.catch();
                            }
                            return Err(ClosedFailure::out_of_memory(
                                DiagnosticStage::Verification,
                                role,
                            ));
                        }
                        let Some(Err(error)) = rejected else {
                            return Err(ClosedFailure::error(
                                JsErrorCode::Internal,
                                DiagnosticStage::Verification,
                                role,
                            ));
                        };
                        return Err(classify_ctx_error(
                            &ctx,
                            error,
                            deadline,
                            interrupted,
                            DiagnosticStage::Verification,
                            role,
                            Some(exception_diagnostics),
                        ));
                    }
                    PromiseState::Pending => {
                        return Err(ClosedFailure::error(
                            JsErrorCode::JobLimit,
                            DiagnosticStage::JobDrain,
                            role,
                        ));
                    }
                };
            }
            if value.as_bool() == Some(true) {
                Ok(())
            } else {
                Err(ClosedFailure::error(
                    JsErrorCode::InvalidResult,
                    DiagnosticStage::Verification,
                    role,
                ))
            }
        })
    });
    match result {
        Ok(()) => (
            VerificationCaseResult {
                case_id,
                passed: true,
                diagnostic: None,
                #[cfg(feature = "skills")]
                transcript: Default::default(),
            },
            false,
        ),
        Err(failure) => {
            let terminal = matches!(
                failure.outcome,
                StepOutcome::Timeout
                    | StepOutcome::OutOfMemory
                    | StepOutcome::Error(JsErrorCode::JobLimit)
            );
            (failed_case(case_id, failure.diagnostic), terminal)
        }
    }
}

fn failed_case(case_id: String, diagnostic: Diagnostic) -> VerificationCaseResult {
    VerificationCaseResult {
        case_id,
        passed: false,
        diagnostic: Some(diagnostic),
        #[cfg(feature = "skills")]
        transcript: Default::default(),
    }
}

#[cfg(not(feature = "skills"))]
fn failed_verification(request: &VerifyArtifact, class: DiagnosticClass) -> VerificationResult {
    failed_verification_with(
        request,
        diagnostic(
            class,
            DiagnosticStage::Initialization,
            ScriptRole::SkillSource,
        ),
    )
}

#[cfg(not(feature = "skills"))]
fn failed_verification_with(
    request: &VerifyArtifact,
    diagnostic: Diagnostic,
) -> VerificationResult {
    let mut cases = request
        .artifact
        .tests
        .iter()
        .enumerate()
        .map(|(index, _)| VerificationCaseResult {
            case_id: format!("embedded-{index}"),
            passed: false,
            diagnostic: Some(diagnostic.clone()),
        })
        .collect::<Vec<_>>();
    cases.extend(request.cases.iter().map(|case| VerificationCaseResult {
        case_id: case.case_id.clone(),
        passed: false,
        diagnostic: Some(diagnostic.clone()),
    }));
    VerificationResult {
        passed: false,
        cases,
        loader_version: VERIFICATION_LOADER_VERSION,
    }
}

#[cfg(test)]
pub(crate) fn exit_test_worker() -> ! {
    std::process::exit(run_marked_worker())
}

#[cfg(test)]
mod syntax_column_tests {
    use super::refine_syntax_column;

    #[test]
    fn recovers_the_column_of_a_unique_unexpected_token() {
        // mini-agent-4yrjs: QuickJS reports column 1 for parse errors.
        let message = "unexpected token in expression: ';'";
        assert_eq!(refine_syntax_column("let x = ;", 1, 1, message), 9);
        assert_eq!(
            refine_syntax_column(
                "let a = 1;\nlet y = );",
                2,
                1,
                "unexpected token in expression: ')'"
            ),
            9
        );
    }

    #[test]
    fn keeps_the_engine_column_when_the_token_is_ambiguous_or_unrelated() {
        let message = "unexpected token in expression: ';'";
        assert_eq!(refine_syntax_column("a; let x = ;", 1, 1, message), 1);
        assert_eq!(refine_syntax_column("let x = 1", 1, 1, message), 1);
        assert_eq!(refine_syntax_column("let x = ;", 1, 1, "expecting ';'"), 1);
        assert_eq!(refine_syntax_column("let x = ;", 1, 4, message), 4);
    }
}
