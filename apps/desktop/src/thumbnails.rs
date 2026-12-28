use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
        Arc, Weak,
    },
};

const CACHE_LIMIT: usize = 128;
const THUMBNAIL_EDGE: u32 = 384;
const FAILURE_CACHE_LIMIT: usize = 2_048;
// Conservatively keep the existing LRU size: 128 × 384² RGBA pixels = 72 MiB.
// This is the payload per cache, not driver, staging or decoder memory.
const _: () = assert!(
    CACHE_LIMIT * (THUMBNAIL_EDGE as usize).pow(2) * std::mem::size_of::<egui::Color32>()
        <= 192 * 1024 * 1024
);
const QUEUE_LIMIT: usize = 8;
const UPLOADS_PER_FRAME: usize = 4;

struct Request {
    id: usize,
    ticket: Weak<u64>,
    path: PathBuf,
    original: bool,
}
struct Reply {
    id: usize,
    ticket: u64,
    image: Option<egui::ColorImage>,
}
struct Worker {
    sender: SyncSender<Request>,
    receiver: Receiver<Reply>,
}

impl Worker {
    fn run(
        requests: impl IntoIterator<Item = Request>,
        results: SyncSender<Reply>,
        repaint: &egui::Context,
        mut decode: impl FnMut(&std::path::Path, bool) -> Option<egui::ColorImage>,
    ) {
        for request in requests {
            // The UI is the sole owner of the ticket. Invalidate, selection
            // replacement, or dropping the view retires queued reads without I/O.
            let Some(ticket) = request.ticket.upgrade().map(|ticket| *ticket) else {
                continue;
            };
            let image = decode(&request.path, request.original);
            // A decode already in progress can finish, but its stale pixels
            // need not consume the bounded upload queue or trigger a redraw.
            if request.ticket.strong_count() == 0 {
                continue;
            }
            if results
                .send(Reply {
                    id: request.id,
                    ticket,
                    image,
                })
                .is_err()
            {
                break;
            }
            repaint.request_repaint();
        }
    }
}

#[derive(Default)]
pub struct Thumbnails {
    review_edge: Option<u32>,
    worker: Option<Worker>,
    pending: BTreeMap<usize, Arc<u64>>,
    // Used only by the main desktop viewport, not other standalone preview workers.
    wanted: Option<BTreeSet<usize>>,
    failed: BTreeSet<usize>,
    failed_order: VecDeque<usize>,
    used: BTreeMap<usize, u64>,
    clock: u64,
}

impl Thumbnails {
    pub(crate) fn for_review(edge: u32) -> Self {
        Self {
            review_edge: Some(edge.clamp(768, 2048)),
            ..Default::default()
        }
    }

    pub(crate) fn failed(&self, id: usize) -> bool {
        self.failed.contains(&id)
    }
    pub fn begin_viewport(&mut self) {
        self.wanted = Some(BTreeSet::new());
    }

    pub fn end_viewport(&mut self) {
        if let Some(wanted) = self.wanted.take() {
            self.pending.retain(|id, _| wanted.contains(id));
        }
    }

    pub fn invalidate(&mut self, id: usize) {
        self.pending.remove(&id);
        if self.failed.remove(&id) {
            self.failed_order.retain(|&old| old != id);
        }
        self.used.remove(&id);
    }

    // Avoid decoding the same missing path every frame without retaining
    // one entry forever for each broken image in a million-row collection.
    fn remember_failure(&mut self, id: usize) {
        if self.failed.insert(id) {
            if self.failed_order.len() == FAILURE_CACHE_LIMIT {
                let expired = self.failed_order.pop_front().unwrap();
                self.failed.remove(&expired);
            }
            self.failed_order.push_back(id);
        }
    }

    fn worker_disconnected(&mut self) {
        self.worker = None;
        for id in std::mem::take(&mut self.pending).into_keys() {
            self.remember_failure(id);
        }
    }

    pub fn request(&mut self, ctx: &egui::Context, id: usize, path: PathBuf) {
        self.request_image(ctx, id, path, false);
        // Keep at most the outstanding queue, not all IDs from a long scroll.
        if self.pending.contains_key(&id) {
            if let Some(wanted) = &mut self.wanted {
                wanted.insert(id);
            }
        }
    }

