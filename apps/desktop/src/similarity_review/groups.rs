use super::*;
use bdm_infrastructure::catalog::SqliteCatalog;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct GroupState {
    pub(super) members: Vec<i64>,
    hashes: BTreeMap<i64, String>,
    keep: Option<i64>,
    remove: BTreeSet<i64>,
    confirming: bool,
    pub(super) single: bool,
}

impl GroupState {
    fn select_keep(&mut self, id: i64) {
        self.keep = Some(id);
        self.remove.remove(&id);
    }

    fn toggle(&mut self, id: i64) {
        if self.keep != Some(id) && !self.remove.remove(&id) {
            self.remove.insert(id);
        }
    }
}

pub(super) struct Saving {
    result: Receiver<Result<(), String>>,
    remove: BTreeSet<i64>,
}

#[derive(Default)]
pub(super) struct Group {
    pub(super) edges: Vec<usize>,
    pub(super) members: Vec<i64>,
}

// Never let an unrelated similarity or a previously ignored edge bridge two
// sets. Indices refer to the already scoped, score-ordered review queue.
pub(super) fn groups(pairs: &[DuplicateCandidate]) -> Vec<Group> {
    let mut links = BTreeMap::<(ReviewKind, i64), Vec<usize>>::new();
    for (i, p) in pairs.iter().enumerate() {
        for id in [p.first, p.second] {
            links.entry((p.review_kind(), id)).or_default().push(i);
        }
    }
    let mut result = Vec::new();
    let mut visited = vec![false; pairs.len()];
    for (start, pair) in pairs.iter().enumerate() {
        if visited[start] {
            continue;
        }
        let kind = pair.review_kind();
        let mut todo = vec![start];
        let mut group = Group::default();
        let mut members = BTreeSet::new();
        while let Some(i) = todo.pop() {
            if std::mem::replace(&mut visited[i], true) {
                continue;
            }
            group.edges.push(i);
            for id in [pairs[i].first, pairs[i].second] {
                if members.insert(id) && kind != ReviewKind::Similar {
                    if let Some(indices) = links.remove(&(kind, id)) {
                        todo.extend(indices);
                    }
                }
            }
        }
        group.members = members.into_iter().collect();
        result.push(group);
    }
    result
}

