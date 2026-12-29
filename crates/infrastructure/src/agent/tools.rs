use super::service::ServiceReply;
use super::{collection_scope, params::*, state, Settings};
use crate::{ai, catalog::SqliteCatalog, editing, ingest::storage};
use bdm_domain::{editing::CropRect, ingest::StoredMedia};
use bdm_ports::{IngestError, SourceCredentialStore};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::Digest;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn fail(message: &'static str) -> IngestError {
    super::contract::feedback("tool_failed", message, None)
}
pub(super) fn result(value: Value) -> ServiceReply {
    ServiceReply::success(value)
}
pub(super) fn guidance_error(
    code: &'static str,
    message: &'static str,
    next: Value,
) -> IngestError {
    super::contract::feedback(code, message, Some(next))
}
pub(super) fn error_result(error: IngestError) -> ServiceReply {
    ServiceReply::error(super::contract::public_error(&error))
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
        super::recycle::require_active(&repo.connection, id)?;
        repo.require_unedited(id)?;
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
    if m.training_master.is_some() {
        return Err(fail(
            "The library stores only a training master; the full source is not archived.",
        ));
    }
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
    let mut md5 = md5::Md5::new();
    storage(std::io::copy(
        &mut storage(fs::File::open(&path))?,
        &mut md5,
    ))?;
    if format!("{:x}", md5.finalize()) != m.post.md5 {
        return Err(fail("A complete verified original is unavailable; the current edit is not being presented as an original."));
    }
    Ok(path)
}
fn artifact_from_row(
    r: &rusqlite::Row<'_>,
    id: i64,
) -> rusqlite::Result<crate::workflows::TextArtifact> {
    Ok(crate::workflows::TextArtifact {
        media_id: id,
        kind: r.get(0)?,
        content: r.get(1)?,
        state: r.get(2)?,
        reviewed: r.get(3)?,
        provenance: r.get(4)?,
    })
}

