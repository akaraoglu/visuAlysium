# visuAlysium · Cycle 14 brand and opening experience

**T161 · Design draft for Project Lead review · GTK4, libadwaita, CSS and Cairo**

Assume **Tier 2 – Studio** because the handoff assigns no numbered tier. The first job is to open a photograph, browse a folder or resume a location. Launch directly into the usable workspace. A keyboard user can press Enter immediately. There is no splash, onboarding step or timed reveal.

## Direction and evidence

Choose a **centered photographic title plate** on the existing Precision Darkroom stage. Pair the luminous palette with a newly typeset serif name on one vertical axis, then a single blue Open button, three quieter choices, a drop hint and the user's locations. A pair of fine registration marks beside the emblem responds to file drags. The mark supplies the warmth, the controls retain the editor's cool accent. Leave the surrounding stage bare.

A split layout with a brand panel to the left and a directory list to the right loses its visual balance with no history. Placing the list beside the actions also breaks the tested vertical ordering. At 900×700 the centered design still leaves 33 px above and 49 px below the fullest composition. At 1280×800 it centers the first-use experience without reserving a blank shelf. At 1920×1080 only the identity and the surrounding space grow appreciably. Keep paths and actions within a short scan.

Implementation anchors are relative to `crates/visualysium-desktop/`.

| Location | Current behavior and required change |
|---|---|
| `src/workspace.rs:307–327,399–500,1193–1218` | Retain the 40 px overlay slot and header controls. Replace the StatusPage and clipped 224×128 banner with the composition below in the same stack child. |
| `src/workspace.rs:1649–1661,1820–1828` | The welcome page also handles opening and failure. Keep those branches. Use active tab presence to choose the title style. The menu code at 1210 is separate. |
| `src/workspace/browser.rs:1876,2741,5245,7030–7170` | Reuse the existing vertical box, persisted locations, refresh, folder request and focus behavior. The current store is a list of paths with an eight-entry limit. |
| `src/workspace/preferences.rs:6–45`, `src/app.rs`, `resources/style.css` §§1, 9, 10, 17 and final System rules | Keep palette resolution and theme notifications. Retire the slate-image selection, frame, shadow and broad welcome title styling. Scope changes to these surfaces. |
| `src/workspace/workflows.rs:830` | Keep the existing About workflow, metadata, Diagnostics and Close. |
| `tests/browser_smoke.rs:257–393`, `tests/desktop_smoke.rs:44` | Preserve the native widget relationships, geometry and window title detailed below. |

## Brand and typography

Use **VISUALYSIUM** literally in the three display labels. Use **visuAlysium** in product prose and the launcher name. Keep the native main window title `Visualysium`, existing workflow title `About Visualysium`, and technical identifiers intact. Give each display label the spoken name “Visualysium”. Mark redundant image and drawing nodes as presentation and keep them out of focus traversal.

Use `APP_ICON_RESOURCE` for all three emblems. Its source is `resources/icons/512x512/apps/io.github.visualysium.Visualysium.png`. Preserve the complete square, transparency, original dark thumb hole and coral-to-amber color. At half-alpha the visible bounds are x=15–498, y=50–460 inclusive. This built-in breathing room is part of the spacing below. Scale once from 512 at the actual device scale with high-quality filtering. Never crop, tint, stretch or add a tile. The largest render at 2× is 352 physical px.

Keep `WELCOME_LOGO_DARK_RESOURCE` and `WELCOME_LOGO_SLATE_RESOURCE` bundled for resource compatibility and as art references. The inspected black banner is 1303×746 and the slate file is **1670×918**. Both bake in opaque backgrounds and fine custom letterforms. Live serif type echoes their proportions and stroke contrast. It is an approximation of the artwork, with stronger hairlines at small sizes.

```css
.brand-wordmark {
  font-family: "Noto Serif Display", "Didot", "Palatino Linotype", "Palatino", "Georgia", "Noto Serif", "Liberation Serif", "DejaVu Serif", serif;
  font-style: normal;
  font-variant: normal;
  font-feature-settings: "kern" 1;
  text-shadow: none;
}
```

