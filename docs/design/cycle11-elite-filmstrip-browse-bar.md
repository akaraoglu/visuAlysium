# visuAlysium Native · Cycle 11 · Filmstrip, comparison and browsing

T159 · Draft for Project Lead review · GTK4 + libadwaita · Tier 2 Studio assumed because no tier was recorded.

**Operator decision — recommend wheel down → right / next, wheel up → left / previous.**
The suggested inverse is a one-sign change to vertical wheel translation only. Confirm direction before implementation.

## 1. Experience and boundaries

The photographer locates a folder, checks a frame, compares nearby exposures and returns to one image without losing their place.
Use the existing Precision Darkroom system. The image carries the contrast. Recessed paths, fine rules and one blue selection tone organize the controls.
Keep the existing 40 px application header. Browse gains one 38 px row over the file area. Viewing gains one fixed action row above a persistent strip.

| Surface | First read and live visual | Shortest useful path |
|---|---|---|
| Browser | Folder leaf, real thumbnails or file rows, then the selected photograph in Preview | Favorite → click to preview → Enter to open, or select 2–4 photos → P |
| Viewer | Contained image, current tile tick, floating zoom | Ctrl+click another tile → inspect two panes → click the keeper |
| Comparison | Matched pane and tile letters, active outline, linked magnification | Add a candidate before removing the weaker one. Enter on a tile isolates it |
| Editing | Working canvas, current tool and inspector, same strip | Select candidates without leaving a draft → P to inspect when ready |

All dimensions below are logical px at default text size, including padding and strokes unless marked as gaps.
Use allocated client sizes after window decorations. Diagrams show LTR. Keep icons local and reuse the drawn comparison direction glyphs.
The supplied single-bar reference description informs path hierarchy and grouping. Preserve visuAlysium controls, surfaces and density.

## 2. One viewing shell

### Widget ownership

`workspace.rs` currently appends two action bars, mounts the dock beneath the editor canvas and adds Comparison as an outer sibling.
Keep the application header, progress overlay, welcome surface, inspector drawer, footer and existing action names. Move each live child once at construction.

```text
GtkBox vertical .editor
  GtkOverlay → header slot + AdwHeaderBar.workspace-header
  GtkCenterBox #image-action-bar.secondary-action-bar                 viewing only
    start  GtkStack → empty | edit_actions | GtkButton #comparison-return
    center GtkBox #comparison-topbar → GtkRevealer → GtkBox #comparison-settings
      GtkBox #comparison-tools-center → overlay_group, separator, #comparison-linked
    end    GtkBox → GtkRevealer(#comparison-filenames), Histogram, EXIF, Smoothing
  GtkOverlay route_overlay → GtkStack pages + open_progress
    browser → Browser.root                                            section 7
    editor  → GtkBox vertical editor_page
      GtkBox horizontal bench → rail + AdwOverlaySplitView
        content GtkPaned #image-bench → start #image-stage | end inspector when docked
          GtkBox vertical #image-stage
            GtkStack stage_pages                                      expands both axes
              single → canvas_overlay → existing welcome/canvas stack, wipe, info, #zoom-hud
              compare → comparison.root → overlay_host(grid), #comparison-zoom-bar
            GtkOverlay #filmstrip-dock                                 section 3
        sidebar → inspector when in drawer mode
  notice_bar
  GtkBox #status-bar → status, coordinates, selection reveal, #browser-thumb-zoom
```

- Outer `pages` owns `browser` and `editor`. Inner `stage_pages` owns `single` and `compare`. Keep logical destinations Browser, Viewer, Editing and Comparison.
- Resolve logical state before dispatch. Test outer visibility first, then inner page, then the single-image viewer flag. A hidden inner page never handles input.
- Explicitly migrate old `pages == "compare"` and editor-only checks in status, actions, open/drop, history, HUD, fullscreen, close, focus, key routing and completion handlers.
- Observe both stacks. Avoid the current unconditional canvas focus in `set_mode_at` for a strip transition. Switching the inner page cannot run folder initialization or editor teardown.
- Viewer and Comparison have rail and inspector hidden. Editing alone restores their previous layout. Keep the dock under the stage and out of inspector width.
- Header mode pill shows **Viewer** pressed throughout Comparison. Preserve Browser and Editing destinations. Expose “Viewer, comparing 3 photos” and show active filename in the title.
- The existing editor mode face reads Viewer or Editing as appropriate. Never add a fourth mode or confuse `#comparison-toggle` (editing before/after) with multi-photo inspection.
- Browser or Back to Browser restores its own selection, filter, scroll and file focus. Mouse Forward restores the remembered logical view if still valid.

### Stationary action bar

Use one 38 px allocation, 8 px side insets, 26 px controls at y=6, 4 px gaps, 5 px radii and an inset bottom hairline.
One end group stays anchored 8 px from the trailing edge in every viewing mode. No scrolling ancestor around the entire row.

```text
Viewer                                                                        [Histogram][EXIF][Smoothing]
Editing     [Undo][Redo][Before/After][Options…]                              [Histogram][EXIF][Smoothing]
Comparison  [‹ Back to Browser] [R → L|L → R][100% ▾]│[Link views] [Filenames][Histogram][EXIF][Smoothing]
```

- Reserve the same end width even when Filenames is hidden. Default cell widths in order are 84, 88, 54 and 90, with three 4 px gaps, totaling 328.
- Use one set of `#image-histogram`, `#image-properties-toggle` and `#image-smoothing` bound to `win.histogram`, `win.properties` and `win.smoothing`.
- Route to single or comparison state under a sync guard. Preserve respective states on return. First comparison defaults to names, smoothing and linking on, EXIF and histogram off.
- Center the pair tools on the **window** axis. Reserve 288 px for two 56 px directions, 6 gap, 68 opacity, 6 gap, 1 divider, 6 gap and 89 Link views.
- `100% ▾` is **overlay opacity**. Retain 0–100%, existing presets, live readout and disabled state until overlay is ready. The bottom stepper controls zoom.
- At 3–4 candidates, cancel any quick overlay, close opacity, move affected focus to Link views, hide directions, opacity and divider. Center Link views in the same slot.
- Fit rule uses the measured comparison controls in all modes, including Back as start. Require `width ≥ 16 + center + 2 × (max(start, end) + 8)` for the centered state.
- Below 976 px at reference metrics use icon-only Back and Filenames (30 each), keep all three common labels. End becomes 274 px. Use the same policy for all modes.
- If measured text still fails, use 32 px drawing-only direction buttons, a chain glyph for Link and finally 30 px symbol buttons for all three common actions.
- Give icon variants the same accessible names and action tooltips. Use the existing options overflow or local scroll chevrons for Editing only. Empty center space can be used by edit options.
- In `floating.rs` remove `#image-filmstrip-toggle`, its label, compact breakpoint and associated CSS. Leave no spacer for it. Preserve `win.filmstrip` and F9.

