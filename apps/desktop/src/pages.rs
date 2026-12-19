pub(crate) mod remote;
pub(crate) mod storage;
use crate::{
    app::{BdmApp, Dialog},
    model::*,
    theme::*,
    widgets::*,
};
use eframe::egui::{self, vec2, Color32, RichText, Sense};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SettingsSection {
    #[default]
    Storage,
    Sources,
    Download,
    Viewing,
    Editing,
    Models,
}

impl SettingsSection {
    pub(crate) const ALL: [Self; 6] = [
        Self::Storage,
        Self::Sources,
        Self::Download,
        Self::Viewing,
        Self::Editing,
        Self::Models,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Storage => "存储",
            Self::Sources => "来源与账号",
            Self::Download => "下载",
            Self::Viewing => "查看",
            Self::Editing => "编辑与文本",
            Self::Models => "模型与关于",
        }
    }
}

#[derive(Default)]
pub(crate) struct SettingsUi {
    pub(crate) section: SettingsSection,
    pub(crate) root_error: Option<&'static str>,
    pub(crate) model_error: Option<&'static str>,
}

fn settings_nav_item(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 34.0));
    let response = ui.interact(
        rect,
        egui::Id::new(("bdm_settings_section", label)),
        Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    if selected {
        ui.painter().rect_filled(rect.shrink(1.0), 6.0, SOFT);
    } else if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect.shrink(1.0), 6.0, NAV);
    }
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect.shrink(1.0), 6.0, egui::Stroke::new(1.5_f32, ACCENT));
    }
    let color = if selected {
        ACCENT
    } else if response.hovered() {
        INK
    } else {
        MUTED
    };
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.5),
        color,
    );
    response
}

