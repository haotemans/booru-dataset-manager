//! Debug/native diagnostic only. All inputs are generated inside Fixture's temporary gallery.
use super::{Error, Fixture, View};
use crate::gallery::datasets::{detail, intake::Editor};
use bdm_infrastructure::agent::CatalogObserver;
use eframe::egui;
use image::{codecs::png::PngEncoder, ImageEncoder};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) struct Probe {
    path: PathBuf,
    initial_bytes: Vec<u8>,
    dataset: i64,
    observer: CatalogObserver,
    initial_version: i64,
    initial_files: usize,
}

fn file_count(dir: &Path) -> std::io::Result<usize> {
    let mut n = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        n += if entry.file_type()?.is_dir() {
            file_count(&entry.path())?
        } else {
            1
        };
    }
    Ok(n)
}

impl Probe {
    pub(super) fn begin(f: &mut Fixture, ctx: &egui::Context) -> Result<Self, Error> {
        let dataset = f.create()?;
        let Some(View::Detail { dataset: row, .. }) = &f.app.dataset_panel.as_ref().unwrap().view
        else {
            return Err("fixture dataset unavailable".into());
        };
        let mut editor = Editor::new(dataset, row.revision);
        let path = f._temp.path().join("wide-exif6.png");
        // One off-centre orange corner makes this encoded landscape distinguishable
        // from a rotated portrait. We are NOT testing ICC, display orientation or resizing.
        let pixels = image::RgbImage::from_fn(4096, 1100, |x, y| {
            image::Rgb(if x < 640 && y < 320 {
                [255, 150, 25]
            } else {
                [38, 67, 107]
            })
        });
        let mut initial_bytes = vec![];
        let mut png = PngEncoder::new(&mut initial_bytes);
        png.set_exif_metadata(
            b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
        )?;
        png.write_image(pixels.as_raw(), 4096, 1100, image::ExtendedColorType::Rgb8)?;
        fs::File::create_new(&path)?.write_all(&initial_bytes)?;
        let observer = CatalogObserver::open(&f.scope.catalog)?;
        let initial_version = observer.revision()?;
        let initial_files = file_count(&f.scope.library)?;
        editor.start_capture(&path, &mut f.app, &f.scope, ctx);
        f.app.dataset_panel.as_mut().unwrap().intake = Some(editor);
        Ok(Self {
            path,
            initial_bytes,
            dataset,
            observer,
            initial_version,
            initial_files,
        })
    }

    pub(super) fn ready(&self, f: &Fixture, ctx: &egui::Context, step: usize) -> bool {
        let Some(panel) = &f.app.dataset_panel else {
            return false;
        };
        if step == 0 {
            panel
                .intake
                .as_ref()
                .and_then(Editor::capture_cancel_button)
                .is_some_and(|id| ctx.memory(|m| m.has_focus(id)))
        } else {
            panel.intake.is_none()
                && panel.busy.is_none()
                && panel.error.is_none()
                && matches!(&panel.view,Some(View::Detail{dataset,..}) if dataset.dataset_id == self.dataset)
        }
    }

    pub(super) fn verify(&self, f: &Fixture, dir: &Path) -> Result<(), Error> {
        let after = fs::read(&self.path)?;
        let files = file_count(&f.scope.library)?;
        let version = self.observer.revision()?;
        let view = f.scope.request(detail(self.dataset, None, 0))?.view?;
        if after != self.initial_bytes
            || files != self.initial_files
            || version != self.initial_version
            || !matches!(view, View::Detail{ dataset, media_ids, .. } if dataset.dataset_id == self.dataset && dataset.member_count == 0 && media_ids.is_empty())
        {
            return Err(
                "cancel changed source bytes, managed files, database or dataset membership".into(),
            );
        }
        fs::File::create_new(dir.join("wide-exif6.png"))?.write_all(&after)?;
        serde_json::to_writer_pretty(
            fs::File::create_new(dir.join("intake.json"))?,
            &serde_json::json!({
                "build": "debug", "commit": env!("BDM_GIT_REVISION"), "os": std::env::consts::OS,
                "source_bytes_identical": true, "managed_files_before":self.initial_files,
                "managed_files_after":files, "catalog_data_version_before":self.initial_version,
                "catalog_data_version_after":version, "dataset_members_after":0,
                "source_file":"wide-exif6.png", "cancel":"Enter on focused native egui control"
            }),
        )?;
        Ok(())
    }
}

