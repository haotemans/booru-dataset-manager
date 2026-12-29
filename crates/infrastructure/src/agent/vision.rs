//! External host scheduling hints and opt-in accounting, never inference or upload permission.
//! Keep session/lease IDs and changing media data out of the shared policy prefix.
use super::{contract::feedback, jobs::digest, POLICY};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

const SCHEMA: &str = "bdm-agent-v3/vision-1";

impl super::AgentService {
    /// Filter the already-safe view snapshot once more with current rules.
    /// A new grant can only remove another term, never recover old metadata.
    pub fn vision_host_tag_vocabulary(
        &self,
        view: &super::ServiceReply,
    ) -> Result<Value, IngestError> {
        let Some(snapshot) = &view.vision_tag_vocabulary else {
            return Ok(Value::Null);
        };
        Ok(public_tag_vocabulary(
            snapshot,
            &self.connection(true)?.tag_rules()?,
        ))
    }
}

pub(super) fn public_tag_vocabulary(view: &Value, rules: &bdm_domain::tags::TagRules) -> Value {
    let mut wire = json!({"rule":super::tools::TAG_VOCABULARY_RULE});
    super::tools::tag_coverage_guidance(&mut wire);
    let private = rules.private_visual_keys();
    for field in ["source_general", "baseline_tags"] {
        if let Some(values) = view.get(field).and_then(Value::as_array) {
            let public = values
                .iter()
                .filter_map(Value::as_str)
                .filter(|word| {
                    let key = word
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join("_")
                        .to_lowercase();
                    !private.contains(&key) && !private.contains(&rules.canonical(&key))
                })
                .collect::<Vec<_>>();
            wire[field] = json!(public);
        }
    }
    wire
}

fn prefix() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| format!("{:x}", Sha256::digest(POLICY.as_bytes())))
}

pub(super) fn policy() -> Value {
    json!({
        "schema": SCHEMA, "preferred_model": "Hydrogen",
        "execution": "external_host", "single_image_default": true,
        "prefix_field": "instructions", "prefix_sha256": prefix(),
        "usage_source": "optional_host_report", "cache_support": "unknown",
        "tasks": Task::ALL,
        "stdio_runner": "vision-run", "accounting": "host_report_not_attestation",
        "hint": "Reuse the exact instructions bytes before dynamic context. Check actual host availability and permissions. Routing is not proof of execution. Inspect each full image independently; never submit a cached decision in place of inspection."
    })
}

#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    Screening,
    Aesthetic,
    Watermark,
    Crop,
    Variation,
    Tags,
    Caption,
    Bbox,
    Review,
}

impl Task {
    const ALL: [Self; 9] = [
        Self::Screening,
        Self::Aesthetic,
        Self::Watermark,
        Self::Crop,
        Self::Variation,
        Self::Tags,
        Self::Caption,
        Self::Bbox,
        Self::Review,
    ];

    fn applies(self, stage: &str, plan: &Value) -> bool {
        let requested = |name: &str| {
            plan["outputs"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == name))
        };
        match self {
            Self::Screening | Self::Aesthetic | Self::Watermark => {
                matches!(stage, "triage" | "final")
            }
            Self::Crop => stage == "crop",
            // Pair comparison isn't a single-image curation step.
            Self::Variation => false,
            Self::Tags => stage == "annotation" && requested("tags"),
            Self::Caption => stage == "annotation" && requested("caption"),
            Self::Bbox => stage == "annotation" && requested("regions"),
            Self::Review => stage == "annotation",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub preferred_model: String,
    pub fallback_model: Option<String>,
    pub automatic_fallback: bool,
    /// Model IDs reported by this host. Omit if availability is unknown.
    #[schemars(length(max = 32))]
    pub available_models: Option<BTreeSet<String>>,
    /// Per-task host model identifiers (not URLs or credentials).
    pub models: BTreeMap<Task, String>,
    /// Version labels only; never insert arbitrary prompt text.
    pub prompt_versions: BTreeMap<Task, String>,
    /// Maximum simultaneous Agent leases across clients for this job, default 2.
    #[schemars(range(min = 1, max = 16))]
    pub max_in_flight: u8,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            preferred_model: "Hydrogen".into(),
            fallback_model: None,
            automatic_fallback: false,
            available_models: None,
            models: BTreeMap::new(),
            prompt_versions: BTreeMap::new(),
            max_in_flight: 2,
        }
    }
}

