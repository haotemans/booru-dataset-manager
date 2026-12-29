//! The model registry is local. Neither MCP input nor a job document can supply
//! an endpoint, a header, or credentials. Lookups always use the original origin.
use super::*;
use crate::credentials::NativeApiCredentialStore;
use base64::{engine::general_purpose::STANDARD, Engine};
use bdm_ports::ApiCredentialStore;
use reqwest::{
    blocking::{Client, RequestBuilder},
    redirect::Policy as Redirect,
    Url,
};
use std::{
    fs,
    io::{Read, Write},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    /// A fresh registration cannot silently reactivate an old batch grant.
    pub registration: String,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub no_auth: bool,
    pub max_cost_microusd: Option<u32>,
    pub ledger_path: String,
    pub review: bool,
    pub crop: bool,
    pub max_tokens: u32,
    pub timeout_seconds: u32,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            id: String::new(),
            registration: String::new(),
            name: String::new(),
            endpoint: String::new(),
            model: String::new(),
            no_auth: false,
            max_cost_microusd: None,
            ledger_path: String::new(),
            review: false,
            crop: false,
            max_tokens: 4096,
            timeout_seconds: 120,
        }
    }
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn directory(root: &Path) -> std::path::PathBuf {
    root.join("data").join("standby")
}
fn invalid() -> IngestError {
    fail(
        "invalid_profile",
        "Check local API configuration, capabilities and receipt path",
    )
}
impl Profile {
    pub fn binding(&self) -> String {
        jobs::digest(&json!(self))
    }
    pub fn is_local(&self) -> bool {
        Url::parse(&self.endpoint)
            .ok()
            .and_then(|url| {
                url.host_str()
                    .map(|h| matches!(h, "127.0.0.1" | "[::1]" | "localhost"))
            })
            .unwrap_or(false)
    }
    pub fn validate(&self) -> Result<()> {
        let endpoint = Url::parse(&self.endpoint).map_err(|_| invalid())?;
        if !valid_id(&self.id)
            || (!self.registration.is_empty() && !valid_id(&self.registration))
            || !super::super::vision::identifier(&self.model)
            || self.endpoint.len() > 2048
            || !endpoint.has_host()
            || (!self.is_local() && endpoint.scheme() != "https")
            || !matches!(endpoint.scheme(), "https" | "http")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || self.endpoint.chars().any(char::is_whitespace)
            || !(128..=65536).contains(&self.max_tokens)
            || !(5..=300).contains(&self.timeout_seconds)
            || (self.max_cost_microusd == Some(0) && !self.is_local())
        {
            return Err(invalid());
        }
        let path = &self.ledger_path;
        if !path.is_empty() {
            let rest = path.replace("{request_id}", "id");
            if path.len() > 240
                || path.matches("{request_id}").count() != 1
                || rest.starts_with('/')
                || rest.contains("//")
                || rest.contains("..")
                || !rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_-.?=&".contains(&b))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
    fn url(&self, route: &str) -> Result<Url> {
        self.validate()?;
        let base = self
            .endpoint
            .trim_end_matches('/')
            .trim_end_matches("/chat/completions");
        let url = Url::parse(&format!("{base}/{route}")).map_err(|_| invalid())?;
        if url.origin() != Url::parse(&self.endpoint).map_err(|_| invalid())?.origin() {
            return Err(invalid());
        }
        Ok(url)
    }
    fn request(&self, id: &str, lookup: bool) -> Result<RequestBuilder> {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let timeout = if lookup {
            self.timeout_seconds.min(20)
        } else {
            self.timeout_seconds
        };
        let client = Client::builder()
            .redirect(Redirect::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(u64::from(timeout)))
            .build()
            .map_err(|_| invalid())?;
        let mut req = if lookup {
            if self.ledger_path.is_empty() {
                return Err(fail(
                    "lookup_unavailable",
                    "Provider receipt route not configured",
                ));
            }
            client.get(self.url(&self.ledger_path.replace("{request_id}", id))?)
        } else {
            client
                .post(self.url("chat/completions")?)
                .header("Idempotency-Key", id)
        }
        .header("X-BDM-Request-ID", id);
        if !self.no_auth {
            let key = NativeApiCredentialStore
                .load(&self.id)
                .ok()
                .flatten()
                .filter(|k| {
                    k.endpoint.trim_end_matches('/') == self.endpoint.trim_end_matches('/')
                        && !k.api_key.trim().is_empty()
                })
                .ok_or_else(|| {
                    fail(
                        "credentials_unavailable",
                        "Check the original API account locally",
                    )
                })?;
            let mut auth =
                reqwest::header::HeaderValue::from_str(&format!("Bearer {}", key.api_key))
                    .map_err(|_| invalid())?;
            auth.set_sensitive(true);
            req = req.header(reqwest::header::AUTHORIZATION, auth);
        }
        req.build_split_checked()
    }
}

// Serialize and validate headers *before* reserving funds. Keep the built
// request private so neither its pixels nor its credentials can enter a log.
trait Checked {
    fn build_split_checked(self) -> Result<RequestBuilder>;
}
impl Checked for RequestBuilder {
    fn build_split_checked(self) -> Result<RequestBuilder> {
        self.try_clone()
            .ok_or_else(invalid)?
            .build()
            .map_err(|_| invalid())?;
        Ok(self)
    }
}
pub fn profiles(root: &Path) -> Vec<Profile> {
    let mut rows = Vec::new();
    if let Ok(files) = fs::read_dir(directory(root)) {
        for f in files.flatten() {
            if !f.file_type().is_ok_and(|t| t.is_file())
                || !f.metadata().is_ok_and(|m| m.len() <= 8192)
            {
                continue;
            }
            let Ok(raw) = fs::read(f.path()) else {
                continue;
            };
            let Ok(p) = serde_json::from_slice::<Profile>(&raw) else {
                continue;
            };
            if p.validate().is_ok()
                && f.path() == directory(root).join(format!("model-{}.json", p.id))
            {
                rows.push(p);
            }
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    rows
}
pub fn save_profile(root: &Path, p: &Profile) -> Result<()> {
    p.validate()?;
    let dir = directory(root);
    storage(fs::create_dir_all(&dir))?;
    let mut tmp = storage(tempfile::NamedTempFile::new_in(&dir))?;
    let raw = storage(serde_json::to_vec_pretty(p))?;
    if raw.len() > 8192 {
        return Err(invalid());
    }
    storage(tmp.write_all(&raw))?;
    storage(tmp.as_file().sync_all())?;
    storage(tmp.persist(dir.join(format!("model-{}.json", p.id))))?;
    Ok(())
}
pub fn remove_profile(root: &Path, id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err(invalid());
    }
    match fs::remove_file(directory(root).join(format!("model-{id}.json"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(IngestError::Storage),
    }
}
pub(super) fn resolve(root: &Path, id: &str, binding: &str) -> Result<Profile> {
    profiles(root)
        .into_iter()
        .find(|p| p.id == id && p.binding() == binding)
        .ok_or_else(|| {
            fail(
                "profile_changed",
                "Local model changed or unavailable. Inspect the original batch grant.",
            )
        })
}

fn body(builder: RequestBuilder) -> Option<Value> {
    let response = builder.send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut raw = Vec::new();
    response.take(2_097_153).read_to_end(&mut raw).ok()?;
    if raw.len() > 2_097_152 {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}
pub(super) struct Call {
    request: RequestBuilder,
    id: String,
    free: bool,
}
pub(super) struct Answer {
    pub cost: Option<u32>,
    pub payload: Option<Value>,
    pub not_executed: bool,
}
fn result(v: &Value) -> Option<Value> {
    if let Some(content) = v["choices"][0]["message"]["content"].as_str() {
        return serde_json::from_str::<Value>(content)
            .ok()
            .filter(Value::is_object);
    }
    v.as_object()
        .filter(|v| !v.is_empty() && !v.contains_key("choices"))
        .map(|x| Value::Object(x.clone()))
}
fn cost(v: &Value) -> Option<u32> {
    u32::try_from(v.as_u64()?).ok()
}

impl Call {
    pub(super) fn prepare(
        service: &AgentService,
        p: &Profile,
        id: &str,
        view: &ServiceReply,
        operation: &str,
        outputs: &Value,
        preview: Option<&ServiceReply>,
    ) -> Result<Self> {
        let image = view.image.as_ref().ok_or(IngestError::InvalidMedia)?;
        let schema = if preview.is_some() {
            json!({"type":"object","required":["improved","reason"],"properties":{"improved":{"type":"boolean"},"reason":{"type":"string"}},"additionalProperties":false})
        } else {
            service
                .execute("describe", json!({"operation":operation}))
                .metadata["payload_schema"]
                .clone()
        };
        if !schema.is_object() {
            return Err(IngestError::Storage);
        }
        let context = &view.metadata["vision_context"];
        let data = json!({"operation":operation,"stage":context["stage"],"requested_outputs":outputs,
          "preserve_manual_crop":view.metadata["preserve_manual_crop"],"illustration_filter":view.metadata["illustration_filter"],
          "vocabulary":service.vision_host_tag_vocabulary(view)?,"payload_schema":schema});
        let prompt=concat!(
          "Inspect only the supplied current pixels. Return a single JSON object matching payload_schema. ",
          "Do not provide IDs, model, usage, cost, paths, or authority fields. Include a concise visual reason. ",
          "For work_annotate output only requested fields. Use English visual prose and verified visual tags. ",
          "Preserve identities via local merging. No ungrounded labels. If caption and regions are requested include ",
          "one training bundle with short and long captions, verified core tags, complementary descriptions, linked ",
          "style tags and style description, and complete visible subject boxes in 0..1000 coordinates. ",
          "For work_assess give style, aesthetic 0..10, retained_elements including [] when none, keep/reject/defer. ",
          "Use defer on uncertainty. Flag a crop candidate only for an improved composition, never disturb manual framing. ",
          "After an applied crop report crop_outcome applied. For work_preview include bbox_1000_xyxy, ratio ",
          "and a composition object with nonempty protected_regions and optional removed_regions, both arrays of ",
          "normalized 0..1000 rectangles. Preserve subject, pose, expression and framing. Require a clear improvement."
        );
        let data_uri = format!(
            "data:{};base64,{}",
            image.mime_type,
            STANDARD.encode(&*image.bytes)
        );
        let mut content = vec![
            json!({"type":"text","text":data.to_string()}),
            json!({"type":"image_url","image_url":{"url":data_uri}}),
        ];
        let prompt = if let Some(candidate) = preview {
            let image = candidate.image.as_ref().ok_or(IngestError::InvalidMedia)?;
            let uri = format!(
                "data:{};base64,{}",
                image.mime_type,
                STANDARD.encode(&*image.bytes)
            );
            content.push(json!({"type":"image_url","image_url":{"url":uri}}));
            "Compare the full current image (first) with the exact proposed crop (second). Return one JSON object with improved (boolean) and reason (English visual evidence). Only mark improved if the crop clearly improves composition and preserves subjects, poses, expressions, meaningful details and framing. Reject uncertain or harmful crops. Do not change geometry."
        } else {
            prompt
        };
        let request = p
            .request(id, false)?
            .json(&json!({"model":p.model,"max_tokens":p.max_tokens,
          "messages":[{"role":"system","content":prompt},{"role":"user","content":content}]}));
        Ok(Self {
            request,
            id: id.into(),
            free: p.is_local() && p.max_cost_microusd == Some(0),
        })
    }
    pub(super) fn send(self) -> Answer {
        let v = body(self.request).unwrap_or(Value::Null);
        if !v.is_object() || v.get("request_id").is_some_and(|id| *id != self.id) {
            return Answer {
                cost: None,
                payload: None,
                not_executed: false,
            };
        }
        Answer {
            cost: cost(&v["usage"]["cost_microusd"]).or_else(|| self.free.then_some(0)),
            payload: v["choices"].is_array().then(|| result(&v)).flatten(),
            not_executed: false,
        }
    }
}

pub(super) fn lookup(p: &Profile, id: &str) -> Result<Answer> {
    let v = body(p.request(id, true)?).unwrap_or(Value::Null);
    let unknown = Answer {
        cost: None,
        payload: None,
        not_executed: false,
    };
    if v["request_id"] != id || v.get("model").is_some_and(|m| *m != p.model) {
        return Ok(unknown);
    }
    let paid = cost(&v["cost_microusd"]);
    Ok(match v["status"].as_str() {
        Some("charged_result") if paid.is_some() && result(&v["result"]).is_some() => Answer {
            cost: paid,
            payload: result(&v["result"]),
            not_executed: false,
        },
        Some("charged_lost") if paid.is_some() => Answer {
            cost: paid,
            payload: None,
            not_executed: false,
        },
        Some("not_executed") if paid == Some(0) && v["result"].is_null() => Answer {
            cost: Some(0),
            payload: None,
            not_executed: true,
        },
        _ => unknown,
    })
}
