//! Private Browser lane: one executing request, eight waiting, one completion.
use crate::browser::{self, Entry, Sort};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
use visualysium_core::CancelToken;

#[derive(Clone, Default)]
pub(crate) struct View {
    pub query: String,
    pub kind: String,
    pub sort: Sort,
    pub descending: bool,
}
pub(crate) type Failures = Arc<Mutex<HashMap<PathBuf, String>>>;
pub(crate) struct Snapshot {
    pub failures: Failures,
    pub view: View,
    pub entries: Arc<Vec<Arc<Entry>>>,
    pub visible: Arc<Vec<Arc<Entry>>>,
    pub positions: HashMap<PathBuf, u32>,
    pub image_positions: HashMap<PathBuf, u32>,
    #[cfg(test)]
    pub kinds: Vec<String>,
}
pub(crate) enum Task {
    View { refresh: bool, view: View },
    Tree,
}
pub(crate) struct Request {
    pub serial: u64,
    pub folder: u64,
    pub path: PathBuf,
    pub cancel: CancelToken,
    pub task: Task,
}
pub(crate) enum Output {
    View(Arc<Snapshot>),
    Tree(Arc<Snapshot>),
}
pub(crate) struct Finished {
    pub request: Request,
    pub result: Result<Output, String>,
}
pub(crate) struct BrowserWorker {
    send: Option<mpsc::SyncSender<Request>>,
    receive: mpsc::Receiver<Finished>,
    pending: VecDeque<Request>,
    active: Option<(u64, PathBuf, CancelToken, bool)>,
    handle: Option<thread::JoinHandle<()>>,
}
impl BrowserWorker {
    pub fn new() -> Self {
        let (send, jobs) = mpsc::sync_channel::<Request>(1);
        let (finish, receive) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("visualysium-browser".into())
            .spawn(move || {
                let mut listing = None;
                // Keep an owner until GTK releases a snapshot. Its large allocations
                // are consequently destroyed on this lane, including stale results.
                let mut owned: Vec<Arc<Snapshot>> = Vec::new();
                loop {
                    owned.retain(|s| Arc::strong_count(s) > 1);
                    let mut request = match jobs.recv_timeout(Duration::from_millis(16)) {
                        Ok(r) => r,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    };
                    let result = (|| {
                        if !request.path.is_absolute() {
                            let base =
                                std::env::current_dir().map_err(|error| error.to_string())?;
                            request.path = base.join(&request.path);
                        }
                        if matches!(request.task, Task::View { .. }) {
                            request.cancel.check().map_err(|error| error.to_string())?;
                            request.path = request
                                .path
                                .canonicalize()
                                .map_err(|error| format!("{}: {error}", request.path.display()))?;
                        }
                        execute(&request, &mut listing)
                    })();
                    if let Ok(Output::View(snapshot) | Output::Tree(snapshot)) = &result {
                        owned.push(snapshot.clone());
                    }
                    if finish.send(Finished { request, result }).is_err() {
                        break;
                    }
                }
            })
            .expect("Browser worker");
        Self {
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: None,
            handle: Some(handle),
        }
    }
    /// Returns every evicted/rejected tree serial so GTK can reset its latch.
    pub fn enqueue(&mut self, request: Request) -> Vec<u64> {
        let mut evicted = Vec::new();
        let view = matches!(request.task, Task::View { .. });
        if view {
            self.cancel(&mut evicted);
        } else if self.active.as_ref().is_some_and(|(_, path, cancel, tree)| {
            *tree && *path == request.path && cancel.check().is_ok()
        }) || self
            .pending
            .iter()
            .any(|r| r.path == request.path && matches!(r.task, Task::Tree))
        {
            evicted.push(request.serial);
            return evicted;
        }
        if self.send.is_none() || self.pending.len() == 8 {
            request.cancel.cancel();
            evicted.push(request.serial);
        } else {
            self.pending.push_back(request);
        }
        self.dispatch();
        evicted
    }
    fn cancel(&mut self, evicted: &mut Vec<u64>) {
        for r in self.pending.drain(..) {
            r.cancel.cancel();
            evicted.push(r.serial);
        }
        if let Some((serial, _, cancel, tree)) = &self.active {
            cancel.cancel();
            if *tree {
                evicted.push(*serial);
            }
        }
    }
    fn dispatch(&mut self) {
        if self.active.is_none() {
            if let (Some(send), Some(request)) = (&self.send, self.pending.pop_front()) {
                let active = (
                    request.serial,
                    request.path.clone(),
                    request.cancel.clone(),
                    matches!(request.task, Task::Tree),
                );
                if send.try_send(request).is_ok() {
                    self.active = Some(active);
                }
            }
        }
    }
    pub fn poll(&mut self) -> Option<Finished> {
        let result = self.receive.try_recv().ok();
        if result.is_some() {
            self.active = None;
        }
        self.dispatch();
        result
    }
    pub fn shutdown(&mut self) {
        self.cancel(&mut Vec::new());
        self.send.take();
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, empty));
    }
    pub fn finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }
}
impl Drop for BrowserWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

