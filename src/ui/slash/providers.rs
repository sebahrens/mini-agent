use crate::ui::slash::write_usage;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

#[cfg(test)]
use crate::cli::Cli;
use crate::config::{self, Config};
use crate::provider::{AnyClient, ModelEntry};
use crate::ui::slash::{SlashCtx, write_error, write_ok, write_result};

pub async fn handle(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match parts[0] {
        "/provider" => handle_provider(parts, ctx).await,
        "/model" => handle_model(parts, ctx).await,
        "/models" => handle_models(parts, ctx).await,
        "/models-add" => handle_models_add(parts, ctx).await,
        "/login" | "/logout" => handle_login(parts, ctx).await,
        name => match subagent_model_command(name) {
            Some(command) => handle_subagent_model_command(command, parts, ctx).await,
            None => Ok(()),
        },
    }
}

async fn handle_login(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if *ctx.is_running {
        write_error(
            ctx.renderer,
            "Finish or stop the current turn before changing provider authentication",
        );
        return Ok(());
    }
    let provider = parts.get(1).copied().unwrap_or("openai");
    if provider.eq_ignore_ascii_case("copilot") {
        if parts.len() > 2 {
            write_usage(
                ctx.renderer,
                "usage: /login copilot, /logout copilot (one account per GitHub host)",
            );
            return Ok(());
        }
        let result = if parts[0] == "/login" {
            ctx.terminal_guard.suspend()?;
            let result = crate::startup::heap_future(crate::auth::copilot::sign_in).await;
            ctx.terminal_guard.resume()?;
            result.map(|()| "Copilot sign-in saved".to_owned())
        } else {
            crate::auth::copilot::logout().await
        };
        match result {
            Ok(message) => {
                write_ok(ctx.renderer, message);
                if ctx.session.provider.eq_ignore_ascii_case("copilot") {
                    match ctx.switch_client("copilot") {
                        Ok(()) => {
                            ctx.rebuild_agent().await;
                            if !ctx.client.uses_copilot_login() {
                                write_result(
                                    ctx.renderer,
                                    "Current route uses an explicit token; the saved Copilot login is inactive on this route",
                                );
                            }
                        }
                        // The retired registration is invalidated by logout;
                        // it cannot issue another request under the old account.
                        Err(error) => write_error(ctx.renderer, error),
                    }
                } else {
                    write_result(
                        ctx.renderer,
                        "Select /provider copilot and /model MODEL to use the saved login",
                    );
                }
            }
            Err(error) => write_error(ctx.renderer, error),
        }
        return Ok(());
    }
    if !provider.eq_ignore_ascii_case("openai") {
        write_error(
            ctx.renderer,
            if provider.eq_ignore_ascii_case("anthropic") {
                crate::auth::oauth::ANTHROPIC_UNAVAILABLE
            } else {
                "usage: /login openai [new|account-number] | copilot, /logout openai | copilot"
            },
        );
        return Ok(());
    }
    if parts.len() > 3 {
        write_usage(
            ctx.renderer,
            "usage: /login openai [new|account-number] | copilot, /logout openai [all|account-number] | copilot",
        );
        return Ok(());
    }
    let result = if parts[0] == "/login" {
        ctx.terminal_guard.suspend()?;
        let result = crate::startup::heap_future(|| {
            crate::auth::oauth::sign_in(provider, parts.get(2).copied(), false)
        })
        .await;
        ctx.terminal_guard.resume()?;
        result.map(|()| "ChatGPT sign-in saved".to_owned())
    } else {
        crate::auth::oauth::logout(parts.get(2).copied()).await
    };
    match result {
        Ok(message) => {
            write_ok(ctx.renderer, message);
            if ctx.session.provider.eq_ignore_ascii_case("openai") {
                ctx.switch_client("openai")?;
                ctx.rebuild_agent().await;
                if !ctx.client.uses_chatgpt_plan() {
                    write_result(
                        ctx.renderer,
                        "Current client uses API credentials (explicit key or custom endpoint); the saved ChatGPT login is inactive on this route",
                    );
                }
            } else {
                write_result(
                    ctx.renderer,
                    "Select /provider openai to use the saved login",
                );
            }
        }
        Err(error) => write_error(ctx.renderer, error),
    }
    Ok(())
}

/// The subagent model commands, whatever spelling was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubagentModelCommand {
    /// Show or switch the subagent model.
    Model,
    /// List quick models or switch the subagent to one.
    Models,
}

/// Recognise a subagent model command. `/subagent-model` and
/// `/subagent-models` are the canonical names; `/model-subagent` and
/// `/models-subagent` stay as hidden aliases (not offered by completion or
/// `/help`). Routed in every build so a build without the `subagents`
/// feature reports why it does nothing.
pub(crate) fn subagent_model_command(name: &str) -> Option<SubagentModelCommand> {
    match name {
        "/subagent-model" | "/model-subagent" => Some(SubagentModelCommand::Model),
        "/subagent-models" | "/models-subagent" => Some(SubagentModelCommand::Models),
        _ => None,
    }
}

/// Shown when a subagent model command runs in a build without subagents.
#[cfg(any(test, not(feature = "subagents")))]
pub(crate) const SUBAGENTS_DISABLED: &str = "subagent commands require the 'subagents' feature: cargo install --path . --features subagents";

async fn handle_subagent_model_command(
    command: SubagentModelCommand,
    parts: &[&str],
    ctx: &mut SlashCtx<'_>,
) -> anyhow::Result<()> {
    #[cfg(feature = "subagents")]
    {
        match command {
            SubagentModelCommand::Model => handle_model_subagent(parts, ctx).await,
            SubagentModelCommand::Models => handle_models_subagent(parts, ctx).await,
        }
    }
    #[cfg(not(feature = "subagents"))]
    {
        let _ = (command, parts);
        write_error(ctx.renderer, SUBAGENTS_DISABLED);
        Ok(())
    }
}

use crate::provider_listing::ListingKey;
struct CachedListing {
    models: Arc<[ModelEntry]>,
    bytes: usize,
}
static MODEL_CACHE: LazyLock<Mutex<HashMap<ListingKey, CachedListing>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static MODEL_CACHE_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Last listing failure per route: when, and its (secret-free) message.
static LISTING_FAILURES: LazyLock<Mutex<HashMap<ListingKey, (Instant, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static WARMING: LazyLock<Mutex<HashSet<ListingKey>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static TICKETS: LazyLock<Mutex<HashMap<ListingKey, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);
const LISTING_FAILURE_TTL: Duration = Duration::from_secs(300);
const CACHE_BYTES: usize = 32 * 1024 * 1024;

