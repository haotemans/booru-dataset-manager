//! An intentionally small read projection, not a generic tool relay. No TCP
//! listener or key store. The server's roots never come from the request.
use bdm_infrastructure::{
    agent::{AgentService, CatalogObserver},
    catalog::SqliteCatalog,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
mod transport;

type Result<T> = std::result::Result<T, &'static str>;
const REQUEST: usize = 4096;
const HEADER: usize = 64 * 1024;
const JPEG: usize = 8 * 1024 * 1024;
const RESPONSE: usize = HEADER + 1 + JPEG;
const BAD: &str = "Invalid bdm-read-v1 request";
const INVALID: &str = "Unexpected or incomplete bdm-read-v1 response";
const UNAVAILABLE: &str =
    "Read-only catalog unavailable or changed; check server and request status again";
const STALE: &str = "Unavailable, held or changed image; refresh the catalog page first";
const STORE: &str = "Preview requires an unused absolute JPEG output path";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    query: Query,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Query {
    // Empty struct, not unit: serde must reject extra fields here too.
    Status {},
    List {
        catalog: String,
        after_id: i64,
        limit: usize,
    },
    Changes {
        catalog: String,
        after: i64,
        limit: usize,
    },
    Preview {
        catalog: String,
        media_id: i64,
        sha256: String,
        max_edge: u16,
    },
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Request {
    fn read(reader: impl Read) -> Result<Self> {
        let mut body = Vec::new();
        reader
            .take(REQUEST as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| BAD)?;
        if body.len() > REQUEST {
            return Err(BAD);
        }
        let input: Self = serde_json::from_slice(&body).map_err(|_| BAD)?;
        let valid = match &input.query {
            Query::Status {} => true,
            Query::List {
                catalog,
                after_id,
                limit,
            } => sha(catalog) && *after_id >= 0 && (1..=64).contains(limit),
            Query::Changes {
                catalog,
                after,
                limit,
            } => sha(catalog) && *after >= 0 && (1..=256).contains(limit),
            Query::Preview {
                catalog,
                media_id,
                sha256,
                max_edge,
            } => sha(catalog) && *media_id > 0 && sha(sha256) && (256..=1536).contains(max_edge),
        };
        if input.version != 1 || !valid {
            return Err(BAD);
        }
        Ok(input)
    }

    fn bound_to(&self, stamp: &str) -> bool {
        match &self.query {
            Query::Status {} => true,
            Query::List { catalog, .. }
            | Query::Changes { catalog, .. }
            | Query::Preview { catalog, .. } => catalog == stamp,
        }
    }

    fn wire(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|_| BAD)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u8,
    catalog: String,
    request_sha256: String,
    result: Reply,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Status {
        head: i64,
        read_only: bool,
    },
    List {
        images: Vec<Summary>,
        next_after_id: Option<i64>,
    },
    Changes {
        head: i64,
        next_cursor: i64,
        snapshot_required: bool,
        events: Vec<Event>,
    },
    Preview {
        media_id: i64,
        sha256: String,
        display_dimensions: [u32; 2],
        jpeg_sha256: String,
        byte_length: usize,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Summary {
    id: i64,
    sha256: String,
    dimensions: (u32, u32),
    keep: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: i64,
    topic: String,
    entity_id: i64,
    operation: String,
}

impl Header {
    /// Validate at both endpoints before sending, printing or creating a file.
    fn validate(&self, request: &Request, bytes: &[u8]) -> Result<()> {
        if self.version != 1
            || !sha(&self.catalog)
            || !request.bound_to(&self.catalog)
            || self.request_sha256 != digest(&request.wire()?)
            || (!bytes.is_empty() && !matches!(request.query, Query::Preview { .. }))
        {
            return Err(INVALID);
        }
        let ok = match (&request.query, &self.result) {
            (Query::Status {}, Reply::Status { head, read_only }) => *head >= 0 && *read_only,
            (
                Query::List {
                    after_id, limit, ..
                },
                Reply::List {
                    images,
                    next_after_id,
                },
            ) => {
                let mut previous = *after_id;
                images.len() <= *limit
                    && images.iter().all(|item| {
                        let valid = item.id > previous
                            && sha(&item.sha256)
                            && item.dimensions.0.min(item.dimensions.1) > 0;
                        previous = item.id;
                        valid
                    })
                    && match next_after_id {
                        Some(cursor) => *cursor >= previous && *cursor > *after_id,
                        None => true,
                    }
            }
            (
                Query::Changes { after, limit, .. },
                Reply::Changes {
                    head,
                    next_cursor,
                    snapshot_required,
                    events,
                },
            ) => {
                let mut cursor = *after;
                if *snapshot_required {
                    events.is_empty() && *head >= 0 && *next_cursor == *head
                } else {
                    events.len() <= *limit
                        && events.iter().all(|e| {
                            let valid = cursor.checked_add(1) == Some(e.id)
                                && matches!(e.operation.as_str(), "insert" | "update" | "delete")
                                && matches!(
                                    e.topic.as_str(),
                                    "annotation"
                                        | "collection"
                                        | "download"
                                        | "handoff"
                                        | "job"
                                        | "media"
                                        | "membership"
                                        | "quality"
                                        | "review"
                                        | "source"
                                        | "tag_rules"
                                        | "work"
                                );
                            cursor = e.id;
                            valid
                        })
                        && cursor == *next_cursor
                        && cursor <= *head
                        && (cursor == *head || !events.is_empty())
                }
            }
            (
                Query::Preview {
                    media_id,
                    sha256,
                    max_edge,
                    ..
                },
                Reply::Preview {
                    media_id: sent_id,
                    sha256: sent_sha,
                    display_dimensions,
                    jpeg_sha256,
                    byte_length,
                },
            ) => {
                sent_id == media_id
                    && sent_sha == sha256
                    && display_dimensions
                        .iter()
                        .all(|&v| (1..=u32::from(*max_edge)).contains(&v))
                    && bytes.len() == *byte_length
                    && bytes.len() <= JPEG
                    && bytes.starts_with(&[0xff, 0xd8, 0xff])
                    && bytes.ends_with(&[0xff, 0xd9])
                    && *jpeg_sha256 == digest(bytes)
                    && image::ImageReader::with_format(
                        io::Cursor::new(bytes),
                        image::ImageFormat::Jpeg,
                    )
                    .into_dimensions()
                    .is_ok_and(|(width, height)| [width, height] == *display_dimensions)
            }
            _ => false,
        };
        ok.then_some(()).ok_or(INVALID)
    }
}

// Unlike the sequence counter, this opaque cursor namespace changes if a
// different catalog is put under the configured filename. Never disclose roots.
fn stamp(path: &Path, root: &Path) -> Result<String> {
    let (dev, ino, created) = CatalogObserver::file_identity(path).ok_or(UNAVAILABLE)?;
    let born = created
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| UNAVAILABLE)?;
    let mut hash = Sha256::new();
    hash.update(b"bdm-read-v1\0");
    hash.update(dev.to_le_bytes());
    hash.update(ino.to_le_bytes());
    hash.update(born.as_nanos().to_le_bytes());
    hash.update(root.as_os_str().as_encoded_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

fn serve(path: &Path, project: &Path, library: &Path, request: Request) -> Result<()> {
    let library = library.canonicalize().map_err(|_| UNAVAILABLE)?;
    let catalog = stamp(path, &library)?;
    if !request.bound_to(&catalog) || !project.is_dir() || !library.is_dir() {
        return Err(UNAVAILABLE);
    }
    let repo = SqliteCatalog::connect_existing(path, true).map_err(|_| UNAVAILABLE)?;
    let mut image: Arc<[u8]> = Arc::default();
    let result = match &request.query {
        Query::Status {} => Reply::Status {
            head: repo.changes_since(0, 1).map_err(|_| UNAVAILABLE)?.head,
            read_only: true,
        },
        Query::Changes { after, limit, .. } => {
            let page = repo
                .changes_since(*after, *limit)
                .map_err(|_| UNAVAILABLE)?;
            Reply::Changes {
                head: page.head,
                next_cursor: page.next_cursor,
                snapshot_required: page.snapshot_required,
                events: page
                    .events
                    .into_iter()
                    .map(|e| Event {
                        id: e.id,
                        topic: e.topic,
                        operation: e.operation,
                        entity_id: e.entity_id,
                    })
                    .collect(),
            }
        }
        Query::List {
            after_id, limit, ..
        } => {
            let mut rows = repo
                .media_page(None, *after_id, *limit + 1)
                .map_err(|_| UNAVAILABLE)?;
            // Advance over missing or outside-root rows even on an empty page.
            let next_after_id = (rows.len() > *limit).then(|| rows[*limit - 1].id);
            rows.truncate(*limit);
            let images = rows
                .into_iter()
                .filter(|item| {
                    item.path
                        .canonicalize()
                        .is_ok_and(|p| p.starts_with(&library) && p.is_file())
                })
                .map(|item| Summary {
                    id: item.id,
                    dimensions: item.dimensions(),
                    sha256: item.sha256,
                    keep: item.keep,
                })
                .collect();
            Reply::List {
                images,
                next_after_id,
            }
        }
        Query::Preview {
            media_id,
            sha256,
            max_edge,
            ..
        } => {
            let visible = || -> Result<()> {
                // media_page hides quarantined media; never use unrestricted
                // direct-ID lookup alone. Recheck after potentially slow decode.
                repo.media_page(None, media_id - 1, 1)
                    .map_err(|_| STALE)?
                    .first()
                    .is_some_and(|m| m.id == *media_id && &m.sha256 == sha256)
                    .then_some(())
                    .ok_or(STALE)
            };
            visible()?;
            let service = AgentService::open_for_command_line(path, project, &library, false)
                .map_err(|_| UNAVAILABLE)?;
            let view = service.execute("view", json!({
                "media_id": media_id, "original": false, "preview":{"format":"jpeg","max_edge":max_edge}
            }));
            if view.is_error
                || view.metadata["sha256"] != *sha256
                || view.metadata["agent_review"]["decision"] == "recycled"
            {
                return Err(STALE);
            }
            let payload = view.image.ok_or(STALE)?;
            if payload.mime_type != "image/jpeg" {
                return Err(STALE);
            }
            visible()?;
            image = payload.bytes;
            Reply::Preview {
                media_id: *media_id,
                sha256: sha256.clone(),
                display_dimensions: serde_json::from_value(
                    view.metadata["display_dimensions"].clone(),
                )
                .map_err(|_| INVALID)?,
                jpeg_sha256: digest(&image),
                byte_length: image.len(),
            }
        }
    };
    if stamp(path, &library)? != catalog {
        return Err(UNAVAILABLE);
    }
    let response = Header {
        version: 1,
        catalog,
        request_sha256: digest(&request.wire()?),
        result,
    };
    response.validate(&request, &image)?;
    let header = serde_json::to_vec(&response).map_err(|_| INVALID)?;
    if header.len() > HEADER {
        return Err(INVALID);
    }
    let mut out = io::stdout().lock();
    out.write_all(&header)
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.write_all(&image))
        .and_then(|_| out.flush())
        .map_err(|_| INVALID)
}

fn consume(request: Request, frame: Vec<u8>, output: Option<PathBuf>) -> Result<()> {
    let split = frame
        .iter()
        .take(HEADER + 1)
        .position(|b| *b == b'\n')
        .ok_or(INVALID)?;
    let header: Header = serde_json::from_slice(&frame[..split]).map_err(|_| INVALID)?;
    let image = &frame[split + 1..];
    header.validate(&request, image)?;
    if let Some(file) = output {
        let mut out =
            tempfile::NamedTempFile::new_in(file.parent().ok_or(STORE)?).map_err(|_| STORE)?;
        out.write_all(image)
            .and_then(|_| out.as_file().sync_all())
            .map_err(|_| STORE)?;
        out.persist_noclobber(file).map_err(|_| STORE)?;
    }
    println!("{}", serde_json::to_string(&header).map_err(|_| INVALID)?);
    Ok(())
}

pub(super) fn run(operation: &str, mut args: impl Iterator<Item = String>) -> Result<()> {
    let server = operation == "remote-read-serve";
    let mut options = BTreeMap::new();
    let mut pipe = false;
    while let Some(key) = args.next() {
        if !server && key == "--reply-stdin" && !pipe {
            pipe = true;
            continue;
        }
        let allowed = if server {
            matches!(
                key.as_str(),
                "--catalog" | "--project-root" | "--library-root"
            )
        } else {
            matches!(key.as_str(), "--host" | "--input" | "--output")
        };
        if !allowed || options.insert(key, args.next().ok_or(BAD)?).is_some() {
            return Err(BAD);
        }
    }
    let path = |key: &str| -> Result<PathBuf> {
        let value = PathBuf::from(options.get(key).ok_or(BAD)?);
        value.is_absolute().then_some(value).ok_or(BAD)
    };
    if server {
        return serve(
            &path("--catalog")?,
            &path("--project-root")?,
            &path("--library-root")?,
            Request::read(io::stdin().lock())?,
        );
    }
    let host = options.get("--host");
    if host.is_some() == pipe {
        return Err(BAD);
    }
    let request = match options.get("--input").ok_or(BAD)?.as_str() {
        "-" if !pipe => Request::read(io::stdin().lock())?,
        "-" => return Err(BAD),
        file => Request::read(fs::File::open(file).map_err(|_| BAD)?)?,
    };
    let output = options
        .get("--output")
        .map(|_| path("--output"))
        .transpose()?;
    if matches!(request.query, Query::Preview { .. }) != output.is_some()
        || output.as_ref().is_some_and(|p| {
            p.symlink_metadata().is_ok()
                || !p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                })
        })
    {
        return Err(STORE);
    }
    let frame = if let Some(alias) = host {
        transport::exchange(alias, request.wire()?)?
    } else {
        transport::read_frame(io::stdin().lock())?
    };
    consume(request, frame, output)
}
