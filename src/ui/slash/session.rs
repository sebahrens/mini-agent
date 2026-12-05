use crate::ui::slash::write_usage;
use compact_str::CompactString;

use crate::ui::events::render_session;
use crate::ui::slash::{SlashCtx, undo_last, write_error, write_ok, write_result};

/// Char-safe display prefix of a session id. Session ids are UUIDs, but
/// imported or hand-edited ids may be short or contain multi-byte characters;
/// byte slicing (`&id[..8]`) panics on both.
pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn format_session_line(s: &crate::session::Session) -> String {
    crate::print::session_list_line(s)
}

pub async fn handle(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match parts[0] {
        "/sessions" => handle_sessions(parts, ctx).await,
        "/fork" => handle_fork(parts, ctx).await,
        "/rename" => handle_rename(parts, ctx).await,
        "/clear" | "/new" => handle_clear(ctx).await,
        "/undo" => handle_undo(parts, ctx).await,
        "/redo" => handle_redo(ctx).await,
        "/rewind" => handle_rewind(ctx).await,
        "/retry" => handle_retry(ctx).await,
        "/copy" => handle_copy(parts, ctx).await,
        "/quit" | "/exit" => handle_quit(ctx).await,
        "/history" => handle_history(parts, ctx).await,
        #[cfg(feature = "export")]
        "/export" => handle_export(parts, ctx).await,
        #[cfg(feature = "export")]
        "/import" => handle_import(parts, ctx).await,
        #[cfg(feature = "export")]
        "/share" => handle_share(parts, ctx).await,
        #[cfg(feature = "export")]
        "/unshare" => handle_unshare(ctx).await,
        _ => Ok(()),
    }
}

#[cfg(feature = "export")]
async fn handle_export(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let default_name = default_export_filename(&ctx.session.id);
    let requested = parts
        .get(1)
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .unwrap_or(&default_name);
    let path = resolve_export_path(ctx.workspace.root(), requested);
    let (content, kind) = if path
        .extension()
        .is_some_and(|extension| extension == "jsonl")
    {
        let content = match crate::extras::export::session_to_jsonl(ctx.session) {
            Ok(content) => content,
            Err(error) => {
                write_error(ctx.renderer, format!("export failed: {}", error));
                return Ok(());
            }
        };
        (content, "JSONL")
    } else if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        (
            crate::extras::export::session_to_markdown(ctx.session),
            "Markdown",
        )
    } else {
        (crate::extras::export::session_to_html(ctx.session), "HTML")
    };
    let explicit = parts.get(1).is_some_and(|p| !p.trim().is_empty());
    let mut path = path;
    // The default name is per session, so a second bare /export takes the
    // first free numbered name instead of refusing.
    let mut attempt = 1u32;
    let result = loop {
        match crate::fs::atomic_create_sync(&path, content.as_bytes()) {
            Err(error)
                if !explicit
                    && error.kind() == std::io::ErrorKind::AlreadyExists
                    && attempt < 100 =>
            {
                attempt += 1;
                path = resolve_export_path(
                    ctx.workspace.root(),
                    &numbered_export_filename(&default_name, attempt),
                );
            }
            other => break other,
        }
    };
    match result {
        Ok(()) => write_ok(
            ctx.renderer,
            format!("exported {} to {}", kind, path.display()),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => write_error(
            ctx.renderer,
            format!(
                "export refused to overwrite existing file: {} (pass another path)",
                path.display()
            ),
        ),
        Err(e) => write_error(ctx.renderer, format!("export failed: {}", e)),
    }
    Ok(())
}

/// `mini-agent-session-ab12.html` -> `mini-agent-session-ab12-2.html`.
#[cfg(feature = "export")]
fn numbered_export_filename(name: &str, attempt: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{attempt}.{extension}"),
        None => format!("{name}-{attempt}"),
    }
}

#[cfg(feature = "export")]
pub(super) fn default_export_filename(session_id: &str) -> String {
    format!("mini-agent-session-{}.html", short_id(session_id))
}

#[cfg(feature = "export")]
fn resolve_export_path(workspace_root: &std::path::Path, requested: &str) -> std::path::PathBuf {
    let requested = std::path::Path::new(requested);
    if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        workspace_root.join(requested)
    }
}

#[cfg(feature = "export")]
async fn handle_import(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let Some(path) = parts.get(1).map(|p| p.trim()).filter(|p| !p.is_empty()) else {
        write_usage(ctx.renderer, "usage: /import <file.jsonl|session.json>");
        return Ok(());
    };
    let content = match read_bounded_import(path) {
        Ok(c) => c,
        Err(e) => {
            write_error(ctx.renderer, format!("failed to read {}: {}", path, e));
            return Ok(());
        }
    };

    let mut session =
        match parse_imported_session(&content, ctx.session, ctx.cfg, ctx.workspace.root()) {
            Ok(session) => session,
            Err(error) => {
                write_error(ctx.renderer, format!("invalid session file: {}", error));
                return Ok(());
            }
        };

    if session.name.is_empty() {
        session.name = CompactString::new("imported");
    }
    session.file_checkpoints = Default::default();
    session.initialize_read_tracker(ctx.cfg.deny_repeated_reads.unwrap_or(true));
    #[cfg(feature = "goal")]
    let goal_block =
        crate::extras::goal::prompt::goal_block(session.goal_store.snapshot().as_ref());
    #[cfg(not(feature = "goal"))]
    let goal_block: Option<String> = None;
    let (overhead, parts) = crate::agent::builder::estimate_overhead_breakdown(
        ctx.context,
        *ctx.reasoning_enabled,
        ctx.cli,
        ctx.cfg,
        ctx.sandbox,
        goal_block.as_deref(),
    );
    session.overhead_tokens = overhead;
    session.overhead_parts = parts;
    let new_client = match crate::provider::create_client(
        &session.provider,
        ctx.cli.api_key_for(ctx.cfg, &session.provider),
        ctx.cfg.custom_providers_map(),
        ctx.cfg.api_keys.as_ref(),
    ) {
        Ok(client) => client,
        Err(error) => {
            write_error(
                ctx.renderer,
                format!("cannot activate imported provider: {}", error),
            );
            return Ok(());
        }
    };
    let new_agent = ctx.build_agent_for_client(&new_client, &session).await;
    crate::startup::note_entered_session(
        &mut session,
        ctx.sandbox,
        ctx.permission.as_ref(),
        ctx.workspace.root(),
        ctx.cli,
        ctx.cfg,
    );
    let msg_count = session.messages.len();
    if let Err(e) = commit_staged_import(
        ctx.session,
        ctx.client,
        ctx.agent,
        session,
        new_client,
        new_agent,
        |session| {
            crate::session::storage::save_session_recovering(session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"));
            })
        },
    ) {
        write_error(ctx.renderer, format!("failed to save session: {}", e));
        return Ok(());
    }
    #[cfg(feature = "advisor")]
    {
        crate::extras::advisor::update_client(&ctx.session.provider, ctx.client.clone());
    }
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(
        ctx.renderer,
        format!("imported session from {} ({} msgs)", path, msg_count),
    );
    Ok(())
}

#[cfg(feature = "export")]
fn commit_staged_import<S, C, A>(
    current_session: &mut S,
    current_client: &mut C,
    current_agent: &mut Option<A>,
    mut new_session: S,
    new_client: C,
    new_agent: A,
    persist: impl FnOnce(&mut S) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    persist(&mut new_session)?;
    *current_client = new_client;
    *current_agent = Some(new_agent);
    *current_session = new_session;
    Ok(())
}