/// Inspect actual paint output on the Cancel control's layer during the frame.
/// A focused widget or a correctly populated plan alone is not evidence of visible text.
pub(super) fn visible_geometry(f: &Fixture, ctx: &egui::Context) -> bool {
    let Some(id) = f
        .app
        .dataset_panel
        .as_ref()
        .and_then(|p| p.intake.as_ref())
        .and_then(Editor::capture_cancel_button)
    else {
        return false;
    };
    let Some(button) = ctx.read_response(id) else {
        return false;
    };
    let screen = ctx.screen_rect();
    if !screen.contains_rect(button.rect) {
        return false;
    }
    ctx.graphics(|g| {
        let Some(paint) = g.get(button.layer_id) else {
            return false;
        };
        let mut flags = [false; 2];
        for clipped in paint.all_entries() {
            if let egui::Shape::Text(text) = &clipped.shape {
                if clipped
                    .clip_rect
                    .intersect(screen)
                    .contains_rect(text.visual_bounding_rect())
                {
                    let label = text.galley.text();
                    flags[0] |= label == "源文件像素 4096 × 1100 px";
                    flags[1] |= label.contains("等比尺寸参考 3951 × 1061 px")
                        && label.contains("本次不缩小原件");
                }
            }
        }
        flags == [true, true]
    })
}

pub(super) fn press_cancel(f: &Fixture, ctx: &egui::Context) -> Result<(), Error> {
    let id = f
        .app
        .dataset_panel
        .as_ref()
        .and_then(|p| p.intake.as_ref())
        .and_then(Editor::capture_cancel_button)
        .ok_or("no rendered Cancel control")?;
    if !ctx.memory(|m| m.has_focus(id)) {
        return Err("Cancel lost focus".into());
    }
    ctx.input_mut(|i| {
        i.events.push(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::datasets::tests::frame;
    use std::time::{Duration, Instant};
    #[test]
    fn native_import_probe_waits_for_real_labels_then_keyboard_cancel_preserves_catalog() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut fixture = Fixture::new().unwrap();
        let probe = Probe::begin(&mut fixture, &ctx).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let texts = frame(&mut fixture, &ctx, vec![]);
            if probe.ready(&fixture, &ctx, 0) {
                assert!(texts.iter().any(|(s, _)| s == "源文件像素 4096 × 1100 px"));
                assert!(texts
                    .iter()
                    .any(|(s, _)| s.contains("等比尺寸参考 3951 × 1061 px")));
                break;
            }
            assert!(Instant::now() < deadline, "missing native import preview");
            std::thread::yield_now();
        }
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1050.0, 720.0),
                )),
                ..Default::default()
            },
            |ctx| {
                fixture.app.shell(ctx);
                assert!(
                    visible_geometry(&fixture, ctx),
                    "geometry labels must actually fit in the viewport"
                );
            },
        );
        let _ = ctx.run(Default::default(), |ctx| {
            press_cancel(&fixture, ctx).unwrap();
            fixture.app.shell(ctx);
        });
        while !probe.ready(&fixture, &ctx, 1) {
            assert!(
                Instant::now() < deadline,
                "Cancel did not return to dataset"
            );
            frame(&mut fixture, &ctx, vec![]);
        }
        let out = tempfile::tempdir().unwrap();
        probe.verify(&fixture, out.path()).unwrap();
        assert!(out.path().join("wide-exif6.png").is_file());
    }
}