fn cache_insert(key: &ListingKey, ticket: u64, models: Arc<[ModelEntry]>) -> anyhow::Result<()> {
    cache_insert_with_limit(key, ticket, models, CACHE_BYTES)
}
fn cache_insert_with_limit(
    key: &ListingKey,
    ticket: u64,
    models: Arc<[ModelEntry]>,
    limit: usize,
) -> anyhow::Result<()> {
    let tickets = TICKETS.lock().unwrap();
    anyhow::ensure!(
        tickets.get(key) == Some(&ticket),
        "model listing superseded"
    );
    let bytes = models
        .len()
        .saturating_mul(std::mem::size_of::<ModelEntry>())
        .saturating_add(
            models
                .iter()
                .map(|m| {
                    m.id.capacity()
                        + m.display.capacity()
                        + m.kind.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>(),
        );
    let mut cache = MODEL_CACHE.lock().unwrap();
    cache.retain(|key, _| key.is_live());
    let used = cache
        .iter()
        .filter(|(other, _)| *other != key)
        .map(|(_, v)| v.bytes)
        .sum::<usize>();
    anyhow::ensure!(
        bytes <= limit.saturating_sub(used),
        "model listing cache capacity exceeded"
    );
    cache.insert(key.clone(), CachedListing { models, bytes });
    LISTING_FAILURES.lock().unwrap().remove(key);
    MODEL_CACHE_GENERATION.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
fn recently_failed(key: &ListingKey, now: Instant) -> bool {
    LISTING_FAILURES
        .lock()
        .unwrap()
        .get(key)
        .is_some_and(|(failed, _)| now.saturating_duration_since(*failed) < LISTING_FAILURE_TTL)
}
fn last_failure_message(key: &ListingKey) -> Option<String> {
    LISTING_FAILURES
        .lock()
        .unwrap()
        .get(key)
        .map(|(_, message)| message.clone())
}
fn cached_or_baked(provider: &str, is_custom: bool, key: &ListingKey) -> Option<Arc<[ModelEntry]>> {
    if let Some(hit) = MODEL_CACHE.lock().unwrap().get(key) {
        return Some(hit.models.clone());
    }
    if is_custom {
        return None;
    }
    baked_agent_models(provider)
}
/// The provider's baked agent models, filtered and cloned once per process:
/// every listing-cache miss shares the same `Arc`.
fn baked_agent_models(provider: &str) -> Option<Arc<[ModelEntry]>> {
    static BAKED: LazyLock<Mutex<HashMap<String, Arc<[ModelEntry]>>>> =
        LazyLock::new(Default::default);
    let mut baked = BAKED.lock().unwrap();
    if let Some(hit) = baked.get(provider) {
        return Some(hit.clone());
    }
    let entries = crate::models_catalog::catalog_entries(provider)?;
    let shared: Arc<[ModelEntry]> = entries
        .iter()
        .filter(|m| crate::provider::is_agent_model(m))
        .cloned()
        .collect();
    baked.insert(provider.to_owned(), shared.clone());
    Some(shared)
}
pub(crate) async fn fetch_models_cached(
    provider: &str,
    is_custom: bool,
    client: &AnyClient,
    refresh: bool,
) -> anyhow::Result<Arc<[ModelEntry]>> {
    let key = client.listing_key(provider)?;
    if !refresh {
        if let Some(hit) = cached_or_baked(provider, is_custom, &key) {
            return Ok(hit);
        }
        if recently_failed(&key, Instant::now()) {
            let cause = last_failure_message(&key)
                .map(|message| format!(" ({message})"))
                .unwrap_or_default();
            anyhow::bail!("model listing failed recently{cause}; run /models refresh to retry");
        }
    }
    fetch_and_cache(provider, client, key).await
}
async fn fetch_and_cache(
    provider: &str,
    client: &AnyClient,
    key: ListingKey,
) -> anyhow::Result<Arc<[ModelEntry]>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    {
        let mut tickets = TICKETS.lock().unwrap();
        tickets.retain(|key, _| key.is_live());
        anyhow::ensure!(
            tickets.contains_key(&key) || tickets.len() < 64,
            "model listing cache capacity exceeded"
        );
        tickets.insert(key.clone(), ticket);
    }
    let result = async {
        let mut models = client.list_models().await?;
        if !key.has_live_prices() {
            for model in &mut models {
                if let Some(baked) = crate::models_catalog::catalog_entries(provider)
                    .and_then(|v| v.iter().find(|m| m.id == model.id))
                {
                    model.context_length = model.context_length.or(baked.context_length);
                    model.input_price = baked.input_price;
                    model.output_price = baked.output_price;
                    model.cache_read_price = baked.cache_read_price;
                    model.cache_write_price = baked.cache_write_price;
                }
            }
        }
        let models: Arc<[ModelEntry]> = Arc::from(models.into_boxed_slice());
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "model listing deadline exceeded"
        );
        cache_insert(&key, ticket, models.clone())?;
        Ok(models)
    }
    .await;
    if let Err(error) = &result {
        // A stale failure cannot suppress the latest successful route revision.
        if TICKETS.lock().unwrap().get(&key) == Some(&ticket) {
            let mut failures = LISTING_FAILURES.lock().unwrap();
            failures.retain(|key, _| key.is_live());
            failures.insert(key, (Instant::now(), error.to_string()));
        }
    }
    result
}
pub(crate) fn cached_model_ids(provider: &str, is_custom: bool, client: &AnyClient) -> Vec<String> {
    client
        .listing_key(provider)
        .ok()
        .and_then(|key| cached_or_baked(provider, is_custom, &key))
        .map(|v| v.iter().map(|m| m.id.clone()).collect())
        .unwrap_or_default()
}
pub(crate) fn model_cache_generation() -> u64 {
    MODEL_CACHE_GENERATION.load(Ordering::Relaxed)
}
struct Warming(ListingKey);
impl Drop for Warming {
    fn drop(&mut self) {
        WARMING.lock().unwrap().remove(&self.0);
    }
}
pub(crate) fn warm_model_cache(provider: &str, is_custom: bool, client: &AnyClient) {
    let Ok(key) = client.listing_key(provider) else {
        return;
    };
    if cached_or_baked(provider, is_custom, &key).is_some() || recently_failed(&key, Instant::now())
    {
        return;
    }
    let mut warming = WARMING.lock().unwrap();
    warming.retain(ListingKey::is_live);
    if !warming.insert(key.clone()) {
        return;
    }
    drop(warming);
    let lease = Warming(key.clone());
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let provider = provider.to_owned();
    let client = client.clone();
    tokio::spawn(async move {
        let _lease = lease;
        if let Err(error) = fetch_and_cache(&provider, &client, key).await {
            tracing::debug!("background model listing failed: {error}");
        }
    });
}

/// One pricing order for raw ids at startup and during a model switch. A stale
/// live listing must not hide baked prices, and a previous model is never a
/// pricing fallback for an unknown id.
pub(crate) fn resolve_model_pricing(
    provider: &str,
    model_id: &str,
    cfg: &Config,
    source: Option<&ListingKey>,
) -> Option<(f64, f64)> {
    diagnostic_model_pricing(provider, model_id, cfg, source).0
}

#[cfg(test)]
fn resolve_model_pricing_from_listing(
    provider: &str,
    model_id: &str,
    cfg: &Config,
    listing: Option<&[ModelEntry]>,
) -> Option<(f64, f64)> {
    resolve_model_pricing_with_source_from_listing(provider, model_id, cfg, listing).0
}

pub(crate) fn diagnostic_model_pricing(
    provider: &str,
    model_id: &str,
    cfg: &Config,
    source: Option<&ListingKey>,
) -> (Option<(f64, f64)>, &'static str) {
    let cache = MODEL_CACHE.lock().unwrap();
    let listing = source
        .filter(|key| key.is_live() && key.matches_provider(provider) && key.has_live_prices())
        .and_then(|key| cache.get(key))
        .map(|v| v.models.as_ref());
    let (prices, provenance) =
        resolve_model_pricing_with_source_from_listing(provider, model_id, cfg, listing);
    (
        prices,
        if source.is_none() && provenance == "embedded catalogue" {
            "embedded catalogue (no captured listing route)"
        } else {
            provenance
        },
    )
}

fn resolve_model_pricing_with_source_from_listing(
    provider: &str,
    model_id: &str,
    cfg: &Config,
    listing: Option<&[ModelEntry]>,
) -> (Option<(f64, f64)>, &'static str) {
    let live = listing
        .and_then(|models| models.iter().find(|model| model.id == model_id))
        .and_then(|model| model.input_price.zip(model.output_price));
    if let Some(prices) = live {
        return (Some(prices), "cached live listing");
    }
    if let Some(prices) = cfg
        .custom_providers_map()
        .get(provider)
        .and_then(|custom| custom.resolved_prices_for(model_id))
    {
        return (Some(prices), "custom provider price table");
    }
    if let Some(prices) = Config::catalog_input_output_cost(provider, model_id) {
        return (Some(prices), "embedded catalogue");
    }
    let quick = {
        config::quick_models_map(cfg)
            .iter()
            .filter(|(_, quick)| quick.provider == provider && quick.model == model_id)
            // Multiple aliases for one raw id resolve deterministically.
            .min_by(|(a, _), (b, _)| a.cmp(b))
            .and_then(|(_, quick)| quick.resolved_prices())
    };
    (
        quick,
        if quick.is_some() {
            "configured alias fallback"
        } else {
            "unknown"
        },
    )
}

fn apply_model_pricing(
    session: &mut crate::session::Session,
    model_id: &str,
    pricing: Option<(f64, f64)>,
) -> Option<String> {
    session.set_input_output_prices(pricing);
    pricing.is_none().then(|| format!(
        "no pricing known for {model_id}; costs will not be tracked (set input_token_cost/output_token_cost in a quick model)"
    ))
}

#[cfg(test)]
fn resolve_selected_model_capacity(
    provider: &str,
    model: &str,
    cfg: &Config,
    selected: Option<&str>,
    source: Option<&ListingKey>,
) -> u64 {
    known_selected_model_capacity(provider, model, cfg, selected, source).unwrap_or(128_000)
}

/// Apply the selected model's capacity to the session and say so when it is
/// only the 128k fallback.
fn apply_selected_model_capacity(
    ctx: &mut SlashCtx<'_>,
    provider: &str,
    model: &str,
    selected: Option<&str>,
    source: Option<&ListingKey>,
) {
    let known = known_selected_model_capacity(provider, model, ctx.cfg, selected, source);
    ctx.session.update_context_window(known.unwrap_or(128_000));
    if known.is_none() {
        let _ = ctx.renderer.write_line(
            &Config::context_window_fallback_notice(provider, model),
            crossterm::style::Color::Yellow,
        );
    }
}

fn known_selected_model_capacity(
    provider: &str,
    model: &str,
    cfg: &Config,
    selected: Option<&str>,
    source: Option<&ListingKey>,
) -> Option<u64> {
    if let Some(pin) = cfg.context_window {
        return Some(pin);
    }
    let quick = config::quick_models_map(cfg);
    if let Some(pin) = selected
        .and_then(|name| quick.get(name))
        .filter(|q| q.provider == provider && q.model == model)
        .and_then(|q| q.context_window)
    {
        return Some(pin);
    }
    if let Some(pin) = quick
        .iter()
        .filter(|(_, q)| q.provider == provider && q.model == model && q.context_window.is_some())
        .min_by(|(a, _), (b, _)| a.cmp(b))
        .and_then(|(_, q)| q.context_window)
    {
        return Some(pin);
    }
    let live = source
        .filter(|key| key.is_live() && key.matches_provider(provider))
        .and_then(|key| {
            MODEL_CACHE.lock().unwrap().get(key).and_then(|entry| {
                entry
                    .models
                    .iter()
                    .find(|m| m.id == model)
                    .and_then(|m| m.context_length)
            })
        });
    live.map(u64::from)
        .or_else(|| Config::catalog_context_window(provider, model))
}

pub(super) async fn apply_model(
    ctx: &mut SlashCtx<'_>,
    model_id: &str,
    selected_alias: Option<&str>,
) {
    let new_model = compact_str::CompactString::new(model_id);
    let new_agent = ctx
        .agent_build_ctx()
        .rebuild_agent(&new_model, *ctx.reasoning_enabled)
        .await;
    *ctx.agent = Some(new_agent);
    ctx.session.model = new_model.clone();
    let key = ctx.client.listing_key(&ctx.session.provider).ok();
    let mut pricing = resolve_model_pricing(
        &ctx.session.provider,
        model_id,
        ctx.cfg,
        ctx.client.listing_key(&ctx.session.provider).ok().as_ref(),
    );
    if pricing.is_none()
        && ctx.session.provider == "openrouter"
        && let Ok(models) = fetch_models_cached(
            &ctx.session.provider,
            ctx.cfg
                .custom_providers_map()
                .contains_key(ctx.session.provider.as_str()),
            ctx.client,
            true,
        )
        .await
        && let Some(info) = models.iter().find(|m| m.id == model_id)
    {
        pricing = info.input_price.zip(info.output_price);
    }
    let provider = ctx.session.provider.clone();
    apply_selected_model_capacity(ctx, &provider, model_id, selected_alias, key.as_ref());
    if let Some(note) = apply_model_pricing(ctx.session, model_id, pricing) {
        ctx.renderer
            .show_notice(&note, crossterm::style::Color::Yellow);
    }
    ctx.session
        .set_cache_prices(crate::pricing::cache_prices_for_model(
            &ctx.session.provider,
            model_id,
            ctx.cfg,
            None,
            ctx.session.input_token_cost,
        ));

    write_ok(ctx.renderer, format!("switched to model: {}", new_model));
    // Image evidence kept across a compaction cannot be sent to a model with
    // no image input; the replay swaps each image for its identity line.
    #[cfg(feature = "multimodal")]
    if ctx
        .session
        .compactions
        .last()
        .is_some_and(|record| !record.images.is_empty())
        && crate::models_catalog::model_image_input(&ctx.session.provider, &new_model)
            == Some(false)
    {
        ctx.renderer.show_notice(
            "this model has no image input: images kept across compaction are sent as identity lines only",
            crossterm::style::Color::Yellow,
        );
    }
    // Live images in the conversation are withheld from a text-only model by a
    // request-time placeholder; the saved session keeps them.
    #[cfg(feature = "multimodal")]
    if crate::models_catalog::model_image_input(&ctx.session.provider, &new_model) == Some(false) {
        let images = crate::agent::image_budget::count_images(
            &crate::agent::runner::convert_history(ctx.session),
        );
        if images > 0 {
            ctx.renderer.show_notice(
                &format!(
                    "this model has no image input: {images} image(s) in the conversation are replaced by a text placeholder in requests"
                ),
                crossterm::style::Color::Yellow,
            );
        }
    }
}

async fn handle_provider(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 {
        write_ok(
            ctx.renderer,
            format!("current provider: {}", ctx.session.provider),
        );
        if ctx.session.provider.eq_ignore_ascii_case("openai") {
            write_result(
                ctx.renderer,
                if ctx.client.uses_chatgpt_plan() {
                    "current authentication: ChatGPT registration"
                } else {
                    "current authentication: API/provider credentials"
                },
            );
            for line in crate::auth::oauth::status()? {
                write_result(ctx.renderer, line);
            }
            write_result(
                ctx.renderer,
                "Explicit --api-key overrides a saved login; custom endpoints never inherit it",
            );
        }
        if ctx.session.provider.eq_ignore_ascii_case("copilot") {
            write_result(
                ctx.renderer,
                if ctx.client.uses_copilot_login() {
                    "current authentication: Copilot registration"
                } else {
                    "current authentication: explicit Copilot/GitHub token"
                },
            );
            for line in crate::auth::copilot::status()? {
                write_result(ctx.renderer, line);
            }
        }
        write_usage(
            ctx.renderer,
            "usage: /provider <name>  (press Tab to list providers)",
        );
        return Ok(());
    }
    let new_provider = parts[1].trim();
    if crate::provider::parse_provider(new_provider).is_none()
        && !ctx.cfg.custom_providers_map().contains_key(new_provider)
    {
        write_error(
            ctx.renderer,
            format!("unknown provider: '{}'", new_provider),
        );
        return Ok(());
    }
    // Without a default model for the new provider the old id would be
    // carried over; refuse unless that id is a listed model of the new provider.
    if crate::provider::default_model_for_provider(new_provider, ctx.cfg).is_none() {
        let is_custom = ctx.cfg.custom_providers_map().contains_key(new_provider);
        let carried = ctx.session.model.as_str();
        let listed = !is_custom
            && baked_agent_models(new_provider)
                .is_some_and(|models| models.iter().any(|m| m.id == carried));
        if !listed {
            write_error(
                ctx.renderer,
                format!(
                    "provider {new_provider} has no default model and {carried} is not one of its models; staying on {} (pick one with /model <alias>, a [quick_models] entry for {new_provider}, or set model on the custom provider)",
                    ctx.session.provider
                ),
            );
            return Ok(());
        }
    }
    super::route_origin_clear(&ctx.session.id);
    // Create the client first: a failure must not leave the session's model
    // or costs switched to the new provider while the old one stays active.
    ctx.switch_client(new_provider)?;
    // Default the model to something valid for the new provider. Otherwise
    // the old id (e.g. an OpenRouter id) is carried onto a provider where it
    // is invalid.
    let mut pricing = None;
    let mut selected_alias = None;
    if let Some((model, costs)) = crate::provider::default_model_for_provider(new_provider, ctx.cfg)
    {
        ctx.session.model = compact_str::CompactString::new(&model);
        if costs.is_some() {
            selected_alias = provider_default_cache_alias(new_provider, &model, ctx.cfg);
        }
        pricing = costs;
    }
    let model = ctx.session.model.to_string();
    let pricing = pricing.or_else(|| {
        resolve_model_pricing(
            new_provider,
            &model,
            ctx.cfg,
            ctx.client.listing_key(new_provider).ok().as_ref(),
        )
    });
    if let Some(note) = apply_model_pricing(ctx.session, &model, pricing) {
        ctx.renderer
            .show_notice(&note, crossterm::style::Color::Yellow);
    }
    ctx.session
        .set_cache_prices(crate::pricing::cache_prices_for_model(
            new_provider,
            &model,
            ctx.cfg,
            selected_alias,
            ctx.session.input_token_cost,
        ));
    ctx.rebuild_agent().await;
    let listing = ctx.client.listing_key(new_provider).ok();
    apply_selected_model_capacity(ctx, new_provider, &model, selected_alias, listing.as_ref());
    write_ok(
        ctx.renderer,
        format!(
            "switched to provider: {} (model: {})",
            new_provider, ctx.session.model
        ),
    );
    Ok(())
}

fn provider_default_cache_alias<'a>(
    provider: &str,
    model: &str,
    cfg: &'a Config,
) -> Option<&'a str> {
    let quick = cfg.quick_models.as_ref()?;
    let matches =
        |entry: &config::QuickModelConfig| entry.provider == provider && entry.model == model;
    if let Some(alias) = cfg.model.as_deref()
        && quick.get(alias).is_some_and(matches)
    {
        return Some(alias);
    }
    if quick.get("deepseek-v4-pro").is_some_and(matches) {
        return Some("deepseek-v4-pro");
    }
    quick
        .iter()
        .filter(|(_, entry)| matches(entry))
        .min_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(alias, _)| alias.as_str())
}

