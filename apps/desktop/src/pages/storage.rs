use crate::theme::{card, AMBER, MUTED};
use bdm_infrastructure::{
    agent::storage::{measure, Report},
    volume_budget::RECOVERY_FLOOR,
};
use eframe::egui::{self, Ui};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub(crate) struct Panel {
    scope: Option<(PathBuf, PathBuf)>,
    pending: Option<Receiver<Report>>,
    report: Option<Report>,
    failed: bool,
}

fn bytes(n: Option<u64>) -> String {
    match n {
        Some(n) if n >= 1 << 30 => format!("{:.2} GiB", n as f64 / (1_u64 << 30) as f64),
        Some(n) if n >= 1 << 20 => format!("{:.2} MiB", n as f64 / (1_u64 << 20) as f64),
        Some(n) => format!("{n} B"),
        None => "未知".to_owned(),
    }
}

impl Panel {
    pub(crate) fn card(&mut self, ui: &mut Ui, catalog: Option<&Path>, library: &str) {
        let Some(catalog) = catalog else {
            return;
        };
        let library = Path::new(library);
        let matches = self
            .scope
            .as_ref()
            .is_some_and(|(db, root)| db == catalog && root == library);
        if !matches {
            self.report = None;
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(report) => {
                    self.pending = None;
                    self.report = matches.then_some(report);
                }
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.failed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::CollapsingHeader::new("磁盘与预览缓存").show(ui, |ui| {
                ui.label("手动统计文件长度和图库元数据，不逐图查文件，不会清理或修改任何图片。");
                if self.pending.is_some() {
                    ui.colored_label(MUTED, "正在后台统计…");
                } else if ui.button("检查空间").clicked() {
                    let db = catalog.to_owned();
                    let root = library.to_owned();
                    self.scope = Some((db.clone(), root.clone()));
                    self.report = None;
                    let (tx, rx) = mpsc::sync_channel(1);
                    let ctx = ui.ctx().clone();
                    self.failed = std::thread::Builder::new()
                        .spawn(move || {
                            let _ = tx.send(measure(&crate::paths::project_root(), &root, &db));
                            ctx.request_repaint();
                        })
                        .is_err();
                    if !self.failed {
                        self.pending = Some(rx);
                    }
                }
                if self.failed {
                    ui.colored_label(AMBER, "后台检查未完成。");
                }
                if let Some(report) = &self.report {
                    show(ui, report);
                }
            });
        });
    }
}

fn show(ui: &mut Ui, report: &Report) {
    ui.label(format!(
        "上次检查 · 图库卷可用 {}    程序卷可用 {}",
        bytes(report.library_free),
        bytes(report.project_free)
    ));
    if [report.library_free, report.project_free]
        .into_iter()
        .flatten()
        .any(|n| n < RECOVERY_FLOOR)
    {
        ui.colored_label(AMBER, "可用空间低于恢复保留量，请先释放空间再发起写入。");
    }
    ui.label(format!(
        "数据库 {}    WAL {}",
        bytes(report.database),
        bytes(report.wal)
    ));
    ui.label(format!(
        "Agent 预览缓存 {}    暂存文件 {}",
        bytes(report.previews.map(|p| p.0)),
        bytes(report.previews.map(|p| p.1))
    ));
    if let Some(s) = &report.sources {
        ui.label(format!(
            "来源记录 {} 张 · 已知大小 {} 张，共 {}；其中回收站 {} 张，已知 {}",
            s.total,
            s.known,
            bytes(Some(s.bytes)),
            s.held,
            bytes(Some(s.held_bytes))
        ));
        ui.colored_label(
            MUTED,
            "来源大小取自元数据，未核对裁剪、共享文件和缺失文件，不代表当前占用或可释放空间。",
        );
    } else {
        ui.colored_label(AMBER, "来源统计不可用或超出 15 秒查询预算。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_drops_a_late_disk_report_after_switching_libraries() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("catalog.sqlite3");
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut panel = Panel {
            scope: Some((db.clone(), root.path().to_owned())),
            pending: Some(rx),
            ..Panel::default()
        };
        assert!(tx.send(measure(root.path(), root.path(), &db)).is_ok());
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default()
                .show(ctx, |ui| panel.card(ui, Some(&db), "another-library"));
        });
        assert!(panel.report.is_none() && panel.pending.is_none());
        assert!(!db.exists());
        assert_eq!(bytes(None), "未知");
        assert_eq!(bytes(Some(1 << 30)), "1.00 GiB");
    }
}
