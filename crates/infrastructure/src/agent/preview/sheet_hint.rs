//! Optional geometry evidence, not semantic classification. Inspect no more than
//! 192² points on an already scaled full preview. Never decode a second image.
use super::*;

const N: usize = 192;

// Only consider internal, uninterrupted pale or transparent separator bands.
// A single row of whitespace, a border or irregular gutters do not count.
fn boundaries(quiet: &[bool]) -> Option<Vec<usize>> {
    let mut bands = Vec::new();
    let mut i = 0;
    while i < quiet.len() {
        if !quiet[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < quiet.len() && quiet[i] {
            i += 1;
        }
        if start > 0 && i < quiet.len() && i - start >= 2 {
            bands.push((start, i));
        }
    }
    let count = bands.len() + 1;
    if !(2..=6).contains(&count) {
        return None;
    }
    let step = N / count;
    let mut bounds = vec![0];
    for (i, (start, end)) in bands.into_iter().enumerate() {
        let center = (start + end) / 2;
        let ideal = ((i + 1) * N + count / 2) / count;
        // Match an exact regular grid only inside the observed gutter and
        // within a sample of its center. Never snap across visible content.
        bounds.push(
            if center.abs_diff(ideal) <= 1 && (start..end).contains(&ideal) {
                ideal
            } else {
                center
            },
        );
    }
    bounds.push(N);
    bounds
        .windows(2)
        .all(|w| (w[1] - w[0]).abs_diff(step) <= step / 8)
        .then_some(bounds)
}

pub(super) fn detect(display: &DynamicImage) -> Option<Value> {
    let (width, height) = display.dimensions();
    if width < N as u32 || height < N as u32 {
        return None;
    }
    let sample = |i: usize, size: u32| ((i * 2 + 1) as u32 * size) / (N as u32 * 2);
    let mut rows = [true; N];
    let mut cols = [true; N];
    let mut ink = vec![0u8; N * N];
    for (y, row) in rows.iter_mut().enumerate() {
        for (x, col) in cols.iter_mut().enumerate() {
            let [r, g, b, a] = display.get_pixel(sample(x, width), sample(y, height)).0;
            let depth = (u16::from(255 - r.min(g).min(b)) * u16::from(a) / 255) as u8;
            if depth > 18 {
                *row = false;
                *col = false;
            }
            ink[y * N + x] = depth;
        }
    }
    let xs = boundaries(&cols)?;
    let ys = boundaries(&rows)?;
    let mut boxes = Vec::new();
    let norm = |v: usize| (v * 1000 + N / 2) / N;
    for y in ys.windows(2) {
        for x in xs.windows(2) {
            let mut dark = 0;
            let mut detail = 0;
            let inset_x = (x[1] - x[0]) / 8;
            let inset_y = (y[1] - y[0]) / 8;
            for j in y[0] + inset_y..y[1] - inset_y {
                for i in x[0] + inset_x..x[1] - inset_x {
                    let pixel = ink[j * N + i];
                    dark += usize::from(pixel > 56);
                    if i > x[0] + inset_x && j > y[0] + inset_y {
                        detail += usize::from(
                            pixel.abs_diff(ink[j * N + i - 1]) > 30
                                || pixel.abs_diff(ink[(j - 1) * N + i]) > 30,
                        );
                    }
                }
            }
            let area = (x[1] - x[0]) * (y[1] - y[0]);
            // Reject blank panels and flat colour tiles without interior detail.
            if dark * 20 < area || detail * 25 < area {
                return None;
            }
            boxes.push([norm(x[0]), norm(y[0]), norm(x[1]), norm(y[1])]);
        }
    }
    Some(json!({
        "method":"preview_regular_gutters_v1","rows":ys.len()-1,"columns":xs.len()-1,
        "row_major_bbox_1000_xyxy":boxes,"requires_visual_review":true,"split_authorized":false,
        "hint":"Geometry only. Verify each boundary, contents, person and expression individually; a regular grid can be a comic or another layout. Preserve the whole artwork."
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{ok, service};
    use bdm_ports::IngestRepository;
    use md5::Md5;
    use std::sync::atomic::AtomicBool;

    fn synthetic(missing: bool) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(800, 800, |x, y| {
            if !(14..186).contains(&(x % 200))
                || !(14..186).contains(&(y % 200))
                || (missing && x < 200 && y < 200)
            {
                image::Rgb([255; 3])
            } else {
                image::Rgb([
                    ((x + y) % 60 * 3) as u8,
                    ((x * 3 + y) % 160) as u8,
                    ((x + y * 2) % 130) as u8,
                ])
            }
        }))
    }

    #[test]
    fn sheet_hint_rejects_blank_cell_ordinary_images_and_uneven_seams() {
        assert!(detect(&synthetic(true)).is_none());
        assert!(detect(&DynamicImage::new_rgb8(800, 800)).is_none());
        let mut irregular = [false; N];
        irregular[30..38].fill(true);
        irregular[80..88].fill(true);
        assert_eq!(boundaries(&irregular), None);
    }

    #[test]
    fn sheet_hint_full_view_has_sixteen_candidates_without_splitting_or_labelling() {
        let mut f = crate::workflow_tests::fixture();
        let mut bytes = std::io::Cursor::new(Vec::new());
        synthetic(false)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        f.provider.bytes = bytes.into_inner();
        f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        f.post.file_size = f.provider.bytes.len() as u64;
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let m = f.repo.list_media().unwrap().remove(0);
        let server = service(&f, false);
        let input = json!({"media_id":m.id,"preview":{"max_edge":768}});
        let view = ok(&server, "view", input.clone());
        let hint = &view["view_transform"]["grid_candidate"];
        assert_eq!(hint["rows"], 4);
        assert_eq!(hint["columns"], 4);
        assert_eq!(hint["split_authorized"], false);
        assert_eq!(
            hint["row_major_bbox_1000_xyxy"].as_array().unwrap().len(),
            16
        );
        assert_eq!(hint["row_major_bbox_1000_xyxy"][0], json!([0, 0, 250, 250]));
        assert_eq!(
            &ok(&server, "view", input)["view_transform"]["grid_candidate"],
            hint
        );
        let tile = ok(
            &server,
            "view",
            json!({"media_id":m.id,"bbox_1000_xyxy":[0,0,500,500]}),
        );
        assert!(tile["view_transform"]["grid_candidate"].is_null());
        assert!(f.repo.list_annotation_details().unwrap().is_empty());
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
    }
}
