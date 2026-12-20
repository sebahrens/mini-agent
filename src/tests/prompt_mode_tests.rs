use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::context::ContextFiles;
use crate::permission::checker::{PermCheck, PermissionChecker};
use crate::permission::{PermissionConfigs, SecurityMode};
#[cfg(feature = "git-worktree")]
use crate::ui::apply_current_prompt_mode;
use crate::ui::{PromptModeOutcome, apply_main_agent, apply_prompt_mode};

fn make_context(prompts: &[(&str, &str)]) -> ContextFiles {
    ContextFiles {
        #[cfg(feature = "mcp")]
        mcp_discovery: Default::default(),
        workspace_root: std::env::current_dir().unwrap(),
        agents: None,
        instruction_roots: Vec::new(),
        prompts: prompts
            .iter()
            .map(|(name, content)| (name.to_string(), content.to_string()))
            .collect::<HashMap<_, _>>(),
        current_prompt: None,
        current_prompt_name: None,
        agent_definitions: HashMap::new(),
        current_agent_name: None,
        current_agent_explicit: false,
        themes: HashMap::new(),
        current_theme_name: None,
        extra_files: Vec::new(),
        extra_file_contents: HashMap::new(),
        one_shot_restore: None,
        chain_declined: Vec::new(),
        #[cfg(feature = "memory")]
        memory: None,
        #[cfg(feature = "archmd")]
        architecture: None,
    }
}

fn add_agent(context: &mut ContextFiles, name: &str, prompt: &str, mode: Option<&str>) {
    context.agent_definitions.insert(
        name.to_string(),
        crate::context::agents::AgentDefinition::for_test(prompt, mode),
    );
}

fn make_perm(mode: SecurityMode) -> PermCheck {
    Arc::new(Mutex::new(
        PermissionChecker::new(&PermissionConfigs::default(), mode, None, None)
            .expect("valid permission test configuration"),
    ))
}

fn current_mode(perm: &PermCheck) -> SecurityMode {
    perm.lock().unwrap_or_else(|e| e.into_inner()).mode()
}

#[cfg(feature = "memory")]
#[test]
fn memory_refresh_only_marks_byte_changes() {
    let mut context = make_context(&[]);

    assert!(context.replace_memory_if_changed(Some("<memory>one</memory>".to_string())));
    assert!(!context.replace_memory_if_changed(Some("<memory>one</memory>".to_string())));
    assert!(context.replace_memory_if_changed(Some("<memory>two</memory>".to_string())));
    assert!(context.replace_memory_if_changed(None));
    assert!(!context.replace_memory_if_changed(None));
}

#[test]
fn prompt_without_directive_keeps_content_and_mode_untouched() {
    let mut context = make_context(&[("code", "You are a coder.")]);
    let perm = make_perm(SecurityMode::Standard);

    let outcome = apply_prompt_mode("code", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::None);
    assert_eq!(context.current_prompt.as_deref(), Some("You are a coder."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("code"));
    assert_eq!(current_mode(&perm), SecurityMode::Standard);
}

#[test]
fn mode_directive_is_stripped_and_applied() {
    let mut context = make_context(&[("review", "%%mode=readonly\nReview the code.")]);
    let perm = make_perm(SecurityMode::Standard);

    let outcome = apply_prompt_mode("review", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::Applied(SecurityMode::ReadOnly));
    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("review"));
    assert_eq!(current_mode(&perm), SecurityMode::ReadOnly);
}

