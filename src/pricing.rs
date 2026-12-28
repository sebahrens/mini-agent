/// Fallback rates for models without published or configured cache pricing.
/// Writes assume the default five-minute TTL used by the production client.
const ANTHROPIC_CACHE_WRITE_MULT: f64 = 1.25;
const ANTHROPIC_CACHE_WRITE_1H_MULT: f64 = 2.0;
const ANTHROPIC_CACHE_READ_MULT: f64 = 0.10;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CachePrices {
    pub read: Option<f64>,
    pub write: Option<f64>,
    pub write_1h: Option<f64>,
    pub split_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheMultipliers {
    pub read: f64,
    pub write: f64,
    pub write_1h: f64,
}

impl Default for CacheMultipliers {
    fn default() -> Self {
        Self {
            read: ANTHROPIC_CACHE_READ_MULT,
            write: ANTHROPIC_CACHE_WRITE_MULT,
            write_1h: ANTHROPIC_CACHE_WRITE_1H_MULT,
        }
    }
}

/// A prompt-size premium: requests whose prompt exceeds `threshold` tokens
/// are billed at these rates instead of the base rates (Gemini Pro above
/// 200k, GPT-5.x above 272k, ...). Applied per request, never retroactively.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct LongContextPrices {
    pub threshold: u64,
    pub input_price: f64,
    pub output_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_price: Option<f64>,
}

impl LongContextPrices {
    pub(crate) fn is_valid(&self) -> bool {
        self.threshold > 0
            && valid_price(self.input_price)
            && valid_price(self.output_price)
            && self.cache_read_price.is_none_or(valid_price)
    }

    /// Prompt tokens of one request: native Anthropic reports uncached,
    /// cache-read and cache-write input separately; other protocols report
    /// the whole prompt (cached tokens included) as input.
    pub(crate) fn prompt_tokens(anthropic_native: bool, usage: crate::event::UsageDelta) -> u64 {
        if anthropic_native {
            usage
                .input_tokens
                .saturating_add(usage.cached_input_tokens)
                .saturating_add(usage.cache_creation_input_tokens)
        } else {
            usage.input_tokens
        }
    }

    pub(crate) fn applies(&self, anthropic_native: bool, usage: crate::event::UsageDelta) -> bool {
        Self::prompt_tokens(anthropic_native, usage) > self.threshold
    }

    /// The tier for `provider/model`, but only while the session is billed
    /// at that model's catalog base rate: a configured custom price is not
    /// silently replaced by catalog premiums.
    pub(crate) fn for_model(
        provider: &str,
        model: &str,
        base_prices: Option<(f64, f64)>,
    ) -> Option<Self> {
        let (input, output) = base_prices?;
        let (entry, tier) = crate::models_catalog::model_long_context(provider, model)?;
        let (catalog_input, catalog_output) = entry.input_price.zip(entry.output_price)?;
        ((input - catalog_input).abs() <= 1e-9 && (output - catalog_output).abs() <= 1e-9)
            .then_some(tier)
    }

    /// The premium rates replacing `(input, output, cache)`; cache tiers keep
    /// their ratio to the input price unless the tier lists a cache-read rate.
    pub(crate) fn reprice(&self, input: f64, cache: CachePrices) -> (f64, f64, CachePrices) {
        let ratio = if input > 0.0 {
            self.input_price / input
        } else {
            1.0
        };
        let scale = |price: Option<f64>| price.map(|price| price * ratio);
        (
            self.input_price,
            self.output_price,
            CachePrices {
                read: self.cache_read_price.or_else(|| scale(cache.read)),
                write: scale(cache.write),
                write_1h: scale(cache.write_1h),
                split_required: cache.split_required,
            },
        )
    }
}

fn valid_price(price: f64) -> bool {
    price.is_finite() && price >= 0.0
}

/// Provider-hosted web search is billed per call on top of tokens. Anthropic
/// publishes $10 per 1,000 searches and OpenAI's Responses `web_search` tool is
/// priced per call at a comparable rate; `hosted-web-search-cost-per-1k`
/// overrides it. The rate is process-wide because every cost path (session
/// totals, the spend ledger, budget admission) must charge the same amount.
pub const DEFAULT_HOSTED_SEARCH_USD_PER_1K: f64 = 10.0;
/// Largest accepted `hosted-web-search-cost-per-1k` (USD).
pub const MAX_HOSTED_SEARCH_USD_PER_1K: f64 = 100_000.0;

static HOSTED_SEARCH_USD_PER_1K_BITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(DEFAULT_HOSTED_SEARCH_USD_PER_1K.to_bits());

