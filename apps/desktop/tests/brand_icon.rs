#[path = "../brand_icon.rs"]
mod brand_icon;
use brand_icon::{pack, SIZES};

fn verify(ico: &[u8]) {
    assert_eq!(&ico[..6], &[0, 0, 1, 0, 6, 0]);
    let mut offset = 6 + 16 * SIZES.len();
    for (i, size) in SIZES.into_iter().enumerate() {
        let entry = &ico[6 + 16 * i..][..16];
        assert_eq!(&entry[..8], &[size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        assert_eq!(
            u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize,
            offset
        );
        let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let decoded = eframe::icon_data::from_png_bytes(&ico[offset..offset + length]).unwrap();
        assert_eq!((decoded.width, decoded.height), (size, size));
        assert!(decoded
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|rgba| rgba[3] < 255));
        assert!(decoded
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|rgba| rgba[3] > 0));
        offset += length;
    }
    assert_eq!(offset, ico.len());
}

#[test]
fn optional_png_pack_validates_each_size_and_decodes_all_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert!(pack(dir).unwrap().is_none());
    for edge in SIZES {
        assert!(edge == 16 || pack(dir).is_err());
        let mut image = image::RgbaImage::new(edge, edge);
        image.put_pixel(edge / 2, edge / 2, image::Rgba([11, 22, 33, 255]));
        image.save(dir.join(format!("{edge}.png"))).unwrap();
    }
    verify(&pack(dir).unwrap().unwrap());
    std::fs::copy(dir.join("128.png"), dir.join("32.png")).unwrap();
    assert!(pack(dir).is_err());
}

#[test]
fn shipped_yuntuan_icons_decode_at_every_windows_size() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("brand");
    verify(&pack(&dir).unwrap().expect("missing Yuntuan icon set"));
}
