use super::service::ServiceReply;
use super::{params::*, state, Settings};
use crate::{ai, catalog::SqliteCatalog, editing, ingest::storage};
use bdm_domain::{editing::CropRect, ingest::StoredMedia};
use bdm_ports::{CollectionRepository, IngestError, SourceCredentialStore};
use image::GenericImageView;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::Digest;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn fail(message: &str) -> IngestError {
    IngestError::StorageDetails(message.into())
}
pub(super) fn result(value: Value) -> ServiceReply {
    ServiceReply::success(value)
}
fn guidance_error(code: &str, message: &str, next: Value) -> IngestError {
    fail(&json!({"status":"error","code":code,"message":message,"next":next}).to_string())
}
pub(super) fn error_result(error: IngestError) -> ServiceReply {
    let mut value = match &error {
        IngestError::StorageDetails(details) => serde_json::from_str::<Value>(details)
            .ok().filter(|v| v["code"].is_string()),
        _ => None,
    }.unwrap_or_else(|| json!({"status":"error","code":"tool_failed","message":error.to_string(),
        "next":{"action":"correct_request_or_report","hint":"Check tool schema and the error. Do not repeat unchanged inputs or start another workflow."}}));
    value["status"] = json!("error");
    ServiceReply::error(value)
}
fn writes(settings: &Settings) -> Result<(), IngestError> {
    if settings.writes {
        Ok(())
    } else {
        Err(guidance_error(
            "read_only",
            "MCP is read-only; this connection was not started with --allow-writes.",
            json!({"action":"report_read_only","hint":"Writing requires restarting this server with --allow-writes; no retry can enable it."}),
        ))
    }
}
fn seen(settings: &Settings, sha: &str) -> Result<(), IngestError> {
    if settings
        .seen
        .lock()
        .map_err(|_| IngestError::Storage)?
        .contains(sha)
    {
        Ok(())
    } else {
        Err(guidance_error(
            "image_not_viewed",
            "View the full current image before deciding.",
            json!({"tool":"bdm_view_image","args":{"original":false},"hint":"Use the target media_id. A detail tile alone is insufficient."}),
        ))
    }
}
fn provenance(reason: &str, model: &str) -> Result<String, IngestError> {
    if reason.trim().is_empty()
        || reason.len() > 4096
        || model.trim().is_empty()
        || model.len() > 256
        || reason.contains('\0')
        || model.chars().any(char::is_control)
    {
        return Err(guidance_error("invalid_provenance", "Supply a nonempty reason (<=4096 bytes) and actual model identifier (<=256 bytes, or unknown).",
            json!({"action":"correct_request","fields":["reason","model"]})));
    }
    Ok(format!("mcp-antigravity:{model}"))
}
fn checked_path(path: &Path, settings: &Settings) -> Result<PathBuf, IngestError> {
    let path = storage(path.canonicalize())?;
    if !path.starts_with(&settings.library_root) {
        return Err(fail(
            "Stored image is outside this MCP server's configured library root.",
        ));
    }
    Ok(path)
}
pub(super) fn media(
    repo: &SqliteCatalog,
    settings: &Settings,
    id: i64,
    expected: Option<&str>,
) -> Result<StoredMedia, IngestError> {
    let m = repo.media_by_id(id)?.ok_or_else(|| {
        guidance_error(
            "media_not_found",
            "No image with this media_id.",
            json!({"tool":"bdm_list_media","hint":"Use an ID from the requested collection."}),
        )
    })?;
    checked_path(&m.path, settings)?;
    if expected.is_some() {
        let exists: bool = storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='agent_work')",
            [],
            |r| r.get(0),
        ))?;
        if exists {
            let active:Option<(i64,String,i64)>=storage(repo.connection.query_row("SELECT id,lease,generation FROM agent_work WHERE media_id=?1 AND lease IS NOT NULL AND expires>?2",params![id,super::jobs::now()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional())?;
            if active.is_some() && active != settings.permit {
                return Err(guidance_error(
                    "media_leased",
                    "This image is owned by an active work lease; submit through that work item.",
                    json!({"operation":"work_claim","hint":"Do not bypass the task plan with standalone mutation tools."}),
                ));
            }
            if let Some((work_id, _, _)) = &settings.permit {
                let revision: String = storage(repo.connection.query_row(
                    "SELECT revision FROM agent_work WHERE id=?1",
                    [work_id],
                    |r| r.get(0),
                ))?;
                if revision != super::jobs::annotation_revision(repo, &m)? {
                    return Err(guidance_error("annotation_conflict","Annotation or sidecar changed after planning; preserve the newer text and inspect it before submitting a new plan.",json!({"action":"replan_after_review"})));
                }
            }
        }
    }
    if expected.is_some_and(|sha| sha != m.sha256) || editing::hash(&m.path)? != m.sha256 {
        return Err(guidance_error(
            "stale_image",
            "Image changed since inspection. Inspect again and use its fresh SHA-256.",
            json!({"tool":"bdm_view_image","args":{"media_id":id,"original":false}}),
        ));
    }
    Ok(m)
}
fn original(m: &StoredMedia, settings: &Settings) -> Result<PathBuf, IngestError> {
    let downloaded = m
        .path
        .parent()
        .ok_or(IngestError::Storage)?
        .join(format!("downloaded-original.{}", m.post.file_ext));
    let path = if let Some(archive) = m.edit.as_ref().and_then(|e| e.source_archive.as_ref()) {
        if !archive.downloaded_original || editing::hash(&archive.path)? != archive.sha256 {
            return Err(IngestError::Integrity);
        }
        archive.path.clone()
    } else if downloaded.is_file() {
        downloaded
    } else {
        m.path.clone()
    };
    let path = checked_path(&path, settings)?;
    if format!("{:x}", md5::Md5::digest(storage(fs::read(&path))?)) != m.post.md5 {
        return Err(fail("A complete verified original is unavailable; the current edit is not being presented as an original."));
    }
    Ok(path)
}
fn artifacts(
    repo: &SqliteCatalog,
    id: i64,
) -> Result<Vec<crate::workflows::TextArtifact>, IngestError> {
    let mut query = storage(repo.connection.prepare("SELECT kind,content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND is_current=1"))?;
    storage(
        query
            .query_map([id], |r| {
                Ok(crate::workflows::TextArtifact {
                    media_id: id,
                    kind: r.get(0)?,
                    content: r.get(1)?,
                    state: r.get(2)?,
                    reviewed: r.get(3)?,
                    provenance: r.get(4)?,
                })
            })
            .and_then(|rows| rows.collect()),
    )
}
pub(super) fn annotation_details(
    repo: &SqliteCatalog,
    id: i64,
) -> Result<ai::AnnotationDetails, IngestError> {
    let raw: Option<String> = storage(
        repo.connection
            .query_row(
                "SELECT provenance FROM media_quality WHERE media_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional(),
    )?;
    Ok(raw
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}
fn tag_rules(
    repo: &SqliteCatalog,
    m: &StoredMedia,
) -> Result<bdm_domain::tags::TagRules, IngestError> {
    let mut rules = repo.tag_rules()?;
    for tag in m.post.tag_string_general.split_whitespace() {
        rules.categories.entry(tag.into()).or_insert(0);
    }
    Ok(rules)
}
fn tag_vocabulary(m: &StoredMedia, rules: &bdm_domain::tags::TagRules) -> Value {
    let tags = ai::identity::verified_visual_tags(
        &m.post
            .tag_string_general
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        rules,
    );
    json!({"source_general":tags,"rule":"Choose only visually supported terms. Other locally verified category-0 terms are accepted; unknown terms belong in caption prose, not forced into tags."})
}
/// Source terms provide a comparison baseline for an unedited image;
/// edited pixels require a tag result explicitly bound to that current image.
/// Never auto-append terms: the client still has to inspect the pixels.
fn baseline_visual_tags(
    m: &StoredMedia,
    rules: &bdm_domain::tags::TagRules,
    existing: &[crate::workflows::TextArtifact],
    details: &ai::AnnotationDetails,
) -> Vec<String> {
    let mut candidates = Vec::new();
    if m.edit.is_none() {
        candidates.extend(
            m.post
                .tag_string_general
                .split_whitespace()
                .map(str::to_owned),
        );
    }
    for artifact in existing.iter().filter(|a| a.kind == "tags") {
        let bound_to_current = details.tags_image_sha256.as_deref() == Some(&m.sha256)
            && details.tags_content_sha256.as_deref()
                == Some(
                    format!("{:x}", sha2::Sha256::digest(artifact.content.as_bytes())).as_str(),
                );
        if m.edit.is_none() || bound_to_current {
            candidates.extend(artifact.content.split(',').map(|t| t.trim().to_owned()));
        }
    }
    ai::identity::verified_visual_tags(&candidates, rules)
}

/// A conservative anomaly check, not a semantic redundancy classifier.
/// Canonical aliases, quality/admin tags and identities were already excluded.
fn tag_reduction_is_large(baseline: usize, removed: usize) -> bool {
    removed >= 5 && removed * 100 >= baseline * 30
}
fn character_hierarchy_json(check: &bdm_domain::tags::CharacterHierarchyCheck) -> Value {
    json!({
        "raw_characters": check.raw_characters,
        "effective_characters": check.effective_characters,
        "redundant_bases": check.redundant_bases,
        "ambiguous_bases": check.ambiguous_bases,
        "preserved_bases": check.preserved_bases,
        "forced_drop_bases": check.forced_drop_bases,
        "minimum_people": check.minimum_people,
        "raw_character_count": check.raw_character_count,
        "reduced_character_count": check.reduced_character_count,
        "needs_review": !check.ambiguous_bases.is_empty(),
    })
}

fn info(repo: &SqliteCatalog, m: &StoredMedia) -> Result<Value, IngestError> {
    let rules = repo.tag_rules()?;
    let artists = bdm_domain::tags::normalize_media_tags(m, &rules)
        .artists
        .join(" ");
    let char_check = rules.evaluate_media_characters(m);
    let artifacts=artifacts(repo,m.id)?.into_iter().map(|a|{
        let content=a.content.chars().take(1200).collect::<String>();
        json!({"kind":a.kind,"state":a.state,"reviewed":a.reviewed,"content":content,"content_truncated":content.len()<a.content.len(),"generated":a.is_generated_output()})
    }).collect::<Vec<_>>();
    let edit=m.edit.as_ref().map(|e|json!({"operation":e.operation,"crop":e.crop,"training":e.training,"dimensions":e.dimensions,"verified_original":e.source_archive.as_ref().is_some_and(|a|a.downloaded_original)}));
    Ok(
        json!({"id":m.id,"sha256":m.sha256,"dimensions":m.dimensions(),"original_dimensions":[m.post.image_width,m.post.image_height],"keep":m.keep,"artists":artists,"characters":m.post.tag_string_character,"character_hierarchy":character_hierarchy_json(&char_check),"general_tags":m.post.tag_string_general.chars().take(1000).collect::<String>(),"current_edit":edit,"text":artifacts,"agent_review":review_summary(repo,m)?}),
    )
}
fn review_summary(repo: &SqliteCatalog, m: &StoredMedia) -> Result<Value, IngestError> {
    Ok(repo.agent_review_value(m.id)?.map(|r|json!({"decision":r["decision"],"current":r["image_sha256"]==m.sha256,"stage":r["report"]["stage"],"crop_candidate":r["report"]["crop_candidate"],"requires_final_assessment":r["report"]["stage"]=="preliminary","aesthetic":r["report"]["aesthetic"],"training_suitability":r["report"]["training_suitability"],"reason":r["report"]["reason"].as_str().unwrap_or("").chars().take(160).collect::<String>()})).unwrap_or(Value::Null))
}
fn page(mut rows: Vec<Value>, field: &str) -> ServiceReply {
    while rows.len() > 1 && serde_json::to_vec(&rows).is_ok_and(|b| b.len() > 7800) {
        rows.pop();
    }
    let next = rows.last().and_then(|r| r["id"].as_i64());
    let action = if field == "collections" {
        json!({"tool":"bdm_list_media","hint":"Use the selected collection tag; no need to list collections again."})
    } else if rows.is_empty() {
        json!({"action":"scope_complete","hint":"No more images after this cursor. Report actual results."})
    } else {
        json!({"tool":"bdm_view_image","hint":"View each image needing requested work. Skip already complete annotation in continuation mode; page using next_after_id when these IDs are done."})
    };
    result(json!({(field):rows,"next_after_id":next,"next":action}))
}
fn rect(bbox: [u32; 4], dims: (u32, u32)) -> Result<CropRect, IngestError> {
    let [x1, y1, x2, y2] = bbox;
    if x1 >= x2 || y1 >= y2 || x2 > 1000 || y2 > 1000 {
        return Err(guidance_error(
            "invalid_bbox",
            "Use integer [left,top,right,bottom] with 0<=left<right<=1000 and 0<=top<bottom<=1000.",
            json!({"action":"correct_request","fields":["bbox_1000_xyxy"]}),
        ));
    }
    let x = (u64::from(dims.0) * u64::from(x1) / 1000) as u32;
    let y = (u64::from(dims.1) * u64::from(y1) / 1000) as u32;
    let right = (u64::from(dims.0) * u64::from(x2) / 1000) as u32;
    let bottom = (u64::from(dims.1) * u64::from(y2) / 1000) as u32;
    let crop = CropRect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    };
    if !crop.valid(dims) {
        return Err(IngestError::InvalidMedia);
    }
    Ok(crop)
}

pub(super) fn collections(
    repo: &mut SqliteCatalog,
    _: &Settings,
    args: ListArgs,
) -> Result<ServiceReply, IngestError> {
    let needle = args.collection.unwrap_or_default().to_lowercase();
    let mut query=storage(repo.connection.prepare("SELECT c.id,c.tag,c.category,c.provider,(SELECT count(*) FROM collection_media cm WHERE cm.collection_id=c.id) FROM collections c WHERE c.id>?1 AND instr(lower(c.tag),?2)>0 ORDER BY c.id LIMIT ?3"))?;
    let rows=storage(query.query_map(params![args.after_id,needle,args.limit.unwrap_or(32).clamp(1,64)],|r| {
        let category:i64=r.get(2)?;
        Ok(json!({"id":r.get::<_,i64>(0)?,"tag":r.get::<_,String>(1)?,"kind":match category{0=>"query",1=>"artist",4=>"character",_=>"unknown"},"provider":r.get::<_,String>(3)?,"images":r.get::<_,i64>(4)?}))
    }).and_then(|rows|rows.collect::<rusqlite::Result<Vec<_>>>()))?;
    Ok(page(rows, "collections"))
}
pub(super) fn list(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ListArgs,
) -> Result<ServiceReply, IngestError> {
    let limit = args.limit.unwrap_or(12).clamp(1, 24);
    let ids: Vec<i64> = if let Some(tag) = args.collection {
        let mut q=storage(repo.connection.prepare("SELECT DISTINCT cm.media_id FROM collections c JOIN collection_media cm ON cm.collection_id=c.id WHERE c.tag=?1 AND cm.media_id>?2 ORDER BY cm.media_id LIMIT ?3"))?;
        storage(
            q.query_map(params![tag, args.after_id, limit], |r| r.get(0))
                .and_then(|r| r.collect()),
        )?
    } else {
        let mut q = storage(
            repo.connection
                .prepare("SELECT id FROM media WHERE id>?1 ORDER BY id LIMIT ?2"),
        )?;
        storage(
            q.query_map(params![args.after_id, limit], |r| r.get(0))
                .and_then(|r| r.collect()),
        )?
    };
    let mut rows = Vec::new();
    for id in ids {
        let Some(m) = repo.media_by_id(id)? else {
            continue;
        };
        let existing = artifacts(repo, id)?;
        rows.push(json!({"id":m.id,"sha256":m.sha256,"dimensions":m.dimensions(),"keep":m.keep,"artist":m.post.tag_string_artist,"in_configured_library":checked_path(&m.path,settings).is_ok(),"caption_complete":existing.iter().any(|a|a.kind=="caption"&&a.state=="complete"&&!a.content.is_empty()),"tags_generated":existing.iter().any(|a|a.kind=="tags"&&a.is_generated_output()),"tags_complete":existing.iter().any(|a|a.kind=="tags"&&a.state=="complete"&&a.is_generated_output()),"agent_review":review_summary(repo,&m)?}));
    }
    Ok(page(rows, "images"))
}

pub(super) fn view(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ViewArgs,
) -> Result<ServiceReply, IngestError> {
    args.preview.validate()?;
    let m = media(repo, settings, args.media_id, None)?;
    let path = if args.original {
        original(&m, settings)?
    } else {
        m.path.clone()
    };
    let marker = if args.original {
        format!("original:{}", m.id)
    } else {
        m.sha256.clone()
    };
    let previously_seen = settings
        .seen
        .lock()
        .map_err(|_| IngestError::Storage)?
        .contains(&marker);
    let source_sha = if args.original {
        editing::hash(&path)?
    } else {
        m.sha256.clone()
    };
    let source = json!(["view", m.id, source_sha, args.original, args.bbox_1000_xyxy]).to_string();
    let prepared = super::preview::prepare(settings, &source, &args.preview, || {
        let mut image = storage(image::open(&path))?;
        if let Some(bbox) = args.bbox_1000_xyxy {
            let r = rect(bbox, image.dimensions())?;
            image = image.crop_imm(r.x, r.y, r.width, r.height);
        }
        Ok((image, Value::Null))
    })?;
    let mut data = info(repo, &m)?;
    data["view"] = json!(if args.original {
        "complete_original"
    } else {
        "current"
    });
    data["tile_bbox_1000_xyxy"] = json!(args.bbox_1000_xyxy);
    if !args.original && args.bbox_1000_xyxy.is_none() {
        data["bucket_recommendation"] = json!(bdm_domain::training::best_bucket(
            m.dimensions().0,
            m.dimensions().1,
            "original"
        )
        .ok());
        let rules = tag_rules(repo, &m)?;
        let details = annotation_details(repo, m.id)?;
        let mut vocabulary = tag_vocabulary(&m, &rules);
        vocabulary["baseline_tags"] = json!(baseline_visual_tags(
            &m,
            &rules,
            &artifacts(repo, m.id)?,
            &details
        ));
        vocabulary["reduction_guard"] = json!({"minimum_removed":5,"removed_percent":30,"comparison":"canonical baseline set; additions cannot offset removals","semantic_redundancy_verified":false});
        vocabulary["retention_rule"] = json!("Remove redundant/synonymous concepts and broader concepts fully covered by retained specific tags, while preserving distinct visible detail. baseline_tags is a comparison set, NOT a mandatory keep list. Removing >=5 ordinary terms AND >=30% of that set blocks the entire save for review; reasons/overwrite cannot bypass this anomaly check. Small deletions are allowed but still require visual correctness. Never blindly copy contradicted terms. Edited images do not inherit stale source-image requirements.");
        data["tag_vocabulary"] = vocabulary;
        data["annotation_details"] = storage(serde_json::to_value(details))?;
        data["capabilities"] = json!([
            "rich_text_regions",
            "visual_regions",
            "review_reasons",
            "dataset_jsonl"
        ]);
    }
    data["next"] = if args.original {
        json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Original inspection does not authorize annotation of an unseen current image. Restore only when expanding a crop is requested."})
    } else {
        json!({"action":"decide_requested_step","media_id":m.id,"expected_sha256":m.sha256,
            "hint":"Annotation: save caption/tags together using tag_vocabulary. Crop if requested: preview apply=false, inspect, then apply=true. Tiny text only: request a detail tile. Otherwise assess or continue; do not repeat the full view for the same hash."})
    };
    let reply = prepared.reply(
        data,
        &args.preview,
        previously_seen && !args.original && args.bbox_1000_xyxy.is_none(),
    );
    if args.bbox_1000_xyxy.is_none() {
        settings
            .seen
            .lock()
            .map_err(|_| IngestError::Storage)?
            .insert(marker);
    }
    Ok(reply)
}
pub(super) fn crop(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: CropArgs,
) -> Result<ServiceReply, IngestError> {
    args.preview.validate()?;
    provenance(&args.reason, &args.model)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    seen(settings, &m.sha256)?;
    let mut selection = rect(args.bbox_1000_xyxy, m.dimensions())?;
    let ratio=args.ratio.as_deref().filter(|ratio|bdm_domain::training::RATIOS.iter().any(|r|r.0==*ratio))
        .ok_or_else(||guidance_error("crop_ratio_required","Choose one of the existing 17 preset ratios after viewing the image; bbox is a visual proposal, not automatic whole-image alignment.",json!({"tool":"bdm_crop","action":"choose_ratio_and_propose_crop"})))?;
    // Agent proposals use the selected preset and actual Kohya geometry. Native
    // pixels removed by this adjustment are visible in the preview before apply.
    let bucket = {
        let choice = bdm_domain::training::best_bucket(selection.width, selection.height, ratio)
            .map_err(|message| {
                guidance_error(
                    "bucket_unavailable",
                    message,
                    json!({"action":"adjust_crop"}),
                )
            })?;
        selection.x += choice.native_crop[0];
        selection.y += choice.native_crop[1];
        selection.width = choice.native_crop[2];
        selection.height = choice.native_crop[3];
        Some(choice)
    };
    let key = (m.id, m.sha256.clone(), args.bbox_1000_xyxy);
    let receipt = settings
        .previews
        .lock()
        .map_err(|_| IngestError::Storage)?
        .get(&key)
        .cloned();
    if args.apply {
        writes(settings)?;
        if receipt
            .as_ref()
            .is_none_or(|(preview_ratio, _)| preview_ratio != ratio)
        {
            return Err(guidance_error(
                "crop_preview_required",
                "Inspect a preview of this exact crop before applying.",
                json!({"tool":"bdm_crop","args":{"media_id":m.id,"expected_sha256":m.sha256,"bbox_1000_xyxy":args.bbox_1000_xyxy,"ratio":ratio,"apply":false},"hint":"Include reason and model."}),
            ));
        }
    }
    if args.apply {
        let preview = editing::native_crop_preview(&m, selection, &AtomicBool::new(false))?;
        let preview_sha = editing::hash(&preview.image)?;
        if receipt.as_ref().is_none_or(|(_, sha)| *sha != preview_sha)
            || args
                .preview_sha256
                .as_ref()
                .is_some_and(|sha| *sha != preview_sha)
        {
            return Err(guidance_error(
                "crop_preview_required",
                "Crop pixels or chosen ratio differ from the inspected proposal; preview again.",
                json!({"tool":"bdm_crop","action":"preview_exact_ratio_and_bbox"}),
            ));
        }
        let saved = repo.commit_repair(m.id, &preview)?;
        let saved = if args.overwrite_original {
            repo.commit_current_edit_overwrite(saved.id)?
        } else {
            saved
        };
        storage(repo.connection.execute(
            "UPDATE text_artifacts SET state='needs_review' WHERE media_id=?1 AND is_current=1",
            [m.id],
        ))?;
        repo.audit(
            "agent_crop",
            &json!({"id":m.id,"sha256":saved.sha256,"overwrite_original":args.overwrite_original,"reason":args.reason,"model":args.model})
                .to_string(),
        )?;
        settings
            .previews
            .lock()
            .map_err(|_| IngestError::Storage)?
            .remove(&key);
        Ok(result(
            json!({"saved":true,"media":info(repo,&saved)?,"bucket_plan":bucket,"next":{"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Inspect the saved pixels; use the new hash before annotation."}}),
        ))
    } else {
        let source = json!(["crop", m.id, m.sha256, ratio, selection]).to_string();
        let prepared = super::preview::prepare(settings, &source, &args.preview, || {
            let preview = editing::native_crop_preview(&m, selection, &AtomicBool::new(false))?;
            let sha = editing::hash(&preview.image)?;
            Ok((
                storage(image::open(&preview.image))?,
                json!({"sha256":sha,"training":preview.training}),
            ))
        })?;
        let preview_sha = prepared.facts()["sha256"]
            .as_str()
            .ok_or(IngestError::Storage)?
            .to_owned();
        let training = prepared.facts()["training"].clone();
        settings
            .previews
            .lock()
            .map_err(|_| IngestError::Storage)?
            .insert(key, (ratio.to_owned(), preview_sha.clone()));
        Ok(prepared.reply(
            json!({"saved":false,"media_id":m.id,"expected_sha256":m.sha256,"selection":selection,"training":training,"ratio":ratio,"bucket_plan":bucket,"preview_sha256":preview_sha,"bbox_1000_xyxy":args.bbox_1000_xyxy,
                "proposal":{"ratio":ratio,"reason":args.reason,"model":args.model,"source_bbox_1000_xyxy":args.bbox_1000_xyxy,"native_selection":selection,"ratio_tolerance":0.02},
                "next":{"tool":"bdm_crop","args":{"media_id":m.id,"expected_sha256":m.sha256,"bbox_1000_xyxy":args.bbox_1000_xyxy,"ratio":ratio,"preview_sha256":preview_sha,"apply":true},"hint":"Apply only if this preview improves composition; retain reason and model. Otherwise revise preview or keep unchanged."}}),
            &args.preview,false,
        ))
    }
}
pub(super) fn restore(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: RestoreArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    original(&m, settings)?;
    if !settings
        .seen
        .lock()
        .map_err(|_| IngestError::Storage)?
        .contains(&format!("original:{}", m.id))
    {
        return Err(guidance_error(
            "original_not_viewed",
            "Inspect the complete original before replacing the current edit.",
            json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":true},"hint":"Restore only to expand a prior crop, then inspect current again."}),
        ));
    }
    let saved = repo.restore_downloaded_original(m.id)?;
    repo.audit(
        "agent_restore",
        &json!({"id":m.id,"reason":args.reason,"model":args.model}).to_string(),
    )?;
    let mut response = info(repo, &saved)?;
    response["next"] = json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Restored pixels require fresh inspection before crop or annotation."});
    Ok(result(response))
}

pub(super) fn annotate(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: AnnotationArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    let source = provenance(&args.reason, &args.model)?;
    let lock = repo.media_lock.clone();
    let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    seen(settings, &m.sha256)?;
    if args.require_final_assessment {
        let review = repo.agent_review_value(m.id)?;
        let eligible = review.as_ref().is_some_and(|r| {
            r["image_sha256"] == m.sha256
                && r["decision"] == "keep"
                && r["report"]["stage"].as_str().unwrap_or("final") == "final"
        });
        if !eligible {
            return Err(guidance_error("final_assessment_required", "Full curation must assess and pass the actual final image before writing its training annotation.",
                json!({"tool":"bdm_assess","args":{"media_id":m.id,"expected_sha256":m.sha256,"stage":"final"},"hint":"Resolve any pending crop first. Standalone annotation may omit require_final_assessment."})));
        }
    }
    let regions_only = args.caption.is_none()
        && args.tags.is_none()
        && (args.text_regions.is_some()
            || args.visual_regions.is_some()
            || args.special_elements.is_some());
    if args.caption.is_none()
        && args.tags.is_none()
        && args.review_reasons.is_none()
        && !regions_only
    {
        return Err(guidance_error(
            "empty_annotation",
            "Supply caption and/or tags, or review_reasons for a review-only decision.",
            json!({"tool":"bdm_save_annotation","hint":"caption is visual prose; tags is an array of generic terms."}),
        ));
    }
    let rules = tag_rules(repo, &m)?;
    let normalized = bdm_domain::tags::normalize_media_tags(&m, &rules);
    let existing = artifacts(repo, m.id)?;
    let mut saved = Vec::new();
    let mut preserved = Vec::new();
    let mut readback = Vec::new();
    let mut outputs = Vec::new();
    let mut rejected = Vec::new();
    let mut rejection_details = Vec::new();
    let mut accepted = Vec::new();
    let mut tag_changes = Value::Null;
    // Decide preservation before validating unused replacement text. A protected
    // caption must not block a tags-only continuation (or vice versa).
    for (kind, provided) in [
        ("caption", args.caption.is_some()),
        ("tags", args.tags.is_some()),
    ] {
        if !provided {
            continue;
        }
        let path = m
            .path
            .with_extension(if kind == "tags" { "tags.txt" } else { "txt" });
        let protected = existing
            .iter()
            .any(|a| a.kind == kind && (a.is_generated_output() || a.reviewed));
        let manual = match fs::read(&path) {
            Ok(bytes) => {
                !bytes.iter().all(u8::is_ascii_whitespace)
                    && !existing
                        .iter()
                        .any(|a| a.kind == kind && a.content.as_bytes() == bytes)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(IngestError::StorageDetails(error.to_string())),
        };
        if !args.overwrite && (protected || manual) {
            preserved.push(kind);
        }
    }
    if let Some(caption) = &args.caption {
        if !preserved.contains(&"caption") {
            if caption.trim().is_empty()
                || caption.len() > 8192
                || caption.chars().any(char::is_control)
                || ai::identity::caption_mentions_identity(
                    caption,
                    &normalized,
                    &rules,
                    &m.post.tag_string_copyright,
                )
            {
                return Err(guidance_error("invalid_caption", "Use nonempty visual prose (<=8192 bytes), without artist/character/copyright identity prefixes or control characters. Put exact visible signatures in text_regions.",
                    json!({"tool":"bdm_save_annotation","args":{"media_id":m.id,"expected_sha256":m.sha256},"hint":"Correct caption only; do not prepend identities. Server adds them."})));
            }
            outputs.push((
                "caption",
                ai::format_caption(caption, &normalized, "at", "plain"),
            ));
        }
    }
    if let Some(tags) = &args.tags {
        if !preserved.contains(&"tags") {
            if tags.is_empty() || tags.len() > 512 || tags.iter().any(|t| t.len() > 256) {
                return Err(guidance_error(
                    "invalid_tags",
                    "tags must contain 1..512 strings of at most 256 bytes each.",
                    json!({"tool":"bdm_save_annotation","hint":"Submit an array, not a comma-separated string."}),
                ));
            }
            for tag in tags {
                match ai::identity::check_visual_tag(tag, &rules) {
                    Ok(term) => {
                        if !accepted.contains(&term) {
                            accepted.push(term);
                        }
                    }
                    Err(code) => {
                        rejected.push(tag.clone());
                        rejection_details.push(json!({"tag":tag,"code":code}));
                    }
                }
            }
            if !accepted.is_empty() {
                let baseline =
                    baseline_visual_tags(&m, &rules, &existing, &annotation_details(repo, m.id)?);
                let removed: Vec<_> = baseline
                    .iter()
                    .filter(|tag| !accepted.contains(tag))
                    .collect();
                tag_changes = json!({"baseline_count":baseline.len(),"removed_tags":removed,"added_tags":accepted.iter().filter(|t|!baseline.contains(t)).collect::<Vec<_>>(),"large_reduction":tag_reduction_is_large(baseline.len(),removed.len())});
                if tag_reduction_is_large(baseline.len(), removed.len()) {
                    return Err(guidance_error("tag_coverage_incomplete", "Large ordinary-tag reduction requires reinspection before replacement. Nothing in this call was saved. Redundancy cleanup is allowed; do not compress full annotation into highlights or blindly restore contradicted tags. A reason/overwrite cannot bypass the anomaly check.",
                        json!({"tool":"bdm_save_annotation","args":{"media_id":m.id,"expected_sha256":m.sha256},"removed_tags":removed,"baseline_tags":baseline,"tag_changes":tag_changes,"accepted_tags":accepted,"tag_rejections":rejection_details,"hint":"Review whether removed concepts are genuinely redundant with retained ones. Restore lost independent detail; do not pad with unrelated tags. If large reduction remains necessary, defer for human review instead of writing an excuse or bypassing the service."})));
                }
                // Merge only verified identities and model-verified visual tags.
                // Source meta/protected tags must never leak back into training TXT.
                outputs.push((
                    "tags",
                    ai::format_caption(&accepted.join(", "), &normalized, "at", "plain"),
                ));
            }
        }
    }
    // Omitted structured fields preserve prior metadata; explicit [] clears it.
    let mut details = annotation_details(repo, m.id)?;
    let previous_details = details.clone();
    let details_requested = args.text_regions.is_some()
        || args.special_elements.is_some()
        || args.visual_regions.is_some();
    if details
        .image_sha256
        .as_ref()
        .is_some_and(|sha| sha != &m.sha256)
        && ((!details.text_regions.is_empty() && args.text_regions.is_none())
            || (!details.visual_regions.is_empty() && args.visual_regions.is_none())
            || (!details.special_elements.is_empty() && args.special_elements.is_none()))
    {
        return Err(guidance_error("stale_annotation_details", "Regions refer to an older crop. Inspect the current image and explicitly replace or clear old region fields.",
            json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Recheck text_regions, visual_regions and special_elements for the new pixels."})));
    }
    if let Some(regions) = args.text_regions {
        if regions.len() > 64 || regions.iter().any(|r| !r.is_valid()) {
            return Err(guidance_error("invalid_text_regions", "Use <=64 regions with valid bbox/kind. Legibility: readable/partial/unreadable/decorative. Unreadable/decorative text is exactly 'unreadable text'; partial contains only recognized characters. Optional confidence is 0..1, language <=64 bytes, appearance <=1024 bytes.",
                json!({"tool":"bdm_save_annotation","hint":"Coordinates refer to the full current image. Fix the region, not the caption."})));
        }
        details.text_regions = regions;
    }
    if let Some(special) = args.special_elements {
        if special.len() > 2
            || special
                .iter()
                .any(|e| !matches!(e.as_str(), "x_ray" | "cross_section"))
            || special.iter().collect::<BTreeSet<_>>().len() != special.len()
        {
            return Err(guidance_error(
                "invalid_special_elements",
                "Only unique x_ray and cross_section are accepted.",
                json!({"tool":"bdm_save_annotation","hint":"Keep protocol enum underscores; [] explicitly clears the field."}),
            ));
        }
        details.special_elements = special;
    }
    if let Some(regions) = args.visual_regions {
        if regions.len() > 64 || regions.iter().any(|r| !r.is_valid()) {
            return Err(guidance_error("invalid_visual_regions", "Use <=64 visual regions, normalized bbox, supported kind, description <=2048 bytes, relation <=512 bytes, confidence null or 0..1.",
                json!({"tool":"bdm_save_annotation","hint":"Kinds: subject/background/sticker/overlay/embedded_image/detail_inset/x_ray/cross_section. Do not confuse inset cutaways with superimposed x-ray views."})));
        }
        details.visual_regions = regions;
    }
    if args.review_reasons.as_ref().is_some_and(|reasons| {
        reasons.len() > 16
            || reasons
                .iter()
                .any(|r| r.trim().is_empty() || r.len() > 512 || r.chars().any(char::is_control))
    }) {
        return Err(guidance_error(
            "invalid_review_reasons",
            "Use <=16 nonempty review reasons, each <=512 bytes without control characters.",
            json!({"action":"correct_request","fields":["review_reasons"]}),
        ));
    }
    if args.require_final_assessment {
        let review = repo.agent_review_value(m.id)?.ok_or(IngestError::Storage)?;
        let mut required: Vec<RetainedElement> =
            serde_json::from_value(review["report"]["retained_elements"].clone())
                .unwrap_or_default();
        if review["report"]["watermark_present"] == true
            && !required.iter().any(|e| {
                matches!(
                    e,
                    RetainedElement::Watermark | RetainedElement::Logo | RetainedElement::Signature
                )
            })
        {
            required.push(RetainedElement::Watermark);
        }
        let missing: Vec<_> = required
            .into_iter()
            .filter(|element| !match element {
                RetainedElement::Text => details.text_regions.iter().any(|r| r.kind != "watermark"),
                RetainedElement::Watermark => {
                    details.text_regions.iter().any(|r| r.kind == "watermark")
                        || details.visual_regions.iter().any(|r| r.kind == "watermark")
                }
                RetainedElement::Signature => {
                    details.text_regions.iter().any(|r| r.kind == "watermark")
                        || details.visual_regions.iter().any(|r| r.kind == "signature")
                }
                RetainedElement::Logo => details.visual_regions.iter().any(|r| r.kind == "logo"),
                RetainedElement::Sticker => {
                    details.visual_regions.iter().any(|r| r.kind == "sticker")
                }
                RetainedElement::Overlay => {
                    details.visual_regions.iter().any(|r| r.kind == "overlay")
                        || details.text_regions.iter().any(|r| r.kind == "overlay")
                }
            })
            .collect();
        if !missing.is_empty() {
            return Err(guidance_error("retained_elements_bbox_required","Final inspection reported retained text/watermarks/stickers. Supply matching BBoxes on the final current image before saving; preserve composition instead of forcing removal.",json!({"tool":"bdm_save_annotation","missing":missing,"hint":"OCR in text_regions; non-text decorations in visual_regions. Omitted fields can reuse verified current-image regions."})));
        }
    }
    for (kind, content) in outputs {
        repo.write_artifact_locked(&m, kind, &content, &source, "complete", true)?;
        saved.push(kind);
    }
    if (!saved.is_empty() || regions_only) && details_requested {
        details.schema_version = "agent-regions-v1".into();
        details.image_sha256 = Some(m.sha256.clone());
        details.user_hint = Some(args.reason.clone());
    } else {
        // Do not report unsaved proposed regions as if they were persisted.
        details = previous_details;
    }
    if let Some(reasons) = &args.review_reasons {
        details.review_reasons = reasons.clone();
        if !reasons.is_empty() {
            state::save_review(
                repo,
                m.id,
                &m.sha256,
                "defer",
                &json!({"reason":reasons.join("; "),"model":args.model,"review_reasons":reasons}),
                None,
            )?;
            storage(
                repo.connection
                    .execute("UPDATE media SET keep=0 WHERE id=?1", [m.id]),
            )?;
        }
    }
    let current = artifacts(repo, m.id)?;
    let tags_saved = saved.contains(&"tags");
    if tags_saved {
        let tags = current
            .iter()
            .find(|a| a.kind == "tags")
            .ok_or(IngestError::Storage)?;
        details.tags_image_sha256 = Some(m.sha256.clone());
        details.tags_content_sha256 = Some(format!(
            "{:x}",
            sha2::Sha256::digest(tags.content.as_bytes())
        ));
    }
    let details_saved = ((!saved.is_empty() || regions_only) && details_requested)
        || args.review_reasons.is_some()
        || tags_saved;
    if details_saved {
        repo.save_annotation_details(m.id, &details)?;
    }
    let mut verified = true;
    for a in current.iter().filter(|a| saved.contains(&a.kind.as_str())) {
        let path = m
            .path
            .with_extension(if a.kind == "tags" { "tags.txt" } else { "txt" });
        let matches = storage(fs::read(path))? == a.content.as_bytes();
        verified &= matches;
        let content = a.content.chars().take(1600).collect::<String>();
        readback.push(json!({"kind":a.kind,"content":content,"content_truncated":content.len()<a.content.len(),
            "sha256":format!("{:x}",sha2::Sha256::digest(a.content.as_bytes())),"sidecar_matches":matches}));
    }
    let status = if !verified {
        "verification_failed"
    } else if !rejected.is_empty() {
        if saved.is_empty() {
            "needs_correction"
        } else {
            "partial"
        }
    } else if saved.is_empty() && args.review_reasons.is_some() {
        "review_saved"
    } else if saved.is_empty() {
        "preserved"
    } else {
        "saved"
    };
    let char_check = rules.evaluate_media_characters(&m);
    let next = if !verified {
        json!({"action":"stop_and_report","hint":"Saved file differs from database. Do not repeat model calls."})
    } else if !details.review_reasons.is_empty() {
        json!({"action":"human_review_queued","hint":"Do not automatically approve or export this image. Continue other requested IDs; clearing reasons alone does not approve it."})
    } else if !rejected.is_empty() {
        json!({"tool":"bdm_save_annotation","args":{"media_id":m.id,"expected_sha256":m.sha256},
            "hint":"Correct rejected tags only if needed; omit saved caption. Unknown terms may stay in prose. Accepted tags are already saved: overwrite only with authorization. Do not retry unchanged terms."})
    } else if !char_check.ambiguous_bases.is_empty() {
        json!({"operation":"character_override","media_id":m.id,"expected_sha256":m.sha256,"ambiguous_bases":char_check.ambiguous_bases,
            "hint":"Multi-person count tags conflict with automatic character base-tag reduction; inspect whether base and variant depict separate individuals and resolve via character_override."})
    } else {
        json!({"action":"continue_requested_workflow","hint":"Check readback semantics, then assess/annotate the next inspected image as requested. No extra list/view call is needed just to confirm this save."})
    };
    repo.audit("agent_annotation",&json!({"id":m.id,"sha256":m.sha256,"saved":saved,"preserved":preserved,"rejected_tags":rejection_details,"tag_changes":tag_changes,"status":status,"model":args.model,"reason":args.reason,
        "annotation_details":if details_saved {Some(&details)}else{None}}).to_string())?;
    let mut response = json!({"media_id":m.id,"expected_sha256":m.sha256,"status":status,"saved":saved,"preserved":preserved,
        "accepted_tags":accepted,"rejected_tags":rejected,"tag_rejections":rejection_details,"tag_changes":tag_changes,"readback":readback,
        "character_hierarchy":character_hierarchy_json(&char_check),
        "verification":{"sidecars_match":verified,"semantic_approval":false},
        "annotation_details":{"status":if details_saved {"saved"} else {"preserved"},"image_sha256":details.image_sha256,"text_region_count":details.text_regions.len(),"visual_region_count":details.visual_regions.len(),"special_elements":details.special_elements,"review_reasons":details.review_reasons},"next":next});
    if !rejected.is_empty() {
        response["tag_vocabulary"] = tag_vocabulary(&m, &rules);
    }
    Ok(result(response))
}

pub(super) fn assess(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: AssessArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if args.retained_elements.as_ref().is_some_and(|items| {
        items.len() > 6 || items.iter().collect::<BTreeSet<_>>().len() != items.len()
    }) {
        return Err(guidance_error("invalid_retained_elements","Use each retained element kind at most once: text/watermark/sticker/overlay/logo/signature.",json!({"tool":"bdm_assess","action":"correct_final_inventory"})));
    }
    if [
        args.aesthetic,
        args.training_suitability,
        args.composition,
        args.detail,
    ]
    .into_iter()
    .flatten()
    .any(|v| !v.is_finite() || !(0.0..=10.0).contains(&v))
        || args.style.len() > 256
    {
        return Err(IngestError::InvalidMedia);
    }
    let lock = repo.media_lock.clone();
    let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    seen(settings, &m.sha256)?;
    let preliminary = matches!(args.stage, AssessmentStage::Preliminary);
    if !preliminary && args.crop_candidate || preliminary && args.crop_outcome.is_some() {
        return Err(guidance_error("invalid_assessment_stage", "crop_candidate belongs to preliminary assessment; crop_outcome belongs to final assessment.",
            json!({"action":"correct_request","fields":["stage","crop_candidate","crop_outcome"]})));
    }
    let previous = repo.agent_review_value(m.id)?;
    let pending = previous
        .as_ref()
        .filter(|r| r["report"]["stage"] == "preliminary" && r["report"]["crop_candidate"] == true);
    if preliminary && pending.is_some_and(|r| !args.crop_candidate || r["image_sha256"] != m.sha256)
    {
        return Err(guidance_error(
            "crop_first_required",
            "Resolve the existing crop candidate before starting another preliminary assessment.",
            json!({"tool":"bdm_assess","args":{"media_id":m.id,"expected_sha256":m.sha256,"stage":"final"},"hint":"Use verified applied or not_improved crop_outcome; do not reset the candidate."}),
        ));
    }
    if !preliminary {
        if let Some(pending) = pending {
            let before = pending["image_sha256"].as_str().unwrap_or_default();
            let valid = match args.crop_outcome {
                Some(CropOutcome::Applied) => {
                    m.sha256 != before
                        && m.edit
                            .as_ref()
                            .is_some_and(|e| e.operation == "crop" && e.parent_sha256 == before)
                }
                Some(CropOutcome::NotImproved) => {
                    m.sha256 == before
                        && settings
                            .previews
                            .lock()
                            .map_err(|_| IngestError::Storage)?
                            .iter()
                            .any(|((id, sha, _), _)| *id == m.id && sha == &m.sha256)
                }
                None => false,
            };
            if !valid {
                return Err(guidance_error("crop_first_required", "This image was marked improvable by crop. Preview a safe crop, then apply/reinspect/reassess it, or report not_improved after inspecting a preview without changing the original.",
                    json!({"tool":"bdm_crop","args":{"media_id":m.id,"expected_sha256":m.sha256,"apply":false},"hint":"Final crop_outcome needs verified applied or not_improved evidence. Do not queue an early rejection."})));
            }
        } else if args.crop_outcome.is_some() {
            return Err(guidance_error(
                "no_pending_crop",
                "No pending preliminary crop assessment exists for this image.",
                json!({"action":"correct_request","hint":"Omit crop_outcome for ordinary final assessment."}),
            ));
        }
    }
    if (preliminary || matches!(args.decision, Decision::Keep))
        && !annotation_details(repo, m.id)?.review_reasons.is_empty()
    {
        return Err(guidance_error(
            "human_review_required",
            "Resolve manual-review concerns before automatic crop assessment or approval.",
            json!({"action":"leave_for_human_review","hint":"Resolve the recorded concern before explicitly clearing review_reasons and approving."}),
        ));
    }
    if !preliminary && matches!(args.decision, Decision::Keep) {
        let rules = tag_rules(repo, &m)?;
        let char_check = rules.evaluate_media_characters(&m);
        if !char_check.ambiguous_bases.is_empty() {
            return Err(guidance_error(
                "character_hierarchy_review_required",
                "Multi-person count tags conflict with automatic character base-tag reduction; resolve keep_bases or drop_bases before approving KEEP.",
                json!({
                    "operation": "character_override",
                    "media_id": m.id,
                    "expected_sha256": m.sha256,
                    "ambiguous_bases": char_check.ambiguous_bases,
                    "minimum_people": char_check.minimum_people,
                    "reduced_character_count": char_check.reduced_character_count,
                    "hint": "Inspect whether base and variant depict distinct individuals (keep_bases) or only the variant is named (drop_bases)."
                }),
            ));
        }
    }
    let decision = match (preliminary, args.decision) {
        (true, _) => "defer",
        (false, Decision::Keep) => "keep",
        (false, Decision::Reject) => "reject",
        (false, Decision::Defer) => "defer",
    };
    let mut report = storage(serde_json::to_value(&args))?;
    report["proposed_decision"] = json!(args.decision);
    report["decision"] = json!(decision);
    let transaction = storage(repo.connection.unchecked_transaction())?;
    state::save_review(repo, m.id, &m.sha256, decision, &report, None)?;
    if !preliminary {
        storage(repo.connection.execute("INSERT INTO media_quality(media_id,aesthetic,watermark_free,provenance) VALUES(?1,?2,?3,'{}') ON CONFLICT(media_id) DO UPDATE SET aesthetic=excluded.aesthetic,watermark_free=excluded.watermark_free",params![m.id,args.aesthetic,args.watermark_present.map(|v|!v)]))?;
    }
    storage(repo.connection.execute(
        "UPDATE media SET keep=?2 WHERE id=?1",
        params![m.id, decision == "keep"],
    ))?;
    repo.audit("agent_assessment", &report.to_string())?;
    storage(transaction.commit())?;
    let next = if preliminary && args.crop_candidate {
        json!({"tool":"bdm_crop","args":{"media_id":m.id,"expected_sha256":m.sha256,"apply":false},"hint":"Choose a composition-preserving crop using existing ratios. Preview then apply, inspect the saved current image, and call final assessment with crop_outcome=applied. If the preview harms expression, leave original and reassess with not_improved."})
    } else if preliminary {
        json!({"tool":"bdm_assess","args":{"media_id":m.id,"expected_sha256":m.sha256,"stage":"final"},"hint":"Preliminary scores are not final approval/rejection."})
    } else if decision == "keep" {
        json!({"tool":"bdm_save_annotation","args":{"media_id":m.id,"expected_sha256":m.sha256,"require_final_assessment":true},"hint":"If annotation was requested, describe the actual final pixels; omit watermarks removed by crop. Otherwise continue the requested workflow."})
    } else {
        json!({"action":"continue_next_image","hint":"Reject is pending human deletion review; defer awaits review. Do not generate full-curation training TXT for this image."})
    };
    Ok(result(
        json!({"id":m.id,"stage":args.stage,"crop_candidate":args.crop_candidate,"decision":decision,"queued_for_deletion":decision=="reject","files_deleted":0,"next":next}),
    ))
}

pub(super) fn scan(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ScanArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    let ids = args.media_ids.into_iter().collect::<BTreeSet<_>>();
    if ids.len() < 2
        || ids.len() > 64
        || args
            .similarity
            .is_some_and(|s| !s.is_finite() || !(0.85..=1.0).contains(&s))
    {
        return Err(IngestError::InvalidMedia);
    }
    for id in &ids {
        media(repo, settings, *id, None)?;
    }
    // Analysis runs outside the media mutation lock. visual::run revalidates
    // and commits under a short lock for each analyzed image.
    let mut job = repo.new_workflow("agent-dedup", ids.iter().copied().collect())?;
    job.dismissed = true;
    job.review_similarity = Some(args.similarity.unwrap_or(0.95));
    crate::visual::run(
        repo,
        &mut job,
        &settings.project_root.join("models/dinov3"),
        &AtomicBool::new(false),
        |_| {},
    )?;
    let candidates = repo
        .list_candidates()?
        .into_iter()
        .filter(|p| p.state == "pending" && ids.contains(&p.first) && ids.contains(&p.second))
        .collect::<Vec<_>>();
    repo.audit(
        "agent_duplicate_scan",
        &json!({"job":job.id,"ids":ids,"state":job.state}).to_string(),
    )?;
    let count = candidates.len();
    Ok(result(
        json!({"state":job.state,"error":job.error,"candidate_count":count,"candidates":candidates.into_iter().take(24).collect::<Vec<_>>(),"more_pending":count>24,"files_deleted":0,
            "next":{"action":"inspect_pairs_or_report_scan_error","tool":"bdm_view_image","hint":"On analysis failure report it; do not claim dedup complete. Otherwise view both candidates, resolve, then rescan only if more pending pairs remain."}}),
    ))
}

pub(super) fn pair(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: PairArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if args.first_id == args.second_id
        || args
            .survivor_id
            .is_some_and(|id| id != args.first_id && id != args.second_id)
    {
        return Err(IngestError::InvalidMedia);
    }
    let lock = repo.media_lock.clone();
    let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
    let first = media(
        repo,
        settings,
        args.first_id,
        Some(&args.expected_sha256[0]),
    )?;
    let second = media(
        repo,
        settings,
        args.second_id,
        Some(&args.expected_sha256[1]),
    )?;
    seen(settings, &first.sha256)?;
    seen(settings, &second.sha256)?;
    let report = json!({"first_id":first.id,"second_id":second.id,"survivor_id":args.survivor_id,"reason":args.reason,"model":args.model});
    if let Some(id) = args.survivor_id {
        let (keep, reject) = if first.id == id {
            (&first, &second)
        } else {
            (&second, &first)
        };
        state::save_review(
            repo,
            reject.id,
            &reject.sha256,
            "reject",
            &report,
            Some((keep.id, &keep.sha256)),
        )?;
        state::save_review(repo, keep.id, &keep.sha256, "keep", &report, None)?;
        storage(
            repo.connection
                .execute("UPDATE media SET keep=1 WHERE id=?1", [keep.id]),
        )?;
    } else {
        let mut candidate = repo
            .list_candidates()?
            .into_iter()
            .find(|p| p.first == first.id.min(second.id) && p.second == first.id.max(second.id))
            .unwrap_or(bdm_domain::dedup::DuplicateCandidate {
                first: first.id.min(second.id),
                second: first.id.max(second.id),
                phash_distance: None,
                cosine: None,
                model_version: None,
                state: "pending".into(),
            });
        candidate.state = "rejected".into();
        repo.save_candidate(&candidate)?;
        for m in [&first, &second] {
            state::save_review(repo, m.id, &m.sha256, "keep", &report, None)?;
        }
    }
    // Suppress automatic deletion by the ordinary dedup worker while the AI's
    // chosen removal is still awaiting final deletion review.
    let candidate = bdm_domain::dedup::DuplicateCandidate {
        first: first.id.min(second.id),
        second: first.id.max(second.id),
        phash_distance: None,
        cosine: None,
        model_version: None,
        state: "rejected".into(),
    };
    repo.save_candidate(&candidate)?;
    repo.audit("agent_duplicate_decision", &report.to_string())?;
    Ok(result(
        json!({"decision":report,"files_deleted":0,"next":{"action":"continue_requested_workflow","hint":"Resolve the next returned pair; rescan if more_pending was true. Final deletion stays in the UI review queue."}}),
    ))
}

pub(super) fn delete_rejected(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: DeleteRejectedArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if !args.confirm {
        return Err(IngestError::StorageDetails(
            json!({"code":"confirmation_required","message":"confirm=true required"}).to_string(),
        ));
    }
    if args.media_ids.is_empty() || args.media_ids.len() > 64 {
        return Err(IngestError::InvalidMedia);
    }
    let mut ids = std::collections::BTreeSet::new();
    for &id in &args.media_ids {
        if id <= 0 || !ids.insert(id) {
            return Err(IngestError::InvalidMedia);
        }
        let row: Option<String> = storage(
            repo.connection
                .query_row(
                    "SELECT image_sha256 FROM agent_reviews WHERE media_id=?1 AND decision='reject'",
                    [id],
                    |r| r.get(0),
                )
                .optional(),
        )?;
        let Some(sha) = row else {
            return Err(IngestError::Integrity);
        };
        media(repo, settings, id, Some(&sha))?;
    }
    repo.delete_review_scope(&ids)?;
    let deleted: Vec<i64> = ids.iter().copied().collect();
    repo.audit(
        "agent_delete_rejected",
        &json!({"media_ids":deleted,"reason":args.reason,"model":args.model}).to_string(),
    )?;
    Ok(result(json!({
        "deleted_ids": deleted,
        "deleted_count": deleted.len(),
        "files_deleted": deleted.len(),
    })))
}

pub(super) fn delete_media(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: DeleteMediaArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if !args.confirm {
        return Err(guidance_error(
            "confirmation_required",
            "confirm=true required to permanently delete media.",
            json!({"action":"confirm_delete"}),
        ));
    }
    if args.media_ids.is_empty() || args.media_ids.len() > 64 {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply between 1 and 64 media_ids.",
            json!({"action":"correct_request","fields":["media_ids"]}),
        ));
    }
    if let Some(hashes) = &args.expected_sha256 {
        if hashes.len() != args.media_ids.len() {
            return Err(guidance_error(
                "invalid_arguments",
                "expected_sha256 length must match media_ids length.",
                json!({"action":"correct_request","fields":["expected_sha256"]}),
            ));
        }
    }
    let mut ids = BTreeSet::new();
    for (index, &id) in args.media_ids.iter().enumerate() {
        if id <= 0 || !ids.insert(id) {
            return Err(guidance_error(
                "invalid_arguments",
                "media_ids must contain distinct positive integer IDs.",
                json!({"action":"correct_request","fields":["media_ids"]}),
            ));
        }
        let current = media(repo, settings, id, None)?;
        let expected = args
            .expected_sha256
            .as_ref()
            .map_or(current.sha256.as_str(), |hashes| hashes[index].as_str());
        media(repo, settings, id, Some(expected))?;
    }
    if let Some(survivor) = args.survivor_id {
        if survivor <= 0 || ids.contains(&survivor) {
            return Err(guidance_error(
                "invalid_arguments",
                "survivor_id must be a positive media ID outside media_ids.",
                json!({"action":"correct_request","fields":["survivor_id"]}),
            ));
        }
        media(repo, settings, survivor, None)?;
    }
    repo.delete_media(&ids, args.survivor_id, &args.reason)?;
    let deleted: Vec<i64> = ids.iter().copied().collect();
    repo.audit(
        "agent_delete_media",
        &json!({
            "media_ids": deleted,
            "survivor_id": args.survivor_id,
            "reason": args.reason,
            "model": args.model,
        })
        .to_string(),
    )?;
    Ok(result(json!({
        "deleted_ids": deleted,
        "deleted_count": deleted.len(),
        "files_deleted": deleted.len(),
        "survivor_id": args.survivor_id,
    })))
}

pub(super) fn overwrite_media(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: OverwriteMediaArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if !args.confirm {
        return Err(guidance_error(
            "confirmation_required",
            "confirm=true required to permanently overwrite media.",
            json!({"action":"confirm_overwrite"}),
        ));
    }
    if args.source_path.is_some() == args.commit_current_edit {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply either source_path OR commit_current_edit=true, never both or neither.",
            json!({"action":"correct_request","fields":["source_path","commit_current_edit"]}),
        ));
    }
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    let (saved, mode) = if let Some(raw) = args.source_path.as_deref() {
        let source_path = validate_external_image_file(raw, &settings.library_root, "source_path")?;
        let minimum_short_side = args.minimum_short_side.unwrap_or(1);
        if !bdm_domain::ingest::valid_minimum_short_side(minimum_short_side) {
            return Err(guidance_error(
                "invalid_arguments",
                "minimum_short_side must be between 1 and 16384.",
                json!({"action":"correct_request","fields":["minimum_short_side"]}),
            ));
        }
        let flatten = args.flatten_transparency.unwrap_or(m.flatten_transparency);
        let saved = repo.overwrite_media_from_file(
            m.id,
            &args.expected_sha256,
            &source_path,
            minimum_short_side,
            flatten,
        )?;
        (saved, "source_path")
    } else {
        let downloaded = m
            .path
            .parent()
            .ok_or(IngestError::Storage)?
            .join(format!("downloaded-original.{}", m.post.file_ext));
        if m.edit.is_none() && !downloaded.is_file() {
            return Err(guidance_error(
                "nothing_to_overwrite",
                "Image has no edited version or preserved original to commit.",
                json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false}}),
            ));
        }
        let saved = repo.commit_current_edit_overwrite(m.id)?;
        (saved, "commit_current_edit")
    };
    repo.audit(
        "agent_overwrite_media",
        &json!({
            "id": saved.id,
            "sha256": saved.sha256,
            "mode": mode,
            "reason": args.reason,
            "model": args.model,
        })
        .to_string(),
    )?;
    Ok(result(json!({
        "overwritten": true,
        "mode": mode,
        "media": info(repo, &saved)?,
        "next": {
            "tool": "bdm_view_image",
            "args": {"media_id": saved.id, "original": false},
            "hint": "Inspect overwritten image pixels before assessing or annotating."
        }
    })))
}