/// The configured per-1,000-request hosted search price (USD).
pub fn hosted_search_usd_per_1k() -> f64 {
    f64::from_bits(HOSTED_SEARCH_USD_PER_1K_BITS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Install the configured price; `None` or an invalid value restores the default.
pub fn set_hosted_search_usd_per_1k(rate: Option<f64>) {
    let rate = rate
        .filter(|rate| rate.is_finite() && (0.0..=MAX_HOSTED_SEARCH_USD_PER_1K).contains(rate))
        .unwrap_or(DEFAULT_HOSTED_SEARCH_USD_PER_1K);
    HOSTED_SEARCH_USD_PER_1K_BITS.store(rate.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// USD for `requests` hosted searches at `usd_per_1k`.
pub(crate) fn hosted_search_fee_at(requests: u64, usd_per_1k: f64) -> f64 {
    requests as f64 * usd_per_1k / 1_000.0
}

/// USD for `requests` hosted searches at the configured price.
pub(crate) fn hosted_search_fee(requests: u64) -> f64 {
    hosted_search_fee_at(requests, hosted_search_usd_per_1k())
}

impl CachePrices {
    #[cfg(feature = "goal")]
    pub(crate) fn has_valid_tier(self) -> bool {
        [self.read, self.write, self.write_1h]
            .into_iter()
            .flatten()
            .any(valid_price)
    }

    /// Charge native cache tiers independently when the uncached input is free.
    /// A positive base keeps the historical equivalent-token rounding policy.
    pub(crate) fn estimate_cost(
        self,
        anthropic_native: bool,
        usage: crate::event::UsageDelta,
        input_price: f64,
        output_price: f64,
    ) -> f64 {
        self.checked_cost(anthropic_native, usage, input_price, output_price)
            .unwrap_or(0.0)
    }

    pub(crate) fn checked_cost(
        self,
        anthropic_native: bool,
        usage: crate::event::UsageDelta,
        input_price: f64,
        output_price: f64,
    ) -> Option<f64> {
        if !valid_price(input_price) || !valid_price(output_price) {
            return None;
        }
        if anthropic_native
            && self.split_required
            && usage.cache_creation_input_tokens > 0
            && usage.cache_creation.is_none()
        {
            return None;
        }
        let fee = hosted_search_fee(usage.hosted_search_requests);
        if anthropic_native && usage.cache_creation.is_some() {
            return self
                .effective_at(input_price)
                .native_split_cost(usage, input_price, output_price)
                .map(|tokens| tokens + fee);
        }
        let cost = self.estimate_cost_legacy(anthropic_native, usage, input_price, output_price);
        valid_price(cost).then_some(cost + fee)
    }

    /// Version-one rows retain the original total-write estimate exactly.
    pub(crate) fn estimate_cost_legacy(
        self,
        anthropic_native: bool,
        usage: crate::event::UsageDelta,
        input_price: f64,
        output_price: f64,
    ) -> f64 {
        if anthropic_native && input_price == 0.0 {
            let tier = |tokens: u64, price: Option<f64>| {
                tokens as f64 * price.filter(|price| valid_price(*price)).unwrap_or(0.0)
                    / 1_000_000.0
            };
            return estimate_cost(usage.input_tokens, usage.output_tokens, 0.0, output_price)
                + tier(usage.cached_input_tokens, self.read)
                + tier(usage.cache_creation_input_tokens, self.write);
        }
        if !anthropic_native {
            // OpenAI-style usage folds the cached subset into `input_tokens`:
            // bill that subset at the cache-read rate when one is known
            // (mini-agent-nvnkx.32). Cache writes (OpenRouter Claude routes)
            // use the write rate when known. Without any cache price the
            // whole input is billed at the base rate, as before.
            let read = self.read.filter(|price| valid_price(*price));
            let write = self.write.filter(|price| valid_price(*price));
            if read.is_some() || write.is_some() {
                let cached = if read.is_some() {
                    usage.cached_input_tokens.min(usage.input_tokens)
                } else {
                    0
                };
                let created = if write.is_some() {
                    usage
                        .cache_creation_input_tokens
                        .min(usage.input_tokens - cached)
                } else {
                    0
                };
                let plain = usage.input_tokens - cached - created;
                return estimate_cost(plain, usage.output_tokens, input_price, output_price)
                    + cached as f64 * read.unwrap_or(0.0) / 1_000_000.0
                    + created as f64 * write.unwrap_or(0.0) / 1_000_000.0;
            }
        }
        estimate_cost(
            billable_input_tokens_with_multipliers(
                anthropic_native,
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.cache_creation_input_tokens,
                self.multipliers(input_price),
            ),
            usage.output_tokens,
            input_price,
            output_price,
        )
    }

    /// Capture independent native tier rates at the selected base price. The
    /// one-hour fallback never derives from an explicit five-minute override.
    pub(crate) fn effective_at(self, input: f64) -> Self {
        let (read, write) = if input.is_finite() && input > 0.0 {
            let ratios = self.multipliers(input);
            (Some(input * ratios.read), Some(input * ratios.write))
        } else if input == 0.0 {
            (
                Some(self.read.unwrap_or(0.0)),
                Some(self.write.unwrap_or(0.0)),
            )
        } else {
            (self.read, self.write)
        };
        Self {
            read,
            write,
            write_1h: self.write_1h.or_else(|| {
                let price = input * ANTHROPIC_CACHE_WRITE_1H_MULT;
                valid_price(price).then_some(price)
            }),
            split_required: self.split_required,
        }
    }

    /// Price reported native write tiers over a single equivalent-input pool.
    /// Callers supply captured effective rates; missing rates stay unknown.
    pub(crate) fn native_split_cost(
        self,
        usage: crate::event::UsageDelta,
        input: f64,
        output: f64,
    ) -> Option<f64> {
        let split = usage.cache_creation?;
        if split.total()? != usage.cache_creation_input_tokens
            || !valid_price(input)
            || !valid_price(output)
            || [self.read, self.write, self.write_1h]
                .into_iter()
                .flatten()
                .any(|rate| !valid_price(rate))
        {
            return None;
        }
        let read = self.read?;
        let write_5m = self.write?;
        let write_1h = if split.ephemeral_1h_input_tokens == 0 {
            0.0
        } else {
            self.write_1h?
        };
        let cost = if input == 0.0 {
            (usage.output_tokens as f64 * output
                + usage.cached_input_tokens as f64 * read
                + split.ephemeral_5m_input_tokens as f64 * write_5m
                + split.ephemeral_1h_input_tokens as f64 * write_1h)
                / 1_000_000.0
        } else {
            let equivalent = usage.input_tokens as f64
                + usage.cached_input_tokens as f64 * (read / input)
                + split.ephemeral_5m_input_tokens as f64 * (write_5m / input)
                + split.ephemeral_1h_input_tokens as f64 * (write_1h / input);
            if !equivalent.is_finite() || equivalent < 0.0 || equivalent >= u64::MAX as f64 {
                return None;
            }
            estimate_cost(
                equivalent.round() as u64,
                usage.output_tokens,
                input,
                output,
            )
        };
        (cost.is_finite() && cost >= 0.0).then_some(cost)
    }

    pub(crate) fn multipliers(self, input_price: f64) -> CacheMultipliers {
        let ratio = |price: Option<f64>, fallback| {
            if price == Some(0.0) {
                return 0.0;
            }
            if !input_price.is_finite() || input_price <= 0.0 {
                return fallback;
            }
            price
                .filter(|price| valid_price(*price))
                .map(|price| price / input_price)
                .filter(|ratio| ratio.is_finite())
                .unwrap_or(fallback)
        };
        CacheMultipliers {
            read: ratio(self.read, ANTHROPIC_CACHE_READ_MULT),
            write: ratio(self.write, ANTHROPIC_CACHE_WRITE_MULT),
            write_1h: ratio(self.write_1h, ANTHROPIC_CACHE_WRITE_1H_MULT),
        }
    }

    /// Inherit published model ratios at the selected base price. Changing an
    /// alias's base rate therefore preserves its discount instead of silently
    /// adopting an unrelated absolute vendor price.
    pub(crate) fn from_catalog(provider: &str, model: &str, input_price: f64) -> Self {
        if !input_price.is_finite() || input_price <= 0.0 {
            return Self::default();
        }
        let provider = if provider == "google" {
            "gemini"
        } else {
            provider
        };
        crate::models_catalog::catalog_entry(provider, model)
            .map(|entry| {
                let scale = |cache: Option<f64>| {
                    let base = entry
                        .input_price
                        .filter(|price| valid_price(*price) && *price > 0.0)?;
                    let cache = cache.filter(|price| valid_price(*price))?;
                    let price = cache / base * input_price;
                    valid_price(price).then_some(price)
                };
                Self {
                    read: scale(entry.cache_read_price),
                    write: scale(entry.cache_write_price),
                    write_1h: None,
                    split_required: false,
                }
            })
            .unwrap_or_default()
    }
}

/// Explicit alias cache prices win per tier; otherwise inherit catalog ratios,
/// then matching quick-model ratios, then the historical fallback. Custom
/// Anthropic routes may use the same model catalog without sharing credentials.
pub(crate) fn cache_prices_for_model(
    provider: &str,
    model: &str,
    cfg: &crate::config::Config,
    selected_alias: Option<&str>,
    input_price: f64,
) -> CachePrices {
    let catalog_provider = if cfg.is_anthropic_native(provider) {
        "anthropic"
    } else {
        provider
    };
    let published = CachePrices::from_catalog(catalog_provider, model, input_price);
    let quick = cfg.quick_models.as_ref();
    let matches = |entry: &&crate::config::QuickModelConfig| {
        entry.provider == provider && entry.model == model
    };
    let selected = selected_alias
        .and_then(|alias| quick?.get(alias))
        .filter(|entry| matches(entry));
    let matching = quick.and_then(|quick| {
        quick
            .iter()
            .filter(|(_, entry)| matches(entry))
            .min_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, entry)| entry)
    });
    // An explicit custom_providers.<name>.model_prices.<model> entry
    // (mini-agent-9osxv) ranks between a selected quick-model alias and the
    // published catalog: more specific than the catalog, but a quick-model
    // alias explicitly chosen for this session still wins.
    let custom = cfg
        .custom_providers_map()
        .get(provider)
        .and_then(|custom| custom.model_prices.get(model));
    let tier = |read: bool| {
        let get = |entry: &crate::config::QuickModelConfig| {
            (if read {
                entry.cache_read_token_cost
            } else {
                entry.cache_write_token_cost
            })
            .filter(|price| valid_price(*price))
        };
        let get_custom = |entry: &crate::config::CustomProviderModelPrices| {
            (if read {
                entry.cache_read_token_cost
            } else {
                entry.cache_write_token_cost
            })
            .filter(|price| valid_price(*price))
        };
        selected
            .and_then(get)
            .or_else(|| custom.and_then(get_custom))
            .or(if read {
                published.read
            } else {
                published.write
            })
            .or_else(|| {
                let entry = matching?;
                let entry_input_price = entry.resolved_input_price()?;
                if entry_input_price == 0.0 && input_price == 0.0 {
                    return get(entry);
                }
                if !entry_input_price.is_finite()
                    || entry_input_price <= 0.0
                    || !input_price.is_finite()
                    || input_price <= 0.0
                {
                    return None;
                }
                let price = get(entry)? / entry_input_price * input_price;
                valid_price(price).then_some(price)
            })
    };
    CachePrices {
        read: tier(true),
        write: tier(false),
        write_1h: selected
            .and_then(|entry| {
                entry
                    .cache_write_1h_token_cost
                    .filter(|price| valid_price(*price))
            })
            .or_else(|| {
                custom.and_then(|entry| {
                    entry
                        .cache_write_1h_token_cost
                        .filter(|price| valid_price(*price))
                })
            })
            .or_else(|| {
                let entry = matching?;
                let base = entry.resolved_input_price()?;
                let configured = entry
                    .cache_write_1h_token_cost
                    .filter(|price| valid_price(*price))?;
                if base == 0.0 && input_price == 0.0 {
                    return Some(configured);
                }
                if base <= 0.0 || !valid_price(input_price) {
                    return None;
                }
                let rate = configured / base * input_price;
                valid_price(rate).then_some(rate)
            }),
        split_required: cfg.is_anthropic_native(provider) && cfg.native_cache_split_required(model),
    }
}

/// `(anthropic_native, input/output prices if known, cache tiers)`.
type CompactionPrices = (bool, Option<(f64, f64)>, CachePrices);

/// The prices a rolling-compaction summarizer request is charged at: those of
/// the configured `compaction_model` (a quick-model alias on the session's
/// provider), or `None` when compaction runs on the session's own model.
/// `Some((native, None, ..))` means the compaction model has no known price.
/// (mini-agent-nvnkx.165)
pub(crate) fn compaction_model_prices(
    cfg: &crate::config::Config,
    provider: &str,
) -> Option<CompactionPrices> {
    let (alias, model) = cfg.resolve_compaction_model(provider)?;
    let quick = crate::config::quick_models_map(cfg);
    let prices = quick
        .get(&alias)
        .and_then(|entry| entry.resolved_prices())
        .or_else(|| crate::ui::slash::resolve_model_pricing(provider, &model, cfg, None));
    let cache = cache_prices_for_model(
        provider,
        &model,
        cfg,
        Some(&alias),
        prices.map_or(0.0, |prices| prices.0),
    );
    Some((cfg.is_anthropic_native(provider), prices, cache))
}

/// Charges `usage` on `session` at the compaction model's prices when one is
/// configured, else at the session model's.
pub(crate) fn charge_compaction_usage(
    session: &mut crate::session::Session,
    cfg: &crate::config::Config,
    usage: crate::event::UsageDelta,
) {
    match compaction_model_prices(cfg, &session.provider) {
        Some((native, Some((input, output)), cache)) => {
            session.charge_usage_delta_at(usage, native, input, output, cache);
        }
        Some((native, None, _)) => {
            session.charge_usage_delta_at(usage, native, 0.0, 0.0, CachePrices::default());
        }
        None => {
            let native = cfg.is_anthropic_native(&session.provider);
            session.charge_usage_delta(usage, native);
        }
    }
}

/// Effective (billable) input-token count, folding Anthropic's cache tiers into
/// a single number priced at the base input rate. The cost-side sibling of
/// [`Session::real_input_tokens`](crate::session::Session::real_input_tokens):
/// where that one answers "how big is the context" (for compaction), this
/// answers "how much input do we pay for".
///
/// Anthropic's reported `input_tokens` *excludes* both cached and cache-creation
/// tokens, but both are billed — reads at 0.10× and writes at 1.25× — so pricing
/// on raw `input_tokens` alone undercounts massively whenever caching is active
/// (the fixed request prefix — tool defs + system prompt — is re-sent every turn
/// and lands almost entirely in the cache tiers). Every other provider folds the
/// cached subset into `input_tokens` and reports no separate cache-creation, so
/// this is a no-op for them.
///
/// `anthropic_native` must be the resolved protocol route — compute it with
/// [`Config::is_anthropic_native`](crate::config::Config::is_anthropic_native),
/// exactly as `real_input_tokens` callers do.
pub fn billable_input_tokens(
    anthropic_native: bool,
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_input_tokens: u64,
) -> u64 {
    if anthropic_native {
        (input_tokens as f64
            + cache_creation_input_tokens as f64 * ANTHROPIC_CACHE_WRITE_MULT
            + cached_input_tokens as f64 * ANTHROPIC_CACHE_READ_MULT)
            .round() as u64
    } else {
        input_tokens
    }
}

pub(crate) fn billable_input_tokens_with_multipliers(
    anthropic_native: bool,
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_input_tokens: u64,
    multipliers: CacheMultipliers,
) -> u64 {
    if multipliers == CacheMultipliers::default() {
        return billable_input_tokens(
            anthropic_native,
            input_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
        );
    }
    if anthropic_native {
        (input_tokens as f64
            + cache_creation_input_tokens as f64 * multipliers.write
            + cached_input_tokens as f64 * multipliers.read)
            .round() as u64
    } else {
        input_tokens
    }
}

/// Estimate cost for given token counts and per-million-token prices.
/// Returns 0.0 if either price is 0.0.
///
/// `input_tokens` is the *billable* input count — for Anthropic routes, pass the
/// output of [`billable_input_tokens`] so cache reads/writes are priced, not the
/// raw provider-reported `input_tokens` (which excludes both cache tiers).
pub fn estimate_cost(
    input_tokens: u64,
    output_tokens: u64,
    input_token_cost: f64,
    output_token_cost: f64,
) -> f64 {
    let input_cost = input_tokens as f64 * input_token_cost / 1_000_000.0;
    let output_cost = output_tokens as f64 * output_token_cost / 1_000_000.0;
    input_cost + output_cost
}

#[cfg(test)]
mod cache_pricing_tests {
    use super::*;

    #[test]
    fn compaction_usage_is_charged_at_the_compaction_models_prices() {
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "compaction_model": "fast",
            "quick_models": {
                "fast": {"provider":"openai","model":"cheap-x","input_token_cost":1.0,"output_token_cost":2.0}
            }
        }))
        .unwrap();
        let usage = crate::event::UsageDelta {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };
        let mut session = crate::session::Session::new("openai", "gpt-5.5", 100_000, "");
        session.set_input_output_prices(Some((5.0, 30.0)));
        charge_compaction_usage(&mut session, &cfg, usage);
        assert!(
            (session.total_cost - 3.0).abs() < 1e-9,
            "{}",
            session.total_cost
        );
        // Without a compaction model the session's own prices apply.
        let plain = crate::config::Config::default();
        let mut other = crate::session::Session::new("openai", "gpt-5.5", 100_000, "");
        other.set_input_output_prices(Some((5.0, 30.0)));
        charge_compaction_usage(&mut other, &plain, usage);
        // gpt-5.5's long-context tier (10/45 per M) applies to a 1M prompt.
        assert!(
            (other.total_cost - 55.0).abs() < 1e-6,
            "{}",
            other.total_cost
        );
    }

    #[test]
    fn reported_cost_beats_the_price_table_and_needs_no_prices() {
        let usage = crate::event::UsageDelta {
            input_tokens: 1_000,
            output_tokens: 10,
            reported_cost_nano_usd: 12_300_000,
            ..Default::default()
        };
        let unpriced = crate::spend::PriceSnapshot::capture(None, Default::default(), false);
        assert_eq!(unpriced.cost(usage), Some(0.0123));
        let mut session = crate::session::Session::new("openrouter", "x/y", 100_000, "");
        session.charge_usage_delta(usage, false);
        assert!((session.total_cost - 0.0123).abs() < 1e-12);
        let headless = crate::print::HeadlessPricing::from_session(
            &session,
            &crate::config::Config::default(),
        );
        assert!((headless.cost(usage.into()) - 0.0123).abs() < 1e-12);
    }

    #[test]
    fn non_native_routes_price_cached_input_at_the_cache_read_rate() {
        let usage = crate::event::UsageDelta {
            input_tokens: 1_000_000,
            cached_input_tokens: 900_000,
            ..Default::default()
        };
        let cache = CachePrices {
            read: Some(0.5),
            ..Default::default()
        };
        let snapshot = crate::spend::PriceSnapshot::capture(Some((5.0, 30.0)), cache, false);
        assert!((snapshot.cost(usage).unwrap() - 0.95).abs() < 1e-9);
        // No known cache price: the whole input stays at the base rate.
        let plain =
            crate::spend::PriceSnapshot::capture(Some((5.0, 30.0)), Default::default(), false);
        assert!((plain.cost(usage).unwrap() - 5.0).abs() < 1e-9);
        // Catalog-driven rows for the shipped OpenAI and Gemini defaults.
        for (provider, model, input, expected) in [
            ("openai", "gpt-5.5", 5.0, 0.95),
            ("gemini", "gemini-3.7-flash", 0.75, 0.1425),
        ] {
            let cache = CachePrices::from_catalog(provider, model, input);
            assert!(cache.read.is_some(), "{model}");
            let snapshot = crate::spend::PriceSnapshot::capture(Some((input, 0.0)), cache, false);
            let cost = snapshot.cost(usage).unwrap();
            assert!((cost - expected).abs() < 1e-6, "{model}: {cost}");
        }
        // The session total follows the same rule.
        let mut session = crate::session::Session::new("openai", "gpt-5.5", 100_000, "");
        session.set_input_output_prices(Some((5.0, 30.0)));
        // Below the long-context threshold, so the base tiers apply.
        let small = crate::event::UsageDelta {
            input_tokens: 100_000,
            cached_input_tokens: 90_000,
            ..Default::default()
        };
        session.charge_usage_delta(small, false);
        assert!(
            (session.total_cost - 0.095).abs() < 1e-9,
            "{}",
            session.total_cost
        );
    }

    #[test]
    fn cache71_one_hour_rates_are_independent_validated_and_persisted() {
        let make = |hour: Option<f64>| {
            let mut entry = serde_json::json!({"provider":"anthropic", "model":"cache71-unknown",
                "input_token_cost":2.0, "output_token_cost":10.0, "cache_write_token_cost":9.0});
            if let Some(hour) = hour {
                entry["cache_write_1h_token_cost"] = hour.into();
            }
            serde_json::from_value::<crate::config::Config>(
                serde_json::json!({"quick_models":{"long":entry}}),
            )
            .unwrap()
        };
        for (hour, expected) in [(None, 4.0), (Some(0.0), 0.0), (Some(6.0), 6.0)] {
            let cfg = make(hour);
            let rates =
                cache_prices_for_model("anthropic", "cache71-unknown", &cfg, Some("long"), 2.0);
            let snapshot = crate::spend::PriceSnapshot::capture(Some((2.0, 10.0)), rates, true);
            assert_eq!(snapshot.cache_write, Some(9.0));
            assert_eq!(snapshot.cache_write_1h, Some(expected));
            let restored: crate::config::Config =
                serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
            assert_eq!(
                restored.quick_models.unwrap()["long"].cache_write_1h_token_cost,
                hour
            );
        }
        let invalid = serde_json::json!({"provider":"anthropic", "model":"cache71-unknown", "cache_write_1h_token_cost":-1.0});
        assert!(serde_json::from_value::<crate::config::QuickModelConfig>(invalid).is_err());
        let rates =
            cache_prices_for_model("anthropic", "cache71-unknown", &make(Some(6.0)), None, 4.0);
        assert_eq!(
            rates.write_1h,
            Some(12.0),
            "matching alias's own one-hour ratio uses its base, not its five-minute tier"
        );

        let usage = crate::event::UsageDelta {
            input_tokens: 8,
            output_tokens: 5,
            cached_input_tokens: 4,
            cache_creation_input_tokens: 10,
            cache_creation: Some(rig::completion::CacheCreationUsage {
                ephemeral_5m_input_tokens: 3,
                ephemeral_1h_input_tokens: 7,
            }),
            ..Default::default()
        };
        let cfg = make(Some(6.0));
        let rates = cache_prices_for_model("anthropic", "cache71-unknown", &cfg, Some("long"), 2.0);
        let mut session = crate::session::Session::new("anthropic", "cache71-unknown", 100_000, "");
        session.set_input_output_prices(Some((2.0, 10.0)));
        session.set_cache_prices(rates);
        let mut restored: crate::session::Session =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        assert_eq!(restored.cache_prices().write_1h, Some(6.0));
        restored.charge_usage_delta(usage, true);
        assert_eq!(restored.total_cache_creation, usage.cache_creation);
        let snapshot = crate::spend::PriceSnapshot::from_session(&restored, &cfg);
        assert_eq!(snapshot.cost(usage), Some(restored.total_cost));
        assert_eq!(
            crate::print::HeadlessPricing::from_session(&restored, &cfg).cost(usage.into()),
            restored.total_cost
        );
        assert!((restored.total_cost - 0.000136).abs() < 1e-12);
        let mut legacy = session;
        legacy.total_cache_creation_input_tokens = 1;
        legacy.charge_usage_delta(usage, true);
        assert_eq!(
            legacy.total_cache_creation, None,
            "positive legacy writes do not acquire a fabricated TTL breakdown"
        );
        let mut cfg = cfg;
        cfg.cache_ttl = Some(crate::config::PromptCacheTtl::OneHour);
        let rates = cache_prices_for_model("anthropic", "cache71-unknown", &cfg, Some("long"), 2.0);
        let mut unpriced =
            crate::session::Session::new("anthropic", "cache71-unknown", 100_000, "");
        unpriced.set_input_output_prices(Some((2.0, 10.0)));
        unpriced.set_cache_prices(rates);
        let mut missing = usage;
        missing.cache_creation = None;
        unpriced.charge_usage_delta(missing, true);
        assert_eq!(
            unpriced.total_cost, 0.0,
            "missing required tiers add no fabricated five-minute dollars"
        );
        assert!(
            crate::spend::PriceSnapshot::from_session(&unpriced, &cfg)
                .cost(missing)
                .is_none()
        );
        assert_eq!(
            crate::print::HeadlessPricing::from_session(&unpriced, &cfg).cost(missing.into()),
            0.0
        );
        #[cfg(feature = "goal")]
        {
            let resolved = crate::extras::goal::ResolvedJudge {
                label: "long".into(),
                provider: "anthropic".into(),
                model: "cache71-unknown".into(),
                same_provider_as_session: true,
                same_as_session: false,
            };
            let call = crate::extras::goal::judge::JudgeCall {
                outcome: crate::extras::goal::gate::JudgeOutcome::Unavailable {
                    reason: "fixture".into(),
                },
                tokens: 27,
                usage: missing,
            };
            let charge = call
                .charge(&resolved, &cfg, Some((2.0, 10.0)), rates)
                .unwrap();
            assert!(
                !unpriced.charge_judge_call(&charge),
                "missing required judge tiers remain unpriced"
            );
            assert_eq!(unpriced.unpriced_judge_tokens, 27);
            assert_eq!(unpriced.total_cost, 0.0);
        }
    }

    #[test]
    fn cache71_raw_free_base_keeps_matching_paid_cache_tiers() {
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "quick_models": {"cached": {"provider": "anthropic", "model": "cache71-free-base",
                "input_token_cost": 0.0, "output_token_cost": 0.0,
                "cache_read_token_cost": 1.0, "cache_write_token_cost": 2.0,
                "cache_write_1h_token_cost": 3.0}}
        }))
        .unwrap();
        let usage = crate::event::UsageDelta {
            cached_input_tokens: 5,
            cache_creation_input_tokens: 10,
            cache_creation: Some(rig::completion::CacheCreationUsage {
                ephemeral_5m_input_tokens: 5,
                ephemeral_1h_input_tokens: 5,
            }),
            ..Default::default()
        };
        for alias in [Some("cached"), None] {
            let rates = cache_prices_for_model("anthropic", "cache71-free-base", &cfg, alias, 0.0);
            assert_eq!(rates.read, Some(1.0));
            assert_eq!(rates.write, Some(2.0));
            assert_eq!(rates.write_1h, Some(3.0));
            let snapshot = crate::spend::PriceSnapshot::capture(Some((0.0, 0.0)), rates, true);
            assert_eq!(snapshot.cost(usage), Some(0.000030));
            assert!(
                snapshot.cost(usage).unwrap() > 0.0,
                "paid cache tiers remain billable"
            );
        }
        // There is no proportional conversion from a free configured base to a
        // different paid selected base; preserve the existing ratio fallback.
        let changed = cache_prices_for_model("anthropic", "cache71-free-base", &cfg, None, 4.0);
        assert_eq!(changed.read, None);
        assert_eq!(changed.write, None);
        assert_eq!(changed.write_1h, None);
    }

    #[test]
    fn published_fable_opus_and_sonnet_cache_rates_price_native_usage() {
        // models.dev snapshot and Anthropic pricing verified 2026-10-12.
        for (model, input, output, expected_read, expected_write) in [
            ("claude-fable-5-1", 10.0, 50.0, 0.25, 12.5),
            ("claude-opus-5-5", 4.0, 20.0, 0.20, 5.0),
            ("claude-sonnet-5-5", 2.0, 10.0, 0.10, 2.5),
        ] {
            let rates = cache_prices_for_model(
                "anthropic",
                model,
                &crate::config::Config::default(),
                None,
                input,
            );
            let multipliers = rates.multipliers(input);
            assert_eq!(
                estimate_cost(
                    billable_input_tokens_with_multipliers(true, 0, 1_000_000, 0, multipliers),
                    0,
                    input,
                    output
                ),
                expected_read,
                "{model}"
            );
            assert_eq!(
                estimate_cost(
                    billable_input_tokens_with_multipliers(true, 0, 0, 1_000_000, multipliers),
                    0,
                    input,
                    output
                ),
                expected_write,
                "{model}"
            );
            // The same model on a non-native route already includes its
            // cached subset in input_tokens; cache tiers cannot be added again.
            assert_eq!(
                billable_input_tokens_with_multipliers(
                    false,
                    123,
                    1_000_000,
                    1_000_000,
                    multipliers
                ),
                123
            );
        }
    }

    #[test]
    fn zero_base_explicit_free_cache_tiers_normalize_to_free_budget_units() {
        assert_eq!(
            CachePrices {
                read: Some(0.0),
                write: Some(0.0),
                write_1h: None,
                split_required: false,
            }
            .multipliers(0.0),
            CacheMultipliers {
                read: 0.0,
                write: 0.0,
                write_1h: 2.0,
            }
        );
        assert_eq!(
            CachePrices {
                read: Some(1.0),
                write: None,
                write_1h: None,
                split_required: false,
            }
            .multipliers(0.0),
            CacheMultipliers::default()
        );
        let one_cached_token = crate::event::UsageDelta {
            cached_input_tokens: 1,
            ..Default::default()
        };
        assert_eq!(
            CachePrices {
                read: Some(1.0),
                write: None,
                write_1h: None,
                split_required: false,
            }
            .estimate_cost(true, one_cached_token, 0.0, 0.0),
            0.000001
        );
        assert_eq!(
            CachePrices {
                read: Some(0.25),
                write: Some(12.5),
                write_1h: None,
                split_required: false,
            }
            .estimate_cost(true, one_cached_token, 10.0, 50.0),
            0.0,
            "positive-base nearest-token rounding remains unchanged"
        );
    }

    #[test]
    fn unknown_missing_and_invalid_cache_rates_keep_independent_fallbacks() {
        let unknown = cache_prices_for_model(
            "anthropic",
            "unknown",
            &crate::config::Config::default(),
            None,
            10.0,
        );
        assert_eq!(unknown.multipliers(10.0), CacheMultipliers::default());
        assert_eq!(
            estimate_cost(
                billable_input_tokens_with_multipliers(
                    true,
                    0,
                    1_000_000,
                    0,
                    unknown.multipliers(10.0)
                ),
                0,
                10.0,
                50.0
            ),
            1.0
        );
        for invalid in [f64::NAN, f64::INFINITY, -1.0] {
            let rates = CachePrices {
                read: Some(invalid),
                write: Some(0.0),
                write_1h: None,
                split_required: false,
            };
            assert_eq!(
                rates.multipliers(10.0),
                CacheMultipliers {
                    read: 0.10,
                    write: 0.0,
                    write_1h: 2.0,
                }
            );
            assert_eq!(
                CachePrices {
                    read: Some(0.0),
                    write: Some(invalid),
                    write_1h: None,
                    split_required: false,
                }
                .multipliers(10.0),
                CacheMultipliers {
                    read: 0.0,
                    write: 1.25,
                    write_1h: 2.0,
                }
            );
            assert_eq!(
                rates.multipliers(invalid),
                CacheMultipliers {
                    read: 0.10,
                    write: 0.0,
                    write_1h: 2.0,
                }
            );
            assert_eq!(
                CachePrices {
                    read: Some(1.0),
                    write: None,
                    write_1h: None,
                    split_required: false,
                }
                .multipliers(invalid),
                CacheMultipliers::default(),
                "positive and missing tiers still fall back when the base is invalid"
            );
        }
        assert_eq!(
            CachePrices {
                read: Some(1.0),
                write: Some(2.0),
                write_1h: None,
                split_required: false,
            }
            .multipliers(0.0),
            CacheMultipliers::default()
        );
    }

    #[test]
    fn selected_alias_overrides_cache_tiers_and_absent_tiers_inherit_model_ratios() {
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "quick_models": {
                "operator": {"provider":"anthropic", "model":"claude-opus-5-5", "input_token_cost":8.0, "output_token_cost":40.0, "cache_read_token_cost":0.6},
                "gateway": {"provider":"private-gateway", "model":"private-model", "input_token_cost":8.0, "cache_read_token_cost":2.0, "cache_write_token_cost":0.0}
            }
        })).unwrap();
        let selected =
            cache_prices_for_model("anthropic", "claude-opus-5-5", &cfg, Some("operator"), 8.0);
        assert_eq!(
            selected,
            CachePrices {
                read: Some(0.6),
                write: Some(10.0),
                write_1h: None,
                split_required: false,
            }
        );
        let raw = cache_prices_for_model("anthropic", "claude-opus-5-5", &cfg, None, 4.0);
        assert_eq!(
            raw,
            CachePrices {
                read: Some(0.2),
                write: Some(5.0),
                write_1h: None,
                split_required: false,
            }
        );
        let gateway = cache_prices_for_model(
            "private-gateway",
            "private-model",
            &cfg,
            Some("gateway"),
            8.0,
        );
        assert_eq!(
            gateway.multipliers(8.0),
            CacheMultipliers {
                read: 0.25,
                write: 0.0,
                write_1h: 2.0,
            }
        );
        let gateway_config = &cfg.quick_models.as_ref().unwrap()["gateway"];
        assert_eq!(gateway_config.resolved_prices(), None);
        assert_eq!(gateway_config.resolved_input_price(), Some(8.0));
        assert_eq!(
            cache_prices_for_model("private-gateway", "private-model", &cfg, None, 4.0),
            CachePrices {
                read: Some(1.0),
                write: Some(0.0),
                write_1h: None,
                split_required: false,
            },
            "a known input/cache ratio does not fabricate an omitted output rate"
        );
        // A mismatched alias cannot lend its explicit rates to another model.
        assert_eq!(
            cache_prices_for_model(
                "anthropic",
                "claude-fable-5-1",
                &cfg,
                Some("operator"),
                10.0
            )
            .read,
            Some(0.25)
        );
    }

    /// mini-agent-9osxv: a `custom_providers.<name>.model_prices` entry
    /// prices cache tiers with no `quick_models` alias involved, and a
    /// selected alias (when one does exist for this exact provider/model)
    /// still wins.
    #[test]
    fn custom_provider_model_prices_price_cache_tiers_without_a_quick_model_alias() {
        let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "custom_providers": { "litellm-gw": {
                "provider_type": "openai",
                "base_url": "http://127.0.0.1:1/v1",
                "model_prices": {
                    "bedrock.anthropic.claude-sonnet-5-5": {
                        "input_token_cost": 3.0,
                        "output_token_cost": 15.0,
                        "cache_read_token_cost": 0.3,
                        "cache_write_token_cost": 3.75,
                        "cache_write_1h_token_cost": 6.0
                    }
                }
            } }
        }))
        .unwrap();
        let rates = cache_prices_for_model(
            "litellm-gw",
            "bedrock.anthropic.claude-sonnet-5-5",
            &cfg,
            None,
            3.0,
        );
        assert_eq!(
            rates,
            CachePrices {
                read: Some(0.3),
                write: Some(3.75),
                write_1h: Some(6.0),
                split_required: false,
            }
        );

        // An invalid (negative) price in the table is rejected at config
        // load, not silently accepted.
        let invalid = serde_json::json!({
            "provider_type": "openai",
            "base_url": "http://127.0.0.1:1/v1",
            "model_prices": { "m": { "input_token_cost": -1.0 } }
        });
        assert!(serde_json::from_value::<crate::config::CustomProviderConfig>(invalid).is_err());

        // An unrecognized key in a model_prices entry is rejected rather
        // than silently ignored.
        let unknown_key = serde_json::json!({
            "provider_type": "openai",
            "base_url": "http://127.0.0.1:1/v1",
            "model_prices": { "m": { "typo_token_cost": 1.0 } }
        });
        assert!(
            serde_json::from_value::<crate::config::CustomProviderConfig>(unknown_key).is_err()
        );
    }
}

