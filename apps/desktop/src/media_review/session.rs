//! One frozen review order, one local undo stack. Browsing thumbnails must
//! neither replace a queue cursor nor change its auto-advance preference.
use super::*;
use bdm_infrastructure::{agent::DesktopDecision, catalog::SqliteCatalog};

struct Change {
    id: usize,
    kept: bool,
    pending: bool,
    queued: bool,
    receipt: Option<DesktopDecision>,
}

#[derive(Default)]
pub(crate) struct Session {
    pub(crate) ready: Option<usize>,
    pub(crate) newer: Option<usize>,
    pub(crate) start_on_gallery: bool,
    pub(super) queue: bool,
    pub(super) last_verdict_click: Option<bool>,
    scope: Option<u64>,
    undo: Vec<Change>,
}

impl Session {
    pub(super) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
}

impl BdmApp {
    fn queue_scope(&self) -> u64 {
        egui::Id::new((
            &self.catalog.path,
            self.prefs.page.title(),
            self.context,
            self.query.trim(),
            if self.review_filter == 2 {
                0
            } else {
                self.review_filter
            },
            self.source_filter,
            self.sfw,
            self.surface.extra,
            self.surface
                .style_members
                .as_ref()
                .or_else(|| self.surface.tag_result.as_ref().map(|(_, ids)| ids)),
            self.minimum_only,
            self.sort,
        ))
        .value()
    }

    pub(crate) fn review_entry(&mut self, queue: bool) {
        self.media_review.session = Session {
            queue,
            ..Default::default()
        };
        self.media_review.auto_advance = if queue {
            self.prefs.review_auto_advance
        } else {
            self.prefs.browse_auto_advance
        };
    }

    pub(crate) fn queue_button(&mut self, ui: &mut egui::Ui) {
        let scope = self.queue_scope();
        let bookmark = self
            .prefs
            .review_positions
            .iter()
            .find(|(key, _)| *key == scope)
            .map(|&(_, id)| id);
        let label = if bookmark.is_some() {
            "继续审核"
        } else {
            "开始审核"
        };
        let requested = std::mem::take(&mut self.media_review.session.start_on_gallery);
        if ui
            .button(label)
            .on_hover_text("按当前筛选和排序审核尚未判定的图片")
            .clicked()
            || requested
        {
            self.start_review_queue(ui.ctx(), scope, bookmark);
        }
    }

    fn pending_review(&self, id: usize) -> bool {
        !self.pending_deletion.contains(&id)
            && self.ingest.pages.as_ref().map_or_else(
                || self.review_media(id).is_some_and(|m| !m.keep),
                |pages| pages.unreviewed(id),
            )
    }

    fn start_review_queue(&mut self, ctx: &egui::Context, scope: u64, bookmark: Option<usize>) {
        let mut order = self.ordered_gallery_ids();
        order.retain(|&id| self.can_display(id));
        order.retain(|&id| self.pending_review(id));
        let Some(&first) = order.first() else {
            self.prefs.review_positions.retain(|(key, _)| *key != scope);
            self.notify(ctx, "当前筛选范围没有待审核图片。");
            return;
        };
        let id = bookmark.filter(|id| order.contains(id)).unwrap_or(first);
        if let Err(error) = self.cache_rows(&[id]) {
            self.form_error = error;
            return;
        }
        self.open_review_order(id, order);
        self.review_entry(true);
        self.media_review.session.scope = Some(scope);
        self.remember_review_position(id);
    }

    pub(super) fn remember_review_position(&mut self, id: usize) {
        let Some(scope) = self.media_review.session.scope else {
            return;
        };
        if self.demo || self.is_capture() {
            return;
        }
        let positions = &mut self.prefs.review_positions;
        positions.retain(|(key, _)| *key != scope);
        positions.insert(0, (scope, id));
        positions.truncate(128);
        self.remember_review_route(scope);
    }

