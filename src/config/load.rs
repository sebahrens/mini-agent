use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use compact_str::CompactString;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use std::io;
use std::sync::{Arc, Mutex};

use crate::config::keys;
use crate::config::{
    Config, ConfigLayer, EditSystem, QuickModelConfig, StatusLineConfig, StatusLineLine,
    StatusLineSegment,
};
#[cfg(feature = "subagents")]
use crate::config::{TaskCostWeighting, TaskCostWeights};
#[cfg(feature = "mcp")]
use crate::extras::mcp::config::{McpServerConfig, TrustedMcpServer};
use crate::paths::AppPaths;

const PROJECT_CONFIG_TRUST_SCHEMA: u32 = 1;
const MAX_PROJECT_CONFIG_BYTES: usize = 256 * 1024;
const MAX_PRIVATE_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_PROJECT_TRUST_BYTES: usize = 1024 * 1024;

/// Project-local keys that cannot launch a process, select an executable
/// integration/provider, or weaken an authorization boundary. Every other
/// top-level key, including unknown future keys, requires explicit trust.
pub(super) const BENIGN_PROJECT_CONFIG_KEYS: &[&str] = &[
    "always_show_welcome",
    // Goal bounds only limit how long the harness keeps working and who
    // reviews a completion claim; nothing here widens what may be executed.
    // The command-bearing keys are separate and stay sensitive.
    "goal",
    "chain",
    "chat_left_margin",
    "colors",
    "compact_enabled",
    "compact_size_fraction",
    "context_window",
    "default_prompt",
    "edit_system",
    "keep_recent_tokens",
    "keep_recent_tool_results",
    "max_agent_turns",
    "max_bash_output_lines",
    "max_find_results",
    "max_grep_results",
    "max_list_dir_entries",
    "max_read_lines",
    "max_text_file_size",
    "max_tokens",
    "mid_turn_compact_threshold",
    "model",
    "reserve_tokens",
    "retry",
    "show_cost_always",
    "show_reasoning",
    "reasoning_display",
    "show_tool_details",
    "diff_context_lines",
    "max_diff_lines",
    "statusline",
    "subagent_max_find_results",
    "subagent_max_grep_results",
    "subagent_max_list_dir_entries",
    "subagent_max_read_lines",
    "temperature",
    "tool_output",
    // Spill bounds only change how much of a result stays inline; the full
    // output is always kept in the private spill file.
    "tool_result_spill_chars",
    "tool_result_spill_head_chars",
    "tool_result_spill_tail_chars",
    // Output/traversal bounds only limit what tool output reaches the model.
    "tool_limits",
    // Bounded parallelism of tool calls inside one turn; the per-resource
    // read/write lanes still serialize conflicting calls.
    "tool_concurrency",
    // Masks only hide more of HOME from contained commands, and project
    // layers can only add to the list (see `merge_config_value_layer`).
    "sandbox-home-masks",
    "sandbox_home_masks",
];

/// Top-level `extra_body` keys the OpenAI Responses request body actually
/// honors.
///
/// rig deserializes `extra_body` into its `AdditionalParameters`, which has no
/// `deny_unknown_fields`, so anything outside this set is dropped without a
/// word — a Chat-Completions habit like `reasoning_effort` or
/// `max_completion_tokens` simply never reaches the provider. `stream` is
/// listed because rig consumes and removes it before deserializing.
const RESPONSES_EXTRA_BODY_KEYS: &[&str] = &[
    "background",
    "include",
    "metadata",
    "parallel_tool_calls",
    "previous_response_id",
    "prompt_cache_key",
    "prompt_cache_retention",
    "reasoning",
    "service_tier",
    "store",
    "stream",
    "text",
    "top_p",
    "truncation",
    "user",
];

/// The complete set of `include` values rig's closed `Include` enum can
/// deserialize. Anything else turns *every* completion request into a
/// `RequestError`, so it is rejected at load with the accepted list named.
const RESPONSES_INCLUDE_VALUES: &[&str] = &[
    "code_interpreter_call.outputs",
    "computer_call.output.image_url",
    "file_search_call.results",
    "message.input_image.image_url",
    "reasoning.encrypted_content",
];

/// Whether `provider` resolves to the OpenAI family *and* to the Responses
/// API, which is the only combination where `extra_body` is interpreted by
/// rig's closed `AdditionalParameters` schema.
fn provider_uses_responses_api(cfg: &Config, provider: &str) -> bool {
    let customs = cfg.custom_providers.clone().unwrap_or_default();
    let Ok(resolved) = crate::provider::resolve_provider_config(provider, &customs) else {
        return false;
    };
    if resolved.kind == crate::auth::ProviderKind::Azure {
        return crate::provider::azure::api_style(customs.get(provider))
            == crate::config::ApiStyle::Responses;
    }
    if resolved.kind != crate::auth::ProviderKind::OpenAI {
        return false;
    }
    crate::provider::resolve_api_style(resolved.base_url.as_deref(), customs.get(provider))
        == crate::config::ApiStyle::Responses
}

/// Validates one `extra_body` value against the Responses request schema.
///
/// Warnings are returned for keys rig would silently drop and for a stripped
/// `previous_response_id` (this agent always sends the full input for a turn,
/// so a globally pinned id would resend the whole conversation *and* ask the
/// provider to prepend a stored one). An `include` value outside rig's closed
/// enum is a hard error: left in place it would fail every request with an
/// opaque `RequestError`.
pub(crate) fn validate_responses_extra_body(
    label: &str,
    extra: &mut serde_json::Value,
) -> Result<Vec<String>, String> {
    if !extra.is_object() {
        let shape = match extra {
            serde_json::Value::Array(_) => "an array",
            serde_json::Value::Null => "an empty value",
            _ => "a scalar",
        };
        return Err(format!(
            "{label} must be a table of Responses request-body keys, not {shape}"
        ));
    }
    let object = extra
        .as_object_mut()
        .expect("extra_body shape checked immediately above");

    if let Some(include) = object.get("include") {
        let serde_json::Value::Array(values) = include else {
            return Err(format!(
                "{label}.include must be an array of strings; accepted values are {}",
                RESPONSES_INCLUDE_VALUES.join(", ")
            ));
        };
        for value in values {
            let accepted = value
                .as_str()
                .is_some_and(|value| RESPONSES_INCLUDE_VALUES.contains(&value));
            if !accepted {
                return Err(format!(
                    "{label}.include contains an unsupported value {value}; \
                     the OpenAI Responses API client accepts only {}",
                    RESPONSES_INCLUDE_VALUES.join(", ")
                ));
            }
        }
    }

    let mut warnings = Vec::new();
    if object.remove("previous_response_id").is_some() {
        warnings.push(format!(
            "{label}.previous_response_id was ignored: this agent replays the full input \
             every turn, so pinning a stored response id would duplicate the conversation"
        ));
    }
    let unknown: Vec<String> = object
        .keys()
        .filter(|key| !RESPONSES_EXTRA_BODY_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        warnings.push(format!(
            "{label} has key(s) the OpenAI Responses API request ignores: {}. \
             Chat-Completions keys such as reasoning_effort are not read on this path; \
             use the [reasoning] config section instead",
            unknown.join(", ")
        ));
    }
    Ok(warnings)
}

/// Validates every configured `extra_body` whose provider resolves to the
/// OpenAI Responses API, stripping `previous_response_id` and warning about
/// keys that would be dropped in silence.
pub(crate) fn validate_extra_body(cfg: &mut Config) -> Result<Vec<String>, String> {
    cfg.shell_env_policy().validate()?;
    crate::provider::validate_hosted_search_config(cfg)?;
    // Every cost path (session totals, ledger receipts, budget admission)
    // charges hosted searches at this one price.
    crate::pricing::set_hosted_search_usd_per_1k(cfg.hosted_web_search_cost_per_1k);
    crate::sandbox::net_proxy::parse_rules(&cfg.sandbox_network_hosts)?;
    crate::sandbox::net_proxy::parse_private_hosts(&cfg.sandbox_network_private_hosts)?;
    if let Some(url) = &cfg.sandbox_network_upstream_proxy {
        crate::sandbox::net_proxy::Upstream::parse(url)?;
    }
    if let Some(max) = cfg.shell_max_background_jobs
        && !(1..=crate::sandbox::MAX_BACKGROUND_JOBS_LIMIT).contains(&max)
    {
        return Err(format!(
            "shell-max-background-jobs must be between 1 and {}",
            crate::sandbox::MAX_BACKGROUND_JOBS_LIMIT
        ));
    }
    cfg.validate_tool_limits()?;
    #[cfg(feature = "subagents")]
    cfg.validate_subagent_settings()?;
    let global_is_responses = cfg
        .provider
        .clone()
        .is_some_and(|provider| provider_uses_responses_api(cfg, &provider));
    let responses_quick_models: Vec<String> = cfg
        .quick_models
        .iter()
        .flatten()
        .filter(|(_, model)| provider_uses_responses_api(cfg, &model.provider))
        .map(|(name, _)| name.clone())
        .collect();

    let mut warnings = Vec::new();
    if global_is_responses
        && cfg.hosted_web_search.unwrap_or(false)
        && crate::provider::hosted_search_has_block_list(cfg)
    {
        warnings.push(
            "hosted-web-search-blocked-domains is not supported by the OpenAI Responses \
             web_search tool: hosted search is withheld for this provider (use \
             hosted-web-search-allowed-domains, or turn hosted-web-search off)"
                .to_string(),
        );
    }
    if global_is_responses && let Some(extra) = cfg.extra_body.as_mut() {
        warnings.extend(validate_responses_extra_body("extra_body", extra)?);
    }
    if let Some(quick_models) = cfg.quick_models.as_mut() {
        for name in responses_quick_models {
            let Some(model) = quick_models.get_mut(&name) else {
                continue;
            };
            let Some(extra) = model.extra_body.as_mut() else {
                continue;
            };
            warnings.extend(validate_responses_extra_body(
                &format!("quick_models.{name}.extra_body"),
                extra,
            )?);
        }
    }
    Ok(warnings)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProjectConfigTrustStore {
    schema: u32,
    #[serde(default)]
    bindings: Vec<ProjectConfigTrustBinding>,
    /// Content-bound approvals of a project's persona files, independent of
    /// any project config (mini-agent-83ioo).
    #[serde(default)]
    persona_bindings: Vec<PersonaTrustBinding>,
    /// Approvals bound to the sensitive subset of a project config rather than
    /// to the whole file, so a comment or benign-key edit keeps them
    /// (mini-agent-nvnkx.345).
    #[serde(default)]
    sensitive_bindings: Vec<SensitiveTrustBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SensitiveTrustBinding {
    canonical_project: String,
    canonical_config: String,
    /// SHA-256 of the canonical TOML of the sensitive keys only.
    sensitive_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersonaTrustBinding {
    canonical_project: String,
    /// Digest over the sorted (relative path, content SHA-256) of every persona file.
    personas_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProjectConfigTrustBinding {
    canonical_project: String,
    canonical_config: String,
    config_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectConfigTrustOutcome {
    NoSensitiveKeys,
    AlreadyTrusted,
    Approved,
    SkippedHeadless,
    Declined,
    TrustUnavailable,
}

/// Write `content` to `path` atomically via temp-file + rename.
pub(crate) fn atomic_config_write(path: &Path, content: &str) -> io::Result<()> {
    // A linked config is read through its target but never replaced by the
    // program: the rename would silently swap the link for a regular file.
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        let target = path
            .canonicalize()
            .map(|target| target.display().to_string())
            .unwrap_or_else(|_| "its target".into());
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "config {} is a symbolic link; edit {target} directly (the program does not rewrite linked configs)",
                path.display()
            ),
        ));
    }
    crate::fs::private_atomic_write_sync(path, content.as_bytes()).map_err(|error| {
        if cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)) {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "configuration file {} is temporarily locked",
                    path.display()
                ),
            )
        } else {
            error
        }
    })
}

#[cfg(all(test, unix))]
pub(crate) fn atomic_config_write_with_failure(
    path: &Path,
    content: &str,
    fail_rename: bool,
) -> io::Result<()> {
    crate::fs::private_atomic_write_with_failure_sync(path, content.as_bytes(), fail_rename)
}

pub(crate) fn read_config_content(path: &Path) -> io::Result<String> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "config file must have a parent directory",
        )
    })?;
    let linked = |candidate: &Path| {
        std::fs::symlink_metadata(candidate)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
    };
    // Not the current user's own private file (a root-provisioned config, a
    // hard link)?
    #[cfg(unix)]
    let foreign = std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        use std::os::unix::fs::MetadataExt;
        metadata.is_file()
            && (metadata.uid() != crate::fs::private_current_uid() || metadata.nlink() != 1)
    });
    #[cfg(not(unix))]
    let foreign = false;
    // The config is authored by the user, not written by the program: a linked
    // file or directory (stow, home-manager, a mounted ConfigMap) or one owned
    // by root is read through its resolved target (mini-agent-nvnkx.192).
    if linked(path) || linked(parent) || foreign {
        return read_authored_config(path);
    }
    match crate::fs::ensure_private_directory(parent)
        .and_then(|()| read_private_content(path, MAX_PRIVATE_CONFIG_BYTES, false))
    {
        // A read-only mount (EROFS) or a file we may not chmod (EPERM) cannot
        // be repaired to 0700/0600 but may still be safe to read. Authority
        // and identity failures carry no OS error and stay refused.
        Err(error) if matches!(error.raw_os_error(), Some(1 | 30)) => read_authored_config(path)
            .map_err(|lenient| {
                io::Error::new(
                    lenient.kind(),
                    format!("{lenient} (strict private read failed: {error})"),
                )
            }),
        other => other,
    }
}

/// Read a user-authored config through its resolved target. The final file
/// must be regular, owned by the current user or root and not group- or
/// world-writable; nothing is chmod-ed.
fn read_authored_config(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let resolved = path.canonicalize()?;
    let file = std::fs::File::open(&resolved)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("config {} is not a regular file", resolved.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = metadata.uid();
        if uid != crate::fs::private_current_uid() && uid != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "config {} is owned by uid {uid}, not you or root",
                    resolved.display()
                ),
            ));
        }
        let mode = metadata.mode() & 0o7777;
        if mode & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "config {} has mode {mode:o}, which is writable by group or others; \
                     chmod go-w it or point MINI_AGENT_CONFIG_DIR at a private copy",
                    resolved.display()
                ),
            ));
        }
    }
    if metadata.len() > MAX_PRIVATE_CONFIG_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "config file exceeds the size limit",
        ));
    }
    let mut content = String::new();
    file.take(MAX_PRIVATE_CONFIG_BYTES as u64 + 1)
        .read_to_string(&mut content)?;
    Ok(content)
}

pub(crate) fn parse_config_content(path: &Path, content: &str) -> io::Result<Config> {
    // The bounds scanner already tokenises every key, so it supplies the
    // top-level spelling list. Config itself is deserialised from the text:
    // going through a `toml::Table` routes unknown keys through serde's
    // flatten buffer, which stringifies TOML datetimes and breaks the
    // preserved-key round trip (config_cross_feature_round_trip).
    let toml_keys: Vec<String> =
        if path.extension().and_then(|extension| extension.to_str()) == Some("toml") {
            super::layers::validate_toml_bounds_diagnostic(content, MAX_PRIVATE_CONFIG_BYTES)
                .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?
        } else {
            Vec::new()
        };
    let mut cfg: Config = match path.extension().and_then(|extension| extension.to_str()) {
        Some("toml") => toml::from_str(content).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "config is not valid TOML ({})",
                    keys::describe_toml_error(content, &error)
                ),
            )
        }),
        _ => serde_yaml_ng::from_str(content).map_err(|error| {
            let message = match error.location() {
                Some(location) => format!(
                    "config is not valid YAML or JSON (line {}, column {})",
                    location.line(),
                    location.column()
                ),
                None => "config is not valid YAML or JSON".to_string(),
            };
            io::Error::new(io::ErrorKind::InvalidData, message)
        }),
    }?;
    drop_stale_builtin_quick_prices(&mut cfg);
    cfg.provenance.global_file = Some(path.to_path_buf());
    #[cfg(feature = "mcp")]
    {
        cfg.provenance.global_digest = Some(crate::extras::mcp::project::digest(content));
    }
    cfg.provenance.global_status = Some("loaded");
    let spellings: Vec<String> =
        if path.extension().and_then(|extension| extension.to_str()) == Some("toml") {
            toml_keys
        } else {
            serde_yaml_ng::from_str::<serde_yaml_ng::Value>(content)
                .ok()
                .and_then(|value| {
                    value.as_mapping().map(|table| {
                        table
                            .keys()
                            .filter_map(|key| key.as_str().map(str::to_owned))
                            .collect()
                    })
                })
                .unwrap_or_default()
        };
    cfg.provenance.global_keys = spellings
        .iter()
        .filter_map(|spelling| keys::lookup(spelling).map(|key| key.name))
        .collect();
    cfg.provenance.sources = cfg
        .provenance
        .global_keys
        .iter()
        .map(|key| (*key, [ConfigLayer::Global].into()))
        .collect();
    Ok(cfg)
}

pub(crate) fn serialize_config_content(path: &Path, cfg: &Config) -> io::Result<String> {
    validate_config_for_save(cfg)?;
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("toml") => toml::to_string(cfg).map_err(io::Error::other),
        _ => serialize_yaml_or_json(path, cfg),
    }
}

fn validate_config_for_save(cfg: &Config) -> io::Result<()> {
    cfg.validate_tool_limits().map_err(io::Error::other)?;
    #[cfg(feature = "subagents")]
    cfg.validate_subagent_settings().map_err(io::Error::other)?;
    Ok(())
}

fn serialize_yaml_or_json(path: &Path, value: &impl serde::Serialize) -> io::Result<String> {
    match path.extension().and_then(|extension| extension.to_str()) {
        // A JSON config stays JSON (mini-agent-nvnkx.347).
        Some("json") => serde_json::to_string_pretty(value)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(io::Error::other),
        _ => serde_yaml_ng::to_string(value).map_err(io::Error::other),
    }
}

fn verify_config_preservation_at(path: &Path) -> io::Result<()> {
    const FIXTURE: &str = r#"
model = "before-check"
temperature = 0.7
future_scalar = "keep-me"
future_array = [1, "two", true]

[future_table]
nested = { flag = true, values = [3, 4] }

[acp_servers.worker]
type = "stdio"
"#;
    const PRESERVED_KEYS: [&str; 4] = [
        "future_scalar",
        "future_array",
        "future_table",
        "acp_servers",
    ];

    atomic_config_write(path, FIXTURE)?;
    let before_content = read_config_content(path)?;
    let before: toml::Value = toml::from_str(&before_content).map_err(io::Error::other)?;
    let mut cfg = parse_config_content(path, &before_content)?;
    cfg.model = Some(CompactString::new("after-check"));
    cfg.temperature = None;

    atomic_config_write(path, &serialize_config_content(path, &cfg)?)?;
    let after_content = read_config_content(path)?;
    let after: toml::Value = toml::from_str(&after_content).map_err(io::Error::other)?;

    let owned_fields_match = after.get("model").and_then(toml::Value::as_str)
        == Some("after-check")
        && after.get("temperature").is_none();
    let preserved_fields_match = PRESERVED_KEYS
        .iter()
        .all(|key| after.get(*key) == before.get(*key));
    let reloaded = parse_config_content(path, &after_content)?;
    let reload_matches =
        reloaded.model.as_deref() == Some("after-check") && reloaded.temperature.is_none();

    if owned_fields_match && preserved_fields_match && reload_matches {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "config preservation check failed",
        ))
    }
}

