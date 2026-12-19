use bdm_infrastructure::danbooru::standard::{now_utc, Dictionary, Schedule};
use eframe::egui;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

struct Observation {
    policy: Result<Schedule, String>,
    error: Option<String>,
    changed: bool,
    revision: u64,
}

#[derive(Default)]
pub(super) struct AutoSync {
    policy: Option<Schedule>,
    error: Option<String>,
    days: Option<i64>,
    worker: Option<mpsc::Receiver<Observation>>,
    stop: Arc<AtomicBool>,
    next: Option<Instant>,
    revision: u64,
    local_pause: bool,
    revoke_error: Option<String>,
}

impl Drop for AutoSync {
    fn drop(&mut self) {
        // Closing the desktop doesn't revoke persisted consent; only abort
        // this worker's further pages. Launch resumes from SQLite.
        self.stop.store(true, Ordering::Release);
    }
}

impl AutoSync {
    pub(super) fn poll(&mut self, root: &Path, ctx: &egui::Context, manual: bool) -> bool {
        if let Some(worker) = &self.worker {
            let update = match worker.try_recv() {
                Ok(update) => update,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Observation {
                    policy: Err("词库同步检查已中止。".into()),
                    error: None,
                    changed: false,
                    revision: self.revision,
                },
            };
            self.worker = None;
            if update.revision != self.revision {
                // A user revoked or changed the policy while the read was in flight.
                ctx.request_repaint();
                return update.changed;
            }
            let delay = match update.policy {
                Ok(policy) => {
                    self.policy = Some(policy);
                    self.error = update.error;
                    if self.error.is_some() && policy.is_due(now_utc()) {
                        60
                    } else if policy.enabled {
                        policy.due_utc.saturating_sub(now_utc()).clamp(2, 60)
                    } else {
                        60
                    }
                }
                Err(e) => {
                    self.policy = None;
                    self.error = Some(e);
                    60
                }
            };
            let delay = Duration::from_secs(delay as u64);
            self.next = Some(Instant::now() + delay);
            ctx.request_repaint_after(delay);
            return update.changed;
        }
        if manual || self.local_pause {
            return false;
        }
        if let Some(left) = self
            .next
            .and_then(|until| until.checked_duration_since(Instant::now()))
        {
            ctx.request_repaint_after(left);
            return false;
        }

        let root = root.to_owned();
        let ctx = ctx.clone();
        let stop = self.stop.clone();
        let revision = self.revision;
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        let repaint_on_error = ctx.clone();
        let started = std::thread::Builder::new()
            .name("danbooru-standard-schedule".into())
            .spawn(move || {
                let mut error = None;
                let mut changed = false;
                // Probe read-only first. A clean install or a paused policy cannot
                // create a dictionary file or instantiate a network client.
                let policy = Dictionary::read_schedule(&root)
                    .and_then(|policy| {
                        if policy.is_due(now_utc()) && !stop.load(Ordering::Acquire) {
                            let attempted = Dictionary::open(&root, true)
                                .and_then(|mut dictionary| dictionary.auto_batch(&stop));
                            changed = attempted.is_ok();
                            error = attempted.err().map(|e| e.to_string());
                            Dictionary::read_schedule(&root)
                        } else {
                            Ok(policy)
                        }
                    })
                    .map_err(|e| e.to_string());
                let _ = tx.send(Observation {
                    policy,
                    error,
                    changed,
                    revision,
                });
                ctx.request_repaint();
            });
        if started.is_err() {
            repaint_on_error.request_repaint();
        }
        false
    }

    pub(super) fn blocks_manual(&self) -> bool {
        self.worker.is_some() || (!self.local_pause && self.policy.is_some_and(|p| p.enabled))
    }