    pub fn request_preview(&mut self, ctx: &egui::Context, id: usize, path: PathBuf) {
        self.request_image(ctx, id, path, true);
    }

    fn request_image(&mut self, ctx: &egui::Context, id: usize, path: PathBuf, original: bool) {
        if self.pending.contains_key(&id) || self.failed.contains(&id) {
            return;
        }
        if self.worker.is_none() {
            let (sender, requests) = mpsc::sync_channel::<Request>(QUEUE_LIMIT);
            let (results, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
            let repaint = ctx.clone();
            let edge = self.review_edge;
            if std::thread::Builder::new()
                .name("thumbnail-decoder".into())
                .spawn(move || {
                    Worker::run(requests, results, &repaint, |path, original| {
                        decode_at(path, original, edge.unwrap_or(THUMBNAIL_EDGE))
                    });
                })
                .is_err()
            {
                self.remember_failure(id);
                return;
            }
            self.worker = Some(Worker { sender, receiver });
        }
        self.clock += 1;
        let ticket = Arc::new(self.clock);
        match self.worker.as_ref().unwrap().sender.try_send(Request {
            id,
            ticket: Arc::downgrade(&ticket),
            path,
            original,
        }) {
            Ok(()) => {
                self.pending.insert(id, ticket);
            }
            Err(TrySendError::Full(_)) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            }
            Err(TrySendError::Disconnected(_)) => {
                self.worker_disconnected();
                self.remember_failure(id);
            }
        }
    }

    pub fn touch(&mut self, id: usize) {
        self.clock += 1;
        self.used.insert(id, self.clock);
    }

    pub fn poll(&mut self, ctx: &egui::Context, cache: &mut BTreeMap<usize, egui::TextureHandle>) {
        for _ in 0..UPLOADS_PER_FRAME {
            let Some(worker) = &self.worker else {
                break;
            };
            let reply = match worker.receiver.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // No more replies are possible. Do not keep a 30 ms
                    // repaint loop alive forever after a decoder exits.
                    self.worker_disconnected();
                    break;
                }
            };
            if self.pending.get(&reply.id).map(Arc::as_ref) != Some(&reply.ticket) {
                continue;
            }
            self.pending.remove(&reply.id);
            if let Some(image) = reply.image {
                while cache.len() >= CACHE_LIMIT {
                    let oldest = cache
                        .keys()
                        .min_by_key(|id| self.used.get(id).copied().unwrap_or(0))
                        .copied()
                        .unwrap();
                    cache.remove(&oldest);
                    self.used.remove(&oldest);
                }
                cache.insert(
                    reply.id,
                    crate::textures::load(
                        ctx,
                        format!("thumbnail-{}-{}", reply.id, reply.ticket),
                        image,
                        egui::TextureOptions::LINEAR,
                    ),
                );
                self.touch(reply.id);
            } else {
                self.remember_failure(reply.id);
            }
        }
        if !self.pending.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
}

#[cfg(test)]
fn decode(path: &std::path::Path, original: bool) -> Option<egui::ColorImage> {
    decode_at(path, original, THUMBNAIL_EDGE)
}