#[cfg(feature = "export")]
fn read_bounded_import(path: &str) -> anyhow::Result<String> {
    use std::io::Read;

    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take((crate::extras::export::MAX_SESSION_IMPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > crate::extras::export::MAX_SESSION_IMPORT_BYTES {
        anyhow::bail!(
            "session import exceeds the {} byte limit",
            crate::extras::export::MAX_SESSION_IMPORT_BYTES
        );
    }
    String::from_utf8(bytes).map_err(|error| anyhow::anyhow!("session file is not UTF-8: {error}"))
}

/// Imported session ids become on-disk file names and are displayed by an
/// 8-character prefix, so only accept ids shaped like the UUIDs mini-agent
/// generates itself (36 chars, hyphenated hex).
#[cfg_attr(not(feature = "export"), allow(dead_code))]
fn validate_imported_session_id(id: &str) -> anyhow::Result<()> {
    if uuid::Uuid::try_parse(id).is_ok() && id.len() == 36 && id.is_ascii() {
        return Ok(());
    }
    anyhow::bail!(
        "session id {:?} is not a UUID (expected 36 hyphenated hex characters, e.g. 123e4567-e89b-12d3-a456-426614174000)",
        id.chars().take(48).collect::<String>()
    )
}

#[cfg(feature = "export")]
pub(crate) fn parse_imported_session(
    content: &str,
    current: &crate::session::Session,
    cfg: &crate::config::Config,
    workspace: &std::path::Path,
) -> anyhow::Result<crate::session::Session> {
    match crate::extras::export::parse_session_file(content)? {
        crate::extras::export::ParsedSessionFile::Native(mut session) => {
            validate_imported_session_id(&session.id)?;
            // Native imports are external input, unlike private storage reloads.
            // Never accept a concealed redo payload that is absent from the
            // visible top-level history.
            session.rewind_undo = None;
            session.permission_allowlist.clear();
            session.retain_visible_replay_metadata();
            session.working_dir = workspace.to_string_lossy().into_owned().into();
            Ok(session)
        }
        crate::extras::export::ParsedSessionFile::Jsonl(import) => {
            validate_imported_session_id(&import.id)?;
            crate::paths::validate_portable_component(&import.id)?;
            let mut session = crate::session::Session::new(
                import.provider.as_str(),
                import.model.as_str(),
                current.context_window,
                import.name.as_str(),
            );
            session.id = import.id;
            session.created_at = import.created_at;
            session.working_dir = workspace.to_string_lossy().into_owned().into();
            session.total_estimated_tokens =
                import.messages.iter().fold(0_u64, |total, message| {
                    total.saturating_add(message.estimated_tokens)
                });
            session.messages = import.messages;
            import.replay.apply(&mut session);
            session.mark_history_changed();
            let quick_models = crate::config::quick_models_map(cfg);
            // What this installation knows about the model wins; the window
            // the export recorded replaces only the generic fallback, which
            // is a guess where the export is a fact.
            let known_here = cfg.context_window.is_some()
                || quick_models
                    .values()
                    .any(|q| q.model == session.model && q.context_window.is_some())
                || crate::config::Config::catalog_context_window(&session.provider, &session.model)
                    .is_some();
            let resolved =
                cfg.resolve_context_window(&session.provider, &session.model, quick_models);
            session.update_context_window(if known_here {
                resolved
            } else {
                import
                    .totals
                    .context_window
                    .filter(|window| *window > 0)
                    .unwrap_or(resolved)
            });
            if let Some(model) = quick_models
                .values()
                .find(|model| model.provider == session.provider && model.model == session.model)
            {
                session.set_input_output_prices(crate::ui::slash::quick_model_prices(
                    cfg, model, None,
                ));
            } else if let Some((input, output)) =
                crate::config::Config::catalog_input_output_cost(&session.provider, &session.model)
            {
                session.set_input_output_prices(Some((input, output)));
            }
            import.totals.apply(&mut session);
            session.set_cache_prices(crate::pricing::cache_prices_for_model(
                &session.provider,
                &session.model,
                cfg,
                None,
                session.input_token_cost,
            ));
            #[cfg(feature = "goal")]
            if let Some(goal) = &import.goal {
                let goal = goal.restore(crate::extras::goal::GoalDefaults {
                    cfg,
                    provider: &session.provider,
                    model: &session.model,
                })?;
                session
                    .goal_store
                    .set(goal, true)
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
            }
            Ok(session)
        }
    }
}

/// What `/share` is about to publish, stated before anything leaves the
/// machine (mini-agent-p73n1): the upload is the full transcript, tool output
/// included, and a secret gist is readable by anyone who has its link.
#[cfg(feature = "export")]
pub(crate) fn share_confirmation(session: &crate::session::Session, html_bytes: usize) -> String {
    let tool_outputs = session
        .messages
        .iter()
        .filter(|message| message.role == crate::session::MessageRole::ToolResult)
        .count();
    format!(
        "/share uploads this session's full transcript ({}, {} tool output{}, which may include \
         file contents and secrets) as a secret GitHub gist, readable by anyone with the link.\n\
         Run /share confirm to upload it.",
        crate::byte_text::format_bytes(html_bytes as u64),
        tool_outputs,
        if tool_outputs == 1 { "" } else { "s" },
    )
}

#[cfg(feature = "export")]
async fn handle_share(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let filename = default_export_filename(&ctx.session.id);
    // Render the export only for the branches that need it: a usage error
    // must not pay for a full HTML export.
    match parts.get(1).map(|arg| arg.trim()) {
        Some("confirm") if parts.len() == 2 => {}
        None | Some("") => {
            let html = crate::extras::export::session_to_html(ctx.session);
            write_result(ctx.renderer, share_confirmation(ctx.session, html.len()));
            return Ok(());
        }
        Some(_) => {
            write_usage(ctx.renderer, "usage: /share, then /share confirm to upload");
            return Ok(());
        }
    }
    let html = crate::extras::export::session_to_html(ctx.session);
    let description = if ctx.session.name.is_empty() {
        "mini-agent session".to_string()
    } else {
        format!("mini-agent session: {}", ctx.session.name)
    };
    // The upload can take up to its request timeout: say so before waiting.
    write_ok(
        ctx.renderer,
        format!(
            "uploading {} to gist.github.com…",
            crate::byte_text::format_bytes(html.len() as u64)
        ),
    );
    let existing = ctx.session.shared_gist_id.as_ref().map(|id| id.to_string());
    match crate::extras::export::share_gist(&filename, &html, &description, existing.as_deref())
        .await
    {
        Ok(share) => {
            ctx.session.shared_gist_id = Some(share.id.as_str().into());
            let no_session = ctx.cli.no_session;
            let _ = persist_session_unless_ephemeral(no_session, ctx.session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            });
            let verb = if share.updated {
                "updated"
            } else {
                "shared as"
            };
            write_ok(
                ctx.renderer,
                format!(
                    "{verb} secret gist: {} (via {}; /unshare deletes it)",
                    share.url,
                    share.source.label()
                ),
            );
        }
        Err(e) => write_error(ctx.renderer, format!("share failed: {}", e)),
    }
    Ok(())
}

#[cfg(feature = "export")]
async fn handle_unshare(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let Some(id) = ctx.session.shared_gist_id.as_ref().map(|id| id.to_string()) else {
        write_ok(
            ctx.renderer,
            "this session has no shared gist (nothing to unshare)",
        );
        return Ok(());
    };
    match crate::extras::export::unshare_gist(&id).await {
        Ok(source) => {
            ctx.session.shared_gist_id = None;
            let no_session = ctx.cli.no_session;
            let _ = persist_session_unless_ephemeral(no_session, ctx.session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            });
            write_ok(
                ctx.renderer,
                format!("unshared: the gist was deleted (via {})", source.label()),
            );
        }
        Err(e) => write_error(ctx.renderer, format!("unshare failed: {}", e)),
    }
    Ok(())
}

