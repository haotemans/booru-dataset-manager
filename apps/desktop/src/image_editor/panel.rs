use super::*;
use crate::review_ui::{action, add_enabled_button, choice};

impl BdmApp {
    pub fn editor_panel(&mut self, ui: &mut egui::Ui, id: usize, height: f32) {
        let busy = self.image_editor.active();
        let real = !self.demo && !self.is_capture();
        let writable = real && !self.ingest_active() && !self.workflow_active();
        let keys = ui.is_enabled()
            && !busy
            && !ui.ctx().wants_keyboard_input()
            && !ui.ctx().memory(|m| m.any_popup_open());
        let pressed = |key| keys && crate::media_review::pressed_once(ui.ctx(), key);
        let enter = pressed(egui::Key::Enter);
        let undo = pressed(egui::Key::Z);
        egui::ScrollArea::vertical()
            .id_salt("inpainting-tools")
            .max_height(height)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                ui.label(RichText::new("局部修复").font(medium(16.0)));
                if !self.image_editor.error.is_empty() {
                    ui.colored_label(DANGER, &self.image_editor.error);
                }
                ui.add_enabled_ui(!busy, |ui| {
                    self.repair_modes(ui, id);
                    if self.image_editor.fill.enabled || self.image_editor.preview.is_none() {
                        self.repair_tools(ui);
                    }
                    let state = &mut self.image_editor;
                    let ready = state.preview.is_some() || state.fill.has_changes();
                    let can_undo = ready || !state.regions.is_empty() || !state.draft.is_empty();
                    let mut compare = false;
                    ui.horizontal_wrapped(|ui| {
                        if add_enabled_button(ui, can_undo, egui::Button::new("撤销 · Z")).clicked()
                            || undo
                        {
                            state.undo_repair(ui.ctx());
                        }
                        if ready {
                            compare = ui
                                .button("按住对比")
                                .on_hover_text("按住鼠标或空格查看修复前的图片")
                                .is_pointer_button_down_on();
                        }
                        if !state.regions.is_empty()
                            && (!ready || state.fill.enabled)
                            && ui.button("清空选区").clicked()
                        {
                            state.fill.clear_selection();
                            state.regions.clear();
                            state.draft.clear();
                        }
                    });
                    compare |= ready && keys && ui.input(|i| i.key_down(egui::Key::Space));
                    if state.show_preview == compare && !busy {
                        state.show_preview = !compare;
                        ui.ctx().request_repaint();
                    }
                });
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if self.image_editor.saving {
                            "正在保存…"
                        } else {
                            "正在处理…"
                        });
                        if ui.button("取消任务").clicked() {
                            if let Some(cancel) = &self.image_editor.cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    });
                    return;
                }
                let state = &self.image_editor;
                if state.preview.is_some() || state.fill.enabled {
                    let save = writable
                        && (state.preview.is_some() || state.fill.has_changes())
                        && state.draft.is_empty()
                        && (!state.fill.enabled || state.regions.is_empty())
                        && state.show_preview
                        && !state.fill.busy();
                    if action(ui, "保存修复 · Enter", save, true).clicked() || (save && enter)
                    {
                        if let Err(error) = self.editor_commit(ui.ctx(), id) {
                            self.image_editor.error = error;
                        }
                    }
                } else {
                    let root = crate::paths::project_root();
                    let installed = editing::model_ready(&root, state.model_name());
                    let can_preview = writable
                        && installed
                        && !state.regions.is_empty()
                        && state.draft.is_empty();
                    let label = if self.prefs.confirm_image_edits {
                        "生成预览 · Enter"
                    } else {
                        "直接修复并保存 · Enter"
                    };
                    if action(ui, label, can_preview, true).clicked() || (can_preview && enter) {
                        self.editor_start(ui.ctx(), id, false);
                    }
                    if !installed {
                        ui.weak("所选模型尚未安装。纯色填充无需模型。");
                        if add_enabled_button(
                            ui,
                            real && editing::runtime(&root).is_file(),
                            egui::Button::new("安装所选模型"),
                        )
                        .clicked()
                        {
                            self.editor_start(ui.ctx(), id, true);
                        }
                        if !editing::runtime(&root).is_file() {
                            ui.colored_label(
                                AMBER,
                                "请先运行 scripts/setup_analysis.ps1 安装本地运行环境。",
                            );
                        }
                    }
                }
                if ui.button("退出修复").clicked() {
                    self.change_editor_tool(ui.ctx(), id, EditorTarget::Review);
                }
            });
    }

    fn repair_modes(&mut self, ui: &mut egui::Ui, id: usize) {
        let fill = self.image_editor.fill.enabled;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            let can_switch = !self.image_editor.fill.has_changes()
                && (self.image_editor.preview.is_none() || self.image_editor.regions.is_empty());
            if ui
                .add_enabled_ui(can_switch, |ui| choice(ui, "模型修复", !fill, width))
                .inner
                .on_disabled_hover_text("请先保存或撤销填色和新增选区。")
                .clicked()
                && fill
            {
                let state = &mut self.image_editor;
                state.fill = Default::default();
                if let Some(preview) = &state.preview {
                    state.regions.clone_from(&preview.regions);
                } else {
                    state.texture = None;
                }
            }
            if choice(ui, "纯色填充", fill, width).clicked() {
                self.enable_fill(ui.ctx(), id);
            }
        });
        let state = &mut self.image_editor;
        if state.fill.enabled {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(state.fill.picking, "吸管 · Alt")
                    .clicked()
                {
                    state.fill.picking = !state.fill.picking;
                }
                if let Some(color) = state.fill.swatch() {
                    let (rect, _) = ui.allocate_exact_size(vec2(28.0, 22.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 4.0, color);
                    if let Some([r, g, b, _]) = state.fill.color {
                        ui.monospace(format!("#{r:02X}{g:02X}{b:02X}"));
                    }
                }
                if state.fill.busy() {
                    ui.spinner();
                }
            });
            let reuse = state.regions.is_empty() && state.preview.is_some();
            let enabled = (reuse || !state.regions.is_empty())
                && state.draft.is_empty()
                && state.fill.color.is_some()
                && state.show_preview;
            let label = if reuse {
                "填充原选区"
            } else {
                "填充选区"
            };
            if action(ui, label, enabled, false).clicked() {
                state.fill_areas(ui.ctx(), None);
            }
            ui.weak("取色后可直接用画笔涂色，或框选后填充。");
        } else if state.preview.is_none() {
            egui::ComboBox::from_id_salt("repair-model")
                .width(ui.available_width() - 24.0)
                .selected_text(if state.model == 0 {
                    "Anime LaMa · 二次元"
                } else {
                    "LaMa · 通用"
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.model, 0, "Anime LaMa · 二次元");
                    ui.selectable_value(&mut state.model, 1, "LaMa · 通用");
                });
        } else {
            ui.weak("可切换到纯色填充，继续修整预览。");
        }
    }

    fn repair_tools(&mut self, ui: &mut egui::Ui) {
        let state = &mut self.image_editor;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let width = (ui.available_width() - 12.0) / 4.0;
            for (tool, name) in [
                (Tool::Pan, "平移"),
                (Tool::Rectangle, "矩形"),
                (Tool::Brush, "画笔"),
                (Tool::Polygon, "多边形"),
            ] {
                if choice(ui, name, state.tool == tool, width).clicked() {
                    if state.tool != tool && !state.draft.is_empty() {
                        state.error = "请先完成选区或撤销已绘制的顶点。".into();
                        continue;
                    }
                    state.tool = tool;
                    state.fill.picking = false;
                    if tool != Tool::Pan {
                        self.prefs.repair_tool = tool;
                    }
                }
            }
        });
        if state.tool == Tool::Brush {
            ui.add(egui::Slider::new(&mut state.radius, 2.0..=150.0).text("半径 px"));
        }
        if state.tool == Tool::Polygon
            && add_enabled_button(ui, state.draft.len() >= 3, egui::Button::new("完成多边形"))
                .clicked()
        {
            state.regions.push(MaskRegion::Polygon {
                points: std::mem::take(&mut state.draft),
            });
        }
        ui.weak(format!("{} 个选区 · 右键拖动平移", state.regions.len()));
    }
}
