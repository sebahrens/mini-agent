use crate::config::Config;
use crate::config::types::CustomProviderConfig;
use compact_str::CompactString;
use std::collections::HashMap;

fn custom_provider(provider_type: &str) -> CustomProviderConfig {
    CustomProviderConfig {
        provider_type: CompactString::new(provider_type),
        inherit_builtin_key: false,
        base_url: "https://gateway.example.com".to_string(),
        api_key_env: None,
        danger_accept_invalid_certs: None,
        api_style: None,
        headers: HashMap::new(),
        timeout_secs: None,
        connect_timeout_secs: None,
        stream_idle_timeout_secs: None,
        model: None,
        prompt_caching: false,
        model_prices: std::collections::HashMap::new(),
    }
}

#[test]
fn is_anthropic_native_builtin_providers() {
    let cfg = Config::default();
    assert!(cfg.is_anthropic_native("anthropic"));
    assert!(cfg.is_anthropic_native("Anthropic")); // case-insensitive
    for p in ["openai", "gemini", "google", "openrouter", "ollama"] {
        assert!(!cfg.is_anthropic_native(p), "{p} is not anthropic-native");
    }
}

#[test]
fn is_anthropic_native_resolves_custom_provider_type() {
    // A custom gateway named anything but routing through the Anthropic-native
    // protocol must be treated as anthropic-native (so cache fields are added),
    // while an OpenAI-style gateway must not.
    let mut providers = HashMap::new();
    providers.insert("my-claude-proxy".to_string(), custom_provider("anthropic"));
    providers.insert("my-oai-gateway".to_string(), custom_provider("openai"));
    let cfg = Config {
        custom_providers: Some(providers),
        ..Config::default()
    };
    assert!(cfg.is_anthropic_native("my-claude-proxy"));
    assert!(!cfg.is_anthropic_native("my-oai-gateway"));
    // Unknown name with no custom entry falls back to the literal kind.
    assert!(!cfg.is_anthropic_native("totally-unknown"));
}

#[test]
fn mid_turn_threshold_defaults_when_unset() {
    let cfg = Config::default();
    assert_eq!(
        cfg.resolve_mid_turn_compact_threshold(),
        Some(crate::config::DEFAULT_MID_TURN_COMPACT_THRESHOLD)
    );
}

// mini-agent-m8wyy: byte pressure arms the mid-turn boundary even when the
// token threshold is switched off with 0.
#[test]
fn byte_pressure_arms_mid_turn_trigger_when_token_threshold_is_disabled() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(0.0),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_trigger_threshold(false), None);
    assert_eq!(
        cfg.resolve_mid_turn_trigger_threshold(true),
        Some(f64::MIN_POSITIVE)
    );
    let on = Config::default();
    assert_eq!(
        on.resolve_mid_turn_trigger_threshold(false),
        on.resolve_mid_turn_compact_threshold()
    );
}

#[test]
fn mid_turn_threshold_valid_value_passes_through() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(0.80),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(0.80));
}

#[test]
fn mid_turn_threshold_upper_bound_inclusive() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(1.0),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(1.0));
}

#[test]
fn mid_turn_threshold_out_of_range_disables_mid_turn_compaction() {
    // Zero is the documented opt-out; negatives and >1 are nonsense. All
    // disable the mid-turn trigger rather than wedging the agent.
    for bad in [0.0, -0.1, 1.5, 2.0] {
        let cfg = Config {
            mid_turn_compact_threshold: Some(bad),
            ..Config::default()
        };
        assert_eq!(
            cfg.resolve_mid_turn_compact_threshold(),
            None,
            "threshold {bad} should disable mid-turn compaction"
        );
    }
}

#[test]
fn compact_enabled_defaults_true_and_explicit_false_is_honored() {
    assert!(Config::default().resolve_compact_enabled());
    let disabled = Config {
        compact_enabled: Some(false),
        ..Config::default()
    };
    assert!(!disabled.resolve_compact_enabled());
}

#[test]
fn show_reasoning_defaults_collapsed() {
    assert!(Config::default().resolve_show_reasoning());
    assert_eq!(
        Config::default().resolve_reasoning_display(),
        crate::config::ReasoningDisplay::Collapsed
    );
}

#[test]
fn show_reasoning_can_be_disabled() {
    let cfg = Config {
        show_reasoning: Some(false),
        ..Config::default()
    };
    assert!(!cfg.resolve_show_reasoning());
}

#[test]
fn reasoning_display_preserves_legacy_preferences_and_roundtrips_explicit_modes() {
    use crate::config::ReasoningDisplay;
    let legacy: Config = toml::from_str("show_reasoning = true").unwrap();
    assert_eq!(legacy.resolve_reasoning_display(), ReasoningDisplay::Full);
    for mode in [
        ReasoningDisplay::Off,
        ReasoningDisplay::Collapsed,
        ReasoningDisplay::Full,
    ] {
        let cfg = Config {
            show_reasoning: Some(false),
            reasoning_display: Some(mode),
            ..Config::default()
        };
        let restored: Config = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(restored.resolve_reasoning_display(), mode);
        assert_eq!(
            restored.resolve_show_reasoning(),
            mode != ReasoningDisplay::Off
        );
    }
    assert_eq!(
        ReasoningDisplay::Off.next().next().next(),
        ReasoningDisplay::Off
    );
    assert!(toml::from_str::<Config>("reasoning_display = 'arbitrary'").is_err());
}

#[test]
fn context_exhausted_report_math() {
    // window 20000, threshold 0.80 -> ceiling 16000.
    // prompt 18000 -> 90% of window, overflow 18000 - 16000 = 2000.
    let lines = crate::ui::context_exhausted_report(18_000, 0.80, 20_000, 8_192, 6_000);
    let joined = lines.join("\n");
    assert!(
        joined.contains("context window .............. 20000 tokens"),
        "{joined}"
    );
    assert!(joined.contains("16000 tokens  (80% of window)"), "{joined}");
    assert!(joined.contains("18000 tokens  (90% of window)"), "{joined}");
    assert!(
        joined.contains("overflow above ceiling ...... 2000 tokens"),
        "{joined}"
    );
    assert!(
        joined.contains("reserved for response ....... 8192 tokens"),
        "{joined}"
    );
    assert!(
        joined.contains("kept-recent budget .......... 6000 tokens"),
        "{joined}"
    );
    // Guidance references the actual pressure and the floor the KV cache must hold.
    assert!(
        joined.contains("raise mid_turn_compact_threshold above 90%"),
        "{joined}"
    );
    assert!(joined.contains("hold 18000+ tokens"), "{joined}");
}

#[test]
fn catalog_context_window_reads_known_model() {
    // deepseek-v4-pro is a 1M-context model in the baked openrouter catalog.
    assert_eq!(
        Config::catalog_context_window("openrouter", "deepseek/deepseek-v4-pro"),
        Some(1_048_576)
    );
}

#[test]
fn catalog_context_window_none_for_unknown() {
    assert!(Config::catalog_context_window("openrouter", "no/such-model").is_none());
    // Providers without a baked catalog (custom gateways, ollama) return None.
    assert!(Config::catalog_context_window("ollama", "llama3.1").is_none());
}

#[test]
fn resolve_context_window_prefers_config_pin_over_catalog() {
    let cfg: Config = serde_json::from_str(r#"{ "context_window": 128000 }"#).unwrap();
    let qm = std::collections::HashMap::new();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        128_000
    );
    // Without a pin, the catalog's 1M wins.
    let cfg = Config::default();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        1_048_576
    );
}