fn validate_external_image_file(
    raw: &str,
    library_root: &Path,
    field: &str,
) -> Result<PathBuf, IngestError> {
    if raw.is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(guidance_error(
            "invalid_arguments",
            "Image paths must be non-empty valid paths without control characters.",
            json!({"action":"correct_request","fields":[field]}),
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(guidance_error(
            "invalid_arguments",
            "Image path must be an absolute path.",
            json!({"action":"correct_request","fields":[field]}),
        ));
    }
    if !path.is_file() {
        return Err(guidance_error(
            "file_not_found",
            &format!("Local file does not exist or is not a regular file: {raw}"),
            json!({"action":"correct_request","fields":[field]}),
        ));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
        return Err(guidance_error(
            "unsupported_media_type",
            &format!("Unsupported local image extension for {raw}; expected png/jpg/jpeg/webp."),
            json!({"action":"correct_request","fields":[field]}),
        ));
    }
    let canonical = storage(fs::canonicalize(path))?;
    if canonical.starts_with(library_root) {
        return Err(guidance_error(
            "invalid_arguments",
            "Cannot read replacement files from inside the configured library_root.",
            json!({"action":"correct_request","fields":[field]}),
        ));
    }
    Ok(canonical)
}

fn validate_local_import_paths(
    paths: &[String],
    library_root: &Path,
) -> Result<Vec<PathBuf>, IngestError> {
    let mut validated = Vec::with_capacity(paths.len());
    let mut seen_paths = BTreeSet::new();
    for raw in paths {
        let canonical = validate_external_image_file(raw, library_root, "paths")?;
        if !seen_paths.insert(canonical.clone()) {
            return Err(guidance_error(
                "invalid_arguments",
                "paths contains duplicate file paths.",
                json!({"action":"correct_request","fields":["paths"]}),
            ));
        }
        validated.push(canonical);
    }
    Ok(validated)
}

fn resolve_target_collection(
    repo: &mut SqliteCatalog,
    collection_id: Option<i64>,
    collection: Option<String>,
) -> Result<(i64, String, bool), IngestError> {
    if let Some(id) = collection_id {
        if id <= 0 {
            return Err(guidance_error(
                "invalid_arguments",
                "collection_id must be a positive integer.",
                json!({"action":"correct_request","fields":["collection_id"]}),
            ));
        }
        let tag: Option<String> = storage(
            repo.connection
                .query_row("SELECT tag FROM collections WHERE id=?1", [id], |r| {
                    r.get(0)
                })
                .optional(),
        )?;
        let Some(tag) = tag else {
            return Err(guidance_error(
                "collection_not_found",
                "No collection found with this collection_id.",
                json!({"tool":"bdm_collections"}),
            ));
        };
        return Ok((id, tag, false));
    }
    let raw_tag = collection.unwrap_or_default();
    let trimmed = raw_tag.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(guidance_error(
            "invalid_arguments",
            "collection must be a nonempty tag string.",
            json!({"action":"correct_request","fields":["collection"]}),
        ));
    }
    let existing: Option<(i64, String)> = storage(
        repo.connection
            .query_row(
                "SELECT id, tag FROM collections WHERE tag=?1 ORDER BY id LIMIT 1",
                [trimmed],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional(),
    )?;
    if let Some((id, tag)) = existing {
        return Ok((id, tag, false));
    }
    let added = repo.add_query(trimmed)?;
    Ok((added.record.id, added.record.name, added.created))
}

pub(super) fn import_local(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ImportLocalArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    if args.paths.is_empty() || args.paths.len() > 64 {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply between 1 and 64 local image file paths.",
            json!({"action":"correct_request","fields":["paths"]}),
        ));
    }
    if args.collection_id.is_some() == args.collection.is_some() {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply exactly one of collection_id or collection.",
            json!({"action":"correct_request","fields":["collection_id","collection"]}),
        ));
    }
    let rating = args.rating.unwrap_or_else(|| "g".into());
    if !matches!(rating.as_str(), "g" | "s" | "q" | "e") {
        return Err(guidance_error(
            "invalid_arguments",
            "rating must be one of g, s, q, e.",
            json!({"action":"correct_request","fields":["rating"]}),
        ));
    }
    let minimum_short_side = args
        .minimum_short_side
        .unwrap_or_else(bdm_domain::ingest::default_minimum_short_side);
    if !bdm_domain::ingest::valid_minimum_short_side(minimum_short_side) {
        return Err(guidance_error(
            "invalid_arguments",
            "minimum_short_side must be between 1 and 16384.",
            json!({"action":"correct_request","fields":["minimum_short_side"]}),
        ));
    }
    let flatten_transparency = args
        .flatten_transparency
        .unwrap_or_else(bdm_domain::ingest::default_flatten_transparency);
    let artist = args.artist.unwrap_or_default();
    let character = args.character.unwrap_or_default();
    let general_tags = args.general_tags.unwrap_or_default();
    for (field, value) in [
        ("artist", &artist),
        ("character", &character),
        ("general_tags", &general_tags),
    ] {
        if value.contains('\0') || value.chars().any(char::is_control) {
            return Err(guidance_error(
                "invalid_arguments",
                "Tags must not contain control characters.",
                json!({"action":"correct_request","fields":[field]}),
            ));
        }
    }
    let validated_paths = validate_local_import_paths(&args.paths, &settings.library_root)?;
    let (collection_id, collection_tag, collection_created) =
        resolve_target_collection(repo, args.collection_id, args.collection)?;

    let mut items = Vec::with_capacity(validated_paths.len());
    let mut imported_ids = Vec::new();
    let mut duplicate_ids = Vec::new();
    for path in validated_paths {
        let spec = crate::ingest::LocalImportSpec {
            path: path.clone(),
            collection_id,
            minimum_short_side,
            flatten_transparency,
            keep: args.keep,
            artist: artist.clone(),
            character: character.clone(),
            general_tags: general_tags.clone(),
            rating: rating.clone(),
        };
        let outcome = repo.import_local_file(&settings.library_root, &spec)?;
        if outcome.imported {
            imported_ids.push(outcome.media.id);
        } else {
            duplicate_ids.push(outcome.media.id);
        }
        items.push(json!({
            "path": path,
            "id": outcome.media.id,
            "sha256": outcome.media.sha256,
            "md5": outcome.media.post.md5,
            "dimensions": outcome.media.dimensions(),
            "keep": outcome.media.keep,
            "status": if outcome.imported { "imported" } else { "duplicate_attached" },
        }));
    }

    repo.audit(
        "agent_import_local",
        &json!({
            "collection_id": collection_id,
            "collection": collection_tag,
            "collection_created": collection_created,
            "imported_ids": imported_ids,
            "duplicate_ids": duplicate_ids,
            "reason": args.reason,
            "model": args.model,
        })
        .to_string(),
    )?;

    Ok(result(json!({
        "collection_id": collection_id,
        "collection": collection_tag,
        "collection_created": collection_created,
        "imported_count": imported_ids.len(),
        "duplicate_count": duplicate_ids.len(),
        "items": items,
        "next": {
            "tool": "bdm_view_image",
            "hint": "Inspect each imported image with bdm_view_image before cropping, assessing, or annotating."
        }
    })))
}

