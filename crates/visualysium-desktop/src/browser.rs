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
}

pub fn list(path: &Path, cancel: &CancelToken) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
        cancel.check().map_err(|e| e.to_string())?;
        let item = item.map_err(|e| e.to_string())?;
        // Follow a local symlink once; never descend into a directory here.
        let path = item.path();
        let metadata = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let directory = metadata.is_dir();
        entries.push(Entry {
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
            size: metadata.len(),
            modified: metadata.modified().ok(),
        });
    }
    Ok(entries)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Type,
    Modified,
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
            e.name.to_lowercase().contains(&query)
                && (e.directory || kind.is_empty() || e.kind == kind)
        })
        .cloned()
        .collect();
    result.sort_by(|a, b| {
        let primary = match sort {
            Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Sort::Size => a.size.cmp(&b.size),
            Sort::Type => a.kind.cmp(&b.kind),
            Sort::Modified => a.modified.cmp(&b.modified),
        };
        let order = primary
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path));
        b.directory
            .cmp(&a.directory)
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
    let compare = |a: &Entry, b: &Entry| {
        let primary = match sort {
            Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Sort::Size => a.size.cmp(&b.size),
            Sort::Type => a.kind.cmp(&b.kind),
            Sort::Modified => a.modified.cmp(&b.modified),
        };
        let order = primary
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path));
        b.directory
            .cmp(&a.directory)
            .then_with(|| if descending { order.reverse() } else { order })
    };
    let mut target = entries.clone();
    let mut width = 1;
    while width < entries.len() {
        for start in (0..entries.len()).step_by(width * 2) {
            let mid = (start + width).min(entries.len());
            let end = (mid + width).min(entries.len());
            let (mut left, mut right) = (start, mid);
            for (offset, output) in target[start..end].iter_mut().enumerate() {
                if offset % 128 == 0 {
                    cancel.check().map_err(|e| e.to_string())?;
                }
                if left < mid && (right == end || !compare(&entries[left], &entries[right]).is_gt())
                {
                    *output = entries[left].clone();
                    left += 1;
                } else {
                    *output = entries[right].clone();
                    right += 1;
                }
            }
        }
        std::mem::swap(entries, &mut target);
        width *= 2;
    }
    cancel.check().map_err(|e| e.to_string())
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
        && matches!(
            entry
                .path
                .extension()
                .and_then(|s| s.to_str())
                .map(str::to_lowercase)
                .as_deref(),
            Some(
                "vlys"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "tif"
                    | "tiff"
                    | "exr"
                    | "nef"
                    | "raf"
                    | "heif"
                    | "heic"
                    | "avif"
            )
        )
}

pub fn thumbnail_route(path: &Path) -> Result<(), String> {
    match path.extension().and_then(|s| s.to_str()).map(str::to_lowercase).as_deref() {
        Some("jpg" | "jpeg" | "png" | "tif" | "tiff" | "vlys") => Ok(()),
        _ => Err("Thumbnail unavailable: this codec has no bounded Browser preview route. Open in Editor to import.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64) -> Entry {
        Entry {
            path: PathBuf::from(name),
            name: name.into(),
            kind: name.rsplit('.').next().unwrap().to_uppercase(),
            directory: false,
            size,
            modified: None,
        }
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
        assert!(thumbnail_route(Path::new("photo.NEF"))
            .unwrap_err()
            .contains("no bounded"));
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