/// `/model` is the single model selector: `/model` shows the current model,
/// `/model <name>` switches to a quick-model alias, else to a raw model id on
/// the current provider. `/models <name>` does the same for compatibility.
async fn handle_model(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 {
        write_ok(
            ctx.renderer,
            format!(
                "current model: {} ({})",
                ctx.session.model, ctx.session.provider
            ),
        );
        write_result(
            ctx.renderer,
            "  /model <alias|id> switches (Tab in the picker toggles quick aliases and provider models); /models lists them",
        );
        write_usage(
            ctx.renderer,
            "usage: /model <name>  (press Tab to list provider models)",
        );
        return Ok(());
    }
    // `--force` skips the listing check for unlisted or brand-new ids.
    let (force, arg) = match parts[1].trim() {
        "--force" | "-f" => (true, parts.get(2).map(|s| s.trim()).unwrap_or("")),
        other => (false, other),
    };
    if arg.is_empty() {
        write_usage(ctx.renderer, "usage: /model --force <id>");
        return Ok(());
    }
    switch_model(ctx, arg, force).await
}

/// Closest listed ids to a mistyped `id`: substring and edit-distance matches.
fn nearest_model_ids(listing: &[ModelEntry], id: &str) -> Vec<String> {
    let wanted = id.to_ascii_lowercase();
    let mut scored: Vec<(usize, &str)> = listing
        .iter()
        .filter_map(|entry| {
            let candidate = entry.id.to_ascii_lowercase();
            let distance = crate::config::keys::edit_distance(&wanted, &candidate);
            let near = distance <= 3.max(wanted.len() / 4)
                || candidate.contains(&wanted)
                || wanted.contains(&candidate);
            near.then_some((distance, entry.id.as_str()))
        })
        .collect();
    scored.sort_unstable();
    scored
        .into_iter()
        .take(3)
        .map(|(_, id)| id.to_owned())
        .collect()
}

