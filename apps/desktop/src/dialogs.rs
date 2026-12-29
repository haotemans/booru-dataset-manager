use crate::{
    app::{BdmApp, Dialog},
    model::*,
    theme::*,
    widgets::*,
};
use eframe::egui::{self, vec2, Color32, RichText, Sense};

impl BdmApp {
    pub(crate) fn finish_media_exit(&mut self, id: usize) {
        self.clear_review_original();
        self.media_review.reset_canvas();
        if !matches!(self.dialog, Some(Dialog::Media(_))) {
            self.end_review_session();
        }
        self.image_editor.discard();
        if self.dialog.is_none()
            && (self.demo || self.is_capture())
            && !self.pending_deletion.is_empty()
        {
            self.open_deletion_review(Some(id));
        }
        self.form_error.clear();
    }

    pub fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        // Keep the original image and its draft bound together while the user decides.
        // Never feed navigation shortcuts or clicks through the confirmation to the canvas.
        if let Some((from, next)) = self.image_editor.pending_exit.take() {
            if matches!(dialog, Dialog::Media(id) if from == id) {
                self.confirm_editor_exit(ctx, from, next);
                return;
            }
        }
        let title = match &dialog {
            Dialog::Add => {
                if self.catalog.kind == Some(bdm_domain::catalog::CollectionKind::Query) {
                    "添加标签合集"
                } else {
                    match self.prefs.page {
                        Page::Downloads => "添加标签合集",
                        Page::Artist => "添加画师",
                        _ => "添加角色",
                    }
                }
            }
            Dialog::Action(kind) => kind,
            Dialog::Profile(_) => "API 配置",
            Dialog::ImageUpload(_) => "确认发送图片",
            Dialog::CharacterRelations => "角色关系设置",
            Dialog::Similarity => "去重审核",
            Dialog::Media(_) => "图片审核",
            Dialog::Recycle => "回收站",
            Dialog::Delete { .. } => {
                if self.demo || self.is_capture() {
                    "确认删除示例"
                } else if self.media_review.recycle.reviewed {
                    "核对本批待删除图片"
                } else {
                    "移入回收站"
                }
            }
            Dialog::DeleteCollections(scope) => match scope.page {
                Page::Downloads => "删除下载查询",
                Page::Artist => "删除画师",
                _ => "删除角色",
            },
        };
        egui::Area::new("dialog_backdrop".into())
            .order(egui::Order::Middle)
            .fixed_pos(crate::window_chrome::content_rect(ctx).min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(
                    crate::window_chrome::content_rect(ctx).size(),
                    Sense::click_and_drag(),
                );
                ui.painter().rect_filled(
                    rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(15, 23, 42, 24),
                );
            });
        let mut open = true;
        let mut close = false;
        if matches!(dialog, Dialog::Similarity) {
            close = self.show_similarity_review(ctx);
        } else if let Dialog::Media(id) = &dialog {
            close = self.show_media_review(ctx, *id);
        } else {
            egui::Window::new(title)
                .id(egui::Id::new(match &dialog {
                    Dialog::Add => "add_dialog",
                    Dialog::Action(_) => "action_dialog",
                    Dialog::Profile(_) => "profile_dialog",
                    Dialog::ImageUpload(_) => "image_upload_dialog",
                    Dialog::CharacterRelations => "character_relations_dialog",
                    Dialog::Similarity => "similarity_review_dialog",
                    Dialog::Media(_) => "media_dialog",
                    Dialog::Recycle => "recycle_dialog",
                    Dialog::Delete { .. } => "delete_dialog",
                    Dialog::DeleteCollections(_) => "delete_collections_dialog",
                }))
                .order(egui::Order::Foreground)
                .open(&mut open)
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .frame(card().inner_margin(24.0))
                .default_width(if matches!(dialog, Dialog::Media(_)) {
                    690.0
                } else if matches!(dialog, Dialog::CharacterRelations) {
                    600.0
                } else {
                    460.0
                })
                .anchor(egui::Align2::CENTER_CENTER, vec2(36.0, 0.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).font(medium(18.0)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, "close", "关闭", false).clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(8.0);
                    close |= match &dialog {
                        Dialog::Add => self.add_dialog(ui),
                        Dialog::Profile(index) => {
                            egui::ScrollArea::vertical()
                                .max_height((ctx.screen_rect().height() - 150.0).max(200.0))
                                .show(ui, |ui| self.profile_dialog(ui, *index))
                                .inner
                        }
                        Dialog::ImageUpload(scope) => self.image_upload_dialog(ui, scope),
                        Dialog::CharacterRelations => self.character_relations_dialog(ui),
                        Dialog::Action(kind) => self.action_dialog(ui, kind),
                        Dialog::Media(_) => unreachable!(),
                        Dialog::Similarity => unreachable!(),
                        Dialog::Recycle => self.recycle_dialog(ui),
                        Dialog::Delete { return_media } => self.deletion_dialog(ui, *return_media),
                        Dialog::DeleteCollections(scope) => {
                            self.collection_deletion_dialog(ui, scope)
                        }
                    };
                    ui.add_space(8.0);
                });
        }
        if !self.original_source_popup_visible() && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            close = true;
        }
        if (matches!(dialog, Dialog::Delete { .. } | Dialog::Recycle)
            && self.media_review.recycle.busy())
            || (matches!(dialog, Dialog::Similarity) && self.similarity_review.is_saving())
        {
            close = false;
            open = true;
        }
        if open && !close && self.dialog.is_none() {
            self.dialog = Some(dialog);
        } else {
            if matches!(&dialog, Dialog::Action(_)) {
                self.reset_export_check();
                self.workflows.export_full = false;
            }
            if matches!(&dialog, Dialog::Add) {
                self.cancel_tag_lookup();
                if self.catalog.edit_credentials {
                    self.danbooru.api_key.clear();
                    self.danbooru.error = None;
                    self.catalog.edit_credentials = false;
                }
            }
            if matches!(&dialog, Dialog::Profile(_)) {
                self.api_profiles.key_draft.clear();
                self.api_profiles.load_error = None;
            }
            if let Dialog::Media(id) = dialog {
                if self.image_editor.has_draft(id) {
                    self.image_editor.pending_exit = Some((id, self.dialog.take()));
                    self.dialog = Some(Dialog::Media(id));
                    ctx.request_repaint();
                    return;
                }
                self.finish_media_exit(id);
            }
            if let Dialog::Delete { return_media } = dialog {
                // X and Escape have exactly the same non-destructive behavior as Cancel.
                if self.dialog.is_none() && !self.media_review.recycle.applied {
                    self.cancel_deletion(return_media);
                }
                self.media_review.recycle = Default::default();
            }
            if matches!(dialog, Dialog::Similarity) {
                self.similarity_review.release();
            }
            self.form_error.clear();
        }
    }

    fn download_query_dialog(&mut self, ui: &mut egui::Ui) -> bool {
        ui.set_min_width(460.0);
        ui.set_max_width(460.0);
        ui.label("来源标签组合");
        ui.add_space(8.0);
        ui.add_sized(
            [460.0, 38.0],
            egui::TextEdit::singleline(&mut self.input_tag)
                .hint_text("official_art zenless_zone_zero")
                .margin(vec2(12.0, 10.0)),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            icon_label(
                ui,
                "tag",
                "空格分隔",
                "多个完整标签须同时满足；支持标签内的冒号，不支持搜索操作符、通配符或排除词。",
            );
            icon_label(
                ui,
                "artist",
                "画师页合集",
                "整批图片统一审核、裁剪、优化和导出；每张图片保留真实画师信息。",
            );
            hint(
                ui,
                "保存不联网；下载沿用来源账号与权限，已有图片直接复用，任务进度显示在总览。",
            );
        });
        ui.add_space(20.0);
        let mut choice = None;
        ui.horizontal(|ui| {
            let enabled = !self.demo && !self.is_capture() && self.catalog.repository.is_some();
            if ui
                .add_enabled(enabled, egui::Button::new("保存合集"))
                .clicked()
            {
                choice = Some(false);
            }
            if ui
                .add_enabled_ui(enabled, |ui| primary(ui, "保存并下载"))
                .inner
                .clicked()
            {
                choice = Some(true);
            }
        });
        if let Some(download) = choice {
            match self.save_download_query() {
                Ok(_) => {
                    if download {
                        if let Err(error) = self.start_ingest(ui.ctx(), None) {
                            self.notify(
                                ui.ctx(),
                                &format!("合集已加入画师页，下载未启动：{error}"),
                            );
                            return true;
                        }
                        self.notify(ui.ctx(), "合集已加入画师页，下载进度在总览查看");
                    } else {
                        self.notify(ui.ctx(), "合集已加入画师页，点击卡片进入图库审核");
                    }
                    return true;
                }
                Err(error) => self.form_error = error,
            }
        }
        if !self.form_error.is_empty() {
            ui.add(
                egui::Label::new(RichText::new(&self.form_error).color(AMBER).size(13.0)).wrap(),
            );
        }
        false
    }

    fn add_dialog(&mut self, ui: &mut egui::Ui) -> bool {
        if self.prefs.page == Page::Artist {
            use bdm_domain::catalog::CollectionKind;
            ui.horizontal(|ui| {
                for (kind, label) in [
                    (CollectionKind::Artist, "画师"),
                    (CollectionKind::Query, "标签合集"),
                ] {
                    if ui
                        .selectable_label(self.catalog.kind == Some(kind), label)
                        .clicked()
                        && self.catalog.kind != Some(kind)
                    {
                        self.cancel_tag_lookup();
                        self.catalog.kind = Some(kind);
                        self.input_tag.clear();
                        self.form_error.clear();
                    }
                }
            });
            ui.add_space(12.0);
        }
        if self.prefs.page == Page::Downloads
            || self.catalog.kind == Some(bdm_domain::catalog::CollectionKind::Query)
        {
            return self.download_query_dialog(ui);
        }
        ui.set_min_width(460.0);
        ui.set_max_width(460.0);
        ui.label(format!("来源 Tag · {}", self.prefs.download_source.label()));
        ui.add(
            egui::Label::new(
                RichText::new(self.tag_lookup_account_label())
                    .color(MUTED)
                    .size(12.0),
            )
            .wrap(),
        );
        ui.add_space(8.0);
        let hint = if self.prefs.page == Page::Artist {
            "artist_tag"
        } else {
            "character_(copyright)"
        };
        let changed = ui
            .add_enabled_ui(!self.tag_lookup_pending(), |ui| {
                ui.add_sized(
                    [460.0, 38.0],
                    egui::TextEdit::singleline(&mut self.input_tag)
                        .hint_text(hint)
                        .margin(vec2(12.0, 10.0)),
                )
            })
            .inner
            .changed();
        if changed {
            self.catalog.suggestions.clear();
            self.catalog.found = None;
            self.catalog.lookup_error = None;
            self.form_error.clear();
        }
        ui.add_space(14.0);
        if self.demo {
            ui.label(
                RichText::new("示例预览不查询远程 Tag，也不写入本地收藏。")
                    .color(MUTED)
                    .size(13.0),
            );
        }
        if ui
            .add_enabled_ui(
                !self.tag_lookup_pending() && !self.demo && !self.is_capture(),
                |ui| primary(ui, "查询 Tag"),
            )
            .inner
            .clicked()
        {
            if let Err(error) = self.start_tag_lookup(ui.ctx()) {
                self.form_error = error;
            }
        }
        if self.tag_lookup_pending() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("正在查询 {}…", self.tag_lookup_source_label()));
            });
        }
        if let Some(tag) = &self.catalog.found {
            ui.add_space(12.0);
            ui.label(&tag.name);
            ui.label(format!(
                "{} · {} · API 总数 {} · 本地图片 0",
                self.tag_lookup_source_label(),
                if tag.category == 1 {
                    "画师"
                } else {
                    "角色"
                },
                tag.post_count
            ));
            ui.label(
                RichText::new("确认后保存收藏；选择卡片或进入图库即可下载图片。")
                    .color(MUTED)
                    .size(13.0),
            );
            if ui
                .add_enabled_ui(!self.demo && !self.is_capture(), |ui| {
                    primary(ui, "确认添加")
                })
                .inner
                .clicked()
            {
                match self.save_found_collection() {
                    Ok(created) => {
                        self.notify(
                            ui.ctx(),
                            if created {
                                "已添加到本地收藏"
                            } else {
                                "已在本地收藏中"
                            },
                        );
                        return true;
                    }
                    Err(error) => self.form_error = error,
                }
            }
        }
        if !self.form_error.is_empty() {
            ui.add(
                egui::Label::new(RichText::new(&self.form_error).color(AMBER).size(13.0)).wrap(),
            );
            let from_gelbooru = self.catalog.lookup_provider
                == Some(bdm_domain::sources::SourceProvider::Gelbooru)
                || self.catalog.lookup_error == Some(bdm_ports::CatalogError::GelbooruCredentials);
            if from_gelbooru {
                if matches!(
                    self.catalog.lookup_error,
                    Some(
                        bdm_ports::CatalogError::GelbooruCredentials
                            | bdm_ports::CatalogError::Authentication
                            | bdm_ports::CatalogError::Credentials
                    )
                ) && tool_button(ui, "settings", "打开 Gelbooru 来源设置", false).clicked()
                {
                    self.open_settings_section(crate::pages::SettingsSection::Sources);
                    return true;
                }
                ui.hyperlink_to("在浏览器中检查 Gelbooru", "https://gelbooru.com/");
            }
            if !from_gelbooru
                && matches!(
                    self.catalog.lookup_error,
                    Some(
                        bdm_ports::CatalogError::Authentication
                            | bdm_ports::CatalogError::Credentials
                    )
                )
            {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if tool_button(ui, "lock", "修改凭据", false).clicked() {
                        self.catalog.edit_credentials = !self.catalog.edit_credentials;
                        self.danbooru.api_key.clear();
                    }
                    if ui
                        .add_enabled_ui(
                            !self.tag_lookup_pending() && !self.demo && !self.is_capture(),
                            |ui| tool_button(ui, "refresh", "不使用账号重试", false),
                        )
                        .inner
                        .clicked()
                    {
                        self.catalog.anonymous = true;
                        if let Err(error) = self.start_tag_lookup(ui.ctx()) {
                            self.form_error = error;
                        }
                    }
                });
            }
            if !from_gelbooru
                && matches!(
                    self.catalog.lookup_error,
                    Some(
                        bdm_ports::CatalogError::WebsiteVerification
                            | bdm_ports::CatalogError::AccessDenied
                    )
                )
            {
                ui.add_space(8.0);
                ui.hyperlink_to(
                    format!("在浏览器中检查 {}", self.tag_lookup_source_label()),
                    self.prefs.download_source.danbooru_base_url(),
                );
            }
        }
        if !self.catalog.suggestions.is_empty() {
            ui.add_space(10.0);
            ui.add(
                egui::Label::new(
                    RichText::new("相近标签 · 请确认是同一画师／角色后选择")
                        .size(13.0)
                        .color(MUTED),
                )
                .wrap(),
            );
            for candidate in self.catalog.suggestions.clone() {
                if ui
                    .button(format!(
                        "{} · {} · {} 张",
                        candidate.provider.label(),
                        candidate.name,
                        candidate.post_count
                    ))
                    .clicked()
                {
                    if let Err(error) = self.select_tag_suggestion(&candidate) {
                        self.form_error = error;
                    }
                }
            }
        }
        if self.catalog.edit_credentials {
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            self.danbooru_recovery_form(ui);
        }
        false
    }

    fn profile_dialog(&mut self, ui: &mut egui::Ui, index: Option<usize>) -> bool {
        form_field(
            ui,
            "配置名称",
            &mut self.profile_draft.name,
            "例如：本地文本服务",
        );
        form_field(
            ui,
            "服务基础地址",
            &mut self.profile_draft.endpoint,
            "https://api.example.com/v1",
        );
        ui.label(RichText::new("API Key").size(13.0));
        ui.horizontal(|ui| {
            let saved = self.api_profiles.key_saved;
            ui.add_sized(
                [if saved { 412.0 } else { 460.0 }, 36.0],
                egui::TextEdit::singleline(&mut self.api_profiles.key_draft)
                    .password(true)
                    .hint_text(if saved {
                        "已保存，留空保留"
                    } else {
                        "粘贴 API Key；无需认证可留空"
                    })
                    .margin(vec2(10.0, 8.0)),
            )
            .on_hover_text("密钥保存在 Windows 凭据管理器，不写入普通配置文件。");
            if saved && icon_button(ui, "trash", "移除当前配置的密钥", false).clicked() {
                match self.clear_api_profile_key() {
                    Ok(()) => self.form_error.clear(),
                    Err(error) => self.form_error = error,
                }
            }
        });
        ui.add_space(4.0);
        form_field(
            ui,
            "模型名称",
            &mut self.profile_draft.model,
            "填写服务支持的模型 ID",
        );
        form_field(
            ui,
            "限流组（可选）",
            &mut self.profile_draft.group,
            "留空时独立限流",
        );
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("批量发送").strong());
                egui::ComboBox::from_id_salt("api_batch_size")
                    .selected_text(format!(
                        "{} 张 / 请求",
                        self.profile_draft.request.batch_size
                    ))
                    .show_ui(ui, |ui| {
                        for size in 1..=8 {
                            ui.selectable_value(
                                &mut self.profile_draft.request.batch_size,
                                size,
                                format!("{} 张图片", size),
                            );
                        }
                    });
            });
            hint(ui, "每次请求发送的图片数量，不改变最大并发。");
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("最大并发");
            ui.add(egui::DragValue::new(&mut self.profile_draft.concurrency).range(1..=16));
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("超时");
            ui.add(
                egui::DragValue::new(&mut self.profile_draft.request.timeout_seconds)
                    .range(10..=600)
                    .suffix(" 秒"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("网络重试");
            ui.add(
                egui::DragValue::new(&mut self.profile_draft.request.transport_retries)
                    .range(0..=3)
                    .suffix(" 次"),
            );
            hint(
                ui,
                "仅重试连接失败、超时或服务端暂时故障，不重复提交被拒绝的内容。",
            );
        });
        ui.horizontal(|ui| {
            ui.label("JSON 输出");
            egui::ComboBox::from_id_salt("json_output_mode")
                .selected_text(self.profile_draft.request.json_output.description())
                .show_ui(ui, |ui| {
                    for mode in [
                        bdm_config::JsonOutputMode::JsonObject,
                        bdm_config::JsonOutputMode::JsonSchema,
                        bdm_config::JsonOutputMode::PromptOnly,
                    ] {
                        ui.selectable_value(
                            &mut self.profile_draft.request.json_output,
                            mode,
                            mode.description(),
                        );
                    }
                });
        });
        ui.add_space(8.0);
        ui.checkbox(
            &mut self.profile_draft.request.send_images,
            "发送图片 + 标签",
        )
        .on_hover_text("发送图片及 Danbooru 通用视觉标签用于优化。每次发送前仍需确认图片范围。");
        ui.add_enabled_ui(self.profile_draft.request.send_images, |ui| {
            ui.horizontal(|ui| {
                ui.label("最长边");
                ui.add(
                    egui::DragValue::new(&mut self.profile_draft.request.image_max_edge)
                        .range(64..=bdm_config::AI_IMAGE_MAX_EDGE)
                        .suffix(" px"),
                );
                ui.label("JPEG 质量");
                ui.add(
                    egui::DragValue::new(&mut self.profile_draft.request.jpeg_quality)
                        .range(40..=95),
                );
            });
        });
        icon_label(ui, "image", "等比预处理", "仅在内存中等比例缩小，不放大小图；最长边不超过 1024 px，单图 JPEG 不超过 1 MiB。原文件不修改。");
        ui.checkbox(&mut self.profile_draft.request.use_cache, "复用历史结果")
            .on_hover_text("相同图片、元数据和提示词复用历史优化结果；关闭后重新调用 API。");
        ui.add_space(10.0);
        ui.collapsing("V4 联合视觉标注 · 系统提示词", |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.profile_draft.request.caption_system_prompt)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY),
            );
            if tool_button(ui, "reset", "恢复 V4 默认提示词", false).clicked() {
                self.profile_draft.request.caption_system_prompt =
                    bdm_config::DEFAULT_CAPTION_SYSTEM_PROMPT.into();
            }
        });
        ui.add_space(12.0);
        if primary(ui, "保存配置").clicked() {
            match self.save_api_profile(index) {
                Ok(()) => {
                    self.notify(ui.ctx(), "配置已保存，尚未验证连接。");
                    return true;
                }
                Err(error) => self.form_error = error,
            }
        }
        if let Some(error) = &self.api_profiles.load_error {
            ui.label(RichText::new(error).color(AMBER).size(13.0));
        }
        if !self.form_error.is_empty() {
            ui.label(RichText::new(&self.form_error).color(AMBER).size(13.0));
        }
        false
    }

    fn export_text_options(&mut self, ui: &mut egui::Ui) {
        use bdm_infrastructure::export::full::Text;
        let previous = self.action_mode;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
            let width = (ui.available_width() - 12.0) / 3.0;
            for row in [
                [Text::Tags, Text::Caption, Text::Style],
                [Text::Short, Text::Long, Text::Bbox],
                [Text::Core, Text::MixedShort, Text::MixedLong],
            ] {
                ui.horizontal(|ui| {
                    for mode in row {
                        let selected = self.action_mode == mode as usize;
                        let label = RichText::new(mode.label()).size(13.0).color(if selected {
                            ACCENT
                        } else {
                            INK
                        });
                        let edge = if selected { ACCENT } else { LINE };
                        let button = egui::Button::new(label)
                            .fill(if selected { SOFT } else { PANEL })
                            .stroke(egui::Stroke::new(1.0_f32, edge))
                            .rounding(6.0);
                        if ui.add_sized([width, 32.0], button).clicked() {
                            self.action_mode = mode as usize;
                        }
                    }
                });
            }
        });
        if previous != self.action_mode {
            self.reset_export_check();
            self.workflows.error = None;
        }
        let Some(mode) = Text::ALL.get(self.action_mode) else {
            return;
        };
        ui.add_space(6.0);
        let hint = match mode {
            Text::Bbox => {
                self.workflows.export_multires = false;
                "全局描述和每个人物框的完整描述写入同一个 TXT。仅支持原尺寸或 Full。"
            }
            Text::Core => "画师、角色和核心视觉标签。缺少核心标签时跳过。",
            Text::MixedShort | Text::MixedLong => {
                "核心标签与对应的互补描述一起导出。缺少任一项时跳过。"
            }
            Text::Style => "画师、角色及画风标签与画风描述。支持已核对的历史画风记录。",
            Text::Short | Text::Long => "使用独立生成的完整描述。缺失时跳过，不截取原有自然语言。",
            Text::Caption => "导出已有的完整自然语言正文。",
            Text::Tags => "导出已完成的优化标签。",
        };
        ui.label(RichText::new(hint).size(12.0).color(MUTED));
    }

    fn export_options(&mut self, ui: &mut egui::Ui) {
        use bdm_infrastructure::export::full::Text;
        ui.spacing_mut().item_spacing.y = 4.0;
        section(ui, "文本", "");
        self.export_text_options(ui);
        ui.add_space(10.0);
        section(ui, "图片", "");
        let bbox = self.action_mode == Text::Bbox as usize;
        let previous = (self.workflows.export_full, self.workflows.export_multires);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let width = (ui.available_width() - 12.0) / 3.0;
            let detail = if self.workflows.export_folders {
                "逐图文件夹"
            } else {
                "图片 + TXT"
            };
            let native = !previous.0 && !previous.1;
            if choice_card(ui, "image", "原尺寸", detail, native, width)
                .on_hover_text("保持当前分辨率，每张图片配一个同名 TXT。")
                .clicked()
            {
                self.workflows.export_full = false;
                self.workflows.export_multires = false;
            }
            ui.add_enabled_ui(!bbox, |ui| {
                if choice_card(ui, "layers", "多分辨率", "分档目录", previous.1, width)
                    .on_disabled_hover_text("BBox 坐标对应当前画面，仅支持原尺寸和 Full。")
                    .on_hover_text("分档导出图片和同名 TXT，跳过尺寸不足的档位。")
                    .clicked()
                {
                    self.workflows.export_full = false;
                    self.workflows.export_multires = true;
                    self.workflows.export_folders = false;
                }
            });
            if choice_card(ui, "artist", "Full 训练", "3000 张", previous.0, width)
                .on_hover_text("新画师 12 位 × 50 张，老画师 120 位 × 20 张，新老图混合。")
                .clicked()
            {
                self.workflows.export_full = true;
                self.workflows.export_multires = false;
                self.workflows.export_folders = false;
            }
        });
        if previous != (self.workflows.export_full, self.workflows.export_multires) {
            self.reset_export_check();
            self.workflows.error = None;
        }
        if self.workflows.export_full {
            ui.weak("新画师 12 位 × 50 张，老画师 120 位 × 20 张。按成功导出记录区分新老。");
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            section(ui, "保存位置", "");
            if self.workflows.export_full {
                ui.weak("每轮使用独立空目录，原尺寸导出。");
            } else {
                ui.weak("保留已有 TXT")
                    .on_hover_text("需要全部使用新文本时，请换用空目录。");
            }
        });
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.workflows.export_root)
                    .hint_text("D:\\DatasetExport")
                    .desired_width(f32::INFINITY)
                    .margin(vec2(12.0, 8.0)),
            )
            .changed()
        {
            self.reset_export_check();
            self.workflows.error = None;
        }
    }

    fn action_options(&mut self, ui: &mut egui::Ui, kind: &str) {
        let selected_count = self
            .action_snapshot
            .iter()
            .filter(|id| self.selected_media.contains(id))
            .count();
        ui.horizontal_wrapped(|ui| {
            if kind != "去重" {
                ui.label(RichText::new("范围").font(medium(13.0)));
                ui.add_space(12.0);
            }
            if self.gallery && self.installed_gallery_ids().is_some() {
                let selected = self.action_selected;
                let label = if selected { "已选" } else { "筛选结果" };
                ui.strong(format!("{label} · {} 张", self.action_snapshot.len()))
                    .on_hover_text("以打开时的图片为准，后续入库不会自动加入。");
            } else {
                ui.radio_value(
                    &mut self.action_selected,
                    false,
                    format!("全部 · {}", self.action_snapshot.len()),
                )
                .on_hover_text("本次操作锁定的图片范围，不包含后来新增的图片");
                ui.add_enabled_ui(selected_count > 0, |ui| {
                    ui.radio_value(
                        &mut self.action_selected,
                        true,
                        format!("已选 · {selected_count}"),
                    );
                });
            }
        });
        if kind == "导出" {
            ui.add_space(10.0);
            self.export_options(ui);
            return;
        }
        ui.add_space(16.0);
        ui.separator();
        ui.add_space(16.0);
        if kind == "去重" {
            ui.checkbox(&mut self.prefs.similar_image_review, "补查差分和相似图")
                .on_hover_text(
                    "同画师差分会参考版本标签和局部变化，单独筛查。仅生成候选，不自动删除。",
                );
            ui.add_enabled_ui(self.prefs.similar_image_review, |ui| {
                ui.horizontal(|ui| {
                    ui.label("一般相似图门槛");
                    ui.add(
                        egui::DragValue::new(&mut self.prefs.review_similarity)
                            .range(0.85..=1.0)
                            .speed(0.001)
                            .fixed_decimals(3),
                    );
                    for value in [0.95, 0.92, 0.90] {
                        if ui.small_button(format!("{value:.2}")).clicked() {
                            self.prefs.review_similarity = value;
                        }
                    }
                });
            });
            self.candidate_review(ui);
        } else if kind == "优化" {
            self.action_mode = 2;
            section(ui, "联合标注与美学评分", "");
            ui.add_space(6.0);
            icon_label(
                ui,
                "wand",
                "标签、自然语言、互补描述、画风、BBox 和美学",
                "同一次请求生成完整短描述和长描述、核心标签及短长互补描述，识别画风、人物框和文字框。画师与角色名由本地加入。",
            );
            ui.add_space(10.0);
            ui.checkbox(&mut self.workflows.overwrite_optimized, "覆盖已有结果")
                .on_hover_text("默认只处理缺少自然语言或优化标签的图片。勾选或填写补充提示词可重新处理已有结果。");
            ui.add_space(6.0);
            let selected = self
                .prefs
                .profiles
                .get(self.workflows.profile)
                .map(|p| p.name.as_str())
                .unwrap_or("选择 API 配置");
            egui::ComboBox::from_id_salt("optimization_profile")
                .width(ui.available_width())
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (i, profile) in self.prefs.profiles.iter().enumerate() {
                        ui.selectable_value(&mut self.workflows.profile, i, &profile.name);
                    }
                });
            ui.add_space(10.0);
            ui.label(
                RichText::new("补充提示词 · 精准重审（可选）")
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.workflows.optimize_hint)
                    .hint_text("例如：异色瞳左蓝右红，手持折扇，右上角气泡文字需标注…")
                    .desired_width(f32::INFINITY)
                    .margin(vec2(10.0, 8.0)),
            );
            ui.add_space(8.0);
            icon_label(
                ui,
                "image",
                "图片 + 通用标签先验",
                "发送图片和 Danbooru 通用视觉标签，画师、角色及作品名保留在本地。",
            );
        }
    }

    fn action_dialog(&mut self, ui: &mut egui::Ui, kind: &str) -> bool {
        const FEEDBACK_HEIGHT: f32 = 112.0;
        ui.set_min_width(460.0);
        ui.set_max_width(460.0);
        let exporting = kind == "导出";
        let feedback = exporting && self.has_export_feedback();
        // Reserve space for the result and the fixed action row even when the
        // summary or a path error wraps at the minimum desktop window size.
        let limit = if exporting {
            let reserved = if feedback {
                FEEDBACK_HEIGHT + 12.0
            } else {
                0.0
            };
            crate::window_chrome::content_rect(ui.ctx()).height() - 254.0 - reserved
        } else {
            ui.ctx().screen_rect().height() - 210.0
        };
        egui::ScrollArea::vertical()
            .id_salt(("action-options", kind))
            .max_height(limit.max(160.0))
            .auto_shrink([false, true])
            .show(ui, |ui| self.action_options(ui, kind));
        let export_label = if feedback {
            egui::ScrollArea::vertical()
                .id_salt("export-feedback")
                .max_height(FEEDBACK_HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let label = self.export_controls(ui);
                    if let Some(error) = &self.workflows.error {
                        ui.add(egui::Label::new(RichText::new(error).color(AMBER)).wrap());
                    }
                    label
                })
                .inner
        } else if exporting {
            "检查导出"
        } else {
            ""
        };
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled_ui(
                        !self.demo
                            && !self.is_capture()
                            && !self.image_editor.active()
                            && export_label != "检查中…"
                            && !self.action_snapshot.is_empty()
                            && matches!(kind, "优化" | "去重" | "导出"),
                        |ui| {
                            primary(
                                ui,
                                if kind == "去重" {
                                    "开始筛查"
                                } else if kind == "导出" {
                                    export_label
                                } else {
                                    kind
                                },
                            )
                        },
                    )
                    .inner
                    .clicked()
                {
                    let ids = self.action_ids();
                    if !self.action_screened.is_empty()
                        && ids.iter().any(|&id| {
                            let id = id as usize;
                            self.pending_deletion.contains(&id)
                                || self.action_screened.get(&id).is_none_or(|(path, sha)| {
                                    !bdm_infrastructure::editing::hash(path)
                                        .is_ok_and(|current| current == *sha)
                                })
                        })
                    {
                        self.workflows.error = Some("图片已变化，请返回质量中心重新筛选。".into());
                        return false;
                    }
                    let operation = if kind == "去重" {
                        "dedup"
                    } else if kind == "导出" {
                        "export"
                    } else {
                        "optimize"
                    };
                    let result = if export_label == "检查导出" {
                        self.check_export(ui.ctx(), ids)
                    } else {
                        self.start_workflow(ui.ctx(), operation, ids, None)
                    };
                    match result {
                        Ok(()) if self.workflow_active() => {
                            self.notify(ui.ctx(), "任务已启动，可在总览查看进度。");
                            if kind == "导出" {
                                return true;
                            }
                        }
                        Ok(()) => {}
                        Err(error) => self.workflows.error = Some(error),
                    }
                }
                let close = tool_button(ui, "close", "返回", false).clicked();
                if kind == "导出" && !self.workflows.export_full {
                    ui.menu_button("更多", |ui| {
                        ui.add_enabled_ui(!self.workflows.export_multires, |ui| {
                            ui.checkbox(&mut self.workflows.export_folders, "每张图片独立文件夹");
                        });
                    });
                }
                close
            })
            .inner
        })
        .inner
    }
}

fn form_field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(RichText::new(label).size(13.0));
    ui.add_sized(
        [460.0, 36.0],
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .margin(vec2(10.0, 8.0)),
    );
    ui.add_space(4.0);
}