### In-place choreography

1. On the committed selection event, reconcile paths, prepare the target pane surfaces, active slot, badges and action state together. Keep the last valid stage until the first target allocation.
2. At t=0 set `stage_pages` to Crossfade, 170 ms, homogeneous allocation, no size interpolation. Use a matching cached thumbnail or labeled loading surface immediately for a cold photo.
3. In that frame, crossfade the start stack, center and Filenames in fixed slots over 180 ms. Use `GtkRevealer` Crossfade for center and Filenames. Never disable the common controls during a fade.
4. At t=170 the target owns the full stage. At t=180 clear outgoing visibility and finish focus restoration if needed. Incoming buttons alone are targetable once usable.
5. Reverse with the same timing. On rapid changes replace the pending target, invalidate stale completions and settle on the last input. No queued fades or empty frame between requests.

The strip, divider, status baseline and right group retain their allocations throughout Viewer ↔ Comparison. Never start a dock reveal, reset an adjustment or steal strip focus on this transition.
Keep `#zoom-hud` centered 16 px above the single-image canvas bottom. Only the incoming stage accepts gestures. The comparison zoom shelf stays above the dock.
Member changes while comparing update affected panes in place. Preserve fitted/zoomed views for surviving paths, link choice and active path where possible.
Keep the existing 12 px grid perimeter and gutters, equal pair, tall A beside stacked B/C for three, 2×2 row-major for four. Pane headings stay 26 px high.
Always show the letter, then optional middle-ellipsized filename, then zoom and dimensions. Drop dimensions before clipping zoom. Full facts and path remain in the tooltip.
Treat an Edit → Comparison request as an explicit mode change. Save inspector/rail state and reallocate once before fading. Preserve strip identity and its leading image.

## 3. Border tab and dock geometry

```text
GtkOverlay #filmstrip-dock.filmstrip-dock                 full stage width, bottom, minimum 34
  main GtkRevealer SlideUp → GtkBox vertical
    GtkCenterBox height 7 → centered #filmstrip-resize-handle → .filmstrip-resize-grip
    GtkScrolledWindow.filmstrip → GtkListView horizontal #browser-filmstrip
      GtkMultiSelection → image-only GtkStringList
  overlay GtkToggleButton #filmstrip-toggle-tab → GtkImage 16
```

Use one persistent tab outside the revealed child. Keep it unmeasured by the overlay. Body and button have distinct event controllers.
Use `H = clamp(saved scroll height, 70, 210)`, initially 88. Expanded total is H + 7, initially 95. The top rule is inset.
At rest the dock height is `max(34, revealed body height)`. With the strip hidden the bottom 34 px are continuous stage matte, no rule, divider or strip background.
This deliberate 34 px allowance keeps the tab off even a full-bleed image. At H=88 collapse returns 61 px of usable canvas.
Place transient notices above this area in viewing modes, clear of the HUD. Keep the footer adjacent to the dock.

| State | Placement and finish | Action and semantics |
|---|---|---|
| Expanded | 36×24, right inset 8, y=0 on top rule, radius 0 0 6 6, 1 px inset edge on three sides, dock fill | `pan-down-symbolic` · “Hide filmstrip (F9)” · expanded |
| Collapsed | 36×24, right inset 8, bottom 6 above status, radius 6, hairline all sides, translucent fill | `pan-up-symbolic` · “Show filmstrip (F9)” · collapsed |
| Hover or keyboard focus | Opaque fill, stronger edge, pointer cursor, keyboard ring only on focus-visible | Use the current action as accessible name, expose controls relation to list |
| Press / reversal | Press wash, no displacement. Reverse the current reveal from its current position | One action per activation. Ignore key auto-repeat for F9 |
| Temporarily unavailable | Suppress dock and tab on welcome, empty source or Browser. Keep requested flag | Announce why if invoked without a collection. Never change stored height |

- Collapsed surface uses `alpha(@v_dock, 0.65)` over stage, increasing to 1 in 120 ms. Keep chevron at full contrast. High contrast stays opaque.
- Give the scroller a 52 px end gutter outside its viewport beneath the tab. The last tile, scrollbar and warning must remain entirely reachable.
- Match the matte behind that gutter. Keep the list centered when short. Mirror the gutter and tab together in RTL.
- Only a centered 112×7 region accepts resize. Its 36×2 grip grows to 52×2 over 140 ms on hover. Use `ns-resize` here alone.
- Drag up adds height, down subtracts it. Double-click resets to 88. Offer focusable separator semantics, Up/Down ±8, Home/End 70/210 and Enter reset.
- Reserve the center and end hit rectangles independently. The button claims its press, drag-out cancels click, release cannot start resize. Never bind drag to the dock.
- Body `GtkRevealer` opens upward and closes downward over 180 ms with ease-out motion. Anchor the tab to the moving top edge, interpolating its 4 px inset at collapse.
- Collapse from inside the list transfers focus to the tab first. Tab activation retains focus. F9 elsewhere preserves focus. Reopening restores the previous cursor and offset without grabbing focus.
- F9 works in Viewer, Editing and Comparison even with strip focus. With a single photo allow the strip and disable comparison. Indexing shows a stable pending row.
- A Comparison opened from Browser can exist without an editor source. Use its selected snapshot. For external-only sessions use the ordered candidates as the temporary strip until a folder is available.
- Preserve uncluttered fullscreen entry by hiding the entire dock including its tab. F9 there shows/hides the same dock for that fullscreen session. Hiding restores the full canvas.
- On fullscreen exit restore the windowed request, height and anchor. Keep the stateful action, tab and menu synchronized to the effective request in that context.

