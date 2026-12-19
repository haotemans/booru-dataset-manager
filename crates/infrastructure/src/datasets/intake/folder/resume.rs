//! Source-preserving resume. The private manifest can never authorize cleanup.
//! Only a catalog receipt committed with Members+Caption proves an applied row.
use super::*;
use rusqlite::{OpenFlags, Transaction};
use serde::{Deserialize, Serialize};

const DB: &str = "review.sqlite3";
const LOCK: &str = "copy.lock";
const TABLE: &str = "dataset_folder_receipts";
const RECEIPTS: &str = "CREATE TABLE dataset_folder_receipts (
    plan_uuid TEXT NOT NULL, position INTEGER NOT NULL CHECK(position>0),
    plan_digest TEXT NOT NULL, row_digest TEXT NOT NULL, dataset_id INTEGER NOT NULL,
    before_rev INTEGER NOT NULL, after_rev INTEGER NOT NULL,
    media_id INTEGER NOT NULL, source_sha TEXT NOT NULL, working_sha TEXT NOT NULL,
    caption_fingerprint TEXT NOT NULL,
    member_inserted INTEGER NOT NULL CHECK(member_inserted IN(0,1)),
    PRIMARY KEY(plan_uuid,position)
) WITHOUT ROWID";
const PREFIX: &str = "bdm-folder-review-";

type FileId = (u64, u64, SystemTime);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u8,
    uuid: String,
    vault: (u64, u64),
    plan_dir: (u64, u64),
    manifest_file: FileId,
    catalog: FileId,
    folder: Vec<u8>,
    source_root: (u64, u64),
    library: Vec<u8>,
    library_root: (u64, u64),
    target: (i64, i64),
    minimum: u32,
    flatten: bool,
    count: usize,
    skipped: usize,
    missing_txt: usize,
    empty_txt: usize,
}

pub struct SavedFolderPlan {
    pub token: String,
    pub total: usize,
    pub recorded: usize,
    pub folder: PathBuf,
    pub terminal: bool,
}

struct Plan {
    review: FolderReview,
    header: Header,
    digest: String,
}

pub(in crate::datasets::intake) struct RowIntent<'a> {
    plan: &'a Header,
    digest: &'a str,
    position: usize,
    fingerprint: &'a str,
    image: &'a str,
    txt: Option<&'a str>,
}

impl RowIntent<'_> {
    pub(in crate::datasets::intake) fn verify_inputs(&self, review: &Review) -> Result<()> {
        if input_stamp(&review.path)? != self.image
            || self
                .txt
                .map(|s| input_stamp(&review.path.with_extension("txt")).map(|t| t == s))
                .transpose()?
                == Some(false)
        {
            return Err(err(
                "folder_source_changed",
                "A reviewed source identity changed.",
            ));
        }
        if self.txt.is_some() && review.caption.as_deref() != Some(caption(&review.path)?.as_str())
        {
            return Err(err(
                "folder_source_changed",
                "The reviewed Caption content changed.",
            ));
        }
        Ok(())
    }
}

fn changed() -> IngestError {
    err(
        "folder_plan_changed",
        "Saved folder plan is missing, foreign, or changed.",
    )
}

