use super::*;
use crate::aesthetic_screen::{
    preferences::{local_reason, tag_hits, ALL},
    Client, Decision, ScreenError, MODEL,
};
use crate::ingest::{large_jpeg, large_png, large_webp, read_capped_bytes};
use bdm_domain::ingest::StoredMedia;
use std::collections::BTreeSet;

pub(super) fn validate(
    ids: &[i64],
    limit: usize,
    side: u32,
    minimum: f64,
) -> Result<(), IngestError> {
    if ids.is_empty()
        || ids.len() > limit
        || ids.iter().any(|i| *i <= 0)
        || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        || !bdm_domain::ingest::valid_minimum_short_side(side)
        || !(0.0..=10.0).contains(&minimum)
    {
        return Err(fail("Use distinct positive media IDs within the batch limit, a valid short side and score 0..10"));
    }
    Ok(())
}

fn reason(
    repo: &SqliteCatalog,
    m: &StoredMedia,
    side: u32,
    original_upload: bool,
) -> Result<Option<&'static str>, IngestError> {
    let pending: bool = storage(repo.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM duplicate_candidates WHERE (first_id=?1 OR second_id=?1) AND json_extract(metadata,'$.state')='pending')",
        [m.id], |r| r.get(0),
    ))?;
    if pending {
        return Ok(Some("pending_duplicate"));
    }
    if repo.agent_review_value(m.id)?.is_some_and(|r| {
        r["decision"] == "recycled" || (r["decision"] == "reject" && r["image_sha256"] == m.sha256)
    }) {
        return Ok(Some("pending_deletion"));
    }
    let (w, h) = m.dimensions();
    if w.min(h) < side {
        return Ok(Some("short_side"));
    }
    // Same checked reduced decoders as import. No full decode on failure.
    let reduced = if matches!(m.current_extension(), "png" | "jpg" | "jpeg" | "webp")
        && (w.max(h) > 16_384 || u64::from(w) * u64::from(h) > large_png::FULL_DECODE_BUDGET / 8)
    {
        let Ok(reduced) =
            read_capped_bytes(&m.path).and_then(|bytes| match m.current_extension() {
                "png" => large_png::import_preview(&bytes, (w, h), side, false),
                "webp" => large_webp::import_preview(&bytes, (w, h), side),
                _ => large_jpeg::import_preview(&bytes, (w, h), side),
            })
        else {
            return Ok(Some("decode_failed"));
        };
        reduced
    } else {
        None
    };
    let image = if let Some(thumbnail) = reduced {
        // The legacy Google adapter submits original bytes, not this preview.
        // Keep huge sources local even if compression puts them below 12 MiB.
        if original_upload {
            return Ok(Some("oversized_original"));
        }
        thumbnail
    } else {
        let Ok(image) = crate::ingest::open_bounded(&m.path) else {
            return Ok(Some("decode_failed"));
        };
        if (image.width(), image.height()) != (w, h) {
            return Ok(Some("dimensions_changed"));
        }
        image
    };
    let sample = image.thumbnail(96, 96).to_luma8();
    let (lo, hi) = sample
        .iter()
        .fold((255u8, 0u8), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    if hi.saturating_sub(lo) < 8 {
        return Ok(Some("low_contrast"));
    }
    Ok(local_reason(tag_hits(&m.post.tag_string), ALL))
}

pub(super) struct Scan {
    pub side: u32,
    pub minimum: f64,
    pub vision: bool,
    pub upload: bool,
    pub pipeline: Option<i64>,
    pub client: Option<Client>,
}