#[test]
fn prompt_mode_empty_unknown_and_malformed_directives_are_stripped_with_warnings() {
    let raw = "%%mode=\r\n%%unknown=value\n%%missing-equals\n%%agent=\nBody.\n%%mode=yolo";
    let directives = crate::context::prompts::parse_directives(raw);
    assert_eq!(directives.mode, None);
    assert_eq!(directives.agent, None);
    assert_eq!(directives.content, "Body.\n%%mode=yolo");
    assert_eq!(
        directives.warnings,
        vec![
            "ignoring empty prompt directive %%mode=",
            "ignoring unknown prompt directive %%unknown=",
            "ignoring malformed prompt directive: expected %%key=value",
            "ignoring empty prompt directive %%agent=",
        ]
    );
    let mut context = make_context(&[("invalid", raw)]);
    let perm = make_perm(SecurityMode::Guarded);
    assert_eq!(
        apply_prompt_mode("invalid", &mut context, &Some(perm.clone())),
        PromptModeOutcome::None
    );
    assert_eq!(
        context.current_prompt.as_deref(),
        Some("Body.\n%%mode=yolo")
    );
    assert_eq!(current_mode(&perm), SecurityMode::Guarded);
    let only_header = crate::context::prompts::parse_directives("%%mode=  ");
    assert_eq!(only_header.content, "");
    assert_eq!(only_header.warnings.len(), 1);
}

#[test]
fn prompt_mode_duplicate_directives_keep_first_nonempty_value_with_warnings() {
    let raw = "%%mode=\n%%mode=readonly\n%%mode=yolo\n%%agent=reviewer\n%%agent=default\n%%grant=config_dir:read\n%%grant=config_dir:edit\nBody.";
    let directives = crate::context::prompts::parse_directives(raw);
    assert_eq!(directives.mode, Some("readonly"));
    assert_eq!(directives.agent, Some("reviewer"));
    assert_eq!(directives.grant, Some("config_dir:read"));
    assert_eq!(directives.content, "Body.");
    assert_eq!(
        directives.warnings,
        vec![
            "ignoring empty prompt directive %%mode=",
            "ignoring duplicate prompt directive %%mode=; first nonempty value wins",
            "ignoring duplicate prompt directive %%agent=; first nonempty value wins",
            "ignoring duplicate prompt directive %%grant=; first nonempty value wins",
        ]
    );
    let mut context = make_context(&[("review", raw)]);
    add_agent(&mut context, "reviewer", "Review carefully.", None);
    let perm = make_perm(SecurityMode::Standard);
    assert_eq!(
        apply_prompt_mode("review", &mut context, &Some(perm.clone())),
        PromptModeOutcome::Applied(SecurityMode::ReadOnly)
    );
    assert_eq!(current_mode(&perm), SecurityMode::ReadOnly);
    assert_eq!(context.current_agent_name.as_deref(), Some("reviewer"));
    assert_eq!(context.current_prompt.as_deref(), Some("Body."));
}

#[test]
fn prompt_mode_composes_security_and_main_agent_directives_in_either_order() {
    let mut context = make_context(&[(
        "review",
        "%%agent=rust-review\n%%mode=readonly\nReview the code.",
    )]);
    add_agent(&mut context, "rust-review", "You are a reviewer.", None);
    let perm = make_perm(SecurityMode::Standard);

    let outcome = apply_prompt_mode("review", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::Applied(SecurityMode::ReadOnly));
    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
    assert_eq!(context.current_agent_name.as_deref(), Some("rust-review"));
}

#[test]
fn persona_default_mode_and_selection_snapshot_are_composable() {
    let mut context = make_context(&[("review", "%%agent=other\nReview the code.")]);
    add_agent(
        &mut context,
        "rust-review",
        "You are a reviewer.",
        Some("review"),
    );
    add_agent(&mut context, "other", "You are another reviewer.", None);

    let outcome = apply_main_agent("rust-review", &mut context, &None).unwrap();
    assert_eq!(outcome.default_prompt.as_deref(), Some("review"));
    assert!(outcome.prompt_applied);
    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
    assert_eq!(context.current_agent_name.as_deref(), Some("rust-review"));
    let before = context.active_selection();
    let _ = context.activate_prompt("review");
    assert_eq!(context.current_agent_name.as_deref(), Some("other"));
    context.restore_selection(before);
    assert_eq!(context.current_agent_name.as_deref(), Some("rust-review"));
}