#[test]
fn resolve_context_window_from_quick_model() {
    let mut qm = std::collections::HashMap::new();
    qm.insert(
        "test".to_string(),
        crate::config::types::QuickModelConfig {
            provider: compact_str::CompactString::new("openrouter"),
            model: compact_str::CompactString::new("deepseek/deepseek-chat"),
            input_token_cost: Some(0.0),
            output_token_cost: Some(0.0),
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: Some(64_000),
        },
    );
    let cfg = Config::default();
    // Quick model's 64k wins over the baked catalog value for deepseek-chat.
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm),
        64_000
    );
    // Global config pin still wins over quick model.
    let cfg: Config = serde_json::from_str(r#"{ "context_window": 32000 }"#).unwrap();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm),
        32_000
    );
    // Quick model with context_window: None falls through to the catalog.
    qm.get_mut("test").unwrap().context_window = None;
    let cfg = Config::default();
    let cw = cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm);
    assert_eq!(
        cw,
        Config::catalog_context_window("openrouter", "deepseek/deepseek-chat").unwrap()
    );
}

// ── YAML config reader (replaces the former JSON reader) ───────────────
//
// The on-disk config may be TOML or YAML. YAML is a strict superset of JSON,
// so legacy `config.json` files parse transparently through the YAML reader.
// These tests pin that contract: YAML parsing, the JSON-superset guarantee,
// round-tripping of `serde_json::Value` fields (extra_body / permission), and
// the filename resolution priority.

#[test]
fn yaml_reader_parses_config() {
    let yaml = r#"provider: openrouter
model: deepseek/deepseek-v4-flash
max_tokens: 16384
temperature: 0.7
context_window: 128000
compact_enabled: true
default_prompt: code
show_tool_details: 3
permission-modes: ["guarded", "standard", "yolo"]
mid_turn_compact_threshold: 0.80
quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
custom_providers:
  local-vllm:
    provider_type: openai
    base_url: http://localhost:8000/v1
    api_key_env: VLLM_API_KEY
permission:
  '*': ask
  read: allow
  bash:
    'cargo test': allow
    'rm **': deny
"#;
    let cfg: Config = serde_yaml_ng::from_str(yaml).unwrap();
    assert_eq!(cfg.provider.as_deref(), Some("openrouter"));
    assert_eq!(cfg.model.as_deref(), Some("deepseek/deepseek-v4-flash"));
    assert_eq!(cfg.max_tokens, Some(16384));
    assert_eq!(cfg.temperature, Some(0.7));
    assert_eq!(cfg.context_window, Some(128000));
    assert_eq!(cfg.compact_enabled, Some(true));
    assert_eq!(cfg.default_prompt.as_deref(), Some("code"));
    assert_eq!(cfg.mid_turn_compact_threshold, Some(0.80));
    match cfg.show_tool_details {
        Some(crate::config::ShowToolDetails::Lines(3)) => {}
        other => panic!("unexpected show_tool_details: {other:?}"),
    }
    assert_eq!(
        cfg.permission_modes.as_deref(),
        Some(
            &[
                "guarded".to_string(),
                "standard".to_string(),
                "yolo".to_string()
            ][..]
        )
    );
    let qm = cfg.quick_models.expect("quick_models");
    let fast = qm.get("fast").expect("fast model");
    assert_eq!(fast.provider.as_str(), "openai");
    assert_eq!(fast.model.as_str(), "gpt-4o-mini");
    let cps = cfg.custom_providers.expect("custom_providers");
    let vllm = cps.get("local-vllm").expect("local-vllm provider");
    assert_eq!(vllm.base_url, "http://localhost:8000/v1");
    assert_eq!(vllm.api_key_env.as_deref(), Some("VLLM_API_KEY"));
    assert_eq!(
        cfg.permission,
        Some(serde_json::json!({
            "*": "ask",
            "read": "allow",
            "bash": { "cargo test": "allow", "rm **": "deny" }
        }))
    );
}

#[test]
fn yaml_reader_accepts_plain_json_superset() {
    // YAML is a superset of JSON: a plain JSON config must parse through the
    // YAML reader identically to the equivalent YAML.
    let json = r#"{
      "provider": "openrouter",
      "model": "deepseek/deepseek-v4-flash",
      "max_tokens": 16384,
      "compact_enabled": true,
      "quick_models": {
        "fast": { "provider": "openai", "model": "gpt-4o-mini" }
      },
      "permission": { "*": "ask", "read": "allow" }
    }"#;
    let from_json: Config = serde_yaml_ng::from_str(json).unwrap();

    let yaml = r#"provider: openrouter
model: deepseek/deepseek-v4-flash
max_tokens: 16384
compact_enabled: true
quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
permission:
  '*': ask
  read: allow
"#;
    let from_yaml: Config = serde_yaml_ng::from_str(yaml).unwrap();

    assert_eq!(from_json.provider, from_yaml.provider);
    assert_eq!(from_json.model, from_yaml.model);
    assert_eq!(from_json.max_tokens, from_yaml.max_tokens);
    assert_eq!(from_json.compact_enabled, from_yaml.compact_enabled);
    let jf = from_json
        .quick_models
        .as_ref()
        .and_then(|m| m.get("fast"))
        .expect("json fast model");
    let yf = from_yaml
        .quick_models
        .as_ref()
        .and_then(|m| m.get("fast"))
        .expect("yaml fast model");
    assert_eq!(jf.provider.as_str(), yf.provider.as_str());
    assert_eq!(jf.model.as_str(), yf.model.as_str());
    assert_eq!(from_json.permission, from_yaml.permission);
}

#[test]
fn yaml_round_trips_serde_json_value_fields() {
    // `extra_body` and `permission` are typed as `serde_json::Value`; ensure
    // they survive a YAML serialize/deserialize round trip intact.
    let cfg = Config {
        provider: Some(CompactString::new("openrouter")),
        extra_body: Some(serde_json::json!({ "plugins": { "preset": "quality" } })),
        permission: Some(serde_json::json!({ "*": "ask", "read": "allow" })),
        ..Config::default()
    };
    let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
    let back: Config = serde_yaml_ng::from_str(&yaml).unwrap();
    assert_eq!(back.provider, cfg.provider);
    assert_eq!(back.extra_body, cfg.extra_body);
    assert_eq!(back.permission, cfg.permission);
}

#[test]
fn malformed_permission_objects_report_the_field_and_tool_path() {
    let cfg = Config {
        permission: Some(serde_json::json!({
            "read": {"src/**": ["allow"]}
        })),
        ..Config::default()
    };

    let error = cfg.build_permission_config().unwrap_err().to_string();
    assert!(error.contains("permission"), "{error}");
    assert!(error.contains("read"), "{error}");
    assert!(error.contains("src/**"), "{error}");
}

#[test]
fn malformed_external_directory_objects_report_the_pattern_path() {
    let cfg = Config {
        permission: Some(serde_json::json!({
            "external_directory": {"/private/**": ["allow"]}
        })),
        ..Config::default()
    };

    let error = cfg.build_permission_config().unwrap_err().to_string();
    assert!(error.contains("permission"), "{error}");
    assert!(error.contains("external_directory"), "{error}");
    assert!(error.contains("/private/**"), "{error}");
}

