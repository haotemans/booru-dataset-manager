use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Batch(i64),
    Before(i64),
    Saved(i64),
    Undo(i64),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Selection {
    pub media: Option<BTreeSet<i64>>,
    pub artist: String,
    pub fields: BTreeSet<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Disposition {
    Ready,
    LaterAgent(String, i64),
    Blocked(String),
    Already,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub media: i64,
    pub field: Field,
    pub target: Value,
    pub saved: Value,
    pub current: Value,
    pub state: Disposition,
    stamp: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub target: Target,
    pub rows: Vec<Row>,
    pub untouched: usize,
    pub total: usize,
    selection: Selection,
}

impl Plan {
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut ready = BTreeSet::new();
        let mut conflicts = BTreeSet::new();
        let mut unchanged = BTreeSet::new();
        for r in &self.rows {
            match r.state {
                Disposition::Ready => ready.insert(r.media),
                Disposition::Already => unchanged.insert(r.media),
                _ => conflicts.insert(r.media),
            };
        }
        (
            ready.len(),
            conflicts.len(),
            self.untouched
                + unchanged
                    .iter()
                    .filter(|id| !ready.contains(*id) && !conflicts.contains(*id))
                    .count(),
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Report {
    pub operation: i64,
    pub images: usize,
    pub fields: usize,
    pub skipped: Vec<(i64, Field, String)>,
}

fn members(repo: &SqliteCatalog, job: i64) -> Result<BTreeSet<i64>> {
    let db = &repo.connection;
    let mut ids = BTreeSet::new();
    if storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_work')",
        [],
        |r| r.get::<_, bool>(0),
    ))? {
        let mut q = storage(db.prepare("SELECT media_id FROM agent_work WHERE job_id=?1"))?;
        for id in storage(q.query_map([job], |r| r.get::<_, i64>(0)))? {
            ids.insert(storage(id)?);
        }
    }
    if ids.is_empty() {
        let row: Option<String> = storage(
            db.query_row(
                "SELECT metadata FROM workflow_jobs WHERE id=?1",
                [job],
                |r| r.get(0),
            )
            .optional(),
        )?;
        if let Some(v) = row.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            ids.extend(
                v["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64),
            );
        }
    }
    Ok(ids)
}

fn matches_artist(m: &StoredMedia, name: &str) -> bool {
    if name.is_empty() {
        return true;
    }
    if m.artist_scope.is_empty() {
        m.post
            .tag_string_artist
            .split_whitespace()
            .any(|s| s.eq_ignore_ascii_case(name))
    } else {
        m.artist_scope.iter().any(|s| s.eq_ignore_ascii_case(name))
    }
}

fn sidecar_matches(m: &StoredMedia, f: Field, v: &Value) -> bool {
    let path = m
        .path
        .with_extension(if f == Field::Tags { "tags.txt" } else { "txt" });
    crate::datasets::intake::sidecar::optional(&path).is_ok_and(|file| {
        file.unwrap_or_default().as_slice() == v["content"].as_str().unwrap_or_default().as_bytes()
    })
}

fn blocked(reason: &str) -> Disposition {
    Disposition::Blocked(reason.into())
}

fn inspect(
    repo: &SqliteCatalog,
    m: &StoredMedia,
    snap: &Snapshot,
    first: &Version,
    last: &Version,
    entry: &mut Row,
) -> Result<Disposition> {
    let db = &repo.connection;
    let f = first.field;
    let (locked, rev) = lock_state(db, m.id, f)?;
    let details = &snap.details;
    if m.sha256 != first.sha || last.sha != first.sha || snap.sha != first.sha {
        return Ok(blocked("成图已更换"));
    }
    if locked || (f == Field::Boxes && !details.locked_instances.is_empty()) {
        return Ok(blocked("已锁定"));
    }
    if details
        .image_sha256
        .as_ref()
        .is_some_and(|s| s != &m.sha256)
        && !f.text()
    {
        return Ok(blocked("标注属于其他成图"));
    }
    if details
        .training
        .as_ref()
        .is_some_and(|t| t.cropped_out.is_some())
        && (f.text() || f == Field::Boxes)
    {
        return Ok(blocked("当前裁剪含人物排除记录"));
    }
    if f.text() && !sidecar_matches(m, f, &entry.current) {
        return Ok(blocked("外部文本已修改"));
    }
    if f.same(&entry.current, &entry.target) {
        return Ok(Disposition::Already);
    }
    if f.text() && entry.current["reviewed"] == true {
        return Ok(blocked("人工已确认"));
    }
    let mut q = storage(db.prepare(
        "SELECT seq,job,actor,automated,previous,saved,sha FROM annotation_versions
        WHERE media_id=?1 AND field=?2 AND seq>?3 ORDER BY seq",
    ))?;
    let mut rows = storage(q.query(params![m.id, f.key(), first.seq]))?;
    let mut latest = first.seq;
    let mut expected = first.saved.clone();
    let mut disposition = Disposition::Ready;
    while let Some(r) = storage(rows.next())? {
        latest = storage(r.get(0))?;
        let job: Option<i64> = storage(r.get(1))?;
        let old: Value = storage(serde_json::from_str(&storage(r.get::<_, String>(4))?))?;
        if !f.same(&old, &expected) || storage(r.get::<_, String>(6))? != m.sha256 {
            return Ok(blocked("版本不连续"));
        }
        expected = storage(serde_json::from_str(&storage(r.get::<_, String>(5))?))?;
        if !storage(r.get::<_, bool>(3))? || job.is_none() || old["reviewed"] == true {
            return Ok(blocked("后续人工修改"));
        }
        if latest <= last.seq && job == first.job {
            continue;
        }
        disposition = Disposition::LaterAgent(storage(r.get(2))?, job.unwrap_or_default());
    }
    if entry.current != expected {
        return Ok(blocked("当前值有其他修改"));
    }
    entry.stamp = jobs::digest(&json!([
        latest,
        rev,
        m.sha256,
        entry.current,
        entry.target,
        first.seq,
        last.seq,
        if f == Field::Boxes {
            details.manual_region_revision
        } else {
            None
        }
    ]));
    Ok(disposition)
}

fn available(repo: &SqliteCatalog, m: &StoredMedia) -> Result<bool> {
    if super::super::recycle::require_active(&repo.connection, m.id).is_err() {
        return Ok(false);
    }
    let busy:bool=storage(repo.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND (busy=1 OR (lease IS NOT NULL AND expires>?2)))
            OR EXISTS(SELECT 1 FROM desktop_edit_guard WHERE media_id=?1 AND expires>?2)",
        params![m.id,jobs::now()],|r|r.get(0)))?;
    Ok(!busy)
}