| Label | Size / weight | Letter spacing | Line slot | Paired emblem |
|---|---|---|---|---|
| Hero compact | 40 px / 400 | 2 px | 58 px | 128 px |
| Hero standard | 46 px / 400 | 2.5 px | 66 px | 152 px |
| Hero wide | 52 px / 400 | 3 px | 76 px | 176 px |
| Header brand | 16 px / 500 | 1 px | 26 px | 20 px at start |
| About | 26 px / 400 | 1.5 px | 38 px | 56 px at start |

These are optical sizes at default text scale. Use the display cut throughout, normal capitals, native kerning and GTK `letter-spacing` once on the label. Avoid simulated small caps, inserted spaces, synthetic outlines and dependence on a variable font axis. Use the closest installed weight. Center each single line within its slot. Locally measured Pango logical sizes with Noto Serif Display were 291×55, 334×64 and 378×72 for the heroes, 118×23 for the header and 191×36 for About. Allow font variation. Even the measured DejaVu Serif wide fallback fits at 424×62. All other text inherits the desktop UI sans, falling back to `"Cantarell", "Noto Sans", sans-serif`, zero tracking, normal case. All assets and fonts are local.

## Main header

- Keep the non-measuring `gtk::Overlay` header over its 40 px slot. Fill with `@v_dock` and draw a 1 px inset bottom line in `@v_line`. Center children at y=20. Use 10 px outer insets, honoring the platform's window control side. Measure gaps after GTK's own spacing.
- Start cluster in reading order, with a single 20×20 `gtk::Image#workspace-brand-icon`, 10 px clear gap, then the recessed Browser / Editor switcher. Replace the old asymmetric icon margins. Mode shell is 30 px high, 1 px line, 2 px inner padding, 7 px radius. Two minimum 80×24 outer buttons, 2 px gap, 5 px radius, 12.5 px sans 500, active 600. Use stage for the well and selected fill with a 1 px selected rule for the current mode. Retain native mode semantics, shortcuts and tooltips.
- End cluster has `#main-menu` at 28×28, 8 px to native controls when adjacent. Keep the header draggable in unused space. Mirror the clusters in RTL. Place a non-homogeneous, transition-free `gtk::Stack.workspace-document-title` in the title slot with strict Adw centering. Reserve equal space on each side equal to the wider measured cluster including its outside inset plus 12 px. Cap the center at 480 px.
- With no active tab show the serif brand in `@v_dock_ink`. With any active tab use a separate plain `gtk::Label` containing verbatim `tab.title`, 13 px sans 600, 22 px slot, middle ellipsis, one line, full tooltip and accessible name. Keep extension and case visible. Opening, failed, unsaved, Browser and comparison views follow that same tab rule. A file named VISUALYSIUM remains sans. Clear the file tooltip on last close. Swap atomically, without disturbing focus or changing the native title.
- For constrained widths first reduce the brand tracking to 0 and size to 14 px, then hide only the redundant center brand if it cannot fit. Keep filename ellipsis and controls usable. At enlarged text sizes grow the slot with its tallest control plus 10 px when required. Default height stays 40 px.

## Landing stage

Use the actual allocated welcome stage, below the main header and above the status row. Empty viewer mode has no tool rail, inspector, photo action bar or filmstrip taking space. Retain the 26 px status row and existing notice and opening-progress overlays. Recalculate from the allocation after any chrome change.

```text
existing gtk::Stack child "welcome"
└─ gtk::Overlay.workspace-welcome                          fill @v_stage
   ├─ gtk::DrawingArea                                    background, registration marks
   └─ centered gtk::Box vertical                          overlay, spacing 0
      ├─ gtk::DrawingArea#welcome-logo                    square emblem only
      ├─ gtk::Label.brand-wordmark                        heading
      ├─ gtk::Box                                         opening/error only
      ├─ gtk::Button#welcome-open-photo.suggested-action
      ├─ gtk::Box#welcome-actions                         secondary buttons only
      ├─ gtk::Label                                       drop cue
      └─ adw::Clamp recents_group                         hidden when empty
         └─ gtk::Box vertical
            ├─ gtk::Label.recents-heading
            └─ gtk::ScrolledWindow.recents-card
               └─ gtk::Viewport                           scroll_to_focus
                  └─ gtk::Box#welcome-recents.recent-locations
                     └─ gtk::Box.recent-location × n
                        ├─ gtk::Button#recent-open
                        └─ gtk::Button#recent-remove
```

