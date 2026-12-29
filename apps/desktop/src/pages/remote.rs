//! Explicit, read-only remote gallery. No persistent credentials, local catalog
//! access or automatic network traffic. One background operation at a time.
use crate::{
    theme::{AMBER, MUTED},
    widgets::primary,
};
use bdm_infrastructure::remote::{Header, Query, Reply, Request, Summary, BAD};
use eframe::egui::{self, Context, TextureHandle, Ui};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::{self, Receiver, TryRecvError},
};

const PAGE: usize = 16;
const THUMB: u16 = 320;
const DETAIL: u16 = 1280;
const HISTORY: usize = 64;
const FAILURE: &str =
    "读取失败。请核对 SSH 别名、主机密钥和只读子系统；图片或图库已变更时请刷新或重新连接。";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
pub(crate) struct Panel {
    alias: String,
    page: Option<Page>,
    history: VecDeque<i64>,
    thumbs: HashMap<i64, TextureHandle>,
    detail: Option<(i64, TextureHandle)>,
    pending: Option<Receiver<Result<Update>>>,
    error: Option<&'static str>,
}

struct Page {
    catalog: String,
    after: i64,
    next: Option<i64>,
    images: Vec<Summary>,
}

enum Task {
    Page {
        catalog: Option<String>,
        after: i64,
    },
    Picture {
        catalog: String,
        id: i64,
        sha: String,
        edge: u16,
    },
}

enum Update {
    Page(Page),
    Picture {
        id: i64,
        edge: u16,
        pixels: egui::ColorImage,
    },
}

impl Task {
    fn execute(
        self,
        mut exchange: impl FnMut(&Request) -> Result<(Header, Vec<u8>)>,
    ) -> Result<Update> {
        match self {
            Self::Page { catalog, after } => {
                let catalog = match catalog {
                    Some(catalog) => catalog,
                    None => exchange(&Request::new(Query::Status {})?)?.0.catalog,
                };
                let request = Request::new(Query::List {
                    catalog,
                    after_id: after,
                    limit: PAGE,
                })?;
                let (header, _) = exchange(&request)?;
                let Reply::List {
                    images,
                    next_after_id,
                } = header.result
                else {
                    return Err(FAILURE);
                };
                Ok(Update::Page(Page {
                    catalog: header.catalog,
                    after,
                    images,
                    next: next_after_id,
                }))
            }
            Self::Picture {
                catalog,
                id,
                sha,
                edge,
            } => {
                let request = Request::new(Query::Preview {
                    catalog,
                    media_id: id,
                    sha256: sha,
                    max_edge: edge,
                })?;
                let (_, jpeg) = exchange(&request)?;
                // Frame validation has already checked the actual SOF dimensions,
                // the request digest, catalog stamp, image ID, SHA and JPEG length.
                let image = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
                    .map_err(|_| FAILURE)?
                    .to_rgba8();
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width() as usize, image.height() as usize],
                    image.as_raw(),
                );
                Ok(Update::Picture { id, edge, pixels })
            }
        }
    }
}

impl Page {
    fn fetch(&self, after: i64) -> Task {
        Task::Page {
            catalog: Some(self.catalog.clone()),
            after,
        }
    }

    fn picture(&self, row: &Summary, edge: u16) -> Task {
        Task::Picture {
            catalog: self.catalog.clone(),
            id: row.id,
            sha: row.sha256.clone(),
            edge,
        }
    }
}