/// `Err(suggestions)` when a non-empty `listing` does not contain `id`.
/// No listing (custom endpoint, nothing cached) accepts the id.
fn check_raw_model(listing: Option<&[ModelEntry]>, id: &str) -> Result<(), Vec<String>> {
    let Some(listing) = listing.filter(|listing| !listing.is_empty()) else {
        return Ok(());
    };
    if listing
        .iter()
        .any(|entry| entry.id.eq_ignore_ascii_case(id))
    {
        Ok(())
    } else {
        Err(nearest_model_ids(listing, id))
    }
}

/// How `/model <arg>` resolves its argument.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ModelTarget<'a> {
    /// A `[quick_models]` alias (it may also switch provider).
    Quick(&'a str),
    /// A raw model id on the current provider.
    Raw(&'a str),
}

/// Aliases win over raw ids, so a quick model named like a model id selects
/// the alias's provider and pricing.
pub(crate) fn resolve_model_target<'a>(
    arg: &'a str,
    quick: &HashMap<String, config::QuickModelConfig>,
) -> ModelTarget<'a> {
    if quick.contains_key(arg) {
        ModelTarget::Quick(arg)
    } else {
        ModelTarget::Raw(arg)
    }
}

/// The price a quick alias bills at: its own explicit tiers first, then the
/// same order a raw model id gets (live listing, `custom_providers` price
/// table, embedded catalogue), so an alias that omits prices neither keeps a
/// stale copy nor reads as unpriced (mini-agent-gbpf6, mini-agent-rlb1s).
pub(crate) fn quick_model_prices(
    cfg: &Config,
    quick: &config::QuickModelConfig,
    source: Option<&ListingKey>,
) -> Option<(f64, f64)> {
    quick
        .resolved_prices()
        .or_else(|| resolve_model_pricing(&quick.provider, &quick.model, cfg, source))
}

fn quick_price_notice(cfg: &Config, quick: &config::QuickModelConfig) -> String {
    price_notice(quick_model_prices(cfg, quick, None))
}

fn price_notice(prices: Option<(f64, f64)>) -> String {
    match prices {
        None => "pricing unknown".to_owned(),
        Some((input, output)) if input == 0.0 && output == 0.0 => {
            "free (explicit zero price)".to_owned()
        }
        Some((input, output)) => format!("${input:.4}/M in  ${output:.4}/M out"),
    }
}

async fn switch_model(ctx: &mut SlashCtx<'_>, arg: &str, force: bool) -> anyhow::Result<()> {
    let qm = config::quick_models_map(ctx.cfg);
    let target = resolve_model_target(arg, qm);
    if let ModelTarget::Raw(id) = &target
        && !force
    {
        let provider = ctx.session.provider.to_string();
        let is_custom = ctx.cfg.custom_providers_map().contains_key(&provider);
        let listing = ctx
            .client
            .listing_key(&provider)
            .ok()
            .and_then(|key| cached_or_baked(&provider, is_custom, &key));
        if let Err(suggestions) = check_raw_model(listing.as_deref(), id) {
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!("; did you mean {}?", suggestions.join(", "))
            };
            write_error(
                ctx.renderer,
                format!(
                    "unknown model {id} on {provider}{hint} (/models lists them; /model --force {id} uses it anyway)"
                ),
            );
            return Ok(());
        }
    }
    // An explicit choice ends any prompt-route provenance.
    super::route_origin_clear(&ctx.session.id);
    match target {
        ModelTarget::Quick(name) => {
            let q = &qm[name];
            ctx.switch_client(&q.provider)?;
            apply_model(ctx, &q.model, Some(name)).await;
            // preserve v1.4.x pricing/cost tracking
            let key = ctx.client.listing_key(&q.provider).ok();
            let prices = quick_model_prices(ctx.cfg, q, key.as_ref());
            let input_price = prices.map(|prices| prices.0).unwrap_or(0.0);
            ctx.session.set_input_output_prices(prices);
            ctx.session
                .set_cache_prices(crate::pricing::cache_prices_for_model(
                    &q.provider,
                    &q.model,
                    ctx.cfg,
                    Some(name),
                    input_price,
                ));
            write_result(
                ctx.renderer,
                format!("  quick model {} — {}", name, price_notice(prices)),
            );
        }
        ModelTarget::Raw(id) => apply_model(ctx, id, None).await,
    }
    Ok(())
}

async fn handle_models(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let qm = config::quick_models_map(ctx.cfg);
    let provider = ctx.session.provider.to_string();
    let is_custom = ctx.cfg.custom_providers_map().contains_key(&provider);

    let refresh = parts.get(1).map(|s| s.trim()) == Some("refresh");

    // /models catalog-refresh — fetch models.dev into the catalog cache.
    if parts.get(1).map(|s| s.trim()) == Some("catalog-refresh") {
        match crate::models_catalog::refresh_cache().await {
            Ok((path, count)) => write_ok(
                ctx.renderer,
                format!(
                    "model catalog cache refreshed: {count} models written to {}; it is used from the next start",
                    path.display()
                ),
            ),
            Err(error) => write_error(
                ctx.renderer,
                format!("model catalog refresh failed (the current catalog stays in use): {error}"),
            ),
        }
        return Ok(());
    }

    // /models <name-or-id> — same as /model <name-or-id>.
    if parts.len() >= 2 && !refresh {
        return switch_model(ctx, parts[1].trim(), false).await;
    }

    // ---- list mode (+ optional refresh) ----
    match fetch_models_cached(&provider, is_custom, ctx.client, refresh).await {
        Ok(models) => {
            ctx.input
                .set_live_model_names(cached_model_ids(&provider, is_custom, ctx.client));
            if refresh {
                // Explicit refresh: just confirm with a count overview — the picker
                // already holds the full list, so don't dump it to the scrollback.
                // Dim (DarkGrey), matching the "[system] loaded AGENTS.md" startup notices.
                write_result(
                    ctx.renderer,
                    format!(
                        "model list refreshed — quick models: {}, {} models: {}",
                        qm.len(),
                        provider,
                        models.len()
                    ),
                );
                write_result(
                    ctx.renderer,
                    crate::models_catalog::catalog_age_line(jiff::Timestamp::now()),
                );
            } else {
                // Full listing: quick models, then the provider's available models.
                let mut sorted: Vec<&String> = qm.keys().collect();
                sorted.sort();
                write_ok(
                    ctx.renderer,
                    format!(
                        "quick models (current: {} | {}):",
                        ctx.session.provider, ctx.session.model
                    ),
                );
                if sorted.is_empty() {
                    write_result(ctx.renderer, "  (none — add with /models-add)");
                }
                for name in &sorted {
                    let q = &qm[name.as_str()];
                    write_result(
                        ctx.renderer,
                        format!(
                            "  {}  ({} / {})  {}",
                            name,
                            q.provider,
                            q.model,
                            quick_price_notice(ctx.cfg, q)
                        ),
                    );
                }
                if !models.is_empty() {
                    write_ok(
                        ctx.renderer,
                        format!("available from {} ({}):", provider, models.len()),
                    );
                    const CAP: usize = 50;
                    for m in models.iter().take(CAP) {
                        let ctx_win = m
                            .context_length
                            .map(|c| format!("  [{}k ctx]", c / 1000))
                            .unwrap_or_default();
                        let label = if m.display == m.id {
                            m.id.clone()
                        } else {
                            format!("{} ({})", m.display, m.id)
                        };
                        write_result(
                            ctx.renderer,
                            format!(
                                "  {}{}{}",
                                label,
                                ctx_win,
                                if resolve_model_pricing(
                                    &provider,
                                    &m.id,
                                    ctx.cfg,
                                    ctx.client.listing_key(&provider).ok().as_ref()
                                )
                                .is_none()
                                {
                                    "  (no price known)"
                                } else {
                                    ""
                                }
                            ),
                        );
                    }
                    if models.len() > CAP {
                        write_result(
                            ctx.renderer,
                            format!(
                                "  … {} more — type /models <filter> or use the picker",
                                models.len() - CAP
                            ),
                        );
                    }
                }
                write_result(
                    ctx.renderer,
                    crate::models_catalog::catalog_age_line(jiff::Timestamp::now()),
                );
            }
        }
        Err(e) => {
            tracing::debug!("model listing failed for {}: {}", provider, e);
            if refresh {
                write_error(ctx.renderer, format!("model list refresh failed: {}", e));
            } else if is_custom {
                write_result(
                    ctx.renderer,
                    format!("  (live model list unavailable: {e}; type the model id directly)"),
                );
            }
        }
    }
    Ok(())
}