Keep `welcome-logo` as the existing drawing-area hook, painting the transparent emblem with uniform contain scaling and Cairo Filter::Best. Use a non-measuring content overlay so the hidden welcome child cannot force the canvas minimum. Give it its measured height and a 16 px bottom margin to produce the upward optical shift below. Disable targeting and focus only on the drawing layers. Center a 464 px column horizontally, with at least 24 px on each side. All dimensions are outer logical pixels, including any padding. Set spacing explicitly through child margins, keep the wordmark slot flush against the emblem square and remove StatusPage defaults.

| Stage allocation | Compact | Standard | Wide |
|---|---:|---:|---:|
| Minimum width and height for this preset | fallback | 1040×680 | 1520×880 |
| Emblem + wordmark slots | 128 + 58 | 152 + 66 | 176 + 76 |
| Gap to Open | 18 | 22 | 28 |
| Open width × height | 208×42 | 224×44 | 240×46 |
| Gap to secondary row | 10 | 12 | 12 |
| Secondary row width × height | 464×36 | 464×36 | 464×36 |
| Gap to drop cue | 12 | 12 | 14 |
| Drop cue slot | 20 | 20 | 20 |
| Gap to visible group only | 20 | 24 | 32 |
| Group heading + gap + list | 20 + 8 + V | 20 + 8 + V | 20 + 8 + V |

Choose the largest fitting preset by **both** dimensions. For count n, V = 36 × min(n, 5). At zero hide the entire clamp and remove its leading gap. Sum visible slots and gaps to get B. Use stage-relative top = floor((stage height − B) / 2) − 8. When measuring screenshots add the actual header height to every y below. These are computed targets at default scale, with no notice showing.

| Window | n | Stage H | B | Emblem top | Wordmark slot top | Open top | Secondary top | Cue top | Viewport top | Space below |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 900×700 | 0 | 634 | 324 | 147 | 275 | 351 | 403 | 451 | — | 163 |
| 900×700 | 8 | 634 | 552 | 33 | 161 | 237 | 289 | 337 | 405 | 49 |
| 1280×800 | 0 | 734 | 364 | 177 | 329 | 417 | 473 | 521 | — | 193 |
| 1280×800 | 8 | 734 | 596 | 61 | 213 | 301 | 357 | 405 | 477 | 77 |
| 1920×1080 | 0 | 1014 | 408 | 295 | 471 | 575 | 633 | 683 | — | 311 |
| 1920×1080 | 8 | 1014 | 648 | 175 | 351 | 455 | 513 | 563 | 643 | 191 |

### Light and drag feedback

Use Cairo on the full stage, anchored to the allocated logo center. Behind the mark paint one elliptical radial wash with radii 1.55 and 0.50 times the emblem slot side respectively. Stops at 0, 0.55, 1 use the theme peak alpha, 40% of that alpha and zero. End before the wordmark. No frame, vignette, noise, shadow, image background or animation loop.

Place a mirrored pair of horizontal photographic registration lines at emblem mid-height. Start each 24 px beyond the square, extend 48 px outward and end in a centered 5 px vertical tick. Use 1 logical px strokes at 55% of `@v_line`, snapped to device boundaries. Omit when there is insufficient room. These are decorative, never controls.

Center “Drop a photo or folder anywhere in this window” in 12.5 px regular quiet sans. For an accepted drag use “Release to open”, 600 stage ink. Replace ticks with four 18×18 corner marks, 2 px `@v_rule`, inset 14 px from the stage edges. The whole existing window drop target remains live. For rejected data retain the native rejection cursor and show “Choose a local photo or folder” during the drag if rejection is known. Clear on leave, cancel or drop. Never intercept a drop in the artwork or change keyboard focus on drag enter.