impl Scan {
    pub fn check(
        &mut self,
        service: &AgentService,
        repo: &SqliteCatalog,
        id: i64,
        expected: Option<&str>,
    ) -> Result<Value, IngestError> {
        let Ok(m) = tools::media(repo, &service.settings, id, None) else {
            return Ok(json!({"media_id":id,"reason":"missing_changed_or_outside_library"}));
        };
        if expected.is_some_and(|sha| sha != m.sha256) {
            return Ok(json!({"media_id":id,"reason":"changed"}));
        }
        if let Some(reason) = reason(repo, &m, self.side, self.upload)? {
            return Ok(json!({"media_id":id,"reason":reason}));
        }
        if self.pipeline.is_some()
            && (jobs::output_complete(repo, &m, "caption")?
                || jobs::output_complete(repo, &m, "tags")?)
        {
            return Ok(json!({"media_id":id,"reason":"existing_annotation"}));
        }
        if !self.vision {
            return Ok(json!({"media_id":id,"pass":true}));
        }
        let key = format!("{MODEL}:illustration-v1:{}", m.sha256);
        let cached: Option<String> = storage(
            repo.connection
                .query_row(
                    "SELECT result FROM agent_screen_cache WHERE key=?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional(),
        )?;
        let hit = cached.is_some();
        let decision: Decision = if let Some(raw) = cached {
            storage(serde_json::from_str(&raw))?
        } else {
            if !self.upload {
                return Ok(json!({"media_id":id,"reason":"not_scored"}));
            }
            if let Some(run) = self.pipeline {
                let (pending, full): (bool, bool) = storage(repo.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_upload_intent WHERE run=?1),uploads>=json_extract(options,'$.max_uploads') FROM agent_pipelines WHERE download_id=?1",
                    [run], |r| Ok((r.get(0)?, r.get(1)?)),
                ))?;
                if pending {
                    return Err(fail("Prior upload outcome unknown. Check status before explicitly retrying a possibly billed request."));
                }
                if full {
                    return Ok(json!({"media_id":id,"reason":"upload_limit"}));
                }
            }
            // Check every image, even if a prior item initialized a client.
            // Never consume budget, place an intent, or load credentials on denial.
            service.consume_google_approval(repo, &m, self.pipeline)?;
            if self.client.is_none() {
                let key = std::env::var("GEMINI_API_KEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| fail("Missing GEMINI_API_KEY"))?;
                self.client = Some(Client::new(key).map_err(fail)?);
            }
            if let Some(run) = self.pipeline {
                let tx = storage(repo.connection.unchecked_transaction())?;
                let reserved = storage(tx.execute("UPDATE agent_pipelines SET uploads=uploads+1 WHERE download_id=?1 AND uploads < json_extract(options,'$.max_uploads')",[run]))?;
                if reserved == 0 {
                    return Ok(json!({"media_id":id,"reason":"upload_limit"}));
                }
                storage(tx.execute(
                    "INSERT INTO agent_upload_intent VALUES(?1,?2,?3)",
                    params![run, id, m.sha256],
                ))?;
                storage(tx.commit())?;
            }
            let d = match self.client.as_ref().unwrap().screen(&m.path, &m.sha256) {
                Ok(d) => d,
                Err(ScreenError::Local(reason)) => {
                    if let Some(run) = self.pipeline {
                        storage(
                            repo.connection
                                .execute("DELETE FROM agent_upload_intent WHERE run=?1", [run]),
                        )?;
                    }
                    return Ok(json!({"media_id":id,"reason":reason}));
                }
                Err(ScreenError::Service(reason)) => return Err(fail(reason)),
            };
            storage(repo.connection.execute(
                "INSERT OR REPLACE INTO agent_screen_cache VALUES(?1,?2)",
                params![key, storage(serde_json::to_string(&d))?],
            ))?;
            d
        };
        if let Some(run) = self.pipeline {
            storage(repo.connection.execute(
                "DELETE FROM agent_upload_intent WHERE run=?1 AND media=?2 AND sha=?3",
                params![run, id, m.sha256],
            ))?;
        }
        let hold = decision.hold(self.minimum, ALL);
        Ok(
            json!({"media_id":id,"score":decision.score,"pass":hold.is_none(),"reason":hold.map(|h|h.0),"review":hold.is_some_and(|h|h.1),"cached":hit}),
        )
    }

    pub fn batch(
        mut self,
        service: &AgentService,
        repo: &SqliteCatalog,
        ids: Vec<i64>,
    ) -> Result<ServiceReply, IngestError> {
        validate(
            &ids,
            if self.vision { 20 } else { 64 },
            self.side,
            self.minimum,
        )?;
        let mut items = Vec::new();
        let mut passed = Vec::new();
        for id in ids {
            let item = self.check(service, repo, id, None)?;
            if item["pass"] == true {
                passed.push(id);
            }
            items.push(item);
        }
        Ok(ServiceReply::success(
            json!({"passed_ids":passed,"items":items}),
        ))
    }
}
