//! Folder facts and stable ordering. No decoding or GTK work happens here.
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use visualysium_core::CancelToken;

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: String,
    pub directory: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub stamp: Option<crate::worker::viewing::FileStamp>,
}

pub(crate) const UNKNOWN_SIZE: u64 = u64::MAX;
pub(crate) const FIRST_NAMES_BATCH: usize = 128;

pub fn list(path: &Path, cancel: &CancelToken) -> Result<Vec<Entry>, String> {
    let mut entries = list_names(path, cancel, |_| Ok(()))?;
    enrich(&mut entries, cancel)?;
    Ok(entries)
}

pub(crate) fn list_names(
    path: &Path,
    cancel: &CancelToken,
    mut first_rows: impl FnMut(&[Entry]) -> Result<(), String>,
) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (index, item) in std::fs::read_dir(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .enumerate()
    {
        if index % 128 == 0 {
            cancel.check().map_err(|e| e.to_string())?;
        }
        let item = item.map_err(|e| e.to_string())?;
        // Follow a local symlink once; never descend into a directory here.
        let path = item.path();
        let Ok(file_type) = item.file_type() else {
            continue;
        };
        let directory = if file_type.is_symlink() {
            std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_dir())
        } else {
            file_type.is_dir()
        };
        entries.push(Entry {
            stamp: None,
            name: item.file_name().to_string_lossy().into_owned(),
            kind: if directory {
                "Folder".into()
            } else {
                path.extension()
                    .map(|s| s.to_string_lossy().to_uppercase())
                    .unwrap_or_else(|| "Unknown".into())
            },
            path,
            directory,
            size: UNKNOWN_SIZE,
            modified: None,
        });
        if entries.len() == FIRST_NAMES_BATCH {
            first_rows(&entries)?;
        }
    }
    cancel.check().map_err(|e| e.to_string())?;
    Ok(entries)
}

pub(crate) fn enrich(entries: &mut [Entry], cancel: &CancelToken) -> Result<(), String> {
    if entries.len() < 512 {
        for entry in entries {
            cancel.check().map_err(|e| e.to_string())?;
            if let Ok(metadata) = std::fs::metadata(&entry.path) {
                entry.directory = metadata.is_dir();
                entry.size = metadata.len();
                entry.modified = metadata.modified().ok();
                entry.stamp = metadata.is_file().then(|| metadata.into());
            }
        }
        return Ok(());
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8);
    let chunk_size = entries.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in entries.chunks_mut(chunk_size) {
            handles.push(scope.spawn(move || -> Result<(), String> {
                for (index, entry) in chunk.iter_mut().enumerate() {
                    if index % 64 == 0 {
                        cancel.check().map_err(|e| e.to_string())?;
                    }
                    if let Ok(metadata) = std::fs::metadata(&entry.path) {
                        entry.directory = metadata.is_dir();
                        entry.size = metadata.len();
                        entry.modified = metadata.modified().ok();
                        entry.stamp = metadata.is_file().then(|| metadata.into());
                    }
                }
                cancel.check().map_err(|e| e.to_string())
            }));
        }
        for handle in handles {
            handle
                .join()
                .map_err(|_| "Browser metadata enrichment worker panicked".to_string())??;
        }
        Ok(())
    })
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Type,
    Modified,
}

fn compare_ascii_ci(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
}

fn compare_names(left: &str, right: &str) -> std::cmp::Ordering {
    if left.is_ascii() && right.is_ascii() {
        compare_ascii_ci(left, right)
    } else {
        left.to_lowercase().cmp(&right.to_lowercase())
    }
}

pub fn ordered(
    entries: &[Entry],
    query: &str,
    kind: &str,
    sort: Sort,
    descending: bool,
) -> Vec<Entry> {
    let query = query.to_lowercase();
    let mut result: Vec<_> = entries
        .iter()
        .filter(|e| {
            (query.is_empty() || e.name.to_lowercase().contains(&query))
                && (e.directory || kind.is_empty() || e.kind == kind)
        })
        .cloned()
        .collect();
    result.sort_by(|a, b| {
        let primary = match sort {
            Sort::Name => compare_names(&a.name, &b.name),
            Sort::Size => a.size.cmp(&b.size),
            Sort::Type => a.kind.cmp(&b.kind),
            Sort::Modified => a.modified.cmp(&b.modified),
        };
        let order = primary
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path));
        b.directory
            .cmp(&a.directory)
            .then_with(|| unknown(a, sort).cmp(&unknown(b, sort)))
            .then_with(|| if descending { order.reverse() } else { order })
    });
    result
}

