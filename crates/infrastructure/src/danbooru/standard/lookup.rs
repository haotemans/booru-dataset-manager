use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Serialize)]
pub struct Record {
    /// Danbooru *tag* ID, never an artist profile ID or gallery collection ID.
    pub tag_id: i64,
    pub canonical_name: String,
    pub category: u8,
    pub post_count: i64,
    pub deprecated: bool,
    pub updated_at: String,
}
#[derive(Debug, Serialize)]
pub struct Lookup {
    pub query: String,
    pub aliases: Vec<String>,
    pub record: Option<Record>,
    /// Source's active directed edges, NOT verified semantic family/identity.
    pub implies: Vec<String>,
    pub more_implications: bool,
    pub watermark_utc: i64,
}
impl Dictionary {
    pub fn lookup(&self, input: &str) -> Result<Lookup> {
        let input = input.trim().to_lowercase().replace(' ', "_");
        if !name_ok(&input) {
            return invalid("请提供一个完整的标签名。");
        }
        let tx = self.db.unchecked_transaction()?;
        let p = progress(&tx)?;
        if p.published_since_utc == 0 {
            return invalid("尚无完整、已发布的标准词库。");
        }
        let slot = p.published_slot;
        let mut key = input.clone();
        let mut seen = BTreeSet::new();
        let mut aliases = Vec::new();
        loop {
            let next:Option<String>=tx.query_row("SELECT target FROM entries WHERE slot=? AND stream=1 AND status='active' AND name=?",params![slot,key],|r|r.get(0)).optional()?;
            let Some(next) = next else { break };
            if !seen.insert(key.clone()) || seen.len() > 16 {
                return invalid("来源别名循环或过深，未确认规范名。");
            }
            aliases.push(key);
            key = next;
        }
        let record=tx.query_row("SELECT remote_id,name,category,posts,deprecated,modified FROM entries WHERE slot=? AND stream=0 AND name=?",params![slot,key],|r|Ok(Record{tag_id:r.get(0)?,canonical_name:r.get(1)?,category:r.get(2)?,post_count:r.get(3)?,deprecated:r.get(4)?,updated_at:r.get(5)?})).optional()?;
        let mut implies = Vec::new();
        if record.is_some() {
            let mut edges=tx.prepare("SELECT target FROM entries WHERE slot=? AND stream=2 AND name=? AND status='active' ORDER BY remote_id LIMIT 65")?;
            implies = edges
                .query_map(params![slot, key], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        let more_implications = implies.len() > 64;
        implies.truncate(64);
        tx.commit()?;
        Ok(Lookup {
            query: input,
            aliases,
            record,
            implies,
            more_implications,
            watermark_utc: p.published_since_utc,
        })
    }
}
impl Dictionary {
    pub fn current_name(&self, id: i64) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT e.name FROM entries e JOIN sync s ON e.slot=s.active WHERE s.watermark>0 AND e.stream=0 AND e.remote_id=?",[id],|r|r.get(0)).optional()?)
    }
}

/// Narrow public evidence for visual-tag preflight, not a tag rewrite.
pub(crate) enum ExactVisual {
    Canonical(i64),
    AliasHistory,
    Deprecated,
    NotGeneral,
    Missing,
}

impl Dictionary {
    /// One bounded, consistent read of the currently published generation.
    /// A spelling with any retained alias history is not exact evidence, even if
    /// an identically named tag row survives or the alias was retired/deleted.
    pub(crate) fn exact_visual_tags(
        &self,
        keys: &[&str],
    ) -> Result<Option<(i64, Vec<ExactVisual>)>> {
        if !(1..=64).contains(&keys.len()) || keys.iter().any(|key| !name_ok(key)) {
            return invalid("预检仅支持 1–64 个完整标签名。");
        }
        let tx = self.db.unchecked_transaction()?;
        let p = progress(&tx)?;
        if p.published_since_utc == 0 {
            return Ok(None);
        }
        let terms = {
            let mut alias = tx.prepare(
                "SELECT EXISTS(SELECT 1 FROM entries WHERE slot=? AND stream=1 AND name=?)",
            )?;
            let mut tag = tx.prepare(
                "SELECT remote_id, category, deprecated FROM entries WHERE slot=? AND stream=0 AND name=?",
            )?;
            let mut terms = Vec::with_capacity(keys.len());
            for key in keys {
                let binds = params![p.published_slot, key];
                let term = if alias.query_row(binds, |r| r.get::<_, bool>(0))? {
                    ExactVisual::AliasHistory
                } else {
                    match tag
                        .query_row(binds, |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, u8>(1)?,
                                r.get::<_, bool>(2)?,
                            ))
                        })
                        .optional()?
                    {
                        Some((_, _, true)) => ExactVisual::Deprecated,
                        Some((id, 0, false)) if (1..FIRST).contains(&id) => {
                            ExactVisual::Canonical(id)
                        }
                        Some(_) => ExactVisual::NotGeneral,
                        None => ExactVisual::Missing,
                    }
                };
                terms.push(term);
            }
            terms
        };
        tx.commit()?;
        Ok(Some((p.published_since_utc, terms)))
    }
}