async fn handle_rename(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 || parts[1].is_empty() {
        if ctx.session.name.is_empty() {
            write_ok(
                ctx.renderer,
                "current session has no name. Usage: /rename <name>",
            );
        } else {
            write_ok(
                ctx.renderer,
                format!(
                    "current session name: \"{}\". Usage: /rename <new-name>",
                    ctx.session.name
                ),
            );
        }
        return Ok(());
    }
    let new_name = parts[1..].join(" ").trim().to_string();
    let no_session = ctx.cli.no_session;
    // Mid-turn the disk snapshot stays at the settled pre-turn state; the
    // new name is saved with the turn when it settles.
    let turn_in_flight = *ctx.is_running;
    match mutate_and_persist_session(
        ctx.session,
        |session| rename_session_mutation(session, &new_name),
        |session| {
            if turn_in_flight {
                Ok(())
            } else {
                persist_session_unless_ephemeral(no_session, session, |notice| {
                    write_error(ctx.renderer, format!("warning: {notice}"))
                })
            }
        },
        crate::session::storage::load_session_exact,
    ) {
        Ok(PersistedMutation::Unchanged) => {
            write_ok(
                ctx.renderer,
                format!("session already named \"{new_name}\""),
            );
        }
        Ok(PersistedMutation::Persisted(())) => {
            write_ok(ctx.renderer, format!("session renamed to \"{new_name}\""));
        }
        Ok(PersistedMutation::PersistedWithWarning((), warning)) => {
            write_error(ctx.renderer, warning);
            write_ok(ctx.renderer, format!("session renamed to \"{new_name}\""));
        }
        Err(error) => {
            write_error(
                ctx.renderer,
                format!("failed to save renamed session: {error}"),
            );
            if is_persistence_restart_required(&error) {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Set the session name; `None` when it already has that name.
fn rename_session_mutation(session: &mut crate::session::Session, name: &str) -> Option<()> {
    if session.name == name {
        return None;
    }
    session.name = CompactString::new(name);
    Some(())
}

fn bounded_catalogue_field(value: &str) -> String {
    let clipped: String = value.chars().take(128).collect();
    crate::ui::events::sanitize_output(&clipped)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

async fn show_busy_sessions(ctx: &mut SlashCtx<'_>, all: bool) -> anyhow::Result<()> {
    let workspace = ctx.workspace.clone();
    let scope = crate::agent::runner::AgentWorkScope::new();
    let cleanup = crate::agent::runner::AgentRunCleanupGuard::auxiliary(scope.clone());
    let result = scope
        .run(async move {
            crate::agent::runner::spawn_blocking_scoped(move || {
                crate::session::catalogue::list_readonly(&workspace, all)
            })
            .await
        })
        .await;
    cleanup.settle().await;
    let catalogue = result??;
    write_ok(
        ctx.renderer,
        "saved sessions (read-only while a turn runs):",
    );
    let notice = catalogue.notice();
    for row in catalogue.rows {
        write_result(
            ctx.renderer,
            crate::ui::events::sanitize_output(&format!(
                "  {}  {}  {} ({})",
                row.id,
                bounded_catalogue_field(&row.title),
                bounded_catalogue_field(&row.model),
                bounded_catalogue_field(&row.provider)
            )),
        );
    }
    if let Some(notice) = notice {
        write_result(ctx.renderer, format!("catalogue: {notice}"));
    }
    Ok(())
}

/// Fewest id characters `/sessions delete` accepts as a prefix.
const MIN_DELETE_ID_PREFIX: usize = 8;

/// Deleting has no undo, so a unique but vague match (a substring of the name
/// or a short id prefix) is not enough: the query must be the exact id, the
/// exact name (case-insensitive) or a long enough id prefix.
fn delete_query_is_specific(query: &str, session: &crate::session::Session) -> bool {
    session.id == query
        || (!session.name.is_empty() && session.name.eq_ignore_ascii_case(query))
        || (query.len() >= MIN_DELETE_ID_PREFIX && session.id.starts_with(query))
}

async fn handle_sessions(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 || parts[1] == "--all" {
        let all = parts.get(1) == Some(&"--all");
        if *ctx.is_running {
            return show_busy_sessions(ctx, all).await;
        }
        // The catalogue parses up to 100 session files: read it off the UI
        // task while the picker shows "loading sessions…".
        ctx.input
            .start_loading_session_picker(ctx.workspace.clone(), all, "");
    } else if parts[1] == "delete" && parts.len() < 3 {
        write_usage(ctx.renderer, "usage: /sessions delete <id-or-name>");
    } else if parts[1] == "delete" {
        let prefix = parts[2].trim();
        let sessions = crate::session::storage::find_sessions_by_prefix(prefix)?;
        match crate::session::storage::select_session(prefix, sessions) {
            crate::session::storage::SessionSelection::NoMatch => {
                write_error(ctx.renderer, format!("no session matching '{}'", prefix));
            }
            crate::session::storage::SessionSelection::One(s)
                if !delete_query_is_specific(prefix, &s) =>
            {
                write_error(
                    ctx.renderer,
                    format!(
                        "'{prefix}' is too short to delete a session by; give the exact name or at least {MIN_DELETE_ID_PREFIX} characters of the id"
                    ),
                );
                write_result(ctx.renderer, format_session_line(&s));
            }
            crate::session::storage::SessionSelection::One(s) => {
                if s.id == ctx.session.id {
                    write_error(
                        ctx.renderer,
                        "cannot delete the active session; load another session first",
                    );
                    return Ok(());
                }
                let id = s.id.clone();
                let preview = s
                    .messages
                    .last()
                    .map(|m| format!("...{}", m.content.chars().take(40).collect::<String>()))
                    .unwrap_or_default();
                if let Err(e) = crate::session::storage::delete_session(&id) {
                    write_error(ctx.renderer, format!("failed to delete: {}", e));
                } else {
                    write_ok(
                        ctx.renderer,
                        format!("deleted session {} {}", short_id(&id), preview),
                    );
                }
            }
            crate::session::storage::SessionSelection::Ambiguous(sessions) => {
                write_error(
                    ctx.renderer,
                    format!("multiple sessions match '{}', be more specific", prefix),
                );
                for s in &sessions {
                    write_result(ctx.renderer, format_session_line(s));
                }
            }
        }
    } else {
        let prefix = parts[1].trim();
        let sessions = crate::session::storage::find_sessions_by_prefix(prefix)?;
        match crate::session::storage::select_session(prefix, sessions) {
            crate::session::storage::SessionSelection::NoMatch => {
                write_error(ctx.renderer, format!("no session matching '{}'", prefix));
            }
            crate::session::storage::SessionSelection::One(s) => {
                crate::startup::heap_future(|| resume_selected_session(*s, ctx)).await?;
            }
            crate::session::storage::SessionSelection::Ambiguous(sessions) => {
                write_error(
                    ctx.renderer,
                    format!("multiple sessions match '{}':", prefix),
                );
                for s in &sessions {
                    write_result(ctx.renderer, format_session_line(s));
                }
            }
        }
    }
    Ok(())
}

pub(crate) async fn resume_selected_session(
    s: crate::session::Session,
    ctx: &mut SlashCtx<'_>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !*ctx.is_running,
        "finish or stop the current turn before resuming a session"
    );
    let foreign = !crate::session::catalogue::same_workspace(&s.working_dir, ctx.workspace);
    let s = crate::session::catalogue::for_workspace(s, ctx.workspace)?;
    let msg_count = s.messages.len();
    // Loading a session another live process owns continues in a
    // fork rather than overwriting its turns (mini-agent-e42za).
    let (s, notice) = if ctx.cli.no_session || s.id == ctx.session.id {
        (s, None)
    } else {
        let resumed = crate::session::lock::claim_or_fork(s)?;
        (resumed.session, resumed.notice)
    };
    let previous_id = ctx.session.id.clone();
    let incoming_id = s.id.clone();
    if let Err(error) = ctx.replace_session(s).await {
        if incoming_id != previous_id {
            crate::session::lock::release_session(&incoming_id);
        }
        return Err(error);
    }
    if previous_id != ctx.session.id {
        crate::session::lock::release_session(&previous_id);
    }
    // Same notices a `--resume` launch gives the model (mini-agent-ji9iy).
    crate::startup::note_entered_session(
        ctx.session,
        ctx.sandbox,
        ctx.permission.as_ref(),
        ctx.workspace.root(),
        ctx.cli,
        ctx.cfg,
    );
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    if let Some(notice) = notice {
        write_error(ctx.renderer, notice);
    }
    if foreign {
        write_ok(
            ctx.renderer,
            "foreign history forked into current workspace; approvals and hidden redo removed",
        );
    }
    write_ok(ctx.renderer, format!("loaded session ({} msgs)", msg_count));
    Ok(())
}

async fn handle_fork(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if *ctx.is_running {
        write_error(
            ctx.renderer,
            "finish or stop the current turn before forking",
        );
        return Ok(());
    }
    let turn = match parts {
        [_] => None,
        [_, value] => match value.parse::<usize>() {
            Ok(turn) => Some(turn),
            Err(_) => {
                write_usage(ctx.renderer, "usage: /fork [user-turn number]");
                return Ok(());
            }
        },
        _ => {
            write_usage(ctx.renderer, "usage: /fork [user-turn number]");
            return Ok(());
        }
    };
    let mut fork = match crate::session::lock::fork_at_turn(ctx.session, turn) {
        Ok(fork) => fork,
        Err(error) => {
            write_error(ctx.renderer, format!("could not fork: {error}"));
            return Ok(());
        }
    };
    let id = fork.id.clone();
    // A fork that carries a native thinking chain has no owner yet: it is
    // published through its own startup publication (the same sequence as
    // `--fork-session`), which drops a chain the truncated transcript no longer
    // matches. Anything else takes the ordinary save.
    let saved =
        if !ctx.cli.no_session && crate::session::native_publication::is_native_bearing(&fork) {
            crate::session::native_publication::publish_new_session(&mut fork)
                .await
                .map(|cause| {
                    if let Some(cause) = cause {
                        write_result(ctx.renderer, cause.notice());
                    }
                })
        } else {
            persist_session_unless_ephemeral(ctx.cli.no_session, &mut fork, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            })
        };
    if let Err(error) = saved {
        crate::session::lock::release_session(&id);
        write_error(ctx.renderer, format!("could not save fork: {error}"));
        return Ok(());
    }
    crate::startup::heap_future(|| resume_selected_session(fork, ctx)).await?;
    write_ok(
        ctx.renderer,
        format!("forked into session {}", short_id(&id)),
    );
    Ok(())
}

async fn handle_clear(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match mutate_and_persist_session(
        ctx.session,
        clear_session_mutation,
        |session| {
            persist_session_unless_ephemeral(ctx.cli.no_session, session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            })
        },
        crate::session::storage::load_session_exact,
    ) {
        Ok(PersistedMutation::Persisted(())) => {}
        Ok(PersistedMutation::PersistedWithWarning((), warning)) => {
            write_error(ctx.renderer, warning);
        }
        Ok(PersistedMutation::Unchanged) => unreachable!("clear always changes the session"),
        Err(error) => {
            write_error(
                ctx.renderer,
                format!("failed to persist cleared session: {error}"),
            );
            if is_persistence_restart_required(&error) {
                return Err(error);
            }
            return Ok(());
        }
    }
    // Background tasks are reset only once the cleared session is saved, so a
    // refused clear leaves the live tasks running.
    #[cfg(feature = "subagents")]
    ctx.session.reset_background_tasks().await;
    #[cfg(feature = "hooks")]
    crate::extras::hooks::dispatch_session_end("clear").await;
    ctx.context.chain_declined.clear();
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    #[cfg(feature = "hooks")]
    {
        let notices = crate::extras::hooks::dispatch_session_start("clear").await;
        crate::extras::hooks::append_context_session(ctx.session, &notices.into_notices());
    }
    Ok(())
}

async fn handle_undo(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    // The stash decision is taken from the command line rather than from a
    // blocking stdin prompt: the crossterm event thread owns the tty while the
    // TUI runs, so any synchronous stdin read here either freezes the UI or
    // has its answer key stolen. Default is the safe choice (no stash).
    let stash = match parts.get(1).map(|p| p.trim()) {
        None | Some("") => false,
        Some("stash") => true,
        Some(other) => {
            write_error(
                ctx.renderer,
                format!("unknown /undo option '{}' (usage: /undo [stash])", other),
            );
            return Ok(());
        }
    };
    let removed = match mutate_and_persist_session(
        ctx.session,
        undo_session_mutation,
        |session| {
            persist_session_unless_ephemeral(ctx.cli.no_session, session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            })
        },
        crate::session::storage::load_session_exact,
    ) {
        Ok(PersistedMutation::Persisted(removed)) => removed,
        Ok(PersistedMutation::PersistedWithWarning(removed, warning)) => {
            write_error(ctx.renderer, warning);
            removed
        }
        Ok(PersistedMutation::Unchanged) => {
            write_ok(ctx.renderer, "nothing to undo");
            return Ok(());
        }
        Err(error) => {
            write_error(ctx.renderer, format!("failed to persist undo: {error}"));
            if is_persistence_restart_required(&error) {
                return Err(error);
            }
            return Ok(());
        }
    };
    // Only a persisted undo invalidates background tasks; a no-op or failed
    // undo must leave them running.
    #[cfg(feature = "subagents")]
    ctx.session.reset_background_tasks().await;
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(ctx.renderer, format!("removed {} message(s)", removed));

    if !stash {
        write_ok(
            ctx.renderer,
            "working tree left untouched (use `/undo stash` to also git stash changes)",
        );
    } else {
        match crate::ui::git_stash_in_workspace(ctx.workspace.root()).await {
            Ok(_) => {
                write_ok(ctx.renderer, "git stash done");
            }
            // The runner already reports `git stash failed: <stderr>`.
            Err(error) => {
                write_error(ctx.renderer, error);
            }
        }
    }

    Ok(())
}

async fn handle_redo(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match mutate_and_persist_session(
        ctx.session,
        redo_session_mutation,
        |session| {
            persist_session_unless_ephemeral(ctx.cli.no_session, session, |notice| {
                write_error(ctx.renderer, format!("warning: {notice}"))
            })
        },
        crate::session::storage::load_session_exact,
    ) {
        Ok(PersistedMutation::Persisted(())) => {}
        Ok(PersistedMutation::PersistedWithWarning((), warning)) => {
            write_error(ctx.renderer, warning);
        }
        Ok(PersistedMutation::Unchanged) => {
            write_ok(ctx.renderer, "nothing to redo");
            return Ok(());
        }
        Err(error) => {
            write_error(ctx.renderer, format!("failed to persist redo: {error}"));
            if is_persistence_restart_required(&error) {
                return Err(error);
            }
            return Ok(());
        }
    }
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(ctx.renderer, "restored the last rewind");
    Ok(())
}

fn clear_session_mutation(session: &mut crate::session::Session) -> Option<()> {
    session.pending_question = None;
    session.file_checkpoints = Default::default();
    session.messages.clear();
    session.total_estimated_tokens = 0;
    session.total_input_tokens = 0;
    session.total_output_tokens = 0;
    session.reset_calibration();
    session.compactions.clear();
    // The futile-compaction byte floor described the cleared history.
    session.bytes_after_last_compaction = None;
    session.rewind_undo = None;
    session.mark_history_changed();
    session.read_tracker.clear();
    session.updated_at = CompactString::new(crate::session::rfc3339_utc(jiff::Timestamp::now()));
    Some(())
}

fn undo_session_mutation(session: &mut crate::session::Session) -> Option<usize> {
    let removed = undo_last(session);
    if removed == 0 {
        None
    } else {
        session.updated_at =
            CompactString::new(crate::session::rfc3339_utc(jiff::Timestamp::now()));
        Some(removed)
    }
}

fn redo_session_mutation(session: &mut crate::session::Session) -> Option<()> {
    if session.redo() {
        session.updated_at =
            CompactString::new(crate::session::rfc3339_utc(jiff::Timestamp::now()));
        Some(())
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PersistedMutation<T> {
    Unchanged,
    Persisted(T),
    PersistedWithWarning(T, String),
}

fn mutate_and_persist_session<T>(
    session: &mut crate::session::Session,
    mutate: impl FnOnce(&mut crate::session::Session) -> Option<T>,
    persist: impl FnOnce(&mut crate::session::Session) -> anyhow::Result<()>,
    load_persisted: impl FnOnce(&str) -> anyhow::Result<Option<crate::session::Session>>,
) -> anyhow::Result<PersistedMutation<T>> {
    let previous = session.clone();
    let Some(result) = mutate(session) else {
        return Ok(PersistedMutation::Unchanged);
    };
    if let Err(error) = persist(session) {
        let candidate = serde_json::to_vec(session).map_err(|serialization_error| {
            *session = previous.clone();
            persistence_restart_required(format!(
                "save failed ({error}); candidate reconciliation failed ({serialization_error}); previous in-memory state was restored but disk state is unknown—restart before continuing"
            ))
        })?;
        let previous_wire = serde_json::to_vec(&previous).map_err(|serialization_error| {
            *session = previous.clone();
            persistence_restart_required(format!(
                "save failed ({error}); previous-state reconciliation failed ({serialization_error}); previous in-memory state was restored but disk state is unknown—restart before continuing"
            ))
        })?;
        match load_persisted(&session.id) {
            Ok(Some(on_disk)) => {
                let on_disk_wire = serde_json::to_vec(&on_disk).map_err(|serialization_error| {
                    *session = previous.clone();
                    persistence_restart_required(format!(
                        "save failed ({error}); persisted-state reconciliation failed ({serialization_error}); previous in-memory state was restored but disk state is unknown—restart before continuing"
                    ))
                })?;
                if on_disk_wire == candidate {
                    return Ok(PersistedMutation::PersistedWithWarning(
                        result,
                        format!(
                            "session mutation was committed, but post-commit verification reported an error; live state was retained to match disk: {error}"
                        ),
                    ));
                }
                if on_disk_wire == previous_wire {
                    *session = previous;
                    anyhow::bail!(
                        "save failed before commit; previous session was restored: {error}"
                    );
                }
                *session = previous;
                return Err(persistence_restart_required(format!(
                    "save failed and disk contains a different session state ({error}); the previous live state was retained without autosaving and mini-agent must restart to load the authoritative disk state"
                )));
            }
            Ok(None) => {
                *session = previous;
                anyhow::bail!(
                    "save failed and no persisted session was found; previous in-memory state was restored: {error}"
                );
            }
            Err(reconcile_error) => {
                *session = previous;
                return Err(persistence_restart_required(format!(
                    "save failed ({error}); disk reconciliation also failed ({reconcile_error}); previous in-memory state was restored without autosaving and mini-agent must restart before continuing"
                )));
            }
        }
    }
    Ok(PersistedMutation::Persisted(result))
}

#[derive(Debug)]
struct PersistenceRestartRequired(String);

impl std::fmt::Display for PersistenceRestartRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PersistenceRestartRequired {}

fn persistence_restart_required(message: String) -> anyhow::Error {
    PersistenceRestartRequired(message).into()
}

pub(crate) fn is_persistence_restart_required(error: &anyhow::Error) -> bool {
    error.downcast_ref::<PersistenceRestartRequired>().is_some()
}

fn persist_session_unless_ephemeral(
    no_session: bool,
    session: &mut crate::session::Session,
    notice: impl FnMut(&str),
) -> anyhow::Result<()> {
    if no_session {
        Ok(())
    } else {
        crate::session::storage::save_session_recovering(session, notice)
    }
}

async fn handle_rewind(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let targets = crate::ui::rewind_targets(ctx.session);
    if targets.is_empty() {
        write_ok(ctx.renderer, "nothing to rewind to");
        return Ok(());
    }
    ctx.input.start_rewind_picker(
        targets,
        crate::ui::pickers::rewind::RewindBinding::capture(ctx.session, ctx.workspace)?,
    );
    Ok(())
}

/// Apply a confirmed user-turn selection and put its editable input back in
/// the editor. A recorded shell turn contributes its command, never its output.
pub(crate) fn rewind_selected_turn(
    session: &mut crate::session::Session,
    input: &mut crate::ui::input::InputEditor,
    index: usize,
) -> usize {
    let Some(message) = session
        .messages
        .get(index)
        .filter(|message| message.role == crate::session::MessageRole::User)
    else {
        return 0;
    };
    let text = crate::session::shell_interaction_command(&message.content)
        .unwrap_or(&message.content)
        .to_string();
    let removed = session.rewind_to(index);
    if removed > 0 {
        input.load_text(&text);
    }
    removed
}

async fn handle_retry(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let last_user = ctx
        .session
        .messages
        .iter()
        .rev()
        .find(|m| m.role == crate::session::MessageRole::User)
        .cloned();
    match last_user {
        Some(msg) => {
            // A recorded `!command` retries as the command, not its transcript.
            let text =
                crate::session::shell_interaction_command(&msg.content).unwrap_or(&msg.content);
            ctx.input.load_text(text);
            write_ok(ctx.renderer, "edit last message and press Enter to retry");
        }
        None => {
            write_ok(ctx.renderer, "no previous message to retry");
        }
    }
    Ok(())
}

/// Fenced code blocks of `markdown` in order (fence markers excluded). An
/// unterminated final fence counts as a block that runs to the end.
fn fenced_code_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<(char, usize, Vec<&str>)> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let fence = trimmed
            .chars()
            .next()
            .filter(|c| matches!(c, '`' | '~'))
            .map(|c| (c, trimmed.chars().take_while(|x| *x == c).count()))
            .filter(|(_, run)| *run >= 3);
        match (&mut current, fence) {
            (None, Some((c, run))) => current = Some((c, run, Vec::new())),
            (Some((open, run, body)), Some((c, found)))
                if c == *open && found >= *run && trimmed[found..].trim().is_empty() =>
            {
                blocks.push(body.join("\n"));
                current = None;
            }
            (Some((_, _, body)), _) => body.push(line),
            (None, None) => {}
        }
    }
    if let Some((_, _, body)) = current {
        blocks.push(body.join("\n"));
    }
    blocks
}

/// What `/copy [N]` puts on the clipboard: the last assistant reply, or its
/// Nth fenced code block (1-based). The error text is shown to the user.
fn copy_selection(last_reply: Option<&str>, argument: &str) -> Result<(String, String), String> {
    let reply = last_reply
        .filter(|reply| !reply.trim().is_empty())
        .ok_or("no assistant reply to copy yet")?;
    let argument = argument.trim();
    if argument.is_empty() {
        return Ok((reply.to_string(), "last reply".to_string()));
    }
    let number: usize =
        argument.parse().ok().filter(|n| *n >= 1).ok_or(
            "usage: /copy [N]  (N = the Nth code block of the last reply, counting from 1)",
        )?;
    let blocks = fenced_code_blocks(reply);
    match blocks.get(number - 1) {
        Some(block) => Ok((
            block.clone(),
            format!("code block {number} of {}", blocks.len()),
        )),
        None if blocks.is_empty() => {
            Err("the last reply has no code blocks; /copy copies all of it".into())
        }
        None => Err(format!(
            "the last reply has {} code block{}; /copy 1..{} selects one",
            blocks.len(),
            if blocks.len() == 1 { "" } else { "s" },
            blocks.len()
        )),
    }
}

/// `/copy [N]`: copy the last assistant reply (or its Nth code block) to the
/// clipboard, with the same OSC 52 / platform fallback and 4 MiB cap as a
/// mouse selection. The outcome (or why nothing was copied) is always shown.
async fn handle_copy(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let last = ctx
        .session
        .messages
        .iter()
        .rev()
        .find(|m| m.role == crate::session::MessageRole::Assistant)
        .map(|m| m.content.to_string());
    let (text, what) = match copy_selection(last.as_deref(), parts.get(1).copied().unwrap_or("")) {
        Ok(selected) => selected,
        Err(error) => {
            write_error(ctx.renderer, error);
            return Ok(());
        }
    };
    let bytes = text.len();
    match crate::ui::renderer::copy_to_clipboard(&text).await {
        Ok(crate::ui::renderer::ClipboardCopyOutcome::Confirmed) => {
            write_ok(ctx.renderer, format!("copied {what} ({bytes} bytes)"))
        }
        Ok(crate::ui::renderer::ClipboardCopyOutcome::FallbackRequested) => write_ok(
            ctx.renderer,
            format!(
                "copy of {what} ({bytes} bytes) requested through the terminal; it cannot confirm"
            ),
        ),
        Err(error) => write_error(
            ctx.renderer,
            format!(
                "copy failed: {error}; nothing was copied (use /export to save the transcript, or /copy N for one code block)"
            ),
        ),
    }
    Ok(())
}

async fn handle_quit(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    *ctx.is_running = false;
    Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "quit").into())
}