### Actions, focus and recovery

| Order | Exact visible button label | Existing route | Default shortcut |
|---|---|---|---|
| 1 | Open Photo… | `win.open` → chooser → photograph | Ctrl+O |
| 2 | Browse Pictures | existing `browse_pictures()` → Pictures or existing Browser fallback | none added |
| 3 | Open Folder… | `win.open-folder` → folder chooser → Browser | Ctrl+Shift+O |
| 4 | New Canvas | `win.new` → existing creation workflow | Ctrl+N |

- Use native label buttons. Keep Open outside `welcome-actions`. Open uses 14 px/600, 8 px radius and the primary pair. The three secondaries use 13 px/500, 6 px radius, card fill, ink text and a 1 px inset edge. Allocate 160, 152 and 136 px respectively with two 8 px gaps. Keep shortcuts in tooltips and accessible descriptions, reflecting actual bindings. The button labels must remain exact, including the ellipses.
- On first map of an empty launch give `welcome-open-photo` keyboard focus, including with history. Do this once after routing, skip incoming documents and modal workflows. Enter or Space activates the focused button. Tab follows the table then the recent row pairs. Shift+Tab reverses, with ordinary access to header and window controls. Cancel returns focus to the invoker. Avoid focus resets on theme, allocation or status updates.
- Keep the existing workflow during success, including provisional photo display, progress overlay, canvas, Browser and their focus rules. While the existing welcome branch is loading or failed, **replace the emblem and registration art** with a centered status block of the same height. Keep the display name above this block by moving the wordmark slot first in these two states. The combined height remains unchanged. Show “Opening your photograph…” or “The document could not be opened” at 16 px/600, 8 px gap to the existing wrapping description or actual error at 13 px/400. Keep the retry fallback “Retry Open or choose another local file.” Expose updates once as status or alert. Allow a long error to expand via the overflow rules. Leave permitted actions available while loading. Revert to the normal hero on last close.
- Use a 1 px inset rule on hover, 2 px on press. Apply these states to the new launch controls, recent buttons and header controls. For Open use primary ink for these edges. On secondary and flat controls use rule on hover, selected fill and selected ink on press. Inactive header controls and row buttons use card fill and card ink on hover, with the parent path retaining its quiet color. Use dock ink for header symbols at rest. Keep the selected mode visibly selected. Give keyboard focus priority with a persistent 2 px solid inset ring, offset −4 px, in focus, selected focus or primary ink as appropriate. Suppress conflicting generic header hover rules. Insensitive actions use native disabled semantics, opaque quiet text, flat background and a dashed edge, with no hover or press response. Avoid dimming an entire container.
- Only interpolate decorative hover strokes over 90 ms and drag marks over 120 ms, ease out. Keep text, focus, state changes and layout immediate. Disable transitions for reduced motion, GTK animations off and high contrast.

### Recent Locations

Keep the existing outer `adw::Clamp` with maximum and tightening threshold 464, horizontal margins zero inside the column. Left-align “Recent Locations” at the logical start, 13 px/600 in stage ink, with an 8 px gap below. Use a single card of radius 8, card fill, 1 px inset line, no external shadow. Avoid padding, borders and spacing that add to measured scroll height. Draw internal hairlines as inset strokes, omit the last. Keep content clear of the rounded corners.