#[cfg(test)]
mod long_context_tests {
    use super::LongContextPrices;

    fn prompt(input_tokens: u64, output_tokens: u64) -> crate::event::UsageDelta {
        crate::event::UsageDelta {
            input_tokens,
            output_tokens,
            ..Default::default()
        }
    }

    #[test]
    fn long_context_premium_prices_large_prompts_per_request() {
        let tier =
            LongContextPrices::for_model("gemini", "gemini-3.1-pro-preview", Some((2.0, 12.0)))
                .expect("catalog tier for Gemini 3.1 Pro");
        assert_eq!(tier.threshold, 200_000);
        let base = crate::spend::PriceSnapshot::capture(
            Some((2.0, 12.0)),
            super::CachePrices::default(),
            false,
        );
        // 300k-token prompt above the 200k threshold: premium rates.
        let large = prompt(300_000, 1_000);
        let premium = base.with_long_context(tier, large).cost(large).unwrap();
        assert!(
            (premium - (0.3 * 4.0 + 0.001 * 18.0)).abs() < 1e-9,
            "{premium}"
        );
        assert!(premium > base.cost(large).unwrap());
        // At or below the threshold the base rates apply.
        let small = prompt(200_000, 1_000);
        assert_eq!(
            base.with_long_context(tier, small).cost(small),
            base.cost(small)
        );
        // A custom configured price is never replaced by catalog premiums.
        assert!(
            LongContextPrices::for_model("gemini", "gemini-3.1-pro-preview", Some((9.0, 12.0)))
                .is_none()
        );
        assert!(LongContextPrices::for_model("gemini", "gemini-3.1-pro-preview", None).is_none());
        assert!(
            LongContextPrices::for_model("anthropic", "claude-fable-5", Some((10.0, 50.0)))
                .is_none()
        );
    }