fn compute(repo: &SqliteCatalog, target: Target, selection: Selection) -> Result<Plan> {
    let db = &repo.connection;
    let mut scope = BTreeSet::new();
    let all = match target {
        Target::Batch(job) => {
            scope = members(repo, job)?;
            versions(db, "job", job)?
        }
        Target::Before(seq) | Target::Saved(seq) => versions(db, "seq", seq)?,
        Target::Undo(op) => versions(db, "operation", op)?,
    };
    let mut groups = BTreeMap::<i64, BTreeMap<Field, Vec<Version>>>::new();
    for v in all {
        scope.insert(v.media);
        if selection.fields.contains(&v.field) {
            groups
                .entry(v.media)
                .or_default()
                .entry(v.field)
                .or_default()
                .push(v);
        }
    }
    let mut plan = Plan {
        target,
        selection,
        rows: Vec::new(),
        total: 0,
        untouched: 0,
    };
    for id in scope {
        if plan
            .selection
            .media
            .as_ref()
            .is_some_and(|ids| !ids.contains(&id))
        {
            continue;
        }
        let media = repo.media_by_id(id)?;
        let artist = plan.selection.artist.trim();
        if !artist.is_empty() && !media.as_ref().is_some_and(|m| matches_artist(m, artist)) {
            continue;
        }
        plan.total += 1;
        let Some(changes) = groups.remove(&id) else {
            plan.untouched += 1;
            continue;
        };
        let snap = media.as_ref().map(|_| Snapshot::read(db, id)).transpose()?;
        let free = media
            .as_ref()
            .map(|m| available(repo, m))
            .transpose()?
            .unwrap_or(false);
        for (field, list) in changes {
            let first = list.last().ok_or(IngestError::Storage)?;
            let last = &list[0];
            let mut row = Row {
                media: id,
                field,
                target: if matches!(target, Target::Saved(_)) {
                    first.saved.clone()
                } else {
                    first.before.clone()
                },
                saved: last.saved.clone(),
                current: Value::Null,
                state: blocked("图片已移除"),
                stamp: String::new(),
            };
            if let (Some(m), Some(snapshot)) = (&media, &snap) {
                row.current = snapshot.fields[&field].clone();
                row.state = if !free {
                    blocked("图片正在处理或已挂起")
                } else if !matches!(target, Target::Saved(_)) && first.previous_pixels.is_some() {
                    blocked("处理前的标注属于其他成图")
                } else {
                    inspect(repo, m, snapshot, first, last, &mut row)?
                };
            }
            plan.rows.push(row);
        }
    }
    Ok(plan)
}

