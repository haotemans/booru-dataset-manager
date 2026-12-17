//! Presence checks are maintenance, not part of projecting an annotation.
//! One worker, one page in flight. Drop both channels to cancel on switch.
use bdm_domain::ingest::StoredMedia;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::Duration,
};

type Input = Vec<(usize, PathBuf)>;
type Output = Vec<(usize, PathBuf, bool)>;
const BATCH: usize = 512;

struct Worker {
    send: SyncSender<Input>,
    receive: Receiver<Output>,
}

#[derive(Default)]
pub(super) struct Checks {
    after: Option<usize>,
    changed: BTreeSet<usize>,
    missing: BTreeSet<usize>,
    worker: Option<Worker>,
    busy: bool,
    pub(super) interrupted: bool,
    #[cfg(test)]
    pub(super) dispatched: usize,
}

impl Checks {
    pub(super) fn start(&mut self, stored: &BTreeMap<usize, StoredMedia>) {
        *self = Self::default();
        // Keep immediate feedback on tiny libraries and bound synchronous I/O.
        if stored.len() <= 16 {
            for (&id, media) in stored {
                if !media.path.is_file() {
                    self.missing.insert(id);
                }
            }
            #[cfg(test)]
            {
                self.dispatched += stored.len();
            }
        } else {
            self.after = Some(0);
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.busy || self.after.is_some() || !self.changed.is_empty()
    }

    pub(super) fn count(&self) -> usize {
        self.missing.len()
    }

    pub(super) fn changed(&mut self, id: usize, present: bool) {
        self.missing.remove(&id);
        if !present {
            self.changed.remove(&id);
        } else if self.after.is_none_or(|after| id <= after) {
            // Do not let an offline volume turn this into an unbounded queue.
            if self.changed.len() < 4096 {
                self.changed.insert(id);
            } else {
                self.interrupted = true;
            }
        }
    }

    pub(super) fn poll(
        &mut self,
        ctx: &eframe::egui::Context,
        stored: &BTreeMap<usize, StoredMedia>,
    ) {
        if !self.pending() {
            return;
        }
        if self.update(stored).is_err() {
            self.worker = None;
            self.busy = false;
            self.after = None;
            self.changed.clear();
            self.interrupted = true;
        } else if self.pending() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn update(&mut self, stored: &BTreeMap<usize, StoredMedia>) -> Result<(), ()> {
        if self.busy {
            match self.worker.as_ref().ok_or(())?.receive.try_recv() {
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err(()),
                Ok(items) => {
                    self.busy = false;
                    for (id, path, found) in items {
                        if stored.get(&id).is_some_and(|m| m.path == path) {
                            if found {
                                self.missing.remove(&id);
                            } else {
                                self.missing.insert(id);
                            }
                        }
                    }
                }
            }
        }
        let mut batch = Vec::new();
        while batch.len() < BATCH {
            let Some(id) = self.changed.pop_first() else {
                break;
            };
            if let Some(m) = stored.get(&id) {
                batch.push((id, m.path.clone()));
            }
        }
        if let Some(after) = self.after {
            use std::ops::Bound::{Excluded, Unbounded};
            for (&id, m) in stored
                .range((Excluded(after), Unbounded))
                .take(BATCH - batch.len())
            {
                batch.push((id, m.path.clone()));
                self.after = Some(id);
            }
            if batch.len() < BATCH {
                self.after = None;
            }
        }
        if batch.is_empty() {
            self.worker = None;
            return Ok(());
        }
        if self.worker.is_none() {
            let (send, requests) = mpsc::sync_channel::<Input>(1);
            let (results, receive) = mpsc::sync_channel::<Output>(1);
            std::thread::Builder::new()
                .name("bdm-original-check".into())
                .spawn(move || {
                    while let Ok(batch) = requests.recv() {
                        let reply = batch
                            .into_iter()
                            .map(|(id, path)| {
                                let found = path.is_file();
                                (id, path, found)
                            })
                            .collect();
                        if results.send(reply).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| ())?;
            self.worker = Some(Worker { send, receive });
        }
        #[cfg(test)]
        {
            self.dispatched += batch.len();
        }
        self.worker
            .as_ref()
            .ok_or(())?
            .send
            .try_send(batch)
            .map_err(|_| ())?;
        self.busy = true;
        Ok(())
    }
}
