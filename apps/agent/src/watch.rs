//! JSONL tail of a single local catalog. Keep no unbounded channel or write
//! transaction: the synchronous output consumed by this client is the queue.
use bdm_infrastructure::agent::{contract::ErrorKind, AgentService, CatalogObserver};
use serde_json::Value;
use std::{
    error::Error,
    io::{self, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Emit one page on connection (even when empty), drain the backlog, then gate
/// reads on the *same connection's* data_version. Periodic empty pages let a
/// consumer distinguish idle from disconnected, and let closed pipes terminate.
pub(super) fn run(
    catalog: &Path,
    service: &AgentService,
    mut input: Value,
) -> Result<bool, Box<dyn Error>> {
    let observer = CatalogObserver::open(catalog)?;
    let mut output = io::stdout().lock();
    let mut last_revision = None;
    let mut last_emit = Instant::now();
    let mut busy_since: Option<Instant> = None;
    loop {
        let revision = match observer.revision() {
            Ok(revision) => revision,
            Err(error) if ErrorKind::classify(&error) == ErrorKind::DatabaseBusy => {
                // SQLite's short observer timeout protects the desktop polling
                // loop. A CLI subscription should survive ordinary writer
                // contention without emitting an error as its next page.
                if busy_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(3) {
                    return Err(error.into());
                }
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        busy_since = None;
        let keepalive = last_emit.elapsed() >= Duration::from_secs(30);
        if last_revision == Some(revision) && !keepalive {
            thread::sleep(Duration::from_millis(500));
            continue;
        }
        // Read revision *before* getting the page. A commit crossing these
        // reads is either included or causes another refresh at the next poll.
        let response = service.execute("changes", input.clone());
        let page = response.metadata;
        let reset = page["snapshot_required"] == true;
        let empty = page["events"].as_array().is_some_and(Vec::is_empty);
        if response.is_error || reset || last_revision.is_none() || !empty || keepalive {
            // The read transaction ended inside execute(), before any blocking
            // write. Slow consumers catch up by ID, or receive an explicit gap.
            if let Err(e) = writeln!(output, "{page}").and_then(|()| output.flush()) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    return Ok(true);
                }
                return Err(e.into());
            }
            if response.is_error || reset {
                return Ok(false);
            }
            last_emit = Instant::now();
        }
        input["after"] = page["next_cursor"].clone();
        if page["next_cursor"] == page["head"] {
            last_revision = Some(revision);
            thread::sleep(Duration::from_millis(500));
        } else {
            // More pages available now. Do not wait for another writer.
            last_revision = None;
        }
    }
}