fn resolve_scoped_media(
    repo: &SqliteCatalog,
    collection: Option<&str>,
    collection_id: Option<i64>,
    media_ids: Option<&[i64]>,
) -> Result<(Vec<StoredMedia>, bool), IngestError> {
    let selectors = usize::from(collection.is_some())
        + usize::from(collection_id.is_some())
        + usize::from(media_ids.is_some());
    if selectors > 1 {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply at most one of collection, collection_id, or media_ids.",
            json!({"action":"correct_request","fields":["collection","collection_id","media_ids"]}),
        ));
    }
    if let Some(ids) = media_ids {
        if ids.is_empty() || ids.len() > 256 {
            return Err(guidance_error(
                "invalid_arguments",
                "media_ids must contain 1..=256 IDs.",
                json!({"action":"correct_request","fields":["media_ids"]}),
            ));
        }
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            let m = repo.media_by_id(id)?.ok_or_else(|| {
                guidance_error(
                    "media_not_found",
                    "No image with this media_id.",
                    json!({"tool":"bdm_list_media"}),
                )
            })?;
            out.push(m);
        }
        return Ok((out, true));
    }
    let cid = if let Some(id) = collection_id {
        let exists: bool = storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM collections WHERE id=?1)",
            [id],
            |r| r.get(0),
        ))?;
        if !exists {
            return Err(guidance_error(
                "collection_not_found",
                "No collection found with this collection_id.",
                json!({"tool":"bdm_collections"}),
            ));
        }
        Some(id)
    } else if let Some(tag) = collection {
        let trimmed = tag.trim();
        let found: Option<i64> = storage(
            repo.connection
                .query_row(
                    "SELECT id FROM collections WHERE tag=?1 ORDER BY id LIMIT 1",
                    [trimmed],
                    |r| r.get(0),
                )
                .optional(),
        )?;
        let Some(id) = found else {
            return Err(guidance_error(
                "collection_not_found",
                "No collection found with this tag.",
                json!({"tool":"bdm_collections"}),
            ));
        };
        Some(id)
    } else {
        None
    };
    if let Some(cid) = cid {
        let mut q = storage(
            repo.connection
                .prepare("SELECT DISTINCT media_id FROM collection_media WHERE collection_id=?1 ORDER BY media_id"),
        )?;
        let ids: Vec<i64> = storage(
            q.query_map([cid], |r| r.get(0))
                .and_then(|rows| rows.collect()),
        )?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(m) = repo.media_by_id(id)? {
                out.push(m);
            }
        }
        Ok((out, true))
    } else {
        Ok((repo.list_media()?, false))
    }
}

