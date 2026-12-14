//! Optional previews own an independent shared budget and bounded channels.
use crate::{browser::Entry, canvas::DisplayFrame};
use std::{
    collections::VecDeque,
    sync::{mpsc, Arc, Mutex},
    thread,
};
use visualysium_core::{limits::Resources, CancelToken};
// The caller supplies only tiles intersecting a mapped viewport.
pub(crate) fn visible_candidates(mut candidates: Vec<(u64, Arc<Entry>)>) -> Vec<Arc<Entry>> {
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter_map(|(_, entry)| seen.insert(entry.path.clone()).then_some(entry))
        .collect()
}
pub(crate) struct Request {
    pub serial: u64,
    pub folder: u64,
    pub entry: Arc<Entry>,
    pub cancel: CancelToken,
}
pub(crate) struct Finished {
    pub request: Request,
    pub result: Result<(DisplayFrame, [u32; 2], String), String>,
}
pub(crate) struct ThumbnailWorker {
    send: Option<mpsc::SyncSender<Request>>,
    receive: mpsc::Receiver<Finished>,
    pending: VecDeque<Request>,
    active: Vec<(u64, CancelToken)>,
    handles: Vec<thread::JoinHandle<()>>,
    count: usize,
    #[cfg(test)]
    pub resources: Resources,
}
impl ThumbnailWorker {
    pub fn new() -> Self {
        Self::with_decoder(Arc::new(decode))
    }
    fn with_decoder(decoder: Arc<Decoder>) -> Self {
        let count = if thread::available_parallelism().is_ok_and(|n| n.get() >= 4) {
            2
        } else {
            1
        };
        let resources =
            Resources::new(128 << 20, 64 << 20, 1, 256 << 20).expect("thumbnail resources");
        let (send, jobs) = mpsc::sync_channel::<Request>(count);
        let jobs = Arc::new(Mutex::new(jobs));
        let (finish, receive) = mpsc::sync_channel(2);
        let handles = (0..count)
            .map(|i| {
                let jobs = jobs.clone();
                let finish = finish.clone();
                let resources = resources.clone();
                let decoder = decoder.clone();
                thread::Builder::new()
                    .name(format!("visualysium-thumbnail-{i}"))
                    .spawn(move || loop {
                        let request = match jobs.lock().expect("thumbnail receive").recv() {
                            Ok(r) => r,
                            Err(_) => break,
                        };
                        let result = decoder(&request, &resources);
                        if finish.send(Finished { request, result }).is_err() {
                            break;
                        }
                    })
                    .expect("thumbnail worker")
            })
            .collect();
        Self {
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: Vec::new(),
            handles,
            count,
            #[cfg(test)]
            resources,
        }
    }
    pub fn enqueue(&mut self, request: Request) -> bool {
        self.dispatch();
        if self.send.is_none() || self.pending.len() >= 2 {
            return false;
        }
        self.pending.push_back(request);
        self.dispatch();
        true
    }
    pub fn can_start_visible(&self) -> bool {
        self.send.is_some() && self.pending.is_empty() && self.active.len() < self.count
    }
    fn dispatch(&mut self) {
        while self.active.len() < self.count {
            let (Some(send), Some(request)) = (&self.send, self.pending.pop_front()) else {
                break;
            };
            let active = (request.serial, request.cancel.clone());
            if send.try_send(request).is_ok() {
                self.active.push(active);
            }
        }
    }
    pub fn poll(&mut self) -> Option<Finished> {
        let result = self.receive.try_recv().ok();
        if let Some(done) = &result {
            self.active.retain(|(id, _)| *id != done.request.serial);
        }
        self.dispatch();
        result
    }
    pub fn cancel(&mut self) {
        for r in self.pending.drain(..) {
            r.cancel.cancel();
        }
        for (_, cancel) in &self.active {
            cancel.cancel();
        }
    }
    pub fn shutdown(&mut self) {
        self.cancel();
        self.send.take();
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, empty));
    }
    pub fn finished(&self) -> bool {
        self.handles.iter().all(|h| h.is_finished())
    }
}
impl Drop for ThumbnailWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
type Decoder =
    dyn Fn(&Request, &Resources) -> Result<(DisplayFrame, [u32; 2], String), String> + Send + Sync;
