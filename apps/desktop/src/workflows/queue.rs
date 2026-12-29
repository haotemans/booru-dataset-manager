//! Independent queues for processing jobs. Upload approval never leaves memory.
use super::*;
use bdm_infrastructure::{
    ai::AiProfile,
    catalog::{desktop_queue::Intent, SqliteCatalog},
};
use std::collections::VecDeque;

fn lane(kind: &str) -> usize {
    match kind {
        "optimize" => 1,
        "export" => 3,
        _ => 2,
    }
}

#[derive(Clone)]
struct Scope {
    lane: usize,
    ids: BTreeSet<i64>,
    profile: String,
    destination: PathBuf,
    mode: String,
}

impl Scope {
    fn of(j: &WorkflowJob) -> Self {
        Self {
            lane: lane(&j.kind),
            ids: j.ids.iter().copied().collect(),
            profile: j.profile_id.clone(),
            destination: PathBuf::from(&j.destination),
            mode: j.mode.clone(),
        }
    }
    fn conflicts(&self, other: &Scope) -> bool {
        if self.lane == 3 && other.lane == 3 {
            return self.destination == other.destination
                || (cfg!(windows)
                    && self
                        .destination
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&other.destination.to_string_lossy()));
        }
        (self.lane == other.lane || self.lane + other.lane == 4)
            && !self.ids.is_disjoint(&other.ids)
    }
}

struct Waiting {
    job: WorkflowJob,
    scope: Scope,
    profile: Option<AiProfile>,
    model: PathBuf,
}
struct Running {
    scope: Scope,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Event>,
    requests: u32,
    auto: bool,
}

#[derive(Default)]
pub(super) struct Processing {
    waiting: VecDeque<Waiting>,
    running: BTreeMap<i64, Running>,
    restart: VecDeque<i64>,
}

impl Processing {
    pub(super) fn busy(&self) -> bool {
        !self.running.is_empty() || !self.waiting.is_empty() || !self.restart.is_empty()
    }
    pub(super) fn owns(&self, id: i64) -> bool {
        self.running.contains_key(&id)
            || self.waiting.iter().any(|p| p.job.id == id)
            || self.restart.contains(&id)
    }
    pub(super) fn dedup_pending(&self) -> bool {
        self.running.values().any(|x| x.scope.lane == 2)
            || self.waiting.iter().any(|x| x.scope.lane == 2)
    }
    pub(super) fn duplicate(&self, job: &WorkflowJob) -> bool {
        let other = Scope::of(job);
        self.running
            .values()
            .map(|p| &p.scope)
            .chain(self.waiting.iter().map(|p| &p.scope))
            .any(|s| {
                s.lane == other.lane
                    && s.ids == other.ids
                    && s.destination == other.destination
                    && s.profile == other.profile
                    && s.mode == other.mode
            })
    }
    pub(super) fn stop_all(&mut self) {
        for proc in self.running.values() {
            proc.cancel.store(true, Ordering::Release);
        }
        self.waiting.clear();
        self.restart.clear();
    }
    fn available(&self, item: &Waiting, limits: [usize; 4]) -> Option<u32> {
        let scope = &item.scope;
        let slots = limits[scope.lane].max(1);
        if self
            .running
            .values()
            .filter(|r| r.scope.lane == scope.lane)
            .count()
            >= slots
            || self.running.values().any(|r| r.scope.conflicts(scope))
        {
            return None;
        }
        if let Some(profile) = &item.profile {
            let assigned: u32 = self
                .running
                .values()
                .filter(|r| r.scope.lane == 1 && r.scope.profile == profile.id)
                .map(|r| r.requests)
                .sum();
            let cap = profile.max_concurrency.max(1);
            let free = cap.saturating_sub(assigned);
            return (free > 0).then_some(free.min(cap.div_ceil(slots as u32)));
        }
        Some(0)
    }
}

impl BdmApp {
    pub(crate) fn record_workflow(&mut self, job: WorkflowJob) {
        if let Some(old) = self.workflows.jobs.iter_mut().find(|j| j.id == job.id) {
            *old = job
        } else {
            self.workflows.jobs.push(job);
        }
    }

    pub(crate) fn restore_processing(&mut self, id: i64) {
        if !self.workflows.processing.owns(id) {
            self.workflows.processing.restart.push_back(id);
        }
    }

    pub(super) fn queue_processing(
        &mut self,
        ctx: &egui::Context,
        repo: &mut SqliteCatalog,
        job: WorkflowJob,
        profile: Option<AiProfile>,
    ) -> Result<(), String> {
        let intent = if profile.as_ref().is_some_and(|p| p.settings.send_images) {
            Intent::Confirm
        } else {
            Intent::Run
        };
        self.queue_journal()?.put(false, job.id, intent)?;
        repo.save_workflow(&job).map_err(|e| e.to_string())?;
        if job.kind == "dedup-auto" {
            self.workflows.auto_analysis_enabled = true;
        }
        let scope = Scope::of(&job);
        let model = self.model_directory();
        self.record_workflow(job.clone());
        self.workflows.processing.waiting.push_back(Waiting {
            scope,
            job,
            profile,
            model,
        });
        self.workflows.error = None;
        self.pump_processing(ctx);
        Ok(())
    }