#[test]
fn selection_snapshot_restores_explicit_persona_without_a_prompt() {
    let mut context = make_context(&[("review", "%%agent=other\nReview the code.")]);
    add_agent(&mut context, "rust-review", "You are a reviewer.", None);
    add_agent(&mut context, "other", "You are another reviewer.", None);
    context.activate_agent("rust-review").unwrap();

    let before = context.active_selection();
    let _ = context.activate_prompt("review");
    assert_eq!(context.current_agent_name.as_deref(), Some("other"));

    context.restore_selection(before);
    assert!(context.current_prompt.is_none());
    assert!(context.current_prompt_name.is_none());
    assert_eq!(context.current_agent_name.as_deref(), Some("rust-review"));
    assert!(context.current_agent_explicit);
}

#[cfg(feature = "git-worktree")]
#[test]
fn explicit_main_agent_survives_current_prompt_reload() {
    let mut context = make_context(&[("review", "%%agent=other\nReview the code.")]);
    add_agent(&mut context, "rust-review", "You are a reviewer.", None);
    add_agent(&mut context, "other", "You are another reviewer.", None);
    let _ = apply_prompt_mode("review", &mut context, &None);
    context.activate_agent("rust-review").unwrap();

    apply_current_prompt_mode(&mut context, &None);

    assert_eq!(context.current_agent_name.as_deref(), Some("rust-review"));
    assert!(context.current_agent_explicit);
    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
}

#[test]
fn unavailable_prompt_persona_is_stripped_and_clears_stale_selection() {
    let mut context = make_context(&[("review", "%%agent=missing\nReview the code.")]);
    add_agent(&mut context, "old", "Old persona", None);
    context.current_agent_name = Some("old".into());

    let _ = apply_prompt_mode("review", &mut context, &None);

    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
    assert!(context.current_agent_name.is_none());
}