/// `/history [n|query]`: the last `n` entries (default 10, at most 1,000),
/// or the newest 50 entries containing `query` (case-insensitive).
pub(crate) fn history_lines(
    entries: &[crate::session::chat_history::ChatHistoryEntry],
    argument: &str,
) -> Vec<String> {
    const DEFAULT_SHOWN: usize = 10;
    const MAX_SHOWN: usize = 1_000;
    const MAX_MATCHES: usize = 50;
    let argument = argument.trim();
    let (selected, label): (Vec<&crate::session::chat_history::ChatHistoryEntry>, String) =
        match argument.parse::<usize>() {
            Ok(count) if !argument.is_empty() => {
                let count = count.clamp(1, MAX_SHOWN);
                let start = entries.len().saturating_sub(count);
                (
                    entries[start..].iter().collect(),
                    format!("showing last {}", entries.len() - start),
                )
            }
            _ if argument.is_empty() => {
                let start = entries.len().saturating_sub(DEFAULT_SHOWN);
                (
                    entries[start..].iter().collect(),
                    format!(
                        "showing last {}; /history <n> or /history <text>",
                        entries.len() - start
                    ),
                )
            }
            _ => {
                let needle = argument.to_lowercase();
                let mut matches: Vec<_> = entries
                    .iter()
                    .rev()
                    .filter(|entry| entry.content.to_lowercase().contains(&needle))
                    .take(MAX_MATCHES)
                    .collect();
                matches.reverse();
                let label = format!("{} newest matches for {argument:?}", matches.len());
                (matches, label)
            }
        };
    let mut lines: Vec<String> = selected
        .iter()
        .map(|entry| format!("  {}", crate::ui::pickers::history::preview(&entry.content)))
        .collect();
    lines.push(format!("  ... ({label}; Ctrl+R searches interactively)"));
    lines
}

