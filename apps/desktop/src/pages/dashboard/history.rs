use super::*;
use bdm_infrastructure::catalog::projection::inventory::Round;

fn group_ids(round: &Round, i: usize) -> &[usize] {
    let (start, count) = if i < NEW {
        (i * NEW_SIZE, NEW_SIZE)
    } else {
        (NEW * NEW_SIZE + (i - NEW) * OLD_SIZE, OLD_SIZE)
    };
    round.ids.get(start..start + count).unwrap_or_default()
}

fn groups(round: &Round, artist: &str, id: Option<usize>) -> Vec<usize> {
    round
        .artists
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            (name.to_lowercase().contains(artist)
                && id.is_none_or(|n| group_ids(round, i).contains(&n)))
            .then_some(i)
        })
        .collect()
}

impl BdmApp {
    pub(super) fn rounds_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("‹ 总览").clicked() {
                self.surface.show_rounds = false;
            }
            ui.heading("Full 导出历史");
        });
        let rounds = &self.ingest.dashboard.index.data.rounds;
        if rounds.is_empty() {
            ui.weak("还没有成功导出的 Full 轮次");
            return;
        }
        ui.add_space(10.);
        ui.horizontal(|ui| {
            let name = ui.add(
                egui::TextEdit::singleline(&mut self.surface.history_search)
                    .hint_text("跨轮次搜索画师")
                    .desired_width(192.),
            );
            let photo = ui.add(
                egui::TextEdit::singleline(&mut self.surface.history_id)
                    .hint_text("图片 ID")
                    .desired_width(100.),
            );
            if ui.button("清空").clicked() {
                self.surface.history_search.clear();
                self.surface.history_id.clear();
                self.surface.group = None;
            }
            if name.changed() || photo.changed() {
                self.surface.group = None;
            }
        });
        let artist = self.surface.history_search.trim().to_lowercase();
        let id = self.surface.history_id.trim().trim_start_matches('#');
        let image = if id.is_empty() {
            None
        } else if let Ok(n) = id.parse::<usize>() {
            Some(n)
        } else {
            ui.weak("请输入数字 ID");
            return;
        };
        let hits: Vec<_> = rounds
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let found = groups(r, &artist, image);
                (!found.is_empty()).then_some((i, found))
            })
            .collect();
        if hits.is_empty() {
            ui.weak("没有匹配的导出记录");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.strong(if image.is_some() {
                format!("匹配导出 {} 次", hits.len())
            } else {
                format!("共 {} 轮", hits.len())
            });
            for (i, _) in &hits {
                let job = rounds[*i].job;
                let current = self
                    .surface
                    .round
                    .filter(|n| hits.iter().any(|(k, _)| rounds[*k].job == *n))
                    .unwrap_or(rounds[hits[0].0].job);
                if ui
                    .selectable_label(job == current, format!("第 {} 轮", rounds.len() - i))
                    .clicked()
                {
                    self.surface.round = Some(job);
                    self.surface.group = None;
                }
            }
        });
        let (number, found) = hits
            .iter()
            .find(|(i, _)| Some(rounds[*i].job) == self.surface.round)
            .unwrap_or(&hits[0]);
        let r = &rounds[*number];
        self.surface.round = Some(r.job);
        let mode = if r.mode == "caption" {
            "自然语言"
        } else {
            "标签"
        };
        let job = r.job;
        let versions = r.versions.clone();
        let names: Vec<_> = found.iter().map(|&i| (i, r.artists[i].clone())).collect();
        let ids: Vec<_> = found
            .iter()
            .filter(|i| self.surface.group.is_none_or(|s| s == **i))
            .flat_map(|i| group_ids(r, *i))
            .copied()
            .filter(|n| image.is_none_or(|i| i == *n))
            .collect();
        let total = ids.len();
        ui.label(format!(
            "任务 #{job} · {mode} · {} 位画师 · {total} 张  ·  点击图片 ID 查找其他轮次",
            names.len()
        ));
        ui.add_space(6.);
        let h = ui.available_height().clamp(255., 700.);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                vec2(184., h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("participants", job))
                        .max_height(h)
                        .show(ui, |ui| {
                            ui.selectable_value(&mut self.surface.group, None, "全部画师");
                            for (i, name) in names {
                                let role = if i < NEW { "新 · 50" } else { "老 · 20" };
                                let display = name.strip_prefix("booru:").unwrap_or(&name);
                                let label = format!("{role}   {display}");
                                if ui
                                    .add(
                                        egui::Button::new(&label)
                                            .selected(self.surface.group == Some(i))
                                            .frame(false)
                                            .truncate(),
                                    )
                                    .on_hover_text(name)
                                    .clicked()
                                {
                                    self.surface.group = Some(i);
                                }
                            }
                        });
                },
            );
            let columns = ((ui.available_width() / 122.) as usize).max(1);
            egui::ScrollArea::vertical()
                .id_salt(("round", job, self.surface.group, image, artist))
                .max_height(h)
                .show_rows(ui, 134., total.div_ceil(columns), |ui, range| {
                    let window = &ids[columns * range.start..(columns * range.end).min(total)];
                    let load: Vec<_> = window
                        .iter()
                        .copied()
                        .filter(|id| {
                            self.can_display(*id)
                                && versions.contains_key(id)
                                && self.ingest.dashboard.index.data.get(*id).is_some()
                        })
                        .collect();
                    if let Err(e) = self.cache_rows(&load) {
                        ui.colored_label(DANGER, e);
                        return;
                    }
                    for chunk in window.chunks(columns) {
                        ui.horizontal_top(|ui| {
                            for &n in chunk {
                                ui.vertical(|ui| {
                                    let (rect, _) =
                                        ui.allocate_exact_size(vec2(110., 104.), Sense::hover());
                                    let present = self.ingest.dashboard.index.data.get(n).is_some();
                                    let known = present
                                        && self
                                            .ingest
                                            .stored
                                            .get(&n)
                                            .is_some_and(|m| versions.get(&n) == Some(&m.sha256));
                                    if known && self.can_display(n) {
                                        self.paint_media(ui, rect, n)
                                    } else {
                                        let label = if !present {
                                            "本地已不可用"
                                        } else if self.sfw && !self.can_display(n) {
                                            "已隐藏"
                                        } else {
                                            "版本不可核验"
                                        };
                                        ui.painter().rect_filled(rect, 6., BG);
                                        ui.painter().text(
                                            rect.center(),
                                            Align2::CENTER_CENTER,
                                            label,
                                            FontId::proportional(12.),
                                            MUTED,
                                        );
                                    }
                                    if ui.link(format!("#{n}")).clicked() {
                                        self.surface.history_search.clear();
                                        self.surface.history_id = n.to_string();
                                        self.surface.group = None;
                                    }
                                });
                            }
                        });
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_uses_exported_members_not_current_inventory() {
        let mut r = Round {
            ids: (1..=full::TOTAL).collect(),
            artists: (0..NEW + OLD).map(|i| format!("artist_{i}")).collect(),
            ..Default::default()
        };
        assert_eq!(group_ids(&r, NEW - 1).last(), Some(&600));
        assert_eq!(group_ids(&r, NEW), &(601..=620).collect::<Vec<_>>()[..]);
        assert_eq!(groups(&r, "artist_0", Some(50)), [0]);
        assert!(groups(&r, "artist_0", Some(51)).is_empty());
        r.artists.swap(0, NEW);
        assert_eq!(groups(&r, "artist_0", Some(601)), [NEW]);
        assert!(groups(&r, "artist_0", Some(50)).is_empty());
    }
}