fn artifacts(
    repo: &SqliteCatalog,
    id: i64,
) -> Result<Vec<crate::workflows::TextArtifact>, IngestError> {
    let mut query = storage(repo.connection.prepare("SELECT kind,content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND is_current=1"))?;
    storage(
        query
            .query_map([id], |r| artifact_from_row(r, id))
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
pub(super) fn validate_visual_tags(
    repo: &SqliteCatalog,
    settings: &Settings,
    args: ValidateVisualTagsArgs,
) -> Result<ServiceReply, IngestError> {
    use crate::danbooru::standard::{Dictionary, ExactVisual, FILE};
    if args.media_id < 1
        || !(1..=64).contains(&args.tags.len())
        || args.tags.iter().any(|tag| tag.len() > 256)
    {
        return Err(guidance_error(
            "invalid_arguments",
            "Provide a positive media_id and 1..64 tags of at most 256 bytes each.",
            json!({"action":"check_schema"}),
        ));
    }
    let m = media(repo, settings, args.media_id, None)?;
    let rules = tag_rules(repo, &m)?;
    let source_identities: BTreeSet<_> = [
        m.post.tag_string_artist.as_str(),
        m.post.tag_string_character.as_str(),
        m.post.tag_string_copyright.as_str(),
    ]
    .into_iter()
    .flat_map(str::split_whitespace)
    .map(|tag| rules.canonical(tag))
    .collect();

    // The write validator is authoritative for existing gallery evidence. No
    // private term or private display name is sent or echoed by this preflight.
    let mut unresolved = Vec::new();
    let mut terms = Vec::with_capacity(args.tags.len());
    for (index, tag) in args.tags.iter().enumerate() {
        let state = match ai::identity::check_visual_tag(tag, &rules) {
            Ok(_) => "gallery_verified",
            Err("unknown_category") => {
                let key = ai::identity::visual_tag_key(tag).expect("validator checked syntax");
                if source_identities.contains(&rules.canonical(&key)) {
                    "identity_merged_locally"
                } else if rules.available_for_private_visual(&key) {
                    unresolved.push((index, key));
                    "dictionary_unavailable"
                } else {
                    // Never use public evidence to mask local protections, unknown
                    // alias targets or human artist/character corrections.
                    "uncertain_local_rule"
                }
            }
            Err(code) => code,
        };
        terms.push(json!({"index":index,"status":state}));
    }
    let mut watermark = None;
    let root = &settings.project_root;
    let dictionary = if unresolved.is_empty() {
        "not_needed"
    } else if matches!(fs::symlink_metadata(root.join(FILE)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        "absent"
    } else {
        let names: Vec<_> = unresolved.iter().map(|(_, key)| key.as_str()).collect();
        match Dictionary::open(root, false).and_then(|d| d.exact_visual_tags(&names)) {
            Ok(Some((published, results))) => {
                watermark = Some(published);
                for ((index, key), checked) in unresolved.into_iter().zip(results) {
                    let status = match checked {
                        ExactVisual::Canonical(tag_id) => {
                            terms[index]["canonical_name"] = json!(key);
                            terms[index]["tag_id"] = json!(tag_id);
                            "exact_standard_general"
                        }
                        ExactVisual::AliasHistory => "uncertain_alias",
                        ExactVisual::Deprecated => "deprecated_standard_tag",
                        ExactVisual::NotGeneral => "not_standard_general",
                        ExactVisual::Missing => "missing_from_published",
                    };
                    terms[index]["status"] = json!(status);
                }
                "published"
            }
            Ok(None) => "unpublished",
            Err(_) => "unavailable",
        }
    };
    Ok(result(json!({
        "media_id":m.id,"dictionary":dictionary,"watermark_utc":watermark,"terms":terms,
        "read_only":true,"annotation_write_policy_unchanged":true,
        "hint":"Exact standard matches are lexical evidence only. They do not establish visual correctness or make annotation writes eligible."
    })))
}

pub(super) const TAG_VOCABULARY_RULE: &str = "Choose only visually supported terms. Other locally verified category-0 terms are accepted; unknown terms belong in caption prose, not forced into tags.";

fn tag_vocabulary(m: &StoredMedia, rules: &bdm_domain::tags::TagRules) -> Value {
    let tags = ai::identity::verified_visual_tags(
        &m.post
            .tag_string_general
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        rules,
    );
    json!({"source_general":tags,"rule":TAG_VOCABULARY_RULE})
}
pub(super) fn tag_coverage_guidance(vocabulary: &mut Value) {
    vocabulary["reduction_guard"] = json!({"minimum_removed":5,"removed_percent":30,"comparison":"canonical baseline set; additions cannot offset removals","semantic_redundancy_verified":false});
    vocabulary["retention_rule"] = json!("Remove redundant/synonymous concepts and broader concepts fully covered by retained specific tags, while preserving distinct visible detail. baseline_tags is a comparison set, NOT a mandatory keep list. Removing >=5 ordinary terms AND >=30% of that set blocks the entire save for review; reasons/overwrite cannot bypass this anomaly check. Small deletions are allowed but still require visual correctness. Never blindly copy contradicted terms. Edited images do not inherit stale source-image requirements.");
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
    let edit=m.edit.as_ref().map(|e|json!({"operation":e.operation,"crop":e.crop,"source_crop":e.source_crop,"training":e.training,"dimensions":e.dimensions,"verified_original":e.source_archive.as_ref().is_some_and(|a|a.downloaded_original)}));
    Ok(
        json!({"id":m.id,"sha256":m.sha256,"dimensions":m.dimensions(),"original_dimensions":[m.post.image_width,m.post.image_height],"training_master":m.training_master,"keep":m.keep,"artists":artists,"characters":m.post.tag_string_character,"character_hierarchy":character_hierarchy_json(&char_check),"general_tags":m.post.tag_string_general.chars().take(1000).collect::<String>(),"current_edit":edit,"text":artifacts,"agent_review":review_summary(repo,m)?}),
    )
}
fn review_summary(repo: &SqliteCatalog, m: &StoredMedia) -> Result<Value, IngestError> {
    let Some(review) = repo.agent_review_value(m.id)? else {
        return Ok(Value::Null);
    };
    Ok(summarize_review(
        review["image_sha256"] == m.sha256,
        &review["decision"],
        &review["report"],
    ))
}
fn summarize_review(current: bool, decision: &Value, report: &Value) -> Value {
    let mut summary = json!({"decision":decision,"current":current,"stage":report["stage"],
        "crop_candidate":report["crop_candidate"],"requires_final_assessment":report["stage"]=="preliminary",
        "aesthetic":report["aesthetic"],"training_suitability":report["training_suitability"],
        "reason":report["reason"].as_str().unwrap_or("").chars().take(160).collect::<String>()});
    if current && report["curation"].is_object() {
        summary["curation_route"] = report["curation_route"].clone();
        summary["human_override"] = report["human_override"].clone();
        summary["annotation_hold"] = json!(report["annotation_hold"].is_object());
    }
    summary
}
fn page(mut rows: Vec<Value>, field: &str) -> ServiceReply {
    // Serialize each row once, counting the array brackets and commas.
    let mut bytes = 2;
    let mut count = rows.len();
    for (i, row) in rows.iter().enumerate() {
        bytes += usize::from(i > 0) + row.to_string().len();
        if i > 0 && bytes > 7800 {
            count = i;
            break;
        }
    }
    rows.truncate(count);
    let next = rows.last().and_then(|r| r["id"].as_i64());
    let action = if field == "collections" {
        json!({"tool":"bdm_list_media","hint":"Use the selected collection_id; check provider and kind for same-name collections."})
    } else if rows.is_empty() {
        json!({"action":"scope_complete","hint":"No more images after this cursor. Report actual results."})
    } else {
        json!({"tool":"bdm_view_image","hint":"View each image needing requested work. Skip already complete annotation in continuation mode; page using next_after_id when these IDs are done."})
    };
    result(json!({(field):rows,"next_after_id":next,"next":action}))
}
pub(super) fn rect(bbox: [u32; 4], dims: (u32, u32)) -> Result<CropRect, IngestError> {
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
    if args.curation_queue.is_some() {
        return Err(guidance_error(
            "invalid_arguments",
            "curation_queue is available on the media list only.",
            json!({"tool":"bdm_list_media"}),
        ));
    }
    let (after, through) = if let Some(id) = args.collection_id {
        collection_scope::resolve(repo, Some(id), args.collection.as_deref())?;
        (args.after_id.max(id - 1), id)
    } else {
        (args.after_id, i64::MAX)
    };
    let needle = args.collection.unwrap_or_default().to_lowercase();
    let limit = args.limit.unwrap_or(32).clamp(1, 64);
    let mut query = storage(repo.connection.prepare(
        "SELECT c.id, c.tag, c.category, c.provider,
            (SELECT count(*) FROM collection_media cm WHERE cm.collection_id=c.id)
         FROM collections c WHERE c.id>?1 AND c.id<=?2 AND instr(lower(c.tag),?3)>0
         ORDER BY c.id LIMIT ?4",
    ))?;
    let rows = storage(
        query
            .query_map(params![after, through, needle, limit], |row| {
                let kind = match row.get::<_, i64>(2)? {
                    0 => "query",
                    1 => "artist",
                    4 => "character",
                    _ => "unknown",
                };
                Ok(json!({
                    "id":row.get::<_,i64>(0)?, "tag":row.get::<_,String>(1)?, "kind":kind,
                    "provider":row.get::<_,String>(3)?, "images":row.get::<_,i64>(4)?,
                }))
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>()),
    )?;
    Ok(page(rows, "collections"))
}
mod list_page;
#[cfg(test)]
mod list_tests;
pub(super) fn list(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ListArgs,
) -> Result<ServiceReply, IngestError> {
    let limit = args.limit.unwrap_or(12).clamp(1, 24);
    let collection = if args.collection_id.is_some() || args.collection.is_some() {
        match collection_scope::resolve(repo, args.collection_id, args.collection.as_deref())? {
            Some((id, _)) => Some(id),
            None => return Ok(page(Vec::new(), "images")),
        }
    } else {
        None
    };
    if let Some(queue) = args.curation_queue {
        return curation::page(repo, queue, collection, args.after_id, limit);
    }
    let rows = list_page::rows(repo, settings, collection, args.after_id, limit)?;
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
    // Do not bind previews to annotations, prompts or lease IDs. They depend only on pixels,
    // native geometry and the revision of the selected source/edit.
    let source = json!([
        "view",
        m.id,
        source_sha,
        m.sha256,
        m.dimensions(),
        m.edit
            .as_ref()
            .map(|e| (&e.parent_sha256, e.timestamp, e.crop)),
        args.original,
        args.bbox_1000_xyxy
    ])
    .to_string();
    let dims = if args.original {
        (m.post.image_width, m.post.image_height)
    } else {
        m.dimensions()
    };
    let selection = args
        .bbox_1000_xyxy
        .map(|bbox| rect(bbox, dims))
        .transpose()?
        .unwrap_or_else(|| crate::ingest::large_png::full(dims));
    let prepared = super::preview::prepare_view(
        settings,
        &source,
        &args.preview,
        &path,
        &source_sha,
        dims,
        selection,
    )?;
    let mut data = info(repo, &m)?;
    let mut vision_tag_vocabulary = None;
    data["view_transform"] = prepared.facts().clone();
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
        tag_coverage_guidance(&mut vocabulary);
        vision_tag_vocabulary = Some(super::vision::public_tag_vocabulary(&vocabulary, &rules));
        data["tag_vocabulary"] = vocabulary;
        if let Some(e) = m
            .edit
            .as_ref()
            .filter(|e| e.crop.is_some() && e.source_sha256 == e.parent_sha256)
        {
            data["current_edit"]["parent_sha256"] = json!(e.parent_sha256);
        }
        let mut details = details;
        if details.training.is_some() {
            data["annotation_revision"] = json!(super::jobs::annotation_revision(repo, &m)?);
            if details.image_sha256.as_ref() != Some(&m.sha256) {
                // Never offer outdated subjects as evidence for the current pixels.
                details.training = None;
                details.locked_instances.clear();
                details.manual_region_revision = None;
                data["training_requires_refresh"] = json!(true);
            }
        }
        data["annotation_details"] = storage(serde_json::to_value(details))?;
        data["capabilities"] = json!([
            "training_instances_v1",
            "standalone_instance_patch_v1",
            "training_crop_exclusions_v1",
            "expression_sheet_v1",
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
    let mut reply = prepared.reply(
        data,
        &args.preview,
        previously_seen && !args.original && args.bbox_1000_xyxy.is_none(),
    );
    reply.vision_tag_vocabulary = vision_tag_vocabulary;
    if args.bbox_1000_xyxy.is_none() {
        settings
            .seen
            .lock()
            .map_err(|_| IngestError::Storage)?
            .insert(marker);
    }
    Ok(reply)
}
/// Shared by the bounded composition planner, preview and actual apply.
pub(super) fn crop_geometry(
    mut selection: CropRect,
    ratio: &str,
) -> Result<(CropRect, bdm_domain::training::BucketChoice), IngestError> {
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
    Ok((selection, choice))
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
    repo.require_agent_crop(&m)?;
    let selection = rect(args.bbox_1000_xyxy, m.dimensions())?;
    let ratio=args.ratio.as_deref().filter(|ratio|bdm_domain::training::RATIOS.iter().any(|r|r.0==*ratio))
        .ok_or_else(||guidance_error("crop_ratio_required","Choose one of the existing 17 preset ratios after viewing the image; bbox is a visual proposal, not automatic whole-image alignment.",json!({"tool":"bdm_crop","action":"choose_ratio_and_propose_crop"})))?;
    let (selection, bucket) = crop_geometry(selection, ratio)?;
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
        let fence = repo.agent_pixel_fence(&m)?;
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
        let saved = repo.commit_repair_checked(
            m.id,
            &preview,
            &AtomicBool::new(false),
            Some(&fence),
            false,
        )?;
        let saved = if args.overwrite_original {
            repo.commit_current_edit_overwrite(saved.id, &saved.sha256)?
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
    let fence = repo.agent_pixel_fence(&m)?;
    let saved = repo.restore_edit(m.id, true, Some(&fence))?;
    repo.audit(
        "agent_restore",
        &json!({"id":m.id,"reason":args.reason,"model":args.model}).to_string(),
    )?;
    let mut response = info(repo, &saved)?;
    response["next"] = json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Restored pixels require fresh inspection before crop or annotation."});
    Ok(result(response))
}

/// Dense bindings and the identity prefixes they determine form one catalog
/// revision. As for joint AI writes, commit staged bytes first; interrupted
/// sidecar promotion can then be replayed from the authoritative catalog.
fn commit_training(
    repo: &SqliteCatalog,
    m: &StoredMedia,
    revision: &str,
    source: &str,
    outputs: &[(&str, String)],
    details: &mut ai::AnnotationDetails,
) -> Result<(), IngestError> {
    let tx = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        rusqlite::TransactionBehavior::Immediate,
    ))?;
    let current = repo.media_by_id(m.id)?.ok_or(IngestError::Integrity)?;
    if &current != m || super::jobs::annotation_revision(repo, m)? != revision {
        return Err(guidance_error(
            "annotation_conflict",
            "Current image or annotation changed during validation.",
            json!({"tool":"bdm_view_image","args":{"media_id":m.id}}),
        ));
    }
    super::recycle::require_active(&tx, m.id)?;
    let rules = repo.tag_rules()?;
    let before = super::history::Snapshot::read(&tx, m.id)?;
    let mut staged = Vec::new();
    details.projected_caption_sha256 = None;
    for (kind, content) in outputs {
        let text = if *kind == "caption" {
            bdm_domain::tags::filter_media_caption(content, m, &rules)
        } else {
            bdm_domain::tags::filter_media_tags(content, true, m, &rules)
        };
        if text.len() > 64 * 1024 {
            return Err(IngestError::InvalidMedia);
        }
        if *kind == "tags" {
            details.tags_image_sha256 = Some(m.sha256.clone());
            details.tags_content_sha256 =
                Some(format!("{:x}", sha2::Sha256::digest(text.as_bytes())));
        } else if details
            .training
            .as_ref()
            .is_some_and(|t| t.cropped_out.is_some())
        {
            details.projected_caption_sha256 =
                Some(format!("{:x}", sha2::Sha256::digest(text.as_bytes())));
        }
        staged.push(SqliteCatalog::stage_text(
            &tx, m, kind, &text, source, "complete", false,
        )?);
    }
    repo.save_annotation_details_raw(m.id, details)?;
    before.record(&tx, &repo.annotation_source)?;
    storage(tx.commit())?;
    for (temp, path) in staged {
        storage(temp.persist(path))?;
    }
    Ok(())
}

pub(super) fn annotate(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    mut args: AnnotationArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    let source = provenance(&args.reason, &args.model)?;
    let lock = repo.media_lock.clone();
    let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
    let m = media(repo, settings, args.media_id, Some(&args.expected_sha256))?;
    seen(settings, &m.sha256)?;
    if args.review_reasons.as_ref().is_some_and(|r| !r.is_empty())
        && repo.agent_review_value(m.id)?.is_some_and(|r| {
            r["image_sha256"] == m.sha256 && r["report"]["human_override"].is_object()
        })
    {
        return Err(guidance_error(
            "human_review_required",
            "A new concern cannot replace a manual review. Escalate the concern locally.",
            json!({"action":"leave_for_human_review"}),
        ));
    }
    let training_requested = args.training.is_some() || args.instance_patch.is_some();
    let require_final = args.require_final_assessment || training_requested;
    if require_final {
        let review = repo.agent_review_value(m.id)?;
        let eligible = review.as_ref().is_some_and(|r| {
            r["image_sha256"] == m.sha256
                && r["decision"] == "keep"
                && r["report"]["stage"].as_str().unwrap_or("final") == "final"
                && (!training_requested
                    || (m.keep
                        && r["report"]["stage"] == "final"
                        && r["report"]["retained_elements"].is_array()))
        });
        if !eligible {
            return Err(guidance_error("final_assessment_required", "Full curation must assess and pass the actual final image before writing its training annotation.",
                json!({"tool":"bdm_assess","args":{"media_id":m.id,"expected_sha256":m.sha256,"stage":"final"},"hint":"Resolve any pending crop first. Dense training additionally requires an explicit final keep and retained_elements inventory."})));
        }
    }
    let regions_only = args.caption.is_none()
        && args.tags.is_none()
        && (training_requested
            || args.text_regions.is_some()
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
    let mut normalized = bdm_domain::tags::normalize_media_tags(&m, &rules);
    let training_revision = training_requested
        .then(|| super::jobs::annotation_revision(repo, &m))
        .transpose()?;
    let mut details = annotation_details(repo, m.id)?;
    if let Some(patch) = args.instance_patch.take() {
        if settings.permit.is_some()
            || args.training.is_some()
            || args.caption.is_some()
            || args.tags.is_some()
            || args.special_elements.is_some()
            || args.text_regions.is_some()
            || args.visual_regions.is_some()
            || args.review_reasons.is_some()
        {
            return Err(guidance_error(
                "invalid_arguments",
                "A focused recheck is a standalone single-instance correction only.",
                json!({"field":"instance_patch"}),
            ));
        }
        if details.image_sha256.as_ref() != Some(&m.sha256)
            || !args.overwrite
            || args.expected_annotation_revision != training_revision
        {
            return Err(manual_regions::conflict());
        }
        let mut bundle = details
            .training
            .clone()
            .ok_or_else(manual_regions::conflict)?;
        // Projected identity changes need a joint caption/tags transaction.
        // A focused patch must never bypass that rule or change the cell map.
        if bundle.cropped_out.is_some() {
            return Err(guidance_error(
                "invalid_training",
                "Projected crops require the complete bundle and both texts.",
                json!({"field":"training"}),
            ));
        }
        let row = bundle
            .instances
            .iter_mut()
            .find(|r| r.instance_id == patch.instance_id)
            .ok_or_else(manual_regions::conflict)?;
        *row = patch;
        args.training = Some(bundle);
    }
    let previous_details = details.clone();
    let was_projected = details.image_sha256.as_ref() == Some(&m.sha256)
        && details
            .training
            .as_ref()
            .is_some_and(|t| t.cropped_out.is_some());
    let projecting = args
        .training
        .as_ref()
        .is_some_and(|t| t.cropped_out.is_some());
    if was_projected && !training_requested && (args.caption.is_some() || args.tags.is_some()) {
        return Err(guidance_error("annotation_conflict",
            "A final crop has excluded source identities. Update both texts with the full training bundle and fresh revision.",
            json!({"tool":"bdm_view_image","args":{"media_id":m.id}})));
    }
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
        let manual = crate::datasets::intake::sidecar::optional(&path)?.is_some_and(|bytes| {
            !bytes.iter().all(u8::is_ascii_whitespace)
                && !existing
                    .iter()
                    .any(|a| a.kind == kind && a.content.as_bytes() == bytes)
        });
        if (projecting || was_projected)
            && (manual || existing.iter().any(|a| a.kind == kind && a.reviewed))
        {
            return Err(guidance_error("human_review_required",
                "Manual or reviewed text conflicts with crop identity projection. Keep the human version.",
                json!({"action":"leave_for_human_review"})));
        }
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
            outputs.push(("caption", caption.clone()));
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
                let baseline = baseline_visual_tags(&m, &rules, &existing, &details);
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
                outputs.push(("tags", accepted.join(", ")));
            }
        }
    }
    // Omitted structured fields preserve prior metadata; explicit [] clears it.
    let details_requested = training_requested
        || args.text_regions.is_some()
        || args.special_elements.is_some()
        || args.visual_regions.is_some();
    let stale_training = details.training.is_some()
        && details.image_sha256.as_ref() != Some(&m.sha256)
        && !training_requested;
    if details
        .image_sha256
        .as_ref()
        .is_some_and(|sha| sha != &m.sha256)
        && ((!details.text_regions.is_empty() && args.text_regions.is_none())
            || (!details.visual_regions.is_empty() && args.visual_regions.is_none())
            || (!details.special_elements.is_empty() && args.special_elements.is_none()))
    {
        return Err(guidance_error("stale_annotation_details", "Regions refer to an older crop. Inspect the current image and explicitly replace or clear old region fields.",
            json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false},"hint":"Recheck text_regions, visual_regions, special_elements and training for the new pixels."})));
    }
    if let Some(training) = args.training {
        if !details.review_reasons.is_empty() || args.review_reasons.is_some() {
            return Err(guidance_error(
                "human_review_required",
                "Resolve review concerns separately before saving dense training annotations.",
                json!({"action":"leave_for_human_review"}),
            ));
        }
        // Leased work already fences the complete annotation revision in media().
        let replacing = details.training.is_some();
        if (replacing && !args.overwrite)
            || (settings.permit.is_none()
                && (replacing || args.expected_annotation_revision.is_some())
                && args.expected_annotation_revision != training_revision)
        {
            return Err(guidance_error(
                "annotation_conflict",
                "Training replacement requires explicit overwrite and a fresh annotation revision.",
                json!({"tool":"bdm_view_image","args":{"media_id":m.id,"original":false}}),
            ));
        }
        if details.image_sha256.as_ref() == Some(&m.sha256) {
            manual_regions::respect_locks(&details, &training)?;
        } else {
            details.locked_instances.clear();
            details.manual_region_revision = None;
        }
        if let Err(reason) = training.validate(&m, &rules) {
            return Err(guidance_error("invalid_training", "Invalid training bundle. Check final-image boxes, distinct instance IDs, locally verified names, variants and visual tags.",
                json!({"tool":"bdm_save_annotation","field":"training","reason":reason})));
        }
        if projecting || was_projected {
            // An identity prefix cannot safely change on one artifact alone.
            if outputs.len() != 2 || !rejected.is_empty() {
                return Err(guidance_error("invalid_training",
                    "Changing projected identities requires complete accepted tags and caption in the same save.",
                    json!({"tool":"bdm_save_annotation","field":"training","reason":"incomplete_projected_text","tag_rejections":rejection_details})));
            }
            let count_terms = accepted
                .iter()
                .map(|tag| tag.replace(' ', "_"))
                .collect::<Vec<_>>()
                .join(" ");
            if bdm_domain::tags::minimum_depicted_people(&count_terms) > training.instances.len()
                || (training.instances.len() != 1 && accepted.iter().any(|t| t == "solo"))
            {
                return Err(guidance_error(
                    "invalid_training",
                    "Final count tags contradict the visible instance inventory.",
                    json!({"tool":"bdm_save_annotation","field":"tags","reason":"instance_count_conflict"}),
                ));
            }
            if let Some(crop) = &training.cropped_out {
                crop.project(&mut normalized);
            } else if normalized.characters.iter().any(|tag| {
                !training
                    .instances
                    .iter()
                    .any(|i| i.variant_tag.as_ref().or(i.character_tag.as_ref()) == Some(tag))
            }) {
                return Err(guidance_error("invalid_training",
                    "Restoring previously excluded identities requires visible bindings for all source identities.",
                    json!({"tool":"bdm_save_annotation","field":"training","reason":"incomplete_crop_identity_inventory"})));
            }
        }
        details.training = Some(training);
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
    if require_final {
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
    let persist_regions =
        (!outputs.is_empty() || regions_only || training_requested) && details_requested;
    if persist_regions {
        details.schema_version = "agent-regions-v1".into();
        details.image_sha256 = Some(m.sha256.clone());
        details.user_hint = Some(args.reason.clone());
    } else {
        // Do not report unsaved proposed regions as if they were persisted.
        details = previous_details.clone();
    }
    for (kind, content) in &mut outputs {
        *content = ai::format_caption(content, &normalized, "at", "plain");
        saved.push(*kind);
    }
    if let Some(revision) = training_revision {
        commit_training(repo, &m, &revision, &source, &outputs, &mut details)?;
    } else {
        for (kind, content) in outputs {
            repo.write_artifact_locked(&m, kind, &content, &source, "complete", true)?;
        }
    }
    if let Some(reasons) = &args.review_reasons {
        details.review_reasons = reasons.clone();
        if !reasons.is_empty() {
            curation::hold_for_review(repo, &m, &args.model, reasons)?;
        }
    }
    let current = artifacts(repo, m.id)?;
    let tags_saved = saved.contains(&"tags");
    if tags_saved && !training_requested {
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
    // Real crops invalidate media_quality at edit time. A stale imported bundle
    // must neither block independent legacy text saves nor inherit a new SHA.
    let invalidate =
        stale_training && (!saved.is_empty() || persist_regions || args.review_reasons.is_some());
    if invalidate {
        let old = annotation_details(repo, m.id)?;
        repo.audit(
            "agent_training_invalidated",
            &json!({"id":m.id,"image_sha256":old.image_sha256,
            "training":old.training,"current_sha256":m.sha256})
            .to_string(),
        )?;
        details.training = None;
        details.locked_instances.clear();
        details.manual_region_revision = None;
        details.projected_caption_sha256 = None;
        if !persist_regions && details.aesthetics.is_none() {
            // The stale region guard above excludes any nonempty, omitted boxes.
            details.image_sha256 = None;
        }
    }
    let details_saved =
        persist_regions || args.review_reasons.is_some() || tags_saved || invalidate;
    if details_saved && !training_requested {
        // Never write a stale copy of the training bundle over an intervening
        // manual correction made from another catalog connection.
        let tx = storage(rusqlite::Transaction::new_unchecked(
            &repo.connection,
            rusqlite::TransactionBehavior::Immediate,
        ))?;
        if annotation_details(repo, m.id)? != previous_details {
            return Err(manual_regions::conflict());
        }
        repo.save_annotation_details(m.id, &details)?;
        storage(tx.commit())?;
    }
    let mut verified = true;
    for a in current.iter().filter(|a| saved.contains(&a.kind.as_str())) {
        let path = m
            .path
            .with_extension(if a.kind == "tags" { "tags.txt" } else { "txt" });
        let matches = crate::datasets::intake::sidecar::optional(&path)?
            .ok_or(IngestError::Storage)?
            == a.content.as_bytes();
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
    } else if saved.is_empty() && !training_requested {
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
    if invalidate {
        response["annotation_details"]["training"] =
            json!({"status":"invalidated","requires_visual_review":true});
    } else if let Some(training) = &details.training {
        response["annotation_details"]["training"] = json!({
            "status": if training_requested {"saved"} else {"preserved"},
            "instance_count":training.instances.len(),
            "cropped_out_count":training.cropped_out.as_ref().map_or(0,|c| c.subjects.len()),
            "short_caption":training.short_caption.is_some(),
            "long_caption":training.long_caption.is_some(),
            "core_tag_count":training.core_tags.len(),
            "short_complement":training.short_complement.is_some(),
            "long_complement":training.long_complement.is_some(),
            "style_tag_count":training.style_tags.len(),
            "style_caption":training.style_caption.is_some(),
            "local_validation":if training_requested {"passed"} else {"not_run"},
            "requires_visual_review":true
        });
        if training_requested {
            if let Some(layout) = training.expression_layout() {
                response["annotation_details"]["training"]["expression_layout"] = layout;
            }
        }
    }
    if !rejected.is_empty() {
        response["tag_vocabulary"] = tag_vocabulary(&m, &rules);
    }
    Ok(result(response))
}

pub(super) mod curation;
mod manual_regions;

pub(super) fn assess(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    mut args: AssessArgs,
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
    if args.crop_candidate {
        repo.require_agent_crop(&m)?;
    }
    if !preliminary && args.crop_candidate || preliminary && args.crop_outcome.is_some() {
        return Err(guidance_error("invalid_assessment_stage", "crop_candidate belongs to preliminary assessment; crop_outcome belongs to final assessment.",
            json!({"action":"correct_request","fields":["stage","crop_candidate","crop_outcome"]})));
    }
    let previous = repo.agent_review_value(m.id)?;
    let route = curation::evaluate(&mut args)?;
    let effective = route
        .as_ref()
        .map_or(args.decision, curation::Route::decision);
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
    if (route.is_some() || preliminary || matches!(effective, Decision::Keep))
        && !annotation_details(repo, m.id)?.review_reasons.is_empty()
    {
        return Err(guidance_error(
            "human_review_required",
            "Resolve manual-review concerns before automatic crop assessment or approval.",
            json!({"action":"leave_for_human_review","hint":"Resolve the recorded concern before explicitly clearing review_reasons and approving."}),
        ));
    }
    if !preliminary && matches!(effective, Decision::Keep) {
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
    let decision = match (preliminary, effective) {
        (true, _) => "defer",
        (false, Decision::Keep) => "keep",
        (false, Decision::Reject) => "reject",
        (false, Decision::Defer) => "defer",
    };
    let mut report = storage(serde_json::to_value(&args))?;
    if let Some(route) = &route {
        report["curation_route"] = json!(route);
    }
    report["proposed_decision"] = json!(args.decision);
    report["decision"] = json!(decision);
    // Bind a recycle preview to this review, not to a later identical verdict.
    if decision == "reject" {
        report["review_id"] = json!(storage(repo.connection.query_row(
            "SELECT lower(hex(randomblob(16)))",
            [],
            |row| row.get::<_, String>(0)
        ))?);
    }
    // Reserve before reading the review/deletion guards in this transaction.
    // A deferred read-to-write upgrade can return BUSY immediately even with
    // a busy timeout, when an independent worker already reserved the writer.
    let transaction = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        rusqlite::TransactionBehavior::Immediate,
    ))?;
    let prior = previous.as_ref().filter(|p| p["image_sha256"] == m.sha256);
    // Recheck at the write boundary. A standalone assessment may also have
    // started before a desktop edit or verdict, even with unchanged pixels.
    repo.require_unedited(m.id)?;
    let same_image: bool = storage(transaction.query_row(
        "SELECT keep=?2 AND json_extract(metadata,'$.sha256')=?3 FROM media WHERE id=?1",
        params![m.id, m.keep, m.sha256],
        |r| r.get(0),
    ))?;
    if !same_image || previous != repo.agent_review_value(m.id)? {
        return Err(guidance_error(
            "annotation_conflict",
            "Review changed before commit.",
            json!({"action":"replan_after_review"}),
        ));
    }
    let structured = route.is_some() || prior.is_some_and(|p| p["report"]["curation"].is_object());
    if (structured && m.keep && prior.is_none())
        || prior.is_some_and(|p| {
            let old = &p["report"];
            let protected = old["annotation_hold"].is_object()
                || old["recycle"]["restored_at"].is_number()
                || (old["decision"].is_string() && old["decision"] != p["decision"])
                || (old["curation"].is_object() && route.is_none())
                || (decision == "reject" && old["curation_route"]["queue"] == "special_use");
            old["human_override"].is_object()
                || super::recycle::desktop_verdict(old)
                || (structured && protected)
        })
    {
        return Err(guidance_error(
            "human_review_required",
            "Preserve the current human decision or structured review.",
            json!({"action":"leave_for_human_review"}),
        ));
    }
    state::save_review(repo, m.id, &m.sha256, decision, &report, None)?;
    if !preliminary {
        let before = super::history::Snapshot::read(&transaction, m.id)?;
        storage(repo.connection.execute("INSERT INTO media_quality(media_id,aesthetic,watermark_free,provenance) VALUES(?1,?2,?3,'{}') ON CONFLICT(media_id) DO UPDATE SET aesthetic=excluded.aesthetic,watermark_free=excluded.watermark_free",params![m.id,args.aesthetic,args.watermark_present.map(|v|!v)]))?;
        before.record(&transaction, &repo.annotation_source)?;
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
    let mut response = json!({"id":m.id,"image_sha256":m.sha256,"stage":args.stage,"crop_candidate":args.crop_candidate,"decision":decision,"queued_for_deletion":decision=="reject","files_deleted":0,"next":next});
    if let Some(route) = route {
        response["curation"] = report["curation"].clone();
        response["curation_route"] = json!(route);
    }
    Ok(result(response))
}

mod duplicates;
pub(super) use duplicates::{pair, scan};

mod deletion;
pub use deletion::DeletionReview;
pub(super) use deletion::{delete_media, delete_rejected};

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
        let fence = repo.agent_pixel_fence(&m)?;
        let saved = repo.overwrite_media_from_file_checked(
            m.id,
            &args.expected_sha256,
            &source_path,
            minimum_short_side,
            flatten,
            Some(&fence),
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
        let saved = repo.commit_current_edit_overwrite(m.id, &args.expected_sha256)?;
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
            "Local file does not exist or is not a regular file.",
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
            "Unsupported local image extension; expected png/jpg/jpeg/webp.",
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
    if args.training_master_only
        && (args.flatten_transparency == Some(true)
            || (!args.dry_run && args.expected_plan_sha256.is_none()))
    {
        return Err(guidance_error("training_master_preflight_required","Preview with training_master_only=true and an existing collection, then submit the matching plan. Never flatten alpha or remove local source files.",json!({"action":"preview_again"})));
    }
    let flatten_transparency = !args.training_master_only
        && args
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
    let planning = args.dry_run || args.expected_plan_sha256.is_some();
    if planning
        && (args.collection_id.is_none() || (args.dry_run && args.expected_plan_sha256.is_some()))
    {
        return Err(guidance_error(
            "invalid_arguments",
            "Choose an existing collection_id and either dry_run or expected_plan_sha256, not both.",
            json!({"action":"correct_request","fields":["collection_id","dry_run","expected_plan_sha256"]}),
        ));
    }
    let validated_paths = validate_local_import_paths(&args.paths, &settings.library_root)?;
    let (collection_id, collection_tag, collection_created) =
        collection_scope::import_target(repo, args.collection_id, args.collection.as_deref())?;

    let checked = if planning {
        let mut plan = repo.preview_local_files_with_policy(
            &settings.library_root,
            &validated_paths,
            minimum_short_side,
            flatten_transparency,
        )?;
        if args.training_master_only {
            repo.check_training_plan(&mut plan, &settings.library_root, minimum_short_side)?;
        }
        let payload = storage(serde_json::to_vec(&(
            if args.training_master_only {
                "local-import-training-jpeg92-v1"
            } else {
                "local-import-v1"
            },
            &settings.library_root,
            collection_id,
            &collection_tag,
            minimum_short_side,
            flatten_transparency,
            args.keep,
            &artist,
            &character,
            &general_tags,
            &rating,
            &plan,
        )))?;
        let fingerprint = format!("{:x}", sha2::Sha256::digest(payload));
        if args.dry_run {
            let ready = plan.blocked_count == 0;
            return Ok(result(json!({
                "status": "preview",
                "collection_id": collection_id,
                "collection": collection_tag,
                "can_import": ready,
                "plan_sha256": ready.then_some(fingerprint),
                "plan": plan,
                "source_cleanup": "disabled",
                "txt_imported": false,
            })));
        }
        if plan.blocked_count != 0
            || args.expected_plan_sha256.as_deref() != Some(fingerprint.as_str())
        {
            return Err(guidance_error(
                "stale_import_plan",
                "Local files, options or destination changed or are not verifiable. Preview again.",
                json!({"action":"preview_again","tool":"bdm_import_local"}),
            ));
        }
        Some(plan)
    } else {
        None
    };
    let mut items = Vec::with_capacity(validated_paths.len());
    let mut imported_ids = Vec::new();
    let mut duplicate_ids = Vec::new();
    for (index, path) in validated_paths.into_iter().enumerate() {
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
        let expected = checked
            .as_ref()
            .map(|p| {
                p.items[index]
                    .source_sha256
                    .as_deref()
                    .ok_or(IngestError::Integrity)
            })
            .transpose()?;
        let outcome = if args.training_master_only {
            repo.import_local_training_master(&settings.library_root, &spec, expected)?
        } else {
            repo.import_local_file_checked(&settings.library_root, &spec, expected)?
        };
        if outcome.imported {
            imported_ids.push(outcome.media.id);
        } else {
            duplicate_ids.push(outcome.media.id);
        }
        items.push(json!({
            "path": path,
            "id": outcome.media.id,
            "training_master":outcome.media.training_master,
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
        "source_cleanup": "disabled",
        "txt_imported": false,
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