async fn handle_models_add(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    const USAGE: &str =
        "usage: /models-add <name> <provider> <model> [input_cost_per_M output_cost_per_M]";
    let Ok((name, provider, model, input_cost, output_cost)) = parse_models_add(parts) else {
        write_error(ctx.renderer, USAGE);
        return Ok(());
    };
    match config::save_quick_model(name, provider, model, input_cost, output_cost) {
        Ok(()) => {
            write_ok(
                ctx.renderer,
                format!("saved quick model: {} ({} / {})", name, provider, model),
            );
        }
        Err(e) => {
            write_error(ctx.renderer, format!("failed to save quick model: {}", e));
        }
    }
    Ok(())
}

type ModelAddArgs<'a> = (&'a str, &'a str, &'a str, Option<f64>, Option<f64>);

fn parse_models_add<'a>(parts: &'a [&'a str]) -> Result<ModelAddArgs<'a>, ()> {
    if !matches!(parts.len(), 4 | 6) || parts.first() != Some(&"/models-add") {
        return Err(());
    }
    let (input_cost, output_cost) = if parts.len() == 6 {
        let input = parts[4].parse::<f64>().map_err(|_| ())?;
        let output = parts[5].parse::<f64>().map_err(|_| ())?;
        if !input.is_finite() || !output.is_finite() || input < 0.0 || output < 0.0 {
            return Err(());
        }
        (Some(input), Some(output))
    } else {
        (None, None)
    };
    Ok((parts[1], parts[2], parts[3], input_cost, output_cost))
}

/// Canonical usage lines (never the hidden legacy aliases).
#[cfg(any(test, feature = "subagents"))]
const SUBAGENT_MODEL_USAGE: &str = "usage: /subagent-model <model-id>";
#[cfg(any(test, feature = "subagents"))]
const SUBAGENT_MODELS_USAGE: &str =
    "usage: /subagent-models <quick-model>  (press Tab to list options)";

#[cfg(feature = "subagents")]
async fn handle_model_subagent(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    use crate::extras::subagents;

    if parts.len() < 2 {
        let status = subagents::with_config(|cfg| cfg.model_status())?;
        write_ok(ctx.renderer, crate::ui::events::sanitize_output(&status));
        write_result(ctx.renderer, SUBAGENT_MODEL_USAGE);
        return Ok(());
    }

    let new_model = parts[1].trim().to_string();
    let subagent_client =
        subagents::with_config(|cfg| cfg.client.clone()).map_err(anyhow::Error::from)?;
    let model = subagent_client
        .completion_model_with_cache_ttl(new_model.clone(), ctx.cfg.cache_ttl.unwrap_or_default());
    model_for_subagent(ctx, model).await?;
    subagents::set_model_name(new_model.clone());
    ctx.renderer.show_notice(
        &format!("switched subagent to model: {}", new_model),
        crate::ui::C_AGENT,
    );
    Ok(())
}

#[cfg(feature = "subagents")]
async fn handle_models_subagent(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    use crate::extras::subagents;

    let qm = config::quick_models_map(ctx.cfg);
    let mut sorted: Vec<&String> = qm.keys().collect();
    sorted.sort();

    if parts.len() < 2 {
        let (provider_name, model_name) =
            subagents::with_config(|cfg| (cfg.provider_name.clone(), cfg.model_name.clone()))?;
        if sorted.is_empty() {
            write_ok(
                ctx.renderer,
                format!(
                    "current subagent: {} / {} (no quick models defined)",
                    provider_name, model_name
                ),
            );
        } else {
            write_ok(
                ctx.renderer,
                format!(
                    "quick models (current subagent: {} | {}):",
                    provider_name, model_name
                ),
            );
            for name in &sorted {
                let q = &qm[name.as_str()];
                write_result(
                    ctx.renderer,
                    format!(
                        "  {}  ({} / {})  {}",
                        name,
                        q.provider,
                        q.model,
                        quick_price_notice(ctx.cfg, q)
                    ),
                );
            }
        }
        write_result(ctx.renderer, SUBAGENT_MODELS_USAGE);
        return Ok(());
    }

    let name = parts[1].trim();
    if let Some(q) = qm.get(name) {
        let (current_provider, current_client) =
            subagents::with_config(|cfg| (cfg.provider_name.clone(), cfg.client.clone()))?;
        if q.provider.as_str() != current_provider {
            let new_client = crate::provider::create_client(
                &q.provider,
                ctx.cli.api_key_for(ctx.cfg, &q.provider),
                ctx.cfg.custom_providers_map(),
                ctx.cfg.api_keys.as_ref(),
            )?;
            let model = new_client.completion_model_with_cache_ttl(
                q.model.to_string(),
                ctx.cfg.cache_ttl.unwrap_or_default(),
            );
            model_for_subagent(ctx, model).await?;
            subagents::set_client_and_model(
                new_client,
                q.provider.to_string(),
                q.model.to_string(),
            );
        } else {
            let model = current_client.completion_model_with_cache_ttl(
                q.model.to_string(),
                ctx.cfg.cache_ttl.unwrap_or_default(),
            );
            model_for_subagent(ctx, model).await?;
            subagents::set_model_name(q.model.to_string());
        }
        ctx.renderer.show_notice(
            &format!(
                "switched subagent to quick model: {} ({} / {})  {}",
                name,
                q.provider,
                q.model,
                quick_price_notice(ctx.cfg, q)
            ),
            crate::ui::C_AGENT,
        );
    } else {
        write_error(ctx.renderer, format!("unknown quick model: '{}'", name));
        if !sorted.is_empty() {
            write_ok(ctx.renderer, "available quick models:");
            for n in &sorted {
                write_result(ctx.renderer, format!("  {}", n));
            }
        }
    }
    Ok(())
}

/// Validate a model handle by trying to build a subagent with it.
/// If it fails, the error is shown but does not abort the command.
#[cfg(feature = "subagents")]
async fn model_for_subagent(
    ctx: &mut SlashCtx<'_>,
    model: crate::provider::AnyModel,
) -> anyhow::Result<()> {
    let max_turns = ctx.cfg.task_max_turns.unwrap_or(20);
    let _agent = crate::extras::subagents::builder::build_explore_agent(
        model,
        max_turns,
        ctx.cfg,
        crate::extras::subagents::builder::SubagentAuthorization::new(
            ctx.permission.clone(),
            ctx.ask_tx.clone(),
            ctx.cfg.deny_repeated_reads.unwrap_or(true),
        ),
        #[cfg(feature = "archmd")]
        None,
        None,
        crate::extras::subagents::builder::PersonaExecution::default(),
        #[cfg(feature = "mcp")]
        Vec::new(),
        #[cfg(feature = "skills")]
        None,
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod subagent_command_tests {
    use super::{SUBAGENTS_DISABLED, SubagentModelCommand, subagent_model_command};

    #[test]
    fn subagent_model_commands_are_recognised_in_every_build() {
        assert_eq!(
            subagent_model_command("/subagent-model"),
            Some(SubagentModelCommand::Model)
        );
        assert_eq!(
            subagent_model_command("/subagent-models"),
            Some(SubagentModelCommand::Models)
        );
        assert_eq!(
            subagent_model_command("/model-subagent"),
            Some(SubagentModelCommand::Model)
        );
        assert_eq!(
            subagent_model_command("/models-subagent"),
            Some(SubagentModelCommand::Models)
        );
        assert_eq!(subagent_model_command("/model"), None);
        assert!(crate::ui::slash::routes_to_providers("/subagent-model"));
        assert!(crate::ui::slash::routes_to_providers("/subagent-models"));
        assert!(crate::ui::slash::routes_to_providers("/model-subagent"));
        assert!(crate::ui::slash::routes_to_providers("/models-subagent"));
    }

    #[test]
    fn usage_lines_name_the_canonical_commands() {
        for usage in [super::SUBAGENT_MODEL_USAGE, super::SUBAGENT_MODELS_USAGE] {
            assert!(usage.starts_with("usage: /subagent-model"), "{usage}");
            assert!(!usage.contains("-subagent"), "{usage}");
        }
    }

    #[test]
    fn completion_offers_only_the_canonical_names() {
        let offered = crate::ui::pickers::list::available_commands();
        assert!(!offered.contains(&"/model-subagent"));
        assert!(!offered.contains(&"/models-subagent"));
        #[cfg(feature = "subagents")]
        {
            assert!(offered.contains(&"/subagent-model"));
            assert!(offered.contains(&"/subagent-models"));
        }
    }

    #[test]
    fn disabled_message_names_the_feature() {
        assert!(SUBAGENTS_DISABLED.contains("'subagents' feature"));
    }
}

/// mini-agent-bgg91: failed listings are cached so slash commands never wait
/// on an unreachable gateway again within the TTL, and warming never blocks.
#[cfg(test)]
mod model_cache_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    fn fixtures(address: std::net::SocketAddr) -> AnyClient {
        crate::provider::create_client(
            "local",
            Some("unused-local-key"),
            &HashMap::from([(
                "local".into(),
                serde_json::from_value(serde_json::json!({
                    "provider_type":"openai", "base_url":format!("http://{address}/v1")
                }))
                .unwrap(),
            )]),
            None,
        )
        .unwrap()
    }
    #[test]
    fn baked_listing_is_built_once_per_provider() {
        let first = baked_agent_models("anthropic").expect("anthropic is baked");
        let second = baked_agent_models("anthropic").unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!first.is_empty());
        assert!(baked_agent_models("no-such-provider").is_none());
    }
    #[tokio::test]
    async fn a_failed_listing_is_not_retried_until_refresh_or_ttl() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = fixtures(listener.local_addr().unwrap());
        let provider = format!("local-{}", uuid::Uuid::new_v4());
        let key = client.listing_key(&provider).unwrap();
        let requests = async {
            let first = fetch_models_cached(&provider, true, &client, false)
                .await
                .err()
                .expect("listing must fail");
            assert!(!first.to_string().contains("failed recently"));
            assert!(recently_failed(&key, Instant::now()));
            let cached = fetch_models_cached(&provider, true, &client, false)
                .await
                .err()
                .expect("listing must fail");
            assert!(cached.to_string().contains("failed recently"));
            let refreshed = fetch_models_cached(&provider, true, &client, true)
                .await
                .err()
                .expect("listing must fail");
            assert!(!refreshed.to_string().contains("failed recently"));
            assert!(!recently_failed(
                &key,
                Instant::now() + LISTING_FAILURE_TTL + Duration::from_secs(1)
            ));
        };
        let server = async {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 8192];
                assert!(socket.read(&mut bytes).await.unwrap() > 0);
                socket.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(requests, server);
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn warming_returns_immediately_and_skips_known_failures() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = fixtures(listener.local_addr().unwrap());
        let provider = format!("local-{}", uuid::Uuid::new_v4());
        let key = client.listing_key(&provider).unwrap();
        LISTING_FAILURES
            .lock()
            .unwrap()
            .insert(key.clone(), (Instant::now(), "test".into()));
        warm_model_cache(&provider, true, &client);
        assert!(!WARMING.lock().unwrap().contains(&key));
        let native = AnyClient::Anthropic(
            rig::providers::anthropic::Client::builder()
                .http_client(crate::provider_http::ProviderHttpClient::default())
                .api_key("unused-local-key")
                .base_url(format!("http://{}", listener.local_addr().unwrap()))
                .build()
                .unwrap(),
        );
        warm_model_cache("anthropic", false, &native);
        assert!(!cached_model_ids("anthropic", false, &native).is_empty());
        assert!(
            !WARMING
                .lock()
                .unwrap()
                .contains(&native.listing_key("anthropic").unwrap())
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod model_target_tests {
    use super::{ModelTarget, resolve_model_target};
    use crate::config::QuickModelConfig;
    use std::collections::HashMap;

    /// mini-agent-9rbwc: `/model` resolves a quick alias before a raw id.
    #[test]
    fn aliases_resolve_before_raw_ids() {
        let quick: HashMap<String, QuickModelConfig> = serde_json::from_value(serde_json::json!({
            "fast": {"provider": "openrouter", "model": "org/fast-model"}
        }))
        .unwrap();
        assert_eq!(
            resolve_model_target("fast", &quick),
            ModelTarget::Quick("fast")
        );
        assert_eq!(
            resolve_model_target("org/fast-model", &quick),
            ModelTarget::Raw("org/fast-model")
        );
        assert_eq!(
            resolve_model_target("fast", &HashMap::new()),
            ModelTarget::Raw("fast")
        );
    }
}

#[cfg(test)]
mod models_add_tests {
    use super::parse_models_add;

    #[test]
    fn quick_model_price_presence_models_add_omitted_rates_stay_absent() {
        assert_eq!(
            parse_models_add(&["/models-add", "paid", "anthropic", "claude-sonnet-5-5"]),
            Ok(("paid", "anthropic", "claude-sonnet-5-5", None, None))
        );
        assert_eq!(
            parse_models_add(&["/models-add", "free", "gateway", "unlisted", "0", "0"]),
            Ok(("free", "gateway", "unlisted", Some(0.0), Some(0.0)))
        );
    }

    #[test]
    fn parses_optional_cost_pair_without_corrupting_model_id() {
        assert_eq!(
            parse_models_add(&[
                "/models-add",
                "fast",
                "openrouter",
                "org/model",
                "1.5",
                "2.75"
            ]),
            Ok(("fast", "openrouter", "org/model", Some(1.5), Some(2.75)))
        );
    }

    #[test]
    fn rejects_partial_invalid_and_non_finite_costs() {
        assert!(parse_models_add(&["/models-add", "fast", "p", "m", "1.0"]).is_err());
        assert!(parse_models_add(&["/models-add", "fast", "p", "m", "x", "2.0"]).is_err());
        assert!(parse_models_add(&["/models-add", "fast", "p", "m", "NaN", "2.0"]).is_err());
        assert!(parse_models_add(&["/models-add", "fast", "p", "m", "-1", "2.0"]).is_err());
    }
}

#[cfg(test)]
mod model_pricing_tests {
    use super::*;
    use crate::session::Session;

    #[tokio::test]
    async fn model_command_switches_unknown_and_catalog_models_without_stale_costs() {
        use crate::ui::{input::InputEditor, renderer::Renderer, terminal::TerminalGuard};
        let workspace =
            crate::agent::tools::capture_workspace_binding(std::env::current_dir().unwrap());
        let cli = Cli {
            no_tools: true,
            api_key: Some("unused-test-key".into()),
            ..Cli::default()
        };
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "custom_providers": { "unpriced-gateway": {
                "provider_type": "openai", "base_url": "http://127.0.0.1:1/v1", "api_style": "completions"
            } },
            "api_keys": { "unpriced-gateway": "unused-test-key" }
        })).unwrap();
        let mut context = crate::context::ContextFiles {
            #[cfg(feature = "mcp")]
            mcp_discovery: Default::default(),
            workspace_root: workspace.root().to_path_buf(),
            agents: None,
            instruction_roots: Vec::new(),
            prompts: Default::default(),
            current_prompt: None,
            current_prompt_name: None,
            agent_definitions: Default::default(),
            current_agent_name: None,
            current_agent_explicit: false,
            themes: Default::default(),
            current_theme_name: None,
            extra_files: Vec::new(),
            extra_file_contents: Default::default(),
            one_shot_restore: None,
            chain_declined: Vec::new(),
            #[cfg(feature = "memory")]
            memory: None,
            #[cfg(feature = "archmd")]
            architecture: None,
        };
        let mut client = AnyClient::Anthropic(
            rig::providers::anthropic::Client::builder()
                .http_client(crate::provider_http::ProviderHttpClient::default())
                .api_key("unused-test-key")
                // The /model warm-up spawns a listing fetch; keep it on a closed
                // local port so it never reaches the network or shares a
                // process-wide listing-cache key with other tests.
                .base_url("http://127.0.0.1:1")
                .build()
                .unwrap(),
        );
        let mut session = Session::new("anthropic", "previous-model", 128_000, "");
        session.input_token_cost = 7.0;
        session.output_token_cost = 19.0;
        let mut agent = None;
        let mut renderer = Renderer::new().unwrap();
        let mut input = InputEditor::new();
        let mut terminal_guard = TerminalGuard::detached_for_test();
        let invalidated = std::sync::atomic::AtomicBool::new(false);
        let mut show_reasoning = false;
        let mut reasoning_enabled = false;
        let mut is_running = false;
        let mut todo_tools_enabled = false;
        let mut sandbox =
            crate::sandbox::Sandbox::new(false, "none").with_workspace_binding(workspace.clone());
        #[cfg(feature = "skills")]
        let skill_services = Arc::new(crate::extras::js::skills::session::SkillServiceOwner::new());
        let mut ctx = SlashCtx {
            prebuild_invalidated: &invalidated,
            agent: &mut agent,
            client: &mut client,
            renderer: &mut renderer,
            session: &mut session,
            cli: &cli,
            cfg: &cfg,
            context: &mut context,
            workspace: &workspace,
            custom_commands: &mut Default::default(),
            show_reasoning: &mut show_reasoning,
            reasoning_enabled: &mut reasoning_enabled,
            is_running: &mut is_running,
            input: &mut input,
            permission: &None,
            ask_tx: &None,
            todo_tools_enabled: &mut todo_tools_enabled,
            sandbox: &mut sandbox,
            terminal_guard: &mut terminal_guard,
            #[cfg(feature = "skills")]
            skill_services: &skill_services,
            #[cfg(feature = "mcp")]
            mcp_manager: None,
        };
        handle(
            &["/model", "--force", "unknown-pricing-test-model"],
            &mut ctx,
        )
        .await
        .unwrap();
        assert!(ctx.agent.is_some());
        assert_eq!(ctx.session.model, "unknown-pricing-test-model");
        assert_eq!(
            (ctx.session.input_token_cost, ctx.session.output_token_cost),
            (0.0, 0.0)
        );
        assert!(
            ctx.renderer
                .notice_text()
                .unwrap()
                .contains("no pricing known for unknown-pricing-test-model")
        );
        assert!(
            ctx.renderer
                .feed()
                .block_text(1)
                .unwrap()
                .contains("switched to model"),
            "block 0 is the 128k fallback notice for the uncatalogued model"
        );
        let model = crate::models_catalog::catalog_entries("anthropic")
            .unwrap()
            .iter()
            .find(|model| model.input_price.zip(model.output_price).is_some())
            .unwrap();
        let expected = model.input_price.zip(model.output_price).unwrap();
        handle(&["/model", &model.id], &mut ctx).await.unwrap();
        assert_eq!(ctx.session.model.as_str(), model.id);
        assert_eq!(
            (ctx.session.input_token_cost, ctx.session.output_token_cost),
            expected
        );
        assert_eq!(
            ctx.renderer.feed().block_count(),
            3,
            "known model emitted a pricing warning"
        );
        assert!(crate::provider::default_model_for_provider("unpriced-gateway", &cfg).is_none());
        // No default model there and the carried id is not one of its
        // models: the switch is refused and nothing changes (nvnkx.298).
        let before = (ctx.session.provider.clone(), ctx.session.model.clone());
        handle(&["/provider", "unpriced-gateway"], &mut ctx)
            .await
            .unwrap();
        assert_eq!(
            (ctx.session.provider.clone(), ctx.session.model.clone()),
            before
        );
        assert!(
            ctx.renderer
                .feed()
                .block_text(3)
                .unwrap()
                .contains("has no default model"),
        );
    }

    #[test]
    fn nvnkx294_unknown_raw_model_ids_are_checked_against_the_listing() {
        let listing: Vec<ModelEntry> = ["claude-sonnet-4", "claude-opus-4", "gpt-5"]
            .iter()
            .map(|id| ModelEntry {
                id: (*id).to_owned(),
                display: (*id).to_owned(),
                context_length: None,
                kind: None,
                input_price: None,
                output_price: None,
                cache_read_price: None,
                cache_write_price: None,
            })
            .collect();
        let suggestions = check_raw_model(Some(&listing), "claude-sonet-4").unwrap_err();
        assert_eq!(
            suggestions.first().map(String::as_str),
            Some("claude-sonnet-4")
        );
        assert!(check_raw_model(Some(&listing), "CLAUDE-SONNET-4").is_ok());
        // No listing (custom endpoint) accepts any id.
        assert!(check_raw_model(None, "anything").is_ok());
        assert!(check_raw_model(Some(&[]), "anything").is_ok());
    }

    #[test]
    fn unknown_model_resets_previous_costs_and_produces_a_warning() {
        let cfg = Config::default();
        let provider = format!("pricing-unknown-{}", uuid::Uuid::new_v4());
        let mut session = Session::new(&provider, "previous-model", 128_000, "");
        session.input_token_cost = 7.0;
        session.output_token_cost = 19.0;
        let pricing = resolve_model_pricing(&provider, "unknown-model", &cfg, None);
        let note = apply_model_pricing(&mut session, "unknown-model", pricing).unwrap();
        assert_eq!(
            (session.input_token_cost, session.output_token_cost),
            (0.0, 0.0)
        );
        assert!(
            note.contains("no pricing known for unknown-model"),
            "{note}"
        );
        assert!(note.contains("costs will not be tracked"), "{note}");
        assert!(
            note.contains("input_token_cost/output_token_cost"),
            "{note}"
        );
    }

    #[test]
    fn catalog_prices_are_available_without_a_matching_live_listing() {
        let model = crate::models_catalog::catalog_entries("anthropic")
            .unwrap()
            .iter()
            .find(|model| model.input_price.zip(model.output_price).is_some())
            .unwrap();
        let expected = model.input_price.zip(model.output_price).unwrap();
        let stale_listing = [ModelEntry {
            id: "stale-unrelated-model".into(),
            display: "stale".into(),
            context_length: None,
            kind: None,
            input_price: Some(99.0),
            output_price: Some(99.0),
            cache_read_price: None,
            cache_write_price: None,
        }];
        let pricing = resolve_model_pricing_from_listing(
            "anthropic",
            &model.id,
            &Config::default(),
            Some(&stale_listing),
        );
        assert_eq!(pricing, Some(expected));
        let mut session = Session::new("anthropic", "previous-model", 128_000, "");
        session.input_token_cost = 99.0;
        session.output_token_cost = 99.0;
        assert!(apply_model_pricing(&mut session, &model.id, pricing).is_none());
        assert_eq!(
            (session.input_token_cost, session.output_token_cost),
            expected
        );
    }

    #[test]
    fn live_prices_precede_quick_model_prices_and_free_models_remain_known() {
        let provider = format!("pricing-live-{}", uuid::Uuid::new_v4());
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "quick_models": { "local": { "provider": provider, "model": "live", "input_token_cost": 9.0, "output_token_cost": 10.0 } }
        })).unwrap();
        let listing = [ModelEntry {
            id: "live".into(),
            display: "live".into(),
            context_length: None,
            kind: None,
            input_price: Some(0.0),
            output_price: Some(0.0),
            cache_read_price: None,
            cache_write_price: None,
        }];
        let pricing = resolve_model_pricing_from_listing(&provider, "live", &cfg, Some(&listing));
        assert_eq!(pricing, Some((0.0, 0.0)));
        let mut session = Session::new(&provider, "previous-model", 128_000, "");
        session.input_token_cost = 99.0;
        session.output_token_cost = 99.0;
        assert!(apply_model_pricing(&mut session, "live", pricing).is_none());
        assert_eq!(
            (session.input_token_cost, session.output_token_cost),
            (0.0, 0.0)
        );
        assert_eq!(
            resolve_model_pricing_from_listing(&provider, "live", &cfg, None),
            Some((9.0, 10.0))
        );
        assert_eq!(
            resolve_model_pricing("other-provider", "live", &cfg, None),
            None
        );
    }

    /// mini-agent-9osxv: a `custom_providers` entry alone (no `quick_models`
    /// alias) can price its own models, so a gateway reports `/cost`
    /// instead of `cost:?`. It ranks between a live listing and the embedded
    /// catalog -- more specific than the catalog, but a cached live price
    /// still wins.
    #[test]
    fn custom_provider_model_prices_rank_between_live_listing_and_catalog() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "custom_providers": { "litellm-gw": {
                "provider_type": "openai",
                "base_url": "http://127.0.0.1:1/v1",
                "model_prices": {
                    "bedrock.anthropic.claude-sonnet-5-5": {
                        "input_token_cost": 3.0,
                        "output_token_cost": 15.0
                    }
                }
            } }
        }))
        .unwrap();

        let (pricing, provenance) = diagnostic_model_pricing(
            "litellm-gw",
            "bedrock.anthropic.claude-sonnet-5-5",
            &cfg,
            None,
        );
        assert_eq!(pricing, Some((3.0, 15.0)));
        assert_eq!(provenance, "custom provider price table");

        // A cached live listing for the same route still wins over the
        // configured table.
        let listing = [ModelEntry {
            id: "bedrock.anthropic.claude-sonnet-5-5".into(),
            display: "claude".into(),
            context_length: None,
            kind: None,
            input_price: Some(1.0),
            output_price: Some(2.0),
            cache_read_price: None,
            cache_write_price: None,
        }];
        assert_eq!(
            resolve_model_pricing_from_listing(
                "litellm-gw",
                "bedrock.anthropic.claude-sonnet-5-5",
                &cfg,
                Some(&listing),
            ),
            Some((1.0, 2.0))
        );

        // A model absent from the table falls through to the embedded
        // catalog (or `None` when the catalog does not know it either).
        assert_eq!(
            resolve_model_pricing("litellm-gw", "glm-5.3", &cfg, None),
            None
        );
    }
}