pub(super) fn identifier(s: &str) -> bool {
    (1..=96).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:@/+".contains(&b))
        && !s.contains("//")
}

impl Profile {
    pub(super) fn parse(value: &Value) -> Result<Self, IngestError> {
        let invalid = || {
            feedback(
                "invalid_arguments",
                "Invalid vision_agent profile; check task names, model IDs, fallback and limits",
                None,
            )
        };
        let profile: Self = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
        if !(1..=16).contains(&profile.max_in_flight)
            || (profile.automatic_fallback && profile.fallback_model.is_none())
            || profile
                .available_models
                .as_ref()
                .is_some_and(|m| m.len() > 32)
            || !std::iter::once(&profile.preferred_model)
                .chain(&profile.fallback_model)
                .chain(profile.available_models.iter().flatten())
                .chain(profile.models.values())
                .chain(profile.prompt_versions.values())
                .all(|v| identifier(v))
        {
            return Err(invalid());
        }
        Ok(profile)
    }

    fn route(&self, task: Task) -> Value {
        let preferred = self.models.get(&task).unwrap_or(&self.preferred_model);
        let (status, candidate) = match &self.available_models {
            None => ("unverified", None),
            Some(ids) if ids.contains(preferred) => ("preferred", Some(preferred)),
            Some(ids) => match self
                .fallback_model
                .as_ref()
                .filter(|v| self.automatic_fallback && ids.contains(*v))
            {
                Some(id) => ("fallback", Some(id)),
                None => ("unavailable", None),
            },
        };
        json!({"preferred_model":preferred,"candidate_model":candidate,"status":status,
            "prompt_version":self.prompt_versions.get(&task).map_or("default", String::as_str)})
    }
}

/// The model and version are not known at view time. Expose a dependency seed
/// for host planning only. It cannot authorize cache reuse or skip inspection.
pub(super) struct Context<'a> {
    pub profile: &'a Profile,
    pub plan: &'a Value,
    pub stage: &'a str,
    pub media: &'a StoredMedia,
    pub revision: &'a str,
}