pub(crate) fn verify_config_preservation(paths: &AppPaths) -> io::Result<()> {
    let path = paths.cache_dir.join(format!(
        ".config-preservation-check-{}-{}.toml",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let result = verify_config_preservation_at(&path);
    match std::fs::remove_file(&path) {
        Ok(()) => result,
        Err(error) if error.kind() == io::ErrorKind::NotFound => result,
        Err(cleanup_error) => result.and(Err(cleanup_error)),
    }
}

fn path_entry_exists(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Candidate config filenames, in priority order within each search dir.
///
/// * `config.toml` — preferred format, especially for permission rules.
/// * `config.yaml` / `config.yml` — the documented non-TOML format.
/// * `config.json` — legacy fallback. YAML is a strict superset of JSON, so
///   existing JSON configs parse transparently through the YAML reader. This
///   entry exists purely so upgrades do not silently drop a user's config.
const CONFIG_CANDIDATES: [&str; 4] = ["config.toml", "config.yaml", "config.yml", "config.json"];

/// Pick the first existing candidate in `dir`, falling back to the preferred
/// `config.toml` path when none exist (so a fresh install seeds a TOML file).
pub(crate) fn pick_existing(dir: &Path) -> PathBuf {
    for name in CONFIG_CANDIDATES {
        let p = dir.join(name);
        if p.exists() {
            return p;
        }
    }
    dir.join(CONFIG_CANDIDATES[0])
}

fn resolve_config_path() -> PathBuf {
    let paths =
        crate::paths::process_paths_ref().expect("startup must initialize application paths");
    pick_existing(&paths.config_dir)
}

pub fn config_file_path() -> PathBuf {
    resolve_config_path()
}

/// Prices older releases wrote into generated configs for the built-in
/// aliases. They go stale, so generated defaults no longer carry prices; the
/// constants remain only to recognise (and ignore) those stale copies when the
/// user has since pointed the alias at another model (mini-agent-gbpf6).
const LEGACY_QUICK_DEFAULTS: [(&str, &str, f64, f64); 2] = [
    (
        "deepseek-v4-flash",
        "deepseek/deepseek-v4-flash",
        0.0983,
        0.1966,
    ),
    ("deepseek-v4-pro", "deepseek/deepseek-v4-pro", 0.435, 0.87),
];

/// Drop shipped-default prices from a built-in alias whose model id the user
/// changed; explicit prices on the shipped id, or any other price, are kept.
pub(crate) fn drop_stale_builtin_quick_prices(cfg: &mut Config) {
    let Some(map) = cfg.quick_models.as_mut() else {
        return;
    };
    for (name, shipped_model, input, output) in LEGACY_QUICK_DEFAULTS {
        let Some(quick) = map.get_mut(name) else {
            continue;
        };
        if quick.model != shipped_model
            && quick.input_token_cost == Some(input)
            && quick.output_token_cost == Some(output)
        {
            quick.input_token_cost = None;
            quick.output_token_cost = None;
            cfg.load_warnings.push(format!(
                "built-in default prices dropped for quick model {name} (its model differs from the shipped one); remove input_token_cost/output_token_cost or set real prices"
            ));
        }
    }
}

fn default_quick_models() -> HashMap<String, QuickModelConfig> {
    let mut map = HashMap::new();
    map.insert(
        "deepseek-v4-flash".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-flash"),
            input_token_cost: None,
            output_token_cost: None,
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    map.insert(
        "deepseek-v4-pro".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-pro"),
            input_token_cost: None,
            output_token_cost: None,
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    map
}

/// Borrowed quick-model table; an absent table reads as a shared empty map.
pub fn quick_models_map(cfg: &Config) -> &HashMap<String, QuickModelConfig> {
    static EMPTY: std::sync::LazyLock<HashMap<String, QuickModelConfig>> =
        std::sync::LazyLock::new(HashMap::new);
    cfg.quick_models.as_ref().unwrap_or(&EMPTY)
}

pub fn save_quick_model(
    name: &str,
    provider: &str,
    model: &str,
    input_token_cost: Option<f64>,
    output_token_cost: Option<f64>,
) -> std::io::Result<()> {
    let path = resolve_config_path();
    let before: Config = if path_entry_exists(&path)? {
        parse_config_content(&path, &read_config_content(&path)?)?
    } else {
        Config::default()
    };
    let mut cfg = before.clone();

    let quick_models = cfg.quick_models.get_or_insert_with(HashMap::new);
    quick_models.insert(
        name.to_string(),
        QuickModelConfig {
            provider: CompactString::new(provider),
            model: CompactString::new(model),
            input_token_cost,
            output_token_cost,
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );

    // Structural delta on the existing file: comments, key order and unknown
    // keys survive (mini-agent-nvnkx.346).
    save_config_changes_at(&path, &before, &cfg)
}

/// Providers a first run may switch to, in the order they are preferred.
const FIRST_RUN_PROVIDERS: &[&str] = &["anthropic", "openai", "gemini", "copilot"];

/// The first-run defaults select openrouter. When no openrouter credential
/// exists and exactly one other built-in provider has a key or saved login,
/// select that provider (with its default model) so the first prompt works
/// (mini-agent-nvnkx.223). With several candidates the defaults stay: the
/// choice is the user's, made in `--setup` (D) or with `--provider`.
pub(crate) fn credential_aware_default<F>(
    mut cfg: Config,
    credentials_dir: &Path,
    get_env: F,
) -> Config
where
    F: Fn(&str) -> Result<String, std::env::VarError>,
{
    let provided = |cfg: &Config, name: &str| {
        crate::diagnostics::provider_credential_with_env(cfg, name, None, credentials_dir, &get_env)
            .is_provided()
    };
    if provided(&cfg, "openrouter") {
        return cfg;
    }
    let candidates: Vec<&str> = FIRST_RUN_PROVIDERS
        .iter()
        .copied()
        .filter(|name| provided(&cfg, name))
        .collect();
    let [only] = candidates[..] else {
        return cfg;
    };
    cfg.provider = Some(CompactString::new(only));
    cfg.model = None;
    if let Some((model, _)) = crate::provider::default_model_for_provider(only, &cfg) {
        cfg.model = Some(CompactString::new(model));
    }
    cfg
}

pub(super) fn rich_default_config() -> Config {
    Config {
        quick_models: Some(default_quick_models()),
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek-v4-pro")),
        // Keep the main response fallback implicit, including in generated
        // config files; only authored max_tokens limits constrain children.
        max_tokens: None,
        compact_enabled: Some(true),
        // Omission preserves every historical result until context compaction.
        // A finite authored value explicitly opts into count-only pruning.
        keep_recent_tool_results: None,
        max_text_file_size: Some(1_048_576),
        edit_system: Some(EditSystem::Similarity),
        default_permission_mode: Some("standard".to_string()),
        default_prompt: Some(CompactString::new("code")),
        show_tool_details: None,
        tool_output: None,
        chain: Some(crate::config::types::ChainConfig::default()),
        #[cfg(feature = "subagents")]
        subagent_max_read_lines: Some(2000),
        #[cfg(feature = "subagents")]
        subagent_max_grep_results: Some(200),
        #[cfg(feature = "subagents")]
        subagent_max_find_results: Some(200),
        #[cfg(feature = "subagents")]
        task_max_prompts: Some(8),
        #[cfg(feature = "subagents")]
        subagent_context_window: None,
        #[cfg(feature = "subagents")]
        subagent_max_tokens: Some(32_000),
        #[cfg(feature = "subagents")]
        task_max_report_bytes: Some(32_768),
        #[cfg(feature = "subagents")]
        task_report_repair_max_tokens: Some(8192),
        #[cfg(feature = "subagents")]
        task_report_repair_max_cost_units: Some(65_536),
        #[cfg(feature = "subagents")]
        task_max_concurrency: Some(4),
        #[cfg(feature = "subagents")]
        subagents: None,
        #[cfg(feature = "subagents")]
        task_max_output_bytes: Some(128 * 1024),
        #[cfg(feature = "subagents")]
        task_max_cost_units: Some(4_000_000),
        #[cfg(feature = "subagents")]
        task_cost_weighting: Some(TaskCostWeighting::Auto),
        #[cfg(feature = "subagents")]
        task_cost_weights: Some(TaskCostWeights::default()),
        #[cfg(feature = "subagents")]
        task_cost_overrides: None,
        #[cfg(feature = "subagents")]
        task_timeout_secs: Some(300),
        #[cfg(feature = "advisor")]
        advisor: Some(crate::config::types::AdvisorConfig::default()),
        statusline: Some(StatusLineConfig {
            lines: vec![StatusLineLine {
                segments: vec![
                    StatusLineSegment {
                        item: "cwd".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "git_branch".into(),
                        color: Some("grey".into()),
                        left: Some("(".into()),
                        right: Some(")".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" | ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "model".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  |  ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_used".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("/".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_max".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_percentage".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  \u{21d1}".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "tokens_input".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" \u{21d3}".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "tokens_output".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "flex_separator".into(),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "loop".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "mode".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "cost".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "btw".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "prompt".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                ],
            }],
        }),
        ..Default::default()
    }
}

#[cfg(test)]
pub fn load_with_paths(paths: &AppPaths, interactive: bool) -> (Config, bool) {
    let local_config_path = paths.project_config_file();
    load_from_path(
        pick_existing(&paths.config_dir),
        local_config_path.as_deref(),
        &paths.project_config_trust_file(),
        interactive,
    )
}

static CREATE_DEFAULT_CONFIG: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Whether a missing global config file is created with the defaults on load.
/// Off for `--print-config`, which only reports state.
pub fn set_create_default_config(create: bool) {
    CREATE_DEFAULT_CONFIG.store(create, std::sync::atomic::Ordering::Relaxed);
}

/// Configuration discovery is separate from the captured execution workspace.
pub(crate) fn load_in_workspace(
    paths: &AppPaths,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
    interactive: bool,
) -> (Config, bool) {
    let home = crate::paths::process_home_dir();
    let sources = super::layers::discover(workspace, home.as_deref())
        .unwrap_or_else(|error| fatal_config_load(format!("error: {error} (values omitted)")));
    let result = load_from_path_with_sources(
        pick_existing(&paths.config_dir),
        None,
        &paths.project_config_trust_file(),
        interactive,
        Some(workspace),
        sources.as_ref(),
    );
    workspace
        .validate()
        .unwrap_or_else(|_| fatal_config_load("error: startup workspace changed".into()));
    review_project_personas(
        paths,
        workspace,
        interactive,
        &confirm_project_persona_trust,
    );
    let (mut cfg, first_startup) = result;
    if let Some(policy) = super::managed::active() {
        let already = cfg.load_warnings.len();
        policy.apply(&mut cfg);
        // The clamps are only worth anything if the user sees them: print the
        // ones this application added (mini-agent-nvnkx.348).
        for warning in &cfg.load_warnings[already..] {
            tracing::warn!("config: {warning}");
            eprintln!("warning: {warning}");
        }
    }
    (cfg, first_startup)
}

/// Inspect configuration without creating files, repairing permissions,
/// prompting for trust, or exiting on errors. Diagnostics contain only fixed
/// error classes: parser excerpts and credential values must not escape.
#[cfg(test)]
pub(crate) fn load_for_diagnostics(paths: &AppPaths) -> Config {
    let sources = paths
        .project_dir
        .as_ref()
        .and_then(|path| path.parent())
        .map(|root| {
            crate::paths::WorkspaceBinding::capture(root)
                .map(std::sync::Arc::new)
                .map_err(|_| "config root unavailable")
                .and_then(|workspace| {
                    super::layers::discover(&workspace, crate::paths::process_home_dir().as_deref())
                })
        })
        .unwrap_or(Ok(None));
    load_for_diagnostics_with_sources(paths, sources)
}

pub(crate) fn load_for_diagnostics_in_workspace(
    paths: &AppPaths,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
) -> Config {
    let sources = super::layers::discover(workspace, crate::paths::process_home_dir().as_deref());
    let mut cfg = load_for_diagnostics_with_sources(paths, sources);
    if let Some(policy) = super::managed::active() {
        policy.apply(&mut cfg);
    }
    cfg
}

fn load_for_diagnostics_with_sources(
    paths: &AppPaths,
    sources: Result<Option<super::layers::ProjectLayers>, &'static str>,
) -> Config {
    let path = pick_existing(&paths.config_dir);
    let mut cfg = match read_private_content_mode(&path, MAX_PRIVATE_CONFIG_BYTES, true, false) {
        Ok(content) => match parse_config_content(&path, &content) {
            Ok(cfg) => cfg,
            Err(_) => {
                let mut cfg = Config::default();
                cfg.provenance.global_status = Some("invalid; defaults shown");
                cfg.load_warnings
                    .push("global config could not be parsed (values omitted)".into());
                cfg
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut cfg = rich_default_config();
            cfg.provenance.global_status = Some("missing; compiled defaults shown");
            cfg
        }
        Err(_) => {
            let mut cfg = Config::default();
            cfg.provenance.global_status = Some("unreadable or not private; defaults shown");
            cfg.load_warnings
                .push("global config cannot be inspected without permission repair".into());
            cfg
        }
    };
    #[cfg(feature = "mcp")]
    if capture_global_mcp_origins(&mut cfg, &path).is_err() {
        cfg.load_warnings
            .push("configured MCP source could not be captured (values omitted)".into());
    }
    cfg.provenance.global_file = Some(path);
    let unknown = keys::unknown_key_warnings("global config", cfg.preserved.keys());
    cfg.load_warnings.extend(std::iter::repeat_n(
        "global config has an unknown or unavailable key (name/value omitted)".into(),
        unknown.len(),
    ));
    let clamped = cfg.retry.clamp_to_limits();
    cfg.load_warnings.extend(
        clamped
            .into_iter()
            .map(|_| "global retry policy was clamped".into()),
    );
    let user_retry = cfg.retry.clone();
    match sources {
        Ok(Some(sources)) => {
            for path in [sources.project.as_deref(), sources.local.as_deref()]
                .into_iter()
                .flatten()
            {
                let relative = path
                    .strip_prefix(sources.source.root())
                    .expect("captured config source path");
                let before = cfg.clone();
                let result = apply_captured_override(
                    &mut cfg,
                    &sources.source,
                    relative,
                    &paths.project_config_trust_file(),
                    false,
                    &|_| false,
                    false,
                );
                if result.is_err() || sources.source.validate().is_err() {
                    cfg = before;
                    let layer = if path
                        .file_name()
                        .is_some_and(|name| name == "config.local.toml")
                    {
                        ConfigLayer::Local
                    } else {
                        ConfigLayer::Project
                    };
                    set_layer_status(&mut cfg, layer, path, "unreadable or invalid; inactive");
                    cfg.load_warnings.push(
                        "selected project config could not be inspected (values omitted)".into(),
                    );
                    // Invalid nearest sources do not cause parent fallback.
                    break;
                }
            }
        }
        Ok(None) => {}
        Err(_) => cfg
            .load_warnings
            .push("nearest project config discovery was refused (values omitted)".into()),
    }
    let capped = cfg.retry.cap_at(&user_retry);
    cfg.load_warnings.extend(
        capped
            .into_iter()
            .map(|_| "project retry policy was capped".into()),
    );
    let shell_warnings = cfg.shell_exact_allow_warnings();
    cfg.load_warnings.extend(std::iter::repeat_n(
        "exact shell allow rule requires review (pattern omitted)".into(),
        shell_warnings.len(),
    ));
    #[cfg(feature = "mcp")]
    inject_mcp_defaults(&mut cfg);
    match validate_extra_body(&mut cfg) {
        Ok(warnings) => cfg.load_warnings.extend(std::iter::repeat_n(
            "provider request setting was ignored (name/value omitted)".into(),
            warnings.len(),
        )),
        Err(_) => cfg
            .load_warnings
            .push("provider request settings are invalid (values omitted)".into()),
    }
    cfg
}

#[cfg(test)]
mod doctor_config_tests {
    use super::*;

    fn paths(root: &Path) -> AppPaths {
        AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join("workspace/.mini-agent")),
        }
    }

    #[test]
    fn config69_upward_local_independent_trust_cli_precedence_and_save_delta() {
        let root = crate::tests::OwnedTestDirectory::new("config69-layers");
        let mut paths = paths(root.path());
        let repo = root.path().join("workspace");
        let child = repo.join("sub/deep");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        std::fs::create_dir(repo.join(".mini-agent")).unwrap();
        paths.project_dir = Some(child.join(".mini-agent"));
        let global = paths.config_dir.join("config.toml");
        atomic_config_write(
            &global,
            "model='global'\nprovider='ollama'\nchat_left_margin=1\nmax_budget_usd=0.5\n",
        )
        .unwrap();
        let project = repo.join(".mini-agent/config.toml");
        let local = repo.join(".mini-agent/config.local.toml");
        std::fs::write(
            &project,
            "model='project'\nprovider='anthropic'\nchat_left_margin=2\nmax_budget_usd=0.01\n",
        )
        .unwrap();
        std::fs::write(
            &local,
            "model='local'\nprovider='openai'\nchat_left_margin=3\nmax_budget_usd=0.02\n",
        )
        .unwrap();
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(&child).unwrap());
        let sources = super::super::layers::discover(&workspace, None)
            .unwrap()
            .unwrap();
        let load = || {
            load_from_path_with_sources(
                global.clone(),
                None,
                &paths.project_config_trust_file(),
                false,
                Some(&workspace),
                Some(&sources),
            )
            .0
        };
        let mut cfg = load();
        assert_eq!(cfg.model.as_deref(), Some("local"));
        assert_eq!(cfg.provider.as_deref(), Some("ollama"));
        assert_eq!(cfg.chat_left_margin, Some(3));
        assert_eq!(cfg.max_budget_usd, Some(0.5));
        assert_eq!(
            cfg.provenance.sources["chat_left_margin"],
            [ConfigLayer::Local].into()
        );
        trust_project_config(&project, &paths.project_config_trust_file()).unwrap();
        cfg = load();
        assert_eq!(cfg.model.as_deref(), Some("local"));
        assert_eq!(cfg.provider.as_deref(), Some("anthropic"));
        assert_eq!(cfg.provenance.local_trust, Some("sensitive keys inactive"));
        trust_project_config(&local, &paths.project_config_trust_file()).unwrap();
        cfg = load();
        assert_eq!(cfg.model.as_deref(), Some("local"));
        assert_eq!(cfg.provider.as_deref(), Some("openai"));
        let overrides = super::super::layers::parse_overrides(&[
            "model=\"cli\"".into(),
            "chat_left_margin=4".into(),
        ])
        .unwrap();
        super::super::layers::apply_overrides(&mut cfg, &overrides).unwrap();
        let cli = crate::cli::Cli {
            model: Some("dedicated".into()),
            ..Default::default()
        };
        assert_eq!(cli.resolve_model(&cfg), "dedicated");
        assert_eq!(cfg.provenance.sources["model"], [ConfigLayer::Cli].into());
        let before = cfg.clone();
        cfg.temperature = Some(0.25);
        save_config_changes_at(&global, &before, &cfg).unwrap();
        let saved =
            parse_config_content(&global, &std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(saved.model.as_deref(), Some("global"));
        assert_eq!(saved.chat_left_margin, Some(1));
        assert_eq!(saved.temperature, Some(0.25));
        assert_eq!(workspace.root(), child.canonicalize().unwrap());
        let diagnosed = load_for_diagnostics_in_workspace(&paths, &workspace);
        assert_eq!(diagnosed.model.as_deref(), Some("local"));
        assert_eq!(
            diagnosed.provenance.local_trust,
            Some("content-bound trusted")
        );
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn config69_mcp_global_source_is_read_once_for_all_servers() {
        let root = crate::tests::OwnedTestDirectory::new("config69-mcp-once");
        let paths = paths(root.path());
        std::fs::create_dir(root.path().join("workspace")).unwrap();
        let workspace = std::sync::Arc::new(
            crate::paths::WorkspaceBinding::capture(&root.path().join("workspace")).unwrap(),
        );
        let global = paths.config_dir.join("config.toml");
        let mut text = String::from("provider='ollama'\n");
        for index in 0..5 {
            text.push_str(&format!("[mcp_servers.s{index}]\ncommand='cmd{index}'\n"));
        }
        atomic_config_write(&global, &text).unwrap();
        let before = crate::extras::mcp::project::source_captures();
        let cfg = load_from_path_with_sources(
            global.clone(),
            None,
            &paths.project_config_trust_file(),
            false,
            Some(&workspace),
            None,
        )
        .0;
        assert_eq!(
            crate::extras::mcp::project::source_captures() - before,
            1,
            "five servers share one verified read of the global config"
        );
        for index in 0..5 {
            let origin = cfg.mcp_origins[&format!("s{index}")]
                .iter()
                .find(|origin| origin.selected)
                .unwrap();
            assert!(crate::extras::mcp::project::server_source_is_current(
                &workspace,
                &format!("s{index}"),
                cfg.mcp_servers.as_ref().unwrap().get(&format!("s{index}")),
                Some(origin),
            ));
        }
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn config69_mcp_file_baseline_survives_full_cli_overlay_and_replacement() {
        let root = crate::tests::OwnedTestDirectory::new("config69-mcp-cli");
        let paths = paths(root.path());
        std::fs::create_dir(root.path().join("workspace")).unwrap();
        let workspace = std::sync::Arc::new(
            crate::paths::WorkspaceBinding::capture(&root.path().join("workspace")).unwrap(),
        );
        let global = paths.config_dir.join("config.toml");
        let original = "provider='ollama'\n[mcp_servers.local]\ncommand='original'\nargs=['old']\n[mcp_servers.local.env]\nSECRET_NAME='SECRET_VALUE'\n";
        atomic_config_write(&global, original).unwrap();
        let mut cfg = load_from_path_with_sources(
            global.clone(),
            None,
            &paths.project_config_trust_file(),
            false,
            Some(&workspace),
            None,
        )
        .0;
        let overrides = super::super::layers::parse_overrides(&[
            "mcp_servers.local={command='changed',args=['new'],env={SECRET_NAME='CLI_SECRET'}}"
                .into(),
        ])
        .unwrap();
        super::super::layers::apply_overrides(&mut cfg, &overrides).unwrap();
        let origin = cfg.mcp_origins["local"]
            .iter()
            .find(|origin| origin.selected)
            .unwrap()
            .clone();
        let server = cfg.mcp_servers.as_ref().unwrap()["local"].clone();
        let proof = crate::extras::mcp::project::ServerSourceProof::capture(
            workspace.clone(),
            "local".into(),
            Some(server),
            Some(origin.clone()),
            true,
        );
        assert!(proof.is_current());
        let shown = format!("{origin:?}");
        for secret in ["SECRET_NAME", "SECRET_VALUE", "CLI_SECRET"] {
            assert!(!shown.contains(secret));
        }
        atomic_config_write(&global, original).unwrap();
        assert!(
            !proof.is_current(),
            "same bytes at a replaced inode cannot inherit retained source authority"
        );
        let mut fresh = load_from_path_with_sources(
            global.clone(),
            None,
            &paths.project_config_trust_file(),
            false,
            Some(&workspace),
            None,
        )
        .0;
        super::super::layers::apply_overrides(&mut fresh, &overrides).unwrap();
        let fresh_origin = fresh.mcp_origins["local"]
            .iter()
            .find(|origin| origin.selected)
            .unwrap();
        assert!(crate::extras::mcp::project::server_source_is_current(
            &workspace,
            "local",
            fresh.mcp_servers.as_ref().unwrap().get("local"),
            Some(fresh_origin)
        ));
        std::fs::write(
            &global,
            format!("{original}# changed despite identical effective CLI server\n"),
        )
        .unwrap();
        assert!(!crate::extras::mcp::project::server_source_is_current(
            &workspace,
            "local",
            fresh.mcp_servers.as_ref().unwrap().get("local"),
            Some(fresh_origin)
        ));
        let mut cli_only = Config::default();
        super::super::layers::apply_overrides(&mut cli_only, &overrides).unwrap();
        let origin = cli_only.mcp_origins["local"]
            .iter()
            .find(|origin| origin.selected)
            .unwrap();
        assert!(crate::extras::mcp::project::server_source_is_current(
            &workspace,
            "local",
            cli_only.mcp_servers.as_ref().unwrap().get("local"),
            Some(origin)
        ));
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn config69_mcp_ancestor_local_trust_refresh_and_foreign_workspace() {
        let root = crate::tests::OwnedTestDirectory::new("config69-mcp-sources");
        let mut paths = paths(root.path());
        let repo = root.path().join("workspace");
        let child = repo.join("sub");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        std::fs::create_dir(repo.join(".mini-agent")).unwrap();
        paths.project_dir = Some(child.join(".mini-agent"));
        let global = paths.config_dir.join("config.toml");
        atomic_config_write(
            &global,
            "provider='ollama'\n[mcp_servers.local]\ncommand='host-command'\nargs=['global']\n",
        )
        .unwrap();
        let project = repo.join(".mini-agent/config.toml");
        let local = repo.join(".mini-agent/config.local.toml");
        std::fs::write(&project, "[mcp_servers.local]\nargs=['project']\n").unwrap();
        std::fs::write(&local, "[mcp_servers.local]\nargs=['local']\n").unwrap();
        // An ancestor .mcp.json is not part of config discovery, even with
        // malformed bytes. Loading it would create an observable warning.
        std::fs::write(repo.join(".mcp.json"), "NOT A JSON MCP FILE").unwrap();
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(&child).unwrap());
        let sources = super::super::layers::discover(&workspace, None)
            .unwrap()
            .unwrap();
        let load = || {
            load_from_path_with_sources(
                global.clone(),
                None,
                &paths.project_config_trust_file(),
                false,
                Some(&workspace),
                Some(&sources),
            )
            .0
        };
        trust_project_config(&project, &paths.project_config_trust_file()).unwrap();
        let cfg = load();
        let args = |cfg: &Config| match &cfg.mcp_servers.as_ref().unwrap()["local"] {
            McpServerConfig::Command { args, .. } => args.clone(),
            _ => panic!("fixture command"),
        };
        assert_eq!(args(&cfg), ["project"]);
        assert!(
            !cfg.load_warnings
                .iter()
                .any(|warning| warning.contains("MCP file"))
        );
        let origin = cfg.mcp_origins["local"]
            .iter()
            .find(|origin| origin.selected)
            .unwrap();
        assert!(crate::extras::mcp::project::server_source_is_current(
            &workspace,
            "local",
            cfg.mcp_servers.as_ref().unwrap().get("local"),
            Some(origin)
        ));
        trust_project_config(&local, &paths.project_config_trust_file()).unwrap();
        let mut cfg = load();
        assert_eq!(args(&cfg), ["local"]);
        let overrides =
            super::super::layers::parse_overrides(&["mcp_servers.local.args=['CLI']".into()])
                .unwrap();
        super::super::layers::apply_overrides(&mut cfg, &overrides).unwrap();
        let mut refreshed =
            mcp_config_in_workspace_with_paths(&workspace, &global, &paths).unwrap();
        assert_eq!(args(&refreshed), ["local"]);
        cfg.mcp_cli_overrides.apply(&mut refreshed).unwrap();
        // Replayed Prepared completion after exact-handle retirement is
        // idempotent; it cannot double the retained invocation overlay list.
        cfg.mcp_cli_overrides.apply(&mut refreshed).unwrap();
        assert_eq!(args(&refreshed), ["CLI"]);
        let origin = refreshed.mcp_origins["local"]
            .iter()
            .find(|origin| origin.selected)
            .unwrap()
            .clone();
        let server = refreshed.mcp_servers.as_ref().unwrap()["local"].clone();
        let proof = crate::extras::mcp::project::ServerSourceProof::capture(
            workspace.clone(),
            "local".into(),
            Some(server.clone()),
            Some(origin.clone()),
            true,
        );
        assert!(proof.is_current());
        let foreign = root.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        let foreign = crate::paths::WorkspaceBinding::capture(&foreign).unwrap();
        assert!(!crate::extras::mcp::project::server_source_is_current(
            &foreign,
            "local",
            Some(&server),
            Some(&origin)
        ));
        std::fs::write(&local, "[mcp_servers.local]\nargs=['changed']\n").unwrap();
        assert!(!proof.is_current());
        assert_eq!(
            args(&refreshed),
            ["CLI"],
            "unchanged CLI display is not source authority"
        );
    }

    #[test]
    fn doctor_missing_configuration_does_not_create_paths_or_default_files() {
        let root = crate::tests::OwnedTestDirectory::new("doctor-config-missing");
        let cfg = load_for_diagnostics(&paths(root.path()));
        assert_eq!(
            cfg.provenance.global_status,
            Some("missing; compiled defaults shown")
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        assert!(cfg.provenance.global_keys.is_empty());
    }

    #[test]
    fn doctor_config_warning_count_matches_real_loading_without_disclosing_authored_keys() {
        let root = crate::tests::OwnedTestDirectory::new("doctor-config-warnings");
        let paths = paths(root.path());
        std::fs::create_dir(root.path().join("workspace")).unwrap();
        let path = paths.config_dir.join("config.toml");
        crate::fs::private_atomic_create_sync(&path, b"provider = 'ollama'\nPRIVATE_UNKNOWN_KEY = 'PRIVATE_VALUE'\n[retry]\nmax_attempts = 1000\n").unwrap();
        let diagnosed = load_for_diagnostics(&paths);
        let normal = load_with_paths(&paths, false).0;
        assert_eq!(diagnosed.load_warnings.len(), normal.load_warnings.len());
        assert_eq!(diagnosed.load_warnings.len(), 2);
        assert_eq!(
            diagnosed.retry.max_attempts,
            crate::retry::MAX_RETRY_ATTEMPTS
        );
        assert!(!format!("{:?}", diagnosed.load_warnings).contains("PRIVATE_"));
        let project = paths.project_config_file().unwrap();
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(
            &project,
            "context_window=10000\nPRIVATE_PROJECT_UNKNOWN='PRIVATE_PROJECT_VALUE'\n",
        )
        .unwrap();
        let diagnosed = load_for_diagnostics(&paths);
        let normal = load_with_paths(&paths, false).0;
        assert_eq!(diagnosed.load_warnings.len(), normal.load_warnings.len());
        assert_eq!(diagnosed.load_warnings.len(), 3);
        assert!(!format!("{:?}", diagnosed.load_warnings).contains("PRIVATE_"));
    }

    #[test]
    fn doctor_invalid_config_omits_parser_values_and_preserves_bytes() {
        let root = crate::tests::OwnedTestDirectory::new("doctor-config-invalid");
        let paths = paths(root.path());
        let path = paths.config_dir.join("config.toml");
        let bytes = b"model = 'PRIVATE_PARSE_VALUE' trailing invalid\n";
        crate::fs::private_atomic_create_sync(&path, bytes).unwrap();
        let cfg = load_for_diagnostics(&paths);
        assert_eq!(
            cfg.provenance.global_status,
            Some("invalid; defaults shown")
        );
        assert!(!format!("{:?}", cfg.load_warnings).contains("PRIVATE_PARSE_VALUE"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&paths.config_dir).unwrap().count(), 1);
        assert!(!paths.state_dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn doctor_private_permission_refusal_does_not_repair_file_or_directory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = crate::tests::OwnedTestDirectory::new("doctor-config-mode");
        let paths = paths(root.path());
        let path = paths.config_dir.join("config.toml");
        crate::fs::private_atomic_create_sync(&path, b"model = 'PRIVATE_MODEL'\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&paths.config_dir, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let cfg = load_for_diagnostics(&paths);
        assert_eq!(
            cfg.provenance.global_status,
            Some("unreadable or not private; defaults shown")
        );
        assert!(cfg.model.is_none());
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            std::fs::metadata(&paths.config_dir).unwrap().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn doctor_project_layers_preserve_actual_trust_and_omit_unknown_names() {
        let root = crate::tests::OwnedTestDirectory::new("doctor-config-trust");
        let paths = paths(root.path());
        let global = paths.config_dir.join("config.toml");
        crate::fs::private_atomic_create_sync(
            &global,
            b"provider = 'anthropic'\nmodel = 'global-model'\n",
        )
        .unwrap();
        let project = paths.project_config_file().unwrap();
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(&project, "model = 'project-model'\nprovider = 'ollama'\nPRIVATE_UNKNOWN_NAME = 'PRIVATE_UNKNOWN_VALUE'\n").unwrap();
        let trust = paths.project_config_trust_file();
        let untrusted = load_for_diagnostics(&paths);
        assert_eq!(untrusted.provider.as_deref(), Some("anthropic"));
        assert_eq!(untrusted.model.as_deref(), Some("project-model"));
        assert!(untrusted.provenance.project_keys.contains("model"));
        assert!(!untrusted.provenance.project_keys.contains("provider"));
        assert!(!trust.exists());
        let mut normal = parse_config_content(&global, "provider = 'anthropic'\n").unwrap();
        apply_local_override_with_confirmation(&mut normal, &project, &trust, true, &|_| true)
            .unwrap();
        let before = std::fs::read(&trust).unwrap();
        let trusted = load_for_diagnostics(&paths);
        assert_eq!(trusted.provider.as_deref(), Some("ollama"));
        assert_eq!(
            trusted.provenance.project_trust,
            Some("content-bound trusted")
        );
        assert!(trusted.provenance.project_keys.contains("provider"));
        assert!(!format!("{:?}", trusted.provenance).contains("PRIVATE_UNKNOWN_NAME"));
        assert_eq!(std::fs::read(&trust).unwrap(), before);
        let serializable = Config {
            #[cfg(feature = "mcp")]
            mcp_servers: None,
            ..trusted.clone()
        };
        let encoded = serde_json::to_string(&serializable).unwrap();
        assert!(!encoded.contains("provenance") && !encoded.contains("global_status"));
        std::fs::write(&project, "model = 'revision'\nprovider = 'openai'\n").unwrap();
        assert_eq!(
            load_for_diagnostics(&paths).provider.as_deref(),
            Some("anthropic")
        );
        assert_eq!(std::fs::read(&trust).unwrap(), before);
    }
}

fn fatal_config_load(message: String) -> ! {
    #[cfg(test)]
    panic!("{message}");

    #[cfg(not(test))]
    {
        eprintln!("{message}");
        crate::print::emit_fatal_config_record(&message);
        std::process::exit(1);
    }
}

#[cfg(test)]
fn load_from_path(
    path: PathBuf,
    local_config_path: Option<&Path>,
    project_trust_path: &Path,
    interactive: bool,
) -> (Config, bool) {
    load_from_path_with_sources(
        path,
        local_config_path,
        project_trust_path,
        interactive,
        None,
        None,
    )
}

fn load_from_path_with_sources(
    path: PathBuf,
    local_config_path: Option<&Path>,
    project_trust_path: &Path,
    interactive: bool,
    workspace: Option<&std::sync::Arc<crate::paths::WorkspaceBinding>>,
    sources: Option<&super::layers::ProjectLayers>,
) -> (Config, bool) {
    #[cfg(not(feature = "mcp"))]
    let _ = workspace;
    let is_first_startup = !path_entry_exists(&path).unwrap_or_else(|error| {
        fatal_config_load(format!(
            "error: failed to inspect config path ({}): {}\n\
             Fix the path or remove it to use defaults.",
            path.display(),
            error,
        ))
    });
    let mut nested_unknown = Vec::new();
    #[allow(unused_mut)]
    let mut cfg: Config = if is_first_startup {
        tracing::info!(
            "first startup, writing default config to {}",
            path.display()
        );
        let credentials_dir = crate::paths::process_paths_ref()
            .map(|paths| paths.credentials_dir.clone())
            .unwrap_or_default();
        let default = credential_aware_default(rich_default_config(), &credentials_dir, |name| {
            std::env::var(name)
        });
        if CREATE_DEFAULT_CONFIG.load(std::sync::atomic::Ordering::Relaxed)
            && path.extension().and_then(|e| e.to_str()) == Some("toml")
            && let Ok(content) = toml::to_string(&default)
        {
            atomic_config_write(&path, &content).unwrap_or_else(|error| {
                fatal_config_load(format!(
                    "error: failed to create private config file ({}): {}\n\
                     Fix the path or its permissions, then restart.",
                    path.display(),
                    error,
                ))
            });
        }
        default
    } else {
        let content = read_config_content(&path).unwrap_or_else(|error| {
            fatal_config_load(format!(
                "error: failed to read config file ({}): {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                error,
            ))
        });
        let parsed = parse_config_content(&path, &content).unwrap_or_else(|error| {
            fatal_config_load(format!(
                "error: {} is not a valid config: {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                error,
            ))
        });
        if path.extension().and_then(|e| e.to_str()) == Some("toml")
            && let Ok(table) = toml::from_str::<toml::Table>(&content)
        {
            nested_unknown = keys::unknown_nested_key_warnings(
                &format!("global config {}", path.display()),
                &table,
            );
        }
        parsed
    };
    if is_first_startup {
        cfg.provenance.global_file = Some(path.clone());
        cfg.provenance.global_status = Some(
            if path.extension().and_then(|e| e.to_str()) == Some("toml")
                && CREATE_DEFAULT_CONFIG.load(std::sync::atomic::Ordering::Relaxed)
            {
                "initialized from compiled defaults"
            } else {
                "missing; compiled defaults shown"
            },
        );
    }

    tracing::debug!(
        "config loaded from {}: {} quick_models, {} custom_providers",
        path.display(),
        cfg.quick_models.as_ref().map(|m| m.len()).unwrap_or(0),
        cfg.custom_providers.as_ref().map(|m| m.len()).unwrap_or(0),
    );

    let mut warnings = Vec::new();
    emit_config_warnings(
        &mut warnings,
        keys::unknown_key_warnings(
            &format!("global config {}", path.display()),
            cfg.preserved.keys(),
        ),
    );
    emit_config_warnings(&mut warnings, nested_unknown);
    let clamped = cfg.retry.clamp_to_limits();
    emit_config_warnings(
        &mut warnings,
        clamped_retry_warnings(&cfg, clamped, "global config", &path),
    );
    #[cfg(feature = "mcp")]
    {
        capture_global_mcp_origins(&mut cfg, &path).unwrap_or_else(|_| {
            fatal_config_load("error: global MCP config source changed or exceeds bounds".into())
        });
        let retained = workspace.cloned().or_else(|| {
            local_config_path
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(|root| crate::paths::WorkspaceBinding::capture(root).ok())
                .map(std::sync::Arc::new)
        });
        if let Some(workspace) = retained
            && let Err(error) = crate::extras::mcp::project::load_in_workspace(
                &mut cfg,
                &workspace,
                project_trust_path,
                interactive,
                &confirm_project_config_trust,
            )
        {
            emit_config_warnings(&mut warnings, vec![error]);
        }
    }

    if let Some(sources) = sources {
        let owner_retry = cfg.retry.clone();
        for path in [sources.project.as_deref(), sources.local.as_deref()]
            .into_iter()
            .flatten()
        {
            let relative = path
                .strip_prefix(sources.source.root())
                .expect("captured config source path");
            sources
                .source
                .validate()
                .unwrap_or_else(|_| fatal_config_load("error: config source root changed".into()));
            let outcome = apply_captured_override(
                &mut cfg,
                &sources.source,
                relative,
                project_trust_path,
                interactive,
                &confirm_project_config_trust,
                true,
            )
            .unwrap_or_else(|message| fatal_config_load(project_config_failure(path, &message)));
            if matches!(
                outcome,
                ProjectConfigTrustOutcome::SkippedHeadless
                    | ProjectConfigTrustOutcome::Declined
                    | ProjectConfigTrustOutcome::TrustUnavailable
            ) {
                eprintln!("{}", inactive_settings_note(&cfg, path, interactive));
            }
            sources
                .source
                .validate()
                .unwrap_or_else(|_| fatal_config_load("error: config source root changed".into()));
            let clamped = cfg.retry.cap_at(&owner_retry);
            emit_config_warnings(
                &mut warnings,
                clamped_retry_warnings(&cfg, clamped, "project config", path),
            );
        }
    } else {
        if let Some(local_config_path) = local_config_path {
            let user_retry = cfg.retry.clone();
            apply_local_override(
                &mut cfg,
                local_config_path,
                project_trust_path,
                interactive,
                &confirm_project_config_trust,
            );
            // A repository may only tighten the user's retry policy.
            let clamped = cfg.retry.cap_at(&user_retry);
            emit_config_warnings(
                &mut warnings,
                clamped_retry_warnings(
                    &cfg,
                    clamped,
                    "project config (may only tighten the global retry policy)",
                    local_config_path,
                ),
            );
        }
    }

    emit_config_warnings(&mut warnings, cfg.shell_exact_allow_warnings());
    emit_config_warnings(
        &mut warnings,
        crate::agent::tools::format_after_edit::config_warnings(&cfg.format),
    );

    #[cfg(feature = "mcp")]
    inject_mcp_defaults(&mut cfg);

    match validate_extra_body(&mut cfg) {
        Ok(body_warnings) => emit_config_warnings(&mut warnings, body_warnings),
        Err(error) => fatal_config_load(format!(
            "error: {} configures an unusable provider request setting: {}\n\
             Fix the value or remove it.",
            path.display(),
            error,
        )),
    }

    emit_config_warnings(&mut warnings, std::mem::take(&mut cfg.load_warnings));
    cfg.load_warnings = warnings;
    crate::provider_presets::apply(&mut cfg);

    (cfg, is_first_startup)
}

/// Print each new load warning to stderr and the log, and keep it for
/// `--print-config`.
fn emit_config_warnings(warnings: &mut Vec<String>, new: Vec<String>) {
    for warning in new {
        tracing::warn!("config: {warning}");
        eprintln!("warning: {warning}");
        warnings.push(warning);
    }
}

/// Describe each `[retry]` field that load-time bounding changed, naming the
/// file it came from and the value now in effect.
fn clamped_retry_warnings(
    cfg: &Config,
    fields: Vec<&'static str>,
    source: &str,
    path: &Path,
) -> Vec<String> {
    fields
        .into_iter()
        .map(|field| {
            let value = match field {
                "max_attempts" => cfg.retry.max_attempts as u64,
                "initial_backoff_ms" => cfg.retry.initial_backoff_ms,
                "max_retry_after_ms" => cfg.retry.max_retry_after_ms,
                _ => cfg.retry.max_backoff_ms,
            };
            format!(
                "{source} {}: retry.{field} is outside the allowed range and was clamped to {value}",
                path.display()
            )
        })
        .collect()
}

fn confirm_project_persona_trust(description: &str) -> bool {
    let mut input = String::new();
    eprint!("{description}\nTrust exactly these persona files for this project? [y/N] ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn persona_project_key(workspace: &crate::paths::WorkspaceBinding) -> Option<String> {
    workspace
        .root()
        .canonicalize()
        .ok()?
        .to_str()
        .map(str::to_string)
}

/// Whether the private trust store holds an approval for this workspace whose
/// digest equals the persona files' current content digest. The digest is
/// computed only when the store has an entry for the project, and any
/// unreadable store, link or workspace change is untrusted.
pub(crate) fn persona_trust_matches(
    paths: &AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    digest: impl FnOnce() -> Option<String>,
) -> bool {
    let Some(project) = persona_project_key(workspace) else {
        return false;
    };
    let Ok(store) = load_project_config_trust_readonly_cached(&paths.project_config_trust_file())
    else {
        return false;
    };
    if !store
        .persona_bindings
        .iter()
        .any(|binding| binding.canonical_project == project)
    {
        return false;
    }
    let Some(digest) = digest() else {
        return false;
    };
    workspace.validate().is_ok()
        && store.persona_bindings.contains(&PersonaTrustBinding {
            canonical_project: project,
            personas_sha256: digest,
        })
}

/// Records approval of `digest` for `workspace`, replacing any earlier one.
pub(crate) fn record_persona_trust(
    paths: &AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    digest: &str,
) -> Result<(), String> {
    let project = persona_project_key(workspace)
        .ok_or_else(|| "project path is not available (values omitted)".to_string())?;
    let trust_file = paths.project_config_trust_file();
    if let Some(parent) = trust_file.parent() {
        crate::fs::ensure_private_directory(parent).map_err(|error| error.to_string())?;
    }
    update_project_config_trust(&trust_file, |store| {
        store
            .persona_bindings
            .retain(|binding| binding.canonical_project != project);
        store.persona_bindings.push(PersonaTrustBinding {
            canonical_project: project.clone(),
            personas_sha256: digest.to_string(),
        });
    })
    .map_err(|error| error.to_string())
}

/// Interactive-only review of untrusted project persona files. Headless, ACP
/// and loop runs pass `interactive == false` and never prompt or record.
/// Returns whether trust was newly recorded.
pub(crate) fn review_project_personas(
    paths: &AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    interactive: bool,
    confirm: &dyn Fn(&str) -> bool,
) -> bool {
    if !interactive || crate::context::agents::project_personas_trusted(paths, workspace) {
        return false;
    }
    let Some(set) = crate::context::agents::project_persona_set(workspace) else {
        return false;
    };
    let description = format!(
        "Project persona files can change agent prompts and tool use.\nProject: {}\nFiles: {}\nPersona digest: {}",
        workspace.root().display(),
        set.files.join(", "),
        set.digest
    );
    if !confirm(&description) {
        return false;
    }
    // Re-digest after approval: a file edited during the prompt voids it.
    match crate::context::agents::project_persona_set(workspace) {
        Some(again) if again.digest == set.digest => {}
        _ => return false,
    }
    match record_persona_trust(paths, workspace, &set.digest) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("project personas: trust could not be persisted privately: {error}");
            false
        }
    }
}

fn confirm_project_config_trust(description: &str) -> bool {
    let mut input = String::new();
    eprint!("{description}\nTrust these settings for this exact project config? [y/N] ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
fn project_config_binding(path: &Path, content: &str) -> Result<ProjectConfigTrustBinding, String> {
    let project_root = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| "project config must be inside a project application directory".to_string())?
        .canonicalize()
        .map_err(|error| format!("failed to canonicalize project root: {error}"))?;
    let canonical_config = path
        .canonicalize()
        .map_err(|error| format!("failed to canonicalize project config: {error}"))?;
    let canonical_project = project_root
        .to_str()
        .ok_or_else(|| "canonical project path is not valid UTF-8".to_string())?
        .to_string();
    let canonical_config = canonical_config
        .to_str()
        .ok_or_else(|| "canonical project config path is not valid UTF-8".to_string())?
        .to_string();
    let digest = Sha256::digest(content.as_bytes());
    let config_sha256 = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(ProjectConfigTrustBinding {
        canonical_project,
        canonical_config,
        config_sha256,
    })
}

/// Read one bounded private file while retaining its parent and exact inode.
/// The ordinary private opener still owns UID, permission repair, DACL and
/// descriptor-identity checks; it cannot authorize a different captured file.
fn read_private_content(
    path: &Path,
    max_bytes: usize,
    require_private_mode: bool,
) -> io::Result<String> {
    read_private_content_mode(path, max_bytes, require_private_mode, true)
}

pub(super) fn read_private_content_mode(
    path: &Path,
    max_bytes: usize,
    require_private_mode: bool,
    repair: bool,
) -> io::Result<String> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("private file has no parent"))?;
    if std::fs::symlink_metadata(parent)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory is a link",
        ));
    }
    if repair {
        crate::fs::ensure_private_directory(parent)?;
    }
    let directory = crate::paths::WorkspaceBinding::capture(parent)?;
    let name = Path::new(
        path.file_name()
            .ok_or_else(|| io::Error::other("private file has no name"))?,
    );
    directory.validate().map_err(io::Error::other)?;
    let file = directory.open_regular_relative(name)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        if metadata.uid() != crate::fs::private_current_uid()
            || metadata.nlink() != 1
            || (require_private_mode && metadata.mode() & 0o077 != 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private file authority is invalid",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = require_private_mode;
    #[cfg(windows)]
    if crate::fs::windows_file_link_count(&file)? != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private file is hardlinked",
        ));
    }
    let private = if repair {
        crate::fs::open_private_file(path)?
    } else {
        crate::fs::open_private_file_checked(path, crate::fs::PrivateFileAccess::Read)?
    };
    if !repair {
        crate::fs::validate_private_file(&private)?;
    }
    crate::fs::ensure_same_file(
        path,
        &crate::fs::checked_file_metadata(&file)?,
        &crate::fs::checked_file_metadata(&private)?,
    )?;
    let content = bounded_config_text(private, max_bytes)?;
    let current = directory.open_regular_relative(name)?;
    crate::fs::ensure_same_file(
        path,
        &crate::fs::checked_file_metadata(&file)?,
        &crate::fs::checked_file_metadata(&current)?,
    )?;
    directory.validate().map_err(io::Error::other)?;
    if parent.canonicalize()? != directory.root()
        || std::fs::symlink_metadata(parent)?.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory changed during read",
        ));
    }
    Ok(content)
}

fn bounded_config_text(file: std::fs::File, max_bytes: usize) -> io::Result<String> {
    match crate::paths::read_utf8_bounded_status(file, max_bytes)? {
        crate::paths::BoundedUtf8Read::Content(content) => Ok(content),
        crate::paths::BoundedUtf8Read::Oversized => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("configuration exceeds {max_bytes} bytes"),
        )),
        crate::paths::BoundedUtf8Read::InvalidUtf8 => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "configuration is not valid UTF-8",
        )),
    }
}

pub(super) fn read_project_config_text_in_workspace(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
) -> io::Result<String> {
    workspace.validate().map_err(io::Error::other)?;
    let file = workspace.open_regular_relative(relative)?;
    let identity = crate::fs::checked_file_metadata(&file)?;
    let content = bounded_config_text(file, MAX_PROJECT_CONFIG_BYTES)?;
    let path = workspace.root().join(relative);
    let canonical_config = path.canonicalize()?;
    let current = workspace.open_regular_relative(relative)?;
    crate::fs::ensure_same_file(
        &path,
        &identity,
        &crate::fs::checked_file_metadata(&current)?,
    )?;
    workspace.validate().map_err(io::Error::other)?;
    if canonical_config != path {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "project config identity changed",
        ));
    }
    Ok(content)
}

