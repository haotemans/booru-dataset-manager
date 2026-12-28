use super::*;
use bdm_domain::editing::CropRect;
use editing::fill::Surface;

#[derive(Default)]
pub(super) struct FillState {
    pub(super) enabled: bool,
    pub(super) picking: bool,
    pub(super) color: Option<[u8; 4]>,
    pub(super) surface: Option<Surface>,
    // A direct brush stroke may be painted while an older selection is still
    // open. Only regions added *after* that stroke should undo before it.
    selection_depths: Vec<usize>,
    pending_sample: Option<[f32; 2]>,
    loading: Option<Receiver<Result<Surface, String>>>,
}

impl FillState {
    pub(super) fn has_changes(&self) -> bool {
        self.surface.as_ref().is_some_and(Surface::changed)
    }

    pub(super) fn busy(&self) -> bool {
        self.loading.is_some()
    }

    pub(super) fn clear_selection(&mut self) {
        for depth in self.selection_depths.iter_mut().rev() {
            if *depth == 0 {
                break;
            }
            *depth = 0;
        }
    }

    pub(super) fn swatch(&self) -> Option<egui::Color32> {
        let [r, g, b, a] = self.color?;
        Some(egui::Color32::from_rgba_unmultiplied(r, g, b, a))
    }

    fn sample(&mut self, position: [f32; 2]) {
        if let Some(image) = self.surface.as_ref() {
            self.color = Some(image.sample(position));
            self.picking = false;
        } else {
            self.pending_sample = Some(position);
        }
    }
}

impl EditorState {
    pub(crate) fn selecting(&self) -> bool {
        self.visible
            && (self.cropping || self.tool != Tool::Pan || self.fill.picking)
            && (self.preview.is_none() || self.fill.enabled)
    }

    fn upload_fill(&mut self, ctx: &egui::Context, dirty: Option<CropRect>) {
        let Some(surface) = &self.fill.surface else {
            return;
        };
        let pixels = surface.pixels();
        let size = [pixels.width() as usize, pixels.height() as usize];
        let options = egui::TextureOptions::LINEAR;
        // A GPU-limited texture is scaled; its coordinates aren't native.
        if let Some(texture) = self.texture.as_mut().filter(|t| t.size() == size) {
            if let Some(area) = dirty {
                let patch =
                    image::imageops::crop_imm(pixels, area.x, area.y, area.width, area.height)
                        .to_image();
                texture.set_partial(
                    [area.x as usize, area.y as usize],
                    egui::ColorImage::from_rgba_unmultiplied(
                        [area.width as usize, area.height as usize],
                        patch.as_raw(),
                    ),
                    options,
                );
                return;
            }
        }
        self.texture = Some(crate::textures::load(
            ctx,
            "repair-color",
            egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw()),
            options,
        ));
    }

    pub(super) fn poll_fill(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.fill.loading else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err("取色任务已中断。".into()),
        };
        self.fill.loading = None;
        match result {
            Ok(surface) => {
                self.fill.surface = Some(surface);
                if let Some(position) = self.fill.pending_sample.take() {
                    self.fill.sample(position);
                }
                self.upload_fill(ctx, None);
            }
            Err(message) => {
                self.error = message;
                self.fill.pending_sample = None;
            }
        }
    }

    pub(super) fn fill_areas(&mut self, ctx: &egui::Context, stroke: Option<MaskRegion>) {
        let (Some(surface), Some(color)) = (&mut self.fill.surface, self.fill.color) else {
            return;
        };
        let restore_selection = stroke.is_none() && !self.regions.is_empty();
        let regions = if let Some(brush) = stroke {
            vec![brush]
        } else if restore_selection {
            self.regions.clone()
        } else if let Some(preview) = &self.preview {
            preview.regions.clone()
        } else {
            return;
        };
        match surface.apply(regions, color, restore_selection) {
            Ok(dirty) => {
                if restore_selection {
                    self.regions.clear();
                }
                if dirty.is_some() {
                    self.fill.selection_depths.push(self.regions.len());
                    self.upload_fill(ctx, dirty);
                }
                self.error.clear();
                ctx.request_repaint();
            }
            Err(error) => self.error = error.to_string(),
        }
    }

    pub(super) fn finish_brush(&mut self, ctx: &egui::Context, points: Vec<[f32; 2]>) {
        let brush = MaskRegion::Brush {
            points,
            radius: self.radius,
        };
        if self.fill.enabled && self.fill.color.is_some() {
            self.fill_areas(ctx, Some(brush));
        } else {
            self.regions.push(brush);
        }
    }

    pub(super) fn undo_repair(&mut self, ctx: &egui::Context) {
        if self.active() {
            return;
        }
        if !self.draft.is_empty() {
            self.draft.pop();
        } else if self.regions.len() > self.fill.selection_depths.last().copied().unwrap_or(0)
            && (self.preview.is_none() || self.fill.enabled)
        {
            self.regions.pop();
        } else if let Some(selection) = self.fill.surface.as_mut().and_then(Surface::undo) {
            self.fill.selection_depths.pop();
            if !selection.is_empty() {
                self.regions = selection;
            }
            self.upload_fill(ctx, None);
        } else if let Some(preview) = self.preview.take() {
            self.regions = preview.regions;
            self.texture = None;
            self.fill = FillState::default();
        }
        self.show_preview = true;
        ctx.request_repaint();
    }
}

impl BdmApp {
    pub(super) fn enable_fill(&mut self, ctx: &egui::Context, id: usize) {
        let state = &mut self.image_editor;
        if state.fill.busy() || state.fill.surface.is_some() {
            return;
        }
        let Some(media) = self.ingest.stored.get(&id).cloned() else {
            state.error = "没有可取色的本地文件。".into();
            return;
        };
        let preview = state.preview.as_ref().map(|p| p.image.clone());
        if preview.is_some() && !state.fill.enabled {
            // Model regions are still available via "填充原选区".
            state.regions.clear();
        }
        state.error.clear();
        state.fill.enabled = true;
        state.show_preview = true;
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        state.fill.loading = Some(receiver);
        std::thread::spawn(move || {
            let result = Surface::open(&media, preview.as_deref()).map_err(|e| e.to_string());
            let _ = sender.send(result);
            repaint.request_repaint();
        });
    }

    pub(super) fn sample_fill(&mut self, ctx: &egui::Context, point: [f32; 2]) {
        if let Some(id) = self.image_editor.media_id {
            self.enable_fill(ctx, id);
            self.image_editor.fill.sample(point);
        }
    }
}