impl Panel {
    fn start(&mut self, ctx: &Context, task: Task) {
        if self.pending.is_some() {
            return;
        }
        let alias = self.alias.trim().to_owned();
        let ctx = ctx.clone();
        let (send, receive) = mpsc::sync_channel(1);
        self.error = None;
        if std::thread::Builder::new()
            .spawn(move || {
                let result = task.execute(|req| req.fetch(&alias)).map_err(|e| {
                    if e == BAD {
                        "只接受 bdm- 开头的可信 SSH 别名（5 至 64 个英文字母、数字或连字符）。"
                    } else {
                        FAILURE
                    }
                });
                let _ = send.send(result);
                ctx.request_repaint();
            })
            .is_ok()
        {
            self.pending = Some(receive);
        } else {
            self.error = Some("无法启动后台读取。");
        }
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(receiver) = &self.pending else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(FAILURE),
        };
        self.pending = None;
        match result {
            Err(error) => {
                self.error = Some(error);
                // Don't present cached images as current after a failed refresh.
                self.thumbs.clear();
                self.detail = None;
            }
            Ok(Update::Page(page)) => {
                // Only commit navigation after a verified response. Backward and
                // forward reads use the same catalog stamp, never a new server.
                if let Some(old) = &self.page {
                    if page.after > old.after {
                        self.history.push_back(old.after);
                        if self.history.len() > HISTORY {
                            self.history.pop_front();
                        }
                    } else if page.after < old.after {
                        self.history.pop_back();
                    }
                }
                self.thumbs.clear();
                self.detail = None;
                self.page = Some(page);
            }
            Ok(Update::Picture { id, edge, pixels }) => {
                let texture =
                    crate::textures::load(ctx, "remote-read", pixels, egui::TextureOptions::LINEAR);
                if edge == THUMB {
                    self.thumbs.insert(id, texture);
                } else {
                    self.detail = Some((id, texture));
                }
            }
        }
    }

    pub(crate) fn card(&mut self, ui: &mut Ui, sfw: bool) {
        self.poll(ui.ctx());
        ui.label(egui::RichText::new("远程图库 · 只读").size(14.0).strong())
            .on_hover_text(
                "仅连接已配置主机密钥和 bdm-read-v1 子系统的可信 SSH 别名。不保存凭据，不写入远端。",
            );
        ui.add_space(8.0);
        let busy = self.pending.is_some();
        if busy {
            ui.colored_label(MUTED, "正在通过 SSH 读取…");
        }
        if let Some(error) = self.error {
            ui.colored_label(AMBER, error);
        }
        ui.add_enabled_ui(!busy, |ui| self.controls(ui, sfw));
    }

    fn controls(&mut self, ui: &mut Ui, sfw: bool) {
        let Some(page) = &self.page else {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.alias)
                        .char_limit(64)
                        .hint_text("SSH 别名（如 bdm-lab）")
                        .desired_width(220.0),
                )
                .on_hover_text(
                    "仅连接已配置主机密钥和 bdm-read-v1 子系统的可信 SSH 别名。不保存凭据，不写入远端。",
                );
                if primary(ui, "连接并浏览").clicked() {
                    self.start(
                        ui.ctx(),
                        Task::Page {
                            catalog: None,
                            after: 0,
                        },
                    );
                }
            });
            return;
        };
        let mut task = None;
        let mut close = false;
        let mut hide_detail = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&self.alias);
            if ui.button("刷新").clicked() {
                task = Some(page.fetch(page.after));
            }
            if let Some(&prev) = self.history.back() {
                if ui.button("上一页").clicked() {
                    task = Some(page.fetch(prev));
                }
            }
            if let Some(next) = page.next {
                if ui.button("下一页").clicked() {
                    task = Some(page.fetch(next));
                }
            }
            close = ui.button("断开并清空").clicked();
        });
        if sfw {
            ui.weak("远程图片没有可核验的本地分级，预览已隐藏。");
            if close {
                *self = Self::default();
            } else if let Some(task) = task {
                self.start(ui.ctx(), task);
            }
            return;
        }
        if page.images.is_empty() {
            ui.label("本页没有可显示的图片。");
        }
        if let Some((id, texture)) = &self.detail {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("图 #{id} · 只读预览"));
                if ui.button("收起大图").clicked() {
                    hide_detail = true;
                }
            });
            let size = texture.size_vec2();
            ui.image((
                texture.id(),
                size * (ui.available_width() / size.x).min(480.0 / size.y).min(1.0),
            ));
        }
        egui::ScrollArea::vertical()
            .id_salt(("remote", page.after))
            .max_height(300.0)
            .show(ui, |ui| {
                for row in &page.images {
                    ui.horizontal_wrapped(|ui| {
                        if let Some(texture) = self.thumbs.get(&row.id) {
                            let size = texture.size_vec2();
                            ui.image((texture.id(), size * (88.0 / size.max_elem()).min(1.0)));
                        } else if ui.button("缩略图").clicked() {
                            task = Some(page.picture(row, THUMB));
                        }
                        ui.label(format!(
                            "#{}   {} × {}",
                            row.id, row.dimensions.0, row.dimensions.1
                        ));
                        if row.keep {
                            ui.colored_label(MUTED, "已保留");
                        }
                        if ui.button("查看大图").clicked() {
                            task = Some(page.picture(row, DETAIL));
                        }
                    });
                }
            });
        if hide_detail {
            self.detail = None;
        }
        if close {
            *self = Self::default();
        } else if let Some(task) = task {
            self.start(ui.ctx(), task);
        }
    }
}

#[cfg(test)]
mod tests;