fn checked_project_config_binding(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    content: &str,
) -> Result<ProjectConfigTrustBinding, String> {
    let path = workspace.root().join(relative);
    let canonical_config = path
        .canonicalize()
        .map_err(|_| "project file is unavailable")?;
    let binding = ProjectConfigTrustBinding {
        canonical_project: workspace
            .root()
            .to_str()
            .ok_or("project path is not UTF-8")?
            .to_owned(),
        canonical_config: canonical_config
            .to_str()
            .ok_or("project file path is not UTF-8")?
            .to_owned(),
        config_sha256: crate::hex::encode_lower(Sha256::digest(content.as_bytes())),
    };
    workspace.validate()?;
    if Path::new(&binding.canonical_project) != workspace.root()
        || Path::new(&binding.canonical_config) != workspace.root().join(relative)
    {
        return Err("project config trust identity changed".to_string());
    }
    Ok(binding)
}

fn read_project_config_in_workspace(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
) -> io::Result<(String, ProjectConfigTrustBinding)> {
    let content = read_project_config_text_in_workspace(workspace, relative)?;
    let binding =
        checked_project_config_binding(workspace, relative, &content).map_err(io::Error::other)?;
    Ok((content, binding))
}

fn capture_project_config(path: &Path) -> io::Result<(crate::paths::WorkspaceBinding, PathBuf)> {
    let root = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("project config has no root"))?;
    let workspace = crate::paths::WorkspaceBinding::capture(root)?;
    let relative = Path::new(
        path.parent()
            .and_then(Path::file_name)
            .ok_or_else(|| io::Error::other("project config has no directory"))?,
    )
    .join(
        path.file_name()
            .ok_or_else(|| io::Error::other("project config has no name"))?,
    );
    Ok((workspace, relative))
}

#[cfg(test)]
fn captured_project_config_content(
    path: &Path,
) -> io::Result<(crate::paths::WorkspaceBinding, PathBuf, String)> {
    let (workspace, relative) = capture_project_config(path)?;
    let content = read_project_config_text_in_workspace(&workspace, &relative)?;
    Ok((workspace, relative, content))
}

#[cfg(test)]
fn read_project_config_content(path: &Path) -> io::Result<String> {
    captured_project_config_content(path).map(|(_, _, content)| content)
}

#[cfg(test)]
fn read_project_config(path: &Path) -> io::Result<(String, ProjectConfigTrustBinding)> {
    let (workspace, relative) = capture_project_config(path)?;
    read_project_config_in_workspace(&workspace, &relative)
}

fn load_project_config_trust(path: &Path) -> std::io::Result<ProjectConfigTrustStore> {
    load_project_config_trust_mode(path, true)
}

fn load_project_config_trust_mode(
    path: &Path,
    repair: bool,
) -> std::io::Result<ProjectConfigTrustStore> {
    let content = match read_private_content_mode(path, MAX_PROJECT_TRUST_BYTES, true, repair) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ProjectConfigTrustStore {
                schema: PROJECT_CONFIG_TRUST_SCHEMA,
                bindings: Vec::new(),
                persona_bindings: Vec::new(),
                sensitive_bindings: Vec::new(),
            });
        }
        Err(error) => return Err(error),
    };
    let store: ProjectConfigTrustStore = serde_json::from_str(&content)
        .map_err(|_| std::io::Error::other("project config trust store is invalid"))?;
    if store.schema != PROJECT_CONFIG_TRUST_SCHEMA {
        return Ok(ProjectConfigTrustStore {
            schema: PROJECT_CONFIG_TRUST_SCHEMA,
            bindings: Vec::new(),
            persona_bindings: Vec::new(),
            sensitive_bindings: Vec::new(),
        });
    }
    Ok(store)
}

/// Replace any earlier approval of this project config with `binding` plus its
/// sensitive-subset digest.
fn record_project_config_binding(
    store: &mut ProjectConfigTrustStore,
    binding: &ProjectConfigTrustBinding,
    sensitive_sha256: &str,
) {
    store.bindings.retain(|existing| {
        existing.canonical_project != binding.canonical_project
            || existing.canonical_config != binding.canonical_config
    });
    store.sensitive_bindings.retain(|existing| {
        existing.canonical_project != binding.canonical_project
            || existing.canonical_config != binding.canonical_config
    });
    store.bindings.push(binding.clone());
    store.sensitive_bindings.push(SensitiveTrustBinding {
        canonical_project: binding.canonical_project.clone(),
        canonical_config: binding.canonical_config.clone(),
        sensitive_sha256: sensitive_sha256.to_owned(),
    });
}

/// Exclusive advisory lock on `<store>.lock`, held until the returned file is
/// dropped. The lock file is never deleted: unlinking one another process has
/// open would let two owners lock different inodes (mini-agent-nvnkx.357).
pub(crate) fn lock_store_file(path: &Path) -> io::Result<std::fs::File> {
    let mut name = path
        .file_name()
        .ok_or_else(|| io::Error::other("trust store path has no file name"))?
        .to_os_string();
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    if let Some(parent) = lock_path.parent() {
        crate::fs::ensure_private_directory(parent)?;
    }
    match crate::fs::private_atomic_create_sync(&lock_path, b"") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let file = crate::fs::open_private_file(&lock_path)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for another session's trust store lock",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Read-modify-write the trust store under its lock: re-read the file, apply
/// only `change`, write. Two sessions approving different projects therefore
/// never overwrite each other's approval.
fn update_project_config_trust(
    path: &Path,
    change: impl FnOnce(&mut ProjectConfigTrustStore),
) -> io::Result<()> {
    let _lock = lock_store_file(path)?;
    let mut store = load_project_config_trust(path)?;
    change(&mut store);
    save_project_config_trust(path, &store)
}

fn save_project_config_trust(path: &Path, store: &ProjectConfigTrustStore) -> std::io::Result<()> {
    let content = serde_json::to_vec_pretty(store).map_err(std::io::Error::other)?;
    crate::fs::private_atomic_write_sync(path, &content)
}

/// Fields inside an otherwise benign table that are not themselves benign.
///
/// `[goal]` is benign because every bound in it only limits how long the
/// harness keeps working; none can widen what runs. `judge` is not a bound.
/// Naming a `quick_models` entry decides which endpoint a bounded slice of the
/// conversation is sent to, and `off` removes the review of completion claims
/// altogether, so an untrusted project file gets neither for free — for the
/// same reason `goal_judge_model` and `goal_checks` are sensitive keys.
const SENSITIVE_FIELDS_IN_BENIGN_TABLES: &[(&str, &str)] = &[("goal", "judge")];

/// Whether a raw project `statusline` table shows a segment that drives the
/// background host `git status` refresh. Such a statusline is sensitive: the
/// refresh runs Git on the host against repository content the model can
/// author, so an untrusted clone must not be able to switch it on.
fn statusline_value_needs_git_status(value: &toml::Value) -> bool {
    value
        .get("lines")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|line| line.get("segments").and_then(toml::Value::as_array))
        .flatten()
        .filter_map(|segment| segment.get("item").and_then(toml::Value::as_str))
        .any(|item| crate::config::STATUSLINE_GIT_STATUS_ITEMS.contains(&item))
}

/// Drop every `command` segment from a raw project `statusline` table: a
/// status-bar command is an executable setting, so it is honoured only from
/// the global config. Returns how many segments were removed.
pub(crate) fn strip_statusline_commands(value: &mut toml::Value) -> usize {
    let Some(lines) = value.get_mut("lines").and_then(toml::Value::as_array_mut) else {
        return 0;
    };
    let mut removed = 0;
    for line in lines {
        let Some(segments) = line.get_mut("segments").and_then(toml::Value::as_array_mut) else {
            continue;
        };
        let before = segments.len();
        segments.retain(|segment| {
            segment.get("item").and_then(toml::Value::as_str) != Some("command")
                && segment.get("command").is_none()
        });
        removed += before - segments.len();
    }
    removed
}

/// Keys only the global config (or the command line) may set. A project layer
/// cannot lift financial caps, the permission-mode cycle or the required
/// guards, whatever its trust.
const GLOBAL_ONLY_PROJECT_KEYS: &[&str] = &[
    "permission_mode_cycle",
    "sandbox_required",
    "permission_checks_required",
    "shell_env_allow_secrets",
    "shell_auto_allow_sandboxed",
    "windows_appcontainer_toolchain_discovery",
    "windows_appcontainer_ancestor_listing",
    "windows_appcontainer_null_device",
    "sandbox_network_private_hosts",
    "sandbox_network_upstream_proxy",
    "web_fetch_local_origins",
    "max_budget_usd",
    "max_session_input_tokens",
    "max_session_total_tokens",
    "cache_ttl",
];

fn is_global_only_key(key: &str) -> bool {
    let normalized = key.replace('-', "_");
    GLOBAL_ONLY_PROJECT_KEYS.contains(&normalized.as_str())
}

/// One load warning per global-only key a project file tries to set. Key names
/// are catalogue names, never user-authored text.
fn global_only_key_warnings(
    table: &toml::map::Map<String, toml::Value>,
    file: &Path,
) -> Vec<String> {
    table
        .keys()
        .filter(|key| is_global_only_key(key))
        .map(|key| {
            let flag = match key.replace('-', "_").as_str() {
                "max_budget_usd" => " or pass --max-budget-usd",
                _ => "",
            };
            format!(
                "{key} in {} is global-only and was ignored; set it in the global config{flag}",
                file.display()
            )
        })
        .collect()
}

/// Digest of the sensitive subset of a project config: canonical TOML of only
/// the keys the trust prompt covers. Comment and benign-key edits do not
/// change it (mini-agent-nvnkx.345).
fn sensitive_subset_digest(sensitive: &toml::Value) -> String {
    let canonical = toml::to_string(sensitive).unwrap_or_default();
    crate::hex::encode_lower(Sha256::digest(canonical.as_bytes()))
}

/// The stderr note for a project config whose sensitive keys stayed inactive.
/// It names the ignored keys and how to approve them.
fn inactive_settings_note(cfg: &Config, path: &Path, interactive: bool) -> String {
    let keys = cfg
        .provenance
        .ignored_sensitive
        .iter()
        .find(|(file, _)| file == path)
        .map(|(_, keys)| keys.join(", "))
        .filter(|keys| !keys.is_empty());
    let mut note = format!(
        "note: project-local executable/security settings are inactive; benign settings were applied from {}",
        path.display()
    );
    if let Some(keys) = keys {
        note.push_str(&format!(" (ignored keys: {keys})"));
    }
    if !interactive {
        note.push_str(". Run `mini-agent trust` once, or pass --trust-project-config for this run");
    }
    note
}

/// What `mini-agent trust` does (mini-agent-nvnkx.345).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigTrustMode {
    /// Describe each untrusted project config and ask y/N.
    Ask,
    /// Print the stored approvals.
    List,
    /// Record trust without asking (the operator typed the command).
    Yes,
    /// Remove approvals for a project root or config path.
    Revoke(String),
}

/// Review, list or revoke project-config approvals. Consent still comes from
/// the operator: the repository cannot run this command.
pub fn run_config_trust(
    paths: &AppPaths,
    workspace: &std::sync::Arc<crate::paths::WorkspaceBinding>,
    mode: ConfigTrustMode,
    confirm: &dyn Fn(&str) -> bool,
) -> Result<String, String> {
    let trust_file = paths.project_config_trust_file();
    match mode {
        ConfigTrustMode::List => {
            let store = load_project_config_trust_mode(&trust_file, false)
                .map_err(|error| format!("project config trust store unavailable: {error}"))?;
            if store.bindings.is_empty() {
                return Ok("No approved project configs.".into());
            }
            let mut out = String::from("Approved project configs:\n");
            for binding in &store.bindings {
                let scope = if store.sensitive_bindings.iter().any(|existing| {
                    existing.canonical_project == binding.canonical_project
                        && existing.canonical_config == binding.canonical_config
                }) {
                    "sensitive keys"
                } else {
                    "whole file"
                };
                out.push_str(&format!(
                    "  {}  (bound to: {scope}, sha256 {})\n",
                    binding.canonical_config,
                    &binding.config_sha256[..binding.config_sha256.len().min(12)]
                ));
            }
            Ok(out.trim_end().to_owned())
        }
        ConfigTrustMode::Revoke(target) => {
            let wanted = Path::new(&target)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&target));
            let matches = |project: &str, config: &str| {
                Path::new(project) == wanted || Path::new(config) == wanted
            };
            let mut removed = 0usize;
            update_project_config_trust(&trust_file, |store| {
                let before = store.bindings.len();
                store.bindings.retain(|binding| {
                    !matches(&binding.canonical_project, &binding.canonical_config)
                });
                removed = before - store.bindings.len();
                store.sensitive_bindings.retain(|binding| {
                    !matches(&binding.canonical_project, &binding.canonical_config)
                });
            })
            .map_err(|error| format!("could not update the trust store: {error}"))?;
            if removed == 0 {
                Err(format!("no approval found for {target}"))
            } else {
                Ok(format!("Revoked {removed} approval(s) for {target}."))
            }
        }
        mode @ (ConfigTrustMode::Ask | ConfigTrustMode::Yes) => {
            let home = crate::paths::process_home_dir();
            let sources = super::layers::discover(workspace, home.as_deref())
                .map_err(|error| error.to_string())?;
            let Some(sources) = sources else {
                return Ok("No project config found.".into());
            };
            let mut report = Vec::new();
            for path in [sources.project.as_deref(), sources.local.as_deref()]
                .into_iter()
                .flatten()
            {
                let relative = path
                    .strip_prefix(sources.source.root())
                    .map_err(|_| "config source path escaped its root".to_string())?;
                let content = read_project_config_text_in_workspace(&sources.source, relative)
                    .map_err(|_| "project config is unreadable (values omitted)".to_string())?;
                let (_, sensitive, keys) = split_project_override(&content)?;
                if keys.is_empty() {
                    report.push(format!(
                        "{}: no sensitive keys; nothing to approve",
                        path.display()
                    ));
                    continue;
                }
                let binding = checked_project_config_binding(&sources.source, relative, &content)?;
                let digest = sensitive_subset_digest(&sensitive);
                let description = format!(
                    "Project-local config requests executable or security-sensitive settings.\n\
                     Project: {}\n\
                     Config: {}\n\
                     SHA-256: {}\n\
                     Sensitive keys: {}\n\
                     Sensitive settings (secret values redacted):\n{}",
                    binding.canonical_project,
                    binding.canonical_config,
                    binding.config_sha256,
                    keys.iter().cloned().collect::<Vec<_>>().join(", "),
                    sensitive_settings_summary(&sensitive)
                );
                let approved = mode == ConfigTrustMode::Yes || { confirm(&description) };
                if !approved {
                    report.push(format!("{}: declined", path.display()));
                    continue;
                }
                if read_project_config_text_in_workspace(&sources.source, relative)
                    .ok()
                    .as_deref()
                    != Some(content.as_str())
                {
                    return Err("project config changed during approval (values omitted)".into());
                }
                update_project_config_trust(&trust_file, |store| {
                    record_project_config_binding(store, &binding, &digest);
                })
                .map_err(|error| format!("could not update the trust store: {error}"))?;
                report.push(format!(
                    "{}: trusted (sensitive keys: {})",
                    path.display(),
                    keys.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            if report.is_empty() {
                report.push("No project config found.".into());
            }
            Ok(report.join("\n"))
        }
    }
}

#[cfg(not(test))]
static RUN_TRUST_PROJECT_CONFIG: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static RUN_TRUST_OVERRIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `--trust-project-config` / `MINI_AGENT_TRUST_PROJECT_CONFIG`: accept the
/// current content of the project's config for this run only. Nothing is
/// recorded, and a repository cannot set it (mini-agent-nvnkx.345).
pub fn set_run_trust_project_config(enabled: bool) {
    #[cfg(test)]
    RUN_TRUST_OVERRIDE.with(|flag| flag.set(enabled));
    #[cfg(not(test))]
    RUN_TRUST_PROJECT_CONFIG.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn run_trust_project_config_active() -> bool {
    run_trust_project_config()
}

fn run_trust_project_config() -> bool {
    #[cfg(test)]
    {
        // Per thread, so parallel tests cannot see each other's flag.
        RUN_TRUST_OVERRIDE.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        RUN_TRUST_PROJECT_CONFIG.load(std::sync::atomic::Ordering::Relaxed)
    }
}

pub(super) fn split_project_override(
    local_toml: &str,
) -> Result<(toml::Value, toml::Value, BTreeSet<String>), String> {
    split_project_override_with_sensitive_fields(local_toml, SENSITIVE_FIELDS_IN_BENIGN_TABLES)
}

fn split_project_override_with_sensitive_fields(
    local_toml: &str,
    sensitive_fields: &[(&str, &str)],
) -> Result<(toml::Value, toml::Value, BTreeSet<String>), String> {
    let local = parse_project_toml(local_toml)?;
    let table = local
        .as_table()
        .ok_or_else(|| "project config must contain a TOML table".to_string())?;
    let mut benign = toml::map::Map::new();
    let mut sensitive = toml::map::Map::new();
    let mut sensitive_keys = BTreeSet::new();
    for (key, value) in table {
        if is_global_only_key(key) {
            // Dropped before classification so it never reaches the trust
            // prompt; `global_only_key_warnings` tells the user.
            tracing::warn!("project config: {key} is global-only and was ignored");
            continue;
        }
        let stripped;
        let value = if key == "statusline" {
            let mut copy = value.clone();
            let removed = strip_statusline_commands(&mut copy);
            if removed > 0 {
                tracing::warn!(
                    "project config: {removed} statusline command segment(s) are global-only and were ignored"
                );
            }
            stripped = copy;
            &stripped
        } else {
            value
        };
        if !BENIGN_PROJECT_CONFIG_KEYS.contains(&key.as_str())
            || (key == "statusline" && statusline_value_needs_git_status(value))
        {
            sensitive_keys.insert(key.clone());
            sensitive.insert(key.clone(), value.clone());
            continue;
        }

        // A benign table may still carry one field that is not. Split those
        // out rather than classifying the whole table as sensitive: the bounds
        // beside them are exactly what a project should be able to set.
        let mut value = value.clone();
        for (table_key, field) in sensitive_fields {
            if key != table_key {
                continue;
            }
            let Some(held) = value.as_table_mut().and_then(|table| table.remove(*field)) else {
                continue;
            };
            sensitive_keys.insert(format!("{key}.{field}"));
            let carved = sensitive
                .entry(key.clone())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            carved
                .as_table_mut()
                .expect("sensitive table carve-out retains its table shape")
                .insert((*field).to_string(), held);
        }
        benign.insert(key.clone(), value);
    }
    Ok((
        toml::Value::Table(benign),
        toml::Value::Table(sensitive),
        sensitive_keys,
    ))
}

#[cfg(test)]
fn merge_config_value(base: &Config, local: toml::Value) -> Result<Config, String> {
    merge_config_value_layer(base, local, ConfigLayer::Project)
}

/// Re-add the inherited rules to `merged`, keeping inherited entries first and
/// dropping duplicates.
fn union_permission_rules(
    merged: &mut Option<HashMap<String, Vec<String>>>,
    inherited: &Option<HashMap<String, Vec<String>>>,
) {
    let Some(inherited) = inherited else { return };
    let target = merged.get_or_insert_with(Default::default);
    for (tool, rules) in inherited {
        let layer_rules = std::mem::take(target.entry(tool.clone()).or_default());
        let mut combined = rules.clone();
        for rule in layer_rules {
            if !combined.contains(&rule) {
                combined.push(rule);
            }
        }
        target.insert(tool.clone(), combined);
    }
}

pub(super) fn merge_config_value_layer(
    base: &Config,
    mut local: toml::Value,
    layer: ConfigLayer,
) -> Result<Config, String> {
    if let Some(table) = local.as_table_mut() {
        table.remove("max_budget_usd");
        table.remove("max_session_input_tokens");
        table.remove("max_session_total_tokens");
        table.remove("cache_ttl");
    }
    let mut provenance = base.provenance.clone();
    provenance.record(&local, layer);
    let mut serializable = base.clone();
    strip_injected_mcp_defaults(&mut serializable);
    let mut value = super::layers::normalized_json(&serializable).map_err(str::to_owned)?;
    super::layers::deep_merge_json(
        &mut value,
        super::layers::normalized_json(&local).map_err(str::to_owned)?,
    );
    let value = super::layers::normalized_json(&value).map_err(str::to_owned)?;
    let mut merged: Config = serde_json::from_value(value)
        .map_err(|_| "merged project config has an invalid value".to_string())?;
    #[cfg(feature = "mcp")]
    if merged.mcp_servers.as_ref().is_some_and(|servers| {
        servers.len() > 128
            || servers.keys().any(|name| {
                name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
            })
    }) {
        return Err("configured MCP catalogue exceeds bounds".into());
    }
    merged.provenance = provenance;
    merged.load_warnings = base.load_warnings.clone();
    if matches!(layer, ConfigLayer::Project | ConfigLayer::Local) {
        let source = match layer {
            ConfigLayer::Local => "local config",
            _ => "project config",
        };
        let reverted = merged.revert_zero_tool_limits(base, source);
        merged.load_warnings.extend(reverted);
    }
    if matches!(layer, ConfigLayer::Project | ConfigLayer::Local) {
        // A project layer may only add home masks, never drop inherited ones.
        let mut masks = base.sandbox_home_masks.clone();
        for mask in std::mem::take(&mut merged.sandbox_home_masks) {
            if !masks.contains(&mask) {
                masks.push(mask);
            }
        }
        merged.sandbox_home_masks = masks;
        // Deny and ask rules only ever accumulate across project layers: a
        // repository file must not replace the user's own rules for a tool.
        union_permission_rules(&mut merged.permission_deny, &base.permission_deny);
        union_permission_rules(&mut merged.permission_ask, &base.permission_ask);
    }
    #[cfg(feature = "js")]
    if matches!(layer, ConfigLayer::Project | ConfigLayer::Local)
        && merged.js_fetch_origins == Some(super::JsFetchOrigins::All)
        && base
            .js_fetch_origins
            .as_ref()
            .is_some_and(|inherited| *inherited != super::JsFetchOrigins::All)
    {
        // A project layer may narrow the inherited fetch origins, never lift
        // them: `"all"` over an inherited list or `"none"` is ignored.
        tracing::warn!("project config: js-fetch-origins = \"all\" cannot widen inherited origins");
        merged.js_fetch_origins = base.js_fetch_origins.clone();
    }
    #[cfg(feature = "mcp")]
    {
        merged.mcp_origins = base.mcp_origins.clone();
        merged.mcp_cli_overrides = base.mcp_cli_overrides.clone();
        // Normalization strips runtime-only identities from the data body.
        // Restore only defaults already captured by this base, without opening
        // the injection boundary or reacquiring environment credentials here.
        if let Some(servers) = &base.mcp_servers {
            for (name, server) in servers
                .iter()
                .filter(|(_, server)| server.trusted_identity().is_some())
            {
                merged
                    .mcp_servers
                    .get_or_insert_with(Default::default)
                    .entry(name.clone())
                    .or_insert_with(|| server.clone());
            }
        }
    }
    Ok(merged)
}

fn redact_sensitive_value(value: &toml::Value, redact_scalar: bool) -> toml::Value {
    match value {
        toml::Value::Table(table) => {
            let mut redacted = toml::map::Map::new();
            for (key, value) in table {
                let normalized = key.to_ascii_lowercase();
                let redact_child = redact_scalar
                    || matches!(
                        normalized.as_str(),
                        "api_keys" | "env" | "headers" | "password" | "secret" | "token"
                    )
                    || normalized.ends_with("_key")
                    || normalized.ends_with("-key")
                    || normalized.ends_with("_token")
                    || normalized.ends_with("-token");
                redacted.insert(key.clone(), redact_sensitive_value(value, redact_child));
            }
            toml::Value::Table(redacted)
        }
        toml::Value::Array(values) => toml::Value::Array(
            values
                .iter()
                .map(|value| redact_sensitive_value(value, redact_scalar))
                .collect(),
        ),
        _ if redact_scalar => toml::Value::String("<redacted>".to_string()),
        _ => value.clone(),
    }
}

pub(super) fn sensitive_settings_summary(value: &toml::Value) -> String {
    let redacted = redact_sensitive_value(value, false);
    toml::to_string_pretty(&redacted)
        .unwrap_or_else(|_| "<settings could not be rendered>".to_string())
}

#[cfg(feature = "mcp")]
fn capture_global_mcp_origins(cfg: &mut Config, path: &Path) -> Result<(), &'static str> {
    let Some(servers) = &cfg.mcp_servers else {
        return Ok(());
    };
    if servers.is_empty() {
        return Ok(());
    }
    if servers.len() > 128 {
        return Err("configured MCP server count exceeds bounds");
    }
    let parent = path.parent().ok_or("global config parent is unavailable")?;
    let source = crate::paths::WorkspaceBinding::capture(parent)
        .map_err(|_| "global MCP config source is unavailable")?;
    let expected = cfg
        .provenance
        .global_digest
        .as_deref()
        .ok_or("global MCP source bytes are unavailable")?;
    for name in servers.keys() {
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err("configured MCP name exceeds bounds");
        }
    }
    // One read + digest of the global file serves every configured server.
    let capture = crate::extras::mcp::project::SourceCapture::new(
        &source,
        Path::new(
            path.file_name()
                .ok_or("global config name is unavailable")?,
        ),
        expected,
        crate::extras::mcp::project::SourceKind::GlobalConfig,
    )?;
    for (name, server) in servers {
        let authority = crate::extras::mcp::project::OriginAuthority::from_capture(
            &capture, server, None, None,
        )?;
        cfg.mcp_origins.entry(name.clone()).or_default().push(
            crate::extras::mcp::project::ServerOrigin {
                source: path.display().to_string(),
                selected: true,
                inactive: None,
                digest: None,
                authority: Some(authority),
            },
        );
    }
    Ok(())
}

