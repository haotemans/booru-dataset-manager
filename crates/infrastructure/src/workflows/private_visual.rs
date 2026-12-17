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

impl SqliteCatalog {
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
        let public: String = storage(tx.query_row(
            "SELECT metadata FROM tag_rules WHERE id=1",
            [],
            |r| r.get(0),
        ))?;
        let mut rules: TagRules = storage(serde_json::from_str(&public))?;
        load(&tx, &mut rules)?;
        if approved
            && (!rules.available_for_private_visual(&key)
                || FORBIDDEN_QUALITY_TAGS.contains(&key.as_str()))
        {
            return Err(invalid());
        }
        if rules.private_visual.contains(&key) != approved {
            if approved && rules.private_visual.len() >= MAX_TERMS {
                return Err(invalid());
            }
            storage(tx.execute_batch("CREATE TABLE IF NOT EXISTS bdm_private_visual_tag_v1(tag TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID"))?;
            if approved {
                storage(tx.execute(
                    "INSERT INTO bdm_private_visual_tag_v1(tag) VALUES(?1)",
                    [&key],
                ))?;
                rules.private_visual.insert(key);
            } else {
                storage(tx.execute("DELETE FROM bdm_private_visual_tag_v1 WHERE tag=?1", [&key]))?;
                rules.private_visual.remove(&key);
            }
            // Notify existing catalog subscribers through the same tag_rules event.
            storage(tx.execute("UPDATE tag_rules SET metadata=metadata WHERE id=1", []))?;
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