fn decode(
    request: &Request,
    resources: &Resources,
) -> Result<(DisplayFrame, [u32; 2], String), String> {
    let valid = || -> Result<(), String> {
        request.cancel.check().map_err(|e| e.to_string())?;
        let m = std::fs::metadata(&request.entry.path).map_err(|e| e.to_string())?;
        if m.len() != request.entry.size || m.modified().ok() != request.entry.modified {
            return Err("File changed during preview. Refresh to retry.".into());
        }
        Ok(())
    };
    valid()?;
    let result =
        super::thumbnail_with_resources(&request.entry.path, &request.cancel, resources.clone())?;
    valid()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{browser_worker as bw, Completion, Job, Task, Worker};
    use std::time::{Duration, Instant};
    fn request(serial: u64) -> Request {
        Request {
            serial,
            folder: 1,
            entry: Arc::new(Entry {
                path: format!("{serial}.jpg").into(),
                name: format!("{serial}.jpg"),
                kind: "JPG".into(),
                directory: false,
                size: 0,
                modified: None,
            }),
            cancel: CancelToken::default(),
        }
    }
    #[test]
    fn only_supplied_visible_items_are_scheduled_selected_first_once() {
        let selected = request(3).entry;
        let visible = request(1).entry;
        let offscreen = request(2).entry;
        let ordered = visible_candidates(vec![
            (1, visible.clone()),
            (2, selected.clone()),
            (0, selected.clone()),
        ]);
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].path, selected.path);
        assert_eq!(ordered[1].path, visible.path);
        assert!(!ordered.iter().any(|e| e.path == offscreen.path));
    }
    #[test]
    fn saturated_worker_defers_each_visible_request_until_a_slot_drains() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let mut worker = ThumbnailWorker::with_decoder(Arc::new(move |request, _| {
            started.send(request.serial).unwrap();
            gate.lock().unwrap().recv().unwrap();
            request.cancel.check().unwrap();
            Err("test completion".into())
        }));
        let mut visible: VecDeque<_> = (0..(worker.count as u64 + 5)).map(request).collect();
        let mut finished = std::collections::HashSet::new();
        let expected = visible.len();
        while finished.len() != expected {
            while worker.can_start_visible() {
                let Some(next) = visible.pop_front() else {
                    break;
                };
                assert!(worker.enqueue(next));
            }
            starts
                .recv_timeout(Duration::from_secs(2))
                .expect("accepted decode starts");
            if !visible.is_empty() {
                assert!(
                    !worker.can_start_visible(),
                    "visible demand stays with the caller while full"
                );
            }
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(done) = worker.poll() {
                    assert!(done.request.cancel.check().is_ok());
                    assert!(finished.insert(done.request.serial));
                    break;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(visible.is_empty());
    }
    #[test]
    fn blocked_thumbnail_does_not_block_browser_or_document_and_queues_retire_on_close() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let mut thumbnails = ThumbnailWorker::with_decoder(Arc::new(move |request, resources| {
            let _permit = resources
                .decode
                .acquire_cancel(&request.cancel)
                .map_err(|e| e.to_string())?;
            let _reservation = resources.cpu.reserve(1024).map_err(|e| e.to_string())?;
            started.send(()).unwrap();
            gate.lock().unwrap().recv().unwrap();
            Err("controlled decoder failure".into())
        }));
        for serial in 0..thumbnails.count as u64 {
            assert!(thumbnails.enqueue(request(serial)));
            starts.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(thumbnails.resources.cpu.used(), thumbnails.count * 1024);
        assert!(thumbnails.enqueue(request(10)));
        assert!(thumbnails.enqueue(request(11)));
        assert!(!thumbnails.enqueue(request(12)));
        assert_eq!(thumbnails.pending.len(), 2);
        let mut browser = bw::BrowserWorker::new();
        let root =
            std::env::temp_dir().join(format!("vlys-t041-independent-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("photo.jpg"), b"facts").unwrap();
        browser.enqueue(bw::Request {
            serial: 1,
            folder: 1,
            path: root.clone(),
            cancel: CancelToken::default(),
            task: bw::Task::View {
                refresh: true,
                view: bw::View::default(),
            },
        });
        let mut document = Worker::new();
        document
            .enqueue(Job {
                tab: 1,
                ticket: 1,
                cancel: CancelToken::default(),
                task: Task::New(2, 2),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut browsed, mut opened) = (false, false);
        while !browsed || !opened {
            if let Some(done) = browser.poll() {
                assert!(done.result.is_ok());
                browsed = true;
            }
            if let Some(done) = document.poll() {
                assert!(matches!(done.completion, Completion::Open(Ok(_))));
                opened = true;
            }
            assert!(Instant::now() < deadline, "independent dispatch timeout");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            thumbnails.poll().is_none(),
            "decoder remains deliberately blocked"
        );
        thumbnails.cancel();
        assert!(thumbnails.pending.is_empty());
        assert_eq!(
            thumbnails.active.len(),
            thumbnails.count,
            "cancellation does not free executing slots"
        );
        let started = Instant::now();
        thumbnails.shutdown();
        browser.shutdown();
        document.shutdown();
        assert!(started.elapsed() < Duration::from_millis(100));
        for _ in 0..thumbnails.count {
            release.send(()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thumbnails.finished() || !browser.finished() || !document.finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(thumbnails.resources.cpu.used(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn thumbnail_decode_pool_is_independent_and_display_admission_retains_charges() {
        let resources = Resources::new(128 << 20, 64 << 20, 1, 32 << 20).unwrap();
        let document = Resources::default();
        document.decode.configure(1).unwrap();
        let _document_permit = document.decode.acquire().unwrap();
        let token = CancelToken::default();
        let _independent = resources.decode.acquire_cancel(&token).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        let frame = super::super::thumbnail_with_resources(&root, &token, resources.clone())
            .unwrap()
            .0;
        assert_eq!(resources.ui.used(), 256 * 256 * 4);
        drop(frame);
        assert_eq!(resources.ui.used(), 0);
        let all = resources.ui.reserve(32 << 20).unwrap();
        assert!(super::super::thumbnail_with_resources(&root, &token, resources.clone()).is_err());
        drop(all);
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
    }
}