#[test]
fn unknown_permission_tool_is_rejected_instead_of_discarded() {
    for field in ["permission", "permission-regex"] {
        let mut cfg = Config::default();
        let malformed = serde_json::json!({
            "writ": {"secrets/**": "deny"}
        });
        if field == "permission" {
            cfg.permission = Some(malformed);
        } else {
            cfg.permission_regex = Some(malformed);
        }

        let error = cfg.build_permission_config().unwrap_err().to_string();
        assert!(error.contains(field), "{error}");
        assert!(error.contains("writ"), "{error}");
        assert!(error.contains("unsupported permission tool"), "{error}");
    }
}

#[test]
fn unknown_legacy_permission_entry_tool_is_rejected_instead_of_discarded() {
    for field in ["permission-allow", "permission-ask", "permission-deny"] {
        let mut cfg = Config::default();
        let entries = Some(HashMap::from([(
            "writ".to_string(),
            vec!["secrets/**".to_string()],
        )]));
        match field {
            "permission-allow" => cfg.permission_allow = entries,
            "permission-ask" => cfg.permission_ask = entries,
            "permission-deny" => cfg.permission_deny = entries,
            _ => unreachable!(),
        }

        let error = cfg.build_permission_config().unwrap_err().to_string();
        assert!(error.contains(field), "{error}");
        assert!(error.contains("writ"), "{error}");
        assert!(error.contains("unsupported permission tool"), "{error}");
    }
}

#[test]
fn simple_shell_allow_is_rejected_instead_of_silently_matching_nothing() {
    for field in ["permission", "permission-regex"] {
        for tool in ["bash", "shell"] {
            let mut cfg = Config::default();
            let value = serde_json::json!({(tool): "allow"});
            if field == "permission" {
                cfg.permission = Some(value);
            } else {
                cfg.permission_regex = Some(value);
            }

            let error = cfg.build_permission_config().unwrap_err().to_string();
            assert!(error.contains(field), "{error}");
            assert!(error.contains(tool), "{error}");
            assert!(error.contains("exact complete script"), "{error}");
        }
    }
}

#[test]
fn yaml_round_trips_scalar_and_nested_fields() {
    let cfg = Config {
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek/deepseek-v4-flash")),
        max_tokens: Some(16384),
        context_window: Some(128000),
        compact_enabled: Some(true),
        default_prompt: Some(CompactString::new("code")),
        ..Config::default()
    };
    let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
    // The emitter produces block-style YAML, not JSON flow braces.
    assert!(!yaml.trim_start().starts_with('{'));
    let back: Config = serde_yaml_ng::from_str(&yaml).unwrap();
    assert_eq!(back.provider, cfg.provider);
    assert_eq!(back.model, cfg.model);
    assert_eq!(back.max_tokens, cfg.max_tokens);
    assert_eq!(back.context_window, cfg.context_window);
    assert_eq!(back.compact_enabled, cfg.compact_enabled);
    assert_eq!(back.default_prompt, cfg.default_prompt);
}

#[test]
fn config_cross_feature_round_trip() {
    use std::path::Path;

    use crate::config::load::{parse_config_content, serialize_config_content};

    let fixture = r#"
model = "original-model"
temperature = 0.7
future_scalar = "keep-me"
future_integer = 9223372036854775000
future_datetime = 2026-07-30T12:34:56Z
future_array = [1, "two", true]
enable-exa-mcp = false
enable-context7-mcp = true
enable-grepapp-mcp = false
wt-auto-merge = true
wt-base-dir = "/tmp/worktrees"
wt-force = true
task_max_turns = 17
task_max_prompts = 5
task_max_concurrency = 2
task_max_output_bytes = 4096
task_max_cost_units = 12345
task_timeout_secs = 90
task_enabled = true
subagent_model = "sub-model"
subagent_provider = "sub-provider"
acp_host = "127.0.0.1"
acp_port = 7243

[subagents]
allow_write = true

[future_table]
nested = { flag = true, values = [3, 4] }

[mcp_servers.audit]
command = "printf"
args = ["ready"]
env = { MODE = "audit" }

[acp_servers.worker]
type = "stdio"

[lsp]
enabled = true

[lsp.servers.rust]
command = "rust-analyzer"
args = []
extensions = [".rs"]
env = {}
inherit_env = []
network = "inherit"
disabled = false

[advisor]
enabled = true
model = "advisor-model"
max_uses = 4
human_handoff = false
advisor_kilobytes_limit = 128
"#;
    let path = Path::new("config.toml");
    let before: toml::Value = toml::from_str(fixture).unwrap();
    let mut cfg = parse_config_content(path, fixture).unwrap();

    cfg.model = Some(CompactString::new("updated-model"));
    cfg.temperature = None;

    let serialized = serialize_config_content(path, &cfg).unwrap();
    let after: toml::Value = toml::from_str(&serialized).unwrap();

    assert_eq!(
        after.get("model").and_then(toml::Value::as_str),
        Some("updated-model")
    );
    assert!(
        after.get("temperature").is_none(),
        "deleting an owned field must not resurrect its preserved input value"
    );
    for key in [
        "future_scalar",
        "future_integer",
        "future_datetime",
        "future_array",
        "future_table",
        "enable-exa-mcp",
        "enable-context7-mcp",
        "enable-grepapp-mcp",
        "wt-auto-merge",
        "wt-base-dir",
        "wt-force",
        "task_max_turns",
        "task_max_prompts",
        "task_max_concurrency",
        "task_max_output_bytes",
        "task_max_cost_units",
        "task_timeout_secs",
        "task_enabled",
        "subagent_model",
        "subagent_provider",
        "subagents",
        "mcp_servers",
        "acp_servers",
        "acp_host",
        "acp_port",
        "lsp",
        "advisor",
    ] {
        assert_eq!(
            after.get(key),
            before.get(key),
            "cross-feature value changed for {key}"
        );
    }

    let reloaded = parse_config_content(path, &serialized).unwrap();
    assert_eq!(reloaded.model.as_deref(), Some("updated-model"));
    assert_eq!(reloaded.temperature, None);
    #[cfg(feature = "subagents")]
    assert!(reloaded.subagents.as_ref().unwrap().allow_write);
}

#[test]
fn advisor_failure_threshold_round_trip_preserves_explicit_values_and_absence() {
    use crate::config::load::{parse_config_content, serialize_config_content};
    let path = std::path::Path::new("config.toml");
    for threshold in [None, Some(0), Some(3), Some(500)] {
        let mut source = String::from("[advisor]\nenabled = true\n");
        if let Some(value) = threshold {
            source.push_str(&format!("failure_threshold = {value}\n"));
        }
        let config = parse_config_content(path, &source).unwrap();
        let saved = serialize_config_content(path, &config).unwrap();
        let table: toml::Value = toml::from_str(&saved).unwrap();
        assert_eq!(
            table["advisor"]
                .get("failure_threshold")
                .map(|v| v.as_integer().unwrap()),
            threshold
        );
    }
}

