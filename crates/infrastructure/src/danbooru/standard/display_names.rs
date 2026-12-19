//! Gallery-local, human-confirmed display hints keyed by public Danbooru tag ID.
//! Never serialize these into TagRules, a public feed, training captions or model input.
use super::*;
use crate::catalog::SqliteCatalog;
const EXISTS:&str="SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='bdm_private_tag_name_v1')";
fn get(c: &Connection, id: i64) -> Result<Option<String>> {
    if !c.query_row(EXISTS, [], |r| r.get::<_, bool>(0))? {
        return Ok(None);
    }
    Ok(c.query_row(
        "SELECT display FROM bdm_private_tag_name_v1 WHERE tag_id=?",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}
impl SqliteCatalog {
    pub fn local_tag_display_name(&self, id: i64) -> Result<Option<String>> {
        get(&self.connection, id)
    }
    /// Explicit user edit only, compare the value shown before confirmation.
    pub fn set_local_tag_display_name(
        &mut self,
        id: i64,
        expected: Option<&str>,
        new: &str,
    ) -> Result<()> {
        let new = new.trim();
        if !(1..FIRST).contains(&id) || new.len() > 256 || new.chars().any(char::is_control) {
            return invalid("译名最多 256 字节，不可含控制字符。");
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if get(&tx, id)?.as_deref() != expected {
            return invalid("人工译名已变化。请重新查询，再确认修改。");
        }
        if expected.unwrap_or("") != new {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS bdm_private_tag_name_v1(tag_id INTEGER PRIMARY KEY,display TEXT NOT NULL); CREATE INDEX IF NOT EXISTS bdm_private_tag_name_text_v1 ON bdm_private_tag_name_v1(display);")?;
            if new.is_empty() {
                tx.execute("DELETE FROM bdm_private_tag_name_v1 WHERE tag_id=?", [id])?;
            } else {
                tx.execute("INSERT INTO bdm_private_tag_name_v1 VALUES(?,?) ON CONFLICT(tag_id) DO UPDATE SET display=excluded.display",params![id,new])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    /// Identical human labels can legitimately refer to multiple distinct public IDs.
    pub fn local_display_tag_ids(&self, display: &str) -> Result<Vec<i64>> {
        if !self
            .connection
            .query_row(EXISTS, [], |r| r.get::<_, bool>(0))?
        {
            return Ok(vec![]);
        }
        let mut q = self.connection.prepare(
            "SELECT tag_id FROM bdm_private_tag_name_v1 WHERE display=? ORDER BY tag_id LIMIT 65",
        )?;
        let ids = q
            .query_map([display], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if ids.len() > 64 {
            return invalid("译名匹配超过 64 项，请使用英文规范名。");
        }
        Ok(ids)
    }
}