async fn handle_history(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match crate::session::chat_history::load_history() {
        Ok(entries) => {
            if entries.is_empty() {
                write_ok(ctx.renderer, "no chat history");
            } else {
                write_ok(
                    ctx.renderer,
                    format!("global chat history ({} entries):", entries.len()),
                );
                let argument = parts[1..].join(" ");
                for line in history_lines(&entries, &argument) {
                    write_result(ctx.renderer, crate::ui::events::sanitize_output(&line));
                }
            }
        }
        Err(e) => {
            write_error(ctx.renderer, format!("failed to load chat history: {}", e));
        }
    }
    Ok(())
}

#[cfg(test)]
mod imih0_history_tests {
    #[test]
    fn history_shows_n_entries_or_query_matches() {
        let entries: Vec<_> = (0..30)
            .map(|i| crate::session::chat_history::ChatHistoryEntry {
                content: format!("prompt number {i}"),
                timestamp: Default::default(),
            })
            .collect();
        assert_eq!(super::history_lines(&entries, "").len(), 11);
        assert_eq!(super::history_lines(&entries, "25").len(), 26);
        let matches = super::history_lines(&entries, "number 2");
        assert!(matches.iter().any(|line| line.contains("prompt number 21")));
        assert!(!matches.iter().any(|line| line.contains("prompt number 3")));
    }
}

