//! Windows window controls share the app's contrast, spacing and DPI scaling.
use crate::theme::*;
use eframe::egui::{self, pos2, vec2, Align2, Rect, Sense, Stroke, ViewportCommand};

const TITLE_HEIGHT: f32 = 40.0;
const BUTTON_WIDTH: f32 = 48.0;
const BRAND_SIZE: f32 = 24.0;

pub fn content_rect(ctx: &egui::Context) -> Rect {
    let mut rect = ctx.screen_rect();
    if cfg!(target_os = "windows") {
        rect.min.y += TITLE_HEIGHT;
    }
    rect
}

pub fn show(ctx: &egui::Context, sfw: &mut bool) {
    if cfg!(target_os = "windows") {
        windows_bar(ctx, sfw);
    } else {
        egui::TopBottomPanel::top("visibility")
            .exact_height(32.)
            .show(ctx, |ui| {
                pill(ui, ui.max_rect().right() - 30., sfw);
            });
    }
}

fn pill(ui: &egui::Ui, x: f32, sfw: &mut bool) {
    let rect = Rect::from_center_size(pos2(x, ui.max_rect().center().y), vec2(40., 22.));
    let mut response = ui
        .interact(rect.expand(4.), ui.id().with("sfw"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        *sfw = !*sfw;
        response.mark_changed();
    }
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *sfw, "SFW"));
    ui.painter()
        .rect_filled(rect, 11., if *sfw { ACCENT } else { MUTED });
    ui.painter().circle_filled(
        rect.center() + vec2(if *sfw { 9. } else { -9. }, 0.),
        8.,
        egui::Color32::WHITE,
    );
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect.expand(2.), 13., Stroke::new(1.0_f32, ACCENT));
    }
}

#[cfg(bdm_brand_icon)]
type BrandTexture = std::sync::Arc<egui::TextureHandle>;

