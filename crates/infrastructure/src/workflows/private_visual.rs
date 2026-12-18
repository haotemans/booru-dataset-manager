//! The singleton public rules snapshot has legacy full-document writers. Keep
//! human grants apart in this same catalog, not in an unrelated identity system.
use super::*;
use crate::ai::identity::FORBIDDEN_QUALITY_TAGS;
use rusqlite::{Connection, TransactionBehavior};

const MAX_TERMS: usize = 2048;

fn invalid() -> IngestError {
    IngestError::Feedback {
        code: "private_visual_tag",
        message: "请输入不超过 128 字节的普通视觉词。已有分类、别名、受保护名称及管理词不可注册；私人词库上限 2048 个。",
        next: None,
    }
}

fn key(input: &str) -> Result<String, IngestError> {
    if input.len() > 256 || input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let key = input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    if key.len() > 128
        || !key.chars().any(char::is_alphanumeric)
        || !key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err(invalid());
    }
    Ok(key)
}

pub(super) fn load(conn: &Connection, rules: &mut TagRules) -> Result<(), IngestError> {
    // A read-only or pre-V5 catalog must not need DDL simply to display a tag.
    let mut probe = storage(conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='bdm_private_visual_tag_v1')"))?;
    if storage(probe.query_row([], |r| r.get::<_, bool>(0)))? {
        let mut stmt =
            storage(conn.prepare_cached("SELECT tag FROM bdm_private_visual_tag_v1 LIMIT ?1"))?;
        let rows = storage(stmt.query_map([MAX_TERMS + 1], |r| r.get::<_, String>(0)))?;
        rules.private_visual = storage(rows.collect())?;
        if rules.private_visual.len() > MAX_TERMS
            || !rules
                .private_visual
                .iter()
                .all(|tag| key(tag).as_ref().is_ok_and(|k| k == tag))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

const MAX_BATCH: usize = 64;

fn feedback(message: &'static str) -> IngestError {
    IngestError::Feedback {
        code: "private_visual_batch",
        message,
        next: None,
    }
}

fn can_add(rules: &TagRules, key: &str) -> bool {
    rules.available_for_private_visual(key) && !FORBIDDEN_QUALITY_TAGS.contains(&key)
}

fn read_rules(conn: &Connection) -> Result<TagRules, IngestError> {
    let public: String = storage(conn.query_row(
        "SELECT metadata FROM tag_rules WHERE id=1",
        [],
        |r| r.get(0),
    ))?;
    let mut rules: TagRules = storage(serde_json::from_str(&public))?;
    load(conn, &mut rules)?;
    Ok(rules)
}

const CREATE: &str = "CREATE TABLE IF NOT EXISTS bdm_private_visual_tag_v1(tag TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID";
const INSERT: &str = "INSERT INTO bdm_private_visual_tag_v1(tag) VALUES(?1)";
const NOTIFY: &str = "UPDATE tag_rules SET metadata=metadata WHERE id=1";

/// Opaque, local-only snapshot of the terms the human was shown. Never serialize
/// private names to a vision host, the public rules document, or an event payload.
#[derive(Debug, PartialEq, Eq)]
pub struct PrivateVisualBatch {
    binding: PlanBinding,
    add: Vec<String>,
    keep: Vec<String>,
    duplicate_lines: usize,
}

type FileIdentity = (u64, u64, std::time::SystemTime);

fn file_identity(db: &Connection) -> Result<FileIdentity, IngestError> {
    db.path()
        .and_then(|p| crate::agent::CatalogObserver::file_identity(Path::new(p)))
        .ok_or_else(|| feedback("无法确认本地图库身份，本批未导入。"))
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct PlanBinding {
    file: FileIdentity,
    cursor: i64,
}

impl PlanBinding {
    fn capture(tx: &Connection) -> Result<Self, IngestError> {
        let cursor = storage(tx.query_row(
            "SELECT coalesce(max(id),0) FROM bdm_catalog_evt_v1",
            [],
            |r| r.get(0),
        ))?;
        Ok(Self {
            file: file_identity(tx)?,
            cursor,
        })
    }

    // Reject an intervening human revocation even if the final set looks like
    // it did at preview. The existing catalog feed is bounded; an expired cursor
    // needs a fresh preview. Unrelated activity does not invalidate the plan.
    fn still_current(&self, tx: &Connection) -> Result<bool, IngestError> {
        if file_identity(tx)? != self.file {
            return Ok(false);
        }
        let (head, count, changed): (i64,i64,bool) = storage(tx.query_row(
            "SELECT (SELECT coalesce(max(id),0) FROM bdm_catalog_evt_v1), count(*), coalesce(max(topic='tag_rules'),0)
             FROM bdm_catalog_evt_v1 WHERE id>?1", [self.cursor], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))))?;
        Ok(head.checked_sub(self.cursor) == Some(count) && !changed)
    }
}

impl PrivateVisualBatch {
    pub fn added(&self) -> &[String] {
        &self.add
    }
    pub fn unchanged(&self) -> &[String] {
        &self.keep
    }
    pub fn duplicate_lines(&self) -> usize {
        self.duplicate_lines
    }

    fn from_terms(
        rules: &TagRules,
        binding: PlanBinding,
        terms: &BTreeSet<String>,
        duplicate_lines: usize,
    ) -> Result<Self, IngestError> {
        let mut batch = Self {
            binding,
            add: Vec::new(),
            keep: Vec::new(),
            duplicate_lines,
        };
        for k in terms {
            if !can_add(rules, k) {
                return Err(invalid());
            }
            if rules.private_visual.contains(k) {
                batch.keep.push(k.clone());
            } else {
                batch.add.push(k.clone());
            }
        }
        if rules.private_visual.len() + batch.add.len() > MAX_TERMS {
            return Err(invalid());
        }
        Ok(batch)
    }
}

impl SqliteCatalog {
    /// Read-only preflight. Reject the whole batch on ambiguity or a protected term.
    pub fn preview_private_visual_batch(
        &self,
        input: &str,
    ) -> Result<PrivateVisualBatch, IngestError> {
        if input.len() > 16 * 1024 {
            return Err(feedback("每批最多 16 KiB。"));
        }
        let mut terms = BTreeSet::new();
        let mut lines = 0;
        for line in input.lines().filter(|s| !s.trim().is_empty()) {
            lines += 1;
            if lines > MAX_BATCH {
                return Err(feedback("每批最多 64 个非空行。"));
            }
            terms.insert(key(line)?);
        }
        if terms.is_empty() {
            return Err(feedback("请至少输入一个视觉词。"));
        }
        let unique = terms.len();
        let tx = storage(self.connection.unchecked_transaction())?;
        let plan = PrivateVisualBatch::from_terms(
            &read_rules(&tx)?,
            PlanBinding::capture(&tx)?,
            &terms,
            lines - unique,
        )?;
        storage(tx.commit())?;
        Ok(plan)
    }

    /// Human UI only. Refresh policy and membership inside the write transaction;
    /// a newly revoked, reclassified or independently added term requires a new preview.
    pub fn confirm_private_visual_batch(
        &mut self,
        shown: &PrivateVisualBatch,
    ) -> Result<TagRules, IngestError> {
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let mut rules = read_rules(&tx)?;
        let terms = shown.add.iter().chain(&shown.keep).cloned().collect();
        if !shown.binding.still_current(&tx)?
            || PrivateVisualBatch::from_terms(&rules, shown.binding, &terms, shown.duplicate_lines)?
                != *shown
        {
            return Err(feedback("词库在预检后已变更，本批未写入；请重新预检。"));
        }
        if !shown.add.is_empty() {
            storage(tx.execute_batch(CREATE))?;
            let mut stmt = storage(tx.prepare(INSERT))?;
            for k in &shown.add {
                storage(stmt.execute([k]))?;
                rules.private_visual.insert(k.clone());
            }
            drop(stmt);
            storage(tx.execute(NOTIFY, []))?;
        }
        storage(tx.commit())?;
        Ok(rules)
    }

    /// Explicit human action. No remote lookup or automatic approval endpoint.
    /// Changing this dictionary never rewrites media, captions or previous decisions.
    pub fn set_private_visual_tag(
        &mut self,
        input: &str,
        approved: bool,
    ) -> Result<TagRules, IngestError> {
        let key = key(input)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let mut rules = read_rules(&tx)?;
        if approved && !can_add(&rules, &key) {
            return Err(invalid());
        }
        if rules.private_visual.contains(&key) != approved {
            if approved && rules.private_visual.len() >= MAX_TERMS {
                return Err(invalid());
            }
            storage(tx.execute_batch(CREATE))?;
            if approved {
                storage(tx.execute(INSERT, [&key]))?;
                rules.private_visual.insert(key);
            } else {
                storage(tx.execute("DELETE FROM bdm_private_visual_tag_v1 WHERE tag=?1", [&key]))?;
                rules.private_visual.remove(&key);
            }
            // Notify existing catalog subscribers through the same tag_rules event.
            storage(tx.execute(NOTIFY, []))?;
        }
        storage(tx.commit())?;
        Ok(rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::identity::{check_visual_tag, verified_visual_tags};

    #[test]
    fn private_visual_batch_previews_without_writing_then_notifies_once_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let mut db = SqliteCatalog::open(&path).unwrap();
        db.set_private_visual_tag("existing", true).unwrap();
        let before = db.changes_since(0, 1).unwrap().head;
        let ro = SqliteCatalog::connect_existing(&path, true).unwrap();
        let plan = ro
            .preview_private_visual_batch("Mixed Tone\r\nexisting\n混合 雾光\n mixed_tone \n")
            .unwrap();
        assert_eq!(plan.added(), ["mixed_tone", "混合_雾光"]);
        assert_eq!(plan.unchanged(), ["existing"]);
        assert_eq!(plan.duplicate_lines(), 1);
        assert_eq!(db.changes_since(before, 1).unwrap().events.len(), 0);
        assert_eq!(ro.tag_rules().unwrap().private_visual.len(), 1);
        let saved = db.confirm_private_visual_batch(&plan).unwrap();
        assert!(saved.allows_private_visual("混合_雾光"));
        let events = ro.changes_since(before, 8).unwrap();
        assert_eq!(events.events.len(), 1);
        assert_eq!(events.events[0].topic, "tag_rules");
        assert!(!serde_json::to_string(&saved).unwrap().contains("混合"));
        let replay = ro.preview_private_visual_batch("mixed_tone").unwrap();
        db.confirm_private_visual_batch(&replay).unwrap();
        assert_eq!(db.changes_since(events.head, 1).unwrap().head, events.head);
        drop(ro);
        drop(db);
        assert_eq!(
            SqliteCatalog::open(&path)
                .unwrap()
                .tag_rules()
                .unwrap()
                .private_visual
                .len(),
            3
        );
    }

    #[test]
    fn private_visual_batch_rejects_other_catalog_stale_revoke_and_protected_or_excess_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite3");
        let mut a = SqliteCatalog::open(&path).unwrap();
        let mut b = SqliteCatalog::open(&dir.path().join("b.sqlite3")).unwrap();
        let plan = a.preview_private_visual_batch("first\nsecond").unwrap();
        assert!(b.confirm_private_visual_batch(&plan).is_err());
        assert!(b.tag_rules().unwrap().private_visual.is_empty());
        let mut concurrent = SqliteCatalog::connect_existing(&path, false).unwrap();
        concurrent.set_private_visual_tag("second", true).unwrap();
        concurrent.set_private_visual_tag("second", false).unwrap();
        assert!(a.confirm_private_visual_batch(&plan).is_err());
        let rechecked = a.preview_private_visual_batch("first\nsecond").unwrap();
        let mut rules = concurrent.tag_rules().unwrap();
        rules.categories.insert("second".into(), 4);
        concurrent.save_tag_rules(&rules).unwrap();
        assert!(a.confirm_private_visual_batch(&rechecked).is_err());
        for input in ["one\nsecond", "x\nmasterpiece", "x\n@artist", "  "] {
            assert!(a.preview_private_visual_batch(input).is_err());
        }
        assert!(a.preview_private_visual_batch(&"x\n".repeat(65)).is_err());
        assert!(a
            .preview_private_visual_batch(&" ".repeat(16 * 1024 + 1))
            .is_err());
        assert!(a.tag_rules().unwrap().private_visual.is_empty());
    }

    #[test]
    fn private_visual_batch_metadata_connection_never_finishes_an_interrupted_image_overwrite() {
        use bdm_ports::IngestRepository;
        use std::{fs, sync::atomic::AtomicBool};
        let mut f = crate::workflow_tests::fixture();
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                1,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        let dest = f.directory.path().join("catalog.sqlite3");
        let preview = SqliteCatalog::connect_existing_metadata(&dest, true)
            .unwrap()
            .preview_private_visual_batch("fixture detail")
            .unwrap();
        // Commit a real edit, but make publishing its thumbnail fail.
        let replacement = f.directory.path().join("new.png");
        image::RgbImage::new(96, 64).save(&replacement).unwrap();
        fs::remove_file(&media.thumbnail).unwrap();
        fs::create_dir(&media.thumbnail).unwrap();
        assert!(f
            .repo
            .overwrite_media_from_file(media.id, &media.sha256, &replacement, 1, false)
            .is_err());
        fs::remove_dir(&media.thumbnail).unwrap();
        // Regular write-open could now publish the thumbnail, but a dictionary
        // confirmation must return without touching either the image or journal.
        let img = fs::read(&media.path).unwrap();
        for read_only in [true, false] {
            assert!(SqliteCatalog::connect_existing_metadata(&dest, read_only).is_err());
            assert!(!media.thumbnail.exists());
            assert_eq!(fs::read(&media.path).unwrap(), img);
        }
        assert!(f.repo.tag_rules().unwrap().private_visual.is_empty());
        drop(preview);
        let _ = SqliteCatalog::connect_existing(&dest, false).unwrap();
        assert!(
            media.thumbnail.is_file(),
            "ordinary catalog recovery must still work"
        );
    }

    #[test]
    fn private_visual_batch_rolls_back_first_insert_if_later_insert_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = SqliteCatalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        db.set_private_visual_tag("existing", true).unwrap();
        db.connection.execute_batch("CREATE TEMP TRIGGER synthetic_batch_failure BEFORE INSERT ON bdm_private_visual_tag_v1
             WHEN NEW.tag='second' BEGIN SELECT RAISE(ABORT,'synthetic insert failure'); END").unwrap();
        let plan = db.preview_private_visual_batch("first\nsecond").unwrap();
        let before = db.changes_since(0, 1).unwrap().head;
        assert!(db.confirm_private_visual_batch(&plan).is_err());
        assert_eq!(
            db.tag_rules().unwrap().private_visual,
            BTreeSet::from(["existing".into()])
        );
        assert_eq!(db.changes_since(before, 8).unwrap().head, before);
    }

    #[test]
    fn human_private_visual_grant_survives_restart_and_stale_public_writers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("catalog.sqlite3");
        let mut user = SqliteCatalog::open(&path).unwrap();
        let mut resolver = SqliteCatalog::connect_existing(&path, false).unwrap();
        let mut old_rules = resolver.tag_rules().unwrap();
        assert_eq!(
            check_visual_tag("纸纹 雾光", &old_rules),
            Err("unknown_category")
        );
        user.set_private_visual_tag("纸纹 雾光", true).unwrap();
        user.set_private_visual_tag("纸纹_雾光", true).unwrap();
        old_rules.categories.insert("ordinary".into(), 0);
        resolver.save_tag_rules(&old_rules).unwrap();
        drop(user);
        let mut user = SqliteCatalog::open(&path).unwrap();
        let rules = user.tag_rules().unwrap();
        assert_eq!(rules.private_visual.len(), 1);
        assert!(!rules.categories.contains_key("纸纹_雾光"));
        assert_eq!(
            verified_visual_tags(&["纸纹 雾光".into(), "unknown".into()], &rules),
            ["纸纹 雾光"]
        );
        let normalized = bdm_domain::tags::normalize("纸纹_雾光 ordinary", "", "", &rules);
        assert_eq!(normalized.ordinary, ["纸纹_雾光", "ordinary"]);
        user.set_private_visual_tag("纸纹 雾光", false).unwrap();
        // A later write of a stale public rules snapshot cannot resurrect the grant.
        resolver.save_tag_rules(&rules).unwrap();
        assert_eq!(
            check_visual_tag("纸纹 雾光", &resolver.tag_rules().unwrap()),
            Err("unknown_category")
        );
    }

    #[test]
    fn private_visual_grant_does_not_reclassify_protected_names_or_source_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = SqliteCatalog::open(&tmp.path().join("test.sqlite3")).unwrap();
        let mut rules = db.set_private_visual_tag("new_name", true).unwrap();
        rules.categories.insert("new_name".into(), 4);
        rules.aliases.insert("alias".into(), "new_name".into());
        rules.protected.insert("protected".into());
        db.save_tag_rules(&rules).unwrap();
        for term in [
            "protected",
            "new name",
            "alias",
            "masterpiece",
            "artist:name",
            "a\nb",
            "@name",
            "＿＿",
        ] {
            assert!(db.set_private_visual_tag(term, true).is_err(), "{term}");
        }
        let current = db.tag_rules().unwrap();
        assert_eq!(current.private_visual.len(), 1);
        assert_eq!(
            check_visual_tag("new name", &current),
            Err("identity_merged_locally")
        );
        // A user can revoke even a now-inactive private term.
        assert!(db
            .set_private_visual_tag("new_name", false)
            .unwrap()
            .private_visual
            .is_empty());
    }
}
