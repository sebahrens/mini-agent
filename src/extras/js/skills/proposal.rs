//! Bounded proposal validation and durable queue handoff.
//!
//! The QuickJS thread performs only shape validation, canonical identity
//! construction, and a bounded request/response exchange. SQLite, verification,
//! embeddings, held-out data, and lifecycle transitions remain on worker threads.

use rquickjs::{Array, Object, String as JsString};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::admission::AdmissionWake;
use super::store::{EnqueueResult, ProposalRecord, SkillStore, StoreError, current_timestamp};
use super::{
    CapabilityManifest, CapabilityScope, CapabilityTier, HttpMethod, IdentityError, SkillArtifact,
    SkillExport,
};
use crate::extras::js::protocol::{ProposalStatus, SkillProposalDraft, SkillProposalScope};
use crate::extras::js::types::{EffectServiceError, PermCancellation};

pub(crate) const MAX_SOURCE_BYTES: usize = 32 * 1024;
pub(crate) const MAX_DESCRIPTION_BYTES: usize = 1024;
pub(crate) const MAX_EXPORTS: usize = 32;
pub(crate) const MAX_EXPORT_NAME_BYTES: usize = 128;
pub(crate) const MAX_SIGNATURE_BYTES: usize = 512;
pub(crate) const MAX_TESTS: usize = 20;
pub(crate) const MAX_TEST_BYTES: usize = 4 * 1024;
pub(crate) const MAX_TAGS: usize = 32;
pub(crate) const MAX_TAG_BYTES: usize = 64;
pub(crate) const MAX_CANONICAL_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const DEFAULT_SESSION_ATTEMPTS: usize = 3;
const MAX_CAPABILITY_GRANTS: usize = 4;
const MAX_SCOPE_ENTRIES: usize = 32;
const MAX_FETCH_METHODS: usize = 2;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct JsExport {
    pub name: String,
    pub signature: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct JsCapability {
    pub tier: String,
    pub grants: Vec<JsCapabilityScope>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum JsCapabilityScope {
    ReadFile {
        workspace_prefixes: Vec<String>,
    },
    WriteFile {
        workspace_prefixes: Vec<String>,
    },
    Fetch {
        origins: Vec<String>,
        methods: Vec<String>,
    },
    Spawn {
        programs: Vec<String>,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct JsProposal {
    pub source: String,
    pub description: String,
    pub exports: Vec<JsExport>,
    pub tests: Vec<String>,
    pub capability: JsCapability,
    pub tags: Vec<String>,
    pub predecessor_id: Option<String>,
}

impl fmt::Debug for JsProposal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JsProposal")
            .field("source", &"<redacted>")
            .field("source_len", &self.source.len())
            .field("description_len", &self.description.len())
            .field("exports", &self.exports.len())
            .field("tests", &"<redacted>")
            .field("test_count", &self.tests.len())
            .field("capability_tier", &self.capability.tier)
            .field("tag_count", &self.tags.len())
            .field("predecessor_id", &self.predecessor_id)
            .finish()
    }
}

impl JsProposal {
    pub(crate) fn from_object(object: &Object<'_>) -> Result<Self, ProposalError> {
        reject_unknown_keys(
            object,
            &[
                "source",
                "description",
                "exports",
                "tests",
                "capability",
                "tags",
                "predecessor_id",
            ],
            "proposal",
        )?;
        let exports = required_array(object, "exports", 1, MAX_EXPORTS)?
            .iter::<Object<'_>>()
            .map(|export| {
                let export = export.map_err(|_| ProposalError::InvalidField {
                    field: "exports",
                    reason: "must be an array of objects",
                })?;
                reject_unknown_keys(&export, &["name", "signature"], "export")?;
                Ok(JsExport {
                    name: required_string(&export, "name", MAX_EXPORT_NAME_BYTES)?,
                    signature: required_string(&export, "signature", MAX_SIGNATURE_BYTES)?,
                })
            })
            .collect::<Result<Vec<_>, ProposalError>>()?;
        let capability =
            object
                .get::<_, Object<'_>>("capability")
                .map_err(|_| ProposalError::InvalidField {
                    field: "capability",
                    reason: "must be an object",
                })?;
        reject_unknown_keys(&capability, &["tier", "grants"], "capability")?;

        let proposal = Self {
            source: required_string(object, "source", MAX_SOURCE_BYTES)?,
            description: required_string(object, "description", MAX_DESCRIPTION_BYTES)?,
            exports,
            tests: required_string_array(object, "tests", 1, MAX_TESTS, MAX_TEST_BYTES)?,
            capability: JsCapability {
                tier: required_string(&capability, "tier", MAX_TAG_BYTES)?,
                grants: required_array(&capability, "grants", 0, MAX_CAPABILITY_GRANTS)?
                    .iter::<Object<'_>>()
                    .map(|scope| {
                        let scope = scope.map_err(|_| ProposalError::InvalidField {
                            field: "capability.grants",
                            reason: "must be an array of objects",
                        })?;
                        parse_capability_scope(&scope)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            },
            tags: optional_string_array(object, "tags", MAX_TAGS, MAX_TAG_BYTES)?,
            predecessor_id: object
                .get::<_, Option<JsString<'_>>>("predecessor_id")
                .map_err(|_| ProposalError::InvalidField {
                    field: "predecessor_id",
                    reason: "must be a string",
                })?
                .map(|value| js_string(value, "predecessor_id", 64))
                .transpose()?,
        };
        proposal.validate_bounded_shape()?;
        Ok(proposal)
    }

    pub(crate) fn validate_and_canonicalize(self) -> Result<SkillArtifact, ProposalError> {
        self.validate_bounded_shape()?;
        let exports = self
            .exports
            .into_iter()
            .map(|export| SkillExport {
                name: export.name,
                signature: export.signature,
            })
            .collect();

        let tier = CapabilityTier::from_token(&self.capability.tier)
            .ok_or_else(|| ProposalError::InvalidCapability("unknown or forbidden tier".into()))?;
        let grants = self
            .capability
            .grants
            .into_iter()
            .map(|scope| match scope {
                JsCapabilityScope::ReadFile { workspace_prefixes } => {
                    Ok(CapabilityScope::ReadFile { workspace_prefixes })
                }
                JsCapabilityScope::WriteFile { workspace_prefixes } => {
                    Ok(CapabilityScope::WriteFile { workspace_prefixes })
                }
                JsCapabilityScope::Fetch { origins, methods } => {
                    let methods = methods
                        .into_iter()
                        .map(|method| match method.as_str() {
                            "GET" => Ok(HttpMethod::Get),
                            "POST" => Ok(HttpMethod::Post),
                            _ => Err(ProposalError::InvalidCapability(format!(
                                "unknown or non-canonical HTTP method {method}"
                            ))),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(CapabilityScope::Fetch { origins, methods })
                }
                JsCapabilityScope::Spawn { programs } => Ok(CapabilityScope::Spawn { programs }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let capability = CapabilityManifest::new(tier, grants)
            .map_err(|error| ProposalError::InvalidCapability(error.to_string()))?;
        SkillArtifact::new(
            self.source,
            self.description,
            self.tags,
            exports,
            self.tests,
            capability,
        )
        .map_err(ProposalError::Identity)
    }

    fn validate_bounded_shape(&self) -> Result<(), ProposalError> {
        validate_text("source", &self.source, MAX_SOURCE_BYTES, true)?;
        validate_text(
            "description",
            &self.description,
            MAX_DESCRIPTION_BYTES,
            true,
        )?;
        validate_entry_count("exports", self.exports.len(), 1, MAX_EXPORTS)?;
        validate_entry_count("tests", self.tests.len(), 1, MAX_TESTS)?;
        validate_entry_count("tags", self.tags.len(), 0, MAX_TAGS)?;
        validate_text(
            "capability.tier",
            &self.capability.tier,
            MAX_TAG_BYTES,
            true,
        )?;
        validate_entry_count(
            "capability.grants",
            self.capability.grants.len(),
            0,
            MAX_CAPABILITY_GRANTS,
        )?;

        let mut aggregate = self.source.len().saturating_add(self.description.len());
        for export in &self.exports {
            validate_export_name(&export.name)?;
            validate_text(
                "exports.signature",
                &export.signature,
                MAX_SIGNATURE_BYTES,
                true,
            )?;
            aggregate = aggregate
                .saturating_add(export.name.len())
                .saturating_add(export.signature.len());
        }
        for test in &self.tests {
            validate_text("tests", test, MAX_TEST_BYTES, true)?;
            aggregate = aggregate.saturating_add(test.len());
        }
        for tag in &self.tags {
            validate_text("tags", tag, MAX_TAG_BYTES, false)?;
            aggregate = aggregate.saturating_add(tag.len());
        }
        for grant in &self.capability.grants {
            validate_capability_scope(grant)?;
            aggregate = aggregate.saturating_add(scope_payload_bytes(grant));
        }
        if aggregate > MAX_CANONICAL_INPUT_BYTES {
            return Err(ProposalError::PayloadTooLarge);
        }
        if let Some(predecessor_id) = self.predecessor_id.as_deref() {
            validate_id(predecessor_id)?;
        }
        Ok(())
    }
}

impl From<JsProposal> for SkillProposalDraft {
    fn from(proposal: JsProposal) -> Self {
        Self {
            source: proposal.source,
            description: proposal.description,
            exports: proposal
                .exports
                .into_iter()
                .map(|export| crate::extras::js::protocol::SkillProposalExport {
                    name: export.name,
                    signature: export.signature,
                })
                .collect(),
            tests: proposal.tests,
            capability: crate::extras::js::protocol::SkillProposalCapability {
                tier: proposal.capability.tier,
                grants: proposal
                    .capability
                    .grants
                    .into_iter()
                    .map(|scope| match scope {
                        JsCapabilityScope::ReadFile { workspace_prefixes } => {
                            SkillProposalScope::ReadFile { workspace_prefixes }
                        }
                        JsCapabilityScope::WriteFile { workspace_prefixes } => {
                            SkillProposalScope::WriteFile { workspace_prefixes }
                        }
                        JsCapabilityScope::Fetch { origins, methods } => {
                            SkillProposalScope::Fetch { origins, methods }
                        }
                        JsCapabilityScope::Spawn { programs } => {
                            SkillProposalScope::Spawn { programs }
                        }
                    })
                    .collect(),
            },
            tags: proposal.tags,
            predecessor_id: proposal.predecessor_id,
        }
    }
}

impl TryFrom<SkillProposalDraft> for JsProposal {
    type Error = ProposalError;

    fn try_from(draft: SkillProposalDraft) -> Result<Self, Self::Error> {
        let proposal = Self {
            source: draft.source,
            description: draft.description,
            exports: draft
                .exports
                .into_iter()
                .map(|export| JsExport {
                    name: export.name,
                    signature: export.signature,
                })
                .collect(),
            tests: draft.tests,
            capability: JsCapability {
                tier: draft.capability.tier,
                grants: draft
                    .capability
                    .grants
                    .into_iter()
                    .map(|scope| match scope {
                        SkillProposalScope::ReadFile { workspace_prefixes } => {
                            JsCapabilityScope::ReadFile { workspace_prefixes }
                        }
                        SkillProposalScope::WriteFile { workspace_prefixes } => {
                            JsCapabilityScope::WriteFile { workspace_prefixes }
                        }
                        SkillProposalScope::Fetch { origins, methods } => {
                            JsCapabilityScope::Fetch { origins, methods }
                        }
                        SkillProposalScope::Spawn { programs } => {
                            JsCapabilityScope::Spawn { programs }
                        }
                    })
                    .collect(),
            },
            tags: draft.tags,
            predecessor_id: draft.predecessor_id,
        };
        proposal.validate_bounded_shape()?;
        Ok(proposal)
    }
}

fn validate_capability_scope(scope: &JsCapabilityScope) -> Result<(), ProposalError> {
    match scope {
        JsCapabilityScope::ReadFile { workspace_prefixes }
        | JsCapabilityScope::WriteFile { workspace_prefixes } => validate_string_entries(
            "workspace_prefixes",
            workspace_prefixes,
            1,
            MAX_SCOPE_ENTRIES,
            MAX_DESCRIPTION_BYTES,
        ),
        JsCapabilityScope::Fetch { origins, methods } => {
            validate_string_entries(
                "origins",
                origins,
                1,
                MAX_SCOPE_ENTRIES,
                MAX_DESCRIPTION_BYTES,
            )?;
            validate_string_entries("methods", methods, 1, MAX_FETCH_METHODS, MAX_TAG_BYTES)
        }
        JsCapabilityScope::Spawn { programs } => {
            validate_string_entries("programs", programs, 1, MAX_SCOPE_ENTRIES, MAX_TAG_BYTES)
        }
    }
}

fn scope_payload_bytes(scope: &JsCapabilityScope) -> usize {
    match scope {
        JsCapabilityScope::ReadFile { workspace_prefixes }
        | JsCapabilityScope::WriteFile { workspace_prefixes } => {
            workspace_prefixes.iter().map(String::len).sum()
        }
        JsCapabilityScope::Fetch { origins, methods } => {
            origins.iter().chain(methods).map(String::len).sum()
        }
        JsCapabilityScope::Spawn { programs } => programs.iter().map(String::len).sum(),
    }
}

fn validate_string_entries(
    field: &'static str,
    values: &[String],
    min_items: usize,
    max_items: usize,
    max_bytes: usize,
) -> Result<(), ProposalError> {
    validate_entry_count(field, values.len(), min_items, max_items)?;
    for value in values {
        validate_text(field, value, max_bytes, false)?;
    }
    Ok(())
}

fn validate_entry_count(
    field: &'static str,
    actual: usize,
    min_items: usize,
    max_items: usize,
) -> Result<(), ProposalError> {
    if actual < min_items || actual > max_items {
        return Err(ProposalError::InvalidField {
            field,
            reason: "contains an invalid number of entries",
        });
    }
    Ok(())
}

fn parse_capability_scope(object: &Object<'_>) -> Result<JsCapabilityScope, ProposalError> {
    let kind = required_string(object, "kind", MAX_TAG_BYTES)?;
    match kind.as_str() {
        "read_file" => {
            reject_unknown_keys(object, &["kind", "workspace_prefixes"], "capability grant")?;
            let scope = JsCapabilityScope::ReadFile {
                workspace_prefixes: required_string_array(
                    object,
                    "workspace_prefixes",
                    1,
                    MAX_SCOPE_ENTRIES,
                    MAX_DESCRIPTION_BYTES,
                )?,
            };
            validate_capability_scope(&scope)?;
            Ok(scope)
        }
        "write_file" => {
            reject_unknown_keys(object, &["kind", "workspace_prefixes"], "capability grant")?;
            let scope = JsCapabilityScope::WriteFile {
                workspace_prefixes: required_string_array(
                    object,
                    "workspace_prefixes",
                    1,
                    MAX_SCOPE_ENTRIES,
                    MAX_DESCRIPTION_BYTES,
                )?,
            };
            validate_capability_scope(&scope)?;
            Ok(scope)
        }
        "fetch" => {
            reject_unknown_keys(object, &["kind", "origins", "methods"], "capability grant")?;
            let scope = JsCapabilityScope::Fetch {
                origins: required_string_array(
                    object,
                    "origins",
                    1,
                    MAX_SCOPE_ENTRIES,
                    MAX_DESCRIPTION_BYTES,
                )?,
                methods: required_string_array(
                    object,
                    "methods",
                    1,
                    MAX_FETCH_METHODS,
                    MAX_TAG_BYTES,
                )?,
            };
            validate_capability_scope(&scope)?;
            Ok(scope)
        }
        "spawn" => {
            reject_unknown_keys(object, &["kind", "programs"], "capability grant")?;
            let scope = JsCapabilityScope::Spawn {
                programs: required_string_array(
                    object,
                    "programs",
                    1,
                    MAX_SCOPE_ENTRIES,
                    MAX_TAG_BYTES,
                )?,
            };
            validate_capability_scope(&scope)?;
            Ok(scope)
        }
        _ => Err(ProposalError::InvalidCapability(format!(
            "unknown or forbidden capability grant {kind}"
        ))),
    }
}

fn required_string(
    object: &Object<'_>,
    key: &'static str,
    max_bytes: usize,
) -> Result<String, ProposalError> {
    let value = object
        .get::<_, JsString<'_>>(key)
        .map_err(|_| ProposalError::InvalidField {
            field: key,
            reason: "must be a string",
        })?;
    js_string(value, key, max_bytes)
}

fn js_string(
    value: JsString<'_>,
    field: &'static str,
    max_bytes: usize,
) -> Result<String, ProposalError> {
    let value = value
        .to_cstring()
        .and_then(|value| value.validate())
        .map_err(|_| ProposalError::InvalidField {
            field,
            reason: "must be valid UTF-8",
        })?;
    if value.len() > max_bytes {
        return Err(ProposalError::InvalidField {
            field,
            reason: "exceeds its byte limit",
        });
    }
    Ok(value.as_str().to_string())
}

fn required_array<'js>(
    object: &Object<'js>,
    key: &'static str,
    min_items: usize,
    max_items: usize,
) -> Result<Array<'js>, ProposalError> {
    let array = object
        .get::<_, Array<'js>>(key)
        .map_err(|_| ProposalError::InvalidField {
            field: key,
            reason: "must be an array",
        })?;
    if array.len() < min_items || array.len() > max_items {
        return Err(ProposalError::InvalidField {
            field: key,
            reason: "contains an invalid number of entries",
        });
    }
    Ok(array)
}

fn required_string_array(
    object: &Object<'_>,
    key: &'static str,
    min_items: usize,
    max_items: usize,
    max_bytes: usize,
) -> Result<Vec<String>, ProposalError> {
    required_array(object, key, min_items, max_items)?
        .iter::<JsString<'_>>()
        .map(|value| {
            value
                .map_err(|_| ProposalError::InvalidField {
                    field: key,
                    reason: "must be an array of strings",
                })
                .and_then(|value| js_string(value, key, max_bytes))
        })
        .collect()
}

fn optional_string_array(
    object: &Object<'_>,
    key: &'static str,
    max_items: usize,
    max_bytes: usize,
) -> Result<Vec<String>, ProposalError> {
    let Some(array) =
        object
            .get::<_, Option<Array<'_>>>(key)
            .map_err(|_| ProposalError::InvalidField {
                field: key,
                reason: "must be an array of strings",
            })?
    else {
        return Ok(Vec::new());
    };
    if array.len() > max_items {
        return Err(ProposalError::InvalidField {
            field: key,
            reason: "contains too many entries",
        });
    }
    array
        .iter::<JsString<'_>>()
        .map(|value| {
            value
                .map_err(|_| ProposalError::InvalidField {
                    field: key,
                    reason: "must be an array of strings",
                })
                .and_then(|value| js_string(value, key, max_bytes))
        })
        .collect()
}

fn reject_unknown_keys(
    object: &Object<'_>,
    allowed: &[&str],
    field: &'static str,
) -> Result<(), ProposalError> {
    for key in object.keys::<String>() {
        let key = key.map_err(|_| ProposalError::InvalidField {
            field,
            reason: "contains an unreadable key",
        })?;
        if !allowed.contains(&key.as_str()) {
            return Err(ProposalError::UnknownField { field, key });
        }
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
    require_nonempty: bool,
) -> Result<(), ProposalError> {
    if (require_nonempty && value.trim().is_empty()) || value.len() > max_bytes {
        return Err(ProposalError::InvalidField {
            field,
            reason: "is empty or exceeds its byte limit",
        });
    }
    if value.contains('\0') {
        return Err(ProposalError::InvalidField {
            field,
            reason: "contains a NUL byte",
        });
    }
    Ok(())
}

fn validate_export_name(value: &str) -> Result<(), ProposalError> {
    validate_text("exports.name", value, MAX_EXPORT_NAME_BYTES, true)?;
    let mut chars = value.chars();
    let valid_start = chars
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic());
    if !valid_start || !chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
    {
        return Err(ProposalError::InvalidField {
            field: "exports.name",
            reason: "must be a simple JavaScript identifier",
        });
    }
    Ok(())
}

fn validate_id(value: &str) -> Result<(), ProposalError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ProposalError::InvalidField {
            field: "predecessor_id",
            reason: "must be 64 lowercase hexadecimal characters",
        });
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProposalError {
    #[error("invalid {field}: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error("unknown field {key} in {field}")]
    UnknownField { field: &'static str, key: String },
    #[error("invalid capability: {0}")]
    InvalidCapability(String),
    #[error("proposal payload exceeds the aggregate byte limit")]
    PayloadTooLarge,
    #[error("proposal attempt budget exhausted")]
    BudgetExhausted,
    #[error("proposal queue is full; retry later")]
    QueueFull,
    #[error("proposal queue is closed")]
    QueueClosed,
    #[error("proposal enqueue timed out")]
    QueueTimeout,
    #[error("durable proposal storage is temporarily unavailable; retry later")]
    StoreUnavailable,
    #[error("proposal storage worker could not start")]
    WorkerUnavailable,
    #[error("invalid canonical identity: {0}")]
    Identity(IdentityError),
}

#[derive(Clone)]
pub(crate) struct AttemptBudget {
    remaining: Arc<AtomicUsize>,
}

impl AttemptBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            remaining: Arc::new(AtomicUsize::new(limit)),
        }
    }

    pub(crate) fn consume(&self) -> Result<(), ProposalError> {
        self.remaining
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                remaining.checked_sub(1)
            })
            .map(|_| ())
            .map_err(|_| ProposalError::BudgetExhausted)
    }

    fn restore(&self) {
        self.remaining.fetch_add(1, Ordering::Release);
    }
}

/// The settled admission outcome of one proposal, as observed after the queue
/// acknowledgement the model already received.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettledProposal {
    pub(crate) proposal_id: String,
    pub(crate) skill_id: String,
    pub(crate) status: ProposalStatus,
    pub(crate) reason_code: Option<String>,
    /// Bounded, path-free explanation of a rejection (which test or rule
    /// failed), taken from the evaluation report. `None` when there is none.
    pub(crate) detail: Option<String>,
    pub(crate) report_id: Option<String>,
}

/// The longest rejection detail shown to the model.
const MAX_SETTLED_DETAIL_CHARS: usize = 200;

/// The most proposal ids one session tracks for settled-outcome reporting.
/// A session can spend at most `DEFAULT_SESSION_ATTEMPTS` attempts, so this
/// bound is never reached in practice; it exists so a caller-supplied budget
/// cannot grow the list without limit.
const MAX_OBSERVED_PROPOSALS: usize = 8;

enum ProposalCommand {
    Enqueue {
        artifact: SkillArtifact,
        predecessor_id: Option<String>,
        reply: mpsc::Sender<Result<EnqueueResult, ProposalError>>,
    },
    /// Read back the durable status of a proposal this session enqueued.
    /// Runs on the store worker thread; the JS thread never touches SQLite.
    Observe {
        proposal_id: String,
        reply: mpsc::Sender<Result<Option<SettledProposal>, ProposalError>>,
    },
}

#[derive(Clone)]
pub(crate) struct ProposalSender {
    sender: mpsc::SyncSender<ProposalCommand>,
    response_timeout: Duration,
}

#[derive(Clone)]
pub(crate) struct ProposalHost {
    pub sender: ProposalSender,
    pub budget: AttemptBudget,
    /// Proposal ids this session enqueued whose settled outcome has not been
    /// reported back yet. Shared with every clone so the session, not the
    /// individual service handle, owns the observation list.
    observed: Arc<Mutex<Vec<String>>>,
}

impl ProposalHost {
    pub(crate) fn new(sender: ProposalSender, budget: AttemptBudget) -> Self {
        Self {
            sender,
            budget,
            observed: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn observe_enqueued(&self, proposal_id: &str) {
        let mut observed = self
            .observed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if observed.len() >= MAX_OBSERVED_PROPOSALS
            || observed.iter().any(|tracked| tracked == proposal_id)
        {
            return;
        }
        observed.push(proposal_id.to_string());
    }

    fn take_observed(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .observed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn restore_observed(&self, proposal_id: String) {
        let mut observed = self
            .observed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if observed.len() < MAX_OBSERVED_PROPOSALS {
            observed.push(proposal_id);
        }
    }
}

/// Parent-side proposal canonicalization and durable queue service. QuickJS
/// object parsing is intentionally kept outside this API.
#[derive(Clone)]
pub(crate) struct ProposalEffectService {
    host: ProposalHost,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProposalEffectResult {
    pub(crate) skill_id: String,
    pub(crate) proposal_id: String,
    pub(crate) status: ProposalStatus,
    pub(crate) report_id: Option<String>,
}

pub(crate) struct PreparedProposalEffect {
    artifact: SkillArtifact,
    predecessor_id: Option<String>,
}

impl ProposalEffectService {
    pub(crate) fn new(host: ProposalHost) -> Self {
        Self { host }
    }

    /// Cancellation observed before scheduling is exact. After handoff to the
    /// blocking pool, cancellation returns unknown outcome while its waiter drains.
    pub(crate) async fn execute_prepared_cancellable(
        &self,
        prepared: PreparedProposalEffect,
        cancellation: PermCancellation,
    ) -> Result<ProposalEffectResult, EffectServiceError> {
        if cancellation.is_cancelled() {
            return Err(EffectServiceError::Cancelled);
        }
        let service = self.clone();
        let execution = tokio::task::spawn_blocking(move || service.execute_prepared(prepared));
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(EffectServiceError::OutcomeUnknown),
            result = execution => result
                .map_err(|_| EffectServiceError::BackendFailure)?
                .map_err(proposal_service_error),
        }
    }

    pub(crate) fn authorize_reserved(
        &self,
        proposal: JsProposal,
    ) -> Result<PreparedProposalEffect, ProposalError> {
        let predecessor_id = proposal.predecessor_id.clone();
        let artifact = proposal.validate_and_canonicalize()?;
        Ok(PreparedProposalEffect {
            artifact,
            predecessor_id,
        })
    }

    /// Settled outcomes for proposals this session enqueued.
    ///
    /// `propose_skill` answers with a queue acknowledgement (`pending`), so
    /// without this the model could never learn whether its candidate reached
    /// `awaiting_approval`, was rejected, or was deferred. A proposal that is
    /// still queued stays tracked and is reported on a later call.
    pub(crate) fn settled_outcomes(&self) -> Vec<SettledProposal> {
        let mut settled = Vec::new();
        for proposal_id in self.host.take_observed() {
            match self.host.sender.observe(proposal_id.clone()) {
                Ok(Some(outcome)) => settled.push(outcome),
                // Still queued, or the store could not answer right now: keep
                // tracking it and report on a later call.
                Ok(None) | Err(_) => self.host.restore_observed(proposal_id),
            }
        }
        settled
    }

    pub(crate) fn execute_prepared(
        &self,
        prepared: PreparedProposalEffect,
    ) -> Result<ProposalEffectResult, ProposalError> {
        self.host.budget.consume()?;
        let result = match self
            .host
            .sender
            .enqueue(prepared.artifact, prepared.predecessor_id)
        {
            Ok(result) => result,
            Err(error) => {
                // A response timeout is outcome-unknown: the command may have
                // been durably accepted after the caller stopped waiting. All
                // other queue failures are definitive and spend no attempt.
                if !matches!(error, ProposalError::QueueTimeout) {
                    self.host.budget.restore();
                }
                return Err(error);
            }
        };
        self.host.observe_enqueued(&result.proposal_id);
        let status = match result.status {
            super::store::EnqueueStatus::Pending => ProposalStatus::Pending,
            super::store::EnqueueStatus::Deferred => ProposalStatus::Deferred,
            super::store::EnqueueStatus::Verified => ProposalStatus::Verified,
            super::store::EnqueueStatus::Rejected => ProposalStatus::Rejected,
            super::store::EnqueueStatus::AwaitingApproval => ProposalStatus::AwaitingApproval,
            super::store::EnqueueStatus::Approved => ProposalStatus::Approved,
        };
        Ok(ProposalEffectResult {
            skill_id: result.skill_id,
            proposal_id: result.proposal_id,
            status,
            report_id: result.report_id,
        })
    }
}

pub(crate) fn proposal_service_error(error: ProposalError) -> EffectServiceError {
    match error {
        ProposalError::InvalidField { .. }
        | ProposalError::UnknownField { .. }
        | ProposalError::InvalidCapability(_)
        | ProposalError::Identity(_) => EffectServiceError::InvalidTarget,
        ProposalError::PayloadTooLarge => EffectServiceError::BodyLimit,
        ProposalError::BudgetExhausted => EffectServiceError::PermissionDenied,
        ProposalError::QueueTimeout => EffectServiceError::TimedOut,
        ProposalError::QueueFull
        | ProposalError::QueueClosed
        | ProposalError::StoreUnavailable
        | ProposalError::WorkerUnavailable => EffectServiceError::BackendFailure,
    }
}

impl ProposalSender {
    pub(crate) fn enqueue(
        &self,
        artifact: SkillArtifact,
        predecessor_id: Option<String>,
    ) -> Result<EnqueueResult, ProposalError> {
        let (reply, response) = mpsc::channel();
        self.dispatch(ProposalCommand::Enqueue {
            artifact,
            predecessor_id,
            reply,
        })?;
        self.await_reply(&response)?
    }

    pub(crate) fn observe(
        &self,
        proposal_id: String,
    ) -> Result<Option<SettledProposal>, ProposalError> {
        let (reply, response) = mpsc::channel();
        self.dispatch(ProposalCommand::Observe { proposal_id, reply })?;
        self.await_reply(&response)?
    }

    fn dispatch(&self, command: ProposalCommand) -> Result<(), ProposalError> {
        self.sender.try_send(command).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => ProposalError::QueueFull,
            mpsc::TrySendError::Disconnected(_) => ProposalError::QueueClosed,
        })
    }

    fn await_reply<T>(
        &self,
        response: &mpsc::Receiver<Result<T, ProposalError>>,
    ) -> Result<Result<T, ProposalError>, ProposalError> {
        response
            .recv_timeout(self.response_timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => ProposalError::QueueTimeout,
                mpsc::RecvTimeoutError::Disconnected => ProposalError::QueueClosed,
            })
    }
}

pub(crate) struct ProposalReceiver {
    receiver: mpsc::Receiver<ProposalCommand>,
}

#[cfg(test)]
impl ProposalReceiver {
    pub(crate) fn is_empty(&self) -> bool {
        match self.receiver.try_recv() {
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => true,
            Ok(ProposalCommand::Enqueue { reply, .. }) => {
                let _ = reply.send(Err(ProposalError::QueueClosed));
                false
            }
            Ok(ProposalCommand::Observe { reply, .. }) => {
                let _ = reply.send(Err(ProposalError::QueueClosed));
                false
            }
        }
    }

    /// Answer the next command as a settled-outcome observation.
    pub(crate) fn respond_next_observation(
        &self,
        result: Result<Option<SettledProposal>, ProposalError>,
    ) {
        match self.receiver.recv().expect("proposal command") {
            ProposalCommand::Observe { reply, .. } => {
                let _ = reply.send(result);
            }
            ProposalCommand::Enqueue { reply, .. } => {
                let _ = reply.send(Err(ProposalError::QueueClosed));
            }
        }
    }

    pub(crate) fn respond_next(
        &self,
        respond: impl FnOnce(&SkillArtifact) -> Result<EnqueueResult, ProposalError>,
    ) {
        let command = self
            .receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("proposal command");
        match command {
            ProposalCommand::Enqueue {
                artifact, reply, ..
            } => {
                reply
                    .send(respond(&artifact))
                    .expect("proposal waiter must drain the response");
            }
            ProposalCommand::Observe { .. } => panic!("expected enqueue, received observation"),
        }
    }
}

pub(crate) struct ProposalWorker {
    sender: Option<ProposalSender>,
    join: Option<std::thread::JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl ProposalWorker {
    pub(crate) fn sender(&self) -> ProposalSender {
        self.sender
            .as_ref()
            .expect("proposal worker sender exists until drop")
            .clone()
    }
}

impl Drop for ProposalWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.sender.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub(crate) struct ProposalQueue;

impl ProposalQueue {
    pub(crate) fn bounded(
        capacity: usize,
        response_timeout: Duration,
    ) -> (ProposalSender, ProposalReceiver) {
        let (sender, receiver) = mpsc::sync_channel(capacity.max(1));
        (
            ProposalSender {
                sender,
                response_timeout,
            },
            ProposalReceiver { receiver },
        )
    }

    #[cfg(test)]
    pub(crate) fn start_store_worker(
        store: SkillStore,
        capacity: usize,
        response_timeout: Duration,
    ) -> Result<ProposalWorker, ProposalError> {
        Self::start_store_worker_with_wake(store, capacity, response_timeout, None)
    }

    /// As `start_store_worker`, additionally waking the admission worker after
    /// every enqueue that committed a row so evaluation starts without polling.
    pub(crate) fn start_store_worker_with_wake(
        mut store: SkillStore,
        capacity: usize,
        response_timeout: Duration,
        wake: Option<AdmissionWake>,
    ) -> Result<ProposalWorker, ProposalError> {
        let (sender, receiver) = Self::bounded(capacity, response_timeout);
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let join = std::thread::Builder::new()
            .name("skill-proposal-store".to_string())
            .spawn(move || {
                while !worker_shutdown.load(Ordering::Acquire) {
                    // Idle wait is a blocking receive; the timeout is only a
                    // bounded safety net for the shutdown flag when a stray
                    // sender clone outlives the worker. Dropping the worker's
                    // own sender disconnects the channel and ends the loop.
                    match receiver.receiver.recv_timeout(Duration::from_secs(1)) {
                        Ok(ProposalCommand::Enqueue {
                            artifact,
                            predecessor_id,
                            reply,
                        }) => {
                            let result = current_timestamp()
                                .map_err(|_| ProposalError::StoreUnavailable)
                                .and_then(|now| {
                                    store
                                        .enqueue_proposal(&artifact, predecessor_id.as_deref(), now)
                                        .map_err(map_store_error)
                                });
                            let enqueued = result.is_ok();
                            let _ = reply.send(result);
                            if enqueued && let Some(wake) = &wake {
                                wake.notify();
                            }
                        }
                        Ok(ProposalCommand::Observe { proposal_id, reply }) => {
                            let result = store
                                .get_proposal(&proposal_id)
                                .map_err(|_| ProposalError::StoreUnavailable)
                                .map(|record| {
                                    let detail = record
                                        .as_ref()
                                        .and_then(|record| record.report_id.as_deref())
                                        .and_then(|id| {
                                            store.get_evaluation_report(id).ok().flatten()
                                        })
                                        .and_then(|report| report_detail(&report.summary_json));
                                    record.and_then(settled_proposal).map(|mut settled| {
                                        settled.detail = detail;
                                        settled
                                    })
                                });
                            let _ = reply.send(result);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|_| ProposalError::WorkerUnavailable)?;
        Ok(ProposalWorker {
            sender: Some(sender),
            join: Some(join),
            shutdown,
        })
    }
}

/// Project a durable proposal row onto its settled admission outcome.
///
/// A queued row (`pending`/`evaluating`) has no outcome yet and returns `None`
/// so the caller keeps waiting.
fn settled_proposal(record: ProposalRecord) -> Option<SettledProposal> {
    let status = match record.status {
        super::store::ProposalStatus::Pending | super::store::ProposalStatus::Evaluating => {
            return None;
        }
        super::store::ProposalStatus::Deferred => ProposalStatus::Deferred,
        super::store::ProposalStatus::Verified => ProposalStatus::Verified,
        super::store::ProposalStatus::Rejected => ProposalStatus::Rejected,
        super::store::ProposalStatus::AwaitingApproval => ProposalStatus::AwaitingApproval,
        super::store::ProposalStatus::Approved => ProposalStatus::Approved,
    };
    Some(SettledProposal {
        proposal_id: record.proposal_id,
        skill_id: record.skill_id,
        status,
        reason_code: record.reason_code,
        detail: None,
        report_id: record.report_id,
    })
}

/// Extract the rejection `detail` from a report summary, bounded to
/// [`MAX_SETTLED_DETAIL_CHARS`] and restricted to printable ASCII so a stored
/// summary can never inject control characters or long text into a tool result.
fn report_detail(summary_json: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(summary_json).ok()?;
    let detail = value.get("detail")?.as_str()?;
    let bounded = detail
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(MAX_SETTLED_DETAIL_CHARS)
        .collect::<String>();
    (!bounded.is_empty()).then_some(bounded)
}

/// Map a durable-store failure onto the closed proposal error surface.
///
/// Classification is by error variant only. Matching on SQLite constraint text
/// silently reclassified every message the store rephrased, so the store now
/// raises `PredecessorIneligible` and `Collision` for the caller-attributable
/// cases. `Constraint` is kept alongside them because the idempotence
/// rebinding check is the only constraint `enqueue_proposal` can raise and is
/// likewise a caller-supplied predecessor problem.
fn map_store_error(error: StoreError) -> ProposalError {
    match error {
        StoreError::PredecessorIneligible(_)
        | StoreError::Collision(_)
        | StoreError::Constraint(_) => ProposalError::InvalidField {
            field: "predecessor_id",
            reason: "does not identify an eligible immutable predecessor",
        },
        _ => ProposalError::StoreUnavailable,
    }
}