type Listing = Option<(PathBuf, u64, Arc<Vec<Arc<Entry>>>, Failures)>;
fn execute(request: &Request, listing: &mut Listing) -> Result<Output, String> {
    request.cancel.check().map_err(|e| e.to_string())?;
    match &request.task {
        Task::Tree => {
            let entries = browser::list(&request.path, &request.cancel)?;
            let mut directories = Vec::new();
            for chunk in entries.chunks(128) {
                request.cancel.check().map_err(|e| e.to_string())?;
                directories.extend(chunk.iter().filter(|e| e.directory).cloned().map(Arc::new));
            }
            browser::sort_entries(&mut directories, Sort::Name, false, &request.cancel)?;
            let mut positions = HashMap::new();
            for (at, entry) in directories.iter().enumerate() {
                if at % 128 == 0 {
                    request.cancel.check().map_err(|e| e.to_string())?;
                }
                positions.insert(entry.path.clone(), at as u32);
            }
            Ok(Output::Tree(Arc::new(Snapshot {
                failures: Failures::default(),
                view: View::default(),
                entries: Arc::new(directories),
                visible: Arc::new(Vec::new()),
                positions,
                image_positions: HashMap::new(),
                #[cfg(test)]
                kinds: Vec::new(),
            })))
        }

        Task::View { refresh, view } => {
            if *refresh
                || listing.as_ref().is_none_or(|(path, epoch, _, _)| {
                    path != &request.path || *epoch != request.folder
                })
            {
                let mut entries: Vec<_> = browser::list(&request.path, &request.cancel)?
                    .into_iter()
                    .map(Arc::new)
                    .collect();
                entries.sort_unstable_by(|left, right| left.path.cmp(&right.path));
                *listing = Some((
                    request.path.clone(),
                    request.folder,
                    Arc::new(entries),
                    Failures::default(),
                ));
            }
            let entries = listing.as_ref().expect("listing").2.clone();
            let mut kinds = std::collections::BTreeSet::new();
            for chunk in entries.chunks(128) {
                request.cancel.check().map_err(|e| e.to_string())?;
                for e in chunk {
                    if !e.directory {
                        kinds.insert(e.kind.clone());
                    }
                }
            }
            // Normalize against the refreshed listing before applying the filter,
            // so the echoed view, type choices and visible files agree.
            let mut view = view.clone();
            if !kinds.contains(&view.kind) {
                view.kind.clear();
            }
            let mut visible = Vec::new();
            let query = view.query.to_lowercase();
            for chunk in entries.chunks(128) {
                request.cancel.check().map_err(|e| e.to_string())?;
                for e in chunk {
                    if e.name.to_lowercase().contains(&query)
                        && (e.directory || view.kind.is_empty() || e.kind == view.kind)
                    {
                        visible.push(e.clone());
                    }
                }
            }
            // An interruptible bottom-up merge keeps cancellation bounded even
            // for a very large folder; comparisons use the established order.
            browser::sort_entries(&mut visible, view.sort, view.descending, &request.cancel)?;
            let mut positions = HashMap::new();
            let mut image_positions = HashMap::new();
            for (at, e) in visible.iter().enumerate() {
                if at % 128 == 0 {
                    request.cancel.check().map_err(|e| e.to_string())?;
                }
                positions.insert(e.path.clone(), at as u32);
                if browser::image_candidate(e) {
                    image_positions.insert(e.path.clone(), image_positions.len() as u32);
                }
            }
            Ok(Output::View(Arc::new(Snapshot {
                failures: listing.as_ref().expect("listing").3.clone(),
                view,
                entries,
                visible: Arc::new(visible),
                positions,
                image_positions,
                #[cfg(test)]
                kinds: std::iter::once("All types".into()).chain(kinds).collect(),
            })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_projects_mixed_entries_and_keeps_matching_folders_with_type_filter() {
        let root =
            std::env::temp_dir().join(format!("vlys-t057-projection-{}", std::process::id()));
        std::fs::create_dir_all(root.join("photo-folder")).unwrap();
        std::fs::create_dir_all(root.join("unmatched")).unwrap();
        std::fs::write(root.join("photo.png"), b"png").unwrap();
        std::fs::write(root.join("photo.jpg"), b"jpg").unwrap();
        std::fs::write(root.join("photo.txt"), b"txt").unwrap();
        let mut listing = None;
        for descending in [false, true] {
            let Output::View(snapshot) = execute(
                &request(
                    1,
                    root.clone(),
                    Task::View {
                        refresh: true,
                        view: View {
                            query: "photo".into(),
                            kind: "PNG".into(),
                            sort: Sort::Size,
                            descending,
                        },
                    },
                ),
                &mut listing,
            )
            .unwrap() else {
                panic!("view")
            };
            assert_eq!(snapshot.entries.len(), 5);
            assert_eq!(
                snapshot
                    .visible
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>(),
                ["photo-folder", "photo.png"]
            );
            assert!(snapshot.visible[0].directory);
            assert_eq!(snapshot.image_positions.len(), 1);
            assert_eq!(snapshot.image_positions[&root.join("photo.png")], 0);
            assert_eq!(snapshot.positions[&root.join("photo.png")], 1);
            assert_eq!(snapshot.kinds, ["All types", "JPG", "PNG", "TXT"]);
        }
        let cancelled = request(
            2,
            root.clone(),
            Task::View {
                refresh: false,
                view: View::default(),
            },
        );
        cancelled.cancel.cancel();
        assert!(execute(&cancelled, &mut listing).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn refresh_missing_kind_normalizes_before_filtering() {
        let root = std::env::temp_dir().join(format!("vlys-t041-kind-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("photo.jpg"), b"jpg").unwrap();
        std::fs::write(root.join("photo-a.png"), b"png").unwrap();
        std::fs::write(root.join("photo-b.png"), b"png").unwrap();
        std::fs::write(root.join("other.png"), b"png").unwrap();
        let view = View {
            query: "photo".into(),
            kind: "JPG".into(),
            sort: Sort::Name,
            descending: true,
        };
        let mut listing = None;
        let run = |serial, listing: &mut Listing| {
            let Output::View(snapshot) = execute(
                &request(
                    serial,
                    root.clone(),
                    Task::View {
                        refresh: true,
                        view: view.clone(),
                    },
                ),
                listing,
            )
            .unwrap() else {
                panic!("view")
            };
            snapshot
        };
        let first = run(1, &mut listing);
        assert_eq!(first.visible.len(), 1);
        assert_eq!(first.view.kind, "JPG");
        std::fs::remove_file(root.join("photo.jpg")).unwrap();
        let refreshed = run(2, &mut listing);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(refreshed.view.kind.is_empty());
        assert_eq!(refreshed.view.query, "photo");
        assert!(refreshed.view.descending);
        assert_eq!(refreshed.kinds, ["All types", "PNG"]);
        assert_eq!(
            refreshed
                .visible
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["photo-b.png", "photo-a.png"]
        );
        for (at, entry) in refreshed.visible.iter().enumerate() {
            assert_eq!(refreshed.positions[&entry.path], at as u32);
        }
        assert_eq!(
            first.visible[0].name, "photo.jpg",
            "old publication stays intact"
        );
        assert_eq!(first.view.kind, "JPG");
    }
    fn request(serial: u64, path: PathBuf, task: Task) -> Request {
        Request {
            serial,
            folder: 1,
            path,
            cancel: CancelToken::default(),
            task,
        }
    }
    #[test]
    fn waiting_bound_latest_view_cancels_and_tree_latches_are_returned() {
        let (send, jobs) = mpsc::sync_channel(1);
        let (_finish, receive) = mpsc::sync_channel(1);
        let mut worker = BrowserWorker {
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: None,
            handle: None,
        };
        let first = request(1, "/first".into(), Task::Tree);
        let cancel = first.cancel.clone();
        assert!(worker.enqueue(first).is_empty());
        jobs.try_recv().unwrap();
        for serial in 2..=9 {
            assert!(worker
                .enqueue(request(serial, format!("/{serial}").into(), Task::Tree))
                .is_empty());
        }
        assert_eq!(worker.pending.len(), 8);
        assert_eq!(
            worker.enqueue(request(10, "/overflow".into(), Task::Tree)),
            [10]
        );
        assert_eq!(worker.enqueue(request(11, "/2".into(), Task::Tree)), [11]);
        let evicted = worker.enqueue(request(
            12,
            "/latest".into(),
            Task::View {
                refresh: true,
                view: View::default(),
            },
        ));
        assert_eq!(evicted.len(), 9);
        assert!(evicted.contains(&1));
        assert!(cancel.check().is_err());
        assert_eq!(worker.pending.len(), 1);
        assert_eq!(worker.pending[0].serial, 12);
        worker.shutdown();
        assert!(worker.pending.is_empty());
    }
    #[test]
    fn thousand_entry_snapshot_publishes_complete_shared_facts_and_path_indices() {
        let path = PathBuf::from("/controlled-t041-listing");
        let entries: Arc<Vec<Arc<Entry>>> = Arc::new(
            (0..1000)
                .rev()
                .map(|i| {
                    Arc::new(Entry {
                        path: path.join(format!("{i:04}.jpg")),
                        name: format!("{i:04}.jpg"),
                        kind: "JPG".into(),
                        directory: false,
                        size: i,
                        modified: None,
                    })
                })
                .collect(),
        );
        let mut listing = Some((path.clone(), 1, entries.clone(), Failures::default()));
        let Output::View(snapshot) = execute(
            &request(
                1,
                path.clone(),
                Task::View {
                    refresh: false,
                    view: View::default(),
                },
            ),
            &mut listing,
        )
        .unwrap() else {
            panic!("view")
        };
        assert!(Arc::ptr_eq(&snapshot.entries, &entries));
        assert_eq!(snapshot.visible.len(), 1000);
        assert_eq!(snapshot.positions.len(), 1000);
        for (at, entry) in snapshot.visible.iter().enumerate() {
            assert_eq!(snapshot.positions[&entry.path], at as u32);
            assert_eq!(entry.name, format!("{at:04}.jpg"));
        }
        let obsolete = request(
            2,
            path,
            Task::View {
                refresh: false,
                view: View::default(),
            },
        );
        obsolete.cancel.cancel();
        assert!(execute(&obsolete, &mut listing).is_err());
        assert_eq!(
            snapshot.visible.len(),
            1000,
            "published snapshot remains intact"
        );
    }
    #[test]
    fn filter_uses_retained_listing_and_snapshot_indices_are_coherent() {
        let root = std::env::temp_dir().join(format!("vlys-t041-browser-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("b.jpg"), b"b").unwrap();
        std::fs::write(root.join("a.png"), b"a").unwrap();
        let mut listing = None;
        let first = execute(
            &request(
                1,
                root.clone(),
                Task::View {
                    refresh: true,
                    view: View::default(),
                },
            ),
            &mut listing,
        )
        .unwrap();
        let Output::View(first) = first else {
            panic!("view")
        };
        assert_eq!(first.visible[0].name, "a.png");
        first
            .failures
            .lock()
            .unwrap()
            .insert(root.join("b.jpg"), "controlled failure".into());
        std::fs::remove_dir_all(&root).unwrap();
        let filtered = execute(
            &request(
                2,
                root.clone(),
                Task::View {
                    refresh: false,
                    view: View {
                        kind: "JPG".into(),
                        ..Default::default()
                    },
                },
            ),
            &mut listing,
        )
        .unwrap();
        let Output::View(filtered) = filtered else {
            panic!("view")
        };
        assert!(Arc::ptr_eq(&first.entries, &filtered.entries));
        assert!(Arc::ptr_eq(&first.failures, &filtered.failures));
        assert_eq!(
            filtered.failures.lock().unwrap()[&root.join("b.jpg")],
            "controlled failure"
        );
        assert_eq!(filtered.visible.len(), 1);
        assert_eq!(filtered.positions[&root.join("b.jpg")], 0);
        assert_eq!(filtered.kinds, ["All types", "JPG", "PNG"]);
        let cancelled = request(
            3,
            root,
            Task::View {
                refresh: false,
                view: View::default(),
            },
        );
        cancelled.cancel.cancel();
        assert!(execute(&cancelled, &mut listing).is_err());
    }
}
