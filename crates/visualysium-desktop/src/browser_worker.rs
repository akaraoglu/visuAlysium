//! Private Browser lane: one executing request and eight waiting.
use crate::browser::{self, Entry, Sort, FIRST_NAMES_BATCH};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    task::{Poll, Waker},
    thread,
    time::Duration,
};
use visualysium_core::CancelToken;

#[derive(Clone, Default, PartialEq, Eq)]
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
    pub image_indices: Arc<Vec<u32>>,
    pub total_bytes: u64,
    pub full_listing: bool,
    pub enriched: bool,
    #[cfg(test)]
    pub kinds: Vec<String>,
}

impl Snapshot {
    pub fn image_count(&self) -> usize {
        self.image_indices.len()
    }

    pub fn image_position(&self, path: &std::path::Path) -> Option<u32> {
        let visible_pos = *self.positions.get(path)?;
        self.image_indices
            .binary_search(&visible_pos)
            .ok()
            .map(|index| index as u32)
    }

    pub fn has_image(&self, path: &std::path::Path) -> bool {
        self.image_position(path).is_some()
    }
}

fn needs_facts(sort: Sort) -> bool {
    matches!(sort, Sort::Size | Sort::Modified)
}
#[derive(Clone)]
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
    Partial(Arc<Snapshot>),
    Tree(Arc<Snapshot>),
}
pub(crate) struct Finished {
    pub request: Request,
    pub result: Result<Output, String>,
}
pub(crate) struct BrowserWorker {
    send: Option<mpsc::SyncSender<Request>>,
    receive: mpsc::Receiver<Finished>,
    wake: Arc<Mutex<(bool, Option<Waker>)>>,
    pending: VecDeque<Request>,
    active: Option<(u64, PathBuf, CancelToken, bool)>,
    handle: Option<thread::JoinHandle<()>>,
}
impl BrowserWorker {
    pub fn new() -> Self {
        let (send, jobs) = mpsc::sync_channel::<Request>(1);
        let (finish, receive) = mpsc::channel();
        let wake: Arc<Mutex<(bool, Option<Waker>)>> = Arc::default();
        let notify = wake.clone();
        let handle = thread::Builder::new()
            .name("visualysium-browser".into())
            .spawn(move || {
                let finish = |done| {
                    finish.send(done).map_err(|error| error.to_string())?;
                    let waker = {
                        let mut ready = notify.lock().expect("Browser worker notification");
                        ready.0 = true;
                        ready.1.take()
                    };
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                    Ok::<_, String>(())
                };
                let mut listing = None;
                // Keep an owner until GTK releases a snapshot. Its large allocations
                // are consequently destroyed on this lane, including stale results.
                let mut owned: Vec<Arc<Snapshot>> = Vec::new();
                loop {
                    owned.retain(|s| Arc::strong_count(s) > 1);
                    let mut request = if owned.len() <= 1 {
                        match jobs.recv() {
                            Ok(r) => r,
                            Err(_) => break,
                        }
                    } else {
                        match jobs.recv_timeout(Duration::from_millis(250)) {
                            Ok(r) => r,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        }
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
                        execute_with_partial(&request, &mut listing, |snapshot| {
                            owned.push(snapshot.clone());
                            finish(Finished {
                                request: Request {
                                    serial: request.serial,
                                    folder: request.folder,
                                    path: request.path.clone(),
                                    cancel: request.cancel.clone(),
                                    task: request.task.clone(),
                                },
                                result: Ok(Output::Partial(snapshot)),
                            })
                        })
                    })();
                    if let Ok(Output::View(snapshot) | Output::Tree(snapshot)) = &result {
                        owned.push(snapshot.clone());
                    }
                    if finish(Finished { request, result }).is_err() {
                        break;
                    }
                }
            })
            .expect("Browser worker");
        Self {
            send: Some(send),
            receive,
            wake,
            pending: VecDeque::new(),
            active: None,
            handle: Some(handle),
        }
    }
    pub fn notification(&self) -> impl Future<Output = ()> + use<> {
        let wake = self.wake.clone();
        std::future::poll_fn(move |context| {
            let mut ready = wake.lock().expect("Browser worker notification");
            if std::mem::take(&mut ready.0) {
                Poll::Ready(())
            } else {
                ready.1 = Some(context.waker().clone());
                Poll::Pending
            }
        })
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
        if result
            .as_ref()
            .is_some_and(|done| !matches!(done.result, Ok(Output::Partial(_))))
        {
            self.active = None;
        }
        self.dispatch();
        result
    }
    pub fn shutdown(&mut self) {
        self.cancel(&mut Vec::new());
        self.send.take();
        let (_, empty) = mpsc::channel();
        drop(std::mem::replace(&mut self.receive, empty));
        self.wake
            .lock()
            .expect("Browser worker notification")
            .1
            .take();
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
#[cfg(test)]
fn execute(request: &Request, listing: &mut Listing) -> Result<Output, String> {
    execute_with_partial(request, listing, |_| Ok(()))
}

fn execute_with_partial(
    request: &Request,
    listing: &mut Listing,
    publish: impl FnMut(Arc<Snapshot>) -> Result<(), String>,
) -> Result<Output, String> {
    execute_with_enrichment(request, listing, publish, browser::enrich)
}

fn execute_with_enrichment(
    request: &Request,
    listing: &mut Listing,
    mut publish: impl FnMut(Arc<Snapshot>) -> Result<(), String>,
    enrich: impl FnOnce(&mut [Entry], &CancelToken) -> Result<(), String>,
) -> Result<Output, String> {
    request.cancel.check().map_err(|e| e.to_string())?;
    match &request.task {
        Task::Tree => {
            let entries = browser::list_names(&request.path, &request.cancel, |_| Ok(()))?;
            let mut directories = Vec::new();
            for chunk in entries.chunks(128) {
                request.cancel.check().map_err(|e| e.to_string())?;
                directories.extend(chunk.iter().filter(|e| e.directory).cloned().map(Arc::new));
            }
            browser::sort_entries(&mut directories, Sort::Name, false, &request.cancel)?;
            let mut positions = HashMap::with_capacity(directories.len());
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
                image_indices: Arc::new(Vec::new()),
                total_bytes: 0,
                full_listing: true,
                enriched: false,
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
                let new_folder = listing.as_ref().is_none_or(|(path, epoch, _, _)| {
                    path != &request.path || *epoch != request.folder
                });
                let publish_names = new_folder && view.kind.is_empty();
                let mut entries = if needs_facts(view.sort) {
                    let mut published = false;
                    let mut partial = |batch: &[Entry]| {
                        if publish_names {
                            let entries = Arc::new(batch.iter().cloned().map(Arc::new).collect());
                            let snapshot = project(
                                entries,
                                Failures::default(),
                                view,
                                false,
                                false,
                                &request.cancel,
                            )?;
                            if !snapshot.visible.is_empty() {
                                publish(snapshot)?;
                                published = true;
                            }
                        }
                        Ok(())
                    };
                    let entries =
                        browser::list_names(&request.path, &request.cancel, &mut partial)?;
                    if publish_names
                        && !published
                        && entries.len() > FIRST_NAMES_BATCH
                        && !view.query.is_empty()
                    {
                        let query = view.query.to_lowercase();
                        let mut matches = Vec::new();
                        for chunk in entries[FIRST_NAMES_BATCH..].chunks(FIRST_NAMES_BATCH) {
                            request.cancel.check().map_err(|error| error.to_string())?;
                            matches.extend(
                                chunk
                                    .iter()
                                    .filter(|entry| entry.name.to_lowercase().contains(&query))
                                    .take(FIRST_NAMES_BATCH - matches.len())
                                    .cloned()
                                    .map(Arc::new),
                            );
                            if matches.len() == FIRST_NAMES_BATCH {
                                break;
                            }
                        }
                        if !matches.is_empty() {
                            publish(project(
                                Arc::new(matches),
                                Failures::default(),
                                view,
                                false,
                                false,
                                &request.cancel,
                            )?)?;
                        }
                    }
                    entries
                } else {
                    // For Name/Type sorts, `readdir` already supplies every sort key.
                    // Publish the complete sorted folder immediately so GTK shows all
                    // rows and schedules visible thumbnails before parallel `stat` runs.
                    let entries = browser::list_names(&request.path, &request.cancel, |_| Ok(()))?;
                    if publish_names && !entries.is_empty() {
                        let provisional: Vec<Arc<Entry>> = if view.query.is_empty() {
                            entries.iter().cloned().map(Arc::new).collect()
                        } else {
                            let query = view.query.to_lowercase();
                            let mut matches = Vec::new();
                            for chunk in entries.chunks(128) {
                                request.cancel.check().map_err(|error| error.to_string())?;
                                matches.extend(
                                    chunk
                                        .iter()
                                        .filter(|entry| entry.name.to_lowercase().contains(&query))
                                        .cloned()
                                        .map(Arc::new),
                                );
                            }
                            matches
                        };
                        if !provisional.is_empty() {
                            let mut provisional = provisional;
                            provisional.sort_unstable_by(|left, right| {
                                left.path.as_os_str().cmp(right.path.as_os_str())
                            });
                            publish(project(
                                Arc::new(provisional),
                                Failures::default(),
                                view,
                                true,
                                false,
                                &request.cancel,
                            )?)?;
                        }
                    }
                    entries
                };
                enrich(&mut entries, &request.cancel)?;
                let mut entries: Vec<_> = entries.into_iter().map(Arc::new).collect();
                entries.sort_unstable_by(|left, right| {
                    left.path.as_os_str().cmp(right.path.as_os_str())
                });
                *listing = Some((
                    request.path.clone(),
                    request.folder,
                    Arc::new(entries),
                    Failures::default(),
                ));
            }
            let (_, _, entries, failures) = listing.as_ref().expect("listing");
            Ok(Output::View(project(
                entries.clone(),
                failures.clone(),
                view,
                true,
                true,
                &request.cancel,
            )?))
        }
    }
}