/// Cancel between merge units rather than hiding an unbounded sort in GTK.
pub(crate) fn sort_entries(
    entries: &mut Vec<std::sync::Arc<Entry>>,
    sort: Sort,
    descending: bool,
    cancel: &CancelToken,
) -> Result<(), String> {
    let len = entries.len();
    if len <= 1 {
        return cancel.check().map_err(|e| e.to_string());
    }
    // Precompute lowercase keys only for non-ASCII names so ASCII-only folders
    // pay zero per-entry heap allocations and avoid repeated `is_ascii()` scans.
    let lower_keys: Option<Vec<Option<String>>> = if sort == Sort::Name {
        let mut any_non_ascii = false;
        for entry in entries.iter() {
            if !entry.name.is_ascii() {
                any_non_ascii = true;
                break;
            }
        }
        any_non_ascii.then(|| {
            entries
                .iter()
                .map(|entry| (!entry.name.is_ascii()).then(|| entry.name.to_lowercase()))
                .collect()
        })
    } else {
        None
    };
    let compare_indices = |li: usize, ri: usize| {
        let a = &entries[li];
        let b = &entries[ri];
        let primary = match sort {
            Sort::Name => match lower_keys.as_deref() {
                None => compare_ascii_ci(&a.name, &b.name),
                Some(keys) => match (&keys[li], &keys[ri]) {
                    (None, None) => compare_ascii_ci(&a.name, &b.name),
                    (Some(la), Some(rb)) => la.cmp(rb),
                    (Some(la), None) => la
                        .bytes()
                        .cmp(b.name.bytes().map(|c| c.to_ascii_lowercase())),
                    (None, Some(rb)) => a
                        .name
                        .bytes()
                        .map(|c| c.to_ascii_lowercase())
                        .cmp(rb.bytes()),
                },
            },
            Sort::Size => a.size.cmp(&b.size),
            Sort::Type => a.kind.cmp(&b.kind),
            Sort::Modified => a.modified.cmp(&b.modified),
        };
        let order = primary
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path));
        b.directory
            .cmp(&a.directory)
            .then_with(|| unknown(a, sort).cmp(&unknown(b, sort)))
            .then_with(|| if descending { order.reverse() } else { order })
    };
    // Sort `usize` indices rather than cloning `Arc<Entry>` `N log N` times.
    let mut order: Vec<usize> = (0..len).collect();
    let mut target = vec![0usize; len];
    let mut width = 1;
    while width < len {
        for start in (0..len).step_by(width * 2) {
            let mid = (start + width).min(len);
            let end = (mid + width).min(len);
            let (mut left, mut right) = (start, mid);
            for (offset, output) in target[start..end].iter_mut().enumerate() {
                if offset % 1024 == 0 {
                    cancel.check().map_err(|e| e.to_string())?;
                }
                if left < mid
                    && (right == end || !compare_indices(order[left], order[right]).is_gt())
                {
                    *output = order[left];
                    left += 1;
                } else {
                    *output = order[right];
                    right += 1;
                }
            }
        }
        std::mem::swap(&mut order, &mut target);
        width *= 2;
    }
    cancel.check().map_err(|e| e.to_string())?;
    let mut slots: Vec<Option<std::sync::Arc<Entry>>> = entries.drain(..).map(Some).collect();
    for idx in order {
        entries.push(slots[idx].take().expect("unique permutation index"));
    }
    Ok(())
}

fn unknown(entry: &Entry, sort: Sort) -> bool {
    match sort {
        Sort::Size => entry.size == UNKNOWN_SIZE,
        Sort::Modified => entry.modified.is_none(),
        _ => false,
    }
}

/// Adjacent image is intentionally separate from the next document tab.
pub fn adjacent(entries: &[Entry], current: &Path, forward: bool) -> Option<PathBuf> {
    let images: Vec<_> = entries.iter().filter(|e| image_candidate(e)).collect();
    let at = images.iter().position(|e| e.path == current)?;
    let next = if forward {
        at.checked_add(1)?
    } else {
        at.checked_sub(1)?
    };
    images.get(next).map(|e| e.path.clone())
}

pub fn selection_positions(entries: &[Entry], selected: &[PathBuf]) -> Vec<u32> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| selected.contains(&e.path))
        .map(|(at, _)| at as u32)
        .collect()
}

/// Browser eligibility mirrors the existing Desktop import chooser, not preview codecs.
pub(crate) fn image_candidate(entry: &Entry) -> bool {
    !entry.directory
        && entry
            .path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                [
                    "vlys", "jpg", "jpeg", "png", "tif", "tiff", "webp", "bmp", "gif", "jxl",
                    "svg", "exr", "nef", "raf", "heif", "heic", "avif",
                ]
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
            })
}