### Tile anatomy and rendering

Keep `filmstrip_tile_metrics`. Given H, tile height = H − 14, picture height = H − 24, picture width = floor(1.5 × picture height), tile width = picture width + 10.
At H=88 the target tile is 106×74 around a 96×64 contained image. Use 2 px reserved stroke + 3 px padding per side, radius 7 outside and 4 on image.
Use 3 px row margins left/right, list insets 8 horizontally and 4 top / 6 bottom. Keep the remaining 4 px for clearance. Measure actual pitch for navigation.
For non-overlay scrollbars reserve their measured thickness separately below the image viewport. Include it in the revealed height, keep H unchanged.

| Layer in paint order | Appearance | Rule |
|---|---|---|
| Base / hover | Quiet matte, transparent stroke, edge on hover | Keep picture colors intact. Apply washes to chrome only |
| Selected | `@v_selected` surround, 1 px inset selected rule, small check at lower start | Every selected path, including an uncommitted range |
| Primary | 2 px `@v_rule` stroke, 14×2 bottom-center `.film-tick`, selected fill if selected | Exactly the displayed image or active pane, independent of focus |
| Compared | 16×16 opaque badge, radius 4, 4 px top/start inset, 11 px bold A–D | Match pane heading letters even when Filenames is off |
| Pending / failed | `#film-pending` spinner or `#browser-thumbnail-warning` at top end | Warning wins. Keep error reason and filename accessible |
| Focus | 2 px `@v_focus` outline around row with a 1 px matte gap | Remains distinct from current, selected and compared |

Use a `GtkOverlay` on the picture. Badges, tick and spinner never accept input or affect measurement. Keep explicit references instead of relying on the spinner being last.
On bind, update path, position, label, check, tick, border, badge and pending state. On unbind clear all of them, stop the spinner and clear the texture.
Expose “IMG_0482, 8 of 36, selected, comparison B, active” as applicable. Derive accessible selection from multi-selection, separate from the active path.

## 4. Selection, activation and P

### Identity and state

- Keep a single horizontal `GtkListView` with `single_click_activate=false` and `gtk::MultiSelection` in place of `gtk::NoSelection`.
- Wire pointer selection once on completed primary click, excluding drags. Use native activate for double-click and Enter. Reuse one isolation action even if the clicked item was already selected.
- Share Browser's ordered candidate projection, range operations, comparison validation and activation policy. Browser includes directories, so its positional bitset stays separate.
- Store paths for cursor, range anchor, selected set S, displayed primary and committed ordered comparison C. Resolve strip index → projected source index → snapshot entry.
- On opening one image seed S, cursor and anchor with that path. Entering via Browser P seeds S and C from selected images in displayed order, A active.
- For strip entry use displayed order for slots, retaining the already displayed photo as active when included. On additions append in displayed order. On removal compact letters, preserving survivor order.
- Keep the active survivor. If removed, choose the successor at the old ordinal, else the last survivor. Clicking a pane or its slot makes it primary without mutating S.
- Match A/B/C/D to slots 1/2/3/4, including fullscreen keys. Reassigning a path to a different slot must invalidate the old slot's tickets and carry the path's view transform across.
- Process each input as one selection transaction. Suppress intermediate selection signals and programmatic echoes. Compute the final set before deciding to switch pages.
- A modifier click updates the cursor. Ctrl addition anchors there. Ctrl removal keeps a surviving anchor or resets it to the first survivor. Shift always extends from the fixed anchor.
- User actions alone trigger transitions. Rebinding, hydration, projection refresh and reselecting paths after transfer must never activate or reopen a comparison.

### Input matrix

| Input with file or strip focus | Browser Grid / List / Details | Filmstrip in Viewer / Editing / Comparison |
|---|---|---|
| Plain click | Replace selection, set primary, update Preview | Set S, anchor and cursor to target. Show it alone immediately. Leave Comparison for Viewer |
| Ctrl+click / Ctrl+Space | Toggle one, preserve others | Toggle membership. Resolve final count below. Only a plain activation isolates a clicked member |
| Shift+click | Replace with inclusive anchor range | Same, resolve once after the full range |
| Ctrl+Shift+click | Add inclusive range | Union with S, then resolve once |
| Left / Right | Native file navigation for the active view | Previous / next item in visual order. Plain motion selects and displays one |
| Shift+Left / Right | Native range where supported | Move cursor one and replace S with inclusive anchor range |
| Ctrl+Left / Right | Native file cursor behavior | Move focus alone. Ctrl+Space then toggles the focused tile |
| Home / End | First / last file item | First / last image, select one. Shift extends instead |
| Page Up / Page Down | One measured page, update Preview | One measured page, same rules as plain motion |
| Shift+Page Up / Down | Anchored range to page target | Same, including ranges larger than four |
| Double-click / Enter / keypad Enter | Activate target file or directory | Isolate target regardless of S. Viewer stays Viewer, Editing stays Editing, Comparison returns to Viewer |
| Space | Keep Browser selection behavior | Preserve existing unmodified tile activation. Never pass through to canvas gestures |
| P | Compare eligible selected images | Compare S or leave the current matching comparison for its active image |
| F9 | No dock on Browser surface | Toggle dock independently of selection or comparison |

Use the clicked path on pointer activation and focused path for Enter. A double-click's first click may already have isolated the target.
Coalesce an identical in-flight or already open target. Never load twice, restart a fade, accidentally enter fullscreen or wait for a double-click timeout.
Pane canvas double-click or Enter still toggles active-image fullscreen. Keep F11, Ctrl+Tab quick overlay, link/pan modifiers and pane drops local to their existing targets.

### Committing a set