fn relations_summary(
    rules: &bdm_domain::tags::TagRules,
    media: &[StoredMedia],
    scoped: bool,
) -> Value {
    let verified: Vec<_> = rules
        .characters
        .iter()
        .filter(|r| r.verified)
        .map(|r| json!({"base": r.base, "variant": r.variant, "evidence": r.evidence}))
        .collect();
    let pending: Vec<_> = rules
        .characters
        .iter()
        .filter(|r| !r.verified)
        .map(|r| json!({"base": r.base, "variant": r.variant, "evidence": r.evidence}))
        .collect();
    let rejected: Vec<_> = rules
        .rejected_characters
        .iter()
        .map(|(base, variant)| json!({"base": base, "variant": variant}))
        .collect();
    let mut scope_chars = BTreeSet::new();
    if scoped {
        for m in media {
            scope_chars.extend(rules.evaluate_media_characters(m).raw_characters);
        }
    } else {
        for (tag, cat) in &rules.categories {
            if *cat == 4 {
                scope_chars.insert(tag.clone());
            }
        }
    }
    let unchecked_characters: Vec<_> = scope_chars
        .iter()
        .filter(|c| !rules.discovered_characters.contains(*c))
        .cloned()
        .collect();
    let mut ambiguous_media = Vec::new();
    let mut overridden_media = Vec::new();
    for m in media {
        let check = rules.evaluate_media_characters(m);
        if !check.ambiguous_bases.is_empty() {
            ambiguous_media.push(json!({
                "media_id": m.id,
                "sha256": m.sha256,
                "keep": m.keep,
                "hierarchy": character_hierarchy_json(&check),
                "character_override": m.character_override,
            }));
        } else if !m.character_override.is_empty() {
            overridden_media.push(json!({
                "media_id": m.id,
                "sha256": m.sha256,
                "character_override": m.character_override,
                "hierarchy": character_hierarchy_json(&check),
            }));
        }
    }
    json!({
        "verified": verified,
        "pending": pending,
        "rejected": rejected,
        "unchecked_character_count": unchecked_characters.len(),
        "unchecked_characters": if unchecked_characters.len() <= 64 { json!(unchecked_characters) } else { Value::Null },
        "ambiguous_media": ambiguous_media,
        "overridden_media": overridden_media,
    })
}