| Detail | Contract |
|---|---|
| Empty | Hide `recents_group` itself. Keep named nodes available. No placeholder, sample data or reserved height. |
| 1–5 | Scroller horizontal and vertical policies Never. Propagate natural height, no vertical expansion. Entire content visible. |
| 6–8 | Horizontal Never, vertical Automatic, maximum content height 180 px. Only this viewport scrolls. Preserve direct Viewport child, focus scrolling and a visible draggable thumb, 4 px minimum visual width. |
| Row | Exactly 36 high, zero vertical padding, 8 px side insets, 4 px between the two direct button children. Flat Open expands, Remove is always present, 28×28 centered with a 16 px minus. Keep scrollbar clear of Remove. |
| Open content | Existing 16 px folder or image symbolic icon, 8 px gap, 12.5 px/600 leaf, capped at 48% of label area with middle ellipsis. Parent path follows after 8 px in 11.5 px/400 quiet, end ellipsis. Use full path in existing tooltips and accessible names. Both labels inherit selected ink on press. |
| Navigation | Tab from Open reaches Remove. Unmodified Up/Down preserves the column and reveals the new row. Remove affects history only. After refresh focus Remove at min(old index, new count − 1). On final removal hide the group and focus Open Photo immediately. |
| Activation | Keep existing order and duplicate suppression. Open files through the file path route. For folders honor the pending request guard and enter Browser on success if still on welcome. Preserve unavailability and save-failure notices and Remove access. Never imply deletion from disk. |

### Reflow and scaling

At 1× and 2× use the same logical budgets. At larger text settings measure actual Pango extents and honor the user's text factor once. If space runs short, step down presets, reduce decorative tracking to zero, shrink the emblem to a 96 px slot, then reduce non-text gaps to 8 px. Keep at least 16 px clearance top and bottom by dropping the optical offset if needed. Let the action row use available width beyond 464 when necessary while keeping the list capped. If it still cannot fit, stack the three secondaries in order with 8 px gaps. Allow cue and status text to wrap. Fit the decorative wordmark to width down to 26 px before reducing further for exceptional widths. Avoid clipping native glyphs.

Keep 36 px rows at all target settings where labels fit. For accessibility text that exceeds the row, use a uniform height max(36, tallest line + 8) and cap the viewport at five such rows. If the measured content still exceeds the available stage, enable vertical overflow around the composition only in that exceptional case, with focus reveal and no horizontal scrolling. Neither a page scrollbar nor a change to 36 px rows is acceptable in the six default cases above.

## About

Keep `workflow-about` at the existing 760×640 default, modal and transient. Retain the native title and suppress the repeated app subtitle for About only. Use the existing 16 px form insets and a horizontal `.about-brand-header` on window fill. Vertically center `gtk::Image#about-brand-icon` at 56×56 beside a start-aligned metadata stack with 14 px between them. Use the About wordmark in ink, then 4 px to “Version {CARGO_PKG_VERSION}” at 13 px/600 and 4 px to the existing wrapping description and actual license at 13 px/400. Leave 16 px to Diagnostics including the form gap. Keep disclosures, runtime capability errors and the existing Close and Escape behavior with focus restoration. Stack and center the brand block with 10 px gap when content width falls below 400 px or the wordmark cannot fit beside the icon. Retain workflow scrolling. No glow, banner or second icon.

## Theme and contrast contract

Use the named Precision Darkroom tokens from `app.rs`. Values below are the existing inputs. In fixed themes stage ink and dock ink alias ink. In System, “native” terms below denote the corresponding GTK named colors, resolved through the existing palette provider. HC denotes either high-contrast polarity, with B for base and I for inverse.

| Token or treatment | Dark | Gray | Light | System | HC |
|---|---|---|---|---|---|
| `@v_stage` | #141618 | #2B2C2E | #DCE0E4 | view_bg_color | B |
| `@v_window` | #1B1D20 | #333537 | #EBEEF1 | window_bg_color | B |
| `@v_dock` | #24272B | #3C3E40 | #F4F6F8 | headerbar_bg_color | B |
| `@v_card` | #2C3035 | #46484B | #FFFFFF | card_bg_color or window_bg_color | B |
| `@v_ink` | #F2F4F6 | #F4F4F4 | #20262D | window_fg_color | I |
| `@v_stage_ink`, `@v_dock_ink` | ink | ink | ink | view_fg_color, headerbar_fg_color | I |
| `@v_quiet` | #BCC4CD | #D0D2D4 | #515D69 | window_fg_color at 68% | I |
| `@v_line` | #454C55 | #626568 | #C9D0D8 | borders | I |
| `@v_edge` | #818C98 | #A6ACB2 | #606D7B | window_fg_color at 18% | I |
| `@v_rule` / `@v_focus` | #97B6D1 / #B7D6F2 | #B2C9DE / #C7E1F6 | #365E83 / #204F7B | accent_color for both | I |
| `@v_selected` / `@v_selected_ink` | #334558 / ink | #49596A / ink | #DCE8F2 / ink | accent_bg_color at 20% / window_fg_color | I / B |
| `@v_primary` / `@v_primary_ink` | #90B1CE / #141618 | #AFCBE4 / #20262D | #345D80 / #FFFFFF | accent_bg_color / accent_fg_color | I / B |
| Wash peak | #F5793B at 9% | #F5793B at 6% | #FFFFFF at 32% | none | none |
| Decorative lines | line | line | line | resolved line | omit ticks, solid I separators |