| Final S after a modified strip gesture | Viewer | Editing | Comparison |
|---|---|---|---|
| 0 | Retain displayed photo, clear checks | Retain working photo | Retain C for inspection, clear checks. P gives the selection hint |
| 1 | Display survivor | Keep draft, stage the selection until activation | Return to Viewer on survivor |
| 2–4 | Crossfade automatically | Stage only. P explicitly enters Comparison | Reconcile C in place |
| 5+ | Keep current image | Keep working photo | Keep C and its badges until S is valid |

- For 5+ show “N selected · Choose 2–4 photos to compare” in the existing status area. Permit shrinking the range. Never truncate, discard selection or flash interim pairs.
- For P use the Browser `selected_images` contract everywhere. Filter folders and unsupported entries first. With 0–1 eligible show “Select 2–4 photos to compare. Ctrl+click adds a photo.” No guessed neighbor.
- With 2–4, P enters or applies a changed set. Only while comparing, if S already matches C, P isolates the active pane and resets S to that photo. Ignore held P repeats.
- Dispatch P once through `win.compare-selected` for the active surface. In strip-origin views use the strip selection even after a pane gains focus. Never fall back to a hidden Browser selection.
- **Replace B while keeping A** — Ctrl+click C to obtain A/B/C, then Ctrl+click B to leave A/C. Old C becomes B. Plain click always exits to one photo.
- At four, remove one before adding for a live three-way intermediate, or add first and remove from the pending five. Retain the same active survivor.
- Keep explicit Browser return via `#comparison-return` and mouse Back. Escape unwinds popover, pending input, quick overlay, drag and fullscreen first, one layer per press.
- Bare Escape from Browser-origin comparison returns to Browser. From strip-origin comparison restore the originating single view and selection, including its edit workspace if applicable.
- Any source-changing operation honors pending-input validation and existing unsaved-work handling. Never silently commit or discard edits. Cancel restores prior set, stage, focus and scroll.
- Entering inspection leaves edits intact. Use the comparison source rendering contract and identify a file preview if unsaved canvas changes are absent. Explicit isolation from Comparison always targets Viewer.
- Keep one-image pane replacement on drop. On success synchronize S to the revised C. Reject duplicate paths with “Already in comparison”. Include external candidates in C and show their names in headings.
- For external candidates retain selected identities outside the visible projection until explicit replacement. A plain selection or new range replaces the whole set. Ctrl toggles only its target.

### Continuity and recovery

Replace `sync_filmstrip`'s editor-only eligibility, model detachment on hide and unconditional reveal-on-source-change. Separate request, availability and projection lifetime.
Never rebuild the list, model, selection, adjustment or thumbnail factory for a mode change, F9, opacity change or focus move.
Keep `hadjustment.value` exactly on Viewer ↔ Comparison. Do not center a clicked visible tile. Keyboard motion scrolls only enough to expose the full target.
Capture first visible path and signed pixel offset before a real sort, filter, resize or folder refresh. Restore after allocation, then clamp. Use nearest surviving neighbor if absent.
Reproject by path under a guard in `publish_browser`. Preserve identity across partial batches. Retire obsolete models on actual replacement or close only.
On a different folder, seed the new source once. On confirmed deletion remove invalid members, falling back to the sole survivor or an empty state when none remain.
A loading pane reserves its final rectangle with filename and progress. Successful decode replaces its own placeholder. Check path, generation and render identity before painting.
On failure show filename, short reason and Retry inside that pane. Keep healthy siblings usable. Failed single activation restores the previous valid view and explains the failure.

## 5. Wheel direction and ownership

**Sign-off choice for vertical wheel input in LTR**

| Mapping | Wheel up `dy < 0` | Wheel down `dy > 0` | Ergonomic consequence |
|---|---|---|---|
| **Recommended · forward** | Left, earlier | Right, later | Down advances in Browser, Page Down and the strip. Keeps the same progression across views |
| Operator's suggested inverse | Right, later | Left, earlier | Fits a push-forward gesture for next, but reverses the learned down-to-advance sequence |

Use the forward convention for a grid-to-filmstrip photography workflow. Treat the reference applications as inspiration only. The choice concerns logical events after system scrolling preferences.
Keep a single sign parameter, +1 proposed, −1 for inverse. No new preference surface. Neither choice reverses direct horizontal movement.

1. Install one capture-phase `GtkEventControllerScroll` with BOTH_AXES on the filmstrip scroller. Restrict to its viewport and unmodified wheel or surface scrolling.
2. Pass `dx != 0` through to native horizontal handling, including diagonal events. Never add dy on that event. For a horizontal smooth gesture stay native through its momentum and end.
3. For vertical-only wheel input use `delta = sign × dy × pitchX`. One detent moves one allocated tile including margins. For vertical-only surface input use `sign × dy` in logical pixels.
4. Accumulate fractional input without rounding. Once per frame apply `clamp(value + delta, lower, max(lower, upper − page_size))`. Discard excess at the ends.
5. Consume translated events, including at the boundary, to prevent canvas zoom or ancestor scroll. A wheel gesture never changes selection, cursor, current photo or stage mode.
6. Reset residuals on gesture end after the last flush, direction reversal, hide, focus loss and model replacement. Keep modifier shortcuts and Browser Ctrl+wheel thumbnail zoom intact.

Share unit detection, signed accumulation, frame scheduling and clamping with the Browser scroll utilities. Use `connect_browser_zoom` as the input pattern.
Keep `SmoothZoom`'s 48 px rung conversion specific to zoom. Never apply both native scrolling and translated movement for one event.

## 6. Viewport pages and held keys

### Capacity from the current allocation

Scope capture to the focused `#browser-grid`, `#browser-rows` or `#browser-filmstrip`. Support keypad equivalents with the same modifiers.
Read the actual scrolling viewport's content clip and adjustment page sizes after allocation. Use the inner vertical scroller in Details.
Exclude non-overlay scrollbars, fixed headers, insets and any reserved gutter once. A viewport already below a header needs no further subtraction.
Let W,H be the remaining dimensions. Count whole **slots that fit**, independent of partial leading/trailing items or a short final row.

