//! Fixed inventory shared by buttons, menu, search, help and key dispatch.
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub context: &'static str,
    pub shortcut: &'static str,
    pub keys: &'static [&'static str],
    pub unavailable: Option<&'static str>,
}
macro_rules! action {
    ($id:literal,$label:literal,$context:literal,$shortcut:literal,[$($key:literal),*]) => {
        Action {id:$id,label:$label,context:$context,shortcut:$shortcut,keys:&[$($key),*],unavailable:None}
    };
}
pub const INVENTORY: &[Action] = &[
    action!("new", "New document…", "Document", "Ctrl+N", ["<Control>n"]),
    action!("open", "Open…", "Document", "Ctrl+O", ["<Control>o"]),
    action!(
        "open-folder",
        "Open Folder…",
        "Browser",
        "Ctrl+Shift+O",
        ["<Control><Shift>o"]
    ),
    action!("browser", "Browser", "Browser", "BackSpace", []),
    action!("editor", "Viewer", "Browser", "", []),
    action!(
        "location",
        "Edit folder location",
        "Browser",
        "Ctrl+L",
        ["<Control>l"]
    ),
    action!("folder-back", "Back", "Browser", "Alt+Left", []),
    action!("folder-forward", "Forward", "Browser", "Alt+Right", []),
    action!("folder-up", "Parent folder", "Browser", "Alt+Up", []),
    action!("folder-refresh", "Refresh folder", "Browser", "", []),
    action!("browser-nav", "Show / hide folders", "Browser", "", []),
    action!(
        "browser-metadata",
        "Show / hide file metadata",
        "Browser",
        "",
        []
    ),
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
        ["<Control>1"]
    ),
    action!(
        "compare-pane-2",
        "Select comparison pane 2",
        "Comparison",
        "Ctrl+2",
        ["<Control>2"]
    ),
    action!(
        "compare-pane-3",
        "Select comparison pane 3",
        "Comparison",
        "Ctrl+3",
        ["<Control>3"]
    ),
    action!(
        "compare-pane-4",
        "Select comparison pane 4",
        "Comparison",
        "Ctrl+4",
        ["<Control>4"]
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
    action!("save", "Save", "Document", "Ctrl+S", ["<Control>s"]),
    action!(
        "save-as",
        "Save project as…",
        "Document",
        "Ctrl+Shift+S",
        ["<Control><Shift>s"]
    ),
    action!("export", "Export…", "Document", "Ctrl+E", ["<Control>e"]),
    action!(
        "close",
        "Close document",
        "Document",
        "Ctrl+W",
        ["<Control>w"]
    ),
    action!(
        "quit",
        "Quit Visualysium",
        "Document",
        "Ctrl+Q",
        ["<Control>q"]
    ),
    action!("undo", "Undo", "History", "Ctrl+Z", ["<Control>z"]),
    action!(
        "redo",
        "Redo",
        "History",
        "Ctrl+Shift+Z",
        ["<Control><Shift>z"]
    ),
    action!(
        "search",
        "Search actions…",
        "Workspace",
        "Ctrl+K",
        ["<Control>k"]
    ),
    action!("fit", "Fit photograph", "View", "Ctrl+0", ["<Control>0"]),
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
            "<Control>plus",
            "<Control>equal",
            "<Control><Shift>plus",
            "<Control>KP_Add"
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
            "<Control>minus",
            "<Control>KP_Subtract"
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
    action!("edit-image", "Edit Image", "View", "", []),
    action!("histogram", "Histogram", "View", "", []),
    action!("properties", "EXIF", "View", "", []),
    action!("smoothing", "Smoothing", "View", "", []),
    action!("curve-visibility", "Show Curves", "View", "", []),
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
        ["<Control>j"]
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
        ["<Control>a"]
    ),
    action!(
        "deselect",
        "Deselect",
        "Selection",
        "Ctrl+Shift+A",
        ["<Control><Shift>a"]
    ),
    action!(
        "selection-invert",
        "Invert selection",
        "Selection",
        "Ctrl+I",
        ["<Control>i"]
    ),
    action!(
        "selection-apply",
        "Apply selection preview",
        "Selection",
        "Ctrl+Return",
        ["<Control>Return"]
    ),
    action!(
        "selection-cancel",
        "Cancel selection preview",
        "Selection",
        "Escape",
        ["Escape"]
    ),
    action!(
        "selection-copy",
        "Copy selection",
        "Selection",
        "Ctrl+C",
        ["<Control>c"]
    ),
    action!("marquee", "Marquee selection", "Tools", "M", ["m"]),
    action!("freehand", "Freehand / Polygon", "Tools", "L", ["l"]),
    action!("contiguous", "Contiguous selection", "Tools", "W", ["w"]),
    action!("brush", "Brush", "Tools", "B", ["b"]),
    action!("eraser", "Eraser", "Tools", "E", ["e"]),
    action!("gradient", "Gradient", "Tools", "G", ["g"]),
    action!("clone", "Clone", "Tools", "S", ["s"]),
    action!("heal", "Heal", "Tools", "H", ["h"]),
    action!("sampler", "Colour sampler", "Tools", "I", ["i"]),
    action!("text", "Editable text", "Tools", "", []),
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
        ["<Control>comma"]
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
    fn image_readout_actions_use_exif_and_exclude_retired_chrome() {
        assert_eq!(get("properties").label, "EXIF");
        assert!(INVENTORY
            .iter()
            .all(|action| !["hud-pin", "reset-layout"].contains(&action.id)));
    }

    #[test]
    fn comparison_and_editor_share_zoom_keys_and_four_distinct_pane_keys() {
        for (id, key) in [
            ("toggle-actual", "1"),
            ("zoom-200", "2"),
            ("zoom-300", "3"),
            ("zoom-400", "4"),
            ("fit", "<Control>0"),
            ("compare-pane-1", "<Control>1"),
            ("compare-pane-2", "<Control>2"),
            ("compare-pane-3", "<Control>3"),
            ("compare-pane-4", "<Control>4"),
            ("compare-selected", "p"),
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
        assert_eq!(get("export").keys, ["<Control>e"]);
        assert_eq!(get("preferences").keys, ["<Control>comma"]);
    }
    #[test]
    fn editor_tool_keys_are_unique_and_available_as_navigation() {
        for key in ["v", "c", "m", "l", "w", "b", "e", "g", "s", "h", "i"] {
            let tools = INVENTORY
                .iter()
                .filter(|a| a.context == "Tools" && a.keys.contains(&key))
                .collect::<Vec<_>>();
            assert_eq!(tools.len(), 1, "tool shortcut {key}");
            assert!(tools[0].unavailable.is_none());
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
