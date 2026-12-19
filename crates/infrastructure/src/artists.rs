//! Manual identity overlay. A display name, post number or inferred tag never
//! links accounts. Existing collections and media are observations, not owners.
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_domain::sources::SourceProvider;
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

mod query;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, IngestError>;
const MAX_ACCOUNTS: usize = 64;

#[derive(
    Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    /// Tag ID, not tag spelling, artist-record ID or post ID. Includes Safebooru (donmai).
    DanbooruTagId(String),
    GelbooruTagId(String),
    /// User ID, not artwork/page ID.
    PixivUid(String),
    /// Manually declared only. Never use the screen name.
    XUserId(String),
    /// An opaque local identity chosen by the user.
    LocalId(String),
}

impl Account {
    fn key(&self) -> Result<(&'static str, &str)> {
        let (provider, id) = match self {
            Self::DanbooruTagId(id) => (SourceProvider::Danbooru.key(), id),
            Self::GelbooruTagId(id) => (SourceProvider::Gelbooru.key(), id),
            Self::PixivUid(id) => (SourceProvider::Pixiv.key(), id),
            Self::XUserId(id) => ("x", id),
            Self::LocalId(id) => {
                if !(1..=64).contains(&id.len())
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(invalid());
                }
                return Ok(("local", id));
            }
        };
        let n = id.parse::<u64>().map_err(|_| invalid())?;
        if n == 0 || n.to_string() != *id || (provider != "x" && n > i64::MAX as u64) {
            return Err(invalid());
        }
        Ok((provider, id))
    }

    fn decode(provider: &str, id: String) -> Result<Self> {
        let account = match provider {
            "danbooru" => Self::DanbooruTagId(id),
            "gelbooru" => Self::GelbooruTagId(id),
            "pixiv" => Self::PixivUid(id),
            "x" => Self::XUserId(id),
            "local" => Self::LocalId(id),
            _ => return Err(incompatible()),
        };
        account.key().map_err(|_| incompatible())?;
        Ok(account)
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum Query {
    List {
        #[serde(default)]
        after_id: i64,
    },
    Get {
        artist_id: i64,
    },
    Lookup {
        account: Account,
    },
    /// Resolve an existing artist collection, never a character or query.
    Collection {
        collection_id: i64,
    },
    /// Live collection membership, not proof of authorship or permission.
    Works {
        artist_id: i64,
        expected_revision: i64,
        #[serde(default)]
        after_media_id: i64,
        account: Option<Account>,
    },
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum Edit {
    Create {
        display_name: String,
        account: Account,
    },
    Rename {
        artist_id: i64,
        expected_revision: i64,
        display_name: String,
    },
    SetAliases {
        artist_id: i64,
        expected_revision: i64,
        aliases: Vec<String>,
    },
    Bind {
        artist_id: i64,
        expected_revision: i64,
        account: Account,
    },
    Unbind {
        artist_id: i64,
        expected_revision: i64,
        account: Account,
    },
    /// Move exactly the selected bindings; never infer other relationships.
    Transfer {
        artist_id: i64,
        expected_revision: i64,
        to_artist_id: i64,
        to_revision: i64,
        accounts: Vec<Account>,
    },
}

fn err(code: &'static str, message: &'static str) -> IngestError {
    IngestError::Feedback {
        code,
        message,
        next: None,
    }
}
fn invalid() -> IngestError {
    err(
        "invalid_arguments",
        "Use a canonical source ID string, a valid local key or distinct names/account keys within limits.",
    )
}
fn conflict() -> IngestError {
    err(
        "artist_conflict",
        "Artist or account ownership changed. Reload both identities.",
    )
}
fn incompatible() -> IngestError {
    err(
        "artist_schema_mismatch",
        "Unrecognized catalog or artist extension; refusing to modify it.",
    )
}
fn missing() -> IngestError {
    err("artist_not_found", "Artist has not been registered.")
}

const OBJECTS: &[(&str, &str)] = &[
    (
        "bdm_artist_profiles",
        "CREATE TABLE bdm_artist_profiles (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        display_name TEXT NOT NULL CHECK(length(display_name) BETWEEN 1 AND 256),
        aliases TEXT NOT NULL DEFAULT '[]',
        revision INTEGER NOT NULL DEFAULT 1 CHECK(revision>0 AND typeof(revision)='integer')
    )",
    ),
    (
        "bdm_artist_accounts",
        "CREATE TABLE bdm_artist_accounts (
        provider TEXT NOT NULL CHECK(provider IN ('danbooru','gelbooru','pixiv','x','local')),
        account_id TEXT NOT NULL CHECK(length(account_id) BETWEEN 1 AND 64),
        artist_id INTEGER NOT NULL REFERENCES bdm_artist_profiles(id) ON DELETE RESTRICT,
        PRIMARY KEY(provider,account_id)
    ) WITHOUT ROWID",
    ),
    (
        "bdm_artist_by_profile",
        "CREATE INDEX bdm_artist_by_profile ON bdm_artist_accounts(artist_id,provider,account_id)",
    ),
];