    pub(crate) fn end_review_session(&mut self) {
        let session = std::mem::take(&mut self.media_review.session);
        self.media_review.questions.clear();
        self.media_review.previews = Default::default();
        if let Some(scope) = session.scope {
            // Check once on exit, not on every keystroke. A skipped image
            // stays in this queue even after judging the final item.
            if !self.review_order.iter().any(|&id| self.pending_review(id)) {
                self.prefs.review_positions.retain(|(key, _)| *key != scope);
                self.prefs.review_routes.retain(|r| r.scope != scope);
            }
            if !self.demo && !self.is_capture() && !session.undo.is_empty() {
                let changed = session.undo.iter().map(|change| change.id).collect();
                self.surface.finished_review = self.completed_artists(&changed);
            }
        }
    }

    fn decision_repo(&mut self) -> Result<SqliteCatalog, String> {
        self.check_catalog_identity()?;
        let path = self.catalog.path.as_deref().ok_or("本地数据库未打开。")?;
        SqliteCatalog::connect_existing_metadata(path, false).map_err(|e| e.to_string())
    }

    fn project_decision(&mut self, id: usize, keep: bool, pending: bool, queued: bool) {
        self.tags.invalidate();
        self.ingest.dashboard.index.update_review(id, keep, pending);
        self.ingest.dashboard.invalidate();
        self.agent_sync.record_review(id, queued);
        if pending {
            self.pending_deletion.insert(id);
        } else {
            self.pending_deletion.remove(&id);
        }
        if let Some(stored) = self.ingest.stored.get_mut(&id) {
            stored.keep = keep;
        }
        if let Ok(index) = self.library.media.binary_search_by_key(&id, |m| m.id) {
            self.library.media[index].keep = keep;
        }
        if let Some(pages) = &mut self.ingest.pages {
            pages.set_keep(id, keep);
        }
        self.form_error.clear();
    }

    pub(crate) fn mark_selected(&mut self, ctx: &egui::Context, review: u8) {
        use bdm_infrastructure::catalog::projection::inventory::{KEPT, REJECTED};
        let ids: Vec<_> = self
            .selected_media
            .iter()
            .filter_map(|&id| {
                let p = self.ingest.dashboard.index.data.get(id)?;
                (self.can_display(id) && p.review != review).then_some((
                    id,
                    p.stamp,
                    p.review == KEPT,
                    p.review == REJECTED,
                ))
            })
            .collect();
        if ids.is_empty() {
            self.notify(ctx, "选中的图片已经是这个状态。");
            return;
        }
        let real = !self.demo && !self.is_capture();
        let receipts = if real {
            let decision = match review {
                KEPT => Some(true),
                REJECTED => Some(false),
                _ => None,
            };
            match self.decision_repo().and_then(|db| {
                db.batch_desktop_review(&ids, decision)
                    .map_err(|e| e.to_string())
            }) {
                Ok(receipts) => receipts,
                Err(e) => {
                    self.notify(ctx, &format!("整批未更改 · {e}"));
                    self.ingest.dashboard.invalidate();
                    return;
                }
            }
        } else {
            vec![]
        };
        for &(id, ..) in &ids {
            self.project_decision(
                id,
                review == KEPT,
                review == REJECTED,
                real && review == REJECTED,
            );
        }
        self.selected_media.clear();
        self.notify(ctx, &format!("已更新 {} 张 · 按 Z 撤销本批", ids.len()));
        self.surface.previous = Some(crate::gallery::surface::Batch {
            before: ids,
            receipts,
        });
        ctx.request_repaint();
    }

    pub(crate) fn undo_selected(&mut self, ctx: &egui::Context) {
        let Some(batch) = self.surface.previous.take() else {
            return;
        };
        let real = !self.demo && !self.is_capture();
        if batch.before.iter().any(|(id, ..)| !self.can_display(*id)) {
            self.surface.previous = Some(batch);
            self.notify(ctx, "请回到原显示范围再撤销。");
            return;
        }
        if real {
            if let Err(e) = self.decision_repo().and_then(|db| {
                db.undo_desktop_batch(&batch.receipts)
                    .map_err(|e| e.to_string())
            }) {
                self.surface.previous = Some(batch);
                self.notify(ctx, &format!("未撤销 · {e}"));
                self.ingest.dashboard.invalidate();
                return;
            }
        }
        for (id, _, keep, pending) in batch.before {
            self.project_decision(id, keep, pending, real && pending);
        }
        self.notify(ctx, "已恢复本批原有审核状态。");
    }