pub(super) fn character_relations_status(
    repo: &SqliteCatalog,
    _settings: &Settings,
    args: CharacterRelationsStatusArgs,
) -> Result<ServiceReply, IngestError> {
    let rules = repo.tag_rules()?;
    let (media, scoped) = resolve_scoped_media(
        repo,
        args.collection.as_deref(),
        args.collection_id,
        args.media_ids.as_deref(),
    )?;
    Ok(result(relations_summary(&rules, &media, scoped)))
}

pub(super) fn character_relations_discover(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: CharacterRelationsDiscoverArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    let (dan, _) = super::downloads::credentials(&settings.project_root);
    let credentials = dan
        .load()
        .map_err(|_| bdm_ports::CatalogError::Credentials)?;
    let provider = crate::danbooru::DanbooruProvider::for_source(
        credentials,
        bdm_domain::sources::DownloadSource::Automatic,
    )?;
    character_relations_discover_with_provider(repo, &provider, args, true)
}

pub(super) fn character_relations_discover_with_provider(
    repo: &mut SqliteCatalog,
    provider: &dyn bdm_ports::TagProvider,
    args: CharacterRelationsDiscoverArgs,
    throttle: bool,
) -> Result<ServiceReply, IngestError> {
    let (media, scoped) = resolve_scoped_media(
        repo,
        args.collection.as_deref(),
        args.collection_id,
        args.media_ids.as_deref(),
    )?;
    let scope_tags = if scoped {
        let mut set = BTreeSet::new();
        for m in &media {
            for tag in m.post.tag_string_character.split_whitespace() {
                set.insert(tag.to_owned());
            }
        }
        Some(set)
    } else {
        None
    };
    let report = repo.discover_character_implications(
        provider,
        scope_tags.as_ref(),
        args.refresh,
        args.auto_verify,
        throttle,
    )?;
    let rules = repo.tag_rules()?;
    repo.audit(
        "character_relations_discover",
        &storage(serde_json::to_string(&report))?,
    )?;
    let mut body = relations_summary(&rules, &media, scoped);
    body["discovery"] = storage(serde_json::to_value(&report))?;
    if report.pending_total > 0 {
        body["next"] = json!({
            "operation": "character_relations_decide",
            "hint": "Review pending base -> variant relations and confirm or reject them."
        });
    }
    Ok(result(body))
}