// An old binary sees exactly the original v7 sources. No implicit bootstrap
// on read, no repair of partial schemas, no changes to shared migrations.
fn installed(db: &Connection) -> Result<bool> {
    let version: i64 = storage(db.pragma_query_value(None, "user_version", |r| r.get(0)))?;
    let fk: bool = storage(db.pragma_query_value(None, "foreign_keys", |r| r.get(0)))?;
    if version != crate::catalog::SCHEMA_VERSION || !fk {
        return Err(incompatible());
    }
    let mut q = storage(db.prepare("SELECT sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE"))?;
    let mut count = 0;
    for (name, sql) in OBJECTS {
        if let Some(found) = storage(q.query_row([name], |r| r.get::<_, String>(0)).optional())? {
            if found != *sql {
                return Err(incompatible());
            }
            count += 1;
        }
    }
    if count > 0 && count != OBJECTS.len() {
        return Err(incompatible());
    }
    Ok(count != 0)
}

fn owner(db: &Connection, account: &Account) -> Result<Option<i64>> {
    let (provider, id) = account.key()?;
    storage(
        db.query_row(
            "SELECT artist_id FROM bdm_artist_accounts WHERE provider=?1 AND account_id=?2",
            [provider, id],
            |r| r.get(0),
        )
        .optional(),
    )
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 256
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(())
}

fn reserve(db: &Connection, id: i64, n: usize) -> Result<()> {
    let total: usize = storage(db.query_row(
        "SELECT count(*) FROM bdm_artist_accounts WHERE artist_id=?1",
        [id],
        |r| r.get(0),
    ))?;
    if total.saturating_add(n) > MAX_ACCOUNTS {
        return Err(err("artist_limit", "At most 64 accounts per artist."));
    }
    Ok(())
}

fn bind(db: &Connection, id: i64, account: &Account) -> Result<()> {
    if owner(db, account)?.is_some() {
        return Err(err(
            "account_bound",
            "This account is already registered. Use lookup and an explicit transfer.",
        ));
    }
    reserve(db, id, 1)?;
    let (provider, key) = account.key()?;
    storage(db.execute(
        "INSERT INTO bdm_artist_accounts(provider,account_id,artist_id) VALUES(?1,?2,?3)",
        params![provider, key, id],
    ))?;
    Ok(())
}

