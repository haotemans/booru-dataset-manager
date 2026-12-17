use super::*;

const PAGE: usize = 64;

fn collection(db: &Connection, account: &Account) -> Result<Option<i64>> {
    let (provider, key) = account.key()?;
    if matches!(account, Account::LocalId(_) | Account::XUserId(_)) {
        return Ok(None);
    }
    let id = key.parse::<i64>().map_err(|_| invalid())?;
    storage(
        db.query_row(
            "SELECT id FROM collections WHERE provider=?1 AND source_tag_id=?2 AND category=1",
            params![provider, id],
            |r| r.get(0),
        )
        .optional(),
    )
}

fn resolve(db: &Connection, account: &Account, ready: bool) -> Result<Value> {
    let collection_id = collection(db, account)?;
    let artist_id = if ready { owner(db, account)? } else { None };
    Ok(json!({"account":account,"artist_id":artist_id,"collection_id":collection_id}))
}

fn profile(db: &Connection, id: i64) -> Result<Value> {
    if id <= 0 {
        return Err(invalid());
    }
    let (name, aliases, revision): (String, String, i64) = storage(
        db.query_row(
            "SELECT display_name, aliases, revision FROM bdm_artist_profiles WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional(),
    )?
    .ok_or_else(missing)?;
    let aliases: Vec<String> = serde_json::from_str(&aliases).map_err(|_| incompatible())?;
    Ok(json!({"artist_id":id,"display_name":name,"aliases":aliases,"revision":revision}))
}

// v7's UNIQUE(provider,source_tag_id) keeps the join one-to-one. Preserve
// accounts without artist collections and validate the original TEXT keys:
// SQLite's integer cast alone would also accept malformed IDs.
fn bindings(db: &Connection, id: i64) -> Result<Vec<(Account, Option<i64>)>> {
    let mut q = storage(db.prepare(
        "SELECT a.provider,a.account_id,c.id FROM bdm_artist_accounts a
         LEFT JOIN collections c ON c.provider=a.provider
           AND c.source_tag_id=CAST(a.account_id AS INTEGER) AND c.category=1
           AND a.provider NOT IN ('local','x')
         WHERE a.artist_id=?1 ORDER BY a.provider,a.account_id LIMIT ?2",
    ))?;
    let rows = storage(q.query_map(params![id, MAX_ACCOUNTS + 1], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
    }))?;
    let mut result = Vec::new();
    for row in rows {
        let (provider, value, source) = storage(row)?;
        if result.len() == MAX_ACCOUNTS {
            return Err(incompatible());
        }
        result.push((Account::decode(&provider, value)?, source));
    }
    Ok(result)
}

// Each collection contributes at most PAGE+1 sorted candidates even if it
// contains millions of works. One media may be listed in several collections.
fn works(
    db: &Connection,
    id: i64,
    revision: i64,
    after: i64,
    filter: Option<Account>,
) -> Result<Value> {
    if after < 0 {
        return Err(invalid());
    }
    if profile(db, id)?["revision"] != revision {
        return Err(conflict());
    }
    let sources = if let Some(account) = filter {
        if owner(db, &account)? != Some(id) {
            return Err(conflict());
        }
        let source = collection(db, &account)?;
        vec![(account, source)]
    } else {
        bindings(db, id)?
    };
    let mut matches: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut q = storage(db.prepare(
        "SELECT media_id FROM collection_media
         WHERE collection_id=?1 AND media_id>?2 ORDER BY media_id LIMIT ?3",
    ))?;
    for source in sources.into_iter().filter_map(|(_, source)| source) {
        for row in storage(q.query_map(params![source, after, PAGE + 1], |r| r.get::<_, i64>(0)))? {
            matches.entry(storage(row)?).or_default().push(source);
        }
    }
    let next = if matches.len() > PAGE {
        matches.keys().nth(PAGE - 1).copied()
    } else {
        None
    };
    let items: Vec<_> = matches
        .into_iter()
        .take(PAGE)
        .map(|(media_id, collections)| json!({"media_id":media_id,"collection_ids":collections}))
        .collect();
    Ok(json!({"artist_id":id,"revision":revision,"items":items,"next_after_media_id":next}))
}

pub(super) fn read(db: &Connection, cmd: Query, ready: bool) -> Result<Value> {
    match cmd {
        Query::Collection { collection_id } => {
            if collection_id <= 0 {
                return Err(invalid());
            }
            let (provider, id): (String, i64) = storage(
                db.query_row(
                    "SELECT provider,source_tag_id FROM collections
                     WHERE id=?1 AND category=1 AND source_tag_id IS NOT NULL",
                    [collection_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional(),
            )?
            .ok_or_else(|| {
                err(
                    "artist_source_unavailable",
                    "An artist collection with a stable source ID is required.",
                )
            })?;
            resolve(db, &Account::decode(&provider, id.to_string())?, ready)
        }
        Query::Lookup { account } => resolve(db, &account, ready),
        Query::List { after_id } => {
            if after_id < 0 {
                return Err(invalid());
            }
            let mut items = Vec::new();
            if ready {
                let mut q = storage(db.prepare(
                    "SELECT id,display_name,revision FROM bdm_artist_profiles
                     WHERE id>?1 ORDER BY id LIMIT ?2",
                ))?;
                let rows = storage(q.query_map(params![after_id, PAGE + 1], |r| {
                    Ok(json!({
                        "artist_id": r.get::<_,i64>(0)?,
                        "display_name": r.get::<_,String>(1)?,
                        "revision": r.get::<_,i64>(2)?,
                    }))
                }))?;
                items = storage(rows.collect::<rusqlite::Result<_>>())?;
            }
            let next = if items.len() > PAGE {
                items.pop();
                items.last().and_then(|v| v["artist_id"].as_i64())
            } else {
                None
            };
            Ok(json!({"items":items,"next_after_id":next}))
        }
        _ if !ready => Err(missing()),
        Query::Get { artist_id } => {
            let mut output = profile(db, artist_id)?;
            output["bindings"] = Value::Array(
                bindings(db, artist_id)?.into_iter()
                    .map(|(account, collection_id)| json!({"account":account,"collection_id":collection_id}))
                    .collect(),
            );
            Ok(output)
        }
        Query::Works {
            artist_id,
            expected_revision,
            after_media_id,
            account,
        } => works(db, artist_id, expected_revision, after_media_id, account),
    }
}