#[cfg(bdm_brand_icon)]
fn brand_texture(ctx: &egui::Context, pixels: f32) -> Option<BrandTexture> {
    // Use the simplified artwork at small sizes; keep at most three textures
    // per renderer, even when moving the window between different DPI monitors.
    let (edge, png): (usize, &[u8]) = if pixels <= 32.0 {
        (32, include_bytes!("../brand/32.png"))
    } else if pixels <= 48.0 {
        (48, include_bytes!("../brand/48.png"))
    } else {
        (64, include_bytes!("../brand/64.png"))
    };
    let id = egui::Id::new(("titlebar-yuntuan", edge));
    if let Some(cached) = ctx.data(|data| data.get_temp::<Option<BrandTexture>>(id)) {
        return cached;
    }
    // Do not call load_texture under the context's data lock. Cache failures too.
    let texture = eframe::icon_data::from_png_bytes(png).ok().map(|icon| {
        let image = egui::ColorImage::from_rgba_unmultiplied([edge, edge], &icon.rgba);
        BrandTexture::new(crate::textures::load(
            ctx,
            "titlebar-yuntuan",
            image,
            egui::TextureOptions::LINEAR,
        ))
    });
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

fn paint_brand(ui: &egui::Ui, rect: Rect) {
    #[cfg(bdm_brand_icon)]
    if let Some(texture) = brand_texture(ui.ctx(), rect.width() * ui.ctx().pixels_per_point()) {
        let uv = Rect::from_min_max(egui::Pos2::ZERO, pos2(1., 1.));
        ui.painter()
            .image(texture.id(), rect, uv, egui::Color32::WHITE);
        return;
    }
    // Preserve unbranded builds and the invalid-asset fallback.
    ui.painter().rect_filled(rect, 5.0, ACCENT);
    crate::widgets::icon(ui, rect.shrink(4.0), "image", egui::Color32::WHITE);
}

#[cfg(test)]
fn show_windows(ctx: &egui::Context) {
    let mut sfw = true;
    windows_bar(ctx, &mut sfw);
}

fn windows_bar(ctx: &egui::Context, sfw: &mut bool) {
    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
    egui::TopBottomPanel::top("window_titlebar")
        .exact_height(TITLE_HEIGHT)
        .frame(egui::Frame::none().fill(PANEL))
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            let controls_left = rect.right() - BUTTON_WIDTH * 3.0 - 6.0;
            pill(ui, controls_left - 32., sfw);
            let drag_rect = Rect::from_min_max(
                rect.min + vec2(6.0, 4.0),
                pos2(controls_left - 60.0, rect.bottom()),
            );
            let drag = ui.interact(drag_rect, ui.id().with("drag"), Sense::click_and_drag());
            if drag.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            let brand = Rect::from_center_size(
                pos2(rect.left() + 24.0, rect.center().y),
                vec2(BRAND_SIZE, BRAND_SIZE),
            );
            paint_brand(ui, brand);
            let over_brand = drag
                .hover_pos()
                .is_some_and(|pos| brand.expand(4.0).contains(pos));
            let reveal = ctx.animate_bool(ui.id().with("brand-reveal"), over_brand);
            // This is painted inside the existing drag target, not a second hit target.
            if reveal > 0.0 {
                ui.painter().text(
                    pos2(rect.left() + 41.0 + reveal * 3.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    "BDM",
                    medium(13.0),
                    INK.gamma_multiply(reveal),
                );
            }
            if crate::paths::viewing_received_catalog() {
                ui.painter().circle_filled(
                    pos2(brand.right() + 5.0, brand.center().y),
                    2.5,
                    ACCENT,
                );
            }

            for (index, label) in [
                "最小化",
                if maximized {
                    "还原窗口"
                } else {
                    "最大化"
                },
                "关闭程序",
            ]
            .into_iter()
            .enumerate()
            {
                let button_rect = Rect::from_min_size(
                    pos2(
                        controls_left + index as f32 * BUTTON_WIDTH,
                        rect.top() + 4.0,
                    ),
                    vec2(BUTTON_WIDTH - 2.0, 32.0),
                );
                let response = ui.interact(button_rect, ui.id().with(index), Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                });
                let highlighted = response.hovered() || response.has_focus();
                let danger = index == 2 && highlighted;
                let color = if danger { egui::Color32::WHITE } else { INK };
                ui.painter().rect(
                    button_rect,
                    6.0,
                    if danger {
                        DANGER
                    } else if highlighted {
                        NAV
                    } else {
                        PANEL
                    },
                    if response.has_focus() && !danger {
                        Stroke::new(1.0_f32, HOVER_LINE)
                    } else {
                        Stroke::NONE
                    },
                );
                let center = button_rect.center();
                let line = |a, b| {
                    ui.painter()
                        .line_segment([a, b], Stroke::new(1.8_f32, color));
                };
                match index {
                    0 => line(center + vec2(-7.0, 0.0), center + vec2(7.0, 0.0)),
                    1 => {
                        let square = Rect::from_center_size(center, vec2(12.0, 12.0));
                        if maximized {
                            ui.painter().rect_stroke(
                                square.translate(vec2(2.0, -2.0)),
                                0.0,
                                Stroke::new(1.6_f32, color),
                            );
                            ui.painter()
                                .rect_filled(square.translate(vec2(-1.0, 1.0)), 0.0, PANEL);
                        }
                        ui.painter()
                            .rect_stroke(square, 0.0, Stroke::new(1.6_f32, color));
                    }
                    _ => {
                        line(center + vec2(-5.0, -5.0), center + vec2(5.0, 5.0));
                        line(center + vec2(5.0, -5.0), center + vec2(-5.0, 5.0));
                    }
                }
                if response.clicked() {
                    ctx.send_viewport_cmd(match index {
                        0 => ViewportCommand::Minimized(true),
                        1 => ViewportCommand::Maximized(!maximized),
                        _ => ViewportCommand::Close,
                    });
                }
                response.on_hover_text(label);
            }
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                Stroke::new(1.0_f32, LINE),
            );
        });
    if !maximized && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
        resize_edges(ctx);
    }
}