- As in `browser_scroll_anchor` use mapped bound items of the correct view, translated with `compute_bounds`. Use outer row or grid-child allocations, including reserved borders.
- Measure pitch from adjacent origins along the axis. Include both half-margins. For Grid use consecutive row origins and consecutive cells of one row.
- If outer slot extent is E and start-to-start pitch is P, capacity `fit(L,E,P) = max(1, floor((L + max(0,P−E)) / max(1,P)))`. Include edge margins in E when they repeat per slot.
- Use actual allocated grid columns from a complete row or index difference between consecutive row starts. For just one row use the measured cell fit bounded to 1…30.
- For unequal row heights, count successive measured full row extents plus intervening gaps that fit from the first intersecting row, ignoring its clipped fraction. Fill unknown tail using last valid pitch.
- If only one slot is realized, use its measured outer size plus margins. With no usable geometry use the last valid same-layout measurement, otherwise one item. Never divide by zero.
- Recompute on each accepted step after resize, zoom rung, orientation, font/scale, scrollbar, sidebar, inspector, header or dock height changes. Ignore recycled offscreen rows.

| View | Step in model positions | Worked allocation after exclusions |
|---|---|---|
| Grid | `columns × fit(H,rowExtent,rowPitch)` | W=1008, H=576, seven 144 px columns, 128 px row pitch → 7×4 = 28 |
| List | `fit(H,rowExtent,rowPitch)` | H=600, 30 px rows → 20 |
| Details | `fit(H,rowExtent,rowPitch)` | 600 minus 28 px heading gives 572, 30 px rows → 19 |
| Filmstrip | `fit(W,tileSlot,tilePitch)` | W=840, 106 px tile + 6 px margins → 7 |

These examples assume gapless outer slots. A one-pixel sliver never adds another page item. Vertical pages include folders. Film pages index images only.
With count N>0 start from focused index, then primary, then first visible. Use signed arithmetic, `target = clamp(index ± step, 0, N−1)`. Down adds, Up subtracts.
Without any current item, the first key establishes the first visible item as cursor and origin before computing the jump. On N=0 consume with no effects.
Keep the same visual row/column offset by shifting the adjustment by the matching number of row pitches or film pitches, clamped at endpoints.
For an unrealized target request list/grid scroll and focus, then correct its offset after allocation. In Details retain horizontal position.
Unmodified movement replaces the selection and moves its anchor. Shift fixes the initial anchor and rebuilds the inclusive range on each step, including reversal.
At a clamped boundary suppress duplicate selection signals, reveals and loads. Do not wrap. A different direction can move immediately.

### Pacing contract

- Extend the existing `BrowseArrowPace` gate used by Browser arrows. Accept unmodified and Shift page events. Route film arrows through the same 65 ms gate.
- On a fresh physical press, perform one immediate step and consume it. Native page movement must never also run. Preserve system initial repeat delay.
- After the first OS repeat, hold a single pending request. Admit it on the first frame at least 65 ms after the previous step and after that step has painted.
- Further repeats coalesce. Check the gate at dispatch time, so a single event cannot both advance and schedule a duplicate. Slow drawing reduces rate without producing a catch-up burst.
- Update cursor, selection, target viewport, cached thumbnails and Preview together. Queue visible thumbnails first, then the target preview. Reuse the after-paint path already in Browser.
- On a cache miss paint a correct placeholder immediately and replace it only for the current generation. Never wait for release to repaint or block navigation on full decoding.
- On release stop dispatch immediately, discard pending work and call `release`. Retain only classification state for the existing same-key X11 window of **≤12 ms**.
- A matching re-press in that interval is a repeat subject to the original gate. After the interval clear held state so a real second tap inside 65 ms still jumps immediately.
- Focus loss, view removal, modal entry, unmap or window deactivation clears pacing and any pending tick. A different key clears the old pending step and acts immediately.
- Keep the separate 85 ms Viewer canvas hold policy. Skip editable fields, popovers, inspector controls and separators. Give strip navigation precedence over window pan and comparison shortcuts.

## 7. Browse layout and single exploration bar

### Widget tree

```text
Browser.root → GtkPaned horizontal
  start GtkRevealer → .browser-navigation → GtkPaned vertical #browser-tree-preview
    start GtkBox → Favorites header, favorites body, divider, Folders header, tree scroller
    end   GtkBox #browser-preview-disclosure → preview header, #browser-preview-panel
  end GtkBox vertical .browser-stage
    GtkBox horizontal .browser-location
      GtkButton sidebar
      GtkBox .browser-nav-commands → Back, Forward, Parent
      GtkBox .path-pill → GtkStack path_control, GtkMenuButton #browser-folder-menu
        breadcrumbs → #browser-breadcrumbs → crumb viewport → root, segments, overflow
        entry       → GtkEntry #browser-location
      GtkBox.linked #browser-view-modes → GtkButton view switch, GtkMenuButton #browser-sort-menu
      GtkSearchEntry #browser-search
    state/recovery region when needed
    details_scroll → listing → optional .browser-details-header, grid_overlay
      GtkScrolledWindow → GtkGridView #browser-grid or GtkListView #browser-rows
#status-bar → expanding status, GtkRevealer → #browser-selection-actions, #browser-thumb-zoom
```

Keep navigation full height beside the file area. Remove `browser-tools`, its spacer, mode buttons, standalone Home/Refresh and the vertical toolbar fallback.
Details column headings remain part of the sortable listing. Empty, loading or error states replace content or use the status area. No persistent second row.

```text
[Sidebar]  [‹][›][↑]  [⌂ Home / datasets / cali…48h / plates / raw_img      ⋮]  [▦│▾]  [⌕ Search]
  …                                  file content                                           …
Total 148 items · 2.4 GB                              3 selected   Open   Compare (P)     − ━●━ +
```

### Allocation