    fn change_policy(&mut self, enabled: bool, persist: impl FnOnce() -> Result<Schedule, String>) {
        // Stop locally before opening the DB, even if the durable revoke fails.
        // Discard old observations so neither status nor consent can be restored
        // by a worker started before the click.
        self.revision = self.revision.wrapping_add(1);
        if !enabled {
            self.local_pause = true;
            self.stop.store(true, Ordering::Release);
        }
        match persist() {
            Ok(policy) => {
                self.policy = Some(policy);
                self.error = None;
                self.revoke_error = None;
                if enabled {
                    self.stop = Arc::default();
                    self.local_pause = false;
                }
                self.next = None;
            }
            Err(e) if !enabled => self.revoke_error = Some(e),
            Err(e) => self.error = Some(e),
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, root: &Path, manual: bool) {
        let Some(policy) = self.policy else {
            if let Some(error) = &self.error {
                ui.label(error);
                if ui.button("重查自动同步设置").clicked() {
                    self.next = None;
                    ui.ctx().request_repaint();
                }
            }
            return;
        };
        if let Some(error) = &self.revoke_error {
            ui.label("此窗口已停止自动同步，但关闭设置未保存。重新打开应用前请重试。");
            ui.label(error);
        } else {
            ui.label(policy.summary());
        }
        let running = policy.enabled && !self.local_pause;
        if running {
            let wait = policy.due_utc.saturating_sub(now_utc()).max(0);
            let when = match wait {
                0 => "已到计划时间".into(),
                1..=59 => format!("约 {wait} 秒后"),
                60..=3599 => format!("约 {} 分钟后", wait / 60),
                3600..=86399 => format!("约 {} 小时后", wait / 3600),
                _ => format!("约 {} 天后", wait / 86_400),
            };
            ui.label(format!("下批计划：{when}"));
        }
        if let Some(error) = &self.error {
            ui.label(error);
        }
        ui.label("仅向 Danbooru 请求公开标签、别名及蕴含关系。不发送查询、私人译名、凭据或图片。开启后，应用运行期间自动继续分批同步。");
        let days = self.days.get_or_insert(policy.days);
        egui::ComboBox::from_id_salt("bdm_dictionary_update_days")
            .selected_text(format!("每 {days} 天检查更新"))
            .show_ui(ui, |ui| {
                for value in [1, 7, 30] {
                    ui.selectable_value(days, value, format!("每 {value} 天"));
                }
            });
        let selection = *days;
        let mut action = None;
        if running {
            if ui.button("关闭自动同步").clicked() {
                action = Some(false);
            }
            if selection != policy.days && !manual && ui.button("保存周期并检查更新").clicked()
            {
                action = Some(true);
            }
            ui.label("关闭后不再发出新请求；已经发出的请求可能短暂继续，占用最多一个分页，不会发布已撤销的数据。");
        } else if self.revoke_error.is_some() && ui.button("重试保存关闭").clicked() {
            action = Some(false);
        } else if ui
            .add_enabled(!manual, egui::Button::new("同意联网并开启自动同步"))
            .clicked()
        {
            action = Some(true);
        }
        if let Some(enabled) = action {
            self.change_policy(enabled, || {
                Dictionary::open(root, true)
                    .and_then(|mut d| d.set_auto_sync(enabled, selection, now_utc()))
                    .map_err(|e| e.to_string())
            });
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_persisted_revoke_stops_locally_and_ignores_stale_receipt() {
        let root = tempfile::tempdir().unwrap();
        let mut dictionary = Dictionary::open(root.path(), true).unwrap();
        let policy = dictionary.set_auto_sync(true, 7, 1_700_000_000).unwrap();
        let mut model = AutoSync::default();
        model.policy = Some(policy);
        let worker_stop = model.stop.clone();
        let (tx, rx) = mpsc::channel();
        model.worker = Some(rx);
        tx.send(Observation {
            policy: Ok(policy),
            error: None,
            changed: false,
            revision: 0,
        })
        .unwrap();
        model.change_policy(false, || {
            assert!(worker_stop.load(Ordering::Acquire), "stop before storage");
            Err("磁盘只读".into())
        });
        let ctx = egui::Context::default();
        assert!(!model.poll(root.path(), &ctx, false));
        assert!(!model.poll(root.path(), &ctx, false));
        assert!(model.worker.is_none());
        assert!(model.local_pause);
        assert_eq!(model.revoke_error.as_deref(), Some("磁盘只读"));
        assert!(Dictionary::read_schedule(root.path()).unwrap().enabled);
        model.change_policy(false, || {
            dictionary
                .set_auto_sync(false, 7, 1_700_000_000)
                .map_err(|e| e.to_string())
        });
        assert!(model.local_pause);
        assert!(model.revoke_error.is_none());
        assert!(!Dictionary::read_schedule(root.path()).unwrap().enabled);
    }

    #[test]
    fn startup_probe_without_consent_is_read_only_and_does_not_schedule_network() {
        let root = tempfile::tempdir().unwrap();
        let mut model = AutoSync::default();
        let ctx = egui::Context::default();
        assert!(!model.poll(root.path(), &ctx, false));
        let result = model
            .worker
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(result.policy.unwrap(), Schedule::default());
        assert!(!result.changed);
        assert!(!root
            .path()
            .join(bdm_infrastructure::danbooru::standard::FILE)
            .exists());
    }
}