fn advance(db: &Connection, id: i64, revision: i64) -> Result<()> {
    if id <= 0 || revision <= 0 || revision == i64::MAX {
        return Err(invalid());
    }
    if storage(db.execute(
        "UPDATE bdm_artist_profiles SET revision=revision+1 WHERE id=?1 AND revision=?2",
        [id, revision],
    ))? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

fn edit(db: &Connection, cmd: Edit) -> Result<Value> {
    let (id, revision) = match &cmd {
        Edit::Create {
            display_name,
            account,
        } => {
            check_name(display_name)?;
            storage(db.execute(
                "INSERT INTO bdm_artist_profiles(display_name) VALUES(?1)",
                [display_name],
            ))?;
            let id = db.last_insert_rowid();
            bind(db, id, account)?;
            return Ok(json!({"artist_id":id,"revision":1}));
        }
        Edit::Rename {
            artist_id,
            expected_revision,
            ..
        }
        | Edit::SetAliases {
            artist_id,
            expected_revision,
            ..
        }
        | Edit::Bind {
            artist_id,
            expected_revision,
            ..
        }
        | Edit::Unbind {
            artist_id,
            expected_revision,
            ..
        }
        | Edit::Transfer {
            artist_id,
            expected_revision,
            ..
        } => (*artist_id, *expected_revision),
    };
    advance(db, id, revision)?;
    match cmd {
        Edit::Create { .. } => unreachable!(),
        Edit::Rename { display_name, .. } => {
            check_name(&display_name)?;
            storage(db.execute(
                "UPDATE bdm_artist_profiles SET display_name=?1 WHERE id=?2",
                params![display_name, id],
            ))?;
        }
        Edit::SetAliases { aliases, .. } => {
            if aliases.len() > 16 || aliases.iter().collect::<BTreeSet<_>>().len() != aliases.len()
            {
                return Err(invalid());
            }
            for alias in &aliases {
                check_name(alias)?;
            }
            storage(db.execute(
                "UPDATE bdm_artist_profiles SET aliases=?1 WHERE id=?2",
                params![json!(aliases).to_string(), id],
            ))?;
        }
        Edit::Bind { account, .. } => bind(db, id, &account)?,
        Edit::Unbind { account, .. } => {
            let (provider, key) = account.key()?;
            let changed = storage(db.execute(
                "DELETE FROM bdm_artist_accounts
                 WHERE provider=?1 AND account_id=?2 AND artist_id=?3",
                params![provider, key, id],
            ))?;
            if changed != 1 {
                return Err(conflict());
            }
        }
        Edit::Transfer {
            to_artist_id,
            to_revision,
            accounts,
            ..
        } => {
            if id == to_artist_id
                || !(1..=MAX_ACCOUNTS).contains(&accounts.len())
                || accounts.iter().collect::<BTreeSet<_>>().len() != accounts.len()
            {
                return Err(invalid());
            }
            advance(db, to_artist_id, to_revision)?;
            reserve(db, to_artist_id, accounts.len())?;
            for account in &accounts {
                let (provider, key) = account.key()?;
                let changed = storage(db.execute(
                    "UPDATE bdm_artist_accounts SET artist_id=?1
                     WHERE provider=?2 AND account_id=?3 AND artist_id=?4",
                    params![to_artist_id, provider, key, id],
                ))?;
                if changed != 1 {
                    return Err(conflict());
                }
            }
            return Ok(
                json!({"artist_id":id,"revision":revision+1,"to_artist_id":to_artist_id,"to_revision":to_revision+1}),
            );
        }
    }
    Ok(json!({"artist_id":id,"revision":revision+1}))
}

impl SqliteCatalog {
    pub fn artist(&mut self, query: Query) -> Result<Value> {
        let tx = storage(self.connection.transaction())?;
        let value = query::read(&tx, query, installed(&tx)?)?;
        storage(tx.commit())?;
        Ok(value)
    }
    /// Requires an explicitly write-enabled host. All changes including the
    /// first schema install and both transfer revisions roll back on failure.
    pub fn artist_edit(&mut self, command: Edit) -> Result<Value> {
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        if !installed(&tx)? {
            if !matches!(&command, Edit::Create { .. }) {
                return Err(missing());
            }
            for (_, sql) in OBJECTS {
                storage(tx.execute_batch(sql))?;
            }
        }
        let value = edit(&tx, command)?;
        storage(tx.commit())?;
        Ok(value)
    }
}