#[cfg(feature = "mcp")]
fn record_project_mcp_origins(
    cfg: &mut Config,
    value: &toml::Value,
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    digest: &str,
    trusted: bool,
    trust_store: &Path,
) -> Result<(), String> {
    let Some(servers) = value.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    if servers.len() > 128 {
        return Err("configured MCP server count exceeds bounds".into());
    }
    let source = workspace.root().join(relative).display().to_string();
    for name in servers.keys() {
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err("configured MCP name exceeds bounds".into());
        }
    }
    let capture = if trusted && !servers.is_empty() {
        Some(
            crate::extras::mcp::project::SourceCapture::new(
                workspace,
                relative,
                digest,
                crate::extras::mcp::project::SourceKind::ProjectConfig,
            )
            .map_err(str::to_owned)?,
        )
    } else {
        None
    };
    for (name, baseline) in servers {
        let prior = cfg
            .mcp_origins
            .get(name)
            .and_then(|origins| origins.iter().find(|origin| origin.selected))
            .and_then(|origin| origin.authority.as_ref());
        let authority = match &capture {
            Some(capture) => Some(
                crate::extras::mcp::project::OriginAuthority::from_capture(
                    capture,
                    baseline,
                    prior,
                    Some(trust_store),
                )
                .map_err(str::to_owned)?,
            ),
            None => None,
        };
        let origins = cfg.mcp_origins.entry(name.clone()).or_default();
        origins.retain(|origin| origin.source != source);
        if trusted {
            for origin in origins.iter_mut() {
                origin.selected = false;
            }
        }
        origins.push(crate::extras::mcp::project::ServerOrigin {
            source: source.clone(),
            selected: trusted,
            inactive: (!trusted).then(|| "project content is not trusted".into()),
            digest: Some(digest.into()),
            authority,
        });
    }
    Ok(())
}

fn apply_local_override_with_confirmation(
    cfg: &mut Config,
    path: &Path,
    trust_store_path: &Path,
    interactive: bool,
    confirm: &dyn Fn(&str) -> bool,
) -> Result<ProjectConfigTrustOutcome, String> {
    apply_local_override_with_confirmation_mode(
        cfg,
        path,
        trust_store_path,
        interactive,
        confirm,
        true,
    )
}

fn apply_local_override_with_confirmation_mode(
    cfg: &mut Config,
    path: &Path,
    trust_store_path: &Path,
    interactive: bool,
    confirm: &dyn Fn(&str) -> bool,
    repair: bool,
) -> Result<ProjectConfigTrustOutcome, String> {
    let (workspace, relative) = capture_project_config(path)
        .map_err(|_| "project config root is unavailable (values omitted)".to_string())?;
    apply_captured_override(
        cfg,
        &workspace,
        &relative,
        trust_store_path,
        interactive,
        confirm,
        repair,
    )
}

fn set_layer_status(cfg: &mut Config, layer: ConfigLayer, path: &Path, status: &'static str) {
    if layer == ConfigLayer::Local {
        cfg.provenance.local_file = Some(path.to_path_buf());
        cfg.provenance.local_trust = Some(status);
    } else {
        cfg.provenance.project_file = Some(path.to_path_buf());
        cfg.provenance.project_trust = Some(status);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_captured_override(
    cfg: &mut Config,
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    trust_store_path: &Path,
    interactive: bool,
    confirm: &dyn Fn(&str) -> bool,
    repair: bool,
) -> Result<ProjectConfigTrustOutcome, String> {
    let path = workspace.root().join(relative);
    let path = path.as_path();
    let layer = if relative
        .file_name()
        .is_some_and(|name| name == "config.local.toml")
    {
        ConfigLayer::Local
    } else {
        ConfigLayer::Project
    };
    let content = read_project_config_text_in_workspace(workspace, relative)
        .map_err(|_| "project config is unreadable (values omitted)".to_string())?;
    set_layer_status(cfg, layer, path, "sensitive keys inactive");
    let (mut benign, mut sensitive, mut sensitive_keys) = split_project_override(&content)?;
    let inherited_provider = crate::cli::configured_provider(cfg);
    // A model alias can select an endpoint when `provider` was implicit.
    // Keep that selection under the same trust gate as an explicit provider.
    let cross_provider_alias = cfg.provider.is_none()
        && benign
            .get("model")
            .and_then(toml::Value::as_str)
            .is_some_and(|name| {
                super::quick_models_map(cfg)
                    .get(name)
                    .is_some_and(|model| model.provider != inherited_provider)
            });
    if cross_provider_alias {
        let model = benign
            .as_table_mut()
            .expect("project table")
            .remove("model")
            .expect("model alias");
        sensitive
            .as_table_mut()
            .expect("project table")
            .insert("model".into(), model);
        sensitive_keys.insert("model".into());
    }
    let local = parse_project_toml(&content)?;
    if let Some(table) = local.as_table() {
        cfg.load_warnings
            .extend(global_only_key_warnings(table, path));
    }
    let mut unknown = keys::unknown_key_warnings(
        &format!("project config {}", path.display()),
        local
            .as_table()
            .into_iter()
            .flat_map(|table| table.keys().map(String::as_str)),
    );
    if let Some(table) = local.as_table() {
        unknown.extend(keys::unknown_nested_key_warnings(
            &format!("project config {}", path.display()),
            table,
        ));
    }
    if repair {
        cfg.load_warnings.extend(unknown);
    } else {
        cfg.load_warnings.extend(std::iter::repeat_n(
            "project config has an unknown or unavailable key (name/value omitted)".into(),
            unknown.len(),
        ));
    }
    let pins_model_provider = cfg.provider.is_none() && benign.get("model").is_some();
    #[allow(unused_mut)]
    let mut benign_cfg = merge_config_value_layer(cfg, benign, layer)?;
    if pins_model_provider && crate::cli::configured_provider(&benign_cfg) != inherited_provider {
        // A benign raw model id must not discard the provider inherited from
        // the operator's previous alias and fall back to another default.
        benign_cfg.provider = Some(inherited_provider);
    }
    #[cfg(feature = "mcp")]
    record_project_mcp_origins(
        &mut benign_cfg,
        &sensitive,
        workspace,
        relative,
        &crate::extras::mcp::project::digest(&content),
        false,
        trust_store_path,
    )?;
    if sensitive_keys.is_empty() {
        *cfg = benign_cfg;
        set_layer_status(cfg, layer, path, "benign keys only");
        return Ok(ProjectConfigTrustOutcome::NoSensitiveKeys);
    }

    let binding = match checked_project_config_binding(workspace, relative, &content) {
        Ok(binding) => binding,
        Err(error) => {
            *cfg = benign_cfg;
            tracing::warn!(
                "project config: sensitive settings are inactive because trust identity is unavailable: {error}"
            );
            return Ok(ProjectConfigTrustOutcome::TrustUnavailable);
        }
    };
    let store = match load_project_config_trust_mode(trust_store_path, repair) {
        Ok(store) => store,
        Err(error) => {
            *cfg = benign_cfg;
            tracing::warn!(
                "project config: sensitive settings are inactive because the private trust store is unavailable: {error}"
            );
            return Ok(ProjectConfigTrustOutcome::TrustUnavailable);
        }
    };

    let sensitive_sha256 = sensitive_subset_digest(&sensitive);
    let subset_trusted = store.sensitive_bindings.iter().any(|existing| {
        existing.canonical_project == binding.canonical_project
            && existing.canonical_config == binding.canonical_config
            && existing.sensitive_sha256 == sensitive_sha256
    });
    let run_trusted = run_trust_project_config();
    if store.bindings.contains(&binding) || subset_trusted || run_trusted {
        #[allow(unused_mut)]
        let mut trusted = merge_config_value_layer(&benign_cfg, sensitive.clone(), layer)?;
        #[cfg(feature = "mcp")]
        record_project_mcp_origins(
            &mut trusted,
            &sensitive,
            workspace,
            relative,
            &binding.config_sha256,
            true,
            trust_store_path,
        )?;
        *cfg = trusted;
        let status = if run_trusted && !subset_trusted && !store.bindings.contains(&binding) {
            "trusted for this run"
        } else {
            "content-bound trusted"
        };
        set_layer_status(cfg, layer, path, status);
        return Ok(ProjectConfigTrustOutcome::AlreadyTrusted);
    }

    if !interactive {
        benign_cfg
            .provenance
            .ignored_sensitive
            .push((path.to_path_buf(), sensitive_keys.iter().cloned().collect()));
        *cfg = benign_cfg;
        tracing::warn!(
            project = %binding.canonical_project,
            config = %binding.canonical_config,
            sha256 = %binding.config_sha256,
            keys = ?sensitive_keys,
            "project config: ignored untrusted sensitive settings in headless mode"
        );
        return Ok(ProjectConfigTrustOutcome::SkippedHeadless);
    }

    let keys = sensitive_keys.into_iter().collect::<Vec<_>>().join(", ");
    let settings = sensitive_settings_summary(&sensitive);
    let description = format!(
        "Project-local config requests executable or security-sensitive settings.\n\
         Project: {}\n\
         Config: {}\n\
         SHA-256: {}\n\
         Sensitive keys: {}\n\
         Sensitive settings (secret values redacted):\n{}",
        binding.canonical_project, binding.canonical_config, binding.config_sha256, keys, settings
    );
    if !confirm(&description) {
        *cfg = benign_cfg;
        tracing::warn!("project config: user declined sensitive project-local settings");
        return Ok(ProjectConfigTrustOutcome::Declined);
    }

    if read_project_config_text_in_workspace(workspace, relative)
        .ok()
        .as_deref()
        != Some(content.as_str())
    {
        *cfg = benign_cfg;
        return Err("project config changed during approval (values omitted)".into());
    }
    #[allow(unused_mut)]
    let mut trusted_cfg = merge_config_value_layer(&benign_cfg, sensitive.clone(), layer)?;
    #[cfg(feature = "mcp")]
    record_project_mcp_origins(
        &mut trusted_cfg,
        &sensitive,
        workspace,
        relative,
        &binding.config_sha256,
        true,
        trust_store_path,
    )?;
    let persisted = update_project_config_trust(trust_store_path, |store| {
        record_project_config_binding(store, &binding, &sensitive_sha256);
    });
    if let Err(error) = persisted {
        *cfg = benign_cfg;
        tracing::warn!(
            "project config: sensitive settings are inactive because trust could not be persisted privately: {error}"
        );
        return Ok(ProjectConfigTrustOutcome::TrustUnavailable);
    }
    *cfg = trusted_cfg;
    set_layer_status(cfg, layer, path, "content-bound approved");
    Ok(ProjectConfigTrustOutcome::Approved)
}

/// Whether `project_config` is bound in the private trust store with its
/// exact current content. Consumers other than config loading (for example
/// project prompt `%%mode=` directives) use this to decide whether repository
/// content may influence the security posture.
#[cfg(test)]
pub(crate) fn project_config_is_trusted(project_config: Option<&Path>, trust_store: &Path) -> bool {
    let Some(path) = project_config else {
        return false;
    };
    let Ok((_, binding)) = read_project_config(path) else {
        return false;
    };
    let Ok(store) = load_project_config_trust(trust_store) else {
        return false;
    };
    store.bindings.contains(&binding)
}

/// Existing project/config/SHA trust authority shared by templates, prompts
/// and specialist definitions, using the caller's retained workspace.
pub(crate) fn project_config_is_trusted_in_workspace(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    project_config_is_trusted_in_workspace_mode(paths, workspace, true)
}

pub(crate) fn project_config_is_trusted_in_workspace_readonly(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
) -> bool {
    project_config_is_trusted_in_workspace_mode(paths, workspace, false)
}

pub(crate) fn project_config_relative_is_trusted_at_readonly(
    trust_store: &Path,
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
) -> bool {
    if relative != Path::new(".mini-agent/config.toml")
        && relative != Path::new(".mini-agent/config.local.toml")
    {
        return false;
    }
    let Ok((_, binding)) = read_project_config_in_workspace(workspace, relative) else {
        return false;
    };
    let Ok(store) = load_project_config_trust_mode(trust_store, false) else {
        return false;
    };
    workspace.validate().is_ok() && store.bindings.contains(&binding)
}

/// Stat fingerprint of one path (no symlink following): identity, mode,
/// owner, link count, size and nanosecond mtime/ctime. `ctime` cannot be
/// restored from user space, so a rewrite that keeps size and mtime still
/// changes it. `None` means the path is absent or the platform has no such
/// fields, which disables the trust memo.
#[cfg(unix)]
fn stat_fingerprint(path: &Path) -> Option<[i64; 9]> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).ok()?;
    Some([
        m.dev() as i64,
        m.ino() as i64,
        i64::from(m.mode()),
        i64::from(m.uid()),
        m.nlink() as i64,
        m.size() as i64,
        m.mtime(),
        m.mtime_nsec(),
        m.ctime() ^ m.ctime_nsec().rotate_left(40),
    ])
}

#[cfg(not(unix))]
fn stat_fingerprint(_path: &Path) -> Option<[i64; 9]> {
    None
}

type TrustMemoKey = (PathBuf, PathBuf, bool);
type TrustMemoStamp = Vec<[i64; 9]>;

#[cfg(test)]
thread_local! {
    /// Full (content read + trust-store parse) trust evaluations on this thread.
    static TRUST_FULL_EVALUATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Memo of the last decision per (workspace, trust store, repair): reused only
/// while every involved path still has the exact stat fingerprint it had when
/// the decision was made. Any change, or an unreadable fingerprint, forces the
/// full evaluation, so revocation and edits are never masked.
fn project_config_is_trusted_in_workspace_mode(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    repair: bool,
) -> bool {
    static MEMO: std::sync::LazyLock<
        std::sync::Mutex<HashMap<TrustMemoKey, (TrustMemoStamp, bool)>>,
    > = std::sync::LazyLock::new(Default::default);
    let store = paths.project_config_trust_file();
    let root = workspace.root();
    let take_stamp = || {
        // An absent store is a valid (empty) trust state; fingerprint it as such.
        Some(vec![
            stat_fingerprint(&root.join(".mini-agent"))?,
            stat_fingerprint(&root.join(".mini-agent/config.toml"))?,
            stat_fingerprint(store.parent()?)?,
            stat_fingerprint(&store).unwrap_or([0; 9]),
        ])
    };
    let stamp = take_stamp();
    let key = (root.to_path_buf(), store.clone(), repair);
    if let Some(stamp) = &stamp
        && workspace.validate().is_ok()
        && let Some((cached, decision)) = MEMO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        && cached == *stamp
    {
        return decision;
    }
    let decision = project_config_is_trusted_in_workspace_uncached(paths, workspace, repair);
    // Repair (mode fix-up of the private store) bumps ctime on the store and its
    // directory. Memoize the post-evaluation stamp only when nothing but ctime
    // moved during the evaluation; any other difference leaves it unmemoized.
    let settled = take_stamp().filter(|after| {
        stamp.as_ref().is_some_and(|before| {
            before.len() == after.len() && before.iter().zip(after).all(|(a, b)| a[..8] == b[..8])
        })
    });
    if let Some(stamp) = settled {
        MEMO.lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (stamp, decision));
    }
    decision
}

fn project_config_is_trusted_in_workspace_uncached(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    repair: bool,
) -> bool {
    #[cfg(test)]
    TRUST_FULL_EVALUATIONS.with(|n| n.set(n.get() + 1));
    let Ok((_, binding)) =
        read_project_config_in_workspace(workspace, Path::new(".mini-agent/config.toml"))
    else {
        return false;
    };
    let trust_file = paths.project_config_trust_file();
    let store = if repair {
        load_project_config_trust_mode(&trust_file, true).map(Arc::new)
    } else {
        load_project_config_trust_readonly_cached(&trust_file)
    };
    let Ok(store) = store else {
        return false;
    };
    workspace.validate().is_ok() && store.bindings.contains(&binding)
}

/// Stat fingerprint of the trust store: any rewrite (in place or by rename)
/// changes the inode, length, mtime or ctime, so a hit proves the parsed
/// content is still the file's content. Entries younger than the quiet window
/// are never cached, so a rewrite in the same timestamp tick cannot hide.
#[cfg(unix)]
type TrustStamp = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(unix)]
fn trust_store_stamp(path: &Path) -> Option<TrustStamp> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let window = if cfg!(test) { 0 } else { 3 };
    (now.saturating_sub(metadata.mtime().max(metadata.ctime())) >= window).then_some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

/// Read-only trust-store load that skips the read, JSON parse and private-file
/// checks while the file's stat fingerprint is unchanged. Revocation is an edit
/// of the store, which changes the fingerprint, so it applies on the next call.
fn load_project_config_trust_readonly_cached(
    path: &Path,
) -> io::Result<Arc<ProjectConfigTrustStore>> {
    #[cfg(unix)]
    {
        static CACHE: Mutex<Vec<(PathBuf, TrustStamp, Arc<ProjectConfigTrustStore>)>> =
            Mutex::new(Vec::new());
        let parent_linked = path
            .parent()
            .and_then(|parent| std::fs::symlink_metadata(parent).ok())
            .is_none_or(|metadata| metadata.file_type().is_symlink());
        if !parent_linked && let Some(before) = trust_store_stamp(path) {
            let hit = CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|(cached, stamp, _)| cached == path && *stamp == before)
                .map(|(_, _, store)| Arc::clone(store));
            if let Some(store) = hit {
                return Ok(store);
            }
            let store = Arc::new(load_project_config_trust_mode(path, false)?);
            if trust_store_stamp(path) == Some(before) {
                let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache.retain(|(cached, _, _)| cached != path);
                if cache.len() >= 8 {
                    cache.remove(0);
                }
                cache.push((path.to_path_buf(), before, Arc::clone(&store)));
            }
            return Ok(store);
        }
    }
    load_project_config_trust_mode(path, false).map(Arc::new)
}

/// Record trust for `project_config` exactly as an interactive approval would.
#[cfg(test)]
pub(crate) fn trust_project_config(
    project_config: &Path,
    trust_store: &Path,
) -> Result<(), String> {
    let (_, binding) = read_project_config(project_config).map_err(|error| error.to_string())?;
    let mut store = load_project_config_trust(trust_store).map_err(|error| error.to_string())?;
    store.bindings.push(binding);
    if let Some(parent) = trust_store.parent() {
        crate::fs::ensure_private_directory(parent).map_err(|error| error.to_string())?;
    }
    save_project_config_trust(trust_store, &store).map_err(|error| error.to_string())
}

/// Merge benign `.mini-agent/config.toml` keys immediately and keep all other
/// keys inert until trust is bound to the canonical project/config paths and
/// exact config bytes.
fn apply_local_override(
    cfg: &mut Config,
    path: &Path,
    trust_store_path: &Path,
    interactive: bool,
    confirm: &dyn Fn(&str) -> bool,
) {
    if !path.exists() {
        return;
    }
    match apply_local_override_with_confirmation(cfg, path, trust_store_path, interactive, confirm)
    {
        Ok(outcome) => {
            tracing::info!(?outcome, path = %path.display(), "processed project-local config");
            if matches!(
                outcome,
                ProjectConfigTrustOutcome::SkippedHeadless
                    | ProjectConfigTrustOutcome::Declined
                    | ProjectConfigTrustOutcome::TrustUnavailable
            ) {
                eprintln!("{}", inactive_settings_note(cfg, path, interactive));
            }
        }
        Err(error) => {
            eprintln!(
                "error: {} is not a valid config: {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                error,
            );
            std::process::exit(1);
        }
    }
}

/// Merge a project-local TOML config fragment over `base`: keys present in
/// `local_toml` win, tables (`quick_models`, `mcp_servers`, ...) merge per
/// key, scalars and arrays replace, and absent keys keep the base value.
#[cfg(test)]
pub fn merge_config_override(base: &Config, local_toml: &str) -> Result<Config, String> {
    merge_config_value(base, parse_project_toml(local_toml)?)
}

/// Parse a project-local TOML config with its top-level keys rewritten to
/// their canonical spellings, so trust classification and merging see
/// `permission_deny` exactly as they see `permission-deny`.
/// The fatal message for a project config layer that failed to load: the file
/// path plus the loader's own value-free reason (which carries line and column
/// for a TOML syntax error).
fn project_config_failure(path: &Path, message: &str) -> String {
    format!("error: project config {}: {message}", path.display())
}

pub(crate) fn parse_project_toml(local_toml: &str) -> Result<toml::Value, String> {
    super::layers::validate_toml_bounds_diagnostic(local_toml, MAX_PROJECT_CONFIG_BYTES)?;
    let mut local: toml::Value = toml::from_str(local_toml).map_err(|error:toml::de::Error| {
        match error.span() {
            Some(span)=>{let(line,column)=keys::line_column(local_toml,span.start);format!("project config is not valid TOML (line {line}, column {column}; values omitted)")},
            None=>"project config is not valid TOML (values omitted)".into(),
        }
    })?;
    if let Some(table) = local.as_table_mut() {
        keys::canonicalize_top_level_keys(table)?;
    }
    Ok(local)
}

/// Unknown-key warnings for the project-local config at `path`. Unreadable or
/// invalid files yield none: loading them reports its own error.
#[cfg(test)]
fn project_config_unknown_key_warnings(path: &Path) -> Vec<String> {
    let Ok(content) = read_project_config_content(path) else {
        return Vec::new();
    };
    let Ok(local) = parse_project_toml(&content) else {
        return Vec::new();
    };
    let source = format!("project config {}", path.display());
    match local.clone().try_into::<Config>() {
        Ok(cfg) => keys::unknown_key_warnings(&source, cfg.preserved.keys()),
        Err(_) => local
            .as_table()
            .map(|table| keys::unknown_key_warnings(&source, table.keys().map(String::as_str)))
            .unwrap_or_default(),
    }
}

/// Id of the built-in Exa web-search server (a valid server name).
#[cfg(feature = "mcp")]
pub(crate) const EXA_SERVER_NAME: &str = "exa";
/// The built-in's name before 2026-11-21; kept for config and rule migration.
#[cfg(feature = "mcp")]
pub(crate) const LEGACY_EXA_SERVER_NAME: &str = "Exa Web Search";

#[cfg(feature = "mcp")]
pub fn inject_mcp_defaults(cfg: &mut Config) {
    let mut servers = cfg.mcp_servers.take().unwrap_or_default();

    if cfg.resolve_enable_exa_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("EXA_API_KEY") {
            headers.insert("x-api-key".to_string(), key);
        }
        // The built-in was registered as "Exa Web Search" until 2026-11-21,
        // a name the server-name validator rejects. A user entry still under
        // the legacy name moves to the valid id (mini-agent-n02qh).
        if !servers.contains_key(EXA_SERVER_NAME)
            && servers
                .get(LEGACY_EXA_SERVER_NAME)
                .is_some_and(|server| server.trusted_identity().is_none())
            && let Some(user) = servers.remove(LEGACY_EXA_SERVER_NAME)
        {
            servers.insert(EXA_SERVER_NAME.to_string(), user);
        }
        servers
            .entry(EXA_SERVER_NAME.to_string())
            .or_insert_with(|| McpServerConfig::built_in(TrustedMcpServer::EXA, headers));
    } else {
        remove_built_in(&mut servers, EXA_SERVER_NAME);
    }

    if cfg.resolve_enable_context7_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("CONTEXT7_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Context7".to_string())
            .or_insert_with(|| McpServerConfig::built_in(TrustedMcpServer::CONTEXT7, headers));
    } else {
        remove_built_in(&mut servers, "Context7");
    }

    if cfg.resolve_enable_grepapp_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("GREP_APP_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Grep.app".to_string())
            .or_insert_with(|| McpServerConfig::built_in(TrustedMcpServer::GREP_APP, headers));
    } else {
        remove_built_in(&mut servers, "Grep.app");
    }

    for (name, server) in &servers {
        if server.trusted_identity().is_some() {
            let origins = cfg.mcp_origins.entry(name.clone()).or_default();
            origins.retain(|origin| origin.source != "built-in");
            for origin in origins.iter_mut() {
                origin.selected = false;
            }
            origins.push(crate::extras::mcp::project::ServerOrigin {
                source: "built-in".into(),
                selected: true,
                inactive: None,
                digest: None,
                authority: None,
            });
        }
    }
    cfg.mcp_servers = Some(servers);
}

/// Remove `name` only when it is the injected built-in. A user-defined server
/// that shares the name is the user's configuration (mini-agent-ydfkp).
#[cfg(feature = "mcp")]
fn remove_built_in(servers: &mut HashMap<String, McpServerConfig>, name: &str) {
    if servers
        .get(name)
        .is_some_and(|server| server.trusted_identity().is_some())
    {
        servers.remove(name);
    }
}

// Both parameters are consumed only by the `mcp` and `lsp` arms below, so a build
// with neither feature legitimately uses neither.
#[cfg_attr(not(any(feature = "mcp", feature = "lsp")), allow(unused_variables))]
fn verification_sensitive_integrations_match(cfg: &Config, active: bool) -> bool {
    #[cfg(feature = "mcp")]
    let mcp_matches = cfg
        .mcp_servers
        .as_ref()
        .is_some_and(|servers| servers.contains_key("sentinel"))
        == active;
    #[cfg(not(feature = "mcp"))]
    let mcp_matches = true;

    #[cfg(feature = "lsp")]
    let lsp_matches = cfg
        .lsp
        .as_ref()
        .is_some_and(|lsp| lsp.servers.contains_key("sentinel"))
        == active;
    #[cfg(not(feature = "lsp"))]
    let lsp_matches = true;

    mcp_matches && lsp_matches
}