#[test]
fn malformed_owned_config_field_still_fails_closed() {
    use std::path::Path;

    let error = crate::config::load::parse_config_content(
        Path::new("config.toml"),
        "max_tokens = \"many\"",
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

// `pick_existing` is pure (no env/global state), so this priority test is
// hermetic and safe to run in parallel with everything else.
#[test]
fn config_candidate_priority_toml_yaml_yml_legacy_json() {
    use crate::config::load::pick_existing;

    let dir = std::env::temp_dir().join(format!("zs_cfgtest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let name = |p: std::path::PathBuf| p.file_name().unwrap().to_str().unwrap().to_string();

    // Nothing exists yet -> defaults to the preferred config.toml path.
    assert_eq!(name(pick_existing(&dir)), "config.toml");

    // Legacy config.json is still discovered (parsed via the YAML reader, since
    // YAML is a superset of JSON).
    std::fs::write(dir.join("config.json"), "{}").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.json");

    // .yml outranks legacy .json.
    std::fs::write(dir.join("config.yml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yml");
    let _ = std::fs::remove_file(dir.join("config.yml"));

    // .yaml outranks legacy .json.
    std::fs::write(dir.join("config.yaml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yaml");

    // .yaml also outranks .yml when both exist.
    std::fs::write(dir.join("config.yml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yaml");

    // .toml outranks every other candidate.
    std::fs::write(dir.join("config.toml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.toml");

    let _ = std::fs::remove_dir_all(&dir);
}

use crate::config::merge_config_override;

#[test]
fn local_override_replaces_scalar() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "model = \"local-model\"").unwrap();
    assert_eq!(merged.model.as_deref(), Some("local-model"));
}

#[test]
fn local_override_keeps_unset_keys() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        temperature: Some(0.7),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "temperature = 0.2").unwrap();
    assert_eq!(merged.model.as_deref(), Some("global-model"));
    assert_eq!(merged.temperature, Some(0.2));
}

#[test]
fn local_override_merges_maps_per_key() {
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-global".to_string());
    keys.insert("gemini".to_string(), "gm-global".to_string());
    let base = Config {
        api_keys: Some(keys),
        ..Config::default()
    };
    let local = r#"
[api_keys]
gemini = "gm-local"
anthropic = "sk-ant-local"
"#;
    let merged = merge_config_override(&base, local).unwrap();
    let keys = merged.api_keys.unwrap();
    // Untouched key kept, existing key replaced, new key added.
    assert_eq!(keys.get("openai").map(String::as_str), Some("sk-global"));
    assert_eq!(keys.get("gemini").map(String::as_str), Some("gm-local"));
    assert_eq!(
        keys.get("anthropic").map(String::as_str),
        Some("sk-ant-local")
    );
}

#[test]
fn local_override_arrays_replace() {
    let base = Config {
        permission_modes: Some(vec!["a".to_string(), "b".to_string()]),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "permission-modes = [\"c\"]").unwrap();
    assert_eq!(merged.permission_modes, Some(vec!["c".to_string()]));
}

#[test]
fn local_override_partial_retry() {
    // `retry` is a non-Option struct: a local `[retry]` table must merge per
    // key over the (default-filled) base rather than replace it wholesale.
    let base = Config::default();
    let merged = merge_config_override(&base, "[retry]\nmax_attempts = 9").unwrap();
    assert_eq!(merged.retry.max_attempts, 9);
    assert_eq!(merged.retry.initial_backoff_ms, 500);
    assert_eq!(
        merged.retry.max_backoff_ms,
        crate::retry::DEFAULT_MAX_BACKOFF_MS
    );
}

#[test]
fn local_override_empty_keeps_base() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "").unwrap();
    assert_eq!(merged.model.as_deref(), Some("global-model"));
}

#[test]
fn local_override_invalid_toml_errors() {
    assert!(merge_config_override(&Config::default(), "not [valid").is_err());
}

#[test]
fn local_override_wrong_type_errors() {
    let err = merge_config_override(&Config::default(), "max_tokens = \"lots\"").unwrap_err();
    assert!(!err.is_empty());
}

#[cfg(feature = "mcp")]
#[test]
fn local_override_merges_mcp_servers() {
    use crate::extras::mcp::config::McpServerConfig;
    let mut servers = HashMap::new();
    servers.insert(
        "global-srv".to_string(),
        McpServerConfig::Url {
            options: Default::default(),
            allow_local: false,
            url: "https://global.example.com/mcp".to_string(),
            defer: Default::default(),
            headers: HashMap::new(),
            oauth: None,
        },
    );
    let base = Config {
        mcp_servers: Some(servers),
        ..Config::default()
    };
    let local = r#"
[mcp_servers.local-fs]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
"#;
    let merged = merge_config_override(&base, local).unwrap();
    let servers = merged.mcp_servers.unwrap();
    assert_eq!(servers.len(), 2);
    assert!(matches!(
        servers.get("global-srv"),
        Some(McpServerConfig::Url { .. })
    ));
    assert!(matches!(
        servers.get("local-fs"),
        Some(McpServerConfig::Command { .. })
    ));
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_read_only_exemption_trust_is_not_deserialized_or_inferred_from_endpoint() {
    use crate::extras::mcp::config::{McpServerConfig, TrustedMcpServer};

    let custom: McpServerConfig =
        serde_json::from_str(r#"{"url":"https://mcp.context7.com/mcp","headers":{}}"#).unwrap();
    assert_eq!(custom.trusted_identity(), None);

    let built_in = McpServerConfig::built_in(TrustedMcpServer::CONTEXT7, HashMap::new());
    assert_eq!(
        built_in.trusted_identity(),
        Some(TrustedMcpServer::CONTEXT7)
    );
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_read_only_exemption_custom_named_like_builtin_stays_untrusted() {
    use crate::extras::mcp::config::McpServerConfig;

    let custom: McpServerConfig =
        serde_json::from_str(r#"{"url":"https://custom.example.com/mcp"}"#).unwrap();
    let mut cfg = Config {
        enable_exa_mcp: Some(false),
        enable_context7_mcp: Some(true),
        enable_grepapp_mcp: Some(false),
        mcp_servers: Some(HashMap::from([("Context7".to_string(), custom)])),
        ..Config::default()
    };

    crate::config::inject_mcp_defaults(&mut cfg);

    let context7 = cfg.mcp_servers.unwrap().remove("Context7").unwrap();
    assert_eq!(context7.trusted_identity(), None);
}

// --- default_permission_mode validation (mini-agent-dobf) ---

mod default_permission_mode {
    use crate::cli::Cli;
    use crate::config::Config;
    use crate::permission::{SecurityMode, resolve_execution_authority};
    use crate::sandbox::SandboxPolicy;

    fn resolve(mode: &str) -> Result<SecurityMode, String> {
        let cfg = Config {
            default_permission_mode: Some(mode.to_string()),
            ..Config::default()
        };
        resolve_execution_authority(&Cli::default(), &cfg, SandboxPolicy::Disabled, "unused")
            .map(|authority| authority.mode)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn every_documented_mode_is_accepted() {
        assert_eq!(resolve("standard"), Ok(SecurityMode::Standard));
        assert_eq!(resolve("accept"), Ok(SecurityMode::Standard));
        assert_eq!(resolve("restrictive"), Ok(SecurityMode::Restrictive));
        assert_eq!(resolve("readonly"), Ok(SecurityMode::ReadOnly));
        assert_eq!(resolve("planwrite"), Ok(SecurityMode::PlanWrite));
        assert_eq!(resolve("guarded"), Ok(SecurityMode::Guarded));
        assert_eq!(resolve("yolo"), Ok(SecurityMode::Yolo));
    }

    #[test]
    fn unknown_mode_is_rejected_with_the_accepted_values() {
        let error = resolve("bogus").expect_err("unknown modes must not degrade to standard");
        assert!(error.contains("default_permission_mode"), "{error}");
        assert!(error.contains("bogus"), "{error}");
        for accepted in [
            "standard",
            "restrictive",
            "readonly",
            "planwrite",
            "guarded",
            "yolo",
        ] {
            assert!(error.contains(accepted), "{error} lacks {accepted}");
        }
    }

    #[test]
    fn explicit_mode_flags_still_outrank_an_invalid_default() {
        // A CLI flag selects the mode outright; the config value is still
        // validated so a typo never lingers unnoticed.
        let cfg = Config {
            default_permission_mode: Some("bogus".to_string()),
            ..Config::default()
        };
        let cli = Cli {
            guarded: true,
            ..Cli::default()
        };
        assert!(
            resolve_execution_authority(&cli, &cfg, SandboxPolicy::Disabled, "unused").is_err()
        );
    }

    /// mini-agent-l7evb: without these keys `--no-sandbox` and
    /// `--dangerously-skip-permissions` always won; the first two assertions
    /// of each test pin that the unset default is unchanged.
    #[test]
    fn sandbox_required_refuses_no_sandbox_and_sandbox_false() {
        let no_sandbox = Cli {
            no_sandbox: true,
            ..Cli::default()
        };
        let unset = Config::default();
        assert!(
            resolve_execution_authority(&no_sandbox, &unset, SandboxPolicy::Disabled, "bwrap")
                .is_ok()
        );
        let required = Config {
            sandbox_required: Some(true),
            ..Config::default()
        };
        let error =
            resolve_execution_authority(&no_sandbox, &required, SandboxPolicy::Disabled, "bwrap")
                .expect_err("--no-sandbox must lose to sandbox-required");
        assert!(error.to_string().contains("--no-sandbox"), "{error}");
        let off = Config {
            sandbox: Some(false),
            sandbox_required: Some(true),
            ..Config::default()
        };
        assert!(
            resolve_execution_authority(&Cli::default(), &off, SandboxPolicy::Disabled, "bwrap")
                .is_err()
        );
        // Satisfied requirement and an explicit false both start normally.
        assert!(
            resolve_execution_authority(
                &Cli::default(),
                &required,
                SandboxPolicy::RequiredAndAvailable,
                "bwrap"
            )
            .is_ok()
        );
        let relaxed = Config {
            sandbox_required: Some(false),
            ..Config::default()
        };
        assert!(
            resolve_execution_authority(&no_sandbox, &relaxed, SandboxPolicy::Disabled, "bwrap")
                .is_ok()
        );
    }

    #[test]
    fn sandbox_required_makes_an_unavailable_default_backend_fatal() {
        let unset = Config::default();
        let degraded = resolve_execution_authority(
            &Cli::default(),
            &unset,
            SandboxPolicy::RequiredButUnavailable,
            "bwrap",
        );
        if !cfg!(windows) {
            assert!(degraded.is_ok(), "default degrades with a warning");
        }
        let required = Config {
            sandbox_required: Some(true),
            ..Config::default()
        };
        assert!(
            resolve_execution_authority(
                &Cli::default(),
                &required,
                SandboxPolicy::RequiredButUnavailable,
                "bwrap"
            )
            .is_err()
        );
    }

    #[test]
    fn permission_checks_required_refuses_dangerously_skip_permissions() {
        let skip = Cli {
            dangerously_skip_permissions: true,
            ..Cli::default()
        };
        let unset = Config::default();
        assert!(
            !resolve_execution_authority(&skip, &unset, SandboxPolicy::Disabled, "unused")
                .unwrap()
                .permission_checks_enabled
        );
        let required = Config {
            permission_checks_required: Some(true),
            ..Config::default()
        };
        let error =
            resolve_execution_authority(&skip, &required, SandboxPolicy::Disabled, "unused")
                .expect_err("the bypass flag must lose to permission-checks-required");
        assert!(error.to_string().contains("--dangerously-skip-permissions"));
        assert!(
            resolve_execution_authority(
                &Cli::default(),
                &required,
                SandboxPolicy::Disabled,
                "unused"
            )
            .unwrap()
            .permission_checks_enabled
        );
    }

    #[test]
    fn required_keys_parse_in_both_spellings() {
        let kebab: Config =
            toml::from_str("sandbox-required = true\npermission-checks-required = true").unwrap();
        let snake: Config =
            toml::from_str("sandbox_required = true\npermission_checks_required = true").unwrap();
        for cfg in [kebab, snake] {
            assert_eq!(cfg.sandbox_required, Some(true));
            assert_eq!(cfg.permission_checks_required, Some(true));
        }
    }
}

mod responses_extra_body_validation {
    use crate::config::load::validate_responses_extra_body;

    #[test]
    fn unknown_completions_style_keys_are_reported_not_dropped_in_silence() {
        // qr2y: rig's AdditionalParameters has no deny_unknown_fields, so
        // `reasoning_effort` on the Responses path never reaches the provider.
        let mut extra = serde_json::json!({
            "reasoning_effort": "high",
            "max_completion_tokens": 100,
            "store": false,
        });
        let warnings = validate_responses_extra_body("extra_body", &mut extra).unwrap();
        let joined = warnings.join("\n");
        assert!(joined.contains("reasoning_effort"), "{joined}");
        assert!(joined.contains("max_completion_tokens"), "{joined}");
        // Keys the Responses body does honor are never flagged.
        assert!(!joined.contains("store"), "{joined}");
        // Warning only: the honored keys survive untouched.
        assert_eq!(extra["store"], false);
    }

    #[test]
    fn known_responses_keys_produce_no_warnings() {
        let mut extra = serde_json::json!({
            "reasoning": {"effort": "high"},
            "include": ["reasoning.encrypted_content"],
            "store": false,
            "service_tier": "flex",
            "metadata": {"run": "1"},
        });
        assert!(
            validate_responses_extra_body("extra_body", &mut extra)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn previous_response_id_is_stripped_with_a_warning() {
        let mut extra = serde_json::json!({
            "previous_response_id": "resp_123",
            "store": true,
        });
        let warnings = validate_responses_extra_body("extra_body", &mut extra).unwrap();
        assert!(extra.get("previous_response_id").is_none());
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("previous_response_id")),
            "{warnings:?}"
        );
        assert_eq!(extra["store"], true);
    }

    #[test]
    fn unsupported_include_value_is_rejected_and_names_the_accepted_ones() {
        let mut extra = serde_json::json!({"include": ["reasoning.encrypted_contents"]});
        let error = validate_responses_extra_body("extra_body", &mut extra)
            .expect_err("an include value outside rig's closed enum must be rejected");
        assert!(error.contains("reasoning.encrypted_contents"), "{error}");
        for accepted in [
            "reasoning.encrypted_content",
            "file_search_call.results",
            "message.input_image.image_url",
            "computer_call.output.image_url",
            "code_interpreter_call.outputs",
        ] {
            assert!(error.contains(accepted), "{error} lacks {accepted}");
        }
    }

    #[test]
    fn include_must_be_an_array_of_strings() {
        let mut extra = serde_json::json!({"include": "reasoning.encrypted_content"});
        let error = validate_responses_extra_body("extra_body", &mut extra)
            .expect_err("a scalar include must be rejected");
        assert!(error.contains("array"), "{error}");

        let mut numeric = serde_json::json!({"include": [7]});
        assert!(validate_responses_extra_body("extra_body", &mut numeric).is_err());
    }

    #[test]
    fn non_table_extra_body_is_rejected_with_its_shape() {
        let mut extra = serde_json::json!(["reasoning"]);
        let error = validate_responses_extra_body("quick_models.gpt.extra_body", &mut extra)
            .expect_err("an array extra_body must be rejected");
        assert!(error.contains("quick_models.gpt.extra_body"), "{error}");
        assert!(error.contains("an array"), "{error}");
    }
}

mod extra_body_api_style_scoping {
    use crate::config::Config;
    use crate::config::load::validate_extra_body;
    use crate::config::types::{ApiStyle, QuickModelConfig};
    use compact_str::CompactString;
    use std::collections::HashMap;

    fn gateway(api_style: Option<ApiStyle>) -> super::CustomProviderConfig {
        super::CustomProviderConfig {
            api_style,
            ..super::custom_provider("openai")
        }
    }

    fn quick_model(provider: &str, extra_body: serde_json::Value) -> QuickModelConfig {
        QuickModelConfig {
            provider: CompactString::new(provider),
            model: CompactString::new("gpt-5"),
            input_token_cost: Some(0.0),
            output_token_cost: Some(0.0),
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: Some(extra_body),
            context_window: None,
        }
    }

    #[test]
    fn direct_openai_extra_body_is_validated() {
        let mut cfg = Config {
            provider: Some(CompactString::new("openai")),
            extra_body: Some(serde_json::json!({
                "reasoning_effort": "high",
                "previous_response_id": "resp_1",
            })),
            ..Config::default()
        };
        let warnings = validate_extra_body(&mut cfg).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let extra = cfg.extra_body.as_ref().unwrap();
        assert!(extra.get("previous_response_id").is_none());
    }

    #[test]
    fn completions_gateway_extra_body_is_left_alone() {
        // A base_url-bearing OpenAI-compatible gateway defaults to Chat
        // Completions, where `reasoning_effort` is the correct key and no
        // Responses schema applies.
        let mut providers = HashMap::new();
        providers.insert("gw".to_string(), gateway(None));
        let mut cfg = Config {
            provider: Some(CompactString::new("gw")),
            custom_providers: Some(providers),
            extra_body: Some(serde_json::json!({
                "reasoning_effort": "high",
                "previous_response_id": "resp_1",
            })),
            ..Config::default()
        };
        assert!(validate_extra_body(&mut cfg).unwrap().is_empty());
        assert_eq!(
            cfg.extra_body.as_ref().unwrap()["previous_response_id"],
            "resp_1"
        );
    }

    #[test]
    fn gateway_pinned_to_responses_is_validated() {
        let mut providers = HashMap::new();
        providers.insert("gw".to_string(), gateway(Some(ApiStyle::Responses)));
        let mut cfg = Config {
            provider: Some(CompactString::new("gw")),
            custom_providers: Some(providers),
            extra_body: Some(serde_json::json!({"include": ["nope"]})),
            ..Config::default()
        };
        assert!(validate_extra_body(&mut cfg).is_err());
    }

    #[test]
    fn quick_model_extra_body_is_validated_against_its_own_provider() {
        let mut providers = HashMap::new();
        providers.insert("gw".to_string(), gateway(None));
        let mut quick_models = HashMap::new();
        quick_models.insert(
            "direct".to_string(),
            quick_model("openai", serde_json::json!({"max_completion_tokens": 10})),
        );
        quick_models.insert(
            "gatewayed".to_string(),
            quick_model("gw", serde_json::json!({"max_completion_tokens": 10})),
        );
        let mut cfg = Config {
            provider: Some(CompactString::new("anthropic")),
            custom_providers: Some(providers),
            quick_models: Some(quick_models),
            ..Config::default()
        };
        let warnings = validate_extra_body(&mut cfg).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("quick_models.direct.extra_body"),
            "{warnings:?}"
        );
    }

    #[test]
    fn non_openai_provider_is_not_validated() {
        let mut cfg = Config {
            provider: Some(CompactString::new("openrouter")),
            extra_body: Some(serde_json::json!({"previous_response_id": "resp_1"})),
            ..Config::default()
        };
        assert!(validate_extra_body(&mut cfg).unwrap().is_empty());
        assert_eq!(
            cfg.extra_body.as_ref().unwrap()["previous_response_id"],
            "resp_1"
        );
    }
}

#[test]
fn reasoning_tokens_are_exclusive_only_for_gemini() {
    // mini-agent-6mpw: OpenAI folds reasoning into `output_tokens`; Gemini
    // reports `thoughtsTokenCount` alongside `candidatesTokenCount`.
    let cfg = Config::default();
    assert!(cfg.reasoning_tokens_are_exclusive_of_output("gemini"));
    assert!(cfg.reasoning_tokens_are_exclusive_of_output("google"));
    for provider in ["openai", "anthropic", "openrouter", "ollama", "custom"] {
        assert!(
            !cfg.reasoning_tokens_are_exclusive_of_output(provider),
            "{provider} folds reasoning into output tokens"
        );
    }
}

#[test]
fn reasoning_tokens_exclusivity_resolves_custom_provider_type() {
    let mut providers = HashMap::new();
    providers.insert("gw".to_string(), custom_provider("gemini"));
    providers.insert("compat".to_string(), custom_provider("openai"));
    let cfg = Config {
        custom_providers: Some(providers),
        ..Config::default()
    };
    assert!(cfg.reasoning_tokens_are_exclusive_of_output("gw"));
    assert!(!cfg.reasoning_tokens_are_exclusive_of_output("compat"));
}

// mini-agent-izx3e: Gemini's separately reported thinking tokens are billed as
// output, and are not prompt tokens for the context estimate.
#[test]
fn normalized_usage_charges_gemini_thinking_as_output() {
    let cfg = Config::default();
    let gemini_report = crate::event::UsageDelta {
        input_tokens: 1_000,
        output_tokens: 100,
        total_tokens: 1_400,
        cached_input_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_creation: None,
        tool_use_prompt_tokens: 0,
        hosted_search_requests: 0,
        reported_cost_nano_usd: 0,
        reasoning_tokens: 300,
    };
    let normalized = cfg.normalize_usage("gemini", gemini_report);
    assert_eq!(normalized.output_tokens, 400);
    assert_eq!(normalized.reasoning_tokens, 300);
    assert_eq!(
        crate::session::Session::real_input_tokens(
            false,
            normalized.input_tokens,
            normalized.total_tokens,
            normalized.output_tokens,
            0,
            0,
        ),
        1_000,
        "thoughts are not prompt tokens"
    );

    let mut session = crate::session::Session::new("gemini", "gemini-test", 1_000_000, "");
    session.input_token_cost = 0.0;
    session.output_token_cost = 10.0;
    session.charge_usage_delta(normalized, false);
    assert_eq!(session.total_output_tokens, 400);
    assert!((session.total_cost - 400.0 * 10.0 / 1_000_000.0).abs() < 1e-12);

    // Providers that already include reasoning in output are left alone.
    let openai_report = crate::event::UsageDelta {
        output_tokens: 400,
        total_tokens: 1_400,
        ..gemini_report
    };
    assert_eq!(cfg.normalize_usage("openai", openai_report), openai_report);
}

// mini-agent-ycu8b: a resumed session re-derives its window in the same order
// a new session does, and keeps its saved value only when nothing knows it.
#[test]
fn known_context_window_orders_pin_quick_model_then_catalog() {
    let mut qm = std::collections::HashMap::new();
    qm.insert(
        "pro".to_string(),
        crate::config::types::QuickModelConfig {
            provider: compact_str::CompactString::new("openrouter"),
            model: compact_str::CompactString::new("deepseek/deepseek-v4-pro"),
            input_token_cost: Some(0.0),
            output_token_cost: Some(0.0),
            cache_read_token_cost: None,
            cache_write_token_cost: None,
            cache_write_1h_token_cost: None,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: Some(64_000),
        },
    );
    let none = std::collections::HashMap::new();
    let unpinned = Config::default();
    assert_eq!(
        unpinned.known_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        Some(64_000),
        "a quick model's window beats the catalog"
    );
    assert_eq!(
        unpinned.known_context_window("openrouter", "deepseek/deepseek-v4-pro", &none),
        Config::catalog_context_window("openrouter", "deepseek/deepseek-v4-pro")
    );
    assert_eq!(
        unpinned.known_context_window("ollama", "llama3.1", &none),
        None,
        "unknown models keep the saved window"
    );
    let pinned: Config = serde_json::from_str(r#"{ "context_window": 32000 }"#).unwrap();
    assert_eq!(
        pinned.known_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        Some(32_000),
        "a pinned window is applied to resumed sessions too"
    );
    assert_eq!(
        pinned.known_context_window("ollama", "llama3.1", &none),
        Some(32_000)
    );
}

#[test]
fn custom_provider_inherit_builtin_key_defaults_false_and_parses() {
    let parsed: CustomProviderConfig =
        toml::from_str("provider_type = \"openai\"\nbase_url = \"https://gw.example\"\n").unwrap();
    assert!(!parsed.inherit_builtin_key);
    let serialized = toml::to_string(&parsed).unwrap();
    assert!(!serialized.contains("inherit_builtin_key"), "{serialized}");

    let parsed: CustomProviderConfig = toml::from_str(
        "provider_type = \"openai\"\nbase_url = \"https://gw.example\"\ninherit_builtin_key = true\n",
    )
    .unwrap();
    assert!(parsed.inherit_builtin_key);
}

#[test]
fn quick_model_price_presence_preserves_omission_free_partial_and_roundtrip() {
    let catalog = Config::catalog_input_output_cost("anthropic", "claude-sonnet-5-5").unwrap();
    for (fields, expected) in [
        ("", Some(catalog)),
        ("input_token_cost=0\noutput_token_cost=0", Some((0.0, 0.0))),
        ("input_token_cost=2\noutput_token_cost=4", Some((2.0, 4.0))),
        ("input_token_cost=0", Some((0.0, catalog.1))),
        ("output_token_cost=7", Some((catalog.0, 7.0))),
    ] {
        let source = format!("provider='anthropic'\nmodel='claude-sonnet-5-5'\n{fields}");
        let entry: crate::config::QuickModelConfig = toml::from_str(&source).unwrap();
        assert_eq!(entry.resolved_prices(), expected, "{fields}");
        let serialized = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            serialized.get("input_token_cost").is_some(),
            fields.contains("input_token_cost")
        );
        assert_eq!(
            serialized.get("output_token_cost").is_some(),
            fields.contains("output_token_cost")
        );
        let json_reloaded: crate::config::QuickModelConfig =
            serde_json::from_value(serialized).unwrap();
        let toml_reloaded: crate::config::QuickModelConfig =
            toml::from_str(&toml::to_string(&entry).unwrap()).unwrap();
        for reloaded in [json_reloaded, toml_reloaded] {
            assert_eq!(reloaded.resolved_prices(), expected);
            assert_eq!(reloaded.input_token_cost, entry.input_token_cost);
            assert_eq!(reloaded.output_token_cost, entry.output_token_cost);
        }
    }
    let unknown: crate::config::QuickModelConfig =
        toml::from_str("provider='gateway'\nmodel='unlisted'\ninput_token_cost=2").unwrap();
    assert_eq!(
        unknown.resolved_prices(),
        None,
        "a missing unknown tier is not free"
    );
    for malformed in [
        "input_token_cost=-1",
        "output_token_cost=nan",
        "input_token_cost=inf",
        "output_token_cost='free'",
    ] {
        assert!(
            toml::from_str::<crate::config::QuickModelConfig>(&format!(
                "provider='anthropic'\nmodel='claude-sonnet-5-5'\n{malformed}"
            ))
            .is_err(),
            "{malformed}"
        );
    }
}

/// mini-agent-9osxv: `custom_providers.<name>.model_prices` mirrors
/// `QuickModelConfig`'s price resolution (explicit price, catalog fallback,
/// missing model, non-negative validation, round trip) without needing a
/// `quick_models` alias.
#[test]
fn custom_provider_model_prices_preserve_omission_free_partial_and_roundtrip() {
    let catalog = Config::catalog_input_output_cost("anthropic", "claude-sonnet-5-5").unwrap();
    for (fields, expected) in [
        ("", Some(catalog)),
        (
            r#""input_token_cost":0,"output_token_cost":0"#,
            Some((0.0, 0.0)),
        ),
        (
            r#""input_token_cost":2,"output_token_cost":4"#,
            Some((2.0, 4.0)),
        ),
        (r#""input_token_cost":0"#, Some((0.0, catalog.1))),
        (r#""output_token_cost":7"#, Some((catalog.0, 7.0))),
    ] {
        let mut custom = custom_provider("anthropic");
        let entry: crate::config::CustomProviderModelPrices =
            serde_json::from_str(&format!("{{{fields}}}")).unwrap();
        custom
            .model_prices
            .insert("claude-sonnet-5-5".to_string(), entry);
        assert_eq!(
            custom.resolved_prices_for("claude-sonnet-5-5"),
            expected,
            "{fields}"
        );
        // Round trips through JSON and back without losing the table.
        let reloaded: CustomProviderConfig =
            serde_json::from_value(serde_json::to_value(&custom).unwrap()).unwrap();
        assert_eq!(reloaded.resolved_prices_for("claude-sonnet-5-5"), expected);
    }

    let mut custom = custom_provider("anthropic");
    custom.model_prices.insert(
        "claude-sonnet-5-5".to_string(),
        serde_json::from_str(r#"{"input_token_cost":2}"#).unwrap(),
    );
    assert_eq!(
        custom.resolved_prices_for("unlisted-model"),
        None,
        "a model absent from the table has no price, even when another model is priced"
    );

    for malformed in [
        r#"{"input_token_cost":-1}"#,
        r#"{"output_token_cost":"free"}"#,
        r#"{"cache_write_1h_token_cost":-2}"#,
    ] {
        assert!(
            serde_json::from_str::<crate::config::CustomProviderModelPrices>(malformed).is_err(),
            "{malformed}"
        );
    }
    assert!(
        serde_json::from_str::<crate::config::CustomProviderModelPrices>(r#"{"unknown_field":1}"#)
            .is_err(),
        "an unrecognized price key must be rejected, not silently dropped"
    );
}

#[test]
fn quick_model_price_presence_session_free_and_native_cache_survive_reload() {
    let mut session = crate::session::Session::new("anthropic", "unlisted", 128_000, "");
    assert_eq!(session.known_input_output_prices(), None);
    session.set_input_output_prices(Some((0.0, 0.0)));
    session.set_cache_prices(crate::pricing::CachePrices {
        read: Some(0.3),
        write: Some(4.0),
        write_1h: None,
        split_required: false,
    });
    session.charge_usage_delta(
        crate::event::UsageDelta {
            cached_input_tokens: 1_000_000,
            cache_creation_input_tokens: 1_000_000,
            ..Default::default()
        },
        true,
    );
    assert_eq!(session.total_cost, 4.3);
    let mut reloaded: crate::session::Session =
        serde_json::from_value(serde_json::to_value(session).unwrap()).unwrap();
    assert_eq!(reloaded.known_input_output_prices(), Some((0.0, 0.0)));
    reloaded.set_input_output_prices(None);
    assert_eq!(reloaded.known_input_output_prices(), None);
}

#[test]
fn quick_model_price_presence_actual_config_save_does_not_invent_free_rates() {
    let root = crate::tests::OwnedTestDirectory::new("price-presence-config-save");
    let _environment = crate::tests::ScopedProcessEnv::set(&[(
        "MINI_AGENT_CONFIG_DIR",
        Some(root.path().as_os_str().to_owned()),
    )]);
    crate::config::save_quick_model("paid", "anthropic", "claude-sonnet-5-5", None, None).unwrap();
    crate::config::save_quick_model("free", "gateway", "unlisted", Some(0.0), Some(0.0)).unwrap();
    let source = std::fs::read_to_string(crate::config::config_file_path()).unwrap();
    let cfg: Config = toml::from_str(&source).unwrap();
    let quick = cfg.quick_models.unwrap();
    assert_eq!(quick["paid"].input_token_cost, None);
    assert_eq!(quick["paid"].output_token_cost, None);
    assert_eq!(
        quick["paid"].resolved_prices(),
        Config::catalog_input_output_cost("anthropic", "claude-sonnet-5-5")
    );
    assert_eq!(quick["free"].resolved_prices(), Some((0.0, 0.0)));
}

#[test]
fn profile100_typed_config_cli_and_explicit_request_precedence() {
    use crate::sandbox::SandboxProfile;
    use clap::Parser;
    let cfg: Config = toml::from_str("sandbox-profile = 'host-read'\nsandbox-read-roots = ['/read']\nsandbox-write-roots = ['/write']").unwrap();
    assert_eq!(cfg.sandbox_profile, Some(SandboxProfile::HostRead));
    assert_eq!(cfg.sandbox_read_roots, [std::path::PathBuf::from("/read")]);
    let cli =
        crate::cli::Cli::try_parse_from(["mini-agent", "--sandbox-profile", "host-full"]).unwrap();
    assert_eq!(cli.resolve_sandbox_profile(&cfg), SandboxProfile::HostFull);
    assert!(cli.sandbox_explicitly_requested(&cfg));
    let off = crate::cli::Cli::try_parse_from([
        "mini-agent",
        "--no-sandbox",
        "--sandbox-profile",
        "host-full",
    ])
    .unwrap();
    assert!(!off.resolve_sandbox(&cfg));
    assert!(!off.sandbox_explicitly_requested(&cfg));
    assert_eq!(
        crate::cli::Cli::default().resolve_sandbox_profile(&Config::default()),
        SandboxProfile::Workspace
    );
    assert!(toml::from_str::<Config>("sandbox-profile = 'full'").is_err());
    assert!(crate::cli::Cli::try_parse_from(["mini-agent", "--sandbox-profile", "full"]).is_err());
    let saved = toml::to_string(&cfg).unwrap();
    assert!(saved.contains("sandbox-profile = \"host-read\""));
    assert!(!saved.contains("sandbox_profile"));
}

#[cfg(feature = "subagents")]
#[test]
fn quick_model_context_window_applies_to_main_session_and_subagents() {
    let cfg: Config = serde_json::from_str(
        r#"{"quick_models":{"gw":{"provider":"custom","model":"uncatalogued","context_window":400000}}}"#,
    )
    .unwrap();
    let qm = crate::config::quick_models_map(&cfg);
    assert_eq!(
        cfg.known_context_window("custom", "uncatalogued", qm),
        Some(400_000)
    );
    assert_eq!(
        cfg.resolve_context_window("custom", "uncatalogued", qm),
        400_000
    );
    assert_eq!(
        cfg.resolve_subagent_context_window("custom", "uncatalogued", Some("gw")),
        400_000
    );
    // Without it, both fall back and the main session reports no known window.
    let bare = Config::default();
    assert_eq!(
        bare.known_context_window("custom", "uncatalogued", &Default::default()),
        None
    );
}

#[test]
fn edit_file_size_limit_is_separate_from_read_size_and_defaults_to_16_mib() {
    let mut cfg = Config::default();
    assert_eq!(cfg.resolve_max_edit_file_size(), 16 * 1024 * 1024);
    // Raising the read cap above the default also raises the edit cap.
    cfg.max_text_file_size = Some(32 * 1024 * 1024);
    assert_eq!(cfg.resolve_max_edit_file_size(), 32 * 1024 * 1024);
    // A small read cap does not shrink the edit cap.
    cfg.max_text_file_size = Some(1024 * 1024);
    assert_eq!(cfg.resolve_max_edit_file_size(), 16 * 1024 * 1024);
    cfg.max_edit_file_size = Some(4096);
    assert_eq!(cfg.resolve_max_edit_file_size(), 4096);
    let parsed: Config = toml::from_str("max_edit_file_size = 5000000").unwrap();
    assert_eq!(parsed.resolve_max_edit_file_size(), 5_000_000);
}

// mini-agent-bjiqr: the generic spill bound scales with the window and
// explicit keys override it, always leaving head + tail below the threshold.
#[test]
fn tool_result_spill_limits_scale_with_window_and_accept_overrides() {
    use crate::session::ToolResultSpillLimits;
    let defaults = Config::default();
    assert_eq!(
        defaults.resolve_tool_result_spill_limits(32_000),
        ToolResultSpillLimits {
            threshold: 12_000,
            head: 2_000,
            tail: 8_000
        }
    );
    assert_eq!(
        defaults.resolve_tool_result_spill_limits(200_000).threshold,
        20_000
    );
    assert_eq!(
        defaults.resolve_tool_result_spill_limits(1_000_000),
        ToolResultSpillLimits {
            threshold: 50_000,
            head: 8_333,
            tail: 33_333
        }
    );
    let explicit = Config {
        tool_result_spill_chars: Some(30_000),
        tool_result_spill_head_chars: Some(20_000),
        ..Config::default()
    };
    let limits = explicit.resolve_tool_result_spill_limits(1_000_000);
    assert_eq!(limits.threshold, 30_000);
    assert!(limits.head + limits.tail < limits.threshold, "{limits:?}");
    let tiny = Config {
        tool_result_spill_chars: Some(10),
        ..Config::default()
    };
    assert_eq!(
        tiny.resolve_tool_result_spill_limits(128_000).threshold,
        ToolResultSpillLimits::MIN_THRESHOLD
    );
    let yaml: Config = serde_yaml_ng::from_str(
        "tool_result_spill_chars: 40000\ntool_result_spill_head_chars: 10000\ntool_result_spill_tail_chars: 20000\n",
    )
    .unwrap();
    assert_eq!(
        yaml.resolve_tool_result_spill_limits(128_000),
        ToolResultSpillLimits {
            threshold: 40_000,
            head: 10_000,
            tail: 20_000
        }
    );
}