pub fn preview(repo: &SqliteCatalog, target: Target, selection: Selection) -> Result<Plan> {
    let _read = storage(repo.connection.unchecked_transaction())?;
    compute(repo, target, selection)
}

fn update_details(s: &mut Snapshot, row: &Row) -> Result<()> {
    let d = &mut s.details;
    let value = &row.target;
    let t = d.training.get_or_insert_with(Default::default);
    match row.field {
        Field::Short => t.short_caption = storage(serde_json::from_value(value.clone()))?,
        Field::Long => t.long_caption = storage(serde_json::from_value(value.clone()))?,
        Field::Complement => {
            t.short_complement = storage(serde_json::from_value(value[0].clone()))?;
            t.long_complement = storage(serde_json::from_value(value[1].clone()))?;
        }
        Field::Core => t.core_tags = storage(serde_json::from_value(value.clone()))?,
        Field::Style => {
            t.style_tags = storage(serde_json::from_value(value["tags"].clone()))?;
            t.style_caption = storage(serde_json::from_value(value["description"].clone()))?;
        }
        Field::Boxes => {
            t.instances = storage(serde_json::from_value(value["instances"].clone()))?;
            t.expression_sheet = storage(serde_json::from_value(value["layout"].clone()))?;
            d.text_regions = storage(serde_json::from_value(value["text"].clone()))?;
            d.visual_regions = storage(serde_json::from_value(value["visual"].clone()))?;
            d.special_elements = storage(serde_json::from_value(value["special"].clone()))?;
            d.manual_region_revision = Some(
                d.manual_region_revision
                    .unwrap_or_default()
                    .saturating_add(1),
            );
        }
        Field::Aesthetic => {
            s.score = value["score"].as_f64();
            d.aesthetics = storage(serde_json::from_value(value["review"].clone()))?;
        }
        _ => return Err(IngestError::Integrity),
    }
    if *t == crate::ai::TrainingAnnotation::default() {
        d.training = None;
    }
    if d.image_sha256.is_none() && row.field != Field::Aesthetic {
        d.image_sha256 = Some(s.sha.clone());
    }
    Ok(())
}

fn stage_artifact(
    tx: &rusqlite::Transaction<'_>,
    m: &StoredMedia,
    row: &Row,
    d: &mut AnnotationDetails,
) -> Result<sidecars::Change> {
    let value = &row.target;
    let kind = row.field.key();
    let content = value["content"].as_str().unwrap_or_default();
    let file = SqliteCatalog::stage_text(
        tx,
        m,
        kind,
        content,
        value["provenance"].as_str().unwrap_or("rollback"),
        value["state"].as_str().unwrap_or("missing"),
        value["reviewed"] == true,
    )?;
    if value.is_null() {
        storage(tx.execute(
            "UPDATE text_artifacts SET is_current=0 WHERE media_id=?1 AND kind=?2 AND is_current=1",
            params![m.id, kind],
        ))?;
    }
    if row.field == Field::Tags {
        d.tags_image_sha256 = (!value.is_null()).then(|| m.sha256.clone());
        d.tags_content_sha256 =
            (!value.is_null()).then(|| format!("{:x}", Sha256::digest(content.as_bytes())));
    }
    Ok(sidecars::Change {
        temp: file.0,
        path: file.1,
        expected: row.current["content"].as_str().map(str::to_owned),
        replacement: value["content"].as_str().map(str::to_owned),
    })
}