pub(super) fn character_relations_decide(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: CharacterRelationsDecideArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    if args.decisions.is_empty() || args.decisions.len() > 64 {
        return Err(guidance_error(
            "invalid_arguments",
            "Supply 1..=64 character relation decisions.",
            json!({"action":"correct_request","fields":["decisions"]}),
        ));
    }
    let mut rules = repo.tag_rules()?;
    let mut applied = Vec::new();
    for decision in &args.decisions {
        match decision.action {
            CharacterRelationAction::Confirm => {
                let changed = rules
                    .confirm_character_relation(&decision.base, &decision.variant)
                    .map_err(|msg| {
                        guidance_error(
                            "invalid_character_relation",
                            msg,
                            json!({"base":decision.base,"variant":decision.variant}),
                        )
                    })?;
                applied.push(json!({"base":decision.base,"variant":decision.variant,"action":"confirm","changed":changed}));
            }
            CharacterRelationAction::Reject => {
                let changed = rules.reject_character_relation(&decision.base, &decision.variant);
                applied.push(json!({"base":decision.base,"variant":decision.variant,"action":"reject","changed":changed}));
            }
        }
    }
    repo.save_tag_rules(&rules)?;
    let all_media = repo.list_media()?;
    for m in &all_media {
        repo.normalize_media(m)?;
    }
    repo.audit(
        "character_relations_decide",
        &json!({"decisions": applied}).to_string(),
    )?;
    let mut body = relations_summary(&rules, &all_media, false);
    body["applied"] = json!(applied);
    body["next"] = json!({
        "operation": "character_repair",
        "hint": "Run character_repair on target media IDs (apply=false first) to preview/update saved caption/tags outputs while respecting multi-person safeguards."
    });
    Ok(result(body))
}