    #[test]
    fn native_prompt_size_counts_cached_and_cache_write_input() {
        let usage = crate::event::UsageDelta {
            input_tokens: 10,
            cached_input_tokens: 150_000,
            cache_creation_input_tokens: 60_000,
            ..Default::default()
        };
        assert_eq!(LongContextPrices::prompt_tokens(true, usage), 210_010);
        assert_eq!(LongContextPrices::prompt_tokens(false, usage), 10);
        let tier = LongContextPrices {
            threshold: 200_000,
            input_price: 6.0,
            output_price: 22.5,
            cache_read_price: None,
        };
        let (input, output, cache) = tier.reprice(
            3.0,
            super::CachePrices {
                read: Some(0.3),
                write: Some(3.75),
                write_1h: Some(6.0),
                split_required: false,
            },
        );
        assert_eq!((input, output), (6.0, 22.5));
        assert_eq!(cache.read, Some(0.6));
        assert_eq!(cache.write, Some(7.5));
        assert_eq!(cache.write_1h, Some(12.0));
    }

    #[test]
    fn session_cost_and_cost_report_label_the_premium() {
        let mut session =
            crate::session::Session::new("gemini", "gemini-3.1-pro-preview", 1_048_576, "");
        session.input_token_cost = 2.0;
        session.output_token_cost = 12.0;
        session.charge_usage_delta(prompt(300_000, 0), false);
        assert!(
            (session.total_cost - 1.2).abs() < 1e-9,
            "{}",
            session.total_cost
        );
        let tier =
            LongContextPrices::for_model("gemini", "gemini-3.1-pro-preview", Some((2.0, 12.0)))
                .unwrap();
        let label = crate::spend::long_context_label(&tier);
        assert!(
            label.contains("over 200000 tokens") && label.contains("$4/M input"),
            "{label}"
        );
    }

    #[test]
    fn session_keeps_custom_output_price_above_long_context_threshold() {
        let mut session =
            crate::session::Session::new("gemini", "gemini-3.1-pro-preview", 1_048_576, "");
        session.input_token_cost = 2.0;
        session.output_token_cost = 25.0;
        session.charge_usage_delta(prompt(300_000, 1_000), false);
        let expected = 0.3 * 2.0 + 0.001 * 25.0;
        assert!((session.total_cost - expected).abs() < 1e-9);
    }
}