pub fn thumbnail_route(path: &Path) -> Result<(), String> {
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            [
                "jpg", "jpeg", "png", "tif", "tiff", "webp", "bmp", "gif", "jxl", "svg", "exr",
                "heif", "heic", "avif", "vlys", "raf", "nef",
            ]
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
    {
        Ok(())
    } else {
        Err("Thumbnail unavailable: this codec has no bounded Browser preview route. Open in Editor to import.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64) -> Entry {
        Entry {
            stamp: None,
            path: PathBuf::from(name),
            name: name.into(),
            kind: name.rsplit('.').next().unwrap().to_uppercase(),
            directory: false,
            size,
            modified: None,
        }
    }

    #[test]
    fn name_sort_matches_unicode_reference_for_five_thousand_entries() {
        let entries: Vec<_> = (0..5_000)
            .rev()
            .map(|index| {
                let prefix = ["Photo", "PHOTO", "photo", "Ångström", "ΟΣ"][index % 5];
                entry(&format!("{prefix}-{:04}.jpg", index / 5), 0)
            })
            .collect();
        let mut expected: Vec<_> = entries.iter().map(|entry| &entry.name).collect();
        expected.sort_by_cached_key(|name| (name.to_lowercase(), *name));
        let actual = ordered(&entries, "", "", Sort::Name, false);
        assert!(actual
            .iter()
            .map(|entry| &entry.name)
            .eq(expected.iter().copied()));
        let mut worker = entries.into_iter().map(std::sync::Arc::new).collect();
        sort_entries(&mut worker, Sort::Name, false, &CancelToken::default()).unwrap();
        assert!(worker
            .iter()
            .map(|entry| &entry.name)
            .eq(actual.iter().map(|entry| &entry.name)));
    }

    #[test]
    fn stable_filter_sort_and_adjacent_do_not_follow_tabs() {
        let entries = [entry("b.jpg", 2), entry("a.png", 4), entry("A.jpg", 2)];
        let sorted = ordered(&entries, "", "", Sort::Size, false);
        assert_eq!(
            sorted.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["A.jpg", "b.jpg", "a.png"]
        );
        assert_eq!(
            adjacent(&sorted, Path::new("b.jpg"), true),
            Some("a.png".into())
        );
        assert!(adjacent(&sorted, Path::new("outside.jpg"), true).is_none());
        assert_eq!(ordered(&entries, "a", "JPG", Sort::Name, true).len(), 1);
        assert!(thumbnail_route(Path::new("photo.NEF")).is_ok());
        for ext in [
            "webp", "BMP", "gif", "JXL", "svg", "exr", "heif", "heic", "avif",
        ] {
            let name = format!("sample.{ext}");
            assert!(
                image_candidate(&entry(&name, 10)),
                "{name} should be an image candidate"
            );
            assert!(
                thumbnail_route(Path::new(&name)).is_ok(),
                "{name} should have a thumbnail route"
            );
        }
        assert!(!image_candidate(&entry("notes.txt", 10)));
        assert!(thumbnail_route(Path::new("notes.txt")).is_err());
        assert_eq!(
            selection_positions(&sorted, &[PathBuf::from("b.jpg"), "filtered.png".into()]),
            [1]
        );
    }

    #[test]
    fn mixed_projection_keeps_directories_first_and_consumers_image_only() {
        let mut folder = entry("z.jpg", 100);
        folder.directory = true;
        folder.kind = "Folder".into();
        let mut other = entry("alpha", 0);
        other.directory = true;
        other.kind = "Folder".into();
        let entries = [
            entry("a.jpg", 1),
            folder,
            entry("note.txt", 4),
            entry("b.png", 8),
            other,
        ];
        for sort in [Sort::Name, Sort::Size, Sort::Type, Sort::Modified] {
            for descending in [false, true] {
                let ordered = ordered(&entries, "", "", sort, descending);
                assert!(ordered[..2].iter().all(|e| e.directory));
                assert!(ordered[2..].iter().all(|e| !e.directory));
                let mut worker: Vec<_> = entries.iter().cloned().map(std::sync::Arc::new).collect();
                sort_entries(&mut worker, sort, descending, &CancelToken::default()).unwrap();
                assert_eq!(
                    worker.iter().map(|e| &e.path).collect::<Vec<_>>(),
                    ordered.iter().map(|e| &e.path).collect::<Vec<_>>()
                );
            }
        }
        let filtered = ordered(&entries, "a", "PNG", Sort::Name, false);
        assert_eq!(
            filtered.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["alpha"]
        );
        let filtered = ordered(&entries, "", "PNG", Sort::Name, false);
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered.iter().filter(|e| image_candidate(e)).count(), 1);
        let ordered = ordered(&entries, "", "", Sort::Name, false);
        assert_eq!(
            adjacent(&ordered, Path::new("a.jpg"), true),
            Some("b.png".into())
        );
        assert_eq!(
            adjacent(&ordered, Path::new("b.png"), false),
            Some("a.jpg".into())
        );
        assert_eq!(adjacent(&ordered, Path::new("z.jpg"), true), None);
        assert_eq!(adjacent(&ordered, Path::new("note.txt"), true), None);
    }

    #[test]
    fn listing_is_nonrecursive_and_cancelled_requests_fail() {
        let directory = std::env::temp_dir().join(format!("vlys-browser-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("child")).unwrap();
        std::fs::write(directory.join("photo.jpg"), b"facts").unwrap();
        std::fs::write(directory.join("child/hidden.jpg"), b"child").unwrap();
        let cancel = CancelToken::default();
        let entries = list(&directory, &cancel).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.iter().find(|e| !e.directory).unwrap().size, 5);
        cancel.cancel();
        assert!(list(&directory, &cancel).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