impl BdmApp {
    pub fn dashboard(&mut self, ui: &mut egui::Ui) {
        let count = self
            .ingest
            .pages
            .as_ref()
            .map_or(self.library.media.len(), |p| p.active.len());
        if let Some(pages) = &self.ingest.pages {
            let recent = pages
                .active
                .iter()
                .rev()
                .take(6)
                .copied()
                .collect::<Vec<_>>();
            if let Err(err) = self.cache_rows(&recent) {
                ui.colored_label(DANGER, err);
                return;
            }
        }
        let pending = self.ingest.pages.as_ref().map_or_else(
            || self.library.media.iter().filter(|m| !m.keep).count(),
            |p| p.pending_count(),
        );
        ui.columns(4, |cols| {
            let values = [
                count,
                self.library.artists.len(),
                self.library.characters.len(),
                pending,
            ];
            for (i, (title, kind)) in [
                ("图片", "image"),
                ("画师", "artist"),
                ("角色", "character"),
                ("待审核", "logs"),
            ]
            .iter()
            .enumerate()
            {
                if count_card(&mut cols[i], values[i], title, kind)
                    .on_hover_text(*title)
                    .clicked()
                {
                    match i {
                        1 => self.navigate(Page::Artist),
                        2 => self.navigate(Page::Character),
                        3 => self.open_global_gallery(Some(2)),
                        _ => self.open_global_gallery(None),
                    }
                }
            }
        });
        ui.add_space(28.0);
        let gap = 28.0;
        let viewport_height = crate::window_chrome::content_rect(ui.ctx()).height();
        let width = ui.available_width();
        let right = (width * 0.32).clamp(342.0, 380.0);
        let left = width - gap - right;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                vec2(left, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_width(left);
                    ui.horizontal(|ui| {
                        section(ui, "最近入库", "");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.demo
                                && !self.is_capture()
                                && tool_icon(ui, "trash", "回收站", false).clicked()
                            {
                                self.open_recycle(ui.ctx());
                            }
                            if tool_icon(ui, "forward", "查看全部图片", false).clicked() {
                                self.open_global_gallery(None);
                            }
                        });
                    });
                    ui.add_space(14.0);
                    if self.library.media.is_empty() {
                        egui::Frame::none()
                            .stroke(egui::Stroke::new(1.0_f32, LINE))
                            .rounding(8.0)
                            .show(ui, |ui| {
                                ui.set_width(left - 2.0);
                                empty(ui, "收藏你的第一位画师", "", "image");
                                ui.vertical_centered(|ui| {
                                    if primary(ui, "+ 添加画师").clicked() {
                                        self.navigate(Page::Artist);
                                        self.begin_add_collection();
                                    }
                                    ui.add_space(28.0);
                                });
                            });
                    } else {
                        let columns = if left >= 560.0 { 3 } else { 2 };
                        let cell = (left - 16.0 * (columns - 1) as f32) / columns as f32;
                        let height = (cell * 0.85)
                            .min(((viewport_height - 320.0) / 2.0).clamp(120.0, 210.0));
                        let ids: Vec<_> = self
                            .library
                            .media
                            .iter()
                            .rev()
                            .take(columns * 2)
                            .map(|m| m.id)
                            .collect();
                        let rows: Vec<_> = ids.chunks(columns).collect();
                        for (row_index, row) in rows.iter().enumerate() {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;
                                for id in *row {
                                    ui.allocate_ui_with_layout(
                                        vec2(cell, 0.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(cell, height),
                                                Sense::click(),
                                            );
                                            self.paint_media(ui, rect, *id);
                                            if response.hovered() || response.has_focus() {
                                                ui.painter().rect_stroke(
                                                    rect,
                                                    4.0,
                                                    egui::Stroke::new(
                                                        1.5_f32,
                                                        if response.has_focus() {
                                                            ACCENT
                                                        } else {
                                                            HOVER_LINE
                                                        },
                                                    ),
                                                );
                                            }
                                            let name = self.media_name(*id);
                                            response.widget_info(|| {
                                                egui::WidgetInfo::labeled(
                                                    egui::WidgetType::Button,
                                                    ui.is_enabled(),
                                                    &name,
                                                )
                                            });
                                            if response.on_hover_text(name).clicked() {
                                                self.open_media(*id);
                                            }
                                        },
                                    );
                                }
                            });
                            if row_index + 1 < rows.len() {
                                ui.add_space(12.0);
                            }
                        }
                    }
                },
            );
            ui.allocate_ui_with_layout(
                vec2(right, (viewport_height - 250.0).max(320.0)),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_width(right);
                    let top = ui.cursor().top();
                    egui::Frame::none()
                        .inner_margin(egui::Margin {
                            left: 20.0,
                            right: 0.0,
                            top: 0.0,
                            bottom: 0.0,
                        })
                        .show(ui, |ui| {
                            ui.set_width(right - 20.0);
                            section(ui, "任务", "");
                            ui.add_space(14.0);
                            self.task_cleanup_controls(ui);
                            let empty = !self
                                .ingest
                                .jobs
                                .iter()
                                .any(|job| !job.dismissed && job.state != "completed")
                                && !self.ingest_active()
                                && self.actionable_workflows().is_empty()
                                && !self.workflows.deferred_pairs
                                && self.pending_similarity_pairs().is_empty()
                                && !self.workflows.metadata_active
                                && !self.workflow_active();
                            egui::ScrollArea::vertical()
                                .id_salt("dashboard-tasks")
                                .auto_shrink([false, true])
                                .max_height((viewport_height - 500.0).clamp(220.0, 440.0))
                                .show(ui, |ui| {
                                    self.ingestion_status(ui);
                                    self.workflow_status(ui);
                                    if empty {
                                        icon_label(ui, "check", "暂无进行中的任务", "");
                                        ui.add_space(16.0);
                                    }
                                });
                            ui.add_space(24.0);
                            section(ui, "标注覆盖", "");
                            ui.add_space(16.0);
                            let counts = self
                                .ingest
                                .pages
                                .as_ref()
                                .map_or_else(|| self.library.coverage(), |p| p.coverage());
                            let total = counts[0];
                            for i in 0..4 {
                                let label = ["原始标签", "优化标签", "自然语言", "三份齐全"][i];
                                let hint = [
                                    "原始标签",
                                    "优化标签（含待确认结果）",
                                    "自然语言描述（含待确认结果）",
                                    "三份文本齐全（含待确认结果）",
                                ][i];
                                if coverage_bar(
                                    ui,
                                    counts[i],
                                    total,
                                    label,
                                    hint,
                                    ui.available_width(),
                                )
                                .clicked()
                                {
                                    self.open_global_gallery(Some([0, 5, 6, 7][i]));
                                }
                            }
                        });
                    ui.painter().vline(
                        ui.min_rect().left(),
                        top..=ui.min_rect().bottom(),
                        egui::Stroke::new(1.0_f32, LINE),
                    );
                },
            );
        });
    }

    pub fn api_page(&mut self, ui: &mut egui::Ui) {
        if self.prefs.profiles.is_empty() {
            empty(ui, "暂无配置", "", "api");
        }
        let mut remove = None;
        for (index, profile) in self.prefs.profiles.clone().iter().enumerate() {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let identity_width = (ui.available_width() - 320.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        vec2(identity_width, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.set_width(identity_width);
                            ui.add(
                                egui::Label::new(RichText::new(&profile.name).font(medium(15.0)))
                                    .truncate(),
                            )
                            .on_hover_text(&profile.name);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&profile.model).size(13.0).color(MUTED),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("移除").clicked() {
                            remove = Some(index);
                        }
                        if ui.button("编辑").clicked() {
                            self.begin_api_profile(Some(index));
                        }
                        ui.add_enabled(false, egui::Button::new("测试连接"))
                            .on_hover_text("保存不发起请求；可在优化弹窗中选择此配置执行任务。");
                    });
                });
                ui.add_space(8.0);
                ui.label(RichText::new(&profile.endpoint).size(13.0).color(MUTED));
                ui.label(
                    RichText::new(format!(
                        "批量发送：每次 {} 张图片",
                        profile.request.batch_size
                    ))
                    .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "超时 {} 秒  ·  {}  ·  {}",
                        profile.request.timeout_seconds,
                        profile.request.json_output.description(),
                        if profile.request.send_images {
                            "图片 + Danbooru 通用元数据"
                        } else {
                            "仅文本"
                        }
                    ))
                    .size(13.0)
                    .color(MUTED),
                );
                ui.label(
                    RichText::new(format!(
                        "最大并发 {}  ·  限流组：{}",
                        profile.concurrency,
                        if profile.group.is_empty() {
                            "独立配置"
                        } else {
                            &profile.group
                        }
                    ))
                    .size(13.0)
                    .color(MUTED),
                );
            });
            ui.add_space(12.0);
        }
        if let Some(index) = remove {
            match self.remove_api_profile(index) {
                Ok(()) => self.notify(ui.ctx(), "配置及密钥已移除。"),
                Err(error) => self.notify(ui.ctx(), &error),
            }
        }
    }

    pub fn logs_page(&mut self, ui: &mut egui::Ui) {
        self.workflow_history(ui);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for (i, label) in ["全部", "信息", "警告", "错误"].iter().enumerate() {
                    ui.selectable_value(&mut self.log_filter, i, *label);
                }
                search(ui, &mut self.query, "搜索日志…", 220.0);
                if let Some(path) = crate::diagnostics::desktop_log_path() {
                    if tool_icon(ui, "logs", "复制本机日志路径", false).clicked() {
                        ui.ctx().copy_text(path.to_string_lossy().into_owned());
                    }
                }
                ui.small("UTC");
            });
            ui.add_space(15.0);
            ui.separator();
            let entries: Vec<_> = self
                .logs
                .iter()
                .rev()
                .filter(|e| {
                    e.message.contains(&self.query)
                        && match self.log_filter {
                            1 => e.level == "INFO",
                            2 => e.level == "WARN",
                            3 => e.level == "ERROR",
                            _ => true,
                        }
                })
                .cloned()
                .collect();
            if entries.is_empty() {
                let label = if self.logs.is_empty() {
                    "暂无运行事件"
                } else {
                    "没有匹配的日志"
                };
                empty(ui, label, "", "logs");
            }
            for e in entries {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui(vec2(110.0, 30.0), |ui| {
                        ui.label(RichText::new(e.time).color(MUTED).size(13.0));
                    });
                    badge(
                        ui,
                        e.level,
                        match e.level {
                            "ERROR" => Color32::from_rgb(185, 74, 74),
                            "WARN" => AMBER,
                            _ => ACCENT,
                        },
                    );
                    ui.add(egui::Label::new(RichText::new(e.message).size(13.0)).wrap());
                });
                ui.separator();
            }
        });
    }

    pub fn settings_page(&mut self, ui: &mut egui::Ui) {
        #[cfg(test)]
        if self.ingest.reveal_original_setting {
            self.settings.section = SettingsSection::Viewing;
        }
        let nav_width = 160.0;
        let gap = 28.0;
        let content_width = (ui.available_width() - nav_width - gap).max(260.0);
        let row = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(
                vec2(nav_width, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_width(nav_width);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for item in SettingsSection::ALL {
                        let active = self.settings.section == item;
                        if settings_nav_item(ui, item.label(), active).clicked() {
                            self.settings.section = item;
                        }
                    }
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                vec2(content_width, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_width(content_width);
                    match self.settings.section {
                        SettingsSection::Storage => self.settings_storage_pane(ui),
                        SettingsSection::Sources => self.settings_sources_pane(ui),
                        SettingsSection::Download => self.settings_download_pane(ui),
                        SettingsSection::Viewing => self.settings_viewing_pane(ui),
                        SettingsSection::Editing => self.settings_editing_pane(ui),
                        SettingsSection::Models => self.settings_models_pane(ui),
                    }
                },
            );
        });
        let rect = row.response.rect;
        let divider_x = rect.left() + nav_width + 12.0;
        ui.painter().line_segment(
            [
                egui::pos2(divider_x, rect.top()),
                egui::pos2(divider_x, rect.bottom()),
            ],
            egui::Stroke::new(1.0_f32, LINE),
        );
    }

    fn settings_storage_pane(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("存储位置").size(14.0).strong());
        ui.add_space(10.0);
        if let Some(path) = &self.catalog.path {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("收藏记录").color(MUTED));
                ui.label(path.display().to_string());
            });
            ui.add_space(8.0);
        }
        let root_hint =
            "新写入使用的图库目录；修改后不会自动移动已有文件。按 Enter 或移开焦点自动保存。";
        ui.label("托管根目录").on_hover_text(root_hint);
        ui.add_space(4.0);
        let edit = ui
            .add_sized(
                [ui.available_width(), 36.0],
                egui::TextEdit::singleline(&mut self.root_draft)
                    .hint_text(crate::paths::library_directory().display().to_string())
                    .margin(vec2(12.0, 9.0)),
            )
            .on_hover_text(root_hint);
        if edit.changed() && self.settings.root_error.is_some() {
            let trimmed = self.root_draft.trim();
            if trimmed.is_empty() || std::path::Path::new(trimmed).is_absolute() {
                self.settings.root_error = None;
            }
        }
        if edit.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.root_draft.clone_from(&self.prefs.root);
                self.settings.root_error = None;
            } else {
                self.apply_root_draft();
            }
        }
        if let Some(error) = self.settings.root_error {
            ui.add_space(4.0);
            ui.colored_label(DANGER, error);
        }
        if !self.demo && !self.is_capture() {
            if self.catalog.path.is_some() {
                ui.add_space(18.0);
                ui.separator();
                ui.add_space(14.0);
                self.storage
                    .card(ui, self.catalog.path.as_deref(), &self.prefs.root);
            }
            ui.add_space(18.0);
            ui.separator();
            ui.add_space(14.0);
            self.remote.card(ui);
        }
    }

    fn settings_sources_pane(&mut self, ui: &mut egui::Ui) {
        self.gelbooru_source_selector(ui);
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        self.danbooru_settings_card(ui);
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        self.gelbooru_settings_card(ui);
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        self.modelscope_settings_card(ui);
    }

    fn settings_download_pane(&mut self, ui: &mut egui::Ui) {
        let hover = format!(
            "{} 默认 800 px。下载前筛选、下载后核验。修改用于新任务，继续旧任务沿用原阈值。",
            self.prefs.download_media.description()
        );
        ui.horizontal_wrapped(|ui| {
            ui.label("最小短边").on_hover_text(&hover);
            let drag = ui
                .add(
                    egui::DragValue::new(&mut self.minimum_short_side_draft)
                        .range(1..=bdm_domain::ingest::MAXIMUM_SHORT_SIDE)
                        .suffix(" px"),
                )
                .on_hover_text(&hover);
            if drag.changed() && self.minimum_short_side_draft != self.prefs.minimum_short_side {
                let _ = self.save_download_settings();
            }
        });
        ui.add_space(10.0);
        ui.checkbox(
            &mut self.prefs.flatten_transparency,
            "下载时将透明图片自动转为白底",
        )
        .on_hover_text("新建下载任务时生效；已下载文件不会被自动改写。关闭后保留原始透明通道。");
    }

    fn settings_viewing_pane(&mut self, ui: &mut egui::Ui) {
        let original = ui.checkbox(
            &mut self.prefs.auto_load_review_original,
            "审核时自动加载原图",
        );
        #[cfg(test)]
        {
            if std::mem::take(&mut self.ingest.reveal_original_setting) {
                original.scroll_to_me(Some(egui::Align::Center));
            }
            let hit = original.interact_rect.intersect(ui.clip_rect());
            self.ingest.original_setting_button =
                (original.enabled() && hit.is_positive()).then_some(hit);
        }
        original.on_hover_text(
            "默认使用缩略图。开启后，打开审核和切图自动加载原图；仍可手动切换。裁剪和修复选区映射到原图，保存修改原图；缩放和平移只改变视图。",
        );
    }

    fn settings_editing_pane(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.prefs.confirm_image_edits, "局部修复后二次确认")
            .on_hover_text(
                "开启后局部修复先预览再保存；关闭后直接保存。裁剪在图片下方确认，原图另行保留。",
            );
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        ui.label(RichText::new("文本姓名格式").size(14.0).strong())
            .on_hover_text(
                "画师名和角色名不发送给 AI；本地合并到标签与自然语言，按「画师 → 角色 → 描述」排列，下划线转为空格。",
            );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("画师名")
                .on_hover_text("可选 @name、name 或 artist:name。");
            egui::ComboBox::from_id_salt("artist_tag_format")
                .selected_text(self.prefs.artist_tag_format.artist_label())
                .show_ui(ui, |ui| {
                    for format in [
                        ProtectedTagFormat::At,
                        ProtectedTagFormat::Plain,
                        ProtectedTagFormat::Typed,
                    ] {
                        ui.selectable_value(
                            &mut self.prefs.artist_tag_format,
                            format,
                            format.artist_label(),
                        );
                    }
                });
            ui.add_space(12.0);
            ui.label("角色名")
                .on_hover_text("可选 name 或 character:name。");
            egui::ComboBox::from_id_salt("character_tag_format")
                .selected_text(self.prefs.character_tag_format.character_label())
                .show_ui(ui, |ui| {
                    for format in [ProtectedTagFormat::Plain, ProtectedTagFormat::Typed] {
                        ui.selectable_value(
                            &mut self.prefs.character_tag_format,
                            format,
                            format.character_label(),
                        );
                    }
                });
        });
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("角色关系设置")
                .on_hover_text("管理角色主名与别名／形态映射规则。")
                .clicked()
            {
                self.dialog = Some(Dialog::CharacterRelations);
            }
        });
    }

    fn settings_models_pane(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("视觉模型").size(14.0).strong());
        ui.add_space(10.0);
        let model_hint =
            "留空默认跟随托管根目录下的 models/；自定义时需填写绝对路径。按 Enter 或移开焦点自动保存。";
        ui.label("模型目录").on_hover_text(model_hint);
        ui.add_space(4.0);
        let edit = ui
            .add_sized(
                [ui.available_width(), 36.0],
                egui::TextEdit::singleline(&mut self.model_draft)
                    .hint_text("默认跟随托管根目录 models/")
                    .margin(vec2(10.0, 9.0)),
            )
            .on_hover_text(model_hint);
        if edit.changed() && self.settings.model_error.is_some() {
            let trimmed = self.model_draft.trim();
            if trimmed.is_empty() || std::path::Path::new(trimmed).is_absolute() {
                self.settings.model_error = None;
            }
        }
        if edit.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.model_draft.clone_from(&self.prefs.model_path);
                self.settings.model_error = None;
            } else {
                self.apply_model_draft();
            }
        }
        if let Some(error) = self.settings.model_error {
            ui.add_space(4.0);
            ui.colored_label(DANGER, error);
        }
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let can_download = !self.workflow_active() && !self.demo && !self.is_capture();
            if ui
                .add_enabled(can_download, egui::Button::new("下载模型"))
                .clicked()
            {
                if let Err(e) = self.start_model_download(ui.ctx()) {
                    self.workflows.error = Some(e);
                }
            }
            ui.label(
                RichText::new(self.model_directory().display().to_string())
                    .size(12.0)
                    .color(MUTED),
            );
        });
        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Booru Dataset Manager").size(14.0).strong());
            ui.label(RichText::new("v0.1.0").color(MUTED));
        });
    }

    pub(crate) fn apply_root_draft(&mut self) {
        let trimmed = self.root_draft.trim().to_owned();
        if !trimmed.is_empty() && !std::path::Path::new(&trimmed).is_absolute() {
            self.settings.root_error = Some("请填写绝对路径，例如 D:\\BooruLibrary。");
            return;
        }
        self.settings.root_error = None;
        let next = if trimmed.is_empty() {
            crate::paths::library_directory().display().to_string()
        } else {
            trimmed
        };
        self.root_draft.clone_from(&next);
        if self.prefs.root != next {
            self.prefs.root = next;
            self.log("INFO", "已保存工作空间路径偏好，未移动任何文件。");
        }
    }

    pub(crate) fn apply_model_draft(&mut self) {
        let trimmed = self.model_draft.trim().to_owned();
        if !trimmed.is_empty() && !std::path::Path::new(&trimmed).is_absolute() {
            self.settings.model_error = Some("模型目录需要使用绝对路径。");
            return;
        }
        self.settings.model_error = None;
        self.model_draft.clone_from(&trimmed);
        if self.prefs.model_path != trimmed {
            self.prefs.model_path = trimmed;
            self.log("INFO", "已保存模型目录偏好。");
        }
    }

    pub fn save_download_settings(&mut self) -> Result<(), &'static str> {
        if !bdm_domain::ingest::valid_minimum_short_side(self.minimum_short_side_draft) {
            return Err("最小短边必须在 1–16384 像素之间。");
        }
        self.prefs.minimum_short_side = self.minimum_short_side_draft;
        self.log(
            "INFO",
            &format!("已保存下载最小短边：{} px。", self.prefs.minimum_short_side),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_status_cards_are_global_on_dashboard_and_absent_from_collection_pages() {
        fn texts(shape: &egui::Shape, result: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => result.push(text.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        texts(shape, result);
                    }
                }
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.ingest.jobs = vec![bdm_domain::ingest::IngestJob {
            training_master_only: false,
            pixiv_max_works: None,
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            source_mode: bdm_domain::sources::DownloadSource::Automatic,
            primary_before_id: None,
            fallback_reason: None,
            dismissed: false,
            id: 11,
            collection_id: 1,
            tag: "dashboard_download_fixture".into(),
            root: Default::default(),
            minimum_short_side: 800,
            flatten_transparency: true,
            before_id: None,
            state: "interrupted".into(),
            progress: Default::default(),
            error: None,
            failed_posts: vec![],
        }];
        app.workflows.jobs = ["dedup", "optimize", "export"]
            .into_iter()
            .enumerate()
            .map(|(index, kind)| bdm_infrastructure::workflows::WorkflowJob {
                id: index as i64 + 1,
                kind: kind.into(),
                ids: vec![3, 8],
                state: "paused".into(),
                ..Default::default()
            })
            .collect();
        let optimize = app
            .workflows
            .jobs
            .iter_mut()
            .find(|job| job.kind == "optimize")
            .unwrap();
        optimize.mode = "caption".into();
        optimize.cursor = 2;
        optimize.deferred = vec![3, 8];
        optimize.accepted.insert(9999); // Results outside this scope are not successes.
        optimize.error = Some("API content_filter：未生成成功".into());
        let source = app.library.media.clone();
        for page in [Page::Dashboard, Page::Artist, Page::Character] {
            for gallery in [false, true] {
                if page == Page::Dashboard && gallery {
                    continue;
                }
                app.prefs.page = page;
                app.gallery = gallery;
                app.context = if gallery {
                    app.library.collections(page).first().map(|c| c.id)
                } else {
                    None
                };
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1440.0, 960.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            if page == Page::Dashboard {
                                app.dashboard(ui);
                            } else if gallery {
                                app.gallery_page(ui);
                            } else {
                                app.collections_page(ui);
                            }
                        });
                    },
                );
                let mut visible = Vec::new();
                for shape in output.shapes {
                    texts(&shape.shape, &mut visible);
                }
                for label in [
                    "图片下载",
                    "dashboard_download_fixture",
                    "已中断",
                    "已暂停",
                    "去重",
                    "文本优化",
                    "导出",
                    "自然语言",
                    "成功 0 / 2",
                    "待重试 2",
                    "最近失败：API content_filter：未生成成功",
                ] {
                    assert_eq!(
                        visible.iter().any(|text| text == label),
                        page == Page::Dashboard,
                        "task label {label} on {page:?} gallery={gallery}"
                    );
                }
                assert_eq!(app.ingest.jobs.len(), 1);
                assert_eq!(app.workflows.jobs.len(), 3);
                assert!(app.workflows.jobs.iter().all(|job| job.state == "paused"
                    && job.cursor == if job.kind == "optimize" { 2 } else { 0 }));
                assert_eq!(app.library.media, source);
            }
        }
    }

    #[test]
    fn every_page_renders_at_supported_sizes() {
        for size in [[1050.0, 720.0], [1440.0, 960.0]] {
            for page in Page::ALL {
                let ctx = egui::Context::default();
                crate::theme::setup(&ctx);
                let mut prefs = Preferences::default();
                prefs.normalize();
                prefs.page = page;
                let mut app = BdmApp::from_preferences(prefs, true, None);
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(size[0], size[1]),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        app.shell(ctx);
                    },
                );
                assert!(!output.shapes.is_empty(), "empty page: {page:?}");
            }
        }
    }

    #[test]
    fn expanded_navigation_dashboard_geometry_stays_stable_across_frames() {
        fn shape_bounds(shapes: &[egui::epaint::ClippedShape]) -> Vec<(i32, i32, i32, i32)> {
            shapes
                .iter()
                .map(|s| {
                    let r = s.shape.visual_bounding_rect();
                    (
                        (r.min.x * 10.0).round() as i32,
                        (r.min.y * 10.0).round() as i32,
                        (r.max.x * 10.0).round() as i32,
                        (r.max.y * 10.0).round() as i32,
                    )
                })
                .collect()
        }

        for size in [[1278.0, 752.0], [1050.0, 720.0], [1440.0, 960.0]] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            ctx.data_mut(|d| {
                d.insert_persisted(egui::Id::new("bdm_workspace_rail_expanded"), true);
            });
            let mut prefs = Preferences::default();
            prefs.normalize();
            prefs.page = Page::Dashboard;
            let mut app = BdmApp::from_preferences(prefs, true, None);
            let mut settled = None;
            for frame in 0..6 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(size[0], size[1]),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        crate::window_chrome::show(ctx);
                        app.shell(ctx);
                    },
                );
                let bounds = shape_bounds(&output.shapes);
                if frame >= 2 {
                    if let Some(expected) = &settled {
                        assert_eq!(&bounds, expected, "layout jitter at {size:?} frame {frame}");
                    } else {
                        settled = Some(bounds);
                    }
                }
            }
        }
    }

    #[test]
    fn settings_categories_isolate_panes_autosave_paths_and_omit_dead_update_button() {
        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => {
                    for item in shapes {
                        collect_texts(item, out);
                    }
                }
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        for (section, marker, excluded) in [
            (SettingsSection::Storage, "托管根目录", "最小短边"),
            (SettingsSection::Sources, "图片来源", "托管根目录"),
            (SettingsSection::Download, "最小短边", "图片来源"),
            (SettingsSection::Viewing, "审核时自动加载原图", "最小短边"),
            (SettingsSection::Editing, "角色关系设置", "视觉模型"),
            (
                SettingsSection::Models,
                "Booru Dataset Manager",
                "角色关系设置",
            ),
        ] {
            app.settings.section = section;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1280.0, 800.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.settings_page(ui));
                },
            );
            let mut visible = Vec::new();
            for item in output.shapes {
                collect_texts(&item.shape, &mut visible);
            }
            for nav in SettingsSection::ALL {
                assert!(visible.iter().any(|t| t == nav.label()));
            }
            assert!(
                visible.iter().any(|t| t == marker),
                "missing {marker} in {section:?}: {visible:?}"
            );
            assert!(
                !visible.iter().any(|t| t == excluded),
                "unexpected {excluded} in {section:?}"
            );
            assert!(!visible.iter().any(|t| t == "检查更新"));
        }

        let original_root = app.prefs.root.clone();
        app.root_draft = "relative/folder".into();
        app.apply_root_draft();
        assert!(app.settings.root_error.is_some());
        assert_eq!(app.prefs.root, original_root);

        let temp = tempfile::tempdir().unwrap();
        let next_root = temp.path().join("library").display().to_string();
        app.root_draft = format!("  {next_root}  ");
        app.apply_root_draft();
        assert!(app.settings.root_error.is_none());
        assert_eq!(app.prefs.root, next_root);

        app.model_draft = "relative-models".into();
        app.apply_model_draft();
        assert!(app.settings.model_error.is_some());
        assert!(app.prefs.model_path.is_empty());

        let next_models = temp.path().join("models").display().to_string();
        app.model_draft = next_models.clone();
        app.apply_model_draft();
        assert!(app.settings.model_error.is_none());
        assert_eq!(app.prefs.model_path, next_models);
    }
}
