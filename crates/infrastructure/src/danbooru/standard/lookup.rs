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
const MAX_SUGGESTIONS: usize = 8;
const PREFIX_WINDOW: usize = 12;

#[derive(Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub spelling: String,
    pub canonical_name: String,
    pub deprecated: bool,
}

/// Availability and matches from the same existing published-snapshot probe.
#[derive(Debug, PartialEq, Eq)]
pub enum PrefixSuggestions {
    InvalidInput,
    Unpublished,
    Published(Vec<Suggestion>),
}

fn normalize(input: &str) -> String {
    input.trim().to_lowercase().replace(' ', "_")
}

fn resolve_name(db: &Connection, slot: i64, input: &str) -> Result<(String, Vec<String>)> {
    let mut key = input.to_owned();
    let mut seen = BTreeSet::new();
    let mut aliases = Vec::new();
    let mut query = db.prepare_cached(
        "SELECT target FROM entries WHERE slot=? AND stream=1 AND status='active' AND name=?",
    )?;
    loop {
        let next = query
            .query_row(params![slot, key], |r| r.get::<_, String>(0))
            .optional()?;
        let Some(next) = next else { break };
        if !seen.insert(key.clone()) || seen.len() > 16 {
            return invalid("来源别名循环或过深，未确认规范名。");
        }
        aliases.push(key);
        key = next;
    }
    Ok((key, aliases))
}

/// Exclusive upper bound in SQLite's BINARY ordering (UTF-8 preserves scalar order).
/// Carry at the largest scalar; all-largest-scalar prefixes need only a lower bound.
fn prefix_end(prefix: &str) -> Option<String> {
    prefix.char_indices().rev().find_map(|(offset, c)| {
        if c == char::MAX {
            return None;
        }
        let next = if c == '\u{d7ff}' {
            '\u{e000}'
        } else {
            char::from_u32(c as u32 + 1)?
        };
        let mut bound = prefix[..offset].to_owned();
        bound.push(next);
        Some(bound)
    })
}

fn prefix_names(
    db: &Connection,
    slot: i64,
    prefix: &str,
    end: Option<&str>,
    aliases: bool,
) -> Result<Vec<String>> {
    let (index, stream) = if aliases {
        ("alias_name", "stream=1 AND status='active'")
    } else {
        ("tag_name", "stream=0")
    };
    let end_bound = if end.is_some() {
        "name<?3"
    } else {
        "?3 IS NULL"
    };
    // Index range + stable order + limit. No LIKE/wildcard expansion, sort of the
    // source rows, or post-filter that can walk an unbounded frequent prefix.
    let mut select = db.prepare(&format!(
        "SELECT name FROM entries INDEXED BY {index} WHERE slot=?1 AND {stream}
         AND name>=?2 AND {end_bound} ORDER BY name LIMIT {PREFIX_WINDOW}",
    ))?;
    let names = select
        .query_map(params![slot, prefix, end], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

impl Dictionary {
    /// App-wide public spellings only. Read two small indexed windows and then
    /// resolve candidates within one published snapshot, never staged entries.
    pub fn suggestions(&self, input: &str) -> Result<PrefixSuggestions> {
        let prefix = normalize(input);
        if prefix.chars().nth(1).is_none() || !name_ok(&prefix) {
            return Ok(PrefixSuggestions::InvalidInput);
        }
        let tx = self.db.unchecked_transaction()?;
        let p = progress(&tx)?;
        if p.published_since_utc == 0 {
            return Ok(PrefixSuggestions::Unpublished);
        }
        let slot = p.published_slot;
        let upper = prefix_end(&prefix);
        let mut names: BTreeSet<String> =
            prefix_names(&tx, slot, &prefix, upper.as_deref(), false)?
                .into_iter()
                .collect();
        names.extend(prefix_names(&tx, slot, &prefix, upper.as_deref(), true)?);
        let mut matches = Vec::new();
        {
            let mut tag =
                tx.prepare("SELECT deprecated FROM entries WHERE slot=? AND stream=0 AND name=?")?;
            for spelling in names {
                let (canonical_name, _) = match resolve_name(&tx, slot, &spelling) {
                    Ok(resolved) => resolved,
                    Err(Error::Invalid(_)) => continue, // Cyclic/overlong source alias.
                    Err(e) => return Err(e),
                };
                if let Some(deprecated) = tag
                    .query_row(params![slot, canonical_name], |r| r.get(0))
                    .optional()?
                {
                    matches.push(Suggestion {
                        spelling,
                        canonical_name,
                        deprecated,
                    });
                }
            }
        }
        tx.commit()?;
        // Exact first; within the bounded windows prefer current canonical names.
        let rank = |r: &Suggestion| {
            (
                r.spelling != prefix,
                r.deprecated,
                r.spelling != r.canonical_name,
            )
        };
        matches.sort_unstable_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.spelling.cmp(&b.spelling))
        });
        matches.truncate(MAX_SUGGESTIONS);
        Ok(PrefixSuggestions::Published(matches))
    }
}

impl Dictionary {
    pub fn lookup(&self, input: &str) -> Result<Lookup> {
        let input = normalize(input);
        if !name_ok(&input) {
            return invalid("请提供一个完整的标签名。");
        }
        let tx = self.db.unchecked_transaction()?;
        let p = progress(&tx)?;
        if p.published_since_utc == 0 {
            return invalid("尚无完整、已发布的标准词库。");
        }
        let slot = p.published_slot;
        let (key, aliases) = resolve_name(&tx, slot, &input)?;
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