    pub(super) fn pause_one(&mut self, id: i64) -> Result<(), String> {
        self.queue_journal()?.put(false, id, Intent::Pause)?;
        if let Some(active) = self.workflows.processing.running.get(&id) {
            active.cancel.store(true, Ordering::Release);
            return Ok(());
        }
        self.workflows.processing.waiting.retain(|p| p.job.id != id);
        self.workflows.processing.restart.retain(|n| *n != id);
        if let Some(mut job) = self.workflows.jobs.iter().find(|j| j.id == id).cloned() {
            job.state = "paused".into();
            self.workflow_repo()?
                .save_workflow(&job)
                .map_err(|e| e.to_string())?;
            self.record_workflow(job);
        }
        self.queue_journal()?.finish(false, id)
    }
    fn pump_processing(&mut self, ctx: &egui::Context) {
        if self.demo
            || self.is_capture()
            || self.image_editor.active()
            || self.similarity_review.is_saving()
        {
            return;
        }
        let limits = self.prefs.task_slots;
        while let Some((index, requests)) = self
            .workflows
            .processing
            .waiting
            .iter()
            .enumerate()
            .find_map(|(i, w)| {
                let q = &self.workflows.processing;
                if w.scope.lane == 2 && self.workflows.active_kind.as_deref() == Some("model") {
                    return None;
                }
                q.available(w, limits).map(|n| (i, n))
            })
        {
            let item = self.workflows.processing.waiting.remove(index).unwrap();
            let mut job = item.job.clone();
            let started = self
                .check_catalog_identity()
                .and_then(|_| self.workflow_repo())
                .and_then(|repo| spawn(ctx, repo, item, requests));
            match started {
                Ok(worker) => {
                    self.workflows.processing.running.insert(job.id, worker);
                    job.state = "running".into();
                }
                Err(e) => {
                    job.state = "failed".into();
                    job.error = Some(e.clone());
                    self.workflows.error = Some(e);
                    if let Ok(mut repo) = self.workflow_repo() {
                        let _ = repo.save_workflow(&job);
                    }
                    if let Some(q) = &self.schedule {
                        let _ = q.finish(false, job.id);
                    }
                }
            }
            self.record_workflow(job);
        }
        if self.workflows.processing.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    pub(super) fn poll_processing(&mut self, ctx: &egui::Context) {
        if !self.workflows.processing.busy() {
            return;
        }
        while let Some(id) = self.workflows.processing.restart.pop_front() {
            let Some(mut job) = self.workflows.jobs.iter().find(|j| j.id == id).cloned() else {
                continue;
            };
            let upload = job.kind == "optimize"
                && self
                    .prefs
                    .profiles
                    .iter()
                    .any(|p| p.id == job.profile_id && p.request.send_images);
            let result = if upload {
                Err("配置要求重新确认图片发送范围。".into())
            } else {
                self.start_workflow(ctx, &job.kind, Vec::new(), Some(id))
            };
            if let Err(error) = result {
                job.state = if upload {
                    "awaiting_approval"
                } else {
                    "failed"
                }
                .into();
                job.error = Some(error.clone());
                self.workflows.error = Some(error);
                if let Ok(mut db) = self.workflow_repo() {
                    let _ = db.save_workflow(&job);
                }
                if let Some(q) = &self.schedule {
                    let _ = q.finish(false, id);
                }
                self.record_workflow(job);
            }
        }
        let mut updates = Vec::new();
        let mut finished = Vec::new();
        for (&id, worker) in &self.workflows.processing.running {
            let mut last = None;
            loop {
                match worker.rx.try_recv() {
                    Ok(Event::Job(job)) => last = Some(*job),
                    Ok(Event::Finished(result)) => {
                        finished.push((id, result));
                        break;
                    }
                    Ok(Event::Rules(_)) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished.push((id, Err("处理线程意外退出，进度已保留。".into())));
                        break;
                    }
                }
            }
            if let Some(job) = last {
                updates.push(job);
            }
        }
        let done = !finished.is_empty();
        let changed = done || !updates.is_empty();
        for j in updates {
            if j.state == "completed" && !j.export_summary.is_empty() {
                self.notify(ctx, &j.export_summary);
            }
            self.record_workflow(j);
        }
        let mut dedup = false;
        for (id, result) in finished {
            let worker = self.workflows.processing.running.remove(&id).unwrap();
            dedup |= worker.scope.lane == 2;
            let stopped = worker.cancel.load(Ordering::Acquire)
                || result.is_err()
                || self.workflows.jobs.iter().any(|j| {
                    j.id == id
                        && matches!(
                            j.state.as_str(),
                            "paused" | "failed" | "needs_model" | "interrupted"
                        )
                });
            if worker.auto {
                self.workflows.auto_analysis_enabled &= !stopped;
                self.workflows.auto_analysis_waiting = self.workflows.auto_analysis_enabled;
            }
            if let Err(error) = result {
                self.workflows.error = Some(error.clone());
                if let Some(mut j) = self
                    .workflows
                    .jobs
                    .iter()
                    .find(|j| j.id == id && matches!(j.state.as_str(), "running" | "queued"))
                    .cloned()
                {
                    j.state = "failed".into();
                    j.error = Some(error);
                    if let Ok(mut repo) = self.workflow_repo() {
                        let _ = repo.save_workflow(&j);
                    }
                    self.record_workflow(j);
                }
            }
            if let Some(q) = &self.schedule {
                if let Err(e) = q.finish(false, id) {
                    self.workflows.error = Some(e);
                }
            }
        }
        if changed {
            if let Err(error) = self.sync_catalog(ctx) {
                self.workflows.error = Some(error);
            }
        }
        if done {
            self.ingest.dashboard.invalidate();
        }
        self.pump_processing(ctx);
        if done && self.workflows.auto_analysis_waiting {
            self.start_background_analysis(ctx);
        }
        if dedup && matches!(self.dialog,Some(crate::app::Dialog::Action(ref name)) if name=="去重")
        {
            if let Some(pair) = self.similarity_candidates().first().cloned() {
                self.open_scoped_pair_review(&pair);
            } else if self.workflows.error.is_none() && !self.workflows.processing.dedup_pending() {
                self.dialog = None;
            }
        }
    }
}