pub fn apply(
    repo: &mut SqliteCatalog,
    plan: &Plan,
    allow: &BTreeSet<(i64, Field)>,
) -> Result<Report> {
    let lock = repo.media_lock.clone();
    let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
    let tx = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        TransactionBehavior::Immediate,
    ))?;
    storage(tx.execute_batch(SCHEMA))?;
    let request = jobs::digest(&json!([plan, allow]));
    if let Some(saved) = storage(
        tx.query_row(
            "SELECT report FROM annotation_rollbacks WHERE request=?1",
            [&request],
            |r| r.get::<_, String>(0),
        )
        .optional(),
    )? {
        return storage(serde_json::from_str(&saved));
    }
    let current = compute(repo, plan.target, plan.selection.clone())?;
    let actual: BTreeMap<_, _> = current
        .rows
        .iter()
        .map(|r| ((r.media, r.field), r))
        .collect();
    let mut report = Report::default();
    let mut selected = BTreeMap::<i64, Vec<&Row>>::new();
    for row in &plan.rows {
        let key = (row.media, row.field);
        if matches!(row.state, Disposition::Already) {
            continue;
        }
        let skip = match &row.state {
            Disposition::Blocked(reason) => Some(reason.clone()),
            Disposition::LaterAgent(_, _) if !allow.contains(&key) => Some("未确认覆盖".into()),
            _ if !actual.get(&key).is_some_and(|r| {
                !row.stamp.is_empty() && r.stamp == row.stamp && r.state == row.state
            }) =>
            {
                Some("预览后已变化".into())
            }
            _ => None,
        };
        if let Some(reason) = skip {
            report.skipped.push((key.0, key.1, reason));
        } else {
            selected.entry(row.media).or_default().push(actual[&key]);
        }
    }
    if selected.is_empty() {
        return Ok(report);
    }
    storage(tx.execute(
        "INSERT INTO annotation_rollbacks(request,target) VALUES(?1,?2)",
        params![request, json!(plan.target).to_string()],
    ))?;
    report.operation = tx.last_insert_rowid();
    let source = Source {
        operation: Some(report.operation),
        actor: format!("回退 #{}", report.operation),
        ..Default::default()
    };
    let mut staged = Vec::new();
    let rules = repo.tag_rules()?;
    for (id, rows) in selected {
        let m = repo.media_by_id(id)?.ok_or(IngestError::Integrity)?;
        if !crate::workflows::matches_working_file(&m) {
            for row in rows {
                report
                    .skipped
                    .push((id, row.field, "图片文件已变化".into()));
            }
            continue;
        }
        let before = Snapshot::read(&tx, id)?;
        let mut next = before.clone();
        for row in rows.iter().filter(|r| !r.field.text()) {
            update_details(&mut next, row)?;
        }
        let invalid = next
            .details
            .training
            .as_ref()
            .is_some_and(|t| t.validate(&m, &rules).is_err());
        let mut incompatible = BTreeSet::new();
        if invalid {
            // Some annotation bundles require a matching core or layout. Try
            // the independent changes and leave only invalid dependencies out.
            next = before.clone();
            for row in rows.iter().filter(|r| !r.field.text()) {
                let mut trial = next.clone();
                update_details(&mut trial, row)?;
                if row.field != Field::Aesthetic
                    && trial
                        .details
                        .training
                        .as_ref()
                        .is_some_and(|t| t.validate(&m, &rules).is_err())
                {
                    incompatible.insert(row.field);
                } else {
                    next = trial;
                }
            }
        }
        let mut write_details = false;
        for row in &rows {
            if row.field.text() {
                if !sidecar_matches(&m, row.field, &row.current) {
                    return Err(IngestError::Integrity);
                }
                staged.push(stage_artifact(&tx, &m, row, &mut next.details)?);
                write_details |= row.field == Field::Tags;
            } else if incompatible.contains(&row.field) {
                report
                    .skipped
                    .push((id, row.field, "关联标注不完整".into()));
            } else {
                write_details = true;
            }
        }
        if write_details {
            repo.save_annotation_details_raw(id, &next.details)?;
            if before.score != next.score {
                storage(tx.execute(
                    "UPDATE media_quality SET aesthetic=?2 WHERE media_id=?1",
                    params![id, next.score],
                ))?;
            }
        }
        let n = before.record(&tx, &source)?;
        report.images += usize::from(n > 0);
        report.fields += n;
    }
    if report.fields == 0 {
        report.operation = 0;
        return Ok(report);
    }
    storage(tx.execute(
        "UPDATE annotation_rollbacks SET report=?1 WHERE id=?2",
        params![json!(report).to_string(), report.operation],
    ))?;
    sidecars::commit(tx, staged)?;
    Ok(report)
}