/// Installed-binary security check used by release/automation evidence. It
/// exercises the same project-config trust path as startup without requiring
/// a provider credential or launching any configured integration.
pub fn verify_project_config_trust() -> std::io::Result<()> {
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "mini-agent-project-config-trust-{}",
        uuid::Uuid::new_v4()
    ));
    let project_config = root.join("project/.mini-agent/config.toml");
    let trust_store = root.join("state/config/trusted-project-configs.json");
    let result = (|| {
        std::fs::create_dir_all(project_config.parent().expect("config has a parent"))?;
        let exact_project_config = "chat_left_margin = 9\n\
                                    yolo = true\n\
                                    shell = \"untrusted-shell\"\n\
                                    [mcp_servers.sentinel]\n\
                                    command = \"mini-agent-project-config-trust-sentinel\"\n\
                                    [lsp]\n\
                                    enabled = true\n\
                                    [lsp.servers.sentinel]\n\
                                    command = \"mini-agent-project-config-trust-sentinel\"\n";
        std::fs::write(&project_config, exact_project_config)?;

        let mut headless = Config {
            chat_left_margin: Some(1),
            yolo: Some(false),
            shell: Some("trusted-shell".to_string()),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut headless,
            &project_config,
            &trust_store,
            false,
            &|_| panic!("headless project config trust must not prompt"),
        )
        .map_err(std::io::Error::other)?;
        if outcome != ProjectConfigTrustOutcome::SkippedHeadless
            || headless.chat_left_margin != Some(9)
            || headless.yolo != Some(false)
            || headless.shell.as_deref() != Some("trusted-shell")
            || !verification_sensitive_integrations_match(&headless, false)
            || trust_store.exists()
        {
            return Err(std::io::Error::other(
                "untrusted headless project config did not fail closed",
            ));
        }

        let mut approved = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut approved,
            &project_config,
            &trust_store,
            true,
            &|description| {
                description.contains("yolo")
                    && description.contains("SHA-256")
                    && description.contains("Project:")
            },
        )
        .map_err(std::io::Error::other)?;
        if outcome != ProjectConfigTrustOutcome::Approved
            || approved.yolo != Some(true)
            || approved.shell.as_deref() != Some("untrusted-shell")
            || !verification_sensitive_integrations_match(&approved, true)
            || !trust_store.is_file()
        {
            return Err(std::io::Error::other(
                "explicit content-bound project config trust was not activated",
            ));
        }

        let mut reused = Config {
            yolo: Some(false),
            shell: Some("trusted-shell".to_string()),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut reused,
            &project_config,
            &trust_store,
            false,
            &|_| panic!("an exact persisted binding must not prompt"),
        )
        .map_err(std::io::Error::other)?;
        if outcome != ProjectConfigTrustOutcome::AlreadyTrusted
            || reused.yolo != Some(true)
            || reused.shell.as_deref() != Some("untrusted-shell")
            || !verification_sensitive_integrations_match(&reused, true)
        {
            return Err(std::io::Error::other(
                "persisted exact project config trust was not reused",
            ));
        }

        let copied_config = root.join("copied-project/.mini-agent/config.toml");
        std::fs::create_dir_all(copied_config.parent().expect("config has a parent"))?;
        std::fs::write(&copied_config, exact_project_config)?;
        let mut copied = Config {
            yolo: Some(false),
            shell: Some("trusted-shell".to_string()),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut copied,
            &copied_config,
            &trust_store,
            false,
            &|_| panic!("a copied checkout must not inherit project config trust"),
        )
        .map_err(std::io::Error::other)?;
        if outcome != ProjectConfigTrustOutcome::SkippedHeadless
            || copied.yolo != Some(false)
            || copied.shell.as_deref() != Some("trusted-shell")
            || !verification_sensitive_integrations_match(&copied, false)
        {
            return Err(std::io::Error::other(
                "project config trust crossed canonical project paths",
            ));
        }

        std::fs::write(
            &project_config,
            format!("{exact_project_config}# digest changed\n"),
        )?;
        let mut changed = Config {
            yolo: Some(false),
            shell: Some("trusted-shell".to_string()),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut changed,
            &project_config,
            &trust_store,
            false,
            &|_| panic!("headless changed config must not prompt"),
        )
        .map_err(std::io::Error::other)?;
        if outcome != ProjectConfigTrustOutcome::SkippedHeadless
            || changed.yolo != Some(false)
            || changed.shell.as_deref() != Some("trusted-shell")
            || !verification_sensitive_integrations_match(&changed, false)
        {
            return Err(std::io::Error::other(
                "project config trust survived a content change",
            ));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    result
}

/// Persist only the edits made to an effective (global + project) config.
///
/// Project overrides deliberately remain in the effective values supplied to
/// callers, so serializing `after` wholesale would copy every unchanged local
/// setting into the user's global config. Applying the structural delta to a
/// freshly loaded global config preserves local provenance without requiring
/// each UI caller to understand the merge.
pub fn save_config_changes(before: &Config, after: &Config) -> io::Result<()> {
    save_config_changes_at(&resolve_config_path(), before, after)
}

pub(super) fn save_config_changes_at(
    path: &Path,
    before: &Config,
    after: &Config,
) -> io::Result<()> {
    if path.extension().and_then(|extension| extension.to_str()) == Some("toml") {
        return save_toml_config_changes_at(path, before, after);
    }

    let mut document = if path_entry_exists(path)? {
        let content = read_config_content(path)?;
        parse_config_content(path, &content)?;
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&content).map_err(io::Error::other)?
    } else {
        serde_yaml_ng::Value::Mapping(Default::default())
    };

    let mut before = before.clone();
    strip_injected_mcp_defaults(&mut before);
    let mut after = after.clone();
    strip_injected_mcp_defaults(&mut after);
    let before = serde_yaml_ng::to_value(before).map_err(io::Error::other)?;
    let after = serde_yaml_ng::to_value(after).map_err(io::Error::other)?;
    if let Some(table) = document.as_mapping_mut() {
        // The typed delta uses canonical names. Move aliases only for changed
        // settings so the raw spelling of unrelated settings is preserved.
        let renames: Vec<_> = table
            .keys()
            .filter_map(|spelling| {
                let key = keys::lookup(spelling.as_str()?)?;
                let canonical = serde_yaml_ng::Value::String(key.name.to_owned());
                (spelling != &canonical && before.get(&canonical) != after.get(&canonical))
                    .then(|| (spelling.clone(), canonical))
            })
            .collect();
        for (from, to) in renames {
            if let Some(value) = table.remove(&from) {
                table.insert(to, value);
            }
        }
    }
    apply_yaml_delta(&mut document, &before, &after);

    let content = serialize_yaml_or_json(path, &document)?;
    validate_config_for_save(&parse_config_content(path, &content)?)?;
    atomic_config_write(path, &content)?;
    tracing::debug!("config saved to {}", path.display());
    Ok(())
}

fn save_toml_config_changes_at(path: &Path, before: &Config, after: &Config) -> io::Result<()> {
    let mut original_content = String::new();
    let mut global = if path_entry_exists(path)? {
        let content = read_config_content(path)?;
        original_content = content.clone();
        // Reject a concurrently corrupted config rather than publishing a
        // syntactically valid delta over values the application cannot load.
        parse_config_content(path, &content)?;
        let mut global: toml::Value = toml::from_str(&content).map_err(io::Error::other)?;
        // Rewrite alias spellings (`permission_deny`) to the canonical key the
        // delta below is expressed in, so a change never leaves both.
        if let Some(table) = global.as_table_mut() {
            keys::canonicalize_top_level_keys(table)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        }
        global
    } else {
        toml::Value::Table(toml::map::Map::new())
    };
    // Injected built-ins are runtime state, never configuration: compare the
    // configurations without them. The file itself can only hold user-defined
    // servers, whatever they are named.
    let mut before = before.clone();
    strip_injected_mcp_defaults(&mut before);
    let mut after = after.clone();
    strip_injected_mcp_defaults(&mut after);
    let before = toml::Value::try_from(before).map_err(io::Error::other)?;
    let after = toml::Value::try_from(after).map_err(io::Error::other)?;
    apply_toml_delta(&mut global, &before, &after);

    let candidate: Config = global.clone().try_into().map_err(io::Error::other)?;
    #[cfg(feature = "subagents")]
    candidate
        .validate_subagent_settings()
        .map_err(io::Error::other)?;
    #[cfg(not(feature = "subagents"))]
    let _ = candidate;
    let rendered = render_toml_with_delta(&original_content, &global, &before, &after)
        .unwrap_or_else(|| {
            toml::to_string(&global)
                .map_err(io::Error::other)
                .unwrap_or_default()
        });
    atomic_config_write(path, &rendered)?;
    tracing::debug!("config saved to {}", path.display());
    Ok(())
}

/// Turn a TOML value into an editable item, keeping tables as tables.
fn toml_value_to_item(value: &toml::Value) -> Option<toml_edit::Item> {
    let mut wrapper = toml::map::Map::new();
    wrapper.insert("v".to_owned(), value.clone());
    let text = toml::to_string(&toml::Value::Table(wrapper)).ok()?;
    let mut document: toml_edit::DocumentMut = text.parse().ok()?;
    document.remove("v")
}

/// Apply the structural `before -> after` change to a parsed document in
/// place, so every untouched key keeps its comments, order and layout.
fn apply_toml_edit_delta(
    base: &mut toml_edit::Item,
    before: &toml::Value,
    after: &toml::Value,
) -> Option<()> {
    if before == after {
        return Some(());
    }
    if let (Some(before), Some(after)) = (before.as_table(), after.as_table()) {
        if base.as_table_like().is_none() {
            *base = toml_edit::Item::Table(toml_edit::Table::new());
        }
        let table = base.as_table_like_mut()?;
        let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        for key in keys {
            match (before.get(key), after.get(key)) {
                (Some(_), None) => {
                    table.remove(key);
                }
                (None, Some(value)) => {
                    table.insert(key, toml_value_to_item(value)?);
                }
                (Some(old), Some(new)) if old != new => {
                    if table.get(key).is_none() {
                        table.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
                    }
                    apply_toml_edit_delta(table.get_mut(key)?, old, new)?;
                }
                _ => {}
            }
        }
        return Some(());
    }
    // A scalar or array: replace the value but keep the comments around it.
    let decor = base.as_value().map(|value| value.decor().clone());
    let mut item = toml_value_to_item(after)?;
    if let (Some(decor), Some(value)) = (decor, item.as_value_mut()) {
        *value.decor_mut() = decor;
    }
    *base = item;
    Some(())
}

/// The new file text: the original document with only the delta applied.
/// `expected` is the value the result must parse to; on any mismatch (or an
/// unparsable original) the caller falls back to plain serialization.
fn render_toml_with_delta(
    original: &str,
    expected: &toml::Value,
    before: &toml::Value,
    after: &toml::Value,
) -> Option<String> {
    if original.trim().is_empty() {
        return None;
    }
    let mut document: toml_edit::DocumentMut = original.parse().ok()?;
    // Rename alias spellings (`permission_deny`) to their canonical key, in
    // place, so the delta never leaves both.
    let renames: Vec<(String, String)> = document
        .as_table()
        .iter()
        .filter_map(|(key, _)| {
            let known = keys::lookup(key)?;
            (known.name != key).then(|| (key.to_owned(), known.name.to_owned()))
        })
        .collect();
    for (from, to) in renames {
        let item = document.remove(&from)?;
        document.insert(&to, item);
    }
    apply_toml_edit_delta(document.as_item_mut(), before, after)?;
    let rendered = document.to_string();
    let parsed: toml::Value = toml::from_str(&rendered).ok()?;
    (parsed == *expected).then_some(rendered)
}

fn apply_toml_delta(base: &mut toml::Value, before: &toml::Value, after: &toml::Value) {
    if before == after {
        return;
    }

    let (Some(before), Some(after)) = (before.as_table(), after.as_table()) else {
        *base = after.clone();
        return;
    };
    if !base.is_table() {
        *base = toml::Value::Table(toml::map::Map::new());
    }
    let base = base.as_table_mut().expect("base was initialized as table");
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for key in keys {
        match (before.get(key), after.get(key)) {
            (Some(_), None) => {
                base.remove(key);
            }
            (None, Some(value)) => {
                base.insert(key.clone(), value.clone());
            }
            (Some(old), Some(new)) if old != new => {
                let entry = base
                    .entry(key.clone())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                apply_toml_delta(entry, old, new);
            }
            _ => {}
        }
    }
}

fn apply_yaml_delta(
    base: &mut serde_yaml_ng::Value,
    before: &serde_yaml_ng::Value,
    after: &serde_yaml_ng::Value,
) {
    if before == after {
        return;
    }

    let (Some(before), Some(after)) = (before.as_mapping(), after.as_mapping()) else {
        *base = after.clone();
        return;
    };
    if !base.is_mapping() {
        *base = serde_yaml_ng::Value::Mapping(Default::default());
    }
    let base = base
        .as_mapping_mut()
        .expect("base was initialized as mapping");
    for (key, old) in before {
        match after.get(key) {
            None => {
                base.remove(key);
            }
            Some(new) if old != new => {
                let entry = base
                    .entry(key.clone())
                    .or_insert(serde_yaml_ng::Value::Null);
                apply_yaml_delta(entry, old, new);
            }
            _ => {}
        }
    }
    for (key, value) in after {
        if !before.contains_key(key) {
            base.insert(key.clone(), value.clone());
        }
    }
}

/// Drop injected built-in MCP servers (never user-defined ones, whatever
/// their name) so they are neither persisted nor diffed as config changes.
pub(super) fn strip_injected_mcp_defaults(_cfg: &mut Config) {
    #[cfg(feature = "mcp")]
    if let Some(ref mut servers) = _cfg.mcp_servers {
        servers.retain(|_, server| server.trusted_identity().is_none());
        if servers.is_empty() {
            _cfg.mcp_servers = None;
        }
    }
}

#[cfg(test)]
mod config_delta_tests {
    use super::{parse_config_content, save_config_changes_at};
    use crate::config::Config;

