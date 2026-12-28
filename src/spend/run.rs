//! Explicit per-run accounting profile and effect admission. The profile is
//! copied into SDK extensions; task-local scope is never assumed to cross spawn.
use super::{Account, BudgetRefusal, Ledger, PriceSnapshot, Receipt, RequestKind, generation};
use crate::{config::Config, event::UsageDelta, session::Session};
use rig::agent::{AgentHook, Flow, HookContext, StepEvent};
use rig::completion::CompletionModel;
use rig::tool::ToolCallExtensions;
use std::sync::Arc;

pub(crate) const BUDGET_STOP: &str = "USD budget prevents further model requests or effects";

#[derive(Debug, thiserror::Error)]
#[error("USD budget prevents further model requests or effects")]
pub(crate) struct BudgetStopped;

#[derive(Clone)]
pub(crate) struct Run {
    pub(crate) account: Account,
    ledger: Option<Arc<Ledger>>,
    session_id: String,
    provider: String,
    /// Name (never the value) of the environment variable a custom provider
    /// reads its key from, for the 401/403 hint.
    credential_env: Option<String>,
    model: String,
    pub(crate) prices: PriceSnapshot,
    /// Prompt-size premium for this model, applied per request in
    /// [`Self::receipt`] (mini-agent-7r0be).
    long_context: Option<crate::pricing::LongContextPrices>,
    kind: RequestKind,
    setup_error: Option<Arc<str>>,
    reasoning_exclusive: bool,
    cache_ttl: crate::config::PromptCacheTtl,
    cap_required: bool,
    /// Whether the HTTP layer refuses a request whose prompt alone exceeds
    /// the remaining USD budget. On by default; micro-dollar fixtures that pin
    /// response-based accounting turn it off with [`Self::without_preflight`].
    /// `MINI_AGENT_BUDGET_PREFLIGHT=0` disables it for a process.
    preflight_refusal: bool,
    refused: Arc<std::sync::atomic::AtomicBool>,
    /// Why the last ledger flush failed, so a capped run that stops because
    /// spend cannot be recorded says so instead of claiming the budget ran out.
    tracking_detail: Arc<std::sync::Mutex<Option<String>>>,
    sdk_request: Arc<std::sync::Mutex<std::sync::Weak<SdkRequest>>>,
    accepted_usage: Arc<std::sync::Mutex<UsageDelta>>,
    #[cfg(feature = "advisor")]
    headless_advisor: Option<HeadlessAdvisorUsage>,
    #[cfg(feature = "subagents")]
    background_observation: Option<crate::session::background_observation::JobObservation>,
    #[cfg(feature = "subagents")]
    background_pool: std::sync::Weak<crate::extras::subagents::background::Pool>,
}

tokio::task_local! { static CURRENT: Option<Run>; }

/// One headless result's advisor receipts. Runs capture the collector before
/// crossing into SDK workers so the report has the same request scope as the
/// ledger without reading historical rows or reusing a session-wide total.
#[cfg(feature = "advisor")]
#[derive(Clone)]
struct HeadlessAdvisorUsage {
    session_id: Arc<str>,
    total: Arc<std::sync::Mutex<HeadlessAdvisorTotals>>,
}

#[cfg(feature = "advisor")]
#[derive(Clone, Copy, Default)]
pub(crate) struct HeadlessAdvisorTotals {
    pub(crate) usage: UsageDelta,
    pub(crate) cost: f64,
    pub(crate) unpriced: bool,
}

#[cfg(feature = "advisor")]
tokio::task_local! { static HEADLESS_ADVISOR: HeadlessAdvisorUsage; }

#[cfg(feature = "advisor")]
pub(crate) async fn with_headless_advisor_usage<F: std::future::Future>(
    session_id: &str,
    future: F,
) -> F::Output {
    HEADLESS_ADVISOR
        .scope(
            HeadlessAdvisorUsage {
                session_id: session_id.into(),
                total: Default::default(),
            },
            future,
        )
        .await
}

#[cfg(feature = "advisor")]
pub(crate) fn headless_advisor_usage() -> HeadlessAdvisorTotals {
    HEADLESS_ADVISOR
        .try_with(|report| *report.total.lock().unwrap_or_else(|e| e.into_inner()))
        .unwrap_or_default()
}

#[cfg(feature = "advisor")]
impl HeadlessAdvisorUsage {
    fn capture(session_id: &str) -> Option<Self> {
        HEADLESS_ADVISOR
            .try_with(|report| (report.session_id.as_ref() == session_id).then(|| report.clone()))
            .ok()
            .flatten()
    }

    fn record(&self, receipt: &Receipt) {
        let row = &receipt.row;
        if row.kind != RequestKind::Advisor || row.estimated || !row.usage_reported {
            return;
        }
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        total.usage = total.usage.saturating_add(row.usage);
        match row.cost {
            Some(cost) => {
                let sum = total.cost + cost;
                if sum.is_finite() {
                    total.cost = sum;
                } else {
                    total.unpriced = true;
                }
            }
            None => total.unpriced = true,
        }
    }
}

/// Whether runs built from `cfg` refuse an unaffordable request before
/// sending it: always in production, and in tests unless a micro-dollar
/// fixture opts out (mini-agent-bnynh).
fn preflight_enabled(cfg: &Config) -> bool {
    #[cfg(test)]
    {
        !cfg.budget_preflight_off
    }
    #[cfg(not(test))]
    {
        let _ = cfg;
        true
    }
}