**Local overrides for AAA text.** Scope these to the landing page, header and About including its footer. Keep shared palette values intact. Use quiet as supplied in Dark, #E0E3E6 in Gray and #394653 in Light. Use #FFFFFF selected text in Gray. Use #335B7E behind white primary text in Light, since the existing pair is 6.95:1. Use stage ink for status and error messages with an explicit error title. Keep color secondary to the text. Use opaque text even in backdrop states.

| Calculated foreground / surface | Dark | Gray | Light |
|---|---:|---:|---:|
| Hero / stage | 16.45 | 12.71 | 11.50 |
| Header title / dock | 13.60 | 9.77 | 14.08 |
| About ink / window | 15.32 | 11.20 | 13.10 |
| Quiet / card after adjustment | 7.54 | 7.12 | 9.66 |
| Open after adjustment | 8.09 | 9.07 | 7.15 |
| Selected after adjustment | 8.93 | 7.19 | 12.25 |

Ratios use linearized sRGB relative luminance, rounded for display. Require at least 7:1 for live text and 3:1 for essential control boundaries, indicators and focus against their actual adjacent fill. Use line only decoratively. If an adjusted System primary or selected fill blends into its surroundings, add a 1 px inset boundary chosen to meet 3:1 against both sides, using separate inner and outer strokes if necessary. Do not apply global opacity to filtered text, buttons or the stage. Keep the colored palette decorative, with all meaning represented in live text.

**System.** Preserve the host's native light/dark colors wherever they pass. Check actual composited fills including header wells and translucent cards. Existing `system_contrast` allows 3:1 for primary text and 4.5:1 for several others. Resolve locally after the late `.theme-system` rules. For insufficient quiet contrast try the surface foreground, then whichever of black and white has higher contrast. For insufficient edges or rings use that surface's passing foreground. If any text still fails, replace that fill and foreground together with the corresponding adjusted Dark or Light pair according to the resolved scheme, rechecking adjacent boundaries. Revalidate on theme, accent and dark preference changes. Keep the native selection legible with a contrasting inset rule.

**High Contrast.** Effective native HC or legacy `HighContrast` / `HighContrastInverse` takes precedence over every theme and every open dialog. Use B/I = #FFFFFF/#000000 for light and #000000/#FFFFFF for dark. All text, symbolic controls and meaningful edges are opaque at **21:1**. Use 1 px inset I boundaries on base surfaces, inverse fill on primary and selected, 2 px inner B focus on inverse and I on base. Use a dashed inner line on hover, solid on press and preserve the separate focus ring. Keep disabled labels opaque with a dashed outer boundary. Remove relief, translucency, decorative strokes, glow and motion. Retain the original colored emblem as redundant artwork, outside the contrast claim. Avoid existing disabled opacity and dim-label leakage. Refresh all visible roots and redraw the background on effective theme changes without replacing actions or disturbing scroll and focus.

## Linux system identity

**One identifier, exact case** — `io.github.visualysium.Visualysium`. Keep this value for `APPLICATION_ID`, GTK application ID, Wayland app_id, desktop basename, themed icon name, X11 class and StartupWMClass. The current `app.rs` already registers the GResource icon path and GTK default icon. Those resources are private to the process. The launcher and shell also need a discoverable desktop file and icons. No tracked desktop entry was found. This is a proposed integration contract, with live shell matching still to verify.