- 38 high, 10 px side insets, four 6 px inter-group gaps. Use 4 px above and below the 30 px controls. Draw bottom rule inset so no extra pixel accrues.
- Sidebar is the existing flat 30×30 `sidebar-show-symbolic` action. Three 30×30 navigation buttons use 2 px internal gaps, total 94 px.
- Use 16 px `go-previous-symbolic`, `go-next-symbolic` and `go-up-symbolic` in quiet ink. Keep Alt+Left, Alt+Right, Alt+Up and disabled history/root explanations.
- Linked control is 58×30 including divider, split 32 + 26. Search stays trailing. Path width = measured file area − 226 − Search width.
- Search uses existing 148 → 256 px over 180 ms, compact 108 → 184 when file area <680 px. Use outer width targets, including theme padding. Keep end edge fixed.
- Reserve at least 168 px for the path. Cap Search expansion at the available remainder. At 900 with a 216 sidebar and 6 separator, 678 − 226 − 184 leaves 268 px.
- Constrain user drag so the file area keeps at least 502 px at standard scale. At larger text recalculate minima. Use a temporary sidebar overlay if the minimum no longer fits beside it.
- Never wrap or horizontally scroll the bar. Let the file listing alone scroll horizontally in Details, with headings and cells locked together.

### Path pill and location editing

Use a recessed 30 px pill, radius 7, 1 px inset rule, 4 px inner start, 2 px end, trailing `view-more-symbolic` button 26×26.
The breadcrumb viewport expands. Segment targets are at least 24 high, with 5 px horizontal padding, 12.5 px type and 12 px presentation-only slash separators.
Use a 16 px home symbol and Home for the home prefix. Else display the actual filesystem root and keep Home accessible from Favorites.
Use quiet ancestors and a 600-weight, full-ink leaf. Remove the old blue current-folder block from the leaf. Give every segment its full destination as tooltip and accessible name.

1. Measure actual Pango widths. Cap intermediate text at 132 px with middle ellipsis. Reserve the leaf's natural width up to half the usable segment area while fitting ancestors.
2. Keep the root and nearest parent when possible. Fold oldest intermediate segments into one 26 px ellipsis menu in source order, reclaiming unused space for the leaf.
3. At minimum, use icon-only root, ellipsis, then a middle-ellipsized leaf. If space is still insufficient include root in the menu. Never hide the leaf or trailing menu.
4. A segment navigates once. Leaf click is a no-op. Blank pill space or Ctrl+L invokes `win.location`, swaps to the entry with a 100 ms crossfade, focuses and selects the full path.
5. Enter submits a local absolute, home-relative or confirmed-folder-relative path. On success confirm history once, rebuild crumbs, update current place and focus files.
6. Escape restores confirmed location and prior focus. Blur never submits. An empty or failed path keeps editable text, focus and an error description in an anchored popover with Retry.
7. Keep the previous confirmed folder on failure. With no prior folder, show Retry and Open Folder… in the content area. Ignore late navigation results.

The trailing menu lists Refresh (`win.folder-refresh`), Edit Location (Ctrl+L), Open Folder… (`win.open-folder`), a hairline, then Pin to Favorites.
Use the confirmed folder for pinning. Show Remove from Favorites for custom pins and a disabled “Already in Favorites” for built-ins. Disable unavailable actions while resolving a path.

### View and sort

Use the **destination** icon on the primary half. Grid offers List initially, then the last chosen List or Details. Both return to the previous Grid width.
Use `view-grid-symbolic`, `view-list-symbolic` and `view-list-details-symbolic` with a symbolic list fallback. Tooltip and accessible label say “Switch to Details” or the actual destination.
The secondary `pan-down-symbolic` button opens an end-aligned 210 px popover. Give it a separate target and “View and sort” name.
Use 8 px padding, 28 px radio rows, 16 px check column, 6 px group spacing and 1 px rules. Checked state always reflects the current listing.

| Group | Mutually exclusive rows | Effect |
|---|---|---|
| View | Grid, List, Details | Update `BrowserZoom`, remembered non-grid choice, thumbnail control and primary icon together |
| Sort By | Name, Size, Type, Modified | Update criterion only via `Sorting::commit` |
| Order | Ascending, Descending | Update direction only |

Preserve Details heading mapping Name / Type / Size / Modified → 0 / 2 / 1 / 3 and repeat-click reversal. Update the menu on header clicks and zoom rung changes.
On change retain selected paths, file focus and leading scroll anchor. Up/Down moves menu focus, Enter/Space applies and closes, Escape closes without change and restores the invoking button.
Ctrl+F keeps the existing focused filename filter, live results and Escape clear/anchor restoration. Preserve editable key routing. Show “No matching files” with Clear Search when appropriate.

### Selection in the footnote

Use the existing 26 px `#status-bar`. Keep status expanding at start, selection actions just before the trailing Grid size slider. Hide coordinates in Browser.
At N≥1 crossfade `#browser-selection-actions` in 120 ms. Show `N selected`, **Open**, **Compare (P)** with 6 px gaps, 24 px targets and tabular count.
Remove duplicate selection wording from the left summary, retaining total, size and primary facts as space permits. Ellipsize the summary first, expose the full text on focus or hover.
Open calls `win.open-selected` for the eligible primary photo. Compare calls `win.compare-selected` with 2–4 eligible photos. Count every selected item, explain any excluded entries.
When selection reaches one, a single image enables Open immediately. For mixed selection expose “2 of 3 selected items can be compared” on Compare. Keep visible labels stable.
For invalid counts keep the action visibly disabled with a reason. P can still announce the hint. Return on a folder in the listing continues to navigate.
At zero move focus back to the file view before hiding. Preserve slider position. On constrained text widths use compact Open and Compare icons with full accessible labels and key hints.

## 8. Favorites and the directory tree

In `browser.rs` the Favorites expander lives inside Folders. Both paint titles. The group and `#browser-places` add different margins, then buttons add padding.
`populate_places` prefers full-color names at 20 px. The tree adds its own expander and 20 px icons. Together these create competing headers and irregular label starts.
Make Favorites and Folders independent siblings above Preview. Keep navigation, tree expansion and Preview sizing independent.

```text
GtkPaned vertical #browser-tree-preview
  start GtkBox vertical
    GtkToggleButton #browser-places-disclosure → label FAVORITES, trailing chevron
    GtkRevealer → GtkScrolledWindow → GtkBox #browser-places → flat destination buttons
    GtkSeparator
    GtkToggleButton #browser-folders-disclosure → label FOLDERS, trailing chevron
    GtkRevealer → GtkScrolledWindow → GtkListView #browser-folder-tree → GtkTreeExpander
  end #browser-preview-disclosure → #browser-preview-header + #browser-preview-panel
```

