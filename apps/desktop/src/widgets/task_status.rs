//! Render persisted states only. Callers retain their own capability/permission
//! checks: a local download and an Agent job have different resume semantics.
use super::*;

struct Status {
    label: &'static str,
    glyph: &'static str,
    tone: StatusTone,
}

fn status(state: &str) -> Status {
    use StatusTone::*;
    let (label, glyph, tone) = match state {
        "pending" => ("待处理", "clock", Quiet),
        "queued" => ("排队中", "clock", Quiet),
        "running" => ("进行中", "refresh", Active),
        "prepare" => ("去重检查", "layers", Active),
        "screen" => ("本地与美学筛选", "search", Active),
        "empty" => ("无待标注图片", "image", Quiet),
        "pausing" => ("暂停中", "clock", Active),
        "paused" => ("已暂停", "pause", Quiet),
        "cancelled" => ("已取消", "close", Quiet),
        "interrupted" => ("已中断", "info", Attention),
        "needs_model" => ("模型未就绪", "info", Attention),
        "awaiting_approval" => ("待确认", "lock", Attention),
        "deferred" => ("待重试", "clock", Attention),
        "recovery_required" => ("待恢复", "info", Attention),
        "failed" => ("失败", "close", Failure),
        "completed" => ("已完成", "check", Success),
        _ => ("状态未知", "info", Quiet),
    };
    Status { label, glyph, tone }
}

pub(crate) fn task_label(state: &str) -> &'static str {
    status(state).label
}

/// Non-interactive task marker. Unknown wire values never imply task completion.
pub(crate) fn task_badge(ui: &mut Ui, state: &str) -> Response {
    let status = status(state);
    let (ink, fill) = status.tone.colors(ui.visuals().dark_mode);
    // Pipeline phases also appear in the wider Agent selector, where the full
    // description fits. Keep the marker short and expose that same description.
    let short = match state {
        "screen" => "图片筛选",
        "empty" => "无待标注项",
        _ => status.label,
    };
    let galley = ui
        .painter()
        .layout_no_wrap(short.into(), FontId::proportional(12.0), ink);
    let size = vec2(28.0 + galley.size().x, (galley.size().y + 6.0).max(22.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), status.label)
    });
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, rect.height() * 0.5, fill);
        icon(
            ui,
            Rect::from_center_size(rect.left_center() + vec2(12.0, 0.0), vec2(12.0, 12.0)),
            status.glyph,
            ink,
        );
        let origin = rect.left_center() + vec2(22.0, -galley.size().y / 2.0);
        ui.painter().galley(origin, galley, ink);
    }
    if short != status.label {
        response.on_hover_text(status.label)
    } else {
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_cancelled_and_interrupted_are_distinct() {
        for (state, expected) in [
            ("paused", "已暂停"),
            ("pausing", "暂停中"),
            ("cancelled", "已取消"),
            ("interrupted", "已中断"),
            ("running", "进行中"),
            ("recovery_required", "待恢复"),
            ("deferred", "待重试"),
            ("failed", "失败"),
            ("completed", "已完成"),
            ("", "状态未知"),
            ("new_state", "状态未知"),
        ] {
            assert_eq!(task_label(state), expected);
        }
    }

    #[test]
    fn task_markers_fit_the_dashboard_in_light_and_dark_at_multiple_scales() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        for dark in [false, true] {
            ctx.set_visuals(if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            });
            for scale in [1.0, 1.5, 2.0] {
                ctx.set_pixels_per_point(scale);
                let output = ctx.run(Default::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        for state in [
                            "prepare",
                            "screen",
                            "empty",
                            "pending",
                            "queued",
                            "running",
                            "pausing",
                            "paused",
                            "cancelled",
                            "interrupted",
                            "needs_model",
                            "awaiting_approval",
                            "deferred",
                            "recovery_required",
                            "failed",
                            "completed",
                            "unknown",
                        ] {
                            let response = task_badge(ui, state);
                            assert!(
                                response.rect.width() <= TASK_STATE_WIDTH,
                                "{state}: {:?}",
                                response.rect
                            );
                            assert!(response.rect.height() <= 30.0);
                            assert!(!response.sense.click);
                        }
                    });
                });
                assert!((output.pixels_per_point - scale).abs() < 0.01);
                for text in ["已取消", "已中断", "模型未就绪", "失败", "已完成"] {
                    assert!(
                        output.shapes.iter().any(|shape| {
                            matches!(&shape.shape, Shape::Text(t) if t.galley.text() == text)
                        }),
                        "{text}"
                    );
                }
            }
        }
    }
}