### Launcher entry

For this checkout the generated file is `io.github.visualysium.Visualysium.desktop`, UTF-8, LF, mode 0644. Use this exact local debug entry.

```ini
[Desktop Entry]
Type=Application
Name=visuAlysium
GenericName=Photo Editor
Comment=Browse, view and edit photographs
Exec="/home/alik/workspace/codexspace/repos/visualysium-rust/scripts/run-local.sh" --no-build -- %F
Icon=io.github.visualysium.Visualysium
Terminal=false
Categories=Graphics;Photography;
StartupWMClass=io.github.visualysium.Visualysium
DBusActivatable=false
X-Visualysium-Local=true
```

Generate the absolute quoted executable from the actual checkout, preserving desktop-entry escaping and doubling literal percent signs. Keep the field code standalone outside quotes. The existing executable wrapper establishes the local library environment and forwards arguments to `visualysium`. Follow the selected local profile, adding `--release` before `--no-build` for release. Retain the separator so wrapper switches cannot consume file arguments. Forward local paths as the existing multi-file `HANDLES_OPEN` route supports. Empty activation opens or presents the workspace. Avoid shell expansion, relative paths and relying on the GUI session's PATH. No new MIME associations, D-Bus service or pinning. For a packaged build substitute `Exec=visualysium %F`, drop the local ownership key and install under the package's share prefix.

### Local sync before exec

1. Have the Developer integrate user-scoped sync into the normal local launcher after the binary is ready and before exec, including `--no-build`. Reuse existing environment and profile resolution. Keep installation out of app startup, automated tests and the package binary. For an initial direct binary launch the same sync must already have run. Skip implicit writes in private test displays and noninteractive build jobs.
2. Resolve D from an absolute nonempty `XDG_DATA_HOME`, otherwise `$HOME/.local/share`. Target `D/applications/io.github.visualysium.Visualysium.desktop` and `D/icons/hicolor/SxS/apps/io.github.visualysium.Visualysium.png` for **S = 16, 22, 24, 32, 48, 64, 96, 128, 192, 256, 512**. Use the same relative layout for packages. No extension in the desktop Icon field. No system-wide writes from the local runner.
3. Copy 512 unchanged. Generate each smaller square directly from the master with alpha-aware high-quality downsampling and transparent padding preserved. Never scale from a smaller derivative. Verify dimensions and RGBA. Use ordinary readable files (0644) and traversable directories (0755). Do not create a private replacement hicolor index.
4. Validate generated content before publishing. Use same-directory temporary files and atomic rename for changed content only. Publish icons before the entry. Record ownership and hashes of the generated files for repeat sync and removal in `D/visualysium/local-identity.json`. Skip unchanged data. On first encounter of an unrelated entry or colliding icon, or user edits since sync, preserve it and report the path. Never silently overwrite another checkout, package or customization. Remove only owned unchanged files on explicit uninstall. No recursive directory removal.
5. On icon changes update the hicolor root mtime. If available run `gtk4-update-icon-cache -f -t "$D/icons/hicolor"` or its GTK equivalent. On entry changes run `update-desktop-database "$D/applications"` when available for the MIME cache. The latter does not establish shell identity. Preserve existing working data on failure, warn once in the launcher and allow local editing to start. Avoid cache churn on repeated runs.

### Runtime matching and fallback

- Keep `ICON_THEME_RESOURCE_PATH`, `gtk::Window::set_default_icon_name(APPLICATION_ID)` and the registered application. Explicitly use the same themed icon name on the main window and owned workflow windows before presentation. Ensure transients remain associated with their parent application. Set GLib's program name to the identifier before GTK initialization and keep the user-facing application name separate.
- **Wayland** — Require the actual main `xdg_toplevel.set_app_id` value to equal the desktop basename without the extension. Verify a fresh process on native Wayland, including direct launcher use. Correct the application association or program name if different. X11 properties have no role in this check.
- **X11 and XWayland** — Set GDK X11 display program class to the exact identifier after opening the display and before creating any toplevel. Gate this on the X11 backend. Inspect both WM_CLASS strings and require the **second** to equal StartupWMClass. Do not infer it from the human title, executable or first string. Keep StartupWMClass fixed to the verified class above.
- If X11 still shows a generic switcher icon, inspect `_NET_WM_ICON` on the mapped client. If absent or wrong, supply 32, 48, 64, 128 and 256 px master-derived textures through the realized GDK toplevel icon list on X11 and check again after mapping. Expected property is a sequence of width, height and width × height 32-bit ARGB pixels per image. Prefer GDK ownership of the property. Avoid direct X property writes or a Wayland workaround. A valid property alone does not prove Dock association.