#[cfg(all(test, feature = "export"))]
mod import_tests {
    #[test]
    fn public_export_names_use_mini_agent_and_a_character_safe_id_prefix() {
        assert_eq!(
            super::default_export_filename("12345678-rest"),
            "mini-agent-session-12345678.html"
        );
        assert_eq!(
            super::default_export_filename("短い"),
            "mini-agent-session-短い.html"
        );
        assert_eq!(
            super::default_export_filename(""),
            "mini-agent-session-.html"
        );
    }
    #[test]
    fn nvnkx295_repeat_default_exports_take_numbered_names() {
        assert_eq!(
            super::numbered_export_filename("mini-agent-session-ab12.html", 2),
            "mini-agent-session-ab12-2.html"
        );
        assert_eq!(super::numbered_export_filename("noext", 3), "noext-3");
    }
    use super::{commit_staged_import, parse_imported_session, resolve_export_path};
    use crate::config::Config;
    use crate::extras::export::session_to_jsonl;
    use crate::session::{MessageRole, Session};
    use std::cell::RefCell;
    use std::path::Path;

    #[test]
    fn relative_exports_resolve_against_the_active_workspace() {
        assert_eq!(
            resolve_export_path(Path::new("/active-worktree"), "session.html"),
            Path::new("/active-worktree/session.html")
        );
        assert_eq!(
            resolve_export_path(Path::new("/active-worktree"), "/tmp/session.html"),
            Path::new("/tmp/session.html")
        );
    }

