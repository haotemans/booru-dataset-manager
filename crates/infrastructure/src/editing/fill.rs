//! Lossless color corrections. History stores geometry, not a full image per stroke.
//! All strokes use exactly the LaMa mask's pixel-center and brush rules.
use super::*;
use image::{Rgba, RgbaImage};
use std::sync::Arc;

#[derive(Clone)]
struct Stroke {
    regions: Vec<MaskRegion>,
    color: [u8; 4],
    restore_selection: bool,
}

pub struct Surface {
    parent: String,
    base: Arc<RgbaImage>,
    pixels: Arc<RgbaImage>,
    history: Vec<Stroke>,
}

pub struct Snapshot {
    parent: String,
    pixels: Arc<RgbaImage>,
    regions: Vec<MaskRegion>,
    model: String,
}

impl Surface {
    /// Called off the UI thread. A model preview, if present, is the base for
    /// corrections, while the parent used to commit remains the original.
    pub fn open(media: &StoredMedia, preview: Option<&Path>) -> Result<Self, IngestError> {
        if hash(&media.path)? != media.sha256 {
            return Err(IngestError::Integrity);
        }
        let source = crate::ingest::open_bounded(preview.unwrap_or(&media.path))?;
        if source.dimensions() != media.dimensions() {
            return Err(IngestError::Integrity);
        }
        Ok(Self::new(source.into_rgba8(), media.sha256.clone()))
    }

    fn new(pixels: RgbaImage, parent: String) -> Self {
        let base = Arc::new(pixels);
        Self {
            parent,
            pixels: base.clone(),
            base,
            history: Vec::new(),
        }
    }

    pub fn pixels(&self) -> &RgbaImage {
        &self.pixels
    }

    pub fn changed(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn sample(&self, point: [f32; 2]) -> [u8; 4] {
        let x = (point[0] as u32).min(self.pixels.width() - 1);
        let y = (point[1] as u32).min(self.pixels.height() - 1);
        self.pixels.get_pixel(x, y).0
    }

    /// Return the dirty rectangle so a short stroke only uploads a small patch.
    pub fn apply(
        &mut self,
        regions: Vec<MaskRegion>,
        color: [u8; 4],
        restore_selection: bool,
    ) -> Result<Option<CropRect>, IngestError> {
        let stroke = Stroke {
            regions,
            color,
            restore_selection,
        };
        let result = draw(Arc::make_mut(&mut self.pixels), &stroke);
        match result {
            Ok(Some(_)) => self.history.push(stroke),
            Err(_) => self.replay(),
            Ok(None) => {}
        }
        result
    }

    fn replay(&mut self) {
        self.pixels = self.base.clone();
        for stroke in &self.history {
            // Only previously validated strokes are kept.
            let _ = draw(Arc::make_mut(&mut self.pixels), stroke);
        }
    }

    pub fn undo(&mut self) -> Option<Vec<MaskRegion>> {
        let stroke = self.history.pop()?;
        self.replay();
        Some(if stroke.restore_selection {
            stroke.regions
        } else {
            Vec::new()
        })
    }

    pub fn snapshot(&self, preview: Option<&RepairPreview>) -> Result<Snapshot, IngestError> {
        if !self.changed() {
            return Err(IngestError::InvalidMedia);
        }
        let mut regions = Vec::new();
        let mut model = String::new();
        if let Some(base) = preview {
            if base.parent_sha256 != self.parent || base.crop.is_some() {
                return Err(IngestError::Integrity);
            }
            regions.clone_from(&base.regions);
            model = format!("{}+", base.model);
        }
        model.push_str("local-solid-fill-v1");
        for stroke in &self.history {
            regions.extend_from_slice(&stroke.regions);
        }
        Ok(Snapshot {
            pixels: self.pixels.clone(),
            parent: self.parent.clone(),
            regions,
            model,
        })
    }
}

fn draw(pixels: &mut RgbaImage, stroke: &Stroke) -> Result<Option<CropRect>, IngestError> {
    let (w, h) = pixels.dimensions();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0, 0);
    mask::visit(
        w,
        h,
        &stroke.regions,
        &AtomicBool::new(false),
        &mut |x, y| {
            if pixels.get_pixel(x, y).0 != stroke.color {
                pixels.put_pixel(x, y, Rgba(stroke.color));
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        },
    )?;
    Ok((min_x < max_x).then(|| CropRect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    }))
}

impl Snapshot {
    pub fn prepare(self, cancel: &AtomicBool) -> Result<RepairPreview, IngestError> {
        let directory = storage(tempfile::Builder::new().prefix("bdm-fill-").tempdir())?;
        let mask = directory.path().join("mask.png");
        let image = directory.path().join("preview.png");
        let (width, height) = self.pixels.dimensions();
        let selected = mask::rasterize(width, height, &self.regions, cancel)?;
        storage(selected.save(&mask))?;
        storage(self.pixels.save(&image))?;
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        Ok(RepairPreview {
            directory,
            image,
            mask,
            parent_sha256: self.parent,
            model: self.model,
            regions: self.regions,
            crop: None,
            training: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_pixels_overlap_undo_and_lossless_output_share_mask_geometry() {
        let source = RgbaImage::from_fn(32, 24, |x, y| Rgba([x as u8, y as u8, 129, 143]));
        let mut canvas = Surface::new(source.clone(), "original".into());
        let ink = canvas.sample([3.7, 4.6]);
        assert_eq!(ink, [3, 4, 129, 143]);
        let rect = vec![MaskRegion::Rectangle {
            start: [20.0, 17.0],
            end: [8.0, 6.0],
        }];
        let dirty = canvas.apply(rect.clone(), ink, true).unwrap().unwrap();
        assert_eq!(
            (dirty.x, dirty.y, dirty.width, dirty.height),
            (8, 6, 12, 11)
        );
        assert!(canvas.apply(rect.clone(), ink, true).unwrap().is_none());
        let brush = MaskRegion::Brush {
            points: vec![[9.0, 11.0], [28.0, 11.0]],
            radius: 2.0,
        };
        let red = [255, 0, 0, 255];
        canvas.apply(vec![brush.clone()], red, false).unwrap();
        assert_eq!(canvas.sample([10.0, 11.0]), red);
        let snapshot = canvas.snapshot(None).unwrap();
        assert_eq!(canvas.undo(), Some(vec![]));
        assert_eq!(canvas.sample([10.0, 11.0]), ink);
        assert_eq!(canvas.undo(), Some(rect.clone()));
        assert!(!canvas.changed());
        assert_eq!(canvas.pixels(), &source);
        let preview = snapshot.prepare(&AtomicBool::new(false)).unwrap();
        let output = image::open(preview.image).unwrap().into_rgba8();
        let mask = image::open(preview.mask).unwrap().into_luma8();
        for (x, y, pixel) in output.enumerate_pixels() {
            let inside = |r: &MaskRegion| r.contains(x as f32 + 0.5, y as f32 + 0.5);
            let expected = if inside(&brush) {
                red
            } else if inside(&rect[0]) {
                ink
            } else {
                source.get_pixel(x, y).0
            };
            assert_eq!(pixel.0, expected);
            assert_eq!(
                mask.get_pixel(x, y)[0] > 0,
                inside(&brush) || inside(&rect[0])
            );
        }
    }
}