fn valid_token(token: &str) -> bool {
    token.strip_prefix(PREFIX).is_some_and(|s| {
        (6..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

pub(super) fn directory_id(path: &Path) -> Result<(u64, u64)> {
    check_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = storage(fs::symlink_metadata(path))?;
        Ok((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        let dir = storage(winapi_util::Handle::from_path_any(path))?;
        let m = storage(winapi_util::file::information(dir.as_file()))?;
        if m.file_attributes() & 0x400 != 0 {
            return Err(changed());
        }
        Ok((m.volume_serial_number(), m.file_index()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(changed())
    }
}

pub(super) fn vault(library: &Path, catalog: FileId, create: bool) -> Result<PathBuf> {
    #[cfg(test)]
    let base = library.parent().ok_or_else(changed)?.to_owned();
    #[cfg(all(not(test), unix))]
    let base = std::env::home_dir().ok_or_else(changed)?;
    #[cfg(all(not(test), windows))]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(changed)?;
    #[cfg(all(not(test), not(any(unix, windows))))]
    let base: PathBuf = return Err(changed());
    check_dir(&base)?;
    let root = base.join(".bdm-folder-copy-v1");
    make_private(&root, &base, create)?;
    let key = storage(serde_json::to_vec(&(catalog, encode_path(library))))?;
    let namespace = root.join(format!("{:x}", Sha256::digest(key)));
    make_private(&namespace, &root, create)?;
    Ok(namespace)
}

fn make_private(path: &Path, owner: &Path, create: bool) -> Result<()> {
    if create {
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)
        };
        #[cfg(not(unix))]
        let created = fs::DirBuilder::new().create(path);
        match created {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return storage(Err(e)),
        }
    }
    private_child(path, owner)
}

fn private_child(path: &Path, owner: &Path) -> Result<()> {
    check_dir(path)?;
    if path.parent() != Some(owner) {
        return Err(changed());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = storage(fs::symlink_metadata(path))?;
        let o = storage(fs::symlink_metadata(owner))?;
        if m.uid() != o.uid() || m.mode() & 0o077 != 0 {
            return Err(changed());
        }
    }
    Ok(())
}

pub(super) fn input_stamp(path: &Path) -> Result<String> {
    if !present_local_input(path)? {
        return Err(err(
            "folder_source_changed",
            "A reviewed source is missing or unsupported.",
        ));
    }
    let id = CatalogObserver::file_identity(path).ok_or_else(changed)?;
    storage(serde_json::to_string(&id))
}

fn manifest_id(dir: &Path) -> Result<FileId> {
    let path = dir.join(DB);
    if !present_local_input(&path)? {
        return Err(changed());
    }
    CatalogObserver::file_identity(&path).ok_or_else(changed)
}

fn manifest(dir: &Path, read_only: bool) -> Result<Connection> {
    let before = manifest_id(dir)?;
    let flags = OpenFlags::SQLITE_OPEN_NOFOLLOW
        | if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
    let db = storage(Connection::open_with_flags(dir.join(DB), flags))?;
    if manifest_id(dir)? != before {
        return Err(changed());
    }
    if !read_only {
        storage(db.execute_batch("PRAGMA synchronous=FULL; PRAGMA cache_size=-1024;"))?;
    }
    Ok(db)
}

fn uuid(db: &Connection) -> Result<String> {
    let value: String =
        storage(db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0)))?;
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(changed());
    }
    // Version 4 UUID (the plan UUID never grants authority).
    Ok(format!(
        "{}-{}-4{}-8{}-{}",
        &value[..8],
        &value[8..12],
        &value[13..16],
        &value[17..20],
        &value[20..]
    ))
}

struct FrozenRow {
    hash: String,
    image: String,
    txt: Option<String>,
}
fn frozen_row(db: &Connection, position: usize) -> Result<FrozenRow> {
    let decoded=storage(db.query_row(
        "SELECT path,sha256,bytes,width,height,duplicate,caption,image_stamp,txt_stamp FROM reviewed WHERE seq=?1",
        [position as i64], |r| Ok((r.get::<_,Vec<u8>>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,Option<String>>(6)?,r.get::<_,String>(7)?,r.get::<_,Option<String>>(8)?))))?;
    let bytes = storage(serde_json::to_vec(&(position, &decoded)))?;
    Ok(FrozenRow {
        hash: format!("{:x}", Sha256::digest(bytes)),
        image: decoded.7,
        txt: decoded.8,
    })
}

fn seal(db: &Connection, header: &Header) -> Result<String> {
    let mut state = Sha256::new();
    state.update(b"BDM_FOLDER_COPY_V1");
    state.update(storage(serde_json::to_vec(header))?);
    let count: usize = storage(db.query_row("SELECT COUNT(*) FROM reviewed", [], |r| r.get(0)))?;
    if count != header.count || count == 0 {
        return Err(changed());
    }
    for pos in 1..=count {
        state.update(frozen_row(db, pos)?.hash);
    }
    Ok(format!("{:x}", state.finalize()))
}

fn catalog_id(repo: &SqliteCatalog) -> Result<FileId> {
    repo.connection
        .path()
        .and_then(|p| CatalogObserver::file_identity(Path::new(p)))
        .ok_or_else(changed)
}

impl Plan {
    fn approve(repo: &SqliteCatalog, mut review: FolderReview) -> Result<Self> {
        if catalog_id(repo)? != review.catalog {
            return Err(err("folder_catalog_changed", "The catalog changed."));
        }
        check(&repo.connection, review.target.0, Some(review.target.1))?;
        let vault = vault(&review.library, review.catalog, false)?;
        private_child(&review.location, &vault)?;
        if directory_id(&review.folder)? != review.source_root
            || directory_id(&review.library)? != review.library_root
        {
            return Err(err(
                "folder_source_changed",
                "The selected source or library directory was replaced.",
            ));
        }
        let header = Header {
            version: 1,
            uuid: uuid(&review.manifest)?,
            vault: directory_id(&vault)?,
            plan_dir: directory_id(&review.location)?,
            manifest_file: manifest_id(&review.location)?,
            catalog: review.catalog,
            folder: encode_path(&review.folder),
            source_root: review.source_root,
            library: encode_path(&review.library),
            library_root: review.library_root,
            target: review.target,
            minimum: review.minimum,
            flatten: review.flatten,
            count: review.count,
            skipped: review.skipped,
            missing_txt: review.missing_txt,
            empty_txt: review.empty_txt,
        };
        let digest = seal(&review.manifest, &header)?;
        let token = review
            .location
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(changed)?;
        if !valid_token(token) {
            return Err(changed());
        }
        // The preflight's temporary directory becomes persistent only after
        // explicit approval. No source pathname is moved or deleted.
        let _persistent = review.scratch.take().ok_or_else(changed)?.keep();
        let lock = storage(
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(review.location.join(LOCK)),
        )?;
        storage(lock.sync_all())?;
        storage(review.manifest.execute(
            "INSERT INTO seal VALUES(1,?1,?2)",
            params![storage(serde_json::to_string(&header))?, digest],
        ))?;
        Ok(Self {
            review,
            header,
            digest,
        })
    }

    fn open(
        repo: &SqliteCatalog,
        library: &Path,
        dataset: i64,
        token: &str,
        read_only: bool,
    ) -> Result<Self> {
        if !valid_token(token) {
            return Err(changed());
        }
        let library = storage(library.canonicalize())?;
        let vault = vault(&library, catalog_id(repo)?, false)?;
        let location = vault.join(token);
        private_child(&location, &vault)?;
        let db = manifest(&location, read_only)?;
        let (raw, digest): (String, String) = storage(
            db.query_row("SELECT header,digest FROM seal WHERE slot=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional(),
        )?
        .ok_or_else(changed)?;
        let header: Header = storage(serde_json::from_str(&raw))?;
        let folder = PathBuf::from(decode_path(header.folder.clone())?);
        if header.catalog != catalog_id(repo)? {
            return Err(err(
                "folder_catalog_changed",
                "This plan belongs to a different catalog.",
            ));
        }
        if header.version != 1
            || header.target.0 != dataset
            || header.library != encode_path(&library)
            || directory_id(&vault)? != header.vault
            || directory_id(&location)? != header.plan_dir
            || manifest_id(&location)? != header.manifest_file
            || directory_id(&library)? != header.library_root
            || seal(&db, &header)? != digest
        {
            return Err(changed());
        }
        if directory_id(&folder).ok() != Some(header.source_root) {
            return Err(err(
                "folder_source_changed",
                "The reviewed source folder identity changed.",
            ));
        }
        let review = FolderReview {
            manifest: db,
            scratch: None,
            location,
            source_root: header.source_root,
            library_root: header.library_root,
            folder,
            library,
            target: header.target,
            catalog: header.catalog,
            minimum: header.minimum,
            flatten: header.flatten,
            count: header.count,
            skipped: header.skipped,
            missing_txt: header.missing_txt,
            empty_txt: header.empty_txt,
        };
        Ok(Self {
            review,
            header,
            digest,
        })
    }

    fn token(&self) -> Result<String> {
        self.review
            .location
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| valid_token(s))
            .map(str::to_owned)
            .ok_or_else(changed)
    }

    fn lock(&self) -> Result<fs::File> {
        let p = self.review.location.join(LOCK);
        if !present_local_input(&p)? {
            return Err(changed());
        }
        let id = input_stamp(&p)?;
        let file = open_caption_input(&p)?;
        fs2::FileExt::try_lock_exclusive(&file)
            .map_err(|_| err("folder_resume_busy", "This folder plan is being applied."))?;
        if input_stamp(&p)? != id {
            return Err(changed());
        }
        Ok(file)
    }
}

fn receipt_table(db: &Connection) -> Result<bool> {
    let identity: Option<(String, String)> = storage(
        db.query_row(
            "SELECT type,sql FROM sqlite_schema WHERE name=?1",
            [TABLE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional(),
    )?;
    match identity {
        None => Ok(false),
        Some((kind, definition)) if kind == "table" && definition == RECEIPTS => Ok(true),
        _ => Err(err(
            "folder_receipt_schema",
            "The existing folder receipt schema is incompatible.",
        )),
    }
}

fn member_caption_fingerprint(
    db: &Connection,
    root: &Path,
    dataset: i64,
    media: i64,
    revision: i64,
) -> Result<String> {
    let member: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM virtual_dataset_members WHERE dataset_id=?1 AND media_id=?2)",
        params![dataset, media],
        |r| r.get(0),
    ))?;
    if !member {
        return Err(err(
            "folder_dataset_changed",
            "A recorded member was detached.",
        ));
    }
    let current =
        text::Member::new(dataset, media, TextKind::Caption, revision).read(db, root, head(db)?)?;
    let mode = current["mode"].as_str().ok_or_else(changed)?;
    let local = if mode == "inherit" {
        None
    } else {
        current["effective_text"].as_str()
    };
    let bytes = storage(serde_json::to_vec(&(mode, local)))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(in crate::datasets::intake) fn record_row(
    tx: &Transaction<'_>,
    row: &RowIntent<'_>,
    review: &Review,
    media: &StoredMedia,
    after: i64,
    inserted: bool,
) -> Result<()> {
    if row.plan.catalog != review.catalog
        || row.plan.target.0 != review.dataset_id
        || row.position == 0
        || row.position > row.plan.count
    {
        return Err(changed());
    }
    if !receipt_table(tx)? {
        storage(tx.execute(RECEIPTS, []))?;
    }
    let cap = member_caption_fingerprint(tx, &review.library, review.dataset_id, media.id, after)?;
    storage(tx.execute(
        "INSERT INTO dataset_folder_receipts(plan_uuid,position,plan_digest,row_digest,dataset_id,before_rev,after_rev,media_id,source_sha,working_sha,caption_fingerprint,member_inserted) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![row.plan.uuid,row.position as i64,row.digest,row.fingerprint,review.dataset_id,review.revision,after,media.id,review.sha256,media.sha256,cap,inserted],
    ))?;
    Ok(())
}

#[derive(Debug)]
struct Previous {
    before: i64,
    after: i64,
    id: i64,
    inserted: bool,
}
fn previous(
    db: &Connection,
    plan: &Plan,
    pos: usize,
    row: &FrozenRow,
    item: &Review,
) -> Result<Option<Previous>> {
    let data=storage(db.query_row(
        "SELECT plan_digest,row_digest,dataset_id,before_rev,after_rev,media_id,source_sha,working_sha,caption_fingerprint,member_inserted FROM dataset_folder_receipts WHERE plan_uuid=?1 AND position=?2",
        params![plan.header.uuid,pos as i64],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,String>(6)?,r.get::<_,String>(7)?,r.get::<_,String>(8)?,r.get::<_,bool>(9)?))).optional())?;
    let Some((digest, frozen, dataset, before, after, id, src, working, cap, inserted)) = data
    else {
        return Ok(None);
    };
    if digest != plan.digest
        || frozen != row.hash
        || dataset != item.dataset_id
        || src != item.sha256
        || after < before
    {
        return Err(changed());
    }
    let media = available_media(db, &plan.review.library, id).map_err(|_| {
        err(
            "folder_dataset_changed",
            "A previously applied member is no longer available.",
        )
    })?;
    if media.sha256 != working || media.source_digest() != Some(src.as_str()) {
        return Err(err(
            "folder_dataset_changed",
            "A previously applied member has changed.",
        ));
    }
    let current = check(db, dataset, None)?;
    if member_caption_fingerprint(db, &plan.review.library, dataset, id, current)? != cap {
        return Err(err(
            "folder_dataset_changed",
            "A recorded member Caption changed.",
        ));
    }
    Ok(Some(Previous {
        before,
        after,
        id,
        inserted,
    }))
}