Implementation references for verification include the Freedesktop Desktop Entry Specification §§6–7, Icon Theme Specification directory layout and lookup, EWMH’s `_NET_WM_ICON` section, the installed `xdg-shell.xml` request `set_app_id`, and GTK introspection entries `GdkX11.X11Display.set_program_class`, `Gtk.Window.set_default_icon_name` and `Gdk.Toplevel.set_icon_list`.

## Acceptance and 1:1 visual QA

These are Developer and QA checks after implementation. Attach native-size captures with allocation, scale, theme, history count and backend. Measure logical geometry before comparing physical pixels. Do not infer a pass from the arithmetic.

- [ ] **Geometry** — At 900×700, 1280×800 and 1920×1080, capture 0 and 8 real locations in Dark, Light and both HC polarities at 1× and 2×. Repeat Gray and System light/dark. Compare the six rows above within 1 logical px for centering and slot positions. Header 40, status 26 under stated conditions. No page scroll, cut-off text, logo rectangle, double titles, clipped focus or controls over the list. The two launch states should look deliberately centered.
- [ ] **Native regression** — Run the existing private-X11 `native_welcome_recent_locations` harness including its isolated child and `desktop_smoke`. Require the three mapped secondary labels in exact order, all bottoms ≤ the Clamp top. At 8 require scroll width ≤464, Viewport height and page size 180, content height and upper 288, first row 36, adjustment reachable at 108. Check 8→0 one removal at a time, exact 36 × min(n, 5) and 36 × n heights, column focus, final hidden clamp and Open focus. Separately check initial focus on fresh launch. Preserve bundled PNG resource tests.
- [ ] **Flows** — Exercise all four actions by pointer and keyboard, chooser cancel, valid file and folder drop, rejected drag, unavailable recent, background opening, failure, recovery, successful open, Browser return and last close. Check long mixed-case filenames with extensions and a tab titled VISUALYSIUM. Verify header center against the window midpoint and live title changes without a flash of serif filename.
- [ ] **Access and themes** — Check 125% and 200% text, RTL, fallback fonts, reduced motion and keyboard-only operation through the last row. Inspect accessible names and focus order. Toggle preferences and OS dark/HC with About open. Sample final composited foreground and fill pairs in normal, hover, pressed, selected, disabled and focused states, including the late System overrides. Confirm both legacy GTK contrast variants. Verify the 20 and 56 px named emblems, version, license, Diagnostics, Escape and focus restoration.
- [ ] **Installation** — In a disposable user profile test default and custom XDG paths. Validate the generated file with `desktop-file-validate`, check all icon sizes and alpha, launch twice and confirm unchanged files stay untouched. Test an owned asset update, a conflicting entry and missing cache utilities. Confirm no global writes.
- [ ] **Ubuntu GNOME** — Test real X11 and native Wayland sessions separately, closing previous instances before each cold start. Launch via local runner, then via the applications grid and `gtk-launch io.github.visualysium.Visualysium`. Check opening multiple files including a path with spaces. Require the palette in the grid, running Dock and Alt+Tab, one application group, no generic icon or duplicate when reopening, and correct pinned relaunch after quit. Verify About groups with the parent. Record screenshots and the matching session evidence. On X11 use `xprop WM_CLASS _GTK_APPLICATION_ID _NET_WM_ICON` on the client. On Wayland inspect the client's app_id in a private protocol trace. A nested X11 smoke run cannot verify GNOME shell presentation.
