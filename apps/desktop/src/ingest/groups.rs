//! Only jobs created by one multi-selection share a submission ID.
//! The display group never changes job identity, FIFO order or worker counts.
use super::*;

#[derive(Default)]
pub(super) struct State {
    pub(super) waiting: bool,
    confirm: Option<Vec<i64>>,
    expanded: BTreeSet<i64>,
}

fn resumable(job: &IngestJob) -> bool {
    job.batch_paused && job.state == "paused"
}

impl BdmApp {
    fn cancel_downloads(&mut self, ui: &mut egui::Ui, ids: &[i64], label: &str) {
        let live = !self.demo && !self.is_capture();
        let pending = self.ingest.groups.confirm.as_deref() == Some(ids);
        if !pending {
            if ui
                .add_enabled(live, egui::Button::new(label).small())
                .clicked()
            {
                self.ingest.groups.confirm = Some(ids.to_vec());
            }
            return;
        }
        ui.colored_label(
            AMBER,
            format!("停止 {} 个下载？已入库的图片会保留。", ids.len()),
        );
        if ui.small_button("返回").clicked() {
            self.ingest.groups.confirm = None;
        }
        if ui
            .add_enabled(live, egui::Button::new("确认取消").small())
            .clicked()
        {
            self.ingest.groups.confirm = None;
            for &id in ids {
                if let Err(error) = self.stop_download(id, false) {
                    self.ingest.error = Some(error);
                }
            }
        }
    }

    pub(crate) fn cancel_batch_button(&mut self, ui: &mut egui::Ui) {
        if !self.ingest_active() {
            self.ingest.groups.confirm = None;
            return;
        }
        let ids: Vec<_> = self
            .ingest
            .downloads
            .iter()
            .filter(|(_, w)| !w.cancel.load(Ordering::Acquire))
            .map(|(&id, _)| id)
            .chain(self.ingest.waiting.iter().map(|job| job.id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            ui.add_enabled(false, egui::Button::new("取消中").small());
        } else {
            let label = if ids.len() > 1 {
                "取消全部下载"
            } else {
                "取消本批"
            };
            self.cancel_downloads(ui, &ids, label);
        }
    }

    pub(super) fn download_groups(&mut self, ui: &mut egui::Ui, jobs: Vec<IngestJob>) {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for job in jobs {
            groups
                .entry(job.submission.unwrap_or(job.id))
                .or_default()
                .push(job);
        }
        let catalog = self.catalog.path.as_deref().and_then(|path| {
            bdm_infrastructure::catalog::SqliteCatalog::connect_existing(path, true).ok()
        });
        for (index, (key, members)) in groups.into_iter().rev().enumerate() {
            if index > 0 {
                ui.separator();
                ui.add_space(6.0);
            }
            let grouped = members[0].submission.is_some();
            if grouped && !self.download_group_header(ui, key) {
                continue;
            }
            for job in members.into_iter().rev() {
                let managed = catalog.as_ref().is_some_and(|repo| {
                    bdm_infrastructure::agent::jobs::managed_download(repo, job.id)
                });
                ui.push_id(job.id, |ui| self.download_task_row(ui, job, managed));
            }
        }
    }

    fn download_group_header(&mut self, ui: &mut egui::Ui, key: i64) -> bool {
        let members: Vec<_> = self
            .ingest
            .jobs
            .iter()
            .filter(|j| j.submission == Some(key))
            .collect();
        let total = members.len();
        let done = members.iter().filter(|j| j.state == "completed").count();
        let imported: u64 = members.iter().map(|j| j.progress.imported).sum();
        let active: Vec<_> = members
            .iter()
            .filter(|j| self.download_owned(j.id))
            .map(|j| j.id)
            .collect();
        let paused: Vec<_> = members
            .iter()
            .filter(|j| resumable(j) && !self.download_owned(j.id))
            .map(|j| j.id)
            .collect();
        let search = !self.surface.task_query.trim().is_empty();
        let open = self.ingest.groups.expanded.contains(&key) || search;
        let arrow = if open { "−" } else { "›" };
        let first = &members[0].tag;
        let title = format!("{arrow}  {first} 等 {total} 项下载");
        let live = !self.demo && !self.is_capture();
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(open, title).clicked() && !search {
                if open {
                    self.ingest.groups.expanded.remove(&key);
                } else {
                    self.ingest.groups.expanded.insert(key);
                }
            }
            ui.colored_label(MUTED, format!("{done} / {total} · 入库 {imported}"));
            if done > 0 && done < total {
                ui.add(
                    egui::ProgressBar::new(done as f32 / total as f32)
                        .desired_width(96.0)
                        .desired_height(5.0)
                        .fill(ACCENT),
                );
            }
            if !active.is_empty() {
                if ui
                    .add_enabled(live, egui::Button::new("暂停整批"))
                    .clicked()
                {
                    for &id in &active {
                        if let Err(error) = self.stop_download_for(id, true, true) {
                            self.ingest.error = Some(error);
                        }
                    }
                }
                self.cancel_downloads(ui, &active, "取消整批");
            } else if !paused.is_empty()
                && ui
                    .add_enabled(live, egui::Button::new("继续整批"))
                    .on_hover_text("仅继续上次随整批暂停的下载")
                    .clicked()
            {
                for id in paused {
                    if let Err(error) = self.start_ingest(ui.ctx(), Some(id)) {
                        self.ingest.error = Some(error);
                    }
                }
            }
        });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_domain::catalog::{CollectionKind, SourceTag};
    use bdm_infrastructure::catalog::SqliteCatalog;
    use bdm_ports::{CollectionRepository, IngestRepository};

    #[test]
    fn batch_resume_keeps_individually_paused_members_paused_after_reopen() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("queue.sqlite3");
        let mut db = SqliteCatalog::open(&path).unwrap();
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.catalog.path = Some(path.clone());
        for id in 1..=3 {
            let artist = db
                .add(
                    CollectionKind::Artist,
                    &SourceTag {
                        provider: bdm_domain::sources::SourceProvider::Danbooru,
                        id,
                        name: format!("artist_{id}"),
                        category: 1,
                        post_count: 12,
                    },
                )
                .unwrap()
                .record;
            let mut j = db
                .new_job(artist.id, artist.name, home.path().join("media"), 800)
                .unwrap();
            j.submission = Some(1);
            j.state = "queued".into();
            db.save_job(&j).unwrap();
            app.ingest.waiting.push_back(j);
        }
        app.stop_download(1, true).unwrap();
        for id in [1, 2, 3] {
            app.stop_download_for(id, true, true).unwrap();
        }
        drop(app);
        drop(db);
        let db = SqliteCatalog::open(&path).unwrap();
        let jobs = db.list_jobs().unwrap();
        assert!(jobs
            .iter()
            .all(|j| j.submission == Some(1) && j.state == "paused"));
        let resume: BTreeSet<_> = jobs.iter().filter(|j| resumable(j)).map(|j| j.id).collect();
        assert_eq!(resume, BTreeSet::from([2, 3]));
    }
}