pub(super) fn character_override(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: CharacterOverrideArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    seen(settings, &m.sha256)?;
    let keep_bases: BTreeSet<String> = args.keep_bases.into_iter().collect();
    let drop_bases: BTreeSet<String> = args.drop_bases.into_iter().collect();
    let check = repo
        .set_media_character_override(m.id, keep_bases.clone(), drop_bases.clone())
        .map_err(|err| match err {
            IngestError::InvalidMedia => guidance_error(
                "invalid_character_override",
                "keep_bases and drop_bases must be disjoint character tags present on this image.",
                json!({"action":"correct_request","fields":["keep_bases","drop_bases"]}),
            ),
            other => other,
        })?;
    repo.audit(
        "agent_character_override",
        &json!({
            "media_id": m.id,
            "sha256": m.sha256,
            "keep_bases": keep_bases,
            "drop_bases": drop_bases,
            "reason": args.reason,
            "model": args.model,
        })
        .to_string(),
    )?;
    let updated = repo.media_by_id(m.id)?.ok_or(IngestError::Storage)?;
    Ok(result(json!({
        "media_id": m.id,
        "expected_sha256": m.sha256,
        "character_override": updated.character_override,
        "character_hierarchy": character_hierarchy_json(&check),
        "next": if !check.ambiguous_bases.is_empty() {
            json!({"operation":"character_override","media_id":m.id,"ambiguous_bases":check.ambiguous_bases,"hint":"Remaining ambiguous base character tags still require keep_bases or drop_bases."})
        } else {
            json!({"operation":"character_repair","media_id":m.id,"hint":"Run character_repair if saved caption/tags outputs need updating."})
        }
    })))
}
