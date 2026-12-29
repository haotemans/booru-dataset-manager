use super::*;
use bdm_ports::IngestRepository;
use std::path::Path;

fn recover(intent: Intent, state: &str) -> Option<&'static str> {
    if matches!(
        state,
        "completed"
            | "failed"
            | "deferred"
            | "needs_model"
            | "awaiting_approval"
            | "recovery_required"
    ) {
        return None;
    }
    match intent {
        Intent::Pause => Some("paused"),
        Intent::Cancel => Some("cancelled"),
        _ if !matches!(state, "interrupted" | "running" | "queued") => None,
        Intent::Confirm => Some("awaiting_approval"),
        Intent::Run => Some("queued"),
    }
}

fn next_slot(
    waiting: &VecDeque<IngestJob>,
    active: &BTreeMap<i64, Download>,
    limit: usize,
) -> Option<usize> {
    if active.len() >= limit {
        return None;
    }
    waiting
        .iter()
        .position(|job| active.values().all(|d| d.collection != job.collection_id))
}

impl BdmApp {
    pub(crate) fn queue_journal(&mut self) -> Result<&DesktopQueue, String> {
        self.check_catalog_identity()?;
        if self.schedule.is_none() {
            let path = self.catalog.path.as_deref().ok_or("未打开图库。")?;
            self.schedule = Some(DesktopQueue::open(path)?);
        }
        self.schedule
            .as_ref()
            .ok_or_else(|| "队列尚未就绪。".into())
    }

    pub(crate) fn restore_queue(&mut self) -> Result<(), String> {
        if self.demo
            || self.is_capture()
            || !self
                .catalog
                .path
                .as_deref()
                .is_some_and(DesktopQueue::exists)
        {
            return Ok(());
        }
        let tickets = self.queue_journal()?.list()?;
        if tickets.is_empty() {
            return Ok(());
        }
        let mut db = self.workflow_repo()?;
        let mut downloads = db.list_jobs().map_err(|e| e.to_string())?;
        let mut workflows = db.list_workflows().map_err(|e| e.to_string())?;
        for t in tickets {
            // Positive IDs address SQLite workflow rows. Negative IDs identify
            // a local artist timeline by its collection, never an Agent job.
            if !t.download && t.id < 0 {
                let id = t.id.unsigned_abs() as usize;
                if matches!(t.intent, Intent::Run | Intent::Pause)
                    && self.library.artists.iter().any(|c| c.id == id)
                {
                    self.timelines.restore(id, t.intent == Intent::Pause);
                    continue;
                }
            }
            if t.download {
                if let Some(j) = downloads.iter_mut().find(|j| j.id == t.id && !j.dismissed) {
                    if !bdm_infrastructure::agent::jobs::managed_download(&db, j.id) {
                        if let Some(state) = recover(t.intent, &j.state) {
                            j.state = state.into();
                            j.error = None;
                            db.save_job(j).map_err(|e| e.to_string())?;
                            self.record_download(j.clone());
                            if state == "queued" {
                                if !self.download_owned(j.id) {
                                    self.ingest.waiting.push_back(j.clone());
                                }
                                continue;
                            }
                        }
                    }
                }
            } else if let Some(j) = workflows.iter_mut().find(|j| j.id == t.id && !j.dismissed) {
                if let Some(state) = recover(t.intent, &j.state) {
                    j.state = state.into();
                    j.error = None;
                    db.save_workflow(j).map_err(|e| e.to_string())?;
                    self.record_workflow(j.clone());
                    if state == "queued" {
                        self.restore_processing(j.id);
                        continue;
                    }
                }
            }
            self.queue_journal()?.finish(t.download, t.id)?;
        }
        Ok(())
    }

    pub(super) fn record_download(&mut self, job: IngestJob) {
        if let Some(old) = self.ingest.jobs.iter_mut().find(|j| j.id == job.id) {
            *old = job;
        } else {
            self.ingest.jobs.push(job);
        }
    }

    pub(super) fn download_owned(&self, id: i64) -> bool {
        self.ingest.downloads.contains_key(&id) || self.ingest.waiting.iter().any(|j| j.id == id)
    }

    pub(super) fn has_download(
        &self,
        collection: i64,
        min: u32,
        master: bool,
        root: &Path,
        provider: bdm_domain::sources::SourceProvider,
    ) -> bool {
        use bdm_domain::sources::{DownloadSource, SourceProvider};
        let source = if provider == SourceProvider::Pixiv {
            DownloadSource::Pixiv
        } else {
            self.prefs.download_source
        };
        self.ingest
            .waiting
            .iter()
            .chain(
                self.ingest
                    .downloads
                    .values()
                    .filter_map(|j| j.original.as_ref()),
            )
            .any(|j| {
                j.collection_id == collection
                    && j.minimum_short_side == min
                    && j.root == root
                    && j.training_master_only == master
                    && j.source_mode == source
                    && (master || j.flatten_transparency == self.prefs.flatten_transparency)
            })
    }

    pub(super) fn pump_downloads(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() || self.ingest.waiting.is_empty() {
            return;
        }
        if self.workflow_blocks_ingest() || self.image_editor.active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        while let Some(position) = next_slot(
            &self.ingest.waiting,
            &self.ingest.downloads,
            self.prefs.task_slots[0],
        ) {
            let mut j = self.ingest.waiting.remove(position).unwrap();
            match self
                .check_catalog_identity()
                .and_then(|_| self.spawn_download(ctx, j.clone()))
            {
                Ok(w) => {
                    self.ingest.downloads.insert(j.id, w);
                    j.state = "running".into();
                }
                Err(e) => {
                    j.state = "failed".into();
                    j.error = Some(e.clone());
                    self.ingest.error = Some(e);
                    if let Ok(mut repo) = self.workflow_repo() {
                        let _ = repo.save_job(&j);
                    }
                    if let Some(schedule) = &self.schedule {
                        let _ = schedule.finish(true, j.id);
                    }
                }
            }
            self.record_download(j);
        }
    }