impl BdmApp {
    pub(super) fn poll_group(&mut self, ctx: &egui::Context) {
        let Some(task) = &self.similarity_review.saving_group else {
            return;
        };
        let result = match task.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("整组审核中断，请检查实际结果".into()),
        };
        let removed = task.remove.clone();
        self.similarity_review.saving_group = None;
        self.similarity_review.release();
        self.similarity_review.group = GroupState::default();
        if result.is_ok() {
            let ids = removed.iter().map(|&id| id as usize).collect();
            self.remove_sample_media(&ids);
            self.similarity_review.notice = Some(format!("已处理选中的 {} 张", removed.len()));
        }
        // Even an interrupted filesystem operation may have committed some
        // records. Reload instead of replaying the original selection.
        if let Err(message) = self.reload_media() {
            self.workflows.candidates.clear();
            self.similarity_review.error = Some(message);
        } else if let Err(message) = result {
            self.similarity_review.error = Some(message);
        }
    }

    fn commit_group(
        &mut self,
        ctx: &egui::Context,
        pairs: Vec<DuplicateCandidate>,
        state: &GroupState,
    ) -> Result<(), String> {
        if !state.confirming
            || self.demo
            || self.is_capture()
            || self.workflow_active()
            || self.ingest_active()
            || self.image_editor.active()
        {
            return Err("当前无法保存整组审核".into());
        }
        self.check_catalog_identity()?;
        let path = self.catalog.path.clone().ok_or("数据库未打开")?;
        let keep = state.keep.ok_or("请指定保留图")?;
        let hashes = state.hashes.clone();
        let remove = state.remove.clone();
        let (sender, result) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("similarity-group".into())
            .spawn(move || {
                let saved = SqliteCatalog::connect_existing(&path, false)
                    .map_err(|e| e.to_string())
                    .and_then(|mut repo| {
                        repo.resolve_visual_group(&pairs, &hashes, keep, &remove)
                            .map_err(|e| e.to_string())
                    });
                let _ = sender.send(saved);
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动整组审核")?;
        self.similarity_review.saving_group = Some(Saving {
            result,
            remove: state.remove.clone(),
        });
        Ok(())
    }

    fn group_card(&mut self, ui: &mut egui::Ui, id: i64, state: &mut GroupState) {
        let selected = state.remove.contains(&id);
        let keeper = state.keep == Some(id);
        let color = if selected {
            DANGER
        } else if keeper {
            ACCENT
        } else {
            LINE
        };
        let key = id as usize;
        let mut title = format!("#{id}");
        if let Some(media) = self.ingest.stored.get(&key) {
            let hash = state
                .hashes
                .entry(id)
                .or_insert_with(|| media.sha256.clone());
            if *hash != media.sha256 {
                state.remove.remove(&id);
                if keeper {
                    state.keep = None;
                }
                state.confirming = false;
                hash.clone_from(&media.sha256);
                self.similarity_review.error = Some("图片已变化，请重新勾选".into());
                return;
            }
            let (w, h) = media.dimensions();
            let ext = media.path.extension().unwrap_or_default().to_string_lossy();
            title = format!("#{id} · {ext} · {w}×{h}");
        }
        egui::Frame::none()
            .fill(BG)
            .rounding(6.0)
            .stroke(egui::Stroke::new(2.0_f32, color))
            .inner_margin(6.0)
            .show(ui, |ui| {
                let size = vec2(ui.available_width(), 136.0);
                let (rect, click) = ui.allocate_exact_size(size, Sense::click());
                self.paint_media(ui, rect, key);
                if click.on_hover_text("在系统查看器打开原图").clicked() && !self.demo {
                    if let Err(message) = self.open_original(key) {
                        self.similarity_review.error = Some(message);
                    }
                }
                ui.add(egui::Label::new(RichText::new(title).size(12.0)).truncate());
                ui.horizontal(|ui| {
                    if state.confirming {
                        let label = if keeper {
                            "指定保留图"
                        } else {
                            "将永久删除"
                        };
                        ui.colored_label(color, label);
                        return;
                    }
                    if ui.radio(keeper, "保留图").clicked() {
                        state.select_keep(id);
                    }
                    let mut checked = selected;
                    let label = RichText::new("删除").color(DANGER);
                    let check = egui::Checkbox::new(&mut checked, label);
                    if ui.add_enabled(!keeper, check).changed() {
                        state.toggle(id);
                    }
                });
            });
    }

    fn group_grid(&mut self, ui: &mut egui::Ui, state: &mut GroupState) {
        let columns = ((ui.available_width() / 195.0) as usize).clamp(1, 8);
        let ids: Vec<_> = state
            .members
            .iter()
            .copied()
            .filter(|id| !state.confirming || Some(*id) == state.keep || state.remove.contains(id))
            .collect();
        let height = (ui.available_height() - 12.0).max(100.0);
        egui::ScrollArea::vertical()
            .id_salt(("group-grid", state.members.first(), state.confirming))
            .auto_shrink([false, false])
            .max_height(height)
            .show_rows(ui, 226.0, ids.len().div_ceil(columns), |ui, rows| {
                let start = rows.start * columns;
                let end = (rows.end * columns).min(ids.len());
                let visible: Vec<_> = ids[start..end].iter().map(|&id| id as usize).collect();
                if let Err(e) = self.cache_rows(&visible) {
                    self.similarity_review.error = Some(e);
                    state.confirming = false;
                    return;
                }
                for row in ids[start..end].chunks(columns) {
                    ui.allocate_ui(vec2(ui.available_width(), 226.0), |ui| {
                        ui.columns(columns, |cells| {
                            for (cell, id) in cells.iter_mut().zip(row) {
                                cell.push_id(id, |ui| self.group_card(ui, *id, state));
                            }
                        });
                    });
                }
            });
    }

    pub(super) fn show_group(
        &mut self,
        ctx: &egui::Context,
        pairs: &[DuplicateCandidate],
        queue: &[Group],
        index: usize,
    ) -> bool {
        let group = &queue[index];
        let mut state = std::mem::take(&mut self.similarity_review.group);
        if state.members != group.members {
            state = GroupState {
                members: group.members.clone(),
                ..Default::default()
            };
        }
        if state.confirming
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            state.confirming = false;
        }
        let kind = pairs[group.edges[0]].review_kind();
        let mut filter = self.similarity_review.filter;
        let mut jump = None;
        let mut close = false;
        let mut submit = false;
        let busy = self.similarity_review.is_saving();
        let screen = crate::window_chrome::content_rect(ctx);
        let size = screen.size() - vec2(32.0, 40.0);
        egui::Window::new("整组审核")
            .id("group_review_fullscreen".into())
            .order(egui::Order::Foreground)
            .title_bar(false)
            .resizable(false)
            .movable(false)
            .fixed_pos(screen.min)
            .fixed_size(size)
            .frame(egui::Frame::none().fill(NAV).inner_margin(16.0))
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.add_enabled_ui(!busy && !state.confirming, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("整组审核");
                        badge(ui, category_label(kind), ACCENT);
                        let info = format!("{} 张 · {} 对", group.members.len(), group.edges.len());
                        ui.label(info);
                        let scoped = self.similarity_pairs_in_scope(false);
                        category_tabs(ui, &scoped, &mut filter);
                        if ui.button("逐对对比").clicked() {
                            state.single = true;
                        }
                        close = icon_button(ui, "close", "结束审核", false).clicked();
                    });
                });
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if busy {
                        ui.spinner();
                        ui.label("正在核验选中的文件并保存…");
                    } else if state.confirming {
                        let n = state.remove.len();
                        let id = state.keep.unwrap_or_default();
                        let msg = format!("保留 #{id}，永久删除 {n} 张，来源和收藏并入保留图。");
                        ui.colored_label(DANGER, msg);
                        let confirm = egui::Button::new(RichText::new("确认删除").color(BG));
                        submit = ui.add(confirm.fill(DANGER)).clicked();
                        if ui.button("取消 · Esc").clicked() {
                            state.confirming = false;
                        }
                    } else {
                        let n = queue.len();
                        if ui.add_enabled(index > 0, egui::Button::new("上一组")).clicked() {
                            jump = Some(index - 1);
                        }
                        ui.label(format!("{} / {n} 组", index + 1));
                        if ui.add_enabled(index + 1 < n, egui::Button::new("下一组")).clicked() {
                            jump = Some(index + 1);
                        }
                        ui.separator();
                        let keep = state.keep.map_or("未指定".into(), |id| format!("#{id}"));
                        ui.label(format!("保留图 {keep} · 已勾选 {} 张删除", state.remove.len()));
                        let ready = state.keep.is_some() && !state.remove.is_empty()
                            && !self.workflow_active() && !self.ingest_active()
                            && !self.image_editor.active() && !self.demo && !self.is_capture();
                        if ui.add_enabled(ready, egui::Button::new("核对所选")).clicked() {
                            state.confirming = true;
                            self.similarity_review.error = None;
                        }
                        if ui.button("清空选择").clicked() {
                            state.keep = None;
                            state.remove.clear();
                        }
                    }
                });
                if let Some(message) = &self.similarity_review.error {
                    ui.colored_label(DANGER, message);
                } else if !state.confirming {
                    ui.label("点击缩略图查看原图。只删除勾选项，其余图片全部保留。组内可能存在间接关联。");
                }
                ui.add_enabled_ui(!busy, |ui| self.group_grid(ui, &mut state));
            });
        if submit {
            let edges = group.edges.iter().map(|&i| pairs[i].clone()).collect();
            if let Err(message) = self.commit_group(ctx, edges, &state) {
                self.similarity_review.error = Some(message);
                state.confirming = false;
            }
        }
        if filter != self.similarity_review.filter || jump.is_some() {
            self.similarity_review.filter = filter;
            self.switch_similarity_view(false);
            self.similarity_review.cursor = jump.map_or(0, |i| queue[i].edges[0]);
        } else {
            self.similarity_review.group = state;
        }
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_variants_are_one_group_and_selection_is_explicit() {
        let edge = |first, second, kind| DuplicateCandidate {
            first,
            second,
            category: Some(kind),
            cosine: Some(0.98),
            phash_distance: Some(6),
            model_version: None,
            state: "pending".into(),
        };
        let mut pairs: Vec<_> = (1..13)
            .map(|i| edge(i, i + 1, ReviewKind::Variant))
            .collect();
        pairs.push(edge(1, 13, ReviewKind::Variant));
        pairs.push(edge(12, 14, ReviewKind::Duplicate));
        pairs.push(edge(13, 15, ReviewKind::Similar));
        let queue = groups(&pairs);
        assert_eq!(queue.len(), 3);
        assert_eq!(queue[0].members, (1..=13).collect::<Vec<_>>());
        let mut selection = GroupState::default();
        assert!(selection.remove.is_empty());
        selection.toggle(1);
        selection.toggle(2);
        selection.select_keep(1);
        selection.toggle(1);
        selection.toggle(3);
        assert_eq!(selection.remove, BTreeSet::from([2, 3]));
    }
}