- Both groups open initially. Use 26 px flat header targets, 14 px leading inset, 10.5 px weight 600, 0.08em tracking and quiet ink. Apply tracking with Pango if necessary.
- Use a 12 px trailing disclosure glyph, down when open and toward the text flow when shut. No framed expander, nested indentation or persistent header fill.
- Rows are 28 high, radius 6, margin 1 vertical / 6 horizontal, padding 0 / 8. Place the 16 px symbol at x=14 and label at x=38 with 8 px gap.
- Keep Pictures, Home, Desktop, Downloads in existing order when available. Deduplicate equivalent paths. Keep Home if Pictures resolves to Home.
- Map to `folder-pictures-symbolic`, `user-home-symbolic`, `user-desktop-symbolic`, `folder-download-symbolic` and fallback `folder-symbolic`. Follow icon theme changes.
- Custom pins follow built-ins in insertion order, with basename and full-path tooltip. For duplicate labels append the shortest distinguishing parent, middle-ellipsized.
- Pin once by normalized local path. Persist custom pins per user independently of recents. Reflect success immediately, announce it, and keep navigation focus unchanged.
- On write failure restore prior membership and offer Retry. Missing pins remain identifiable with a warning and Remove via context menu or Shift+F10. Removal never touches the folder.
- Plain click or Enter opens the folder. On confirmation update `.current-folder` and selected semantics. While loading keep the previous current row and a trailing spinner on the pending destination.
- Hover uses an 8% wash. Current uses `@v_selected`, `@v_selected_ink` and a 2 px inset leading rule. Keyboard focus adds a separate ring. Mirror the rule in RTL.
- Divider uses 1 px `@v_line` with 10 px side and 6 px vertical margins. Align both headings and row outlines. Maintain the tree's own nested depth.
- At tree depth zero put the disclosure in the 16 px leading symbol column and start text at x=38. Omit redundant root folder art there. Indent descendants by 16 px per level.
- Preserve lazy expansion and keyboard traversal. Use 16 px symbolic folders on descendants. Keep a full-path tooltip and existing active-path reveal.

Give the upper pane all remaining height. Limit an expanded Favorites list to the lesser of six row pitches or 40% of upper space after headers and divider when Folders is open.
Allow its own vertical scroll beyond that cap. The tree receives the rest. When Folders closes let Favorites use the spare space up to its natural height.
Only when both upper groups are closed collapse the upper pane to its headers and divider. Remove the current dependency on the Folders expander alone.
Retain `#browser-preview-toggle` and the draggable split. Restore the last user divider position when both sides return. Preserve at least one row per open group on short windows.
Preview uses the real contained image, never a stretched crop. Clear old pixels immediately on change. Show pending, unsupported, multiple-selection and empty copy in `#browser-preview-empty`.
On a successful single preview enable keyboard focus and Enter/double-click to open. When collapsing any focused section move focus to its header first.

## 9. Materials, responsive behavior and accessibility

### Precision Darkroom tokens

Reuse the named GTK CSS colors below. The scoped stylesheet consumes aliases without defining their complete palettes.
These are **proposed reference and fallback values** for the new surfaces. Keep the theme provider authoritative. Do not recolor the application globally.
Treat high contrast as the fifth styling case alongside the four explicit theme classes. It overrides every base theme, including legacy polarity.

| GTK role | Dark | Gray | Light | System | High contrast dark / light |
|---|---|---|---|---|---|
| `@v_dock` · chrome | #24272B | #3C4045 | #F3F4F6 | resolved dock | #000000 / #FFFFFF |
| `@v_stage` · matte and path | #17191C | #2B2F34 | #E4E8ED | resolved stage | #000000 / #FFFFFF |
| `@v_dock_ink` · actions | #F1F4F8 | #FAFBFC | #18212C | resolved dock ink | #FFFFFF / #000000 |
| `@v_stage_ink` · chevron and leaf | #F1F4F8 | #FAFBFC | #18212C | resolved stage ink | #FFFFFF / #000000 |
| `@v_quiet` · headings and ancestors | #B2BBC6 | #CCD2DB | #4B5867 | resolved quiet | #FFFFFF / #000000 |
| `@v_line` · decorative divider | #393F46 | #545B64 | #C9CFD7 | resolved line | #FFFFFF / #000000 |
| `@v_edge` · recessed rim | #58616B | #737D89 | #AAB3BE | resolved edge | #FFFFFF / #000000 |
| `@v_selected` · tonal fill | #213F5F | #264B70 | #D2E6FC | resolved selection | #FFFFFF / #000000 |
| `@v_selected_ink` · selected text | #ECF6FF | #F1F8FF | #102D4B | resolved selected ink | #000000 / #FFFFFF |
| `@v_rule`, `@v_selected_rule` · active | #86C1FF | #98CDFF | #165D9E | resolved rule | #FFFFFF / #000000 |
| `@v_focus` · keyboard | #A2D2FF | #B5D9FF | #094F92 | resolved focus | #FFFFFF / #000000 |
| Error ink on dock | #FFA9A9 | #FFC0BC | #9C2527 | according to polarity | #FFFFFF / #000000 |

- For System resolve the live provider on theme change. Fall back by dark/light polarity per row. Recheck contrast on actual surfaces, including composite states.
- Use the dock/ink pair for opaque badges, with a 1 px contrasting rim. Give checks and ticks an opaque backing wherever they overlap image pixels.
- In high contrast invert selected rows. Override every internal rule, tick and check on that fill with `@v_selected_ink`. Paint `@v_focus` on a separate 2 px dock-colored gap outside the selection.
- Maintain at least 4.5∶1 for normal text and 3∶1 for actionable symbols, focus and meaningful outlines. Decorative hairlines alone never carry state.
- Apply `.high-contrast` and `.legacy-high-contrast` last. Use opaque backgrounds, no blur or opacity-only cues, 2 px edges, visible check/tick and focus separated from selection.
- Inherit the desktop UI font. Local fallback order is Cantarell, Noto Sans, sans-serif. Use 12.5 px / 500 for controls and rows, 12 px menu text, 11.5 px tabular facts.
- For controls use transparent rest, `alpha(currentColor,0.08)` hover, 0.14 press, selection pair checked and a 2 px inset focus outline. Disable hover on insensitive targets.
- Disabled controls use 50% ink plus an accessible reason. In high contrast use full ink and a dashed boundary. Busy operations prevent duplicate submissions.
- Use 120 ms for hover, 140 ms for disclosure and grip, 170 ms for stage, 180 ms for dock, toolbar and Search. Honor disabled animations with 0 ms and identical final focus/state.