    #[test]
    fn export_publication_is_create_only() {
        let directory = std::env::temp_dir().join(format!(
            "mini-agent-export-create-only-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("session.html");
        crate::fs::atomic_create_sync(&path, b"first").unwrap();
        let error = crate::fs::atomic_create_sync(&path, b"second").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn session_jsonl_slash_import_round_trip() {
        let mut exported = Session::new("source-provider", "source-model", 64_000, "source name");
        exported.created_at = "2026-07-29T12:00:00Z".into();
        exported.add_message(MessageRole::User, "first");
        exported.add_message(MessageRole::Assistant, "second");
        let jsonl = session_to_jsonl(&exported).unwrap();

        let mut current = Session::new("current-provider", "current-model", 128_000, "current");
        current.working_dir = "stale-session-workspace".into();
        let workspace = Path::new("active-workspace");
        let cfg = Config::default();
        let imported = parse_imported_session(&jsonl, &current, &cfg, workspace).unwrap();
        assert_eq!(imported.id, exported.id);
        assert_eq!(imported.name, exported.name);
        assert_eq!(imported.provider, exported.provider);
        assert_eq!(imported.model, exported.model);
        assert_eq!(imported.created_at, exported.created_at);
        // Nothing here knows `source-model`, so the window the export
        // recorded beats the generic fallback.
        assert_eq!(imported.context_window, 64_000);
        assert_eq!(Path::new(imported.working_dir.as_str()), workspace);
        assert_eq!(imported.messages.len(), exported.messages.len());
        for (imported, original) in imported.messages.iter().zip(&exported.messages) {
            assert_eq!(imported.role, original.role);
            assert_eq!(imported.content, original.content);
            assert_eq!(imported.estimated_tokens, original.estimated_tokens);
        }

        let persisted = serde_json::to_string(&imported).unwrap();
        let reloaded: Session = serde_json::from_str(&persisted).unwrap();
        assert_eq!(reloaded.id, exported.id);
        assert_eq!(reloaded.messages.len(), exported.messages.len());
    }

    /// A JSONL export round-trips its goal and its totals rather than
    /// importing as a fresh, goal-less session that never spent anything
    /// (mini-agent-5955n).
    #[test]
    fn session_jsonl_import_restores_the_goal_and_totals() {
        let mut exported = Session::new("openrouter", "source-model", 64_000, "with goal");
        exported.add_message(MessageRole::User, "first");
        exported.total_input_tokens = 1_200;
        exported.total_output_tokens = 340;
        exported.total_cached_input_tokens = 50;
        exported.total_real_input_tokens = 1_150;
        exported.total_cost = 0.42;
        #[cfg(feature = "goal")]
        {
            let mut goal = crate::extras::goal::Goal::new(
                "retire the legacy exporter",
                vec!["tests pass".into()],
            )
            .unwrap();
            goal.checks
                .push(crate::extras::goal::GoalCheck::new("never-exported"));
            goal.status = crate::extras::goal::GoalStatus::Paused;
            goal.paused_reason = Some(crate::extras::goal::PauseReason::NoProgress);
            goal.progress.rounds = 7;
            goal.progress.tokens_used = 9_000;
            goal.progress.active_secs = 120;
            exported.goal_store.set(goal, false).unwrap();
        }
        let jsonl = session_to_jsonl(&exported).unwrap();

        let current = Session::new("current-provider", "current-model", 128_000, "current");
        let cfg = Config::default();
        let imported =
            parse_imported_session(&jsonl, &current, &cfg, Path::new("active-workspace")).unwrap();
        assert_eq!(imported.total_input_tokens, 1_200);
        assert_eq!(imported.total_output_tokens, 340);
        assert_eq!(imported.total_cached_input_tokens, 50);
        assert_eq!(imported.total_real_input_tokens, 1_150);
        assert!((imported.total_cost - 0.42).abs() < 1e-9);

        #[cfg(feature = "goal")]
        {
            let goal = imported.goal_store.snapshot().expect("the goal imports");
            assert_eq!(goal.objective, "retire the legacy exporter");
            assert_eq!(goal.criteria, vec!["tests pass".to_string()]);
            assert_eq!(goal.status, crate::extras::goal::GoalStatus::Paused);
            assert_eq!(
                goal.paused_reason,
                Some(crate::extras::goal::PauseReason::NoProgress)
            );
            assert_eq!(goal.progress.rounds, 7);
            assert_eq!(goal.progress.tokens_used, 9_000);
            assert_eq!(goal.progress.active_secs, 120);
            // Checks come from this installation, never from the file.
            assert!(goal.checks.is_empty(), "{:?}", goal.checks);

            // A status this build does not know parks the goal.
            let tampered = jsonl.replace("\"status\":\"paused\"", "\"status\":\"exploded\"");
            let imported =
                parse_imported_session(&tampered, &current, &cfg, Path::new("active-workspace"))
                    .unwrap();
            let goal = imported.goal_store.snapshot().unwrap();
            assert_eq!(goal.status, crate::extras::goal::GoalStatus::Paused);
            assert_eq!(
                goal.paused_reason,
                Some(crate::extras::goal::PauseReason::UnknownStatusOnLoad)
            );
        }
    }

    #[test]
    fn native_session_import_remains_exact() {
        let mut native = Session::new("native-provider", "native-model", 32_000, "native");
        native.input_token_cost = 1.25;
        native.output_token_cost = 2.5;
        native.working_dir = "/saved/workspace-b".into();
        let mut current = Session::new("current", "current", 128_000, "current");
        current.working_dir = "stale-session-workspace".into();
        let workspace = Path::new("active-workspace");
        let content = serde_json::to_string_pretty(&native).unwrap();
        let cfg = Config::default();
        let imported = parse_imported_session(&content, &current, &cfg, workspace).unwrap();
        assert_eq!(imported.id, native.id);
        assert_eq!(imported.provider, native.provider);
        assert_eq!(imported.context_window, native.context_window);
        assert_eq!(imported.input_token_cost, native.input_token_cost);
        assert_eq!(imported.output_token_cost, native.output_token_cost);
        assert_eq!(Path::new(imported.working_dir.as_str()), workspace);
    }

    #[test]
    fn native_session_import_discards_concealed_redo_history() {
        let mut native = Session::new("native-provider", "native-model", 32_000, "native");
        native.add_message(MessageRole::User, "concealed");
        native.add_message(MessageRole::Assistant, "history");
        native
            .permission_allowlist
            .push(crate::session::PermissionAllowEntry {
                tool: "write".into(),
                pattern: "**".into(),
            });
        assert_eq!(native.rewind_to(0), 2);
        assert!(native.messages.is_empty());
        assert!(native.rewind_undo.is_some());

        let current = Session::new("current", "current", 128_000, "current");
        let imported = parse_imported_session(
            &serde_json::to_string(&native).unwrap(),
            &current,
            &Config::default(),
            Path::new("active-workspace"),
        )
        .unwrap();
        assert!(imported.messages.is_empty());
        assert!(imported.rewind_undo.is_none());
        assert!(imported.permission_allowlist.is_empty());
    }

    #[test]
    fn malformed_import_does_not_mutate_current_session() {
        let current = Session::new("current", "current", 128_000, "current");
        let original_id = current.id.clone();
        let original_messages = current.messages.len();

        let error = parse_imported_session(
            "{\"id\":",
            &current,
            &Config::default(),
            Path::new("active-workspace"),
        )
        .expect_err("malformed input must fail");
        assert!(error.to_string().contains("not valid JSON"));
        assert_eq!(current.id, original_id);
        assert_eq!(current.messages.len(), original_messages);
    }

    #[test]
    fn import_commit_is_save_first_and_transactional() {
        let mut session = String::from("old session");
        let mut client = String::from("old client");
        let mut agent = Some(String::from("old agent"));
        let error = commit_staged_import(
            &mut session,
            &mut client,
            &mut agent,
            String::from("new session"),
            String::from("new client"),
            String::from("new agent"),
            |_| anyhow::bail!("injected save failure"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected save failure"));
        assert_eq!(session, "old session");
        assert_eq!(client, "old client");
        assert_eq!(agent.as_deref(), Some("old agent"));

        let persisted = RefCell::new(None);
        commit_staged_import(
            &mut session,
            &mut client,
            &mut agent,
            String::from("new session"),
            String::from("new client"),
            String::from("new agent"),
            |candidate| {
                *persisted.borrow_mut() = Some(serde_json::to_string(candidate)?);
                Ok(())
            },
        )
        .unwrap();
        let reloaded: String =
            serde_json::from_str(persisted.borrow().as_deref().unwrap()).unwrap();
        assert_eq!(reloaded, "new session");
        assert_eq!(session, "new session");
        assert_eq!(client, "new client");
        assert_eq!(agent.as_deref(), Some("new agent"));
    }
}

#[cfg(test)]
mod session_id_tests {
    use super::{delete_query_is_specific, short_id, validate_imported_session_id};

    #[test]
    fn delete_needs_an_exact_name_or_a_long_id_prefix() {
        let mut session = crate::session::Session::new("p", "m", 1, "");
        session.id = "123e4567-e89b-12d3-a456-426614174000".into();
        session.name = "Work".into();
        assert!(delete_query_is_specific(&session.id, &session));
        assert!(delete_query_is_specific("work", &session));
        assert!(delete_query_is_specific("123e4567-e", &session));
        assert!(!delete_query_is_specific("123", &session));
        assert!(!delete_query_is_specific("wor", &session));
    }

    #[test]
    fn short_id_is_char_safe_for_short_and_non_ascii_ids() {
        assert_eq!(short_id("123e4567-e89b-12d3-a456-426614174000"), "123e4567");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(short_id(""), "");
        // 8 chars, not 8 bytes: byte slicing would panic inside 'é'.
        assert_eq!(short_id("éééééééééé"), "éééééééé");
        assert_eq!(short_id("日本語テスト"), "日本語テスト");
    }

    #[test]
    fn imported_session_id_must_be_uuid_shaped() {
        assert!(validate_imported_session_id("123e4567-e89b-12d3-a456-426614174000").is_ok());
        assert!(validate_imported_session_id("123E4567-E89B-12D3-A456-426614174000").is_ok());
        for bad in [
            "",
            "abc",
            "123e4567e89b12d3a456426614174000",
            "../../etc/passwd",
            "日本語テスト-e89b-12d3-a456-426614174000",
            "{123e4567-e89b-12d3-a456-426614174000}",
            "urn:uuid:123e4567-e89b-12d3-a456-426614174000",
        ] {
            let error = validate_imported_session_id(bad).unwrap_err().to_string();
            assert!(error.contains("not a UUID"), "{bad}: {error}");
        }
    }
}

#[cfg(test)]
mod session_persistence_tests {
    use super::{
        PersistedMutation, clear_session_mutation, is_persistence_restart_required,
        mutate_and_persist_session, persist_session_unless_ephemeral, redo_session_mutation,
        rename_session_mutation, undo_session_mutation,
    };
    use crate::session::{MessageRole, Session};
    use std::cell::{Cell, RefCell};

    fn session_with_turn() -> Session {
        let mut session = Session::new("provider", "model", 128_000, "persistence");
        session.add_message(MessageRole::User, "question");
        session.add_message(MessageRole::Assistant, "answer");
        session
    }

    fn reload(snapshot: &RefCell<Option<String>>) -> Session {
        serde_json::from_str(snapshot.borrow().as_deref().expect("snapshot must exist")).unwrap()
    }

    #[test]
    fn clear_session_mutation_drops_the_stale_futile_compaction_byte_floor() {
        let mut session = session_with_turn();
        session.bytes_after_last_compaction = Some(26 * 1024 * 1024);
        clear_session_mutation(&mut session);
        assert!(session.bytes_after_last_compaction.is_none());
    }

    #[test]
    fn clear_drops_the_compaction_futility_floor() {
        // mini-agent-24lo9
        let mut session = session_with_turn();
        session.bytes_after_last_compaction = Some(30 << 20);
        clear_session_mutation(&mut session);
        assert_eq!(session.bytes_after_last_compaction, None);
    }

    #[test]
    fn slash_session_mutation_persistence_survives_immediate_reload() {
        let snapshot = RefCell::new(None);
        let mut session = session_with_turn();
        let original_messages = session.messages.clone();

        let removed = mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |candidate| {
                *snapshot.borrow_mut() = Some(serde_json::to_string(candidate)?);
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(removed, PersistedMutation::Persisted(2));
        assert!(session.messages.is_empty());
        let mut reloaded_undo = reload(&snapshot);
        assert!(reloaded_undo.messages.is_empty());
        assert!(reloaded_undo.redo(), "restart must retain the redo point");
        assert_eq!(reloaded_undo.messages.len(), original_messages.len());

        mutate_and_persist_session(
            &mut session,
            redo_session_mutation,
            |candidate| {
                *snapshot.borrow_mut() = Some(serde_json::to_string(candidate)?);
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        let mut reloaded_redo = reload(&snapshot);
        assert_eq!(reloaded_redo.messages.len(), original_messages.len());
        assert!(!reloaded_redo.redo(), "a consumed redo must stay consumed");

        mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |_| Ok(()),
            |_| Ok(None),
        )
        .unwrap();
        assert!(session.rewind_undo.is_some());
        session.total_input_tokens = 7;
        session.total_output_tokens = 3;
        mutate_and_persist_session(
            &mut session,
            clear_session_mutation,
            |candidate| {
                *snapshot.borrow_mut() = Some(serde_json::to_string(candidate)?);
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        let mut reloaded_clear = reload(&snapshot);
        assert_eq!(
            (
                reloaded_clear.total_input_tokens,
                reloaded_clear.total_output_tokens
            ),
            (0, 0),
            "/clear must reset the status-line in:/out: counters"
        );
        assert!(reloaded_clear.messages.is_empty());
        assert_eq!(reloaded_clear.total_estimated_tokens, 0);
        assert_eq!(reloaded_clear.calibrated_tokens, 0);
        assert_eq!(reloaded_clear.calibrated_msg_count, 0);
        assert!(reloaded_clear.compactions.is_empty());
        assert!(
            !reloaded_clear.redo(),
            "clear must invalidate the redo point"
        );
    }

    #[test]
    fn slash_session_mutation_persistence_undoes_a_tool_bearing_turn() {
        let snapshot = RefCell::new(None);
        let mut session = session_with_turn();
        session.add_message(MessageRole::User, "read and search");
        for (id, name) in [("call-read", "read"), ("call-grep", "grep")] {
            session.add_tool_call_with_id(id, name, &serde_json::json!({"path":"x"}));
            session.add_tool_result_with_id(id, name, "completed");
            session.record_tool_call_provenance(
                id,
                crate::session::PersistedCallProvenance {
                    provider_item_id: Some(format!("item-{id}").into()),
                    provider_call_id: Some(id.into()),
                    reasoning: vec![crate::session::PersistedReasoning {
                        id: Some(format!("reason-{id}").into()),
                        blocks: vec![crate::session::PersistedReasoningBlock::Summary {
                            text: "checked".into(),
                        }],
                    }],
                    ..Default::default()
                },
            );
        }
        session.add_message(MessageRole::Assistant, "done");
        session.total_input_tokens = 42;
        session.total_cost = 0.25;
        session.calibrated_tokens = 1000;
        session.calibrated_msg_count = session.messages.len();
        let messages = serde_json::to_value(&session.messages).unwrap();
        let provenance = session.tool_call_provenance.clone();
        assert_eq!(
            mutate_and_persist_session(
                &mut session,
                undo_session_mutation,
                |candidate| {
                    *snapshot.borrow_mut() = Some(serde_json::to_string(candidate)?);
                    Ok(())
                },
                |_| Ok(None)
            )
            .unwrap(),
            PersistedMutation::Persisted(6)
        );
        assert_eq!(session.messages.len(), 2);
        assert!(session.tool_call_provenance.is_empty());
        assert_eq!(session.total_input_tokens, 42);
        assert_eq!(session.total_cost, 0.25);
        let mut restarted = reload(&snapshot);
        assert!(restarted.redo());
        assert_eq!(serde_json::to_value(&restarted.messages).unwrap(), messages);
        assert_eq!(restarted.tool_call_provenance, provenance);
        assert_eq!(restarted.calibrated_tokens, 1000);
        assert_eq!(restarted.calibrated_msg_count, restarted.messages.len());
        assert_eq!(restarted.total_input_tokens, 42);
        assert_eq!(restarted.total_cost, 0.25);
        assert!(!restarted.redo());
    }

    #[test]
    fn slash_session_mutation_undoes_shell_and_incomplete_tool_turns() {
        let mut session = session_with_turn();
        session.add_shell_interaction("!echo example", "example");
        assert_eq!(undo_session_mutation(&mut session), Some(1));
        assert_eq!(session.messages.len(), 2);
        assert!(session.redo());
        assert!(
            session
                .messages
                .last()
                .unwrap()
                .content
                .contains("!echo example")
        );
        session.add_message(MessageRole::User, "pending turn");
        session.add_tool_call_with_id("pending", "read", &serde_json::json!({"path":"x"}));
        assert_eq!(undo_session_mutation(&mut session), Some(2));
        assert_eq!(session.messages.len(), 3);
        // A summary/assistant with no user boundary is not an exchange.
        let mut no_user = Session::new("p", "m", 1000, "");
        no_user.add_message(MessageRole::System, "summary");
        no_user.add_message(MessageRole::Assistant, "unpaired");
        assert_eq!(undo_session_mutation(&mut no_user), None);
        assert_eq!(no_user.messages.len(), 2);
    }

    /// mini-agent-yjupx: /rename goes through the guarded persist: it never
    /// writes under --no-session, and a failed save restores the old name.
    #[test]
    fn rename_is_guarded_and_rolls_back_a_failed_save() {
        let mut session = session_with_turn();
        session.name = "old".into();
        assert_eq!(
            persist_session_unless_ephemeral(true, &mut session, |_| {}).ok(),
            Some(()),
            "--no-session must not touch storage"
        );
        let outcome = mutate_and_persist_session(
            &mut session,
            |s| rename_session_mutation(s, "old"),
            |_| panic!("an unchanged name must not save"),
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(outcome, PersistedMutation::Unchanged);

        let persisted_before = session.clone();
        let error = mutate_and_persist_session(
            &mut session,
            |s| rename_session_mutation(s, "new"),
            |_| anyhow::bail!("disk full"),
            |_| Ok(Some(persisted_before)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("disk full"));
        assert_eq!(session.name, "old");

        let saved = RefCell::new(None);
        mutate_and_persist_session(
            &mut session,
            |s| rename_session_mutation(s, "new"),
            |candidate| {
                *saved.borrow_mut() = Some(candidate.name.to_string());
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(session.name, "new");
        assert_eq!(saved.borrow().as_deref(), Some("new"));
    }

    #[test]
    fn slash_session_mutation_persistence_rolls_back_failed_save() {
        let mut session = session_with_turn();
        let persisted_before = session.clone();
        let before = serde_json::to_string(&session).unwrap();
        let error = mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |_| anyhow::bail!("injected persistence failure"),
            |_| Ok(Some(persisted_before)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected persistence failure"));
        assert_eq!(serde_json::to_string(&session).unwrap(), before);
        assert!(session.rewind_undo.is_none());
    }

    #[test]
    fn slash_session_mutation_persistence_retains_post_commit_state() {
        let mut session = session_with_turn();
        let committed = RefCell::new(None);
        let outcome = mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |candidate| {
                *committed.borrow_mut() = Some(candidate.clone());
                anyhow::bail!("injected post-commit verification failure")
            },
            |_| Ok(committed.borrow().clone()),
        )
        .unwrap();
        let PersistedMutation::PersistedWithWarning(2, warning) = outcome else {
            panic!("committed candidate must be retained with a warning");
        };
        assert!(warning.contains("post-commit verification"));
        assert!(session.messages.is_empty());
        assert!(session.rewind_undo.is_some());
    }

    #[test]
    fn slash_session_mutation_persistence_requires_restart_for_divergent_disk_state() {
        let mut session = session_with_turn();
        let previous_wire = serde_json::to_string(&session).unwrap();
        let mut divergent = session.clone();
        divergent.name = "concurrent disk writer".into();
        let error = mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |_| anyhow::bail!("injected ambiguous save failure"),
            |_| Ok(Some(divergent)),
        )
        .unwrap_err();
        assert!(is_persistence_restart_required(&error));
        assert!(error.to_string().contains("must restart"));
        assert_eq!(serde_json::to_string(&session).unwrap(), previous_wire);
    }

    #[test]
    fn slash_session_mutation_persistence_skips_empty_undo_and_redo() {
        let mut session = Session::new("provider", "model", 128_000, "empty");
        let persisted = Cell::new(false);
        let undo = mutate_and_persist_session(
            &mut session,
            undo_session_mutation,
            |_| {
                persisted.set(true);
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(undo, PersistedMutation::Unchanged);
        assert!(!persisted.get());

        let redo = mutate_and_persist_session(
            &mut session,
            redo_session_mutation,
            |_| {
                persisted.set(true);
                Ok(())
            },
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(redo, PersistedMutation::Unchanged);
        assert!(!persisted.get());
    }

    #[test]
    fn slash_session_mutation_persistence_supports_repeated_undo_redo_cycles() {
        let mut session = session_with_turn();
        for _ in 0..3 {
            assert_eq!(
                mutate_and_persist_session(
                    &mut session,
                    undo_session_mutation,
                    |_| Ok(()),
                    |_| Ok(None),
                )
                .unwrap(),
                PersistedMutation::Persisted(2)
            );
            assert!(session.messages.is_empty());
            assert_eq!(
                mutate_and_persist_session(
                    &mut session,
                    redo_session_mutation,
                    |_| Ok(()),
                    |_| Ok(None),
                )
                .unwrap(),
                PersistedMutation::Persisted(())
            );
            assert_eq!(session.messages.len(), 2);
        }
    }

    #[test]
    fn slash_session_mutation_persistence_compaction_invalidates_redo_across_restart() {
        let mut session = session_with_turn();
        assert_eq!(
            mutate_and_persist_session(
                &mut session,
                undo_session_mutation,
                |_| Ok(()),
                |_| Ok(None)
            )
            .unwrap(),
            PersistedMutation::Persisted(2)
        );
        assert!(session.rewind_undo.is_some());
        // Compaction mutates/reindexes the visible history after undo.
        session.compress("summary".to_string(), 0, 0);
        assert!(session.rewind_undo.is_none());

        let serialized = serde_json::to_string(&session).unwrap();
        let mut reloaded: Session = serde_json::from_str(&serialized).unwrap();
        assert!(!reloaded.redo());
        assert_eq!(reloaded.compacted_context().0, Some("summary"));
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    const REPLY: &str = "Intro\n```rust\nfn a() {}\n```\ntext\n~~~\nsecond\n~~~\n````md\n```inner```\n````\n```\nunterminated";

    #[test]
    fn code_blocks_are_split_in_order_with_nested_and_unterminated_fences() {
        let blocks = fenced_code_blocks(REPLY);
        assert_eq!(
            blocks,
            ["fn a() {}", "second", "```inner```", "unterminated"]
        );
        assert!(fenced_code_blocks("no code here").is_empty());
    }

    #[test]
    fn copy_selects_the_whole_reply_or_the_nth_block_and_explains_every_miss() {
        assert_eq!(copy_selection(Some(REPLY), "").unwrap().0, REPLY);
        assert_eq!(copy_selection(Some(REPLY), " 2 ").unwrap().0, "second");
        assert_eq!(
            copy_selection(Some(REPLY), "1").unwrap().1,
            "code block 1 of 4"
        );
        assert!(
            copy_selection(None, "")
                .unwrap_err()
                .contains("no assistant reply")
        );
        assert!(copy_selection(Some("  "), "").is_err());
        assert!(
            copy_selection(Some(REPLY), "9")
                .unwrap_err()
                .contains("4 code blocks")
        );
        assert!(
            copy_selection(Some(REPLY), "0")
                .unwrap_err()
                .contains("usage")
        );
        assert!(
            copy_selection(Some(REPLY), "x")
                .unwrap_err()
                .contains("usage")
        );
        assert!(
            copy_selection(Some("plain"), "1")
                .unwrap_err()
                .contains("no code blocks")
        );
    }
}