fn resize_edges(ctx: &egui::Context) {
    use egui::{CursorIcon, ResizeDirection};
    let rect = ctx.screen_rect();
    let edge = 5.0;
    let corner = 10.0;
    for (index, (area, direction, cursor)) in [
        (
            Rect::from_min_max(rect.min, rect.min + vec2(corner, corner)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNwSe,
        ),
        (
            Rect::from_min_max(
                pos2(rect.right() - corner, rect.top()),
                pos2(rect.right(), rect.top() + corner),
            ),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNeSw,
        ),
        (
            Rect::from_min_max(
                pos2(rect.left(), rect.bottom() - corner),
                pos2(rect.left() + corner, rect.bottom()),
            ),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeNeSw,
        ),
        (
            Rect::from_min_max(rect.max - vec2(corner, corner), rect.max),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeNwSe,
        ),
        (
            Rect::from_min_max(
                pos2(rect.left() + corner, rect.top()),
                pos2(rect.right() - corner, rect.top() + edge),
            ),
            ResizeDirection::North,
            CursorIcon::ResizeVertical,
        ),
        (
            Rect::from_min_max(
                pos2(rect.left() + corner, rect.bottom() - edge),
                pos2(rect.right() - corner, rect.bottom()),
            ),
            ResizeDirection::South,
            CursorIcon::ResizeVertical,
        ),
        (
            Rect::from_min_max(
                pos2(rect.left(), rect.top() + corner),
                pos2(rect.left() + edge, rect.bottom() - corner),
            ),
            ResizeDirection::West,
            CursorIcon::ResizeHorizontal,
        ),
        (
            Rect::from_min_max(
                pos2(rect.right() - edge, rect.top() + corner),
                pos2(rect.right(), rect.bottom() - corner),
            ),
            ResizeDirection::East,
            CursorIcon::ResizeHorizontal,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        egui::Area::new(egui::Id::new(("window_resize", index)))
            .order(egui::Order::Tooltip)
            .fixed_pos(area.min)
            .movable(false)
            .show(ctx, |ui| {
                let (_, response) = ui.allocate_exact_size(area.size(), Sense::drag());
                let response = response.on_hover_cursor(cursor);
                if response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed())
                {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        size: egui::Vec2,
        events: Vec<egui::Event>,
        maximized: bool,
    ) -> egui::FullOutput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .maximized = Some(maximized);
        ctx.run(input, |ctx| {
            show_windows(ctx);
            egui::CentralPanel::default().show(ctx, |_| {});
        })
    }

    #[cfg(bdm_brand_icon)]
    #[test]
    fn titlebar_paints_approved_pixels_and_reuses_textures_across_dpi_changes() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut seen = std::collections::BTreeMap::new();
        for (scale, edge) in [(1., 32), (1., 32), (1.5, 48), (2., 48), (2.5, 64), (1., 32)] {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1050., 720.))),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(scale);
            let output = ctx.run(input, show_windows);
            let texture = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh)
                        if mesh.calc_bounds()
                            == Rect::from_center_size(pos2(24., 20.), vec2(24., 24.)) =>
                    {
                        Some(mesh.texture_id)
                    }
                    _ => None,
                })
                .expect("brand not drawn in Windows title bar");
            let upload = output
                .textures_delta
                .set
                .iter()
                .find(|(id, _)| *id == texture);
            if let Some(previous) = seen.insert(edge, texture) {
                assert_eq!(texture, previous);
                assert!(upload.is_none(), "re-uploaded the same brand texture");
            } else {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("brand/{edge}.png"));
                let png = image::open(path).unwrap().into_rgba8();
                let expected = egui::ColorImage::from_rgba_unmultiplied([edge, edge], png.as_raw());
                let egui::ImageData::Color(actual) = &upload.unwrap().1.image else {
                    panic!("expected an RGBA brand texture");
                };
                assert_eq!(actual.pixels, expected.pixels);
            }
        }
    }

    #[test]
    fn double_click_over_brand_preserves_maximize_and_restore() {
        let size = vec2(1050., 720.);
        let pos = pos2(24., 20.);
        for maximized in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            frame(&ctx, size, vec![egui::Event::PointerMoved(pos)], maximized);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            for pressed in [true, false, true] {
                frame(&ctx, size, vec![button(pressed)], maximized);
            }
            let output = frame(&ctx, size, vec![button(false)], maximized);
            assert!(output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Maximized(!maximized)));
        }
    }

    #[test]
    fn window_buttons_accept_wide_click_targets_and_send_native_commands() {
        for size in [vec2(1050.0, 720.0), vec2(1440.0, 960.0)] {
            for (index, maximized, expected) in [
                (0, false, ViewportCommand::Minimized(true)),
                (1, false, ViewportCommand::Maximized(true)),
                (1, true, ViewportCommand::Maximized(false)),
                (2, false, ViewportCommand::Close),
            ] {
                let ctx = egui::Context::default();
                crate::theme::setup(&ctx);
                for _ in 0..3 {
                    frame(&ctx, size, vec![], maximized);
                }
                // Near the button edge, well outside the painted glyph.
                let pos = pos2(
                    size.x - BUTTON_WIDTH * 3.0 - 6.0 + index as f32 * BUTTON_WIDTH + 5.0,
                    30.0,
                );
                frame(
                    &ctx,
                    size,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: Default::default(),
                        },
                    ],
                    maximized,
                );
                let output = frame(
                    &ctx,
                    size,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    }],
                    maximized,
                );
                assert!(
                    output.viewport_output[&egui::ViewportId::ROOT]
                        .commands
                        .contains(&expected),
                    "missing {expected:?}"
                );
                if cfg!(target_os = "windows") {
                    assert_eq!(content_rect(&ctx).top(), TITLE_HEIGHT);
                } else {
                    assert_eq!(content_rect(&ctx).top(), 0.0);
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn modal_review_keeps_minimize_control_clickable() {
        use crate::{
            app::{BdmApp, Dialog},
            model::Preferences,
        };
        for review in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
            if review {
                app.open_media(3);
            } else {
                app.dialog = Some(Dialog::Add);
            }
            let size = vec2(1050.0, 720.0);
            let mut draw = |events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        show(ctx, &mut true);
                        app.shell(ctx);
                    },
                )
            };
            for _ in 0..3 {
                draw(vec![]);
            }
            let pos = pos2(920.0, 20.0);
            draw(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ]);
            let output = draw(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }]);
            assert!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&ViewportCommand::Minimized(true)),
                "minimize blocked by modal, review={review}"
            );
            assert!(app.dialog.is_some());
        }
    }

    #[test]
    fn border_resize_and_title_drag_send_native_commands() {
        let size = vec2(1050.0, 720.0);
        for (pos, direction) in [
            (pos2(2.0, 360.0), egui::ResizeDirection::West),
            (pos2(1048.0, 360.0), egui::ResizeDirection::East),
            (pos2(600.0, 2.0), egui::ResizeDirection::North),
            (pos2(600.0, 718.0), egui::ResizeDirection::South),
            (pos2(2.0, 2.0), egui::ResizeDirection::NorthWest),
            (pos2(1048.0, 718.0), egui::ResizeDirection::SouthEast),
        ] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            for _ in 0..3 {
                frame(&ctx, size, vec![], false);
            }
            let output = frame(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                false,
            );
            assert!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&ViewportCommand::BeginResize(direction)),
                "missing border resize at {pos:?}"
            );
        }
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        for _ in 0..3 {
            frame(&ctx, size, vec![], false);
        }
        let pos = pos2(400.0, 20.0);
        frame(
            &ctx,
            size,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
            false,
        );
        let output = frame(
            &ctx,
            size,
            vec![egui::Event::PointerMoved(pos + vec2(20.0, 20.0))],
            false,
        );
        assert!(output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::StartDrag));
    }
}

#[cfg(all(test, bdm_brand_icon))]
#[test]
fn titlebar_reuses_brand_texture_at_each_pixel_density() {
    let ctx = egui::Context::default();
    for scale in [1.0, 2.0, 1.0, 2.0] {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let _ = ctx.run(input, |_| {});
        let first =
            brand_texture(&ctx, BRAND_SIZE * scale).expect("packaged brand PNG must decode");
        let second = brand_texture(&ctx, BRAND_SIZE * scale).unwrap();
        let expected = if scale == 1.0 { 32 } else { 48 };
        assert_eq!(first.size(), [expected, expected]);
        assert_eq!(first.id(), second.id());
    }
}