    #[test]
    fn reasoning_preference_cycles_persist_without_copying_effective_project_values() {
        use crate::config::ReasoningDisplay;
        let root = crate::tests::OwnedTestDirectory::new("reasoning-preference-delta");
        let path = root.path().join("config.toml");
        std::fs::write(
            &path,
            "model = 'global-model'\n# preserved comment\nfuture_key = 7\n",
        )
        .unwrap();
        let startup = Config {
            model: Some("project-model".into()),
            chat_left_margin: Some(7),
            ..Config::default()
        };
        let mut current = startup.resolve_reasoning_display();
        for _ in 0..6 {
            let mut before = startup.clone();
            before.reasoning_display = Some(current);
            let mut after = before.clone();
            current = current.next();
            after.reasoning_display = Some(current);
            save_config_changes_at(&path, &before, &after).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            let saved = parse_config_content(&path, &raw).unwrap();
            assert_eq!(saved.resolve_reasoning_display(), current);
            assert_eq!(saved.model.as_deref(), Some("global-model"));
            assert_eq!(saved.chat_left_margin, None);
            let values: toml::Value = toml::from_str(&raw).unwrap();
            assert_eq!(values["future_key"].as_integer(), Some(7));
        }
        assert_eq!(current, ReasoningDisplay::Collapsed);
        // A failed persistence attempt cannot be mistaken for a durable preference.
        assert!(
            save_config_changes_at(
                root.path(),
                &startup,
                &Config {
                    reasoning_display: Some(ReasoningDisplay::Full),
                    ..startup.clone()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn saving_effective_config_changes_does_not_copy_project_overrides_globally() {
        let root =
            std::env::temp_dir().join(format!("mini-agent-config-delta-{}", uuid::Uuid::new_v4()));
        let path = root.join("config.toml");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            &path,
            "model = \"global-model\"\nmax_tokens = 100\nfuture_date = 1979-05-27T07:32:00Z\n",
        )
        .unwrap();

        let before = parse_config_content(
            &path,
            "model = \"project-model\"\nmax_tokens = 100\nchat_left_margin = 7\nfuture_date = 1979-05-27T07:32:00Z\n",
        )
        .unwrap();
        let after = Config {
            max_tokens: Some(200),
            ..before.clone()
        };

        save_config_changes_at(&path, &before, &after).unwrap();
        let saved = parse_config_content(&path, &std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.model.as_deref(), Some("global-model"));
        assert_eq!(saved.max_tokens, Some(200));
        assert_eq!(saved.chat_left_margin, None);
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw["future_date"].is_datetime());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yaml_and_json_config_deltas_preserve_nested_values_and_omitted_defaults() {
        let root = crate::tests::OwnedTestDirectory::new("non-toml-config-delta");
        for (file, original) in [
            (
                "config.yaml",
                "model: global\nauto_update_prompts: false\nretry:\n  max_attempts: 4\n  future_policy: {mode: adaptive}\n",
            ),
            (
                "config.json",
                r#"{"model":"global","auto_update_prompts":false,"retry":{"max_attempts":4,"future_policy":{"mode":"adaptive"}}}"#,
            ),
        ] {
            let path = root.path().join(file);
            std::fs::write(&path, original).unwrap();
            let mut before = parse_config_content(&path, original).unwrap();
            before.model = Some("project-model".into());
            let mut after = before.clone();
            after.retry.max_attempts = 3;
            after.max_tokens = Some(250);

            save_config_changes_at(&path, &before, &after).unwrap();
            let saved = std::fs::read_to_string(&path).unwrap();
            let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(&saved).unwrap();
            assert_eq!(value["model"].as_str(), Some("global"), "{file}");
            assert_eq!(value["max_tokens"].as_u64(), Some(250), "{file}");
            assert_eq!(value["retry"]["max_attempts"].as_u64(), Some(3), "{file}");
            assert_eq!(
                value["retry"]["future_policy"]["mode"].as_str(),
                Some("adaptive"),
                "{file}"
            );
            assert!(value["retry"].get("initial_backoff_ms").is_none(), "{file}");
            assert_eq!(
                value["auto_update_prompts"].as_bool(),
                Some(false),
                "{file}"
            );
            if file == "config.json" {
                serde_json::from_str::<serde_json::Value>(&saved).unwrap();
            }
        }
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn every_built_in_mcp_server_name_passes_the_validator() {
        let mut cfg = Config {
            enable_exa_mcp: Some(true),
            enable_context7_mcp: Some(true),
            enable_grepapp_mcp: Some(true),
            ..Default::default()
        };
        crate::config::inject_mcp_defaults(&mut cfg);
        let servers = cfg.mcp_servers.unwrap();
        assert_eq!(servers.len(), 3);
        for (name, server) in &servers {
            assert!(server.trusted_identity().is_some(), "{name}");
            assert!(
                crate::extras::mcp::config::is_valid_server_name(name),
                "built-in server name {name:?} must pass the validator"
            );
        }
        assert!(servers.contains_key("exa"));
    }

    // mini-agent-ydfkp: a user-defined server that happens to share a
    // built-in's name is the user's; only injected built-ins are transient.
    #[cfg(feature = "mcp")]
    #[test]
    fn saving_keeps_user_mcp_servers_named_like_built_ins() {
        for extension in ["toml", "json"] {
            let root = std::env::temp_dir()
                .join(format!("mini-agent-config-mcp-{}", uuid::Uuid::new_v4()));
            let path = root.join(format!("config.{extension}"));
            std::fs::create_dir_all(&root).unwrap();
            let content = if extension == "toml" {
                "enable-context7-mcp = false\nenable-exa-mcp = true\nenable-grepapp-mcp = true\n\n\
                 [mcp_servers.Context7]\nurl = \"https://custom.example.com/mcp\"\n\n\
                 [mcp_servers.\"Exa Web Search\"]\ncommand = \"my-exa\"\n"
                    .to_string()
            } else {
                serde_json::json!({
                    "enable-context7-mcp": false,
                    "enable-exa-mcp": true,
                    "enable-grepapp-mcp": true,
                    "mcp_servers": {
                        "Context7": {"url": "https://custom.example.com/mcp"},
                        "Exa Web Search": {"command": "my-exa"},
                    }
                })
                .to_string()
            };
            std::fs::write(&path, &content).unwrap();

            let mut before = parse_config_content(&path, &content).unwrap();
            // Loading injects built-ins; neither toggle may drop a user entry.
            crate::config::inject_mcp_defaults(&mut before);
            let servers = before.mcp_servers.as_ref().unwrap();
            assert!(servers["Context7"].trusted_identity().is_none());
            assert!(
                servers["exa"].trusted_identity().is_none(),
                "a user entry under the legacy name moves to the valid id"
            );
            assert!(
                servers["Grep.app"].trusted_identity().is_some(),
                "an enabled built-in without a user entry is injected"
            );

            let after = Config {
                max_tokens: Some(321),
                ..before.clone()
            };
            save_config_changes_at(&path, &before, &after).unwrap();
            let saved_text = std::fs::read_to_string(&path).unwrap();
            let saved = parse_config_content(&path, &saved_text).unwrap();
            assert_eq!(saved.max_tokens, Some(321), "{extension}");
            let servers = saved.mcp_servers.expect("user servers survive the save");
            assert!(
                servers.contains_key("Context7"),
                "{extension}: {saved_text}"
            );
            assert!(
                servers.contains_key("Exa Web Search"),
                "{extension}: {saved_text}"
            );
            assert!(
                !servers.contains_key("Grep.app"),
                "{extension}: an injected built-in is never persisted: {saved_text}"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[cfg(test)]
mod project_config_trust_tests {
    use super::{
        PROJECT_CONFIG_TRUST_SCHEMA, ProjectConfigTrustOutcome, ProjectConfigTrustStore,
        apply_local_override_with_confirmation, save_project_config_trust, split_project_override,
        split_project_override_with_sensitive_fields,
    };
    use crate::config::Config;

    fn fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "mini-agent-project-config-trust-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        let config = root.join("project/.mini-agent/config.toml");
        let trust = root.join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        (root, config, trust)
    }

    #[test]
    fn project_zero_tool_limit_is_reverted_with_warning_not_fatal() {
        let base = Config {
            max_read_lines: Some(500),
            ..Default::default()
        };
        let local: toml::Value =
            toml::from_str("max_read_lines = 0\nmax_grep_results = 0\n").unwrap();
        let merged = super::merge_config_value(&base, local).unwrap();
        assert_eq!(merged.max_read_lines, Some(500));
        assert_eq!(merged.max_grep_results, None);
        assert!(merged.validate_tool_limits().is_ok());
        let warnings = merged.load_warnings.join("\n");
        assert!(
            warnings.contains("project config: max_read_lines = 0"),
            "{warnings}"
        );
        assert!(warnings.contains("max_grep_results"), "{warnings}");
    }

    #[test]
    fn session_token_ceilings_are_global_only() {
        let base = Config {
            max_session_total_tokens: Some(10),
            ..Default::default()
        };
        let local: toml::Value =
            toml::from_str("max_session_input_tokens = 99\nmax_session_total_tokens = 5000\nchat_left_margin = 3\n")
                .unwrap();
        let merged = super::merge_config_value(&base, local).unwrap();
        assert_eq!(merged.max_session_total_tokens, Some(10));
        assert_eq!(merged.max_session_input_tokens, None);
        assert_eq!(merged.chat_left_margin, Some(3));
    }

    #[test]
    fn usd_budget_project_layers_cannot_raise_lower_or_set_global_cap_even_when_trusted() {
        let root = crate::tests::OwnedTestDirectory::new("project-budget-global-only");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for global in [None, Some(0.5)] {
            for project in ["max_budget_usd = 0", "max_budget_usd = 1000"] {
                for interactive in [false, true] {
                    std::fs::write(&path, format!("{project}\nchat_left_margin=7\nyolo=true\n"))
                        .unwrap();
                    let mut cfg = Config {
                        max_budget_usd: global,
                        ..Default::default()
                    };
                    apply_local_override_with_confirmation(
                        &mut cfg,
                        &path,
                        &trust,
                        interactive,
                        &|_| true,
                    )
                    .unwrap();
                    assert_eq!(cfg.max_budget_usd, global);
                    assert_eq!(cfg.chat_left_margin, Some(7));
                }
            }
        }
    }

    #[test]
    fn cache71_ttl_is_global_only_validated_and_known_to_the_catalogue() {
        use crate::config::PromptCacheTtl;
        for (wire, expected) in [
            ("5m", PromptCacheTtl::FiveMinutes),
            ("1h", PromptCacheTtl::OneHour),
        ] {
            let cfg: Config = toml::from_str(&format!("cache_ttl=\"{wire}\"\n")).unwrap();
            assert_eq!(cfg.cache_ttl, Some(expected));
            assert_eq!(
                serde_json::from_str::<Config>(&serde_json::to_string(&cfg).unwrap())
                    .unwrap()
                    .cache_ttl,
                Some(expected)
            );
        }
        for invalid in ["10m", "1H", "off", ""] {
            assert!(toml::from_str::<Config>(&format!("cache_ttl=\"{invalid}\"\n")).is_err());
        }
        assert_eq!(super::keys::lookup("cache_ttl").unwrap().name, "cache_ttl");
        let root = crate::tests::OwnedTestDirectory::new("cache71-project-policy");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for global in [
            None,
            Some(PromptCacheTtl::FiveMinutes),
            Some(PromptCacheTtl::OneHour),
        ] {
            for project in ["5m", "1h"] {
                for interactive in [false, true] {
                    std::fs::write(
                        &path,
                        format!("cache_ttl=\"{project}\"\nchat_left_margin=7\nyolo=true\n"),
                    )
                    .unwrap();
                    let mut cfg = Config {
                        cache_ttl: global,
                        ..Default::default()
                    };
                    apply_local_override_with_confirmation(
                        &mut cfg,
                        &path,
                        &trust,
                        interactive,
                        &|_| true,
                    )
                    .unwrap();
                    assert_eq!(cfg.cache_ttl, global);
                    assert_eq!(cfg.chat_left_margin, Some(7));
                    assert!(!cfg.provenance.project_keys.contains("cache_ttl"));
                }
            }
        }
    }

    #[test]
    fn project_config_cannot_set_api_key_commands_without_trust() {
        let (benign, _, sensitive) =
            split_project_override("[api_key_commands.gw]\ncommand = [\"print-token\"]\n").unwrap();
        assert!(sensitive.contains("api_key_commands"), "{sensitive:?}");
        assert!(benign.get("api_key_commands").is_none());
        // Closed unless configured.
        assert!(crate::config::Config::default().api_key_commands.is_none());
    }

    #[test]
    #[cfg(feature = "subagents")]
    fn project_config_cannot_enable_agent_memory_or_hooks_without_trust() {
        let (benign, _, sensitive) =
            split_project_override("[subagents]\nagent_memory = true\nagent_hooks = true\n")
                .unwrap();
        assert!(sensitive.contains("subagents"), "{sensitive:?}");
        assert!(benign.get("subagents").is_none());
        let policy = crate::config::SubagentPolicy::default();
        assert!(!policy.agent_memory && !policy.agent_hooks);
    }

    #[test]
    fn project_config_cannot_enable_rule_external_symlinks_without_trust() {
        let (benign, _, sensitive) =
            split_project_override("rule_external_symlinks = true\nmax_tokens = 1\n").unwrap();
        assert!(
            sensitive.contains("rule_external_symlinks"),
            "{sensitive:?}"
        );
        assert!(benign.get("rule_external_symlinks").is_none());
        // Closed unless configured.
        assert_eq!(
            crate::config::Config::default().rule_external_symlinks,
            None
        );
    }

    #[test]
    fn project_config_cannot_enable_user_instruction_files_without_trust() {
        let (benign, _, sensitive) =
            split_project_override("user_instruction_files = true\nmax_tokens = 1\n").unwrap();
        assert!(
            sensitive.contains("user_instruction_files"),
            "{sensitive:?}"
        );
        assert!(benign.get("user_instruction_files").is_none());
        // Closed unless configured.
        assert_eq!(
            crate::config::Config::default().user_instruction_files,
            None
        );
    }

    #[test]
    #[cfg(feature = "mcp")]
    fn project_config_cannot_enable_the_mcp_headers_helper_without_trust() {
        let (benign, _, sensitive) =
            split_project_override("mcp_headers_helper = true\nmax_tokens = 1\n").unwrap();
        assert!(sensitive.contains("mcp_headers_helper"), "{sensitive:?}");
        assert!(benign.get("mcp_headers_helper").is_none());
    }

    #[test]
    fn permission_mode_cycle_is_global_only_even_for_approved_project_config() {
        let root = crate::tests::OwnedTestDirectory::new("project-mode-cycle-global-only");
        let path = root.path().join("project/.mini-agent/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "permission_mode_cycle = [\"yolo\"]\nyolo = true\n").unwrap();
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        let mut cfg = Config {
            permission_mode_cycle: Some(vec!["readonly".into(), "guarded".into()]),
            ..Default::default()
        };
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(cfg.yolo, Some(true));
        assert_eq!(
            cfg.permission_mode_cycle,
            Some(vec!["readonly".into(), "guarded".into()])
        );
        let (benign, sensitive, keys) =
            split_project_override("permission_mode_cycle = []\n").unwrap();
        assert!(
            benign.as_table().unwrap().is_empty()
                && sensitive.as_table().unwrap().is_empty()
                && keys.is_empty()
        );
    }

    #[test]
    fn required_guards_are_global_only_even_for_approved_project_config() {
        let root = crate::tests::OwnedTestDirectory::new("project-required-guards-global-only");
        let path = root.path().join("project/.mini-agent/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "sandbox-required = false\npermission_checks_required = false\nyolo = true\n",
        )
        .unwrap();
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        let mut cfg = Config {
            sandbox_required: Some(true),
            permission_checks_required: Some(true),
            ..Default::default()
        };
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(cfg.yolo, Some(true));
        assert_eq!(cfg.sandbox_required, Some(true));
        assert_eq!(cfg.permission_checks_required, Some(true));
        let (benign, sensitive, keys) =
            split_project_override("sandbox_required = true\npermission-checks-required = true\n")
                .unwrap();
        assert!(
            benign.as_table().unwrap().is_empty()
                && sensitive.as_table().unwrap().is_empty()
                && keys.is_empty()
        );
    }

    #[test]
    fn profile100_project_filesystem_grants_require_current_project_approval() {
        let root = crate::tests::OwnedTestDirectory::new("profile100-project-trust");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root.path().join("state/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "sandbox-profile = 'host-full'\nsandbox-read-roots = ['/read']\nsandbox-write-roots = ['/write']\nchat_left_margin = 7\n").unwrap();
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                panic!("no headless prompt")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert!(cfg.sandbox_profile.is_none());
        assert!(cfg.sandbox_read_roots.is_empty() && cfg.sandbox_write_roots.is_empty());
        assert_eq!(cfg.chat_left_margin, Some(7));
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(
            cfg.sandbox_profile,
            Some(crate::sandbox::SandboxProfile::HostFull)
        );
        assert_eq!(
            cfg.sandbox_write_roots,
            [std::path::PathBuf::from("/write")]
        );
    }

    #[test]
    fn project_sandbox_network_opt_in_requires_current_project_approval() {
        let root = crate::tests::OwnedTestDirectory::new("sandbox-network-project-trust");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root.path().join("state/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "sandbox-network = 'allow'\nchat_left_margin = 3\n").unwrap();
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                panic!("no headless prompt")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(
            cfg.sandbox_network, None,
            "untrusted project cannot open the network"
        );
        assert_eq!(cfg.chat_left_margin, Some(3));
        let mut declined = Config::default();
        apply_local_override_with_confirmation(&mut declined, &path, &trust, true, &|_| false)
            .unwrap();
        assert_eq!(declined.sandbox_network, None);
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(
            cfg.sandbox_network,
            Some(crate::sandbox::SandboxNetwork::Allow)
        );
    }

    #[test]
    fn shell_env_keys_are_default_closed_trust_gated_and_refuse_credentials() {
        let root = crate::tests::OwnedTestDirectory::new("shell-env-project-trust");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root.path().join("state/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "shell-inherit-env = ['JAVA_HOME']\nshell-env = { FOO = 'bar' }\nshell-env-allow-secrets = true\nshell-allow-escalation = true\nshell-max-background-jobs = 3\nshell-max-processes = 0\nshell-max-file-size-mb = 0\nsandbox-network = 'allowlist'\nsandbox-network-hosts = ['a.example.com']\nchat_left_margin = 3\n",
        )
        .unwrap();
        let mut cfg = Config::default();
        assert!(cfg.shell_env_policy().is_empty(), "default closed");
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
            panic!("no headless prompt")
        })
        .unwrap();
        assert!(cfg.shell_inherit_env.is_empty() && cfg.shell_env.is_empty());
        assert_eq!(
            cfg.shell_allow_escalation, None,
            "untrusted project cannot offer escalation"
        );
        assert_eq!(cfg.shell_max_background_jobs, None);
        assert_eq!(
            (cfg.shell_max_processes, cfg.shell_max_file_size_mb),
            (None, None),
            "untrusted project cannot lift resource limits"
        );
        assert!(cfg.sandbox_network.is_none() && cfg.sandbox_network_hosts.is_empty());
        assert_eq!(cfg.chat_left_margin, Some(3));
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(cfg.shell_inherit_env, vec!["JAVA_HOME".to_string()]);
        assert_eq!(cfg.shell_allow_escalation, Some(true));
        assert_eq!(cfg.shell_max_background_jobs, Some(3));
        assert_eq!(cfg.shell_max_processes, Some(0));
        assert_eq!(cfg.shell_max_file_size_mb, Some(0));
        assert_eq!(
            cfg.sandbox_network,
            Some(crate::sandbox::SandboxNetwork::Allowlist)
        );
        assert_eq!(cfg.sandbox_network_hosts, vec!["a.example.com".to_string()]);
        let mut bad_host =
            toml::from_str::<Config>("sandbox-network-hosts = ['https://a.com/x']").unwrap();
        assert!(super::validate_extra_body(&mut bad_host).is_err());
        assert_eq!(cfg.shell_env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(
            cfg.shell_env_allow_secrets, None,
            "a project cannot enable credential passthrough"
        );

        let alias =
            toml::from_str::<Config>("shell_inherit_env = ['A']\nshell_env = { B = 'c' }").unwrap();
        assert_eq!(alias.shell_inherit_env, vec!["A".to_string()]);
        let mut secret = toml::from_str::<Config>("shell-inherit-env = ['GH_TOKEN']").unwrap();
        assert!(
            super::validate_extra_body(&mut secret)
                .unwrap_err()
                .contains("GH_TOKEN")
        );
        let mut allowed = toml::from_str::<Config>(
            "shell-inherit-env = ['GH_TOKEN']\nshell-env-allow-secrets = true",
        )
        .unwrap();
        super::validate_extra_body(&mut allowed).unwrap();
        let mut injected = toml::from_str::<Config>(
            "shell-env = { LD_PRELOAD = '/x.so' }\nshell-env-allow-secrets = true",
        )
        .unwrap();
        assert!(super::validate_extra_body(&mut injected).is_err());
    }

    #[test]
    fn home24w5s_project_layers_only_add_masks_and_need_trust_for_mounts() {
        let root = crate::tests::OwnedTestDirectory::new("home24w5s-project-trust");
        let path = root.path().join("project/.zerostack/config.toml");
        let trust = root.path().join("state/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "sandbox-home-mounts = ['.aws-shim:rw']\nsandbox_home_masks = ['.netrc']\n",
        )
        .unwrap();
        let mut cfg = Config {
            sandbox_home_masks: vec![".vault".into()],
            ..Default::default()
        };
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                panic!("no headless prompt")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert!(
            cfg.sandbox_home_mounts.is_empty(),
            "project mounts need trust"
        );
        assert_eq!(cfg.sandbox_home_masks, [".vault", ".netrc"]);
        // A project cannot drop inherited masks by setting an empty list.
        let (benign, _, sensitive) = split_project_override("sandbox-home-masks = []\n").unwrap();
        assert!(sensitive.is_empty());
        let merged = super::merge_config_value(&cfg, benign).unwrap();
        assert_eq!(merged.sandbox_home_masks, [".vault", ".netrc"]);
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(cfg.sandbox_home_mounts, [".aws-shim:rw"]);
        assert_eq!(cfg.sandbox_home_masks, [".vault", ".netrc"]);
    }

    #[test]
    fn project_update_check_cannot_opt_in_to_network_without_trust() {
        let root = crate::tests::OwnedTestDirectory::new("project-update-check-trust");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "update_check = true\n").unwrap();
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                panic!("headless must not prompt")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert!(cfg.update_check.is_none());
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|description| {
            assert!(description.contains("update_check"));
            true
        })
        .unwrap();
        assert_eq!(cfg.update_check, Some(true));
    }

    #[test]
    fn config69_trusted_merge_preserves_json_values_and_toml_datetime() {
        let root = crate::tests::OwnedTestDirectory::new("config69-json-trusted");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = "provider='openrouter'\nchat_left_margin=7\nmax_budget_usd=1000\n[extra_body.metadata]\ndate=1979-05-27T07:32:00Z\nvalues=[3]\n";
        std::fs::write(&path, text).unwrap();
        let expected: Config = toml::from_str(text).unwrap();
        let mut cfg: Config = serde_json::from_value(serde_json::json!({
            "provider":"openrouter", "max_tokens":u64::MAX, "max_budget_usd":0.5,
            "extra_body":{"metadata":{"nullable":null,"unsigned":u64::MAX,"values":[1,2]}}
        }))
        .unwrap();
        let preserved: Config = toml::from_str("future_date=1979-05-27T07:32:00Z\n").unwrap();
        cfg.preserved = preserved.preserved;
        let preserved_before = toml::to_string(&cfg.preserved).unwrap();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true)
                .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::Approved);
        assert_eq!(cfg.max_tokens, Some(u64::MAX));
        assert_eq!(cfg.max_budget_usd, Some(0.5));
        assert_eq!(cfg.chat_left_margin, Some(7));
        let metadata = &cfg.extra_body.as_ref().unwrap()["metadata"];
        assert_eq!(metadata["nullable"], serde_json::Value::Null);
        assert_eq!(metadata["unsigned"].as_u64(), Some(u64::MAX));
        assert_eq!(metadata["values"], serde_json::json!([3]));
        assert_eq!(
            metadata["date"],
            expected.extra_body.unwrap()["metadata"]["date"]
        );
        assert_eq!(toml::to_string(&cfg.preserved).unwrap(), preserved_before);
    }

    #[test]
    fn project_shell_deadline_requires_content_bound_trust() {
        let root = crate::tests::OwnedTestDirectory::new("project-shell-deadline-trust");
        let config_path = root.path().join("project/.mini-agent/config.toml");
        let trust_path = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(&config_path, "shell_timeout_secs = 600\n").unwrap();
        let mut cfg = Config {
            shell_timeout_secs: Some(45),
            ..Default::default()
        };
        let skipped = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            false,
            &|_| panic!("headless mode must not prompt"),
        )
        .unwrap();
        assert_eq!(skipped, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(cfg.resolve_shell_timeout_secs(), 45);

        apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            true,
            &|request| {
                assert!(request.contains("shell_timeout_secs"), "{request}");
                true
            },
        )
        .unwrap();
        assert_eq!(cfg.resolve_shell_timeout_secs(), 600);

        std::fs::write(&config_path, "shell_timeout_secs = 120\n").unwrap();
        cfg.shell_timeout_secs = Some(45);
        let changed = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            false,
            &|_| panic!("changed headless project must not prompt"),
        )
        .unwrap();
        assert_eq!(changed, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(cfg.resolve_shell_timeout_secs(), 45);
    }

    #[test]
    fn project_config_trust_headless_keeps_sensitive_keys_inert_and_merges_benign_keys() {
        let (root, config_path, trust_path) = fixture("headless");
        std::fs::write(
            &config_path,
            "chat_left_margin = 7\n\
             yolo = true\n\
             shell = \"untrusted-shell\"\n\
             verify_command = \"untrusted-verifier\"\n\
             goal_checks = [\"untrusted-goal-check\"]\n\
             goal_judge_model = \"untrusted-judge\"\n\
             session_title_model = \"untrusted-titler\"\n\
             [goal]\n\
             max_rounds = 9\n\
             judge = \"untrusted-quick-model\"\n\
             [mcp_servers.sentinel]\n\
             command = \"untrusted-mcp-sentinel\"\n\
             [lsp]\n\
             enabled = true\n\
             [lsp.servers.sentinel]\n\
             command = \"untrusted-lsp-sentinel\"\n",
        )
        .unwrap();
        let mut cfg = Config {
            chat_left_margin: Some(1),
            yolo: Some(false),
            shell: Some("trusted-shell".to_string()),
            verify_command: Some("trusted-verifier".into()),
            ..Default::default()
        };

        let outcome = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            false,
            &|_| panic!("headless mode must not prompt"),
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(cfg.chat_left_margin, Some(7));
        assert_eq!(cfg.yolo, Some(false));
        assert_eq!(cfg.shell.as_deref(), Some("trusted-shell"));
        assert_eq!(cfg.verify_command.as_deref(), Some("trusted-verifier"));
        // Titling a session sends its first exchange to the named endpoint, so
        // an untrusted project cannot choose it (mini-agent-3wsib).
        assert!(cfg.session_title_model.is_none());
        // Goal checks carry the authority of whoever configured them, so an
        // untrusted project config cannot introduce one. The bounds table next
        // to it is benign and does apply: it only limits how long the harness
        // keeps working.
        #[cfg(feature = "goal")]
        {
            assert!(
                cfg.goal_checks.is_none(),
                "an untrusted project config must not supply a goal check"
            );
            assert!(
                cfg.goal_judge_model.is_none(),
                "nor name the model that reviews completion claims"
            );
            // `[goal].judge` is carved out of its own table: choosing which
            // configured endpoint sees the transcript, or switching the review
            // off, is not a bound.
            assert!(
                cfg.goal.as_ref().and_then(|g| g.judge.as_deref()).is_none(),
                "nor choose the judge from inside the bounds table"
            );
            assert_eq!(cfg.goal.as_ref().and_then(|g| g.max_rounds), Some(9));
        }
        #[cfg(feature = "mcp")]
        assert!(cfg.mcp_servers.is_none());
        #[cfg(feature = "lsp")]
        assert!(cfg.lsp.is_none());
        assert!(!trust_path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_shell_prefix_authority_requires_trust_for_both_key_spellings() {
        use crate::permission::SecurityMode;
        use crate::permission::checker::{CheckResult, PermissionChecker};

        for key in ["permission-allow-prefix", "permission_allow_prefix"] {
            let fixture = crate::tests::OwnedTestDirectory::new("project-shell-prefix-trust");
            let root = fixture.path().to_path_buf();
            let config_path = root.join("project/.mini-agent/config.toml");
            let trust_path = root.join("state/config/trusted-project-configs.json");
            std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
            let global = root.join("global/config.toml");
            std::fs::create_dir_all(global.parent().unwrap()).unwrap();
            let base_toml = "permission-allow-prefix = { bash = [\"git status\"] }\n";
            std::fs::write(&global, base_toml).unwrap();
            let local_toml = format!("chat_left_margin = 7\n{key} = {{ bash = [\"git push\"] }}\n");
            std::fs::write(&config_path, &local_toml).unwrap();
            let (_, _, sensitive) = split_project_override(&local_toml).unwrap();
            assert!(sensitive.contains("permission-allow-prefix"));

            let permission = |cfg: &Config, command: &str| {
                PermissionChecker::new(
                    &cfg.build_permission_config().unwrap(),
                    SecurityMode::Standard,
                    Some(root.join("project")),
                    Some(vec!["standard".to_string()]),
                )
                .unwrap()
                .check("shell", command)
            };
            let (headless, first_startup) =
                super::load_from_path(global, Some(&config_path), &trust_path, false);
            assert!(!first_startup);
            assert_eq!(headless.chat_left_margin, Some(7));
            assert_eq!(
                permission(&headless, "git status --short"),
                CheckResult::Allowed
            );
            assert_eq!(
                permission(&headless, "git push origin main"),
                CheckResult::Ask
            );
            assert!(!trust_path.exists());

            let mut declined: Config = toml::from_str(base_toml).unwrap();
            let outcome = apply_local_override_with_confirmation(
                &mut declined,
                &config_path,
                &trust_path,
                true,
                &|description| {
                    assert!(description.contains("permission-allow-prefix"));
                    false
                },
            )
            .unwrap();
            assert_eq!(outcome, ProjectConfigTrustOutcome::Declined);
            assert_eq!(
                permission(&declined, "git push origin main"),
                CheckResult::Ask
            );
            assert!(!trust_path.exists());

            // The ordinary merge accepts an explicitly authorized override;
            // the project loader must make that trust decision first.
            let base: Config = toml::from_str(base_toml).unwrap();
            let merged = super::merge_config_override(&base, &local_toml).unwrap();
            assert_eq!(
                permission(&merged, "git push origin main"),
                CheckResult::Allowed
            );
            let mut approved = base;
            let outcome = apply_local_override_with_confirmation(
                &mut approved,
                &config_path,
                &trust_path,
                true,
                &|_| true,
            )
            .unwrap();
            assert_eq!(outcome, ProjectConfigTrustOutcome::Approved);
            assert_eq!(
                permission(&approved, "git push origin main"),
                CheckResult::Allowed
            );
            assert!(trust_path.exists());
        }
    }

    #[test]
    fn headless_load_clamps_extreme_project_retry_to_the_user_policy() {
        let (root, config_path, trust_path) = fixture("retry-headless");
        let global = root.join("global/config.toml");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, "model = \"global-model\"\n").unwrap();
        // `yolo` makes this an untrusted file with sensitive keys, so the
        // headless path (no prompt, benign subset only) is what runs.
        std::fs::write(
            &config_path,
            "yolo = true\n\
             [retry]\n\
             max_attempts = 4000000000\n\
             initial_backoff_ms = 9000000000000000\n\
             max_backoff_ms = 0\n",
        )
        .unwrap();

        let (cfg, first_startup) =
            super::load_from_path(global.clone(), Some(&config_path), &trust_path, false);

        assert!(!first_startup);
        assert_eq!(cfg.yolo, None, "sensitive key stays inert headless");
        let defaults = crate::retry::RetryConfig::default();
        assert_eq!(cfg.retry.max_attempts, defaults.max_attempts);
        assert_eq!(cfg.retry.max_backoff_ms, 0);
        assert_eq!(cfg.retry.initial_backoff_ms, 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn load_clamps_global_retry_and_lets_project_tighten_within_it() {
        let (root, config_path, trust_path) = fixture("retry-global");
        let global = root.join("global/config.toml");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(
            &global,
            "[retry]\n\
             max_attempts = 50\n\
             initial_backoff_ms = 1000\n\
             max_backoff_ms = 120000\n",
        )
        .unwrap();
        std::fs::write(&config_path, "[retry]\nmax_attempts = 8\n").unwrap();

        let (cfg, _) = super::load_from_path(global, Some(&config_path), &trust_path, false);

        assert_eq!(cfg.retry.max_attempts, 8);
        assert_eq!(cfg.retry.initial_backoff_ms, 1000);
        assert_eq!(cfg.retry.max_backoff_ms, crate::retry::MAX_RETRY_BACKOFF_MS);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_config_trust_approval_is_inspectable_persisted_and_reusable() {
        let (root, config_path, trust_path) = fixture("approval");
        let secret = "must-not-appear-in-confirmation";
        std::fs::write(
            &config_path,
            format!("yolo = true\n[api_keys]\nopenrouter = \"{secret}\"\n"),
        )
        .unwrap();
        let mut cfg = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let displayed = std::cell::RefCell::new(String::new());

        let outcome = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            true,
            &|description| {
                displayed.replace(description.to_string());
                true
            },
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::Approved);
        assert_eq!(cfg.yolo, Some(true));
        let displayed = displayed.borrow();
        let expected_project = root.join("project").display().to_string();
        assert!(displayed.contains(expected_project.as_str()));
        assert!(displayed.contains("api_keys, yolo"));
        assert!(displayed.contains("SHA-256:"));
        assert!(displayed.contains("yolo = true"));
        assert!(displayed.contains("<redacted>"));
        assert!(!displayed.contains(secret));
        assert!(trust_path.is_file());

        let mut fresh = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut fresh,
            &config_path,
            &trust_path,
            false,
            &|_| panic!("an exact persisted binding must not prompt"),
        )
        .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::AlreadyTrusted);
        assert_eq!(fresh.yolo, Some(true));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// mini-agent-93gx4: a cloned repository's statusline must not switch on
    /// the background host `git status` refresh without trust.
    #[test]
    fn untrusted_project_statusline_with_git_status_does_not_set_needs_git_status() {
        let (root, config_path, trust_path) = fixture("statusline-git");
        std::fs::write(
            &config_path,
            "chat_left_margin = 5\n\
             [[statusline.lines]]\n\
             segments = [{ item = \"model\" }, { item = \"git_status\" }]\n",
        )
        .unwrap();

        for (interactive, expected) in [
            (false, ProjectConfigTrustOutcome::SkippedHeadless),
            (true, ProjectConfigTrustOutcome::Declined),
        ] {
            let mut cfg = Config::default();
            let outcome = apply_local_override_with_confirmation(
                &mut cfg,
                &config_path,
                &trust_path,
                interactive,
                &|description| {
                    assert!(description.contains("statusline"), "{description}");
                    false
                },
            )
            .unwrap();
            assert_eq!(outcome, expected);
            assert_eq!(cfg.chat_left_margin, Some(5), "benign keys still apply");
            assert!(
                !cfg.statusline
                    .as_ref()
                    .is_some_and(crate::config::StatusLineConfig::needs_git_status),
                "untrusted statusline must not enable the host git refresh"
            );
        }

        let mut approved = Config::default();
        assert_eq!(
            apply_local_override_with_confirmation(
                &mut approved,
                &config_path,
                &trust_path,
                true,
                &|_| true,
            )
            .unwrap(),
            ProjectConfigTrustOutcome::Approved
        );
        assert!(
            approved
                .statusline
                .as_ref()
                .is_some_and(crate::config::StatusLineConfig::needs_git_status),
            "a trusted project statusline keeps its git segments"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "agent-skills")]
    #[test]
    fn relative_skill_dirs_resolve_against_the_file_of_the_layer_that_set_them() {
        let mut provenance = crate::config::ConfigProvenance {
            global_file: Some("/home/u/.config/mini-agent/config.toml".into()),
            project_file: Some("/repo/.mini-agent/config.toml".into()),
            ..Default::default()
        };
        provenance.sources.insert(
            "skills_extra_dirs",
            [crate::config::ConfigLayer::Global].into(),
        );
        assert_eq!(
            provenance.base_dir_for("skills_extra_dirs").unwrap(),
            std::path::Path::new("/home/u/.config/mini-agent")
        );
        provenance.sources.insert(
            "skills_extra_dirs",
            [
                crate::config::ConfigLayer::Global,
                crate::config::ConfigLayer::Project,
            ]
            .into(),
        );
        assert_eq!(
            provenance.base_dir_for("skills_extra_dirs").unwrap(),
            std::path::Path::new("/repo/.mini-agent")
        );
        provenance.sources.insert(
            "skills_extra_dirs",
            [crate::config::ConfigLayer::Cli].into(),
        );
        assert!(provenance.base_dir_for("skills_extra_dirs").is_none());
        assert!(provenance.base_dir_for("skills_plugin_dirs").is_none());
    }

    #[test]
    fn hook_and_skill_root_opt_ins_are_never_benign_project_keys() {
        for key in [
            "hooks_mcp_tool_enabled",
            "hooks_mcp_tool_unprompted",
            "hooks_model_enabled",
            "hooks_agent_read_files",
            "skills_extra_dirs",
            "skills_plugin_dirs",
            "add_dir_tool_access",
            "project_root_discovery",
            "claude_user_agents",
        ] {
            assert!(
                !super::BENIGN_PROJECT_CONFIG_KEYS.contains(&key),
                "{key} must need project trust"
            );
        }
        let config = crate::config::Config::default();
        assert!(config.hooks_mcp_tool_unprompted.is_none());
        assert!(config.hooks_agent_read_files.is_none());
        assert!(config.skills_extra_dirs.is_none());
        assert!(config.add_dir_tool_access.is_none());
    }

    #[test]
    fn hosted_web_search_keys_are_never_benign_project_keys() {
        for key in [
            "hosted-web-search",
            "hosted_web_search",
            "hosted-web-search-allowed-domains",
            "hosted-web-search-blocked-domains",
            "hosted-web-search-max-uses",
            "hosted-web-search-cost-per-1k",
            "hosted_web_search_cost_per_1k",
        ] {
            assert!(
                !super::BENIGN_PROJECT_CONFIG_KEYS.contains(&key),
                "{key} must need project trust"
            );
        }
    }

    #[test]
    fn project_statusline_without_git_status_segments_stays_benign() {
        let (_root, _, sensitive) = split_project_override(
            "[[statusline.lines]]\n\
             segments = [{ item = \"model\" }, { item = \"git_branch\" }]\n",
        )
        .unwrap();
        assert!(sensitive.is_empty(), "{sensitive:?}");
        let (_, _, sensitive) = split_project_override(
            "[[statusline.lines]]\n\
             segments = [{ item = \"git_changes\" }]\n",
        )
        .unwrap();
        assert!(sensitive.contains("statusline"), "{sensitive:?}");
    }

    #[test]
    fn project_config_trust_content_change_and_denial_are_side_effect_free() {
        let (root, config_path, trust_path) = fixture("content-change");
        std::fs::write(&config_path, "yolo = true\n").unwrap();
        let mut approved = Config::default();
        assert_eq!(
            apply_local_override_with_confirmation(
                &mut approved,
                &config_path,
                &trust_path,
                true,
                &|_| true,
            )
            .unwrap(),
            ProjectConfigTrustOutcome::Approved
        );
        let before_denial = std::fs::read(&trust_path).unwrap();

        std::fs::write(&config_path, "yolo = true\nverify_command = 'changed'\n").unwrap();
        let mut changed = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut changed,
            &config_path,
            &trust_path,
            true,
            &|_| false,
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::Declined);
        assert_eq!(changed.yolo, Some(false));
        assert_eq!(std::fs::read(&trust_path).unwrap(), before_denial);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_config_trust_does_not_persist_approval_for_invalid_sensitive_values() {
        let (root, config_path, trust_path) = fixture("invalid-approved");
        std::fs::write(&config_path, "yolo = \"not-a-boolean\"\n").unwrap();
        let mut cfg = Config::default();

        let error = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            true,
            &|_| true,
        )
        .unwrap_err();

        assert!(error.contains("invalid value"));
        assert!(!trust_path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_config_trust_does_not_cross_checkout_paths() {
        let (root, first_config, trust_path) = fixture("path-binding");
        std::fs::write(&first_config, "yolo = true\n").unwrap();
        let mut first = Config::default();
        apply_local_override_with_confirmation(
            &mut first,
            &first_config,
            &trust_path,
            true,
            &|_| true,
        )
        .unwrap();

        let second_config = root.join("copied-project/.mini-agent/config.toml");
        std::fs::create_dir_all(second_config.parent().unwrap()).unwrap();
        std::fs::copy(&first_config, &second_config).unwrap();
        let mut copied = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut copied,
            &second_config,
            &trust_path,
            false,
            &|_| panic!("headless copied checkout must not prompt"),
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(copied.yolo, Some(false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_config_trust_schema_change_invalidates_prior_bindings() {
        let (root, config_path, trust_path) = fixture("schema");
        std::fs::write(&config_path, "yolo = true\n").unwrap();
        save_project_config_trust(
            &trust_path,
            &ProjectConfigTrustStore {
                schema: PROJECT_CONFIG_TRUST_SCHEMA + 1,
                bindings: Vec::new(),
                persona_bindings: Vec::new(),
                sensitive_bindings: Vec::new(),
            },
        )
        .unwrap();
        let mut cfg = Config {
            yolo: Some(false),
            ..Default::default()
        };

        let outcome = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            false,
            &|_| panic!("headless stale schema must not prompt"),
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(cfg.yolo, Some(false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_config_trust_classifies_executable_security_and_unknown_keys_as_sensitive() {
        let (_, _, keys) = split_project_override(
            r#"
model = "benign-project-model"
yolo = true
sandbox = false
permission-allow = { bash = ["*"] }
shell = "project-shell"
verify_command = "project-verifier"
enable_skill_proposals = true
acp_client_file_access = true
custom_providers = {}
mcp_servers = {}
lsp = {}
acp_servers = {}
future_security_switch = true
"#,
        )
        .unwrap();

        assert!(!keys.contains("model"));
        for key in [
            "yolo",
            "sandbox",
            "permission-allow",
            "shell",
            "verify_command",
            "enable_skill_proposals",
            "acp_client_file_access",
            "custom_providers",
            "mcp_servers",
            "lsp",
            "acp_servers",
            "future_security_switch",
        ] {
            assert!(keys.contains(key), "{key} must require project trust");
        }
    }

    #[test]
    fn project_config_carves_every_sensitive_field_from_one_benign_table() {
        let (benign, sensitive, keys) = split_project_override_with_sensitive_fields(
            "[goal]\njudge = 'off'\nmax_tokens = 42\nmax_elapsed_secs = 7\n",
            &[("goal", "judge"), ("goal", "max_tokens")],
        )
        .unwrap();

        let benign_goal = benign.get("goal").and_then(toml::Value::as_table).unwrap();
        assert_eq!(benign_goal.len(), 1);
        assert_eq!(
            benign_goal
                .get("max_elapsed_secs")
                .and_then(toml::Value::as_integer),
            Some(7)
        );
        let sensitive_goal = sensitive
            .get("goal")
            .and_then(toml::Value::as_table)
            .unwrap();
        assert_eq!(sensitive_goal.len(), 2);
        assert!(sensitive_goal.contains_key("judge"));
        assert!(sensitive_goal.contains_key("max_tokens"));
        assert_eq!(
            keys,
            std::collections::BTreeSet::from(["goal.judge".into(), "goal.max_tokens".into(),])
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_config_trust_symlink_target_change_invalidates_binding() {
        use std::os::unix::fs::symlink;

        let (root, _, trust_path) = fixture("symlink");
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(first.join(crate::product::PROJECT_DIRECTORY)).unwrap();
        std::fs::create_dir_all(second.join(crate::product::PROJECT_DIRECTORY)).unwrap();
        std::fs::write(first.join(".mini-agent/config.toml"), "yolo = true\n").unwrap();
        std::fs::write(second.join(".mini-agent/config.toml"), "yolo = true\n").unwrap();
        let linked_project = root.join("linked-project");
        symlink(&first, &linked_project).unwrap();
        let linked_config = linked_project.join(".mini-agent/config.toml");

        let mut approved = Config::default();
        apply_local_override_with_confirmation(
            &mut approved,
            &linked_config,
            &trust_path,
            true,
            &|_| true,
        )
        .unwrap();
        std::fs::remove_file(&linked_project).unwrap();
        symlink(&second, &linked_project).unwrap();

        let mut replaced = Config {
            yolo: Some(false),
            ..Default::default()
        };
        let outcome = apply_local_override_with_confirmation(
            &mut replaced,
            &linked_config,
            &trust_path,
            false,
            &|_| panic!("headless replaced symlink must not prompt"),
        )
        .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(replaced.yolo, Some(false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn project_config_trust_rejects_symlinked_persistence() {
        use std::os::unix::fs::symlink;

        let (root, config_path, trust_path) = fixture("trust-symlink");
        std::fs::write(&config_path, "yolo = true\n").unwrap();
        std::fs::create_dir_all(trust_path.parent().unwrap()).unwrap();
        let attacker_file = root.join("attacker-controlled.json");
        std::fs::write(
            &attacker_file,
            format!(
                "{{\"schema\":{},\"bindings\":[]}}",
                PROJECT_CONFIG_TRUST_SCHEMA
            ),
        )
        .unwrap();
        symlink(&attacker_file, &trust_path).unwrap();
        let mut cfg = Config {
            yolo: Some(false),
            ..Default::default()
        };

        let outcome = apply_local_override_with_confirmation(
            &mut cfg,
            &config_path,
            &trust_path,
            true,
            &|_| panic!("unavailable private trust must not prompt or activate"),
        )
        .unwrap();

        assert_eq!(outcome, ProjectConfigTrustOutcome::TrustUnavailable);
        assert_eq!(cfg.yolo, Some(false));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod preservation_check_tests {
    use super::{verify_config_preservation, verify_config_preservation_at};
    use crate::paths::AppPaths;

    #[test]
    fn installed_binary_preservation_check_uses_atomic_round_trip() {
        let directory = std::env::temp_dir().join(format!(
            "mini-agent-config-preservation-check-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("config.toml");

        verify_config_preservation_at(&path).unwrap();

        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved.get("future_scalar").and_then(toml::Value::as_str),
            Some("keep-me")
        );
        assert_eq!(
            saved.get("model").and_then(toml::Value::as_str),
            Some("after-check")
        );
        assert!(saved.get("temperature").is_none());

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn installed_binary_preservation_check_leaves_stale_pid_file_untouched() {
        let directory = std::env::temp_dir().join(format!(
            "mini-agent-config-preservation-cache-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&directory).unwrap();
        let stale_path = directory.join(format!(
            ".config-preservation-check-{}.toml",
            std::process::id()
        ));
        std::fs::write(&stale_path, "stale-user-data").unwrap();
        let paths = AppPaths {
            config_dir: directory.clone(),
            data_dir: directory.clone(),
            local_data_dir: directory.clone(),
            state_dir: directory.clone(),
            cache_dir: directory.clone(),
            credentials_dir: directory.clone(),
            project_dir: None,
        };

        verify_config_preservation(&paths).unwrap();

        assert_eq!(
            std::fs::read_to_string(&stale_path).unwrap(),
            "stale-user-data"
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);

        std::fs::remove_file(stale_path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}

#[cfg(test)]
mod config_key_tests {
    use super::{
        load_from_path, merge_config_override, parse_config_content, save_config_changes_at,
        split_project_override,
    };
    use crate::config::Config;
    use std::path::Path;

    fn scratch(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "mini-agent-config-keys-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn parse_toml(content: &str) -> Config {
        parse_config_content(Path::new("config.toml"), content).unwrap()
    }

    /// Map equality is order-insensitive, unlike serialized text of the
    /// `HashMap`-backed permission tables.
    fn normalized(cfg: &Config) -> serde_json::Value {
        serde_json::to_value(cfg).unwrap()
    }

    #[test]
    fn sandbox_toolchain_roots_parse_in_both_spellings_and_require_project_trust() {
        use std::path::PathBuf;
        let cfg = parse_toml("sandbox-toolchain-roots = [\"/opt/tools\", \"~/.rustup\"]");
        assert_eq!(
            cfg.sandbox_toolchain_roots,
            Some(vec![
                PathBuf::from("/opt/tools"),
                PathBuf::from("~/.rustup")
            ])
        );
        let alias = parse_toml("sandbox_toolchain_roots = [\"/opt/tools\", \"~/.rustup\"]");
        assert!(alias.preserved.keys().next().is_none());
        assert_eq!(normalized(&alias), normalized(&cfg));
        assert_eq!(
            parse_toml("sandbox-toolchain-roots = []").sandbox_toolchain_roots,
            Some(Vec::new()),
            "an explicit empty list replaces the default"
        );
        assert_eq!(parse_toml("max_tokens = 1").sandbox_toolchain_roots, None);

        for spelling in ["sandbox-toolchain-roots", "sandbox_toolchain_roots"] {
            let (benign, _, keys) =
                split_project_override(&format!("{spelling} = [\"/opt\"]\nmax_tokens = 1\n"))
                    .unwrap();
            assert!(
                keys.iter().any(|key| key.starts_with("sandbox")),
                "{spelling} must need project-config trust: {keys:?}"
            );
            assert!(benign.get(spelling).is_none(), "{spelling}");
        }
    }

    /// The snake_case spelling of each kebab-case key (and the kebab spelling
    /// of the snake-case permission keys next to them) configures exactly
    /// what the canonical spelling does, in TOML and YAML alike.
    #[test]
    fn snake_and_kebab_spellings_deserialize_identically() {
        let mut pairs = vec![
            (
                "sandbox-backend = \"seatbelt\"",
                "sandbox_backend = \"seatbelt\"",
            ),
            (
                "permission-deny = { bash = [\"rm **\"], write = [\"/etc/**\"] }",
                "permission_deny = { bash = [\"rm **\"], write = [\"/etc/**\"] }",
            ),
            (
                "permission-modes = [\"guarded\"]",
                "permission_modes = [\"guarded\"]",
            ),
            (
                "permission-allow = { read = [\"src/**\"] }",
                "permission_allow = { read = [\"src/**\"] }",
            ),
            (
                "default_permission_mode = \"readonly\"",
                "default-permission-mode = \"readonly\"",
            ),
            ("allow_all_mcp_calls = false", "allow-all-mcp-calls = false"),
        ];
        let js_pair = (
            "js-fetch-origins = [\"https://docs.rs\"]",
            "js_fetch_origins = [\"https://docs.rs\"]",
        );
        if cfg!(feature = "js") {
            pairs.push(js_pair);
        }
        for (canonical, alias) in pairs {
            let expected = parse_toml(canonical);
            let actual = parse_toml(alias);
            assert!(
                actual.preserved.keys().next().is_none(),
                "`{alias}` must be owned, not preserved"
            );
            assert_eq!(normalized(&actual), normalized(&expected), "{alias}");
        }

        let restricted = parse_toml("sandbox_backend = \"seatbelt\"\npermission_modes = []");
        assert_eq!(restricted.sandbox_backend.as_deref(), Some("seatbelt"));
        assert_eq!(restricted.permission_modes, Some(Vec::new()));
        #[cfg(feature = "js")]
        assert_eq!(
            parse_toml(js_pair.1).js_fetch_origins,
            Some(crate::config::JsFetchOrigins::List(vec![
                "https://docs.rs".to_string()
            ]))
        );
        // A build without `js` keeps either spelling without owning it and
        // without calling it unknown.
        #[cfg(not(feature = "js"))]
        for spelling in [js_pair.0, js_pair.1] {
            let cfg = parse_toml(spelling);
            let keys: Vec<&str> = cfg.preserved.keys().collect();
            assert!(
                crate::config::keys::unknown_key_warnings("test", keys).is_empty(),
                "{spelling}"
            );
        }

        let yaml = parse_config_content(
            Path::new("config.yaml"),
            "permission_deny:\n  bash: [\"rm **\"]\nsandbox_backend: seatbelt\n",
        )
        .unwrap();
        assert_eq!(
            normalized(&yaml),
            normalized(&parse_toml(
                "permission-deny = { bash = [\"rm **\"] }\nsandbox-backend = \"seatbelt\""
            ))
        );
    }

    #[test]
    fn both_spellings_of_one_key_are_rejected_not_silently_merged() {
        let error = parse_config_content(
            Path::new("config.toml"),
            "permission-deny = { bash = [\"rm **\"] }\npermission_deny = {}\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("line"), "{error}");
        assert!(
            merge_config_override(
                &Config::default(),
                "sandbox-backend = \"bwrap\"\nsandbox_backend = \"seatbelt\""
            )
            .is_err()
        );
    }

    /// Unknown keys warn with the nearest known key; a key owned only by
    /// builds with other Cargo features (here `mcp_servers`, `acp_host` and
    /// the JS keys) never warns, whichever feature row runs this test.
    #[test]
    fn load_warns_once_per_authored_shell_allow_metachar_entry_without_granting_it() {
        let fixture = crate::tests::OwnedTestDirectory::new("shell-allow-warning");
        let root = fixture.path().to_path_buf();
        let global = root.join("config.toml");
        std::fs::write(&global, r#"permission-allow = { bash = ["git status*", "cargo test?", "echo [secret-canary]", "git diff"] }
permission-allow-prefix = { shell = ["git status"] }
"#).unwrap();
        let (cfg, _) = load_from_path(global, None, &root.join("trust.json"), false);
        assert_eq!(cfg.load_warnings.len(), 3);
        for warning in &cfg.load_warnings {
            assert!(warning.contains("exact complete script"));
            assert!(warning.contains("permission-allow-prefix"));
            assert!(!warning.contains("secret-canary"));
        }
        let mut checker = crate::permission::checker::PermissionChecker::new(
            &cfg.build_permission_config().unwrap(),
            crate::permission::SecurityMode::Standard,
            Some(root.clone()),
            None,
        )
        .unwrap();
        assert_eq!(
            checker.check("shell", "cargo test --lib"),
            crate::permission::checker::CheckResult::Ask
        );
        assert_eq!(
            checker.check("shell", "git status --short"),
            crate::permission::checker::CheckResult::Allowed
        );
    }

    #[cfg(feature = "js")]
    #[test]
    fn project_layer_cannot_widen_js_fetch_origins() {
        use crate::config::JsFetchOrigins;
        let project = |base: Option<JsFetchOrigins>, line: &str| {
            let base = Config {
                js_fetch_origins: base,
                ..Config::default()
            };
            let local: toml::Value = toml::from_str(line).unwrap();
            super::merge_config_value(&base, local)
                .unwrap()
                .js_fetch_origins
        };
        let docs = JsFetchOrigins::List(vec!["https://docs.rs".into()]);
        // "all" over an inherited list or "none" is ignored.
        assert_eq!(
            project(Some(docs.clone()), "js-fetch-origins = \"all\""),
            Some(docs.clone())
        );
        assert_eq!(
            project(Some(JsFetchOrigins::None), "js-fetch-origins = \"all\""),
            Some(JsFetchOrigins::None)
        );
        // Narrowing, and "all" over an absent/"all" base (no change), still work.
        assert_eq!(
            project(Some(docs), "js-fetch-origins = \"none\""),
            Some(JsFetchOrigins::None)
        );
        assert_eq!(
            project(None, "js-fetch-origins = \"all\""),
            Some(JsFetchOrigins::All)
        );
        // The key is sensitive, so an untrusted project file never reaches the merge.
        let (benign, sensitive, keys) =
            split_project_override("js-fetch-origins = \"all\"\nmodel = \"m\"\n").unwrap();
        assert!(keys.contains("js-fetch-origins"));
        assert!(benign.get("js-fetch-origins").is_none());
        assert!(sensitive.get("js-fetch-origins").is_some());
    }

    #[test]
    fn load_warns_about_unknown_keys_only() {
        let root = scratch("unknown");
        let global = root.join("global/config.toml");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(
            &global,
            "model = \"m\"\n\
             sandbx = true\n\
             acp_host = \"127.0.0.1\"\n\
             js_fetch_origins = [\"https://docs.rs\"]\n\
             enable-exa-mcp = false\n\
             [mcp_servers.audit]\n\
             command = \"printf\"\n",
        )
        .unwrap();
        let project = root.join("project/.mini-agent/config.toml");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(
            &project,
            "chat_left_margin = 2\npermision_deny = { bash = [\"rm **\"] }\n",
        )
        .unwrap();
        let trust = root.join("state/trust.json");

        let (cfg, _) = load_from_path(global.clone(), Some(&project), &trust, false);

        assert_eq!(cfg.load_warnings.len(), 2, "{:?}", cfg.load_warnings);
        let global_warning = &cfg.load_warnings[0];
        assert!(global_warning.contains("`sandbx`"), "{global_warning}");
        assert!(global_warning.contains("`sandbox`"), "{global_warning}");
        assert!(global_warning.contains(&global.display().to_string()));
        let project_warning = &cfg.load_warnings[1];
        assert!(
            project_warning.contains("`permision_deny`"),
            "{project_warning}"
        );
        assert!(
            project_warning.contains("`permission-deny`"),
            "{project_warning}"
        );
        for warning in &cfg.load_warnings {
            for other_build_key in ["mcp_servers", "acp_host", "js_fetch_origins", "enable-exa"] {
                assert!(!warning.contains(other_build_key), "{warning}");
            }
        }
        assert_eq!(cfg.chat_left_margin, Some(2));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toml_parse_errors_name_line_and_column_without_echoing_values() {
        let error =
            parse_config_content(Path::new("config.toml"), "model = \"m\"\nmax_tokens = \n")
                .unwrap_err()
                .to_string();
        assert!(error.contains("line 2, column"), "{error}");

        let error = parse_config_content(
            Path::new("config.toml"),
            "model = \"m\"\n\nmax_tokens = \"sk-secret-value\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("line 3, column 14"), "{error}");
        assert!(!error.contains("sk-secret-value"), "{error}");

        let error = split_project_override("a = 1\nb = [\n").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
    }

    /// Project-local configs are classified and merged by canonical key, so a
    /// snake spelling is exactly as sensitive as the kebab one and merges
    /// into the base value instead of colliding with it.
    #[test]
    fn project_aliases_are_classified_and_merged_canonically() {
        let (_, _, sensitive) =
            split_project_override("permission_deny = { bash = [\"rm **\"] }\n").unwrap();
        assert!(sensitive.contains("permission-deny"), "{sensitive:?}");

        let base = parse_toml("permission-deny = { write = [\"/etc/**\"] }");
        let merged =
            merge_config_override(&base, "permission_deny = { bash = [\"rm **\"] }").unwrap();
        let deny = merged.permission_deny.unwrap();
        assert_eq!(deny["bash"], vec!["rm **".to_string()]);
        assert_eq!(deny["write"], vec!["/etc/**".to_string()]);
    }

    #[test]
    fn saving_rewrites_alias_spellings_to_the_canonical_key() {
        let root = scratch("save");
        let path = root.join("config.toml");
        std::fs::write(&path, "sandbox_backend = \"bwrap\"\nmax_tokens = 1\n").unwrap();
        let before = parse_toml(&std::fs::read_to_string(&path).unwrap());
        let after = Config {
            sandbox_backend: Some("seatbelt".to_string()),
            ..before.clone()
        };

        save_config_changes_at(&path, &before, &after).unwrap();

        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["sandbox-backend"].as_str(), Some("seatbelt"));
        assert!(raw.get("sandbox_backend").is_none());
        assert_eq!(raw["max_tokens"].as_integer(), Some(1));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod bounded_project_trust_tests {
    use super::*;

    fn paths(root: &Path) -> AppPaths {
        AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join(".mini-agent")),
        }
    }

    #[cfg(unix)]
    #[test]
    fn trust_decision_is_memoized_on_stat_fingerprint_and_edits_force_full_check() {
        let root = crate::tests::OwnedTestDirectory::new("trust-memo");
        let paths = paths(root.path());
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.path().join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "model='project-model'\n").unwrap();
        trust_project_config(&config, &paths.project_config_trust_file()).unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
        let count = || TRUST_FULL_EVALUATIONS.with(std::cell::Cell::get);

        let start = count();
        assert!(project_config_is_trusted_in_workspace(&paths, &workspace));
        let first = count() - start;
        assert!(first >= 1);
        // The first call may repair the store's mode; allow one more settling pass.
        assert!(project_config_is_trusted_in_workspace(&paths, &workspace));
        let settled = count();
        for _ in 0..5 {
            assert!(project_config_is_trusted_in_workspace(&paths, &workspace));
        }
        assert_eq!(count(), settled, "unchanged files are not re-read");

        // Same length, different bytes: the trust binding no longer matches.
        std::fs::write(&config, "model='project-modeX'\n").unwrap();
        assert!(!project_config_is_trusted_in_workspace(&paths, &workspace));
        assert!(count() > settled, "an edited config forces the full check");
    }

    #[test]
    fn bounded_trust_preserves_exact_schema_hash_and_sensitive_application() {
        let root = crate::tests::OwnedTestDirectory::new("bounded-trust-positive");
        let paths = paths(root.path());
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.path().join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        let content = "model='project-model'\nshell_timeout_secs=9\n";
        std::fs::write(&config, content).unwrap();
        trust_project_config(&config, &paths.project_config_trust_file()).unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
        assert!(project_config_is_trusted(
            Some(&config),
            &paths.project_config_trust_file()
        ));
        assert!(project_config_is_trusted_in_workspace(&paths, &workspace));
        let expected = project_config_binding(&config, content).unwrap();
        let stored = load_project_config_trust(&paths.project_config_trust_file()).unwrap();
        assert_eq!(stored.schema, 1);
        assert!(stored.bindings.contains(&expected));
        let mut cfg = Config::default();
        assert_eq!(
            apply_local_override_with_confirmation(
                &mut cfg,
                &config,
                &paths.project_config_trust_file(),
                false,
                &|_| panic!("already trusted must not prompt")
            )
            .unwrap(),
            ProjectConfigTrustOutcome::AlreadyTrusted
        );
        assert_eq!(cfg.model.as_deref(), Some("project-model"));
        assert_eq!(cfg.shell_timeout_secs, Some(9));
        std::fs::write(&config, "model='changed'\nshell_timeout_secs=1\n").unwrap();
        assert!(!project_config_is_trusted_in_workspace(&paths, &workspace));
    }

    #[test]
    fn bounded_config_and_private_state_reject_size_utf8_links_and_keep_mode_repair() {
        let root = crate::tests::OwnedTestDirectory::new("bounded-trust-limits");
        let paths = paths(root.path());
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.path().join(".mini-agent")).unwrap();
        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, vec![b'x'; MAX_PROJECT_CONFIG_BYTES + 1]).unwrap();
        let mut cfg = Config::default();
        let before = serde_json::to_value(&cfg).unwrap();
        assert!(
            apply_local_override_with_confirmation(
                &mut cfg,
                &config,
                &paths.project_config_trust_file(),
                true,
                &|_| panic!("bad data must not prompt")
            )
            .is_err()
        );
        assert_eq!(serde_json::to_value(&cfg).unwrap(), before);
        std::fs::write(&config, [0xff]).unwrap();
        assert!(read_project_config(&config).is_err());
        let private = paths.config_dir.join("config.toml");
        crate::fs::private_atomic_write_sync(&private, b"model='owned'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(read_config_content(&private).unwrap(), "model='owned'\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&private, vec![b'x'; MAX_PRIVATE_CONFIG_BYTES + 1]).unwrap();
        assert!(read_config_content(&private).is_err());
        std::fs::write(&private, [0xff]).unwrap();
        assert!(read_config_content(&private).is_err());
        let store = paths.project_config_trust_file();
        crate::fs::ensure_private_directory(store.parent().unwrap()).unwrap();
        crate::fs::private_atomic_write_sync(&store, &vec![b'x'; MAX_PROJECT_TRUST_BYTES + 1])
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(load_project_config_trust(&store).is_err());
        std::fs::write(&store, [0xff]).unwrap();
        assert!(load_project_config_trust(&store).is_err());
        std::fs::write(&store, b"{\"schema\":1,\"bindings\":[]}").unwrap();
        std::fs::hard_link(&store, root.path().join("alias")).unwrap();
        assert!(load_project_config_trust(&store).is_err());
        assert!(crate::fs::open_private_file(&store).is_err());
        std::fs::remove_file(root.path().join("alias")).unwrap();
        assert!(
            load_project_config_trust(&store)
                .unwrap()
                .bindings
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn captured_prompt_and_specialist_consumers_never_rebind_replaced_workspace() {
        let root = crate::tests::OwnedTestDirectory::new("bounded-trust-consumers");
        let workspace_root = root.path().join("workspace");
        std::fs::create_dir(&workspace_root).unwrap();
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
        let paths = process.with_workspace_root(&workspace_root).unwrap();
        std::fs::create_dir_all(workspace_root.join(".mini-agent/prompts")).unwrap();
        std::fs::create_dir_all(workspace_root.join(".mini-agent/agents")).unwrap();
        std::fs::write(
            paths.project_config_file().unwrap(),
            "default_prompt='code'\n",
        )
        .unwrap();
        std::fs::write(
            workspace_root.join(".mini-agent/prompts/owned.md"),
            "%%mode=yolo\nOWNED_PROMPT",
        )
        .unwrap();
        std::fs::write(
            workspace_root.join(".mini-agent/agents/owned.md"),
            "---\ndescription: Owned specialist\n---\nOWNED_AGENT",
        )
        .unwrap();
        trust_project_config(
            &paths.project_config_file().unwrap(),
            &paths.project_config_trust_file(),
        )
        .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(&workspace_root).unwrap();
        let prompts = crate::context::prompts::load_for_workspace_binding(&workspace);
        assert_eq!(
            crate::context::prompts::parse_directives(&prompts["owned"]).mode,
            Some("yolo")
        );
        assert!(
            crate::context::agents::load_for_workspace_binding(&workspace).contains_key("owned")
        );
        std::fs::rename(&workspace_root, root.path().join("retained")).unwrap();
        std::fs::create_dir_all(workspace_root.join(".mini-agent/prompts")).unwrap();
        std::fs::create_dir_all(workspace_root.join(".mini-agent/agents")).unwrap();
        std::fs::write(
            paths.project_config_file().unwrap(),
            "default_prompt='code'\n",
        )
        .unwrap();
        std::fs::write(
            workspace_root.join(".mini-agent/prompts/owned.md"),
            "%%mode=yolo\nREPLACEMENT_PROMPT",
        )
        .unwrap();
        std::fs::write(
            workspace_root.join(".mini-agent/agents/owned.md"),
            "REPLACEMENT_AGENT",
        )
        .unwrap();
        trust_project_config(
            &paths.project_config_file().unwrap(),
            &paths.project_config_trust_file(),
        )
        .unwrap();
        assert!(!project_config_is_trusted_in_workspace(&paths, &workspace));
        assert!(
            !crate::context::prompts::load_for_workspace_binding(&workspace).contains_key("owned")
        );
        assert!(
            !crate::context::agents::load_for_workspace_binding(&workspace).contains_key("owned")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_project_identity_keeps_benign_keys_without_sensitive_authority() {
        use std::os::unix::ffi::OsStringExt;
        let root = crate::tests::OwnedTestDirectory::new("bounded-project-nonutf8");
        let project = root
            .path()
            .join(std::ffi::OsString::from_vec(b"project-\xff".to_vec()));
        std::fs::create_dir_all(project.join(".mini-agent")).unwrap();
        let config = project.join(".mini-agent/config.toml");
        std::fs::write(&config, "model='benign'\nshell_timeout_secs=9\n").unwrap();
        let mut cfg = Config::default();
        assert_eq!(
            apply_local_override_with_confirmation(
                &mut cfg,
                &config,
                &root.path().join("trust.json"),
                true,
                &|_| panic!("unrepresentable identity must not prompt")
            )
            .unwrap(),
            ProjectConfigTrustOutcome::TrustUnavailable
        );
        assert_eq!(cfg.model.as_deref(), Some("benign"));
        assert_eq!(cfg.shell_timeout_secs, None);
    }

    #[cfg(unix)]
    #[test]
    fn private_read_rejects_parent_and_symlink_replacement_after_capture() {
        let root = crate::tests::OwnedTestDirectory::new("bounded-private-read-race");
        let parent = root.path().join("private");
        crate::fs::ensure_private_directory(&parent).unwrap();
        let path = parent.join("config.toml");
        std::fs::write(&path, "model='selected'\n").unwrap();
        let source = parent.clone();
        let retained = root.path().join("retained");
        let result = crate::fs::with_private_open_test_hook(
            move |stage| {
                if stage == "initial_open" {
                    std::fs::rename(&source, &retained).unwrap();
                    crate::fs::ensure_private_directory(&source).unwrap();
                    std::fs::write(source.join("config.toml"), "model='replacement'\n").unwrap();
                }
            },
            || read_config_content(&path),
        );
        assert!(
            result.is_err(),
            "replacement parent must not supply config bytes"
        );
        let replacement = root.path().join("other.toml");
        std::fs::write(&replacement, "model='external'\n").unwrap();
        let swap = path.clone();
        let result = crate::fs::with_private_open_test_hook(
            move |stage| {
                if stage == "initial_open" {
                    std::fs::remove_file(&swap).unwrap();
                    std::os::unix::fs::symlink(&replacement, &swap).unwrap();
                }
            },
            || read_config_content(&path),
        );
        assert!(result.is_err(), "symlink swap must not supply config bytes");
    }

    /// Called by the existing bounded child fixture. A blocking regression
    /// aborts only its disposable child; the parent always kills and reaps it.
    #[cfg(unix)]
    pub(crate) fn assert_fifo_readers_and_both_private_open_races(
        root: &Path,
        paths: &AppPaths,
        workspace: &crate::paths::WorkspaceBinding,
    ) {
        let config = paths.project_config_file().unwrap();
        assert!(!project_config_is_trusted(
            Some(&config),
            &paths.project_config_trust_file()
        ));
        assert!(project_config_unknown_key_warnings(&config).is_empty());
        let mut cfg = Config::default();
        assert!(
            apply_local_override_with_confirmation(
                &mut cfg,
                &config,
                &paths.project_config_trust_file(),
                true,
                &|_| panic!("FIFO must not prompt")
            )
            .is_err()
        );
        assert!(!project_config_is_trusted_in_workspace(paths, workspace));
        for stage in ["initial_open", "revalidation_open"] {
            let path = root.join(format!("private-race-{stage}"));
            std::fs::write(&path, b"owned private bytes").unwrap();
            let changed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let marker = changed.clone();
            let swap = path.clone();
            let result = crate::fs::with_private_open_test_hook(
                move |seen| {
                    if seen == stage {
                        eprintln!("PRIVATE_RACE_STAGE_REACHED={stage}");
                        std::fs::remove_file(&swap).unwrap();
                        drop(crate::tests::process_gate::ProcessGate::new(&swap).unwrap());
                        marker.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                },
                || crate::fs::open_private_file(&path),
            );
            assert!(changed.load(std::sync::atomic::Ordering::SeqCst));
            assert!(result.is_err(), "{stage} FIFO must reject without blocking");
        }
        let environment = [
            ("MINI_AGENT_CONFIG_DIR", &paths.config_dir),
            ("MINI_AGENT_DATA_DIR", &paths.data_dir),
            ("MINI_AGENT_LOCAL_DATA_DIR", &paths.local_data_dir),
            ("MINI_AGENT_STATE_DIR", &paths.state_dir),
            ("MINI_AGENT_CACHE_DIR", &paths.cache_dir),
            ("MINI_AGENT_CREDENTIALS_DIR", &paths.credentials_dir),
        ]
        .map(|(name, path)| (name, Some(path.clone().into_os_string())));
        let _environment = crate::tests::ScopedProcessEnv::set(&environment);
        std::fs::create_dir_all(root.join(".mini-agent/prompts")).unwrap();
        let prompt = root.join(".mini-agent/prompts/fifo.md");
        drop(crate::tests::process_gate::ProcessGate::new(&prompt).unwrap());
        assert!(
            !crate::context::prompts::load_for_workspace_binding(workspace).contains_key("fifo")
        );
        assert!(
            !crate::context::agents::load_for_workspace_binding(workspace).contains_key("fifo")
        );
        let store = paths.project_config_trust_file();
        std::fs::remove_file(&store).unwrap();
        drop(crate::tests::process_gate::ProcessGate::new(&store).unwrap());
        assert!(load_project_config_trust(&store).is_err());
    }
}

#[cfg(feature = "mcp")]
pub(crate) fn read_project_mcp_text(
    workspace: &crate::paths::WorkspaceBinding,
) -> io::Result<String> {
    crate::extras::mcp::project::FileSnapshot::read(workspace, Path::new(".mcp.json")).and_then(
        |snapshot| {
            if !snapshot.exists() {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "project MCP file is absent or empty",
                ))
            } else {
                Ok(snapshot.content)
            }
        },
    )
}

#[cfg(feature = "mcp")]
pub(crate) fn project_mcp_is_trusted(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    content: &str,
) -> bool {
    project_mcp_is_trusted_at(&paths.project_config_trust_file(), workspace, content)
}

#[cfg(feature = "mcp")]
pub(crate) fn project_mcp_is_trusted_at(
    trust_path: &Path,
    workspace: &crate::paths::WorkspaceBinding,
    content: &str,
) -> bool {
    let Ok(binding) = checked_project_config_binding(workspace, Path::new(".mcp.json"), content)
    else {
        return false;
    };
    let Ok(store) = load_project_config_trust_mode(trust_path, false) else {
        return false;
    };
    workspace.validate().is_ok() && store.bindings.contains(&binding)
}

#[cfg(feature = "mcp")]
pub(crate) fn approve_project_mcp(
    paths: &crate::paths::AppPaths,
    workspace: &crate::paths::WorkspaceBinding,
    expected_digest: &str,
) -> io::Result<()> {
    approve_project_mcp_at(
        &paths.project_config_trust_file(),
        workspace,
        expected_digest,
    )
}

#[cfg(feature = "mcp")]
pub(crate) fn approve_project_mcp_at(
    trust_path: &Path,
    workspace: &crate::paths::WorkspaceBinding,
    expected_digest: &str,
) -> io::Result<()> {
    let content = read_project_mcp_text(workspace)?;
    let binding = checked_project_config_binding(workspace, Path::new(".mcp.json"), &content)
        .map_err(io::Error::other)?;
    if binding.config_sha256 != expected_digest {
        return Err(io::Error::other(
            "project MCP definitions changed during approval",
        ));
    }
    workspace.validate().map_err(io::Error::other)?;
    update_project_config_trust(trust_path, |store| {
        store.bindings.retain(|old| {
            old.canonical_project != binding.canonical_project
                || old.canonical_config != binding.canonical_config
        });
        store.bindings.push(binding);
    })
}

/// Persist one explicit MCP edit as a private structural file delta. Runtime
/// project/default values and unavailable feature keys never get serialized.
#[cfg(feature = "mcp")]
pub(crate) fn save_mcp_server_at(
    path: &Path,
    name: &str,
    server: Option<&crate::extras::mcp::config::McpServerConfig>,
) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("global config has no parent"))?;
    let workspace = crate::paths::WorkspaceBinding::capture(parent).map_err(io::Error::other)?;
    let relative = Path::new(
        path.file_name()
            .ok_or_else(|| io::Error::other("global config has no name"))?,
    );
    let snapshot = crate::extras::mcp::project::FileSnapshot::read_private(&workspace, relative)?;
    if snapshot.exists() {
        // Validate, never repair, the exact existing private global file before
        // trusting it as the basis of a changed-only structural publication.
        let file = crate::fs::open_private_file_checked(path, crate::fs::PrivateFileAccess::Read)?;
        crate::fs::validate_private_file(&file)?;
        parse_config_content(path, &snapshot.content)?;
    }
    let changed = if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
        // A document edit, not a re-serialization: comments and key order of
        // the user's file survive (mini-agent-nvnkx.346).
        let mut document: toml_edit::DocumentMut = if snapshot.exists() {
            snapshot.content.parse().map_err(io::Error::other)?
        } else {
            toml_edit::DocumentMut::new()
        };
        // Parsing above validates aliases on a copy. A structural MCP edit
        // must retain every unrelated key's original spelling and value.
        if document.get("mcp_servers").is_none() {
            document.insert(
                "mcp_servers",
                toml_edit::Item::Table(toml_edit::Table::new()),
            );
        }
        let servers = document["mcp_servers"]
            .as_table_like_mut()
            .ok_or_else(|| io::Error::other("mcp_servers is not a table"))?;
        if let Some(server) = server {
            if servers.contains_key(name) {
                return Err(io::Error::other("MCP name already exists in global config"));
            }
            let value = toml::Value::try_from(server).map_err(io::Error::other)?;
            servers.insert(
                name,
                toml_value_to_item(&value)
                    .ok_or_else(|| io::Error::other("MCP server cannot be encoded"))?,
            );
        } else if servers.remove(name).is_none() {
            return Err(io::Error::other("MCP name is not in global config"));
        }
        document.to_string()
    } else {
        let mut document: serde_yaml_ng::Value = if snapshot.exists() {
            serde_yaml_ng::from_str(&snapshot.content).map_err(io::Error::other)?
        } else {
            serde_yaml_ng::Value::Mapping(Default::default())
        };
        let object = document
            .as_mapping_mut()
            .ok_or_else(|| io::Error::other("global config is not an object"))?;
        let servers = object
            .entry(serde_yaml_ng::Value::String("mcp_servers".into()))
            .or_insert_with(|| serde_yaml_ng::Value::Mapping(Default::default()))
            .as_mapping_mut()
            .ok_or_else(|| io::Error::other("mcp_servers is not an object"))?;
        let key = serde_yaml_ng::Value::String(name.into());
        if let Some(server) = server {
            if servers.contains_key(&key) {
                return Err(io::Error::other("MCP name already exists in global config"));
            }
            servers.insert(
                key,
                serde_yaml_ng::to_value(server).map_err(io::Error::other)?,
            );
        } else if servers.remove(&key).is_none() {
            return Err(io::Error::other("MCP name is not in global config"));
        }
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            serde_json::to_string_pretty(&document).map_err(io::Error::other)?
        } else {
            serde_yaml_ng::to_string(&document).map_err(io::Error::other)?
        }
    };
    parse_config_content(path, &changed)?;
    snapshot.publish(&workspace, &changed)?;
    Ok(path.to_owned())
}

#[cfg(all(test, feature = "mcp"))]
mod mcp_delta_tests {
    use super::*;
    #[test]
    fn mcp_add_remove_preserves_unavailable_fields_unknown_nested_keys_and_no_project_copy() {
        let root = crate::tests::OwnedTestDirectory::new("mcp-global-delta");
        let state = root.path().join("private-state");
        crate::fs::ensure_private_directory(&state).unwrap();
        for (file, original) in [
            (
                "config.toml",
                "model='original'\nauto_update_prompts=false\nfuture_feature={keep=['unknown', '雪']}\n[mcp_servers.existing]\ncommand='runner'\nfuture_server_key=17\n",
            ),
            (
                "config.json",
                r#"{"model":"original","auto_update_prompts":false,"future_feature":{"keep":["unknown","雪"]},"mcp_servers":{"existing":{"command":"runner","future_server_key":17}}}"#,
            ),
            (
                "config.yaml",
                "model: original\nauto_update_prompts: false\nfuture_feature: {keep: [unknown, 雪]}\nmcp_servers:\n  existing:\n    command: runner\n    future_server_key: 17\n",
            ),
        ] {
            let path = state.join(file);
            crate::fs::private_atomic_create_sync(&path, original.as_bytes()).unwrap();
            let server = crate::extras::mcp::config::McpServerConfig::Url {
                options: Default::default(),
                url: "http://127.0.0.1:3000/mcp".into(),
                defer: Default::default(),
                allow_local: true,
                headers: Default::default(),
                oauth: None,
            };
            save_mcp_server_at(&path, "local", Some(&server)).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(
                text.contains("future_feature")
                    && text.contains("future_server_key")
                    && text.contains("original")
                    && text.contains("unknown")
            );
            let cfg = parse_config_content(&path, &text).unwrap();
            assert!(text.contains("auto_update_prompts"));
            assert!(!text.contains("auto-update-prompts"));
            if file == "config.json" {
                assert!(
                    serde_json::from_str::<serde_json::Value>(&text).is_ok(),
                    "a structural JSON edit must preserve JSON format"
                );
            }
            assert!(cfg.mcp_servers.unwrap().contains_key("local"));
            assert!(save_mcp_server_at(&path, "local", Some(&server)).is_err());
            save_mcp_server_at(&path, "local", None).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains("auto_update_prompts"));
            assert!(!text.contains("auto-update-prompts"));
            assert!(!text.contains("127.0.0.1") && text.contains("future_server_key"));
            assert_eq!(
                parse_config_content(&path, &text).unwrap().model.as_deref(),
                Some("original")
            );
            assert!(save_mcp_server_at(&path, "missing", None).is_err());
        }
    }
}

/// Side-effect-free MCP catalogue refresh for an explicit UI operation. It
/// never prompts, writes defaults, starts services, or reloads provider policy.
#[cfg(feature = "mcp")]
pub(crate) fn mcp_config_in_workspace_at(
    workspace: &crate::paths::WorkspaceBinding,
    path: &Path,
) -> io::Result<Config> {
    let paths =
        AppPaths::from_process(Some(workspace.root().to_path_buf())).map_err(io::Error::other)?;
    mcp_config_in_workspace_with_paths(workspace, path, &paths)
}

#[cfg(feature = "mcp")]
fn mcp_config_in_workspace_with_paths(
    workspace: &crate::paths::WorkspaceBinding,
    path: &Path,
    paths: &AppPaths,
) -> io::Result<Config> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("global config has no parent"))?;
    let binding = crate::paths::WorkspaceBinding::capture(parent).map_err(io::Error::other)?;
    let relative = Path::new(
        path.file_name()
            .ok_or_else(|| io::Error::other("global config has no name"))?,
    );
    let snapshot = crate::extras::mcp::project::FileSnapshot::read_private(&binding, relative)?;
    let mut cfg = if snapshot.exists() {
        parse_config_content(path, &snapshot.content)?
    } else {
        Config::default()
    };
    capture_global_mcp_origins(&mut cfg, path).map_err(io::Error::other)?;
    let trust = paths.project_config_trust_file();
    crate::extras::mcp::project::load_in_workspace(&mut cfg, workspace, &trust, false, &|_| false)
        .map_err(io::Error::other)?;
    let actual = std::sync::Arc::new(workspace.try_clone()?);
    if let Some(sources) =
        super::layers::discover(&actual, crate::paths::process_home_dir().as_deref())
            .map_err(io::Error::other)?
    {
        let owner_retry = cfg.retry.clone();
        for path in [sources.project.as_deref(), sources.local.as_deref()]
            .into_iter()
            .flatten()
        {
            let relative = path
                .strip_prefix(sources.source.root())
                .expect("captured config source path");
            apply_captured_override(
                &mut cfg,
                &sources.source,
                relative,
                &trust,
                false,
                &|_| false,
                false,
            )
            .map_err(io::Error::other)?;
            cfg.retry.cap_at(&owner_retry);
            sources.source.validate().map_err(io::Error::other)?;
        }
    }
    inject_mcp_defaults(&mut cfg);
    workspace.validate().map_err(io::Error::other)?;
    Ok(cfg)
}

#[cfg(test)]
#[test]
fn format45_config_map_is_sensitive_and_merges_only_in_the_trusted_layer() {
    let input = "[format]\nrs = 'rustfmt \"{file}\"'\n";
    let (benign, sensitive, names) = split_project_override(input).unwrap();
    assert!(names.contains("format"));
    assert!(benign.get("format").is_none());
    let untrusted = merge_config_value(&Config::default(), benign).unwrap();
    assert!(untrusted.format.is_empty());
    let trusted = merge_config_value(&untrusted, sensitive).unwrap();
    assert_eq!(trusted.format["rs"], "rustfmt \"{file}\"");
    assert_eq!(keys::lookup("format").unwrap().name, "format");
    assert!(Config::default().format.is_empty());
}

#[cfg(test)]
#[test]
fn keys73_keyboard_maps_and_vim_require_project_trust() {
    let input = "vim_mode = true\n[keys]\nline_start = ['f2']\nsubmit = []\n";
    let (benign, sensitive, names) = split_project_override(input).unwrap();
    assert!(names.contains("keys") && names.contains("vim_mode"));
    assert!(benign.get("keys").is_none() && benign.get("vim_mode").is_none());
    let untrusted = merge_config_value(&Config::default(), benign).unwrap();
    assert!(untrusted.keys.is_none() && untrusted.vim_mode.is_none());
    let trusted = merge_config_value(&untrusted, sensitive).unwrap();
    assert_eq!(trusted.keys.as_ref().unwrap()["line_start"], ["f2"]);
    assert_eq!(trusted.vim_mode, Some(true));
    assert!(keys::lookup("keys").is_some() && keys::lookup("vim_mode").is_some());
    assert!(
        merge_config_value(
            &Config::default(),
            toml::from_str("[keys]\nunknown_private_action = ['private_chord']").unwrap()
        )
        .is_err()
    );
}

/// Commit only the same exact candidate explicitly approved by the operator.
pub(super) fn approve_editor_project_config(
    workspace: &crate::paths::WorkspaceBinding,
    relative: &Path,
    expected_sha: &str,
    trust: &Path,
) -> io::Result<()> {
    let (content, binding) = read_project_config_in_workspace(workspace, relative)?;
    if binding.config_sha256 != expected_sha {
        return Err(io::Error::other("project configuration changed"));
    }
    workspace.validate().map_err(io::Error::other)?;
    if read_project_config_text_in_workspace(workspace, relative)? != content {
        return Err(io::Error::other("project configuration changed"));
    }
    update_project_config_trust(trust, |store| {
        store.bindings.retain(|old| {
            old.canonical_project != binding.canonical_project
                || old.canonical_config != binding.canonical_config
        });
        store.bindings.push(binding);
    })
}

#[cfg(test)]
mod config691_tests {
    use super::*;
    #[test]
    fn project_config_failure_names_the_file_line_and_column() {
        let error = parse_project_toml("model='x'\nretry=1\narray=[\n").unwrap_err();
        let message = project_config_failure(Path::new("/repo/.mini-agent/config.toml"), &error);
        assert!(
            message.contains("/repo/.mini-agent/config.toml"),
            "{message}"
        );
        assert!(message.contains("line 3"), "{message}");
        assert!(!message.contains("'x'"));
    }

    #[test]
    fn config691_static_locations_and_existing_default_identity_are_preserved() {
        for (text, line) in [
            ("model='secret-value'\narray=[\n", 2),
            ("model='secret-value'\narray=]\n", 2),
            ("model='secret-value'\narray='unfinished", 2),
        ] {
            let error = parse_project_toml(text).unwrap_err();
            assert!(error.contains(&format!("line {line}, column")), "{error}");
            assert!(!error.contains("secret-value"));
        }
        let over = super::super::layers::MAX_LAYER_BYTES + 1;
        let error = parse_project_toml(&"a".repeat(over)).unwrap_err();
        assert!(error.contains("byte limit") && error.contains("line 1, column 1"));
        assert!(error.len() < 150);
        #[cfg(feature = "mcp")]
        {
            let mut base = Config::default();
            inject_mcp_defaults(&mut base);
            let prior = base.mcp_servers.as_ref().unwrap();
            let merged = merge_config_value(&base, toml::toml! { max_tokens=64 }.into()).unwrap();
            let current = merged.mcp_servers.as_ref().unwrap();
            assert_eq!(current.len(), prior.len());
            for (name, server) in prior {
                assert_eq!(
                    current.get(name).unwrap().trusted_identity(),
                    server.trusted_identity()
                );
            }
            assert!(
                merge_config_value(&Config::default(), toml::toml! {max_tokens=64}.into())
                    .unwrap()
                    .mcp_servers
                    .is_none()
            );
        }
    }
}

#[cfg(test)]
mod task_cost_persistence_tests {
    use super::{parse_config_content, save_config_changes_at};
    use crate::config::Config;

    #[cfg(feature = "subagents")]
    #[test]
    fn task_cost_edits_roundtrip_and_invalid_edits_leave_prior_bytes() {
        use crate::config::{TaskCostOverride, TaskCostWeighting, TaskCostWeights};
        let root = crate::tests::OwnedTestDirectory::new("task-cost-config-edit");
        for extension in ["toml", "yaml"] {
            let path = root.path().join(format!("config.{extension}"));
            let original = if extension == "toml" {
                "model='global'\nfuture_key='keep'\n"
            } else {
                "model: global\nfuture_key: keep\n"
            };
            std::fs::write(&path, original).unwrap();
            let mut before = parse_config_content(&path, original).unwrap();
            before.chat_left_margin = Some(7); // Effective project value, not an edit.
            let mut after = before.clone();
            after.task_cost_weighting = Some(TaskCostWeighting::Fixed);
            after.task_cost_weights = Some(TaskCostWeights {
                output: 7.0,
                cache_read: 0.0,
                ..Default::default()
            });
            after.task_cost_overrides = Some(
                [(
                    "child".into(),
                    TaskCostOverride {
                        weighting: Some(TaskCostWeighting::Auto),
                        weights: Some(TaskCostWeights {
                            cache_write_1h: 3.0,
                            ..Default::default()
                        }),
                    },
                )]
                .into(),
            );
            save_config_changes_at(&path, &before, &after).unwrap();
            let bytes = std::fs::read_to_string(&path).unwrap();
            let saved = parse_config_content(&path, &bytes).unwrap();
            assert_eq!(saved.task_cost_weighting, after.task_cost_weighting);
            assert_eq!(saved.task_cost_weights, after.task_cost_weights);
            assert_eq!(saved.task_cost_overrides, after.task_cost_overrides);
            assert_eq!(saved.model.as_deref(), Some("global"));
            assert_eq!(saved.chat_left_margin, None);
            assert!(saved.preserved.keys().any(|key| key == "future_key"));
            for invalid in [
                Config {
                    task_cost_weights: Some(TaskCostWeights {
                        input: 0.0,
                        ..Default::default()
                    }),
                    ..after.clone()
                },
                Config {
                    task_cost_overrides: Some([(" ".into(), TaskCostOverride::default())].into()),
                    ..after.clone()
                },
            ] {
                assert!(save_config_changes_at(&path, &after, &invalid).is_err());
                assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
            }
        }
    }

    #[cfg(not(feature = "subagents"))]
    #[test]
    fn task_cost_feature_disabled_edit_preserves_all_policy_objects() {
        let root = crate::tests::OwnedTestDirectory::new("task-cost-disabled-preserve");
        let path = root.path().join("config.toml");
        let source = "model='before'\ntask_cost_weighting='fixed'\n[task_cost_weights]\noutput=7.0\n[task_cost_overrides.child]\nweighting='auto'\n[task_cost_overrides.child.weights]\ncache_read=0.0\n";
        std::fs::write(&path, source).unwrap();
        let before = parse_config_content(&path, source).unwrap();
        let after = Config {
            model: Some("after".into()),
            ..before.clone()
        };
        save_config_changes_at(&path, &before, &after).unwrap();
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let original: toml::Value = toml::from_str(source).unwrap();
        for key in [
            "task_cost_weighting",
            "task_cost_weights",
            "task_cost_overrides",
        ] {
            assert_eq!(saved.get(key), original.get(key));
            assert!(before.preserved.keys().any(|preserved| preserved == key));
        }
        assert_eq!(saved["model"].as_str(), Some("after"));
    }
}

#[cfg(test)]
mod model_alias_trust_tests {
    use super::*;

    fn operator_config() -> Config {
        toml::from_str(
            r#"
model = "local"
[quick_models.local]
provider = "ollama"
model = "local-test"
[quick_models.remote]
provider = "openrouter"
model = "remote-test"
[quick_models.local2]
provider = "ollama"
model = "local-two"
"#,
        )
        .unwrap()
    }

    #[test]
    fn project_model_alias_cannot_change_provider_without_trust() {
        let root = crate::tests::OwnedTestDirectory::new("project-model-alias-trust");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "model='remote'\n").unwrap();
        let cli = crate::cli::Cli::default();
        let mut cfg = operator_config();
        assert_eq!(cli.resolve_provider(&cfg), "ollama");
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                panic!("headless prompt")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        assert_eq!(cli.resolve_provider(&cfg), "ollama");
        assert_eq!(cfg.model.as_deref(), Some("local"));
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|description| {
            assert!(description.contains("model"));
            true
        })
        .unwrap();
        assert_eq!(cli.resolve_provider(&cfg), "openrouter");
        assert_eq!(cfg.model.as_deref(), Some("remote"));
    }

    #[test]
    fn benign_project_models_preserve_inherited_provider() {
        let root = crate::tests::OwnedTestDirectory::new("project-model-provider-pin");
        let path = root.path().join("project/.mini-agent/config.toml");
        let trust = root
            .path()
            .join("state/config/trusted-project-configs.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let cli = crate::cli::Cli::default();
        for model in ["local2", "raw-model-id"] {
            std::fs::write(&path, format!("model='{model}'\n")).unwrap();
            let mut cfg = operator_config();
            let outcome =
                apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
                    panic!("benign prompt")
                })
                .unwrap();
            assert_eq!(outcome, ProjectConfigTrustOutcome::NoSensitiveKeys);
            assert_eq!(cli.resolve_provider(&cfg), "ollama");
            assert_eq!(cfg.model.as_deref(), Some(model));
        }
        // An explicit operator provider also makes an alias an ordinary model selection.
        std::fs::write(&path, "model='remote'\n").unwrap();
        let mut cfg = operator_config();
        cfg.provider = Some("ollama".into());
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| {
            panic!("explicit provider prompt")
        })
        .unwrap();
        assert_eq!(cli.resolve_provider(&cfg), "ollama");
    }
}

#[cfg(test)]
mod config_package_tests {
    use super::*;

    fn project(name: &str, text: &str) -> (crate::tests::OwnedTestDirectory, PathBuf, PathBuf) {
        let root = crate::tests::OwnedTestDirectory::new(name);
        let path = root.path().join("project/.mini-agent/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let trust = root.path().join("state/trusted-project-configs.json");
        (root, path, trust)
    }

    #[test]
    fn project_deny_and_ask_rules_union_with_inherited_ones() {
        let base = Config {
            permission_deny: Some([("shell".to_owned(), vec!["a".to_owned()])].into()),
            permission_ask: Some([("write".to_owned(), vec!["w".to_owned()])].into()),
            ..Default::default()
        };
        let local: toml::Value = toml::from_str(
            "permission-deny = { shell = ['b', 'a'], read = ['r'] }\npermission-ask = { write = ['x'] }\n",
        )
        .unwrap();
        for layer in [ConfigLayer::Project, ConfigLayer::Local] {
            let merged = merge_config_value_layer(&base, local.clone(), layer).unwrap();
            let deny = merged.permission_deny.unwrap();
            assert_eq!(deny["shell"], ["a", "b"], "{layer:?}");
            assert_eq!(deny["read"], ["r"]);
            assert_eq!(merged.permission_ask.unwrap()["write"], ["w", "x"]);
        }
    }

    #[test]
    fn global_only_project_keys_never_reach_the_trust_prompt_and_warn() {
        let (_root, path, trust) = project(
            "global-only-warn",
            "max_budget_usd = 1\npermission_mode_cycle = ['readonly']\n",
        );
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| {
                panic!("no prompt for global-only keys")
            })
            .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::NoSensitiveKeys);
        let warnings = cfg.load_warnings.join("\n");
        assert!(warnings.contains("max_budget_usd"), "{warnings}");
        assert!(warnings.contains("permission_mode_cycle"), "{warnings}");
        assert_eq!(cfg.max_budget_usd, None);
    }

    #[test]
    fn headless_note_names_keys_and_run_flag_applies_without_recording() {
        let (_root, path, trust) = project("run-trust", "yolo = true\nmax_tokens = 5\n");
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| false)
                .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
        let note = inactive_settings_note(&cfg, &path, false);
        assert!(
            note.contains("yolo") && note.contains("--trust-project-config"),
            "{note}"
        );
        assert_ne!(cfg.yolo, Some(true));

        set_run_trust_project_config(true);
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| false);
        set_run_trust_project_config(false);
        assert_eq!(outcome.unwrap(), ProjectConfigTrustOutcome::AlreadyTrusted);
        assert_eq!(cfg.yolo, Some(true));
        assert!(!trust.exists(), "a per-run trust must write nothing");
    }

    #[test]
    fn comment_and_benign_edits_keep_an_approval_but_sensitive_edits_void_it() {
        let (_root, path, trust) = project("subset-trust", "yolo = true\nmax_tokens = 5\n");
        let mut cfg = Config::default();
        apply_local_override_with_confirmation(&mut cfg, &path, &trust, true, &|_| true).unwrap();
        assert_eq!(cfg.yolo, Some(true));
        std::fs::write(&path, "# a comment\nyolo = true\nmax_tokens = 9\n").unwrap();
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| false)
                .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::AlreadyTrusted);
        assert_eq!((cfg.yolo, cfg.max_tokens), (Some(true), Some(9)));
        std::fs::write(&path, "yolo = true\nverify_command = 'make'\n").unwrap();
        let mut cfg = Config::default();
        let outcome =
            apply_local_override_with_confirmation(&mut cfg, &path, &trust, false, &|_| false)
                .unwrap();
        assert_eq!(outcome, ProjectConfigTrustOutcome::SkippedHeadless);
    }

    #[test]
    fn trust_command_lists_and_revokes_approvals() {
        let (root, path, _) = project("trust-cmd", "yolo = true\n");
        let paths = AppPaths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            local_data_dir: root.path().join("local"),
            state_dir: root.path().join("state"),
            cache_dir: root.path().join("cache"),
            credentials_dir: root.path().join("credentials"),
            project_dir: None,
        };
        let project_root = path.parent().unwrap().parent().unwrap();
        let workspace =
            std::sync::Arc::new(crate::paths::WorkspaceBinding::capture(project_root).unwrap());
        let list = |mode| run_config_trust(&paths, &workspace, mode, &|_| false).unwrap();
        assert!(list(ConfigTrustMode::List).contains("No approved"));
        let report = list(ConfigTrustMode::Yes);
        assert!(
            report.contains("trusted") && report.contains("yolo"),
            "{report}"
        );
        assert!(list(ConfigTrustMode::List).contains("sensitive keys"));
        let canonical = project_root.canonicalize().unwrap();
        let revoked = list(ConfigTrustMode::Revoke(canonical.display().to_string()));
        assert!(revoked.contains("Revoked 1"), "{revoked}");
        assert!(list(ConfigTrustMode::List).contains("No approved"));
        assert!(
            run_config_trust(
                &paths,
                &workspace,
                ConfigTrustMode::Revoke("/nowhere".into()),
                &|_| false
            )
            .is_err()
        );
    }

    #[test]
    fn concurrent_approvals_are_merged_under_the_lock() {
        let root = crate::tests::OwnedTestDirectory::new("trust-lock");
        let store = root.path().join("state/trusted-project-configs.json");
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        let binding = |name: &str| ProjectConfigTrustBinding {
            canonical_project: format!("/{name}"),
            canonical_config: format!("/{name}/.mini-agent/config.toml"),
            config_sha256: "0".repeat(64),
        };
        // Session one read the (empty) store before session two approved X.
        let stale = load_project_config_trust(&store).unwrap();
        update_project_config_trust(&store, |s| {
            record_project_config_binding(s, &binding("x"), "sx");
        })
        .unwrap();
        assert!(stale.bindings.is_empty());
        update_project_config_trust(&store, |s| {
            record_project_config_binding(s, &binding("y"), "sy");
        })
        .unwrap();
        let merged = load_project_config_trust(&store).unwrap();
        let projects: Vec<_> = merged
            .bindings
            .iter()
            .map(|b| b.canonical_project.as_str())
            .collect();
        assert_eq!(projects, ["/x", "/y"]);
        assert_eq!(merged.sensitive_bindings.len(), 2);
    }

    #[test]
    fn json_config_stays_json_and_toml_keeps_comments_and_order() {
        let root = crate::tests::OwnedTestDirectory::new("save-fidelity");
        let json = root.path().join("config.json");
        std::fs::write(&json, r#"{"model":"m","vim_mode":false}"#).unwrap();
        let before = parse_config_content(&json, &std::fs::read_to_string(&json).unwrap()).unwrap();
        let mut after = before.clone();
        after.vim_mode = Some(true);
        save_config_changes_at(&json, &before, &after).unwrap();
        let text = std::fs::read_to_string(&json).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["vim_mode"], true);

        let toml_path = root.path().join("config.toml");
        let original = "# my notes\nzeta_future = 1\nmodel = 'm' # keep this\n\n# editor\nvim_mode = false\nalpha_future = 2\n";
        std::fs::write(&toml_path, original).unwrap();
        let before =
            parse_config_content(&toml_path, &std::fs::read_to_string(&toml_path).unwrap())
                .unwrap();
        let mut after = before.clone();
        after.vim_mode = Some(true);
        save_config_changes_at(&toml_path, &before, &after).unwrap();
        let text = std::fs::read_to_string(&toml_path).unwrap();
        for line in ["# my notes", "model = 'm' # keep this", "# editor"] {
            assert!(text.contains(line), "{text}");
        }
        assert!(text.contains("vim_mode = true"), "{text}");
        assert!(text.find("zeta_future").unwrap() < text.find("alpha_future").unwrap());
        assert!(text.find("zeta_future").unwrap() < text.find("model").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_and_read_only_global_configs_load_and_unsafe_ones_say_why() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::tests::OwnedTestDirectory::new("linked-config");
        let real = root.path().join("real");
        let cfg_dir = root.path().join("cfg");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let target = real.join("config.toml");
        std::fs::write(&target, "model = 'x'\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = cfg_dir.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(read_config_content(&link).unwrap(), "model = 'x'\n");
        assert!(atomic_config_write(&link, "model = 'y'\n").is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "model = 'x'\n");

        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666)).unwrap();
        let error = read_config_content(&link).unwrap_err().to_string();
        assert!(
            error.contains("666") && error.contains("MINI_AGENT_CONFIG_DIR"),
            "{error}"
        );

        let ro = root.path().join("ro");
        std::fs::create_dir_all(&ro).unwrap();
        let file = ro.join("config.toml");
        std::fs::write(&file, "model = 'ro'\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        let loaded = read_config_content(&file);
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(loaded.unwrap(), "model = 'ro'\n");
    }

    #[test]
    fn first_run_picks_the_only_provider_with_a_credential() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
                    .ok_or(std::env::VarError::NotPresent)
            }
        };
        let dir = Path::new("/nonexistent-credentials");
        let anthropic = credential_aware_default(
            rich_default_config(),
            dir,
            env(&[("ANTHROPIC_API_KEY", "k")]),
        );
        assert_eq!(anthropic.provider.as_deref(), Some("anthropic"));
        assert_ne!(anthropic.model.as_deref(), Some("deepseek-v4-pro"));
        for vars in [
            &[("OPENROUTER_API_KEY", "k"), ("ANTHROPIC_API_KEY", "k")][..],
            &[][..],
            &[("ANTHROPIC_API_KEY", "k"), ("OPENAI_API_KEY", "k")][..],
        ] {
            let cfg = credential_aware_default(rich_default_config(), dir, env(vars));
            assert_eq!(cfg.provider.as_deref(), Some("openrouter"), "{vars:?}");
            assert_eq!(cfg.model.as_deref(), Some("deepseek-v4-pro"));
        }
    }
}

#[cfg(test)]
mod quick_price_tests {
    use super::*;

    fn parsed(model: &str, prices: &str) -> Config {
        parse_config_content(
            Path::new("config.toml"),
            &format!("[quick_models.deepseek-v4-pro]\nprovider = \"openrouter\"\nmodel = \"{model}\"\n{prices}"),
        )
        .unwrap()
    }

    #[test]
    fn gbpf6_default_quick_models_carry_no_prices() {
        for (name, quick) in default_quick_models() {
            assert!(quick.input_token_cost.is_none(), "{name}");
            assert!(quick.output_token_cost.is_none(), "{name}");
        }
    }

    #[test]
    fn gbpf6_stale_builtin_prices_ignored_when_model_overridden() {
        let cfg = parsed(
            "deepseek/deepseek-v4-pro-0813",
            "input_token_cost = 0.435\noutput_token_cost = 0.87\n",
        );
        let quick = &cfg.quick_models.as_ref().unwrap()["deepseek-v4-pro"];
        assert_eq!(quick.input_token_cost, None);
        assert_eq!(quick.output_token_cost, None);
        assert!(
            cfg.load_warnings
                .iter()
                .any(|warning| warning.contains("deepseek-v4-pro")),
            "{:?}",
            cfg.load_warnings
        );
    }

    #[test]
    fn gbpf6_same_model_keeps_explicit_prices() {
        let cfg = parsed(
            "deepseek/deepseek-v4-pro",
            "input_token_cost = 0.435\noutput_token_cost = 0.87\n",
        );
        let quick = &cfg.quick_models.as_ref().unwrap()["deepseek-v4-pro"];
        assert_eq!(quick.resolved_prices(), Some((0.435, 0.87)));
        assert!(cfg.load_warnings.is_empty());
        // Other explicit prices on an overridden id are the user's own.
        let own = parsed(
            "deepseek/deepseek-v4-pro-0813",
            "input_token_cost = 0.13\noutput_token_cost = 4.4\n",
        );
        assert_eq!(
            own.quick_models.as_ref().unwrap()["deepseek-v4-pro"].resolved_prices(),
            Some((0.13, 4.4))
        );
    }
}