### Width checks

| Client width | Sidebar default | Preview target | Browse treatment with sidebar shown | Viewing row at default text |
|---|---|---|---|---|
| 900 | 216, initially hidden | 228 | 678 file area, compact Search, path 268 focused | Icon Back and Filenames, common labels |
| 1024 | 216, initially hidden | 228 | 802 file area, full Search, path 320 focused | Full pair tools |
| 1280 | 236 | 252 | 1038 file area, path 556 focused | Full labels, edit options yield first |
| 1440 | 236 | 252 | 1198 file area, path 716 focused | Full labels, stage centered |
| 1600–1920 | 260 | 280 | 1334–1654 file area, path 852–1172 focused | Full labels, extra space stays empty |

Examples assume a 6 px horizontal split. Measure the real separator. Honor the user's sidebar and Preview sizing after first entry. Hidden sidebar gives its entire width back.
Apply the 216/228 tier through 1024, 236/252 through 1599, then 260/280. Use measured available width for all button compaction decisions.
At enlarged text, grow the row to the tallest measured target plus its insets. Keep one line and equal height across modes. Replace labels with accessible glyphs before clipping.
At 1× and 2× scale keep logical geometry, snap strokes to device pixels and test 125% and 200% text. Large type must not shrink hit regions or hide focused targets.

### Keyboard and assistive access

- F6 / Shift+F6 cycles visible regions. Browse order is exploration bar → places/tree → listing → Preview → selection/size controls. Viewing order is header → action bar → rail → canvas/panes → inspector → zoom → dock.
- Skip hidden, disabled and unavailable regions. Tab traverses controls within groups. Restore the previous focused tile on dock entry, otherwise the primary. Preserve drawer focus containment.
- Handle native edit keys and modal/popover input first. With strip focus, consume its selection and activation keys before window-level next-photo, pan, fullscreen and comparison dispatch.
- Expose checked, selected, expanded, busy and disabled states using native semantics. Keep full labels for clipped paths. Announce final selection counts and pane changes once per transaction.
- Reserve focus outlines inside clipping boundaries. Ensure menu dismissal, hidden sections, removed tiles and disappearing overlays always provide a mapped focus destination.
- Mirror logical navigation and path layout for RTL. Preserve literal left/right overlay meaning, actual pane-letter mapping and native horizontal device deltas.

## 10. Implementation slices and verification gates

| Slice | Developer handoff | Required proof before merging |
|---|---|---|
| 1 · Shell | `workspace.rs`, `floating.rs`, `comparison.rs`, `input.rs` · route predicates, one bar, inner stack | Browser P works without an open editor tab. Record right control rectangles across 1→2→3→1 and verify 0 px drift |
| 2 · Dock | `browser.rs`, `style.css` · persistent model and projection, border tab, resize, wheel | Same list and adjustment identity after ten transitions. Verify both wheel signs, diagonal pass-through, F9 and no drag overlap |
| 3 · Selection | `browser.rs`, `comparison.rs`, `input.rs` · path transactions and activation | Exercise 0/1/2/3/4/5+, mixed entries, failed loads, pane drop, Edit cancellation, fullscreen and tile double-click exactly once |
| 4 · Paging | Browser and input controllers · allocation measurement and pacing | Check example capacities, partial final page, changed zoom, reversal, Shift, 12 ms repeat pair, genuine second tap and no post-release movement |
| 5 · Browse | Browser construction, status, menu, paths and sidebar styling | Long paths, failed location, pin persistence, separate group collapse, Preview restore, all nine radio choices and one bar at 900 |
| 6 · Design QA | Review rendered Browser, Viewer, Editing and Comparison | Capture 900×640, 1024×768, 1280×800, 1440×900 and 1920×1080. Repeat light/dark, gray, System changes, both contrast polarities and motion off |

### Hook migration

- Keep `#image-stage`, `#image-bench`, `#editor-canvas`, `#image-action-bar`, `#zoom-hud`, `#comparison-topbar` (inner tool host), `#comparison-settings` and `#comparison-tools-center`.
- Retain `#comparison-overlay-right`, `#comparison-overlay-left`, opacity menu/scale/value, `#comparison-linked`, `#comparison-filenames`, `#comparison-return`, `#comparison-a`…`-d`, pane headings, facts, numbered slots and zoom controls.
- Retarget `#comparison-histogram`, `#comparison-exif` and `#comparison-smoothing` to the three shared image IDs in order. Replace outer compare-page assertions with inner stage and Viewer pill assertions.
- Replace `#image-filmstrip-toggle` with `#filmstrip-toggle-tab`. Preserve `#filmstrip-dock`, `#filmstrip-resize-handle`, `#browser-filmstrip`, `.film-active`, `.film-tick`, pending and warning IDs.
- Keep `#browser-breadcrumbs`, `#browser-location`, `#browser-search`, `#browser-view-modes`, `#browser-sort-menu`, grid/rows and `#browser-selection-actions`. Assert new parents and radio semantics.
- Preserve both disclosure names on the flat header controls, `#browser-places`, `#browser-folder-tree`, `#browser-tree-preview`, Preview hooks, `#status-bar` and `#browser-thumb-zoom`.
- Update role- or ancestry-based expectations explicitly. Remove obsolete compact-toggle, nested expander and second-toolbar selectors. Never leave invisible duplicate widgets for automation.

This draft defines expected behavior. Rendered comparisons, timing traces, assistive-technology checks and acceptance remain with implementation review.