#[cfg(test)]
mod model_listing48_cache_tests {
    use super::*;
    fn client(secret: &str, backend: crate::provider_http::ProviderHttpClient) -> AnyClient {
        AnyClient::OpenRouter(
            rig::providers::openrouter::Client::builder()
                .api_key(secret)
                .base_url("http://127.0.0.1:1/v1")
                .http_client(backend)
                .build()
                .unwrap(),
        )
    }
    fn rows(input: f64, context: u32) -> Arc<[ModelEntry]> {
        Arc::from(
            vec![ModelEntry {
                id: "raw-live".into(),
                display: "Raw 雪".into(),
                context_length: Some(context),
                kind: None,
                input_price: Some(input),
                output_price: Some(11.0),
                cache_read_price: None,
                cache_write_price: None,
            }]
            .into_boxed_slice(),
        )
    }
    fn publish(key: &ListingKey, ticket: u64, rows: Arc<[ModelEntry]>) {
        TICKETS.lock().unwrap().insert(key.clone(), ticket);
        cache_insert(key, ticket, rows).unwrap();
    }
    #[test]
    fn model_listing48_clone_identity_stale_publication_and_capacity_preserve_live_prices() {
        let backend = crate::provider_http::ProviderHttpClient::default();
        let first = client("PRIVATE_IDENTITY", backend.clone());
        let same = first.clone();
        let changed_auth = client("other", backend.clone());
        let changed_backend = client("PRIVATE_IDENTITY", Default::default());
        let provider = format!("cache48-{}", uuid::Uuid::new_v4());
        let key = first.listing_key(&provider).unwrap();
        assert_eq!(key, same.listing_key(&provider).unwrap());
        assert_ne!(key, changed_auth.listing_key(&provider).unwrap());
        assert_ne!(key, changed_backend.listing_key(&provider).unwrap());
        assert!(!format!("{key:?} {backend:?}").contains("PRIVATE_IDENTITY"));
        publish(&key, 20, rows(7.0, 64000));
        let cfg = Config::default();
        assert_eq!(
            resolve_model_pricing(
                &provider,
                "raw-live",
                &cfg,
                Some(&same.listing_key(&provider).unwrap())
            ),
            Some((7.0, 11.0))
        );
        assert_eq!(
            resolve_model_pricing(
                &provider,
                "raw-live",
                &cfg,
                Some(&changed_auth.listing_key(&provider).unwrap())
            ),
            None
        );
        assert_eq!(
            resolve_model_pricing(&provider, "raw-live", &cfg, None),
            None
        );
        assert!(cache_insert(&key, 19, rows(99.0, 32000)).is_err());
        assert!(cache_insert_with_limit(&key, 20, rows(99.0, 32000), 0).is_err());
        assert_eq!(
            resolve_model_pricing(&provider, "raw-live", &cfg, Some(&key)),
            Some((7.0, 11.0))
        );
        drop(first);
        drop(same);
        assert!(key.is_live(), "shared configured backend remains retained");
        drop(changed_auth);
        drop(backend);
        assert!(!key.is_live());
    }
    #[test]
    fn model_listing48_capacity_pins_and_offline_sources_are_exact() {
        let native = client("unused", Default::default());
        let key = native.listing_key("openrouter").unwrap();
        publish(&key, 42, rows(7.0, 64000));
        let mut cfg: Config = serde_json::from_value(serde_json::json!({"quick_models":{
            "z":{"provider":"openrouter","model":"raw-live","context_window":90000},
            "a":{"provider":"openrouter","model":"raw-live","context_window":80000},
            "foreign":{"provider":"openai","model":"raw-live","context_window":70000}}}))
        .unwrap();
        assert_eq!(
            resolve_selected_model_capacity("openrouter", "raw-live", &cfg, Some("z"), Some(&key)),
            90000
        );
        assert_eq!(
            resolve_selected_model_capacity("openrouter", "raw-live", &cfg, None, Some(&key)),
            80000
        );
        cfg.context_window = Some(120000);
        assert_eq!(
            resolve_selected_model_capacity("openrouter", "raw-live", &cfg, Some("z"), Some(&key)),
            120000
        );
        assert_eq!(
            resolve_selected_model_capacity(
                "openrouter",
                "raw-live",
                &Config::default(),
                None,
                Some(&key)
            ),
            64000
        );
        assert_eq!(
            resolve_selected_model_capacity(
                "openrouter",
                "raw-live",
                &Config::default(),
                None,
                None
            ),
            128000
        );
        // The fallback is distinguishable, so a switch can announce it.
        assert_eq!(
            known_selected_model_capacity("openrouter", "raw-live", &Config::default(), None, None),
            None
        );
        assert!(
            Config::context_window_fallback_notice("openrouter", "raw-live")
                .contains("openrouter/raw-live")
        );
        let model = crate::models_catalog::catalog_entries("anthropic")
            .unwrap()
            .iter()
            .find(|m| m.input_price.zip(m.output_price).is_some())
            .unwrap();
        let (price, source) =
            diagnostic_model_pricing("anthropic", &model.id, &Config::default(), None);
        assert_eq!(price, model.input_price.zip(model.output_price));
        assert_eq!(source, "embedded catalogue (no captured listing route)");
    }
    #[cfg(feature = "goal")]
    #[test]
    fn model_listing48_auxiliary_capture_uses_actual_route_and_retains_original_snapshot() {
        let root = crate::tests::OwnedTestDirectory::new("model48-price");
        let account = crate::spend::Account::new("model48", None, 0.0).unwrap();
        let run = crate::spend::run::Run::fixture(
            account.clone(),
            Arc::new(crate::spend::Ledger::new(root.path())),
            "model48",
            crate::spend::PriceSnapshot::capture(Some((2.0, 3.0)), Default::default(), false),
        );
        let native = client("unused", Default::default());
        let key = native.listing_key("openrouter").unwrap();
        publish(&key, 50, rows(7.0, 64000));
        let captured = run.for_model(
            "openrouter",
            "raw-live",
            &Config::default(),
            None,
            Some(&key),
            crate::spend::RequestKind::Subagent,
        );
        assert_eq!(serde_json::to_value(captured.prices).unwrap()["input"], 7.0);
        publish(&key, 51, rows(99.0, 32000));
        assert_eq!(serde_json::to_value(captured.prices).unwrap()["input"], 7.0);
        assert_eq!(serde_json::to_value(run.prices).unwrap()["input"], 2.0);
        assert_eq!(account.snapshot().recorded_spend(), 0.0);
    }
}