/// The `api_key_env` of the custom provider named `provider`, if any.
fn credential_env_for(cfg: &Config, provider: &str) -> Option<String> {
    cfg.custom_providers_map()
        .get(provider)
        .and_then(|custom| custom.api_key_env.as_deref())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

impl Run {
    #[cfg(test)]
    pub(crate) fn fixture(
        account: Account,
        ledger: Arc<Ledger>,
        session_id: &str,
        prices: PriceSnapshot,
    ) -> Self {
        let cap_required = account.snapshot().cap.is_some();
        Self {
            account,
            ledger: Some(ledger),
            session_id: session_id.into(),
            provider: "openai".into(),
            credential_env: None,
            model: "fixture".into(),
            prices,
            long_context: None,
            kind: RequestKind::Turn,
            setup_error: None,
            reasoning_exclusive: false,
            cache_ttl: Default::default(),
            cap_required,
            preflight_refusal: true,
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            #[cfg(feature = "advisor")]
            headless_advisor: HeadlessAdvisorUsage::capture(session_id),
            #[cfg(feature = "subagents")]
            background_observation: None,
            #[cfg(feature = "subagents")]
            background_pool: Default::default(),
        }
    }

    /// Test fixtures with micro-dollar caps pin response-based accounting
    /// contracts that a pre-send refusal would hide.
    #[cfg(test)]
    pub(crate) fn without_preflight(mut self) -> Self {
        self.preflight_refusal = false;
        self
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn background_pool(
        &self,
    ) -> Option<Arc<crate::extras::subagents::background::Pool>> {
        self.background_pool.upgrade()
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn background_ask_origin(
        &self,
    ) -> Option<crate::extras::subagents::background::AskOrigin> {
        self.background_pool()?
            .ask_origin(self.background_observation.clone()?)
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn background_notices(
        &self,
    ) -> Option<crate::extras::subagents::background::NoticeLease> {
        if !self.kind.is_main_turn() || self.background_observation.is_some() {
            return None;
        }
        self.background_pool()?.pending_notices()
    }

    #[cfg(any(feature = "hooks", feature = "memory", feature = "subagents"))]
    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn belongs_to_account(&self, session: &str, account: &Account) -> bool {
        self.session_id == session && self.account.same_owner(account)
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn with_background_pool(
        mut self,
        pool: &Arc<crate::extras::subagents::background::Pool>,
    ) -> Self {
        self.background_pool = Arc::downgrade(pool);
        self
    }

    #[cfg(feature = "subagents")]
    pub(crate) fn with_background_observation(
        mut self,
        observation: crate::session::background_observation::JobObservation,
    ) -> Self {
        self.background_observation = Some(observation);
        self
    }

    pub(crate) fn for_session(session: &mut Session, cfg: &Config, kind: RequestKind) -> Self {
        let initialization_error = session
            .initialize_spend_account(cfg.max_budget_usd)
            .err()
            .map(|_| Arc::<str>::from("invalid session cost accounting baseline"));
        session
            .spend_account
            .set_token_caps(cfg.max_session_input_tokens, cfg.max_session_total_tokens);
        let ledger =
            crate::paths::process_paths_ref().map(|paths| Arc::new(Ledger::new(&paths.state_dir)));
        let (ledger, setup_error) = match ledger {
            Ok(ledger) => {
                let ledger = session.spend_account.runtime_ledger(ledger);
                (Some(ledger), None)
            }
            Err(_) => {
                session.spend_account.tracking_failed();
                // No path is opened after this setup error, even in uncapped mode.
                (None, Some(Arc::from("usage ledger storage unavailable")))
            }
        };
        #[cfg(feature = "subagents")]
        let background_pool = crate::extras::subagents::background::Pool::for_session(
            session,
            cfg.resolve_task_max_concurrency(),
        );
        #[cfg(feature = "subagents")]
        let setup_error = setup_error.or_else(|| {
            background_pool
                .as_ref()
                .err()
                .map(|_| Arc::<str>::from("background session state is invalid"))
        });
        let mut run = Self {
            account: session.spend_account.clone(),
            ledger,
            session_id: session.id.to_string(),
            provider: session.provider.to_string(),
            credential_env: credential_env_for(cfg, &session.provider),
            model: session.model.to_string(),
            prices: PriceSnapshot::from_session(session, cfg),
            long_context: crate::pricing::LongContextPrices::for_model(
                &session.provider,
                &session.model,
                session.known_input_output_prices(),
            ),
            kind,
            setup_error: initialization_error.or(setup_error),
            cap_required: cfg.max_budget_usd.is_some(),
            preflight_refusal: preflight_enabled(cfg),
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            #[cfg(feature = "advisor")]
            headless_advisor: HeadlessAdvisorUsage::capture(&session.id),
            #[cfg(feature = "subagents")]
            background_observation: None,
            #[cfg(feature = "subagents")]
            background_pool: background_pool
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
            cache_ttl: cfg.cache_ttl.unwrap_or_default(),
            reasoning_exclusive: cfg.reasoning_tokens_are_exclusive_of_output(&session.provider),
        };
        run.reject_model_override(cfg);
        run
    }
    /// ACP stores only process-local history. Its logical session still owns
    /// the same financial account and private ledger as the other frontends.
    #[cfg(feature = "acp")]
    pub(crate) fn for_new_session(
        session_id: &str,
        provider: &str,
        model: &str,
        cfg: &Config,
        selected: Option<&str>,
    ) -> anyhow::Result<Self> {
        let account = Account::new(session_id, cfg.max_budget_usd, 0.0)?;
        account.set_token_caps(cfg.max_session_input_tokens, cfg.max_session_total_tokens);
        let (ledger, setup_error) = match crate::paths::process_paths_ref() {
            Ok(paths) => {
                let ledger = account.runtime_ledger(Arc::new(Ledger::new(&paths.state_dir)));
                (Some(ledger), None)
            }
            Err(_) => {
                account.tracking_failed();
                (None, Some(Arc::from("usage ledger storage unavailable")))
            }
        };
        let run = Self {
            account,
            ledger,
            session_id: session_id.into(),
            provider: provider.into(),
            credential_env: credential_env_for(cfg, provider),
            model: model.into(),
            prices: PriceSnapshot::capture(None, Default::default(), false),
            long_context: None,
            kind: RequestKind::Turn,
            setup_error,
            cap_required: cfg.max_budget_usd.is_some(),
            preflight_refusal: preflight_enabled(cfg),
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            #[cfg(feature = "advisor")]
            headless_advisor: None,
            #[cfg(feature = "subagents")]
            background_observation: None,
            #[cfg(feature = "subagents")]
            background_pool: Default::default(),
            cache_ttl: cfg.cache_ttl.unwrap_or_default(),
            reasoning_exclusive: cfg.reasoning_tokens_are_exclusive_of_output(provider),
        };
        Ok(run.for_model(provider, model, cfg, selected, None, RequestKind::Turn))
    }

    pub(crate) fn with_captured_profile(
        &self,
        provider: &str,
        model: &str,
        prices: PriceSnapshot,
        cfg: &Config,
        kind: RequestKind,
    ) -> Self {
        Self {
            provider: provider.into(),
            credential_env: credential_env_for(cfg, provider),
            model: model.into(),
            prices: prices.with_cache_policy(cfg, model),
            long_context: crate::pricing::LongContextPrices::for_model(
                provider,
                model,
                prices.input.zip(prices.output),
            ),
            kind,
            cache_ttl: cfg.cache_ttl.unwrap_or_default(),
            reasoning_exclusive: cfg.reasoning_tokens_are_exclusive_of_output(provider),
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            ..self.clone()
        }
    }

    /// Distinct child invocations share only the financial account/storage and
    /// captured request parameters. Refusal and SDK correlation belong to one
    /// invocation, not to the whole batch/model profile.
    #[cfg(feature = "subagents")]
    pub(crate) fn for_invocation(&self) -> Self {
        Self {
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            ..self.clone()
        }
    }

    #[cfg(feature = "goal")]
    pub(crate) fn for_judge(
        &self,
        judge: &crate::extras::goal::ResolvedJudge,
        cfg: &Config,
        source: Option<&crate::provider_listing::ListingKey>,
    ) -> Self {
        if judge.same_as_session {
            self.with_captured_profile(
                &judge.provider,
                &judge.model,
                self.prices,
                cfg,
                RequestKind::Judge,
            )
        } else {
            self.for_model(
                &judge.provider,
                &judge.model,
                cfg,
                Some(&judge.label),
                source,
                RequestKind::Judge,
            )
        }
    }

    pub(crate) fn for_model(
        &self,
        provider: &str,
        model: &str,
        cfg: &Config,
        selected: Option<&str>,
        source: Option<&crate::provider_listing::ListingKey>,
        kind: RequestKind,
    ) -> Self {
        let quick = crate::config::quick_models_map(cfg);
        let prices = selected
            .and_then(|alias| quick.get(alias))
            .filter(|entry| entry.provider == provider && entry.model == model)
            .and_then(|entry| entry.resolved_prices())
            .or_else(|| crate::ui::slash::resolve_model_pricing(provider, model, cfg, source));
        let cache = crate::pricing::cache_prices_for_model(
            provider,
            model,
            cfg,
            selected,
            prices.map_or(0.0, |prices| prices.0),
        );
        let mut run = Self {
            provider: provider.into(),
            credential_env: credential_env_for(cfg, provider),
            model: model.into(),
            long_context: crate::pricing::LongContextPrices::for_model(provider, model, prices),
            prices: PriceSnapshot::capture(prices, cache, cfg.is_anthropic_native(provider))
                .with_cache_policy(cfg, model),
            kind,
            cache_ttl: cfg.cache_ttl.unwrap_or_default(),
            reasoning_exclusive: cfg.reasoning_tokens_are_exclusive_of_output(provider),
            refused: Default::default(),
            tracking_detail: Default::default(),
            sdk_request: Default::default(),
            accepted_usage: Default::default(),
            ..self.clone()
        };
        run.reject_model_override(cfg);
        run
    }
    /// This session's run re-profiled for the model a turn was routed to
    /// (`model` selection or `[prompt_to_model]` persona), so admission, the
    /// ledger and the captured prices name that model. Unlike [`Self::for_model`]
    /// it keeps the turn's invocation state (accepted usage, refusal, SDK
    /// correlation): the turn is still one sequential invocation of the session.
    #[cfg(feature = "acp")]
    pub(crate) fn for_routed_turn(
        &self,
        provider: &str,
        model: &str,
        cfg: &Config,
        selected: Option<&str>,
    ) -> Self {
        Self {
            refused: self.refused.clone(),
            tracking_detail: self.tracking_detail.clone(),
            sdk_request: self.sdk_request.clone(),
            accepted_usage: self.accepted_usage.clone(),
            ..self.for_model(provider, model, cfg, selected, None, self.kind)
        }
    }
    fn reject_model_override(&mut self, cfg: &Config) {
        if !matches!(
            self.kind,
            RequestKind::Turn
                | RequestKind::Scheduled
                | RequestKind::Btw
                | RequestKind::Subagent
                | RequestKind::Advisor
        ) {
            return;
        }
        let extra = crate::config::resolve_extra_body(cfg, &self.model);
        if extra
            .as_ref()
            .and_then(|extra| extra.get("model"))
            .is_some_and(|model| model.as_str() != Some(self.model.as_str()))
        {
            self.prices =
                PriceSnapshot::capture(None, Default::default(), self.prices.anthropic_native);
        }
    }
    /// The same account, ledger and captured profile recording `kind`. ACP
    /// scopes a `/cron` fire's turn with [`RequestKind::Scheduled`] this way,
    /// so its receipts and its `UserPromptSubmit` origin say "scheduled".
    #[cfg(any(feature = "acp", test))]
    pub(crate) fn with_kind(&self, kind: RequestKind) -> Self {
        Self {
            kind,
            ..self.clone()
        }
    }
    /// The accounting kind every request of this run records.
    #[cfg_attr(
        not(any(feature = "hooks", feature = "acp", feature = "multimodal")),
        allow(dead_code)
    )]
    pub(crate) fn provider_name(&self) -> &str {
        &self.provider
    }
    /// The model this run is accounted against.
    #[cfg(feature = "multimodal")]
    pub(crate) fn model_name(&self) -> &str {
        &self.model
    }
    /// The environment variable a custom provider reads its key from.
    pub(crate) fn credential_env(&self) -> Option<&str> {
        self.credential_env.as_deref()
    }
    pub(crate) fn kind(&self) -> RequestKind {
        self.kind
    }
    pub(crate) fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok().flatten()
    }
    /// `BudgetStopped`, with the ledger failure spelled out when spend could
    /// not be recorded (the downcast and the budget text are unchanged).
    fn stopped(&self) -> anyhow::Error {
        let detail = self
            .tracking_detail
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        match detail {
            Some(detail) if self.account.snapshot().tracking_error => anyhow::Error::from(BudgetStopped)
                .context(format!(
                    "cost tracking failed ({detail}), so a capped run cannot continue; no budget was necessarily spent ({BUDGET_STOP})"
                )),
            // The ledger holds no detail: the provider reported no usage for
            // a request, so the cap cannot be enforced. Do not claim the USD
            // budget is exhausted.
            None if self.account.snapshot().tracking_error => anyhow::Error::from(BudgetStopped)
                .context(
                    "cost tracking incomplete: the provider reported no token usage (or no price is known) for a request, so the cap cannot be enforced (no budget was necessarily spent)",
                ),
            _ => BudgetStopped.into(),
        }
    }
    /// The `BudgetStopped` marker for `reason`. A USD exhaustion keeps the
    /// plain budget text; any other cause names its own limit and keeps
    /// `BUDGET_STOP` out of the message, since it would name the wrong one.
    fn stopped_for(&self, reason: BudgetRefusal) -> anyhow::Error {
        match reason {
            BudgetRefusal::UsdExhausted | BudgetRefusal::TrackingIncomplete => self.stopped(),
            // A pending write caused by a failed ledger keeps the ledger detail.
            BudgetRefusal::LedgerPending if self.account.snapshot().tracking_error => {
                self.stopped()
            }
            other => anyhow::Error::from(BudgetStopped).context(other.to_string()),
        }
    }
    pub(crate) fn admit(&self) -> anyhow::Result<()> {
        if self.cap_required && self.setup_error.is_some() {
            self.refused
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(BudgetStopped.into());
        }
        self.account.admit_reason(self.prices).map_err(|reason| {
            self.refused
                .store(true, std::sync::atomic::Ordering::Release);
            self.stopped_for(reason)
        })
    }
    pub(crate) fn admit_effect(&self) -> anyhow::Result<()> {
        if self.cap_required && (self.setup_error.is_some() || !self.account.ledger_ready()) {
            self.refused
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(BudgetStopped.into());
        }
        self.account.admit_effect_reason().map_err(|reason| {
            self.refused
                .store(true, std::sync::atomic::Ordering::Release);
            self.stopped_for(reason)
        })
    }
    pub(crate) async fn admit_effect_ready(&self) -> anyhow::Result<()> {
        // Another admitted sibling can finish while this writer is settling.
        // Retry bounded persistence batches rather than borrowing its receipt
        // or misclassifying a temporary pending write as exhausted dollars.
        for _ in 0..8 {
            let snapshot = self.account.snapshot();
            if self.cap_required
                && (snapshot.exhausted() || snapshot.tracking_error || snapshot.unpriced_tokens > 0)
            {
                return self.admit_effect();
            }
            self.flush().await;
            if !self.account.has_pending() {
                return self.admit_effect();
            }
        }
        self.refused
            .store(true, std::sync::atomic::Ordering::Release);
        Err(BudgetStopped.into())
    }
    /// Charge before disk/output/cancellation awaits. Tracking failure never
    /// erases observed usage; the next capped admission fails closed.
    pub(crate) fn observe(&self, usage: UsageDelta) {
        self.observe_receipt(&self.receipt(usage));
    }
    /// Charges an interrupted stream's estimate, flagged as such in the
    /// ledger, then (for an OpenRouter stream that named
    /// its generation) one short lookup that replaces the estimate with the
    /// provider's own counts if it answers in time. The estimate is charged
    /// first, so the cap stays conservative while the lookup runs; `flush`
    /// waits for it (at most [`generation::TIMEOUT`]) before writing the row.
    pub(crate) fn observe_estimate_with_lookup(
        &self,
        usage: UsageDelta,
        lookup: Option<generation::Pending>,
    ) {
        let estimate = self.receipt(usage).into_estimate();
        self.observe_receipt(&estimate);
        let Some(lookup) = lookup else {
            return;
        };
        let run = self.clone();
        generation::run_in_background(&self.session_id, async move {
            let Some(reported) = generation::lookup(&lookup, generation::TIMEOUT).await else {
                return;
            };
            let corrected = run.receipt(reported).replacing(&estimate);
            run.account.amend_estimate(&estimate, &corrected);
        });
    }
    fn receipt(&self, mut usage: UsageDelta) -> Receipt {
        if self.reasoning_exclusive {
            usage.output_tokens = usage.output_tokens.saturating_add(usage.reasoning_tokens);
        }
        let prices = self.long_context.map_or(self.prices, |tier| {
            self.prices.with_long_context(tier, usage)
        });
        let receipt = Receipt::new(
            &self.session_id,
            &self.provider,
            &self.model,
            self.kind,
            usage,
            prices,
        );
        #[cfg(feature = "subagents")]
        let receipt = receipt.with_background_observation(self.background_observation.clone());
        receipt
    }
    fn observe_receipt(&self, receipt: &Receipt) {
        let accounted = self.account.observe(receipt);
        #[cfg(feature = "advisor")]
        if matches!(&accounted, Ok(true))
            && let Some(report) = &self.headless_advisor
        {
            report.record(receipt);
        }
        if accounted.is_err() {
            self.account.tracking_failed();
        }
    }
    /// File scans, serialization locks and fsync run only in a scoped blocking
    /// child. The account retains its charge and pending row before this await.
    pub(crate) async fn flush(&self) {
        generation::settle(&self.session_id).await;
        if !self.account.has_pending() {
            return;
        }
        let Some(ledger) = self.ledger.clone() else {
            self.account.tracking_failed();
            return;
        };
        let account = self.account.clone();
        let result = crate::agent::runner::spawn_blocking_scoped(move || {
            let result = ledger.flush(&account);
            if result.is_err() {
                account.ledger_write_failed();
            }
            result
        })
        .await;
        if matches!(result, Ok(Ok(()))) {
            // Receipts are charge-once by id, so a later flush that wrote
            // every pending row repairs an earlier lock-wait failure.
            if !self.account.has_pending() {
                self.account.ledger_write_recovered();
                *self
                    .tracking_detail
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
            }
        } else {
            self.account.ledger_write_failed();
            let detail = match &result {
                Ok(Err(error)) => error.to_string(),
                _ => "usage ledger write did not complete".to_owned(),
            };
            tracing::warn!(%detail, "cost tracking incomplete: observed usage remains in memory");
            *self
                .tracking_detail
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(detail);
        }
    }
    pub(crate) async fn prepare(&self) -> anyhow::Result<()> {
        if !self.account.ledger_ready() {
            let ledger = self.ledger.clone();
            let account = self.account.clone();
            let session_id = self.session_id.clone();
            let cap = self.account.snapshot().cap;
            let result = crate::agent::runner::spawn_blocking_scoped(move || {
                let result = ledger
                    .ok_or_else(|| anyhow::anyhow!("usage ledger unavailable"))
                    .and_then(|ledger| ledger.summary_for_session(&session_id))
                    .and_then(|summary| account.reconcile(cap, &summary.session));
                if result.is_err() {
                    account.tracking_failed();
                }
                result
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                self.account.tracking_failed();
            }
        }
        self.flush().await;
        self.admit()
    }
    /// Frontend preparation can precede its normal actor installation. Retain
    /// an explicit I/O owner there too, without starting context/model work.
    #[cfg(feature = "git-worktree")]
    pub(crate) async fn prepare_owned(&self) -> anyhow::Result<()> {
        let scope = crate::agent::runner::AgentWorkScope::new();
        let cleanup = crate::agent::runner::AgentRunCleanupGuard::auxiliary(scope.clone());
        let result = scope.run(self.prepare()).await;
        cleanup.settle().await;
        result
    }
    /// Accepted SDK reports can precede the SDK's public completion item. Keep
    /// their exact per-invocation total for cancellation settlement as well.
    pub(crate) fn accepted_usage(&self) -> UsageDelta {
        *self
            .accepted_usage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn begin_sdk_request(&self) -> anyhow::Result<Arc<SdkRequest>> {
        let mut active = self.sdk_request.lock().unwrap_or_else(|e| e.into_inner());
        // A profile is one sequential SDK invocation. Concurrent auxiliary
        // invocations own distinct profiles sharing only the financial account.
        // Refuse ambiguous same-profile overlap instead of correlating arrival order.
        if active.upgrade().is_some_and(|request| {
            !request
                .guard
                .finished
                .load(std::sync::atomic::Ordering::Acquire)
        }) {
            self.refused
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(BudgetStopped.into());
        }
        let request = Arc::new(SdkRequest {
            guard: StreamGuard::new(Some(self.clone())),
            run: self.clone(),
            receipt: Default::default(),
        });
        *active = Arc::downgrade(&request);
        Ok(request)
    }
    /// Capture before the HTTP await; the adapter never looks up a different
    /// request after its response arrives. Non-SDK auxiliary/listing requests
    /// have no registered request and keep their existing owned raw observers.
    pub(crate) fn sdk_stream_guard(&self) -> Option<Arc<StreamGuard>> {
        self.sdk_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade()
            .map(|request| request.guard.clone())
    }
    fn settle_unbilled_first_item(&self) {
        let request = self
            .sdk_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        if let Some(request) = request
            && request
                .receipt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        {
            request.guard.finished();
        }
    }
    fn observe_projection(&self, usage: UsageDelta) {
        let request = self
            .sdk_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        let remaining = request
            .as_ref()
            .map_or(Some(usage), |request| request.consume_projection(usage));
        if let Some(usage) = remaining {
            self.observe(usage);
        }
    }
    /// Refuses a request whose input alone is certain to cost more than the
    /// remaining USD budget (mini-agent-qpci0): the HTTP layer knows the body
    /// before sending it, so a budget below the system prompt and tool list
    /// is reported at once instead of after the first billed request. The
    /// bound is deliberately low (one token per eight body bytes, at the
    /// cheaper of the input and cache-read rates), so it never refuses a
    /// request that could have fit. Returns true when refused.
    pub(crate) fn refuse_unaffordable(&self, body_bytes: usize) -> bool {
        // The env switch is for providers billed far below their list price.
        // Fixtures with micro-dollar caps and absurd prices opt out per run.
        if !self.preflight_refusal
            || std::env::var_os("MINI_AGENT_BUDGET_PREFLIGHT").is_some_and(|value| value == "0")
        {
            return false;
        }
        self.refuse_unaffordable_checked(body_bytes)
    }
    fn refuse_unaffordable_checked(&self, body_bytes: usize) -> bool {
        let snapshot = self.account.snapshot();
        let Some(cap) = snapshot.cap else {
            return false;
        };
        let tokens = (body_bytes / 8) as u64;
        let usage = UsageDelta {
            input_tokens: tokens,
            total_tokens: tokens,
            ..Default::default()
        };
        let Some(mut floor) = self.prices.cost(usage) else {
            return false;
        };
        if let (Some(input), Some(read)) = (self.prices.input, self.prices.cache_read)
            && input > 0.0
        {
            floor *= (read / input).min(1.0);
        }
        let remaining = cap - snapshot.recorded_spend();
        if floor <= remaining.max(0.0) {
            return false;
        }
        self.refused
            .store(true, std::sync::atomic::Ordering::Release);
        let message = format!(
            "budget ${cap:.4} cannot pay for one request: its prompt and tools alone cost at least ${floor:.4} (${:.4} left); raise --max-budget-usd",
            remaining.max(0.0)
        );
        if crate::print::headless_surface() {
            crate::print::headless_stderr(format_args!("{message}\n"));
        } else {
            tracing::warn!("{message}");
        }
        true
    }
    pub(crate) fn was_refused(&self) -> bool {
        self.refused.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn extensions(&self) -> ToolCallExtensions {
        let mut extensions = ToolCallExtensions::default();
        extensions.insert(self.clone());
        extensions
    }
}

pub(crate) fn scope_sync<T>(run: Option<Run>, operation: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(run, operation)
}

pub(crate) async fn scope<F: std::future::Future>(run: Option<Run>, future: F) -> F::Output {
    CURRENT.scope(run, future).await
}
pub(crate) async fn admit_current_effect() -> anyhow::Result<()> {
    match Run::current() {
        Some(run) => run.admit_effect_ready().await,
        None => Ok(()),
    }
}
pub(crate) fn observe_current(usage: UsageDelta) {
    if let Some(run) = Run::current() {
        run.observe_projection(usage);
    }
}
pub(crate) fn current_extensions() -> ToolCallExtensions {
    Run::current().map_or_else(ToolCallExtensions::default, |run| run.extensions())
}

#[derive(Clone)]
pub(crate) struct AdmissionHook(pub(crate) Option<Run>);
impl<M: CompletionModel> AgentHook<M> for AdmissionHook {
    async fn on_event(&self, ctx: &HookContext, event: StepEvent<'_, M>) -> Flow {
        let Some(run) = &self.0 else {
            return Flow::Continue;
        };
        match event {
            // Rig may resolve an invalid/unknown tool call before it has read
            // the provider Final. No usage is invented here: when the turn is
            // recovered or abandoned rig drains the stream and yields the real
            // `CompletionCall`, whose projection settles this request through
            // `SdkRequest::consume_projection`. If that drain fails, the
            // request's `StreamGuard` marks tracking incomplete as for any
            // other stream that never finished (mini-agent-sskdu.264).
            StepEvent::InvalidToolCall(_) => Flow::Continue,
            StepEvent::CompletionCall { .. } => {
                if run.prepare().await.is_err() {
                    return Flow::Terminate {
                        reason: BUDGET_STOP.into(),
                    };
                }
                match run.begin_sdk_request() {
                    Ok(request) => {
                        ctx.scratchpad().insert(request);
                        Flow::Continue
                    }
                    Err(_) => Flow::Terminate {
                        reason: BUDGET_STOP.into(),
                    },
                }
            }
            StepEvent::ModelTurnFinished { usage, .. } => {
                if let Some(request) = ctx.scratchpad().get::<Arc<SdkRequest>>() {
                    request.accept(usage.into());
                    run.flush().await;
                }
                Flow::Continue
            }
            // A skipped sibling retains truthful completed results and exact IDs.
            StepEvent::ToolCall { .. } => {
                if run.admit_effect_ready().await.is_err() {
                    Flow::Skip {
                        reason: BUDGET_STOP.into(),
                    }
                } else {
                    Flow::Continue
                }
            }
            _ => Flow::Continue,
        }
    }
}

/// The SDK scratchpad owns this exact request through semantic retirement;
/// HTTP body teardown never settles it. A canonical accepted turn is charged
/// before tools/output awaits, then later stream projections consume raw usage
/// credits from this request only. A replacement turn cannot borrow old credits.
struct SdkRequest {
    guard: Arc<StreamGuard>,
    run: Run,
    receipt: std::sync::Mutex<Option<(Receipt, UsageDelta)>>,
}
impl SdkRequest {
    fn accept(&self, usage: UsageDelta) {
        let mut receipt = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if receipt.is_some() {
            return;
        }
        let observed = self.run.receipt(usage);
        // A completion that reports no usage at all (an empty turn on some
        // gateways) must not latch an unpriced receipt: under a cap that would
        // refuse the next request at $0 spent. Settle it at the request's
        // upper bound instead, like an interrupted stream.
        let settled_at_bound =
            !usage.has_values() && self.run.cap_required && self.guard.settle_estimate(&self.run);
        if !settled_at_bound {
            self.run.observe_receipt(&observed);
        }
        let mut total = self
            .run
            .accepted_usage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *total = total.saturating_add(usage);
        *receipt = Some((observed, usage));
        self.guard.finished();
    }
    fn consume_projection(&self, usage: UsageDelta) -> Option<UsageDelta> {
        let mut receipt = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, credit)) = receipt.as_mut() else {
            // A steering hook can suppress ModelTurnFinished while the SDK
            // still yields a canonical CompletionCall/terminal projection.
            // That owned observation settles the same request honestly.
            drop(receipt);
            self.accept(usage);
            return None;
        };
        let remaining = usage.nonnegative_difference(*credit);
        *credit = credit.nonnegative_difference(usage);
        remaining.has_values().then_some(remaining)
    }
}

/// Parent-held usage survives parser failures, cancellation and rolling
/// compaction. Each SDK request reconciles its own aggregate before recording.
#[derive(Clone, Default)]
pub(crate) struct UsageObserver {
    usage: Arc<std::sync::Mutex<UsageDelta>>,
    run: Option<Run>,
    /// Summarizer requests started so far, for a "request k of n" progress
    /// line while a compaction runs (mini-agent-sskdu.232).
    requests: Arc<std::sync::atomic::AtomicU64>,
}
impl UsageObserver {
    pub(crate) fn request_started(&self) {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    pub(crate) fn requests_started(&self) -> u64 {
        self.requests.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub(crate) fn cache_ttl(&self) -> crate::config::PromptCacheTtl {
        self.run
            .as_ref()
            .map(|run| run.cache_ttl)
            .unwrap_or_default()
    }
    pub(crate) fn with_run(run: Run) -> Self {
        Self {
            usage: Default::default(),
            run: Some(run),
            requests: Default::default(),
        }
    }
    pub(crate) fn record(&self, usage: UsageDelta) {
        let mut observed = self.usage.lock().unwrap_or_else(|error| error.into_inner());
        *observed = observed.saturating_add(usage);
        drop(observed);
        if let Some(run) = &self.run {
            run.observe_projection(usage);
        }
    }
    #[cfg(any(feature = "goal", test))]
    pub(crate) fn total(&self) -> UsageDelta {
        *self.usage.lock().unwrap_or_else(|error| error.into_inner())
    }
    pub(crate) fn take(&self) -> UsageDelta {
        std::mem::take(&mut *self.usage.lock().unwrap_or_else(|error| error.into_inner()))
    }
    pub(crate) async fn admit(&self) -> anyhow::Result<()> {
        match &self.run {
            Some(run) => run.prepare().await,
            None => Ok(()),
        }
    }
    pub(crate) async fn flush(&self) {
        if let Some(run) = &self.run {
            run.flush().await;
        }
    }
    pub(crate) fn stream_guard(&self) -> Arc<StreamGuard> {
        StreamGuard::new(self.run.clone())
    }
    #[cfg(feature = "advisor")]
    pub(crate) fn hook(&self) -> AdmissionHook {
        AdmissionHook(self.run.clone())
    }
}

/// The first item of the current SDK stream was a provider refusal that bills
/// nothing (see `retry::is_unbilled_stream_error`): settle that request as
/// zero-usage so the retry is not refused for incomplete tracking. Only an
/// opened request with no accepted receipt is settled.
pub(crate) fn settle_unbilled_first_item() {
    if let Some(run) = Run::current() {
        run.settle_unbilled_first_item();
    }
}

/// An admitted successful HTTP stream that is dropped or fails before its
/// canonical Final has incomplete billing state. It contributes no invented
/// usage, but future capped admissions must not assume that request was free.
pub(crate) struct StreamGuard {
    run: Option<Run>,
    opened: std::sync::atomic::AtomicBool,
    finished: std::sync::atomic::AtomicBool,
    /// Upper bound on the request's billable usage, set by the HTTP layer from
    /// the request body (nvnkx.159). When present, an unfinished stream is
    /// settled as an estimated receipt instead of latching tracking failure.
    estimate: std::sync::Mutex<Option<UsageDelta>>,
    /// Response bytes received so far; an interrupted stream is charged for
    /// what actually arrived, never more than the request's upper bound
    /// (mini-agent-4zov7).
    streamed_bytes: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(super) received_chunk: tokio::sync::Notify,
    /// OpenRouter only: where to ask for the real counts, and the generation
    /// id the stream announced (mini-agent-qqknv).
    generation: std::sync::Mutex<(Option<generation::Target>, Option<String>)>,
}

/// Conservative output tokens for `bytes` of streamed response: SSE framing
/// makes the byte count several times the generated text, so two bytes per
/// token overstates the real output while staying far below `max_tokens`.
fn streamed_output_tokens(bytes: u64) -> u64 {
    bytes.div_ceil(2)
}

impl StreamGuard {
    pub(crate) fn new(run: Option<Run>) -> Arc<Self> {
        Arc::new(Self {
            run,
            opened: Default::default(),
            finished: Default::default(),
            estimate: Default::default(),
            streamed_bytes: Default::default(),
            #[cfg(test)]
            received_chunk: Default::default(),
            generation: Default::default(),
        })
    }
    /// Records the generation lookup target of an OpenRouter request.
    pub(crate) fn set_generation_target(&self, target: generation::Target) {
        self.generation.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(target);
    }
    /// Records the generation id the stream announced (the first one wins).
    pub(crate) fn note_generation_id(&self, id: String) {
        self.generation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .get_or_insert(id);
    }
    /// Counts response bytes received from the provider.
    pub(crate) fn add_streamed(&self, bytes: usize) {
        self.streamed_bytes
            .fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        if bytes > 0 {
            self.received_chunk.notify_one();
        }
    }
    /// Records the conservative usage bound charged if this stream ends
    /// before its final usage report.
    pub(crate) fn set_estimate(&self, usage: UsageDelta) {
        *self.estimate.lock().unwrap_or_else(|e| e.into_inner()) = Some(usage);
    }
    /// Settles this request at its conservative upper bound (never more than
    /// the bytes that arrived justify): the cap stays conservative (it never
    /// assumed the request was free) and the session continues
    /// (mini-agent-nvnkx.159). Returns whether an estimate was available.
    fn settle_estimate(&self, run: &Run) -> bool {
        let Some(mut bound) = self
            .estimate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return false;
        };
        let streamed = self
            .streamed_bytes
            .load(std::sync::atomic::Ordering::Relaxed);
        bound.output_tokens = bound.output_tokens.min(streamed_output_tokens(streamed));
        bound.total_tokens = bound.input_tokens.saturating_add(bound.output_tokens);
        let lookup = {
            let (target, id) = &*self.generation.lock().unwrap_or_else(|e| e.into_inner());
            target.clone().zip(id.clone())
        };
        run.observe_estimate_with_lookup(
            bound,
            lookup.map(|(target, id)| generation::Pending { target, id }),
        );
        true
    }
    pub(crate) fn opened(&self) {
        self.opened
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
    }
}
impl Drop for StreamGuard {
    fn drop(&mut self) {
        if self.opened.load(std::sync::atomic::Ordering::Acquire)
            && !self.finished.load(std::sync::atomic::Ordering::Acquire)
            && let Some(run) = &self.run
            && !self.settle_estimate(run)
        {
            run.account.tracking_failed();
        }
    }
}

#[cfg(test)]
mod first_item_tests {
    use super::*;
    use crate::spend::{Ledger, PriceSnapshot};

    /// Drives the retry layer with a first attempt whose stream opens (HTTP 200)
    /// and then yields `first_error`, followed by a healthy second attempt.
    /// Returns (tracking_error before the held requests drop, after, second
    /// attempt admitted).
    async fn run_case(name: &str, first_error: &'static str) -> (bool, bool, bool) {
        let root = crate::tests::OwnedTestDirectory::new(name);
        let account = Account::new("first-item", Some(1.0), 0.0).unwrap();
        let run = Run::fixture(
            account,
            Arc::new(Ledger::new(root.path())),
            "first-item",
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        let held = Arc::new(std::sync::Mutex::new(Vec::new()));
        let second_admitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let config = crate::retry::RetryConfig {
            max_attempts: 2,
            initial_backoff_ms: 0,
            max_backoff_ms: 0,
            max_retry_after_ms: 0,
        };
        let (factory_run, factory_held, admitted) =
            (run.clone(), held.clone(), second_admitted.clone());
        let mut calls = 0;
        let stream = scope(Some(run.clone()), async {
            crate::retry::retry_stream_chat(&config, || {
                calls += 1;
                let attempt = calls;
                let request = factory_run.begin_sdk_request();
                let item: Result<u8, std::io::Error> = match request {
                    Ok(request) if attempt == 1 => {
                        request.guard.opened();
                        factory_held.lock().unwrap().push(request);
                        Err(std::io::Error::other(first_error))
                    }
                    Ok(request) => {
                        admitted.store(true, std::sync::atomic::Ordering::Release);
                        request.guard.finished();
                        Ok(1)
                    }
                    Err(_) => Err(std::io::Error::other("second attempt refused")),
                };
                std::future::ready(futures::stream::iter([item]))
            })
            .await
        })
        .await;
        drop(stream);
        let before = run.account.snapshot().tracking_error;
        held.lock().unwrap().clear();
        let after = run.account.snapshot().tracking_error;
        (
            before,
            after,
            second_admitted.load(std::sync::atomic::Ordering::Acquire),
        )
    }

    #[tokio::test]
    async fn overloaded_first_item_retries_without_tripping_cost_tracking() {
        let (before, after, admitted) = run_case(
            "first-item-overloaded",
            r#"Invalid status code 529: {"type":"overloaded_error"}"#,
        )
        .await;
        assert!(admitted, "the retried request must be admitted");
        assert!(
            !before && !after,
            "unbilled overload keeps tracking healthy"
        );
    }

    #[tokio::test]
    async fn a_request_that_cannot_fit_the_budget_is_refused_before_sending() {
        let root = crate::tests::OwnedTestDirectory::new("unaffordable");
        let account = Account::new("unaffordable", Some(0.5), 0.0).unwrap();
        let run = Run::fixture(
            account,
            Arc::new(Ledger::new(root.path())),
            "unaffordable",
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        assert!(
            !run.refuse_unaffordable_checked(1_000),
            "a small prompt fits"
        );
        assert!(!run.was_refused());
        // 8 MB of body is at least 1M input tokens, $1 at $1 per million.
        assert!(run.refuse_unaffordable_checked(8_000_000));
        assert!(run.was_refused());
    }

    // mini-agent-qqknv: an interrupted OpenRouter stream's estimate is replaced
    // by the generation endpoint's counts, and kept when the lookup fails.
    #[tokio::test]
    async fn generation_lookup_replaces_the_interrupted_streams_estimate() {
        let root = crate::tests::OwnedTestDirectory::new("generation-lookup");
        let account = Account::new("generation-lookup", Some(10.0), 0.0).unwrap();
        let run = Run::fixture(
            account.clone(),
            Arc::new(Ledger::new(root.path())),
            "generation-lookup",
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        let (base, server) = generation::stub_server(
            200,
            r#"{"data":{"native_tokens_prompt":100,"native_tokens_completion":20}}"#,
            std::time::Duration::ZERO,
        )
        .await;
        let pending = generation::stub_pending(&base);
        let guard = StreamGuard::new(Some(run.clone()));
        guard.set_estimate(UsageDelta {
            input_tokens: 1_000,
            output_tokens: 500,
            total_tokens: 1_500,
            ..Default::default()
        });
        guard.set_generation_target(pending.target.clone());
        guard.note_generation_id(pending.id.clone());
        guard.note_generation_id("gen-ignored".into());
        guard.add_streamed(10_000);
        guard.opened();
        drop(guard);
        assert_eq!(
            account.estimated_tokens().0,
            1_000,
            "estimate charged first"
        );
        run.flush().await;
        assert_eq!(account.estimated_tokens(), (0, 0), "estimate replaced");
        assert!(
            !account.has_pending(),
            "the corrected row reached the ledger"
        );
        let expected = (100.0 * 1.0 + 20.0 * 2.0) / 1_000_000.0;
        assert!((account.snapshot().observed_cost - expected).abs() < 1e-12);
        assert!(server.await.unwrap().contains("id=gen-test-1"));

        // A failed lookup leaves the estimate in place.
        let account = Account::new("generation-miss", Some(10.0), 0.0).unwrap();
        let run = Run::fixture(
            account.clone(),
            Arc::new(Ledger::new(root.path())),
            "generation-miss",
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        let (base, _) = generation::stub_server(404, "{}", std::time::Duration::ZERO).await;
        run.observe_estimate_with_lookup(
            UsageDelta {
                input_tokens: 1_000,
                output_tokens: 500,
                total_tokens: 1_500,
                ..Default::default()
            },
            Some(generation::stub_pending(&base)),
        );
        run.flush().await;
        assert_eq!(account.estimated_tokens(), (1_000, 500));
    }

    #[tokio::test]
    async fn dropped_stream_with_an_estimate_settles_instead_of_latching() {
        let root = crate::tests::OwnedTestDirectory::new("first-item-estimate");
        let account = Account::new("estimate", Some(1.0), 0.0).unwrap();
        let run = Run::fixture(
            account,
            Arc::new(Ledger::new(root.path())),
            "estimate",
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        let request = run.begin_sdk_request().unwrap();
        request.guard.opened();
        request.guard.set_estimate(UsageDelta {
            input_tokens: 1_000,
            output_tokens: 2_000,
            total_tokens: 3_000,
            ..Default::default()
        });
        // mini-agent-4zov7: only what streamed in is charged as output, far
        // below the 2,000-token bound: 1,000 bytes are at most 500 tokens.
        request.guard.add_streamed(1_000);
        drop(request);
        let snapshot = run.account.snapshot();
        assert!(!snapshot.tracking_error);
        assert!(
            (snapshot.observed_cost - 0.002).abs() < 1e-9,
            "{snapshot:?}"
        );
        // The charge is flagged: its tokens are reported as estimates.
        assert_eq!(run.account.estimated_tokens(), (1_000, 500));
        run.flush().await;
        assert!(run.admit().is_ok(), "the session continues");
    }

    #[tokio::test]
    async fn a_later_successful_flush_clears_a_failed_ledger_write() {
        let account = Account::new("flush", Some(1.0), 0.0).unwrap();
        account.ledger_write_failed();
        assert!(account.snapshot().tracking_error);
        account.ledger_write_recovered();
        assert!(!account.snapshot().tracking_error);
        // A different failure is never cleared by a flush.
        account.tracking_failed();
        account.ledger_write_recovered();
        assert!(account.snapshot().tracking_error);
    }

    #[tokio::test]
    async fn unknown_first_item_error_still_fails_closed() {
        let (_, after, admitted) = run_case("first-item-unknown", "connection reset by peer").await;
        assert!(
            !admitted,
            "the unfinished request must still refuse a retry"
        );
        assert!(after, "an unknown outcome keeps tracking failed");
    }

    fn zero_usage_request(name: &str, estimate: bool) -> (Run, Arc<SdkRequest>) {
        let root = crate::tests::OwnedTestDirectory::new(name);
        let account = Account::new(name, Some(1.0), 0.0).unwrap();
        let run = Run::fixture(
            account,
            Arc::new(Ledger::new(root.path())),
            name,
            PriceSnapshot::capture(Some((1.0, 2.0)), Default::default(), false),
        );
        let guard = StreamGuard::new(Some(run.clone()));
        if estimate {
            guard.set_estimate(UsageDelta {
                input_tokens: 1_000,
                output_tokens: 0,
                total_tokens: 1_000,
                ..Default::default()
            });
        }
        guard.opened();
        let request = Arc::new(SdkRequest {
            guard,
            run: run.clone(),
            receipt: Default::default(),
        });
        (run, request)
    }

    // mini-agent-139nc: a completion with zero reported usage is settled at the
    // request's upper bound, so the next request is still admitted.
    #[tokio::test]
    async fn zero_usage_completion_with_estimate_does_not_poison_cap() {
        let (run, request) = zero_usage_request("zero-usage-estimate", true);
        request.accept(UsageDelta::default());
        run.flush().await;
        assert!(!run.account.snapshot().tracking_error);
        assert!(run.admit().is_ok(), "{:?}", run.admit());
    }

    #[tokio::test]
    async fn zero_usage_completion_without_estimate_names_tracking_cause() {
        let (run, request) = zero_usage_request("zero-usage-no-estimate", false);
        request.accept(UsageDelta::default());
        let error = run.admit().unwrap_err();
        assert!(error.downcast_ref::<BudgetStopped>().is_some());
        assert!(
            format!("{error:#}").contains("reported no token usage"),
            "{error:#}"
        );
    }
}