    pub(super) fn save_review_decision(&mut self, id: usize, keep: bool) -> Result<(), String> {
        let kept = self.review_media(id).ok_or("请刷新图片。")?.keep;
        let pending = self.pending_deletion.contains(&id);
        let queued = self.agent_sync.is_agent_rejection(id);
        let real = !self.demo && !self.is_capture();
        if kept == keep && pending != keep && (!real || queued == pending) {
            return Ok(());
        }
        let receipt = if real {
            let repo = self.decision_repo()?;
            let media = self
                .ingest
                .stored
                .get(&id)
                .ok_or("图片已变化，请刷新图库。")?;
            Some(
                repo.review_from_desktop(id as i64, &media.sha256, kept, queued, keep)
                    .map_err(|error| error.to_string())?,
            )
        } else {
            None
        };
        self.media_review.session.undo.push(Change {
            id,
            kept,
            pending,
            queued,
            receipt,
        });
        self.project_decision(id, keep, !keep, real && !keep);
        self.log("INFO", "已保存审核判定。");
        Ok(())
    }

    pub(super) fn undo_review(&mut self, current: usize) -> Result<usize, String> {
        let id = self
            .media_review
            .session
            .undo
            .last()
            .ok_or("本轮还没有判定。")?
            .id;
        if !self.review_order.contains(&id) {
            self.media_review.session.undo.pop();
            return Err("图片已不在本轮范围，未撤销。".into());
        }
        self.cache_rows(&[current, id])?;
        if self.review_media(id).is_none() {
            return Err("图片已不可用，未撤销。".into());
        }
        if !self.demo && !self.is_capture() {
            let repo = self.decision_repo()?;
            let receipt = self
                .media_review
                .session
                .undo
                .last()
                .and_then(|c| c.receipt.as_ref())
                .ok_or("审核记录不可用。")?;
            if let Err(error) = repo.undo_desktop_review(receipt) {
                self.refresh_single_media(id)?;
                if matches!(
                    error,
                    bdm_ports::IngestError::Feedback {
                        code: "stale_image",
                        ..
                    }
                ) {
                    // Only retire a proven stale receipt. A transient write
                    // failure still permits retrying the very same verdict.
                    self.media_review.session.undo.pop();
                }
                return Err(format!("未撤销，已刷新图片。{error}"));
            }
        }
        let change = self.media_review.session.undo.pop().unwrap();
        self.project_decision(id, change.kept, change.pending, change.queued);
        self.remember_review_position(id);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Preferences;

    #[test]
    fn queue_resumes_within_scope_and_thumbnail_browsing_leaves_its_position_alone() {
        let ctx = egui::Context::default();
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        for item in &mut app.library.media {
            item.keep = !matches!(item.id, 3 | 8 | 11);
        }
        app.pending_deletion.insert(8);
        app.demo = false;
        let scope = app.queue_scope();
        app.start_review_queue(&ctx, scope, Some(3));
        assert_eq!(app.review_order, vec![11, 3]);
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        assert!(app.media_review.auto_advance);
        app.remember_review_position(11);
        app.dialog = None;
        app.prefs.review_auto_advance = false;
        app.open_media(8);
        assert!(app.media_review.auto_advance);
        app.remember_review_position(8);
        assert_eq!(app.prefs.review_positions, vec![(scope, 11)]);
        app.dialog = None;
        app.start_review_queue(&ctx, scope, Some(11));
        assert!(matches!(app.dialog, Some(Dialog::Media(11))));
        assert!(!app.media_review.auto_advance);
        app.end_review_session();
        assert_eq!(app.prefs.review_positions, vec![(scope, 11)]);
        app.dialog = None;
        app.start_review_queue(&ctx, scope, Some(11));
        app.project_decision(11, true, false, false);
        app.project_decision(3, false, true, true);
        app.end_review_session();
        assert!(app.prefs.review_positions.is_empty());
        app.context = Some(10);
        assert_ne!(scope, app.queue_scope());
    }
}