#[cfg(test)]
mod model_listing48_cancel_tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    #[tokio::test]
    async fn model_listing48_actual_cancelled_refresh_preserves_previous_complete_price_record() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = AnyClient::OpenRouter(
            rig::providers::openrouter::Client::builder()
                .api_key("unused-local-key")
                .base_url(format!("http://{}", listener.local_addr().unwrap()))
                .http_client(crate::provider_http::ProviderHttpClient::default())
                .build()
                .unwrap(),
        );
        let provider = format!("cancel48-{}", uuid::Uuid::new_v4());
        let key = client.listing_key(&provider).unwrap();
        let models: Arc<[ModelEntry]> = Arc::from(
            vec![ModelEntry {
                id: "before".into(),
                display: "Before".into(),
                context_length: Some(64000),
                kind: None,
                input_price: Some(7.0),
                output_price: Some(11.0),
                cache_read_price: None,
                cache_write_price: None,
            }]
            .into_boxed_slice(),
        );
        TICKETS.lock().unwrap().insert(key.clone(), 100);
        cache_insert(&key, 100, models.clone()).unwrap();
        let mut refresh = Box::pin(fetch_models_cached(&provider, true, &client, true));
        let (mut socket,_)=tokio::time::timeout(Duration::from_secs(2),async{tokio::select!{result=&mut refresh=>panic!("premature refresh: {}",result.is_ok()),peer=listener.accept()=>peer.unwrap()}}).await.unwrap();
        let mut bytes = [0; 8192];
        tokio::time::timeout(Duration::from_secs(2),async{tokio::select!{result=&mut refresh=>panic!("premature refresh: {}",result.is_ok()),received=socket.read(&mut bytes)=>assert!(received.unwrap()>0)}}).await.unwrap();
        drop(refresh);
        assert_eq!(
            resolve_model_pricing(&provider, "before", &Config::default(), Some(&key)),
            Some((7.0, 11.0))
        );
        assert!(Arc::ptr_eq(
            &MODEL_CACHE.lock().unwrap().get(&key).unwrap().models,
            &models
        ));
        drop(socket);
    }
}