fn progress(db: &Connection, plan: &Plan) -> Result<(usize, i64)> {
    if !receipt_table(db)? {
        return Ok((0, plan.header.target.1));
    }
    let (count, last): (usize, usize) = storage(db.query_row(
        "SELECT COUNT(*),COALESCE(MAX(position),0) FROM dataset_folder_receipts WHERE plan_uuid=?1",
        [&plan.header.uuid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))?;
    if count != last || count > plan.header.count {
        return Err(changed());
    }
    let rev = if last == 0 {
        plan.header.target.1
    } else {
        storage(db.query_row("SELECT after_rev FROM dataset_folder_receipts WHERE plan_uuid=?1 AND position=?2 AND plan_digest=?3 AND dataset_id=?4",params![plan.header.uuid,last as i64,plan.digest,plan.header.target.0],|r|r.get(0)))?
    };
    Ok((count, rev))
}

fn stop(total: usize, path: PathBuf, error: IngestError) -> FolderReceipt {
    FolderReceipt {
        completed: 0,
        total,
        stopped: Some((path, error)),
        recovery: None,
        inserted: 0,
        matching: 0,
        replayed: 0,
    }
}

impl SqliteCatalog {
    pub(in crate::datasets::intake) fn import_folder_with_hook(
        &mut self,
        review: FolderReview,
        hook: impl FnMut() -> Result<()>,
    ) -> FolderReceipt {
        let total = review.count;
        let path = review.folder.clone();
        match Plan::approve(self, review) {
            Ok(plan) => self.run_folder(plan, hook),
            Err(error) => stop(total, path, error),
        }
    }

    /// Read-only discovery. Missing/unsealed/foreign manifests never add schema.
    pub fn saved_folder_plans(&self, library: &Path, dataset: i64) -> Result<Vec<String>> {
        let library = storage(library.canonicalize())?;
        let vault = match vault(&library, catalog_id(self)?, false) {
            Ok(v) => v,
            Err(_) => return Ok(vec![]),
        };
        let fresh = catalog_id(self)?;
        let mut found = Vec::new();
        for entry in storage(fs::read_dir(&vault))? {
            let entry = storage(entry)?;
            let name = entry.file_name();
            let Some(token) = name.to_str().filter(|s| valid_token(s)) else {
                continue;
            };
            let location = entry.path();
            if private_child(&location, &vault).is_err() {
                continue;
            }
            let Some(db) = manifest(&location, true).ok() else {
                continue;
            };
            let raw: Option<String> = db
                .query_row("SELECT header FROM seal WHERE slot=1", [], |r| r.get(0))
                .ok();
            let Some(header) = raw.and_then(|r| serde_json::from_str::<Header>(&r).ok()) else {
                continue;
            };
            if header.catalog == fresh
                && header.target.0 == dataset
                && header.library == encode_path(&library)
            {
                found.push(token.to_owned());
                // Only the quick discovery window is bounded. A known token
                // can be looked up directly no matter how many plans exist.
                if found.len() == 32 {
                    break;
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Validate the entire immutable review before exposing a fresh confirmation.
    pub fn inspect_saved_folder(
        &self,
        library: &Path,
        dataset: i64,
        token: &str,
    ) -> Result<SavedFolderPlan> {
        let plan = Plan::open(self, library, dataset, token, true)?;
        let (recorded, rev) = progress(&self.connection, &plan)?;
        if check(&self.connection, dataset, None)? != rev {
            return Err(err(
                "folder_dataset_changed",
                "The dataset revision changed; review the source again.",
            ));
        }
        Ok(SavedFolderPlan {
            token: plan.token()?,
            total: plan.header.count,
            recorded,
            folder: plan.review.folder.clone(),
            terminal: recorded == plan.header.count,
        })
    }

    /// Call only from a new affirmative confirmation. No source cleanup mode.
    pub fn resume_saved_folder(
        &mut self,
        library: &Path,
        dataset: i64,
        token: &str,
    ) -> Result<FolderReceipt> {
        let plan = Plan::open(self, library, dataset, token, false)?;
        Ok(self.run_folder(plan, || Ok(())))
    }

    fn run_folder(
        &mut self,
        plan: Plan,
        mut after_catalog_commit: impl FnMut() -> Result<()>,
    ) -> FolderReceipt {
        let total = plan.header.count;
        let mut path = plan.review.folder.clone();
        let mut result = FolderReceipt {
            completed: 0,
            total,
            stopped: None,
            recovery: plan.token().ok(),
            inserted: 0,
            matching: 0,
            replayed: 0,
        };
        let run = (|| -> Result<()> {
            let _lock = plan.lock()?;
            let (recorded, latest) = progress(&self.connection, &plan)?;
            if check(&self.connection, plan.header.target.0, None)? != latest {
                return Err(err(
                    "folder_dataset_changed",
                    "The dataset revision changed; review the source again.",
                ));
            }
            let mut revision = plan.header.target.1;
            // The private application index is only an optimisation. Rebuild
            // it from authoritative, sealed catalog receipts on every run.
            storage(plan.review.manifest.execute("DELETE FROM applied", []))?;
            let mut pos = 0;
            for page in 0..total.div_ceil(FOLDER_PAGE_SIZE) {
                for mut item in plan.review.page(page)? {
                    pos += 1;
                    path = item.path.clone();
                    if !path.starts_with(&plan.review.folder)
                        || path.starts_with(&plan.review.library)
                    {
                        return Err(changed());
                    }
                    item.revision = revision;
                    let frozen = frozen_row(&plan.review.manifest, pos)?;
                    let (id, next, inserted) = if pos <= recorded {
                        let row = previous(&self.connection, &plan, pos, &frozen, &item)?
                            .ok_or_else(changed)?;
                        if row.before != revision {
                            return Err(changed());
                        }
                        result.replayed += 1;
                        (row.id, row.after, row.inserted)
                    } else {
                        check_dir(path.parent().ok_or_else(changed)?)?;
                        if directory_id(&plan.review.folder)? != plan.header.source_root {
                            return Err(err("folder_source_changed", "The source folder changed."));
                        }
                        if item.duplicate.is_none() {
                            item.duplicate = storage(
                                plan.review
                                    .manifest
                                    .query_row(
                                        "SELECT media_id FROM applied WHERE sha256=?1",
                                        [&item.sha256],
                                        |r| r.get(0),
                                    )
                                    .optional(),
                            )?;
                            if item.duplicate.is_none() {
                                // A crash may have published managed media
                                // before the atomic member/Caption transaction.
                                // Re-observe the exact bytes, not a new source.
                                let fresh = self.preview_dataset_image(
                                    &item.library,
                                    (item.dataset_id, revision),
                                    &item.path,
                                    item.caption.is_some(),
                                    item.minimum,
                                    item.flatten,
                                )?;
                                item.duplicate = fresh.duplicate;
                                if fresh != item {
                                    return Err(err(
                                        "folder_source_changed",
                                        "Reviewed image or Caption changed.",
                                    ));
                                }
                            }
                        }
                        let intent = RowIntent {
                            plan: &plan.header,
                            digest: &plan.digest,
                            position: pos,
                            fingerprint: &frozen.hash,
                            image: &frozen.image,
                            txt: frozen.txt.as_deref(),
                        };
                        intent.verify_inputs(&item)?;
                        let done = self.copy_dataset_image_recorded(&item, false, Some(&intent))?;
                        // Fault seam: the catalog is authoritative even if
                        // our local cursor was never committed.
                        after_catalog_commit()?;
                        done
                    };
                    revision = next;
                    result.completed += 1;
                    if inserted {
                        result.inserted += 1;
                    } else {
                        result.matching += 1;
                    }
                    let tx = storage(plan.review.manifest.unchecked_transaction())?;
                    storage(tx.execute(
                        "INSERT OR IGNORE INTO applied VALUES(?1,?2)",
                        params![item.sha256, id],
                    ))?;
                    storage(tx.execute(
                        "UPDATE progress SET completed=?1 WHERE slot=1",
                        [pos as i64],
                    ))?;
                    storage(tx.commit())?;
                }
            }
            // Terminal receipts are kept as historical results, not reusable
            // permissions or future source-file cleanup. No cascade on media.
            storage(
                plan.review
                    .manifest
                    .execute("UPDATE progress SET terminal=1 WHERE slot=1", []),
            )?;
            Ok(())
        })();
        if let Err(e) = run {
            result.stopped = Some((path, e));
        }
        result
    }
}

#[cfg(test)]
mod tests;