impl Context<'_> {
    fn seed(&self, task: Task) -> String {
        let media = self.media;
        let crop = media
            .edit
            .as_ref()
            .map(|e| (&e.parent_sha256, e.crop, &e.output_sha256));
        let annotation = (self.stage == "annotation").then_some(self.revision);
        let minimum = (task == Task::Screening).then_some(&self.plan["illustration_minimum"]);
        digest(&json!([
            SCHEMA,
            prefix(),
            self.stage,
            task,
            self.profile
                .prompt_versions
                .get(&task)
                .map_or("default", String::as_str),
            media.id,
            media.sha256,
            crop,
            annotation,
            minimum
        ]))
    }

    pub(super) fn view(&self) -> Value {
        let mut routes = BTreeMap::new();
        for task in Task::ALL
            .into_iter()
            .filter(|t| t.applies(self.stage, self.plan))
        {
            let mut route = self.profile.route(task);
            route["analysis_seed"] = json!(self.seed(task));
            routes.insert(task, route);
        }
        let mut result = json!({"schema":SCHEMA,"prefix_sha256":prefix(),"stage":self.stage,"routes":routes,
            "requested_outputs":self.plan["outputs"],"current_sha256":self.media.sha256,
            "crop":self.media.edit.as_ref().map(|e| json!({"parent_sha256":e.parent_sha256,
                "output_sha256":e.output_sha256,"rect":e.crop})),
            "annotation_revision":self.revision});
        // A possible joint assessment + annotation uses the same inspected
        // pixels but includes the annotation revision in its dependency keys.
        if self.plan["mode"] == "curate" && matches!(self.stage, "triage" | "final") {
            let annotation = Context {
                stage: "annotation",
                ..*self
            };
            result["joint_annotation_routes"] = annotation.view()["routes"].take();
        }
        result
    }

    /// Validate before the side-effect intent. The original envelope is already
    /// in the idempotency fingerprint. Keep metrics out of the image sidecars.
    pub(super) fn take_usage(&self, payload: &mut Value) -> Result<Option<Value>, IngestError> {
        let Some(value) = payload.as_object_mut().and_then(|p| p.remove("host_usage")) else {
            return Ok(None);
        };
        let invalid = || {
            feedback(
                "invalid_arguments",
                "Invalid host_usage task, version, model or token counts",
                None,
            )
        };
        let usage: HostUsage = serde_json::from_value(value).map_err(|_| invalid())?;
        let model = payload["model"]
            .as_str()
            .filter(|m| identifier(m))
            .ok_or_else(invalid)?;
        if !usage.task.applies(self.stage, self.plan)
            || !identifier(&usage.model_version)
            || usage
                .cached_input_tokens
                .is_some_and(|n| usage.input_tokens.is_none_or(|total| n > total))
        {
            return Err(invalid());
        }
        let seed = if let Some(covered) = &usage.covered_tasks {
            if !covered.contains(&usage.task) {
                return Err(invalid());
            }
            let joint = usage.task == Task::Screening
                && self.plan["mode"] == "curate"
                && payload["decision"] == "keep"
                && payload["crop_candidate"] != true;
            let mut seeds = Vec::new();
            for task in covered {
                if task.applies(self.stage, self.plan) {
                    seeds.push(self.seed(*task));
                } else if joint && *task != Task::Review && task.applies("annotation", self.plan) {
                    seeds.push(
                        Context {
                            stage: "annotation",
                            ..*self
                        }
                        .seed(*task),
                    );
                } else {
                    return Err(invalid());
                }
            }
            if seeds.len() > 1 {
                digest(&json!(seeds))
            } else {
                self.seed(usage.task)
            }
        } else {
            self.seed(usage.task)
        };
        let mut record = json!(usage);
        record["model"] = json!(model);
        record["analysis_key"] = json!(digest(&json!([seed, model, usage.model_version])));
        record["prompt_version"] = self.profile.route(usage.task)["prompt_version"].clone();
        Ok(Some(record))
    }
}

/// Optional counters for ONE actual host inference, reported once, never estimated.
/// Omit the report when unknown; omit cached_input_tokens when unsupported.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostUsage {
    pub task: Task,
    pub model_version: String,
    /// For a single joint inference only. Each covered stage contributes to its key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_tasks: Option<BTreeSet<Task>>,
    /// Unknown counters are absent, not zero. A cache count requires its input count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    /// Host-reported USD millionths, never inferred from a model name or token count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_microusd: Option<u32>,
    pub cached_input_tokens: Option<u32>,
    pub elapsed_ms: Option<u32>,
}

mod accounting;
pub(super) mod dispatch;
pub(super) use accounting::usage;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod host_vocabulary_tests {
    use super::*;

    #[test]
    fn host_vocabulary_regenerates_static_controls_and_discards_unknown_json() {
        let raw = json!({
            "rule":["malformed-local-context"],
            "retention_rule":"malformed-local-context",
            "reduction_guard":{"hidden":"malformed-local-context","minimum_removed":0},
            "source_general":[{"hidden":"malformed-local-context"},"scenery"],
            "baseline_tags": {"first":"malformed-local-context"},
            "some_future_field":"malformed-local-context"
        });
        let public = public_tag_vocabulary(&raw, &Default::default());
        assert_eq!(public["source_general"], json!(["scenery"]));
        assert_eq!(public["reduction_guard"]["minimum_removed"], 5);
        assert_eq!(public["rule"], super::super::tools::TAG_VOCABULARY_RULE);
        assert!(!public.to_string().contains("malformed-local-context"));
        assert!(public.get("baseline_tags").is_none());
    }
}
