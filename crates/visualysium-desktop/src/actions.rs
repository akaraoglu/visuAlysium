//! Fixed inventory shared by buttons, menu, search, help and key dispatch.
use std::borrow::Cow;

pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub context: &'static str,
    pub shortcut: &'static str,
    pub keys: &'static [&'static str],
    pub unavailable: Option<&'static str>,
}
impl Action {
    /// Display-formatted default shortcut (`⌘` on macOS, `Ctrl+` elsewhere).
    pub fn shortcut_label(&self) -> Cow<'static, str> {
        #[cfg(target_os = "macos")]
        if self.shortcut.contains("Ctrl+") {
            return Cow::Owned(self.shortcut.replace("Ctrl+", "⌘"));
        }
        Cow::Borrowed(self.shortcut)
    }
}
macro_rules! action {
    ($id:literal,$label:literal,$context:literal,$shortcut:literal,[$($key:literal),*]) => {
        Action {id:$id,label:$label,context:$context,shortcut:$shortcut,keys:&[$($key),*],unavailable:None}
    };
}
pub const INVENTORY: &[Action] = &[
    action!("new", "New document…", "Document", "Ctrl+N", ["<Primary>n"]),
    action!("open", "Open…", "Document", "Ctrl+O", ["<Primary>o"]),
    action!(
        "open-folder",
        "Open Folder…",
        "Browser",
        "Ctrl+Shift+O",
        ["<Primary><Shift>o"]
    ),
    action!("browser", "Browser", "Browser", "BackSpace", []),
    action!("editor", "Viewer", "Browser", "", []),
    action!(
        "location",
        "Edit folder location",
        "Browser",
        "Ctrl+L",
        ["<Primary>l"]
    ),
    action!("folder-back", "Back", "Browser", "Alt+Left", []),
    action!("folder-forward", "Forward", "Browser", "Alt+Right", []),
    action!("folder-up", "Parent folder", "Browser", "Alt+Up", []),
    action!("folder-refresh", "Refresh folder", "Browser", "", []),
    action!("browser-nav", "Show / hide folders", "Browser", "", []),
    action!("open-selected", "Open Selected", "Browser", "", []),
    action!(
        "compare-selected",
        "Compare Selected",
        "Browser",
        "P",
        ["p"]
    ),
    action!(
        "compare-pane-1",
        "Select comparison pane 1",
        "Comparison",
        "Ctrl+1",
        ["<Primary>1"]
    ),
    action!(
        "compare-pane-2",
        "Select comparison pane 2",
        "Comparison",
        "Ctrl+2",
        ["<Primary>2"]
    ),
    action!(
        "compare-pane-3",
        "Select comparison pane 3",
        "Comparison",
        "Ctrl+3",
        ["<Primary>3"]
    ),
    action!(
        "compare-pane-4",
        "Select comparison pane 4",
        "Comparison",
        "Ctrl+4",
        ["<Primary>4"]
    ),
    action!("comparison", "Comparison workspace", "Browser", "", []),
    action!("filmstrip", "Show / hide filmstrip", "Browser", "", ["F9"]),
    action!(
        "previous-image",
        "Previous image in folder",
        "Browser",
        "Alt+Left",
        ["<Alt>Left"]
    ),
    action!(
        "next-image",
        "Next image in folder",
        "Browser",
        "Alt+Right",
        ["<Alt>Right"]
    ),
    action!("save", "Save", "Document", "Ctrl+S", ["<Primary>s"]),
    action!(
        "save-as",
        "Save project as…",
        "Document",
        "Ctrl+Shift+S",
        ["<Primary><Shift>s"]
    ),
    action!("export", "Export…", "Document", "Ctrl+E", ["<Primary>e"]),
    action!(
        "close",
        "Close document",
        "Document",
        "Ctrl+W",
        ["<Primary>w"]
    ),
    action!(
        "quit",
        "Quit Visualysium",
        "Document",
        "Ctrl+Q",
        ["<Primary>q"]
    ),
    action!("undo", "Undo", "History", "Ctrl+Z", ["<Primary>z"]),
    action!(
        "redo",
        "Redo",
        "History",
        "Ctrl+Shift+Z",
        ["<Primary><Shift>z"]
    ),
    action!(
        "search",
        "Search actions…",
        "Workspace",
        "Ctrl+K",
        ["<Primary>k"]
    ),
    action!("fit", "Fit photograph", "View", "Ctrl+0", ["<Primary>0"]),
    action!("actual", "Actual pixels · 100%", "View", "", []),
    action!("toggle-actual", "Toggle fit / actual", "View", "1", ["1"]),
    action!(
        "zoom-in",
        "Zoom in",
        "View",
        "+",
        [
            "plus",
            "equal",
            "<Shift>plus",
            "KP_Add",
            "<Primary>plus",
            "<Primary>equal",
            "<Primary><Shift>plus",
            "<Primary>KP_Add"
        ]
    ),
    action!(
        "zoom-out",
        "Zoom out",
        "View",
        "−",
        [
            "minus",
            "KP_Subtract",
            "<Primary>minus",
            "<Primary>KP_Subtract"
        ]
    ),
    action!("zoom-200", "Zoom to 200%", "View", "2", ["2"]),
    action!("zoom-300", "Zoom to 300%", "View", "3", ["3"]),
    action!("zoom-400", "Zoom to 400%", "View", "4", ["4"]),
    action!(
        "pan",
        "Pan · hold Space and drag",
        "Canvas",
        "Space",
        ["space"]
    ),
    action!("pan-left", "Pan left", "Canvas", "←", ["Left"]),
    action!("pan-right", "Pan right", "Canvas", "→", ["Right"]),
    action!("pan-up", "Pan up", "Canvas", "↑", ["Up"]),
    action!("pan-down", "Pan down", "Canvas", "↓", ["Down"]),
    action!("before", "Toggle opening reference", "Compare", "", []),
    action!("wipe", "Before / after wipe", "Compare", "", []),
    action!("hold-before", "Hold opening reference", "Compare", "", []),
    action!(
        "panels",
        "Show / hide panels from canvas",
        "Workspace",
        "Tab",
        ["Tab"]
    ),
    action!("focus-next", "Next region", "Workspace", "F6", ["F6"]),
    action!(
        "focus-prev",
        "Previous region",
        "Workspace",
        "Shift+F6",
        ["<Shift>F6"]
    ),
    action!("viewer", "View Image", "View", "", []),
    action!("edit-image", "Edit Image", "View", "E", ["e"]),
    action!("histogram", "Histogram", "View", "", []),
    action!("properties", "EXIF", "View", "", []),
    action!("smoothing", "Smoothing", "View", "", []),
    action!("keep-view", "Keep zoom & pan", "View", "", []),
    action!("fullscreen", "Fullscreen", "Workspace", "F11", ["F11"]),
    action!(
        "help",
        "Keyboard and capabilities",
        "Workspace",
        "F1",
        ["F1"]
    ),
    action!("rename", "Rename layer…", "Layer", "F2", ["F2"]),
    action!(
        "duplicate",
        "Duplicate layer",
        "Layer",
        "Ctrl+J",
        ["<Primary>j"]
    ),
    action!("delete-layer", "Delete layer", "Layer", "", []),
    action!("layer-up", "Move layer up", "Layer", "", []),
    action!("layer-down", "Move layer down", "Layer", "", []),
    action!("add-adjustment", "Add adjustment", "Adjustments", "", []),
    action!(
        "reset-adjustment",
        "Reset selected adjustment",
        "Adjustments",
        "",
        []
    ),
    action!(
        "remove-adjustment",
        "Remove selected adjustment",
        "Adjustments",
        "",
        []
    ),
    action!("retry", "Retry preview / open", "Background work", "", []),
    action!(
        "cancel-work",
        "Cancel background operation",
        "Background work",
        "",
        []
    ),
    action!("navigate", "Move / Navigate", "Tools", "V", ["v"]),
    action!(
        "photography",
        "Photography · Tone / Colour / Detail",
        "Tools",
        "",
        []
    ),
    action!("curves", "Curves", "Tools", "", []),
    action!("crop", "Crop", "Tools", "C", ["c"]),
    action!("rotate", "Rotate / Flip / Straighten", "Tools", "", []),
    action!("resize", "Resize", "Tools", "", []),
    action!("transform", "Affine / Perspective", "Tools", "", []),
    action!("masks", "Layers / Masks", "Tools", "", []),
    action!(
        "select-all",
        "Select All",
        "Selection",
        "Ctrl+A",
        ["<Primary>a"]
    ),
    action!(
        "deselect",
        "Deselect",
        "Selection",
        "Ctrl+Shift+A",
        ["<Primary><Shift>a"]
    ),
    action!(
        "selection-invert",
        "Invert selection",
        "Selection",
        "Ctrl+I",
        ["<Primary>i"]
    ),
    action!(
        "selection-apply",
        "Apply selection preview",
        "Selection",
        "Ctrl+Return",
        ["<Primary>Return"]
    ),
    action!(
        "selection-cancel",
        "Cancel selection preview",
        "Selection",
        "Escape",
        ["Escape"]
    ),
    action!("selection-copy", "Copy selection", "Selection", "", []),
    action!(
        "copy-active-image",
        "Copy Image",
        "File",
        "Ctrl+C",
        ["<Primary>c"]
    ),
    action!("marquee", "Marquee selection", "Tools", "M", ["m"]),
    action!("freehand", "Freehand / Polygon", "Tools", "L", ["l"]),
    action!("contiguous", "Contiguous selection", "Tools", "W", ["w"]),
    action!(
        "duplicate-adjustment",
        "Duplicate selected adjustment",
        "Adjustments",
        "",
        []
    ),
    action!("adjustment-up", "Move adjustment up", "Adjustments", "", []),
    action!(
        "adjustment-down",
        "Move adjustment down",
        "Adjustments",
        "",
        []
    ),
    action!("history", "History / Named Snapshots…", "Workflow", "", []),
    action!("presets", "Presets…", "Workflow", "", []),
    action!("batch", "Batch queue…", "Workflow", "", []),
    action!(
        "preferences",
        "Preferences…",
        "Workspace",
        "Ctrl+,",
        ["<Primary>comma"]
    ),
    action!("shortcuts", "Edit shortcuts…", "Workspace", "", []),
    action!("recovery", "Recover unsaved work…", "Workspace", "", []),
    action!(
        "about",
        "About / Build and capabilities…",
        "Workspace",
        "",
        []
    ),
];
pub fn get(id: &str) -> &'static Action {
    INVENTORY
        .iter()
        .find(|a| a.id == id)
        .expect("fixed workspace action")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_image_and_action_search_have_distinct_defaults() {
        assert_eq!(get("edit-image").shortcut_label(), "E");
        assert_eq!(get("edit-image").keys, &["e"]);
        assert_eq!(get("search").keys, &["<Primary>k"]);
        let copy = get("copy-active-image");
        assert_eq!((copy.label, copy.context), ("Copy Image", "File"));
        assert_eq!(copy.shortcut_label(), "Ctrl+C");
        assert_eq!(copy.keys, &["<Primary>c"]);
        assert!(get("selection-copy").keys.is_empty());
    }

    #[test]
    fn image_readout_actions_use_exif_and_exclude_retired_chrome() {
        assert_eq!(get("properties").label, "EXIF");
        assert!(INVENTORY.iter().all(|action| {
            ![
                "hud-pin",
                "reset-layout",
                "browser-metadata",
                "curve-visibility",
                "brush",
                "eraser",
                "gradient",
                "clone",
                "heal",
                "sampler",
                "text",
            ]
            .contains(&action.id)
        }));
    }

    #[test]
    fn comparison_and_editor_share_zoom_keys_and_four_distinct_pane_keys() {
        for (id, key) in [
            ("toggle-actual", "1"),
            ("zoom-200", "2"),
            ("zoom-300", "3"),
            ("zoom-400", "4"),
            ("fit", "<Primary>0"),
            ("compare-pane-1", "<Primary>1"),
            ("compare-pane-2", "<Primary>2"),
            ("compare-pane-3", "<Primary>3"),
            ("compare-pane-4", "<Primary>4"),
            ("compare-selected", "p"),
            ("edit-image", "e"),
        ] {
            assert!(get(id).keys.contains(&key));
            assert_eq!(
                INVENTORY.iter().filter(|a| a.keys.contains(&key)).count(),
                1
            );
        }
        assert!(get("actual").keys.is_empty());
        assert!(INVENTORY.iter().all(|action| !action.keys.contains(&"5")));
    }
    #[test]
    fn workflow_surfaces_are_searchable_navigation_actions() {
        for id in [
            "history",
            "presets",
            "batch",
            "export",
            "preferences",
            "shortcuts",
            "recovery",
            "about",
        ] {
            let action = get(id);
            assert!(
                action.unavailable.is_none(),
                "{id} must open its native surface"
            );
            assert!(!action.label.is_empty());
        }
        assert_eq!(get("export").keys, ["<Primary>e"]);
        assert_eq!(get("preferences").keys, ["<Primary>comma"]);
    }
    #[test]
    fn editor_tool_keys_are_unique_and_available_as_navigation() {
        for key in ["v", "c", "m", "l", "w"] {
            let tools = INVENTORY
                .iter()
                .filter(|a| a.context == "Tools" && a.keys.contains(&key))
                .collect::<Vec<_>>();
            assert_eq!(tools.len(), 1, "tool shortcut {key}");
            assert!(tools[0].unavailable.is_none());
        }
        for removed in ["b", "e", "g", "s", "h", "i"] {
            assert!(
                INVENTORY
                    .iter()
                    .all(|a| !(a.context == "Tools" && a.keys.contains(&removed))),
                "removed stub tool hotkey {removed} must not remain bound"
            );
        }
    }
    #[test]
    fn inventory_has_unique_ids_and_honest_future_actions() {
        let mut ids = std::collections::BTreeSet::new();
        for a in INVENTORY {
            assert!(ids.insert(a.id));
            if a.context == "Planned" {
                assert!(a.unavailable.is_some());
                assert!(a.keys.is_empty());
            }
        }
        for key in [
            "new",
            "open",
            "save",
            "save-as",
            "close",
            "search",
            "fit",
            "toggle-actual",
            "rename",
            "duplicate",
            "fullscreen",
            "help",
        ] {
            assert!(!get(key).keys.is_empty());
        }
    }
}