fn decode_at(path: &std::path::Path, original: bool, edge: u32) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::open(path).ok()?;
    let mut limits = image::Limits::default();
    let side = if original { 16_384 } else { 4096 };
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(if original { 128 } else { 16 } * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let decoded = if decoded.width() > edge || decoded.height() > edge {
        decoded.thumbnail(edge, edge)
    } else {
        decoded
    }
    .into_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [decoded.width() as usize, decoded.height() as usize],
        decoded.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_cache_keeps_recent_images_and_discards_stale_replies() {
        let ctx = egui::Context::default();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let (requests, _) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut thumbnails = Thumbnails {
            worker: Some(Worker {
                sender: requests,
                receiver,
            }),
            ..Default::default()
        };
        let mut cache = BTreeMap::new();
        for id in 0..CACHE_LIMIT {
            cache.insert(
                id,
                crate::textures::load(
                    &ctx,
                    format!("fixture-{id}"),
                    egui::ColorImage::example(),
                    Default::default(),
                ),
            );
            thumbnails.touch(id);
        }
        thumbnails.touch(0);
        thumbnails.pending.insert(200, Arc::new(1));
        sender
            .send(Reply {
                id: 200,
                ticket: 1,
                image: Some(egui::ColorImage::example()),
            })
            .unwrap();
        thumbnails.poll(&ctx, &mut cache);
        assert_eq!(cache.len(), CACHE_LIMIT);
        assert!(cache.contains_key(&0));
        assert!(!cache.contains_key(&1));
        assert!(cache.contains_key(&200));
        thumbnails.pending.insert(201, Arc::new(2));
        thumbnails.invalidate(201);
        thumbnails.pending.insert(201, Arc::new(3));
        sender
            .send(Reply {
                id: 201,
                ticket: 2,
                image: Some(egui::ColorImage::example()),
            })
            .unwrap();
        thumbnails.poll(&ctx, &mut cache);
        assert!(!cache.contains_key(&201));
        assert_eq!(*thumbnails.pending[&201], 3);
    }
    #[test]
    fn scrolling_retires_abandoned_pngs_but_does_not_cancel_visible_ones() {
        // Deterministic backlog: actual distinct PNGs and the production decoder.
        // This is worker work avoided, not a desktop frame-rate measurement.
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let (sender, requests) = mpsc::sync_channel(QUEUE_LIMIT);
        let (results, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut thumbs = Thumbnails {
            worker: Some(Worker { sender, receiver }),
            ..Default::default()
        };
        let mut paths = Vec::new();
        thumbs.begin_viewport();
        for id in 0..QUEUE_LIMIT {
            let path = dir.path().join(format!("gallery-{id}.png"));
            image::RgbImage::from_pixel(120 + id as u32, 80, image::Rgb([id as u8, 20, 200]))
                .save(&path)
                .unwrap();
            thumbs.request(&ctx, id, path.clone());
            paths.push(path);
        }
        thumbs.end_viewport();
        thumbs.begin_viewport();
        for id in [1, 7] {
            thumbs.request(&ctx, id, paths[id].clone());
        }
        thumbs.end_viewport();
        let mut reads = vec![];
        Worker::run(requests.try_iter(), results, &ctx, |path, is_original| {
            assert!(!is_original);
            reads.push(path.to_owned());
            decode(path, is_original)
        });
        assert_eq!(reads, vec![paths[1].clone(), paths[7].clone()]);
        let mut textures = BTreeMap::new();
        thumbs.poll(&ctx, &mut textures);
        assert_eq!(textures[&1].size(), [121, 80]);
        assert_eq!(textures[&7].size(), [127, 80]);
        assert!(thumbs.pending.is_empty());
    }

    // Simulate the shared catalog switching selections while its bounded worker
    // is busy. Populate the real queue before allowing it to consume any item,
    // so OS scheduler timing cannot decide whether this test passes.
    #[test]
    fn replacing_shared_preview_decodes_only_the_current_selection() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let (sender, requests) = mpsc::sync_channel(QUEUE_LIMIT);
        let (results, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut thumbs = Thumbnails {
            worker: Some(Worker { sender, receiver }),
            ..Default::default()
        };
        let mut paths = Vec::new();
        for n in 0..QUEUE_LIMIT {
            let path = dir.path().join(format!("selection-{n}.png"));
            image::RgbImage::from_fn(768, 512, |x, y| {
                image::Rgb([x as u8, y as u8, (n * 7) as u8])
            })
            .save(&path)
            .unwrap();
            thumbs.invalidate(0);
            thumbs.request_preview(&ctx, 0, path.clone());
            paths.push(path);
        }
        let mut decoded = Vec::new();
        let start = std::time::Instant::now();
        Worker::run(requests.try_iter(), results, &ctx, |path, original| {
            assert!(original);
            decoded.push(path.to_owned());
            decode(path, original)
        });
        eprintln!(
            "preview queue: files={} decoded={} worker_us={}",
            paths.len(),
            decoded.len(),
            start.elapsed().as_micros()
        );
        let mut cache = BTreeMap::new();
        for _ in 0..QUEUE_LIMIT.div_ceil(UPLOADS_PER_FRAME) {
            thumbs.poll(&ctx, &mut cache);
        }
        assert_eq!(cache[&0].size(), [384, 256]);
        assert!(thumbs.pending.is_empty());
        assert_eq!(&decoded[..], &paths[paths.len() - 1..]);
    }

    #[test]
    fn invalidation_during_decode_does_not_publish_or_cancel_other_ids() {
        let ctx = egui::Context::default();
        let (sender, requests) = mpsc::sync_channel(QUEUE_LIMIT);
        let (results, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut thumbs = Thumbnails {
            worker: Some(Worker { sender, receiver }),
            ..Default::default()
        };
        thumbs.request(&ctx, 1, "superseded".into());
        thumbs.request(&ctx, 2, "other".into());
        Worker::run(requests.try_iter(), results, &ctx, |path, _| {
            if path == std::path::Path::new("superseded") {
                thumbs.invalidate(1);
                thumbs.request(&ctx, 1, "replacement".into());
                return None;
            }
            Some(egui::ColorImage::example())
        });
        let worker = thumbs.worker.as_ref().unwrap();
        let received: Vec<_> = worker.receiver.try_iter().collect();
        assert_eq!(received.iter().map(|r| r.id).collect::<Vec<_>>(), [2, 1]);
        assert!(received.iter().all(|r| r.image.is_some()));
        assert_eq!(received[1].ticket, *thumbs.pending[&1]);
    }

    #[test]
    fn broken_catalog_cannot_grow_negative_cache_without_bound() {
        let mut thumbnails = Thumbnails::default();
        for id in 0..10_000 {
            thumbnails.remember_failure(id);
            thumbnails.remember_failure(id);
        }
        assert_eq!(thumbnails.failed.len(), FAILURE_CACHE_LIMIT);
        assert_eq!(thumbnails.failed_order.len(), FAILURE_CACHE_LIMIT);
        assert!(!thumbnails.failed.contains(&0));
        let oldest = 10_000 - FAILURE_CACHE_LIMIT;
        thumbnails.invalidate(oldest);
        thumbnails.remember_failure(oldest);
        thumbnails.remember_failure(10_000);
        assert!(thumbnails.failed.contains(&oldest));
        assert!(!thumbnails.failed.contains(&(oldest + 1)));
        assert_eq!(thumbnails.failed_order.len(), FAILURE_CACHE_LIMIT);
    }

    #[test]
    fn decoder_disconnect_retires_pending_tickets_and_allows_a_fresh_worker() {
        let ctx = egui::Context::default();
        let (requests, _) = mpsc::sync_channel(QUEUE_LIMIT);
        let (_, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut thumbnails = Thumbnails {
            worker: Some(Worker {
                sender: requests,
                receiver,
            }),
            pending: BTreeMap::from([(12, Arc::new(1)), (24, Arc::new(2))]),
            ..Default::default()
        };
        thumbnails.poll(&ctx, &mut BTreeMap::new());
        assert!(thumbnails.worker.is_none());
        assert!(thumbnails.pending.is_empty());
        assert_eq!(thumbnails.failed, BTreeSet::from([12, 24]));
        thumbnails.request(&ctx, 36, PathBuf::new());
        assert!(thumbnails.worker.is_some());
        assert!(thumbnails.pending.contains_key(&36));
    }

    #[test]
    fn scaled_texture_payload_obeys_edge_cap_and_preserves_aspect() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wide.png");
        image::RgbaImage::new(1536, 384).save(&path).unwrap();
        let preview = decode(&path, false).unwrap();
        assert_eq!(preview.size, [384, 96]);
    }

    #[test]
    fn failed_decode_is_cached_until_invalidation() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("preview.png");
        let mut thumbnails = Thumbnails::default();
        let mut cache = BTreeMap::new();
        thumbnails.request(&ctx, 1, path.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !thumbnails.failed.contains(&1) {
            thumbnails.poll(&ctx, &mut cache);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        image::RgbImage::from_pixel(16, 12, image::Rgb([20, 40, 60]))
            .save(&path)
            .unwrap();
        thumbnails.request(&ctx, 1, path.clone());
        assert!(thumbnails.pending.is_empty());
        thumbnails.invalidate(1);
        thumbnails.request(&ctx, 1, path);
        while !cache.contains_key(&1) {
            thumbnails.poll(&ctx, &mut cache);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(cache[&1].size(), [16, 12]);
    }
}
