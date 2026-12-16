//! #41 独立复核：在被审树的 apps/desktop/src 同级临时副本编译。
//! 不连接生产图库，不创建窗口，不发 HTTP 请求。复现见 BDM-57.md。
#[allow(dead_code)]
mod theme;
#[allow(dead_code)]
mod widgets;
use bdm_domain::ingest::{IngestJob, SourcePost};
use bdm_ports::{IngestError, IngestRepository, MediaProvider};
use eframe::egui::{self, Key};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const TITLE: &str = "很长的下载名称_长标题不能挤占按钮和任务标识所在列 long_title";

fn render(
    ctx: &egui::Context,
    width: f32,
    state: &str,
    enabled: bool,
    key: Option<Key>,
) -> (bool, egui::FullOutput) {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1050.0, 720.0),
        )),
        ..Default::default()
    };
    if let Some(key) = key {
        input.events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    let mut activated = false;
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 150.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_width(width);
                        assert!((ui.available_width() - width).abs() < 1.0);
                        activated = widgets::task_row(
                            ui,
                            widgets::TaskRow {
                                kind: "image",
                                title: TITLE,
                                subtitle: "一段可能换行的明细",
                                state,
                                action: Some("继续"),
                                enabled,
                                error: Some("错误详情要换行，不应将操作按钮挤出右边缘。"),
                            },
                            |ui| widgets::task_metric(ui, "入库", 1000, theme::MUTED),
                        );
                    },
                );
            });
    });
    (activated, output)
}

fn text_rect(frame: &egui::FullOutput, label: &str) -> egui::Rect {
    frame
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => {
                let r = t.visual_bounding_rect();
                assert!(
                    s.clip_rect.expand(1.0).contains_rect(r),
                    "裁切 {label} {r:?}"
                );
                Some(r)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("未绘制 {label}"))
}

#[test]
fn action_and_status_fit_on_the_same_row() {
    let ctx = egui::Context::default();
    theme::setup(&ctx);
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        ctx.set_pixels_per_point(scale);
        for width in [314.0, 322.0, 360.0] {
            for (state, label) in [
                ("needs_model", "模型未就绪"),
                ("interrupted", "已中断"),
                ("paused", "已暂停"),
                ("cancelled", "已取消"),
                ("unknown_v2", "状态未知"),
            ] {
                let (clicked, out) = render(&ctx, width, state, true, None);
                assert!(!clicked);
                assert!((out.pixels_per_point - scale).abs() < 0.01);
                let title = text_rect(&out, TITLE);
                let badge = text_rect(&out, label);
                assert!(
                    title.right() + 20.0 < badge.left(),
                    "{scale} {width} {title:?} {badge:?}"
                );
                let action = text_rect(&out, "继续");
                assert!(
                    badge.right() < action.left() && action.right() <= width + 1.0,
                    "{scale} {width} {badge:?} {action:?}"
                );
                assert!(
                    (action.center().y - badge.center().y).abs() < 3.0,
                    "行错位：{action:?} {badge:?}"
                );
            }
        }
    }
}

#[test]
fn tab_skips_marker_and_enter_activates_only_enabled_action() {
    for enabled in [false, true] {
        let ctx = egui::Context::default();
        theme::setup(&ctx);
        let step = |key| render(&ctx, 314.0, "paused", enabled, key).0;
        assert!(!step(None));
        assert!(!step(Some(Key::Tab)));
        assert!(!step(None));
        assert_eq!(step(Some(Key::Enter)), enabled);
        assert!(!step(None));
    }
}

struct Offline;
impl MediaProvider for Offline {
    fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        panic!("不可联网")
    }
    fn download(&self, _: &SourcePost, _: &Path, _: &AtomicBool) -> Result<(), IngestError> {
        panic!("不可下载")
    }
}

struct PauseAtRunning<'a> {
    signal: &'a AtomicBool,
    states: Vec<String>,
}
impl IngestRepository for PauseAtRunning<'_> {
    fn save_job(&mut self, job: &IngestJob) -> Result<(), IngestError> {
        self.states.push(job.state.clone());
        if job.state == "running" {
            self.signal.store(true, Ordering::Relaxed)
        }
        Ok(())
    }
    fn has_source(&mut self, _: &SourcePost, _: i64) -> Result<bool, IngestError> {
        unreachable!()
    }
    fn import(
        &mut self,
        _: &SourcePost,
        _: &Path,
        _: i64,
        _: u32,
        _: &AtomicBool,
        _: &dyn MediaProvider,
    ) -> Result<bool, IngestError> {
        unreachable!()
    }
    fn record_outcome(&mut self, _: i64, _: i64, _: &str) -> Result<(), IngestError> {
        unreachable!()
    }
}

// 此项是复现旧行为的观测断言，成功表示 #41 的取消路径被触发，并不等同于暂停验收通过。
#[test]
fn observe_local_stop_signal_in_application_and_badge() {
    let signal = AtomicBool::new(false);
    let mut repo = PauseAtRunning {
        signal: &signal,
        states: Vec::new(),
    };
    let mut job = IngestJob {
        pixiv_max_works: None,
        provider: Default::default(),
        source_mode: Default::default(),
        primary_before_id: None,
        fallback_reason: None,
        dismissed: false,
        id: 1,
        collection_id: 1,
        tag: "sample".into(),
        root: Default::default(),
        minimum_short_side: 1024,
        flatten_transparency: true,
        before_id: Some(710),
        state: "queued".into(),
        progress: Default::default(),
        error: None,
        failed_posts: Vec::new(),
    };
    let result = bdm_application::ingest::run_with_fallback(
        &Offline,
        &Offline,
        &mut repo,
        &mut job,
        &signal,
        |_| {},
    );
    assert_eq!(result, Err(IngestError::Cancelled));
    assert_eq!(repo.states, ["running", "cancelled"]);
    assert_eq!(job.before_id, Some(710));
    assert_eq!(widgets::task_label(&job.state), "已取消");
    assert_eq!(
        job.error.as_deref(),
        Some("下载已取消，已入库的图片会保留。")
    );
    println!(
        "历史路径：{:?}；徽标={}；详情={:?}",
        repo.states,
        widgets::task_label(&job.state),
        job.error
    );
}