#[cfg(test)]
mod quick_alias_price_tests {
    use super::*;

    fn cfg() -> Config {
        serde_json::from_value(serde_json::json!({
            "custom_providers": { "omlx": {
                "provider_type": "openai",
                "base_url": "http://127.0.0.1:1/v1",
                "model_prices": { "Qwen4": { "input_token_cost": 0.0, "output_token_cost": 0.0 } }
            } },
            "quick_models": {
                "omlx-qwen4": { "provider": "omlx", "model": "Qwen4" },
                "nowhere": { "provider": "omlx", "model": "unlisted" },
                "paid": { "provider": "omlx", "model": "Qwen4",
                          "input_token_cost": 1.0, "output_token_cost": 2.0 }
            }
        }))
        .unwrap()
    }

    #[test]
    fn rlb1s_alias_without_prices_uses_custom_provider_model_prices() {
        let cfg = cfg();
        let quick = &config::quick_models_map(&cfg)["omlx-qwen4"];
        assert_eq!(quick.resolved_prices(), None);
        assert_eq!(quick_model_prices(&cfg, quick, None), Some((0.0, 0.0)));
        let notice = quick_price_notice(&cfg, quick);
        assert!(
            notice.contains("free") && !notice.contains("unknown"),
            "{notice}"
        );

        let mut session = crate::session::Session::new("omlx", "Qwen4", 128_000, "");
        session.set_input_output_prices(quick_model_prices(&cfg, quick, None));
        assert_eq!(session.known_input_output_prices(), Some((0.0, 0.0)));
        assert!(!session.cost_is_incomplete());
    }

    #[test]
    fn quick_alias_price_order_and_unknown_notice() {
        let cfg = cfg();
        let quick = config::quick_models_map(&cfg);
        assert_eq!(
            quick_model_prices(&cfg, &quick["paid"], None),
            Some((1.0, 2.0))
        );
        assert_eq!(quick_model_prices(&cfg, &quick["nowhere"], None), None);
        assert_eq!(
            quick_price_notice(&cfg, &quick["nowhere"]),
            "pricing unknown"
        );
        assert!(quick_price_notice(&cfg, &quick["paid"]).contains("$1.0000/M in"));
    }
}