#[test]
fn last_user_mode_restores_the_user_selected_mode() {
    let mut context = make_context(&[
        ("review", "%%mode=readonly\nReview the code."),
        ("code", "%%mode=last_user_mode\nYou are a coder."),
    ]);
    let perm = make_perm(SecurityMode::Guarded);

    // A prompt-imposed mode must not clobber the user-selected mode...
    apply_prompt_mode("review", &mut context, &Some(perm.clone()));
    assert_eq!(current_mode(&perm), SecurityMode::ReadOnly);

    // ...so a `last_user_mode` prompt restores it afterwards.
    let outcome = apply_prompt_mode("code", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::RestoredUserMode);
    assert_eq!(current_mode(&perm), SecurityMode::Guarded);
    assert_eq!(context.current_prompt.as_deref(), Some("You are a coder."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("code"));
}

#[test]
fn unknown_prompt_is_a_noop() {
    let mut context = make_context(&[("code", "You are a coder.")]);
    let perm = make_perm(SecurityMode::Standard);

    let outcome = apply_prompt_mode("missing", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::None);
    assert!(context.current_prompt.is_none());
    assert!(context.current_prompt_name.is_none());
    assert_eq!(current_mode(&perm), SecurityMode::Standard);
}

#[test]
fn unrecognized_mode_strips_directive_but_keeps_current_mode() {
    let mut context = make_context(&[("weird", "%%mode=bogus\nBody.")]);
    let perm = make_perm(SecurityMode::Standard);

    let outcome = apply_prompt_mode("weird", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::None);
    assert_eq!(context.current_prompt.as_deref(), Some("Body."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("weird"));
    assert_eq!(current_mode(&perm), SecurityMode::Standard);
}

#[test]
fn without_permission_checker_prompt_is_still_selected() {
    let mut context = make_context(&[("review", "%%mode=readonly\nReview the code.")]);

    let outcome = apply_prompt_mode("review", &mut context, &None);

    assert_eq!(outcome, PromptModeOutcome::None);
    assert_eq!(context.current_prompt.as_deref(), Some("Review the code."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("review"));
}

#[test]
fn directive_cannot_raise_mode_above_user_mode() {
    let mut context = make_context(&[("escalate", "%%mode=yolo\nDo anything.")]);
    let perm = make_perm(SecurityMode::Guarded);

    let outcome = apply_prompt_mode("escalate", &mut context, &Some(perm.clone()));

    // The directive is stripped and the prompt is selected, but the mode is
    // left exactly where the user put it.
    assert_eq!(outcome, PromptModeOutcome::None);
    assert_eq!(context.current_prompt.as_deref(), Some("Do anything."));
    assert_eq!(context.current_prompt_name.as_deref(), Some("escalate"));
    assert_eq!(current_mode(&perm), SecurityMode::Guarded);
}

#[test]
fn directive_cannot_raise_mode_from_read_only() {
    let mut context = make_context(&[("standardize", "%%mode=standard\nBody.")]);
    let perm = make_perm(SecurityMode::ReadOnly);

    let outcome = apply_prompt_mode("standardize", &mut context, &Some(perm.clone()));

    assert_eq!(outcome, PromptModeOutcome::None);
    assert_eq!(current_mode(&perm), SecurityMode::ReadOnly);
}

#[test]
fn directive_may_lower_mode_and_last_user_mode_restores_it() {
    let mut context = make_context(&[
        ("lock", "%%mode=readonly\nBody."),
        ("back", "%%mode=last_user_mode\nBody."),
    ]);
    let perm = make_perm(SecurityMode::Yolo);

    assert_eq!(
        apply_prompt_mode("lock", &mut context, &Some(perm.clone())),
        PromptModeOutcome::Applied(SecurityMode::ReadOnly)
    );
    assert_eq!(current_mode(&perm), SecurityMode::ReadOnly);
    assert_eq!(
        apply_prompt_mode("back", &mut context, &Some(perm.clone())),
        PromptModeOutcome::RestoredUserMode
    );
    assert_eq!(current_mode(&perm), SecurityMode::Yolo);
}

/// mini-agent-2rk6q: activating a prompt that still carries `%%grant=`
/// (only embedded prompts do after loading) arms a one-time offer without
/// granting anything; switching to another prompt withdraws it.
#[test]
fn prompt_activation_arms_and_switching_clears_the_grant_offer() {
    let mut context = make_context(&[
        ("autoconfig", "%%grant=config_dir:read,edit\nBody."),
        ("code", "Body."),
    ]);
    let perm = make_perm(SecurityMode::Standard);
    let config_dir = crate::paths::process_paths_ref()
        .unwrap()
        .config_dir
        .clone();
    let config_file = config_dir
        .join("config.toml")
        .to_string_lossy()
        .into_owned();

    apply_prompt_mode("autoconfig", &mut context, &Some(perm.clone()));
    {
        let guard = perm.lock().unwrap();
        let offer = guard
            .prompt_grant_offer_for("edit", &config_file)
            .expect("offer armed for the config dir");
        assert_eq!(offer.tools, vec!["read", "edit"]);
    }
    assert_eq!(context.current_prompt.as_deref(), Some("Body."));

    apply_prompt_mode("code", &mut context, &Some(perm.clone()));
    assert!(
        perm.lock()
            .unwrap()
            .prompt_grant_offer_for("edit", &config_file)
            .is_none()
    );
}

/// mini-agent-mt00y: the built-in autoconfig workflow must not downgrade a
/// more permissive session (which multiplied approvals for yolo users), and it
/// still cannot raise a narrower one.
#[test]
fn autoconfig_keeps_the_user_selected_mode() {
    let autoconfig = include_str!("../../data/prompts/autoconfig.md");
    for mode in [
        SecurityMode::Yolo,
        SecurityMode::Standard,
        SecurityMode::Guarded,
        SecurityMode::ReadOnly,
    ] {
        let mut context = make_context(&[("autoconfig", autoconfig)]);
        let perm = make_perm(mode);

        apply_prompt_mode("autoconfig", &mut context, &Some(perm.clone()));

        assert_eq!(current_mode(&perm), mode);
    }
}

// Designer -> implementer -> reviewer pipeline fixture
// (tests/fixtures/persona-pipeline): `/agent designer` activates the `design`
// prompt and the prompt maps to the opus quick model.
#[test]
fn pipeline_designer_persona_activates_design_prompt_and_opus_model() {
    let config: crate::config::Config = toml::from_str(include_str!(
        "../../tests/fixtures/persona-pipeline/config.toml"
    ))
    .unwrap();
    let mut context = make_context(&[(
        "design",
        include_str!("../../tests/fixtures/persona-pipeline/prompts/design.md"),
    )]);
    context.agent_definitions.insert(
        "designer".to_string(),
        crate::context::agents::parse_for_test(
            "designer",
            include_str!("../../tests/fixtures/persona-pipeline/agents/designer.md"),
        ),
    );

    let outcome = apply_main_agent("designer", &mut context, &None).unwrap();

    assert_eq!(outcome.default_prompt.as_deref(), Some("design"));
    assert!(outcome.prompt_applied);
    assert_eq!(context.current_prompt_name.as_deref(), Some("design"));
    assert_eq!(context.current_agent_name.as_deref(), Some("designer"));
    // The prompt selects the model switch `switch_to_prompt_model` performs.
    let alias = config.resolve_prompt_model("design").unwrap();
    assert_eq!(alias, "opus");
    let opus = &crate::config::quick_models_map(&config)[alias];
    assert_eq!(opus.provider.as_str(), "anthropic");
    assert_eq!(opus.model.as_str(), "example-opus-model");
    // Other prompts are unmapped, so only `design` moves the main model.
    assert_eq!(config.resolve_prompt_model("code"), None);
}

/// Bundled mode prompts name tools that are registered: `todo` is not one
/// (the tools are `todo_write`/`todo_read`), and ask mode must not both forbid
/// and prescribe the shell.
#[test]
fn bundled_prompts_name_only_real_tools() {
    for (name, text) in [
        (
            "orchestrator",
            include_str!("../../data/prompts/orchestrator.md"),
        ),
        (
            "autoconfig",
            include_str!("../../data/prompts/autoconfig.md"),
        ),
        ("ask", include_str!("../../data/prompts/ask.md")),
    ] {
        assert!(
            !text.contains("`todo`"),
            "{name} names a phantom `todo` tool"
        );
    }
    let ask = include_str!("../../data/prompts/ask.md");
    assert!(!ask.contains("use the shell tool directly"));
}

/// mini-agent-0a0xz: every mode prompt carries the one shared delegation rule
/// and none of the retired enumeration advice.
#[cfg(feature = "subagents")]
#[test]
fn every_mode_prompt_embeds_the_shared_delegation_rule() {
    for (name, text) in [
        ("code", include_str!("../../data/prompts/code.md")),
        ("debug", include_str!("../../data/prompts/debug.md")),
        ("default", include_str!("../../data/prompts/default.md")),
        ("refactor", include_str!("../../data/prompts/refactor.md")),
        ("review", include_str!("../../data/prompts/review.md")),
        (
            "review-security",
            include_str!("../../data/prompts/review-security.md"),
        ),
    ] {
        assert!(
            text.contains(crate::agent::prompt::TASK_DELEGATION_RULE),
            "{name} must embed the shared delegation rule"
        );
        assert!(!text.contains("Anti-pattern"), "{name}");
        assert!(!text.contains("listing test files"), "{name}");
    }
}

#[test]
fn herdr_selects_a_main_persona_without_changing_permissions() {
    let root = crate::tests::support::temp::TempDir::new_canonical("herdr-persona");
    let binding = crate::paths::WorkspaceBinding::capture(root.path()).unwrap();
    let mut context = make_context(&[]);
    context.agent_definitions = crate::context::agents::load_for_workspace_binding(&binding);
    let result = apply_main_agent("herdr", &mut context, &None).unwrap();
    assert_eq!(context.current_agent_name.as_deref(), Some("herdr"));
    assert_eq!(result.prompt_mode, PromptModeOutcome::None);
    assert!(!result.prompt_applied);
    assert!(
        !crate::context::agents::available_names_for_workspace(Some(&binding))
            .iter()
            .any(|name| name == "herdr")
    );
}
