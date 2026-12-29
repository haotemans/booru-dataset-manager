//! Real synthetic PNG imports, SQLite, server frame, client verification, JPEG
//! and headless egui. No external process, SSH account, or user image.
use super::*;
use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog, remote::serve};
use serde_json::json;
use std::fs;

fn deliver(panel: &mut Panel, ctx: &Context, result: Result<Update>) {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(result).ok().unwrap();
    panel.pending = Some(rx);
    panel.poll(ctx);
    assert!(panel.pending.is_none());
}

#[test]
fn read_only_pages_verify_images_and_keep_cursor_on_disconnect() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let library = root.join("library");
    let db = root.join("catalog.sqlite3");
    fs::create_dir(&library).unwrap();
    drop(SqliteCatalog::open(&db).unwrap());
    let service = AgentService::open(&db, root, &library, true).unwrap();
    let files: Vec<_> = (0..=PAGE)
        .map(|i| {
            let path = root.join(format!("image-{i}.png"));
            image::RgbImage::from_pixel(640, 320, image::Rgb([0, i as u8, 220]))
                .save(&path)
                .unwrap();
            path
        })
        .collect();
    let reply = service.execute(
        "import_local",
        json!({
            "paths":files, "collection":"private_query","minimum_short_side":1,
            "reason":"synthetic","model":"test"
        }),
    );
    assert!(!reply.is_error, "{}", reply.metadata);
    let relay = |request: &Request| {
        let mut bytes = Vec::new();
        serve(&db, root, &library, request, &mut bytes)?;
        request.receive(bytes.as_slice())
    };
    let ctx = Context::default();
    let mut panel = Panel::default();
    let initial = Task::Page {
        catalog: None,
        after: 0,
    }
    .execute(relay);
    deliver(&mut panel, &ctx, initial);
    let first = panel.page.as_ref().unwrap();
    assert_eq!(first.images.len(), PAGE);
    let id = first.images[0].id;
    let thumb = first.picture(&first.images[0], THUMB);
    let detail = first.picture(&first.images[0], DETAIL);
    let next = first.next.unwrap();
    let task = first.fetch(next);
    deliver(&mut panel, &ctx, thumb.execute(relay));
    assert_eq!(panel.thumbs[&id].size(), [320, 160]);
    deliver(&mut panel, &ctx, detail.execute(relay));
    assert_eq!(panel.detail.as_ref().unwrap().1.size(), [640, 320]);
    let output = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| panel.controls(ui, false));
    });
    assert!(!output.shapes.is_empty());
    deliver(&mut panel, &ctx, Err(FAILURE));
    assert!(panel.detail.is_none() && panel.thumbs.is_empty());
    assert_eq!(panel.page.as_ref().unwrap().after, 0);
    assert!(panel.history.is_empty());
    deliver(&mut panel, &ctx, task.execute(relay));
    let second = panel.page.as_ref().unwrap();
    assert_eq!(second.images.len(), 1);
    assert!(second.images[0].id > next);
    assert_eq!(second.next, None);
    let back = second.fetch(*panel.history.back().unwrap());
    deliver(&mut panel, &ctx, back.execute(relay));
    assert!(panel.history.is_empty());
    assert_eq!(panel.page.as_ref().unwrap().images[0].id, id);
}

#[test]
fn no_automatic_ssh_and_no_out_of_protocol_request() {
    let mut panel = Panel::default();
    let ctx = Context::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| panel.card(ui, false));
    });
    assert!(panel.pending.is_none());
    assert!(panel.page.is_none());
    assert!(Task::Picture {
        id: 1,
        sha: "0".repeat(64),
        catalog: "0".repeat(64),
        edge: 4096
    }
    .execute(|_| panic!("unbounded preview must not be dispatched"))
    .is_err());
}