    pub(super) fn stop_download(&mut self, id: i64, pause: bool) -> Result<(), String> {
        self.stop_download_for(id, pause, false)
    }

    pub(super) fn stop_download_for(
        &mut self,
        id: i64,
        pause: bool,
        batch: bool,
    ) -> Result<(), String> {
        if !self.download_owned(id) {
            return Ok(());
        }
        if self
            .ingest
            .downloads
            .get(&id)
            .is_some_and(|worker| worker.cancel.load(Ordering::Acquire))
        {
            return Ok(());
        }
        if id > 0 {
            self.queue_journal()?.put(
                true,
                id,
                if pause { Intent::Pause } else { Intent::Cancel },
            )?;
        }
        if let Some(worker) = self.ingest.downloads.get(&id) {
            worker.batch_pause.store(batch && pause, Ordering::Release);
            worker.pause.store(pause, Ordering::Release);
            worker.cancel.store(true, Ordering::Release);
        } else if let Some(i) = self.ingest.waiting.iter().position(|j| j.id == id) {
            let mut job = self.ingest.waiting.remove(i).unwrap();
            job.batch_paused = batch && pause;
            job.state = if pause { "paused" } else { "cancelled" }.into();
            self.record_download(job.clone());
            self.workflow_repo()?
                .save_job(&job)
                .map_err(|e| e.to_string())?;
            self.queue_journal()?.finish(true, id)?;
        }
        Ok(())
    }

    pub(crate) fn queue_position(&self) -> Option<usize> {
        let id = self.context?;
        self.ingest
            .waiting
            .iter()
            .position(|w| w.collection_id == id as i64)
            .map(|i| i + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_slots_queue_restarts_and_respects_pause() {
        use bdm_domain::catalog::{CollectionKind, SourceTag};
        use bdm_infrastructure::catalog::SqliteCatalog;
        use bdm_ports::CollectionRepository;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("queue.sqlite3");
        let mut db = SqliteCatalog::open(&path).unwrap();
        let mut records = Vec::new();
        {
            let q = DesktopQueue::open(&path).unwrap();
            for id in 1..=5 {
                let artist = db
                    .add(
                        CollectionKind::Artist,
                        &SourceTag {
                            provider: bdm_domain::sources::SourceProvider::Danbooru,
                            id,
                            name: format!("creator_{id}"),
                            category: 1,
                            post_count: 10,
                        },
                    )
                    .unwrap()
                    .record;
                let mut job = db
                    .new_job(artist.id, artist.name, home.path().join("media"), 800)
                    .unwrap();
                job.state = if id <= 2 { "running" } else { "queued" }.into();
                job.before_id = Some(321);
                db.save_job(&job).unwrap();
                q.put(true, job.id, Intent::Run).unwrap();
                records.push(job);
            }
            q.put(true, records[2].id, Intent::Pause).unwrap();
        }
        for _ in 0..2 {
            db.recover_imports().unwrap();
            let mut app = BdmApp::from_preferences(Default::default(), false, None);
            app.catalog.path = Some(path.clone());
            app.restore_queue().unwrap();
            let waiting = &mut app.ingest.waiting;
            assert_eq!(
                waiting.iter().map(|j| j.id).collect::<Vec<_>>(),
                [1, 2, 4, 5]
            );
            assert_eq!(waiting.front().unwrap().before_id, Some(321));
            let active = &mut app.ingest.downloads;
            for _ in 0..2 {
                let i = next_slot(waiting, active, 2).unwrap();
                let j = waiting.remove(i).unwrap();
                active.insert(
                    j.id,
                    Download {
                        collection: j.collection_id,
                        cancel: Default::default(),
                        pause: Default::default(),
                        batch_pause: Default::default(),
                        receiver: mpsc::channel().1,
                        original: Some(j),
                    },
                );
            }
            assert!(next_slot(waiting, active, 2).is_none());
            active.remove(&1);
            assert_eq!(waiting[next_slot(waiting, active, 2).unwrap()].id, 4);
            assert!(app.has_download(
                2,
                800,
                false,
                &home.path().join("media"),
                bdm_domain::sources::SourceProvider::Danbooru
            ));
            assert!(!app.has_download(
                3,
                800,
                false,
                &home.path().join("media"),
                bdm_domain::sources::SourceProvider::Danbooru
            ));
            assert_eq!(
                db.list_jobs()
                    .unwrap()
                    .iter()
                    .find(|j| j.id == 3)
                    .unwrap()
                    .state,
                "paused"
            );
        }
    }

    #[test]
    fn paused_or_finished_work_never_restarts() {
        for s in [
            "paused",
            "failed",
            "completed",
            "cancelled",
            "awaiting_approval",
            "deferred",
            "needs_model",
        ] {
            assert_eq!(recover(Intent::Run, s), None);
        }
        assert_eq!(recover(Intent::Pause, "interrupted"), Some("paused"));
        assert_eq!(recover(Intent::Pause, "cancelled"), Some("paused"));
        assert_eq!(recover(Intent::Run, "interrupted"), Some("queued"));
        assert_eq!(
            recover(Intent::Confirm, "running"),
            Some("awaiting_approval")
        );
    }
}