fn project(
    entries: Arc<Vec<Arc<Entry>>>,
    failures: Failures,
    view: &View,
    full_listing: bool,
    enriched: bool,
    cancel: &CancelToken,
) -> Result<Arc<Snapshot>, String> {
    let mut view = view.clone();
    #[cfg(test)]
    let collect_kinds = true;
    #[cfg(not(test))]
    let collect_kinds = !view.kind.is_empty();
    let mut kinds = std::collections::BTreeSet::new();
    if collect_kinds {
        for chunk in entries.chunks(256) {
            cancel.check().map_err(|e| e.to_string())?;
            for e in chunk {
                if !e.directory && !kinds.contains(e.kind.as_str()) {
                    kinds.insert(e.kind.clone());
                }
            }
        }
        // Normalize against the refreshed listing before applying the filter,
        // so the echoed view, type choices and visible files agree.
        if !kinds.contains(&view.kind) {
            view.kind.clear();
        }
    }
    let query = view.query.to_lowercase();
    let no_filter = query.is_empty() && view.kind.is_empty();
    let mut visible = if no_filter {
        cancel.check().map_err(|e| e.to_string())?;
        (*entries).clone()
    } else {
        let mut filtered = Vec::new();
        for chunk in entries.chunks(256) {
            cancel.check().map_err(|e| e.to_string())?;
            for e in chunk {
                let name_matches = query.is_empty() || e.name.to_lowercase().contains(&query);
                let kind_matches = e.directory || view.kind.is_empty() || e.kind == view.kind;
                if name_matches && kind_matches {
                    filtered.push(e.clone());
                }
            }
        }
        filtered
    };
    // An interruptible index merge keeps cancellation bounded even for a very
    // large folder without cloning `Arc<Entry>` `N log N` times.
    browser::sort_entries(&mut visible, view.sort, view.descending, cancel)?;
    let mut positions = HashMap::with_capacity(visible.len());
    let mut image_indices = Vec::with_capacity(visible.len());
    let mut total_bytes = 0u64;
    for (at, e) in visible.iter().enumerate() {
        if at % 256 == 0 {
            cancel.check().map_err(|e| e.to_string())?;
        }
        let pos = at as u32;
        positions.insert(e.path.clone(), pos);
        if !e.directory && e.size != browser::UNKNOWN_SIZE {
            total_bytes = total_bytes.saturating_add(e.size);
        }
        if browser::image_candidate(e) {
            image_indices.push(pos);
        }
    }
    Ok(Arc::new(Snapshot {
        failures,
        view,
        entries,
        visible: Arc::new(visible),
        positions,
        image_indices: Arc::new(image_indices),
        total_bytes,
        full_listing,
        enriched,
        #[cfg(test)]
        kinds: std::iter::once("All types".into()).chain(kinds).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_publish_before_facts_and_can_cancel_enrichment() {
        let folder = std::env::temp_dir().join(format!("vlys-t115-names-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for number in 0..1000 {
            std::fs::write(folder.join(format!("{number:03}.jpg")), "known size").unwrap();
        }
        let request = request(
            1,
            folder.clone(),
            Task::View {
                refresh: false,
                view: View {
                    sort: Sort::Size,
                    descending: true,
                    ..View::default()
                },
            },
        );
        let mut first_times = Vec::new();
        let mut complete_times = Vec::new();
        for _ in 0..20 {
            let started = std::time::Instant::now();
            let mut first = None;
            let Output::View(final_rows) = execute_with_partial(&request, &mut None, |snapshot| {
                first_times.push(started.elapsed());
                assert!(first.is_none());
                first = Some(snapshot);
                Ok(())
            })
            .unwrap() else {
                panic!("expected final rows")
            };
            complete_times.push(started.elapsed());
            let first = first.unwrap();
            assert_eq!(first.visible.len(), 128);
            assert!(first
                .visible
                .iter()
                .all(|entry| entry.size == browser::UNKNOWN_SIZE));
            assert_eq!(final_rows.visible.len(), 1000);
            assert!(final_rows.visible.iter().all(|entry| entry.size == 10));
        }
        first_times.sort_unstable();
        complete_times.sort_unstable();
        eprintln!(
            "T115 20 warm worker-only samples: first names p95={:?}; complete facts p95={:?}",
            first_times[18], complete_times[18]
        );
        let mut listing = None;
        assert!(execute_with_partial(&request, &mut listing, |_| {
            request.cancel.cancel();
            Ok(())
        })
        .is_err());
        assert!(listing.is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn late_filename_match_publishes_while_enrichment_is_blocked() {
        let folder = std::env::temp_dir().join(format!("vlys-t118-names-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for number in 0..(FIRST_NAMES_BATCH * 2) {
            std::fs::write(folder.join(format!("photo-{number:03}.jpg")), "known size").unwrap();
        }
        let names = browser::list_names(&folder, &CancelToken::default(), |_| Ok(())).unwrap();
        let query = names.last().unwrap().name.clone();
        let request = request(
            1,
            folder.clone(),
            Task::View {
                refresh: false,
                view: View {
                    query: query.to_uppercase(),
                    ..View::default()
                },
            },
        );
        let (publish, provisional) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let worker = thread::spawn(move || {
            execute_with_enrichment(
                &request,
                &mut None,
                |snapshot| publish.send(snapshot).map_err(|error| error.to_string()),
                |entries, cancel| {
                    gate.recv().map_err(|error| error.to_string())?;
                    browser::enrich(entries, cancel)
                },
            )
        });
        let first = provisional.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.visible.len(), 1);
        assert_eq!(first.visible[0].name, query);
        assert_eq!(first.visible[0].size, browser::UNKNOWN_SIZE);
        assert!(!worker.is_finished());
        release.send(()).unwrap();
        let Output::View(final_rows) = worker.join().unwrap().unwrap() else {
            panic!("expected final rows");
        };
        assert_eq!(final_rows.visible.len(), 1);
        assert_eq!(final_rows.visible[0].name, query);
        assert_eq!(final_rows.visible[0].size, 10);
        assert!(matches!(
            provisional.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn worker_notifies_and_completes_without_waiting_for_provisional_consumption() {
        let folder = std::env::temp_dir().join(format!("vlys-t115-wake-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for number in 0..128 {
            std::fs::write(folder.join(format!("{number:03}.jpg")), "").unwrap();
        }
        struct Notify(mpsc::Sender<()>);
        impl std::task::Wake for Notify {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }
        let (send, notified) = mpsc::channel();
        let waker = Waker::from(Arc::new(Notify(send)));
        let mut context = std::task::Context::from_waker(&waker);
        let mut worker = BrowserWorker::new();
        let mut ready = std::pin::pin!(worker.notification());
        assert!(ready.as_mut().poll(&mut context).is_pending());
        worker.enqueue(request(
            1,
            folder.clone(),
            Task::View {
                refresh: false,
                view: View::default(),
            },
        ));
        notified.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(ready.as_mut().poll(&mut context).is_ready());
        worker.send.take();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !worker.finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(
            worker.poll().unwrap().result,
            Ok(Output::Partial(_))
        ));
        assert!(matches!(worker.poll().unwrap().result, Ok(Output::View(_))));
        assert!(worker.poll().is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }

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
            assert_eq!(snapshot.image_count(), 1);
            assert_eq!(snapshot.image_position(&root.join("photo.png")), Some(0));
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
        let (_finish, receive) = mpsc::channel();
        let mut worker = BrowserWorker {
            send: Some(send),
            receive,
            wake: Arc::default(),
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
                        stamp: None,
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

    #[test]
    fn name_sort_publishes_full_listing_before_parallel_enrich_and_computes_totals() {
        let root =
            std::env::temp_dir().join(format!("vlys-cycle13-readdir-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..600usize {
            let ext = if i % 5 == 0 { "txt" } else { "jpg" };
            std::fs::write(
                root.join(format!("item_{i:04}.{ext}")),
                vec![b'x'; 10 + (i % 7)],
            )
            .unwrap();
        }
        let req = request(
            1,
            root.clone(),
            Task::View {
                refresh: true,
                view: View {
                    sort: Sort::Name,
                    ..View::default()
                },
            },
        );
        let mut partial = None;
        let mut listing = None;
        let Output::View(final_snap) = execute_with_partial(&req, &mut listing, |snap| {
            assert!(partial.is_none(), "expected single full-listing partial");
            partial = Some(snap);
            Ok(())
        })
        .unwrap() else {
            panic!("expected View output");
        };
        let partial = partial.expect("Sort::Name emits immediate full_listing partial");
        assert!(partial.full_listing);
        assert!(!partial.enriched);
        assert_eq!(partial.visible.len(), 600);
        assert_eq!(partial.image_count(), 480);
        assert!(partial
            .visible
            .iter()
            .all(|e| e.size == crate::browser::UNKNOWN_SIZE));

        assert!(final_snap.full_listing);
        assert!(final_snap.enriched);
        assert_eq!(final_snap.visible.len(), 600);
        assert_eq!(final_snap.image_count(), 480);
        let expected_bytes: u64 = (0..600u64).map(|i| 10 + (i % 7)).sum();
        assert_eq!(final_snap.total_bytes, expected_bytes);
        assert!(partial
            .visible
            .iter()
            .zip(final_snap.visible.iter())
            .all(|(a, b)| a.path == b.path));
        assert_eq!(final_snap.image_position(&root.join("item_0000.txt")), None);
        assert_eq!(
            final_snap.image_position(&root.join("item_0001.jpg")),
            Some(0)
        );
        assert_eq!(
            final_snap.image_position(&root.join("item_0599.jpg")),
            Some(479)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