fn spawn(
    ctx: &egui::Context,
    mut repo: SqliteCatalog,
    item: Waiting,
    requests: u32,
) -> Result<Running, String> {
    let Waiting {
        mut job,
        scope,
        profile,
        model,
    } = item;
    let auto = job.kind == "dedup-auto";
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = cancel.clone();
    let (sender, rx) = mpsc::channel();
    let repaint = ctx.clone();
    std::thread::Builder::new()
        .name("dataset-workflow".into())
        .spawn(move || {
            let report = |j: &WorkflowJob| {
                let _ = sender.send(Event::Job(Box::new(j.clone())));
                repaint.request_repaint();
            };
            let result = if job.kind.starts_with("dedup") {
                bdm_infrastructure::visual::run(&mut repo, &mut job, &model, &signal, report)
            } else if job.kind == "export" {
                let destination = PathBuf::from(&job.destination);
                bdm_infrastructure::export::run(&mut repo, &mut job, &destination, &signal, report)
            } else if let Some(mut profile) = profile {
                profile.max_concurrency = requests;
                bdm_infrastructure::ai::run(&mut repo, &mut job, &profile, &signal, report)
            } else {
                Err(bdm_ports::IngestError::Storage)
            };
            let _ = sender.send(Event::Job(Box::new(job)));
            let _ = sender.send(Event::Finished(result.map_err(|e| e.to_string())));
            repaint.request_repaint();
        })
        .map_err(|_| "无法启动处理线程。")?;
    Ok(Running {
        scope,
        cancel,
        rx,
        requests,
        auto,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(id: i64, kind: &str, ids: Vec<i64>) -> WorkflowJob {
        WorkflowJob {
            id,
            kind: kind.into(),
            ids,
            ..Default::default()
        }
    }
    #[test]
    fn lanes_run_independently_and_serialize_conflicting_writes() {
        let mut q = Processing::default();
        let a = job(1, "optimize", vec![3, 4, 5]);
        q.running.insert(
            1,
            Running {
                scope: Scope::of(&a),
                requests: 2,
                auto: false,
                rx: mpsc::channel().1,
                cancel: Default::default(),
            },
        );
        let slot = |j: WorkflowJob, limit| {
            q.available(
                &Waiting {
                    scope: Scope::of(&j),
                    job: j,
                    profile: None,
                    model: Default::default(),
                },
                [2, limit, 1, 1],
            )
        };
        assert!(q.duplicate(&a));
        assert_eq!(slot(job(2, "dedup", vec![9]), 1), Some(0));
        assert_eq!(slot(job(3, "export", vec![9]), 1), Some(0));
        assert_eq!(slot(job(4, "export", vec![4]), 1), None);
        assert_eq!(slot(job(5, "optimize", vec![7]), 1), None);
        assert_eq!(slot(job(6, "optimize", vec![7]), 2), Some(0));
        assert_eq!(slot(job(7, "optimize", vec![4, 7]), 2), None);
    }
}
