# Cycle 8 · visuAlysium Native

**T148 · Tier 2 Studio · Precision darkroom · Draft for T149 and T150**

Open a recent folder, compare real frames, adjust a photograph while it stays visible, then inspect or undo one change at a time. Keep the existing registration mat, neutral surrounds, local symbolic icons and restrained blue selection rules. The photograph, contact sheet and interactive tone curve carry the visual detail. Use native GTK4, libadwaita, Cairo and `resources/style.css` offline. No new crates, assets, fonts or services.

**Design assumptions.** Measurements are logical px at normal text size, inclusive of borders. Use client width before subtracting the rail. Settings means the nested adjustment disclosures. Filmstrip preference lasts for the window session. Recents continue to store folders. File replacement keeps the existing open-in-Viewer behavior. No product decision is pending.

## 1 · Welcome → recent location

Keep the 192 × 96 registration mat, Open Photo… and secondary actions in their current order. Place one centered group 12 below the buttons. Use a horizontal `AdwClamp` capped at 464 with 16 minimum side margins. Wrap the secondary actions onto centered rows at their measured minimum. Keep the status page vertically scrollable on short windows.

- Group `GtkBox` → “Recent Locations” (12/16 semibold), 4 gap, `GtkScrolledWindow` → vertical `GtkBox#welcome-recents.recent-locations` with zero spacing. Give the scroller one inset 1 line, card fill and radius 10. Horizontal Never, vertical Automatic, propagate natural height, no vertical expansion. Height = `min(count,5) × 36`, max content 180. Retain all eight saved entries. Use a 4 wide overlay thumb in an 8 gutter when scrolling.
- Row `GtkBox` → flat Open button expanding to fill → horizontal 16 folder glyph, 8 gap, 13/18 semibold leaf (middle ellipsis, max 48% of text space), 8 gap, 12/16 quiet parent (end ellipsis, fill), then a **sibling** 32 × 32 Remove button. Inset 8 on the left, 8 on the right. One line, no tile shadows. Root shows its path once. Use an image glyph and file-open route only for actual file entries. Show full paths in tooltips and accessible names.
- Hover fills a radius-8 row inset 2. Tab reaches Open then Remove, arrows move between rows in the same column and scroll into view. Enter/Space activates only the focused button. Remove updates the list only, then focuses the next row or previous last row, otherwise Open Photo…. While opening, prevent repeat activation and use existing progress. Success enters Browse. Unavailable path keeps focus and offers removal. Report save failures through the existing notice even when empty. Hide the entire group, heading and gap at count zero.

## 2 · Dock, tabs and rail

Use one Inspector box and reparent that box intact. The following tree shows Edit with both panes visible.

```text
GtkBox vertical
  AdwHeaderBar 48                                      #edit-image
  #image-action-bar 40
  editor page → GtkBox horizontal, expanding
    .tool-rail 56
    AdwOverlaySplitView (end) → GtkPaned horizontal
      start → GtkOverlay stage                         §7
      end   → GtkBox vertical #inspector-pane
        GtkStackSwitcher #inspector-tabs               fixed
        GtkStack (expand, nonhomogeneous both axes)
          selected-action → GtkScrolledWindow #inspector-scroll
            GtkStack → photo (.inspector) | tool (#tool-panels.inspector)
          layers → GtkBox vertical                     tab title History
            GtkScrolledWindow #history-scroll → .inspector → #history-states
            GtkBox #history-footer                     fixed
  #status-bar 26
```

**At 900 and above** enter Edit on Photo with the dock visible. Keep split uncollapsed, sidebar empty and hidden. Paned start resizes and shrinks, end stays fixed. Default widths and example allocations with a 6 separator are below. Draw one centered 1 rule in its hit area. Compute the position from actual Paned allocation minus measured separator minus dock. Clamp user resizing to 312–344, guard position notifications and retain manual width until layout reset. Remove the 128 rail subtraction, 1200 collapse test and 640 canvas floor in both responsive layout and Viewer transitions. Hiding the dock reclaims separator and dock.

| Client | Rail | Default dock | Photo width |
|---:|---:|---:|---:|
| 900–1199 (900) | 56 | 312 | 526 |
| 1200–1399 (1200 / 1280) | 56 | 320 | 818 / 898 |
| 1400–1599 (1440) | 56 | 336 | 1042 |
| ≥1600 (1920) | 56 | 344 | 1514 |

**Below 900** detach end, collapse split and use its modal end sidebar. Default closed on entry or crossing down. Inspector or deliberate tool selection opens it. Width = `min(320, max(0, split width − 16))`, set both sidebar limits in px and clear the dock minimum. Use opaque dock, 1 inset edge, black 36% scrim over the remaining content, no shadow. Focus the current tab, confine focus, dismiss via close, scrim or Escape after local cancel. Restore opener or canvas. Crossing up restores previous dock visibility unless explicitly changed in the drawer. Preserve page, disclosure, scroll and focus identity across moves. Viewer hides rail and Inspector. Move, panel hiding and manual Inspector toggle retain their existing behavior.

**Width budget.** Both page scrollers use `hscrollbar_policy(Never)`, vertical Automatic, expand both axes and disable natural width propagation. Pin tabs and footer outside. Set one 1 inset rule on the pane, clear inherited nested `.inspector` padding/borders. Reserve 16 total for vertical scrolling including any native scrollbar. At normal size, page sides 10 each, card border 1 and inner sides 9 each give `usable = dock − 56` (256 / 264 / 280 / 288). If a scrollbar measures wider, subtract the excess. Use actual available width in drawers.

- Fill and `hexpand(true)` every row, card, scale and flexible label. Set shrinkable widths, remove fixed child minima and constrain both dropdown factories. End-ellipsize titles with full accessible text, wrap explanations, warnings and checks by word then character. Measure each row including steppers, menu buttons and translations. When minimum exceeds allocation put value below label, then stack actions, selectors and coordinate fields vertically. Spin text may scroll internally while typing. Never crop a control or rely on scrollbar policy to hide excess width.
- Tabs use a 48 dock band with 8 side insets, two equal 36 high segments in a radius-9 track. Active gets selected fill, semibold ink and 2 bottom rule. Inactive uses quiet ink. Left/Right switches pages, Tab enters content. At large text allow header height to grow and use two full-width stacked segments with wrapped labels if measured titles fail. Keep independent scroll positions and reveal focus. No title or instrument above the tabs.
- Rail `.tool-rail.rail` → vertical scroller (Never/Automatic) → six centered 40 × 40 flat buttons, 20 symbolic icons from `tools::TOOLS`, 8 top inset, 4 gaps, radius 8. In order use Move (`win.navigate`, V), Photo (`win.photography`), Crop (`win.crop`, C), Rotate / Straighten (`win.rotate`), Resize (`win.resize`), Transform (`win.transform`). Preserve bare widget IDs and action shortcuts. Show tool name and assigned key in tooltip, full action name to assistive technology. Active `.selected-action` gets pressed state, selected fill and 3 × 24 leading rule. After 12 gap, a 32 × 1 divider and 8 gap, add a 40 Inspector utility bound to `win.inspector`, distinct from the tool group. Mirror leading cues in RTL.

## 3 · Selected action, Settings and History

**Photo Edit.** In `#photo-target` use “Photo Edit” as the only primary heading, 16/22 semibold in a 36 row with 8 below. Leave the document name intact. For a named non-background target add a quiet 12/16 subtitle below, end-ellipsized with full name on hover. No editable target shows a wrapped reason and insensitive controls. Opening, read-only and failed documents retain their specific message and no stale controls.

Use independent `GtkExpander` cards in order **Light → Curves → Colour → Detail → Effects** (Vignette), then **Operations…** and existing source/technical disclosures. Retain `#photo-section-0…3` for the original four and insert `#photo-section-curves` after Light. Only Light opens initially. Preserve disclosure state through rebuilds. Cards use card fill, 1 line, radius 10, 8 between, 36 header with 16 chevron and 14/20 semibold title, 8 bottom padding. Tool panels reuse these dimensions.

- `.direct-photo` → `#photo-family-{family}` → `.parameter-row` → 32 label/value line then full-width 32 slider lane. Use 4 gaps, right-aligned 136 × 32 spin (72 text area including padding and two 32 steppers), family reset 32 with 16 glyph. A 5 solid dot beside the title and enabled `#photo-reset-{family}.photo-modified` indicate committed non-default values. Reserve the slot at default, disable reset. One reset per family, including grouped controls. Keep label double-click reset. Repeat instances use a dedicated dropdown row.
- Trough 4 high, radius 2, edge on card, filled portion rule. Thumb 14 circle with 2 card halo, ink at rest, rule on hover and 18 with an outer ring while pending. Keep the hit lane fixed. Preserve nonlinear Kelvin and quick ranges. Out-of-range numeric value stays exact with thumb at nearest end and “Outside slider range” on its own line.
- `#photo-settings-{12,14,15}` sits below its primary value. Use a collapsed 32 Settings row, 1 top line and 6 between subordinate fields. `#photo-operations` opens an ordered list with 36 headers (enable, position, flexible disclosure, 32 actions menu), wrapped quiet summary underneath and 2 leading selection rule. Keep bypass, reorder, duplicate and delete. No extra layer of padded cards. Empty copy “No operations yet”.

**History.** In `workflows.rs` rebuild list content independently of its footer. Drop the redundant heading. `GtkListBox#history-states.history-list` shows initial state 0 then oldest to newest `#history-state-{at}`. Use 40 minimum rows, 8 insets, 32 tabular index column with a 1 connecting line, expanding step title and quiet trailing delta. Compute signed step distance from the cursor (“−2 steps”, “+1 step”). Use local HH∶MM only if a real timestamp exists. Move metadata below the title if tight.

Current row uses selected fill, 3 leading rule and “Current”. Future rows use quiet ink and a hollow marker, remain reachable and announce “Undone”. Up/Down moves focus, click or Enter navigates the cursor without creating history. Reveal the current row after movement. Keep “No edits yet” beside the initial state when alone. On capture failure show “History unavailable” and disable navigation. Footer 48 minimum with 1 top line, equal Undo/Redo buttons 32 high, 8 gap and 32 History / Named Snapshots action. Bind existing actions and disable at boundaries. Use symbolic buttons and full tooltips if text fails to fit.

## 4 · One release, one edit

Apply this contract to all document-changing inputs in Photo Edit, Operations, layer opacity, Curves, Crop, Rotate / Straighten, Resize and both Transform modes. Include linked fields, canvas handles, horizon lines and numeric Settings. Navigation, zoom, comparison wipe, guides, selector changes that only choose what to edit and disclosure state stay view-only.

| State or event | Required behavior |
|---|---|
| Idle → begin | Capture before native value change, including trough presses. Save exact starting values, linked fields, geometry or nodes, tab, revision, layer, operation instance, parameter and a unique input sequence. Capture scope, channel and point for Curves. |
| Pressed / dragging / repeating / typing | Keep a local candidate. Sync scale, spin, dependencies and readout under a signal guard. Update lightweight Cairo guides, spline and knots from that copy, at most once per frame, targeting 60 fps. Show ring and tabular value with 2 underline, accessible “Pending”. Keep last committed pixels. **Zero** document drafts, edits, History, redo checks, photo renders, histogram requests or inspector rebuilds. |
| Commit boundary | Primary release including outside the widget with capture, touch end, key release after Arrow/Page/Home/End repeats, stepper click or hold release, Enter or genuine focus-leave of edited text. A discrete wheel step commits once, continuous scroll on scroll-end. Click actions, switches and document-changing choices commit once on activation. |
| Validate | Consume the sequence once before any focus change. Revalidate identity, finite values, bounds, point ordering and geometry. Unchanged or neutral returns idle with zero work. Invalid entry keeps text, focus and a short wrapped correction with `.error`. Reject invalid geometry without changing pixels. No branch prompt for invalid input. |
| Review | Only a valid changed commit from earlier history can open `#redo-branch-prompt`, once, before session mutation. Freeze the candidate. Cancel (default), close or Escape restores exact originals and redo. Continue rechecks identity and applies once. Stale target reloads current values with a notice. Review never adds `.error`. |
| Commit → idle | Submit the final values together, one atomic document edit, **one undo entry and one image render request**. Refresh History, dots, summaries and controls once. Retain focus and scroll. Keep old pixels until the matching frame arrives. Ignore stale frames. Report failures via existing notice, resync to authoritative state and never replay the edit. |
| Cancel | Escape has priority over drawer, tool, fullscreen and global shortcuts. Touch cancel, lost capture, forced unmap or stale target cancels. Restore pre-gesture controls, guides and selection under guard, clear pending cues and swallow late release, click and focus-leave. No edit, prompt or render. |

Use the same finish path for all triggers. Group native spin subcontrols as one focus target. Hold repeats accumulate locally. Enter consumes the sequence even if release follows. Block callbacks during initialization, rebuild, focus restoration and synchronization. A mere focus visit does nothing. The existing `inspector.rs::preview_numeric_edit` can prompt, mutate a session and schedule pixels. Keep that work entirely off motion and `value_changed`, and prevent double scheduling at finish.

**Geometry.** Release applies the complete valid rectangle, linked dimensions, angle or transform in one step. Derive linked dimensions from the captured ratio, round once to whole pixels. Aspect, link, guide and mode choices alone set constraints. Rebase controls to the resulting canvas after success so the next gesture starts from the new dimensions or identity transform. Existing Apply buttons may finish an outstanding valid change only, disable them at rest. Cancel only discards pending input. Undo reverses a completed gesture. Never require a second Apply or submit twice via blur and click.

## 5 · Inline Curves

Use `photo.rs::direct_photo` family 11 once inside the new disclosure. Remove the Light launcher, floating 520 × 344 host, positioning, dock/float controls, Points popover, `instrument_dock`, extra toolbar and menu entries. Preserve `win.curves` as a compatibility route to Photo → expand → scroll to plot → focus. `win.curve-visibility` reflects/toggles inline disclosure in Edit. Selecting a Curves operation targets its instance here. Opening, collapsing and changing channels create no operation. Show virtual identity until the first real change. Preserve all scopes and untouched instances.

1. In `#photo-family-11.direct-photo` use a vertical box with 6 gaps. `#curve-channel` becomes four equal grouped toggles 32 high, **RGB / R / G / B**, active rule and checked state. RGB maps to existing index 0 (Luminance, named “RGB master · Luminance” for accessibility), then Red, Green, Blue. Next line `#curve-scope` Global / Shadow / Highlight and `#curve-extended` ±4 Y. Stack when tight. Channel arrows select, Tab enters the graph.
2. Focusable Cairo `GtkDrawingArea#curve-canvas` centered, width `P = min(280, usable)`, height `clamp(round(0.75 × P),180,210)`. Examples 256 × 192, 264 × 198 and 280 × 210. Size from allocation with no fixed minimum width. Plot insets left/top/right/bottom 24/8/8/16. X 0–1, Y 0–1 or −4…4, rising upwards. One mapping for drawing and hit testing. Use stage fill, 1 edge frame, quarter grid in line, 1 dashed quiet identity from (0,0) to (1,1), 2 solid rule spline using the existing interpolation. Align strokes to device pixels. Knots radius 4 ink with 2 stage outline, selected radius 6 rule with ink ring, pending extra dashed ring. Only the selected channel draws.
3. Click empty plot to add on release. Select nearest knot within 16, lower index wins ties. Drag clamps between adjacent inputs using existing representable gap, endpoint X fixed. Right-click, double-click, Delete or Backspace removes an interior knot once. Suppress click after drag. Maximum 64 including both endpoints. Home/End selects endpoints, Page Up/Down previous/next knot, arrows move X/Y by 0.01, Shift by 0.1. Follow §4 for moves. Announce point index and coordinates on selection and commit.
4. Under plot show “Point 2 of 3 · In 0.5 · Out 0.62” (example) and **Reset curve** for current scope/channel, disabled at identity. Family reset remains “Reset all curves”. A closed **Points** disclosure provides existing per-point Input/Output spins, interval midpoint Add Point and Remove Point controls, stacked inline. Keep `#curve-point-{point}-{coordinate}` and `#curve-point-summary-{point}` unique. Disable endpoint input/removal, impossible insertions and Add at capacity with explanation. No nested scroller.

## 6 · Editing precision · maximum 2 decimal places

One presentation rule for `inspector.rs::numeric_text`, `curve_point_summary`, spin input/output and `digits`, `tools.rs::number`, resets, tooltips, error limits, Operations… summaries, History, overlays, accessible value text and all editing labels. Format finite values after unit conversion, decimal nearest with halfway away from zero. Strip trailing zeros and decimal separator, normalize negative zero. No raw float interpolation or exponent output. Keep units in labels and outside editable numbers.

| Maximum digits after decimal | Applies to | Sample display |
|---|---|---|
| 0 | Kelvin, whole crop/resize pixels, counts, integer rotations, integer zoom | 6500 K · 2400 px · 90° |
| 1 | Straighten, tenths-based geometry, brush flow and tenths-based layer opacity | −2.3° · 72.5% |
| 2 | Exposure, gamma, contrast, brightness, tint, gains, levels, hue, radius, amount, detail, vignette, curve X/Y, ratios, fractional transforms, other percentages and remaining fractional fields | −0.35 EV · 1.2 · 0.08 px · 33.33% |

Set digits to the row limit. Reject a third fractional digit before insertion, including paste, with “Use up to two decimals” adapted to the field. Permit incomplete sign/decimal while typing. Use visible steps at least one display unit, preserving coarser increments and the nonlinear temperature mapping. Keep precise loaded and pointer values separately. Never parse rounded output back on focus, refresh, reset synchronization or linked updates. Convert opacity to percent once. For nonzero magnitudes rounding to zero use “<0.01” or “>−0.01” in explanatory text at two digits, adapting the threshold to precision. In spins use rounded numeric text with a separate approximation cue and accessible explanation. Dirty state and validation use actual values.

## 7 · One filmstrip for Viewer and Edit

**State.** Initialize `filmstrip_requested = true` once per window. Bind a stateful `win.filmstrip` to the request, including the existing menu action. Only deliberate toggles change it. Remove width defaults and separate Viewer vetoes from `browser_responsive`, route changes, `apply_viewer` and controller dispatch. Recompute on open, accepted replacement, folder publication/filter change, route, mode, fullscreen and toggle.

```text
eligible = editor page AND canvas showing AND NOT fullscreen
has_set = published sorted/filtered image candidates include active source AND count ≥ 2
visible = eligible AND has_set AND filmstrip_requested
S = 72 if visible else 0
```

Welcome, Browse, Compare, fullscreen, no matching folder and single images reserve zero. Evaluate candidates from the folder snapshot before mounting the lazy film model. While indexing show no empty bar. When eligible but lacking a set, show the toggle insensitive with reason “Needs two photos in this folder”. Keep preference intact. Build/sync the existing image-only model on reveal and invalidate stale indices on republish. Avoid hidden thumbnail work.

**Action bar.** In `#image-action-bar` place one `GtkToggleButton#image-filmstrip-toggle` after Histogram and EXIF, before Edit-only Guides and Inspector. Leave `#edit-image` in the shared header. Use 32 height, radius 6, 16 local symbolic grid icon, 6 gap, “Filmstrip”, 8 side padding. Tooltip “Show or hide filmstrip” plus F9 on line two. Bind F9 in eligible modes, checked = requested, selected fill and 2 underline. Maintain accessible name when compact.

At 1280 show labels. Below 1100 or on measured shortage put tool options into the existing popover first. At 900 use a 32 square Filmstrip icon, preserving Histogram and EXIF. If still tight collapse other action labels to named symbols then move Edit-only options and comparison controls to their existing overflow. Keep the three shared actions visible, no horizontal scrolling at 900+. Below 900 keep shared controls first in focus order if scrolling is needed.

**Reserve space once.** Move the old filmstrip sibling of the bench into the Paned start stage. Main child is the existing `canvas_overlay` with `margin_bottom = S`, inner stack margin 0. Bottom-aligned, full-width, unmeasured overlay child is `GtkScrolledWindow.filmstrip` → horizontal `GtkListView#browser-filmstrip`. Set horizontal Automatic, vertical Never. The photo, wipe, info cards and HUD share the reduced allocation. `#zoom-hud` stays centered 16 above its inner bottom, hence **88 / 16** above stage bottom shown / hidden. Bound HUD to photo width minus 16. Preserve HUD reveal and fit/zoom behavior. Toggle atomically, no animated resize or second shelf. Keep `#status-bar` outside.

**Frames.** 72 = 1 top line + 7 inset + 56 tile + 8 bottom scrollbar gutter. Replace the 88/96 requests and 116 × 60 picture plus caption. Use 80 × 56 radius-6 cells, 72 × 48 contain-fit images on stage, 6 gaps, 8 minimum ends. Center short runs, scroll longer runs horizontally and bring active into view. No caption height. Use filename tooltip and accessible position/count. Active source gets a 2 rule framed by stage and a bottom center tick, independent of Browse multi-selection. Keyboard focus gets a separate inset ring. Left/Right moves focus, Enter/Space or single click opens once via existing guarded replacement. Current frame is a no-op. Preserve unsaved-work review. Keep old ring while pending, show a small progress indicator on the destination. On acceptance move ring to the new source in Viewer. Cancel or failure retains prior image, mode and focus with an error notice on failure. Use a symbolic placeholder for unavailable thumbnails.

## 8 · Material and access

Use existing `@v_*` roles from `app.rs` for CSS and resolved Cairo colors. Hex pairs are in column order. **Line** is decorative. **Edge** carries control boundaries. Use **rule** for selected boundaries and **focus** for keyboard rings.

| Theme | Stage / dock / card | Ink / quiet | Line / edge | Selected / selected ink | Rule / focus | Danger |
|---|---|---|---|---|---|---|
| Dark | #141618 / #24272B / #2C3035 | #F2F4F6 / #BCC4CD | #454C55 / #7D8793 | #30445E / #F2F4F6 | #94BFFF / #A9CAFF | #FFAEAA |
| Gray | #2B2C2E / #3C3E40 / #46484B | #F4F4F4 / #D0D2D4 | #626568 / #A1A5AB | #46566B / #F4F4F4 | #B1D0FF / #B1D0FF | #FFBDBA |
| Light | #DCE0E4 / #F4F6F8 / #FFFFFF | #20262D / #515D69 | #C9D0D8 / #727D89 | #DCE9FA / #20262D | #174F94 / #174F94 | #9D2929 |
| System | @view_bg_color / @headerbar_bg_color / @window_bg_color | @window_fg_color / same | @borders / @window_fg_color | @accent_bg_color / @accent_fg_color | @accent_color / same | @error_color |
| High Contrast 21:1 | #000000 all | #FFFFFF both | #FFFFFF both | #FFFFFF / #000000 | #FFFFFF both | #FFFFFF |

- System pairs stage and dock with native view and headerbar foreground. Re-resolve on live switches. For selected cues use selected ink if accent fails. Require ≥4.5:1 text and ≥3:1 essential graphics against adjacent fill, including hover. Fall back to the matching Dark or Light role pair where native contrast fails.
- Native or legacy High Contrast overrides every theme. Reverse every black/white pair for light polarity. Use opposite ink on selected fills. Opaque surfaces, no opacity dimming, translucent HUD or shadows. Keep binary focus, outlines, glyphs, timeline and knots. Use dotted grid, dashed identity, solid spline with stage halo, hollow future markers, dashed disabled outlines and explicit error glyph/text. Use solid black scrim in this mode. Preserve photograph colors.
- Inherit local GTK UI sans (Cantarell → Noto Sans → sans-serif fallback), 13/18 regular, 12/16 secondary, weight 600 emphasis, tabular digits. Focus uses 2 inset outline with 2 clearance. Transitions 90 ms hover, 120 ms disclosure, instant drag. Disable transitions, animated scrolling and HUD fades with reduced motion.
- Outside High Contrast, mix 7% ink into the surface on hover and 12% on press. On both use full ink for all text and rule for essential edges. Selected fills stay unchanged with selected ink and rule, adding an inset 1 outline on hover. Disabled uses quiet ink and insensitive state. Errors use danger on the base surface with a text explanation. In High Contrast hover outlines and press inverts.
- F6 / Shift+F6 traverses mapped header, actions, rail, photo, Inspector, zoom and strip. Tab navigates controls, panel shortcut only from canvas. Preserve accessible labels, units, pressed, expanded, invalid and disabled reasons. At 200% text grow rows vertically and wrap, maintain width caps. Welcome keeps one-line rows with a 180 viewport and fewer visible rows if necessary.

## 9 · Developer verification and changed assertions

1. **Welcome and shell** · Add `#welcome-recents` to the currently unnamed box. Check 0/1/5/8 entries, long paths, unavailable/remove-last and failed saves. In `workspace_layout.rs` assert pane box parenting, two independent scrollers, pinned tabs/footer and 56 rail. Measure at 899, 900, 1200, 1280, 1440 and 1920, both resize directions and splitter extremes. At 900+ require disjoint canvas/dock bounds, every mapped control within page width and horizontal adjustment upper ≤ page size. Repeat with long labels, all disclosures, every tool, all themes, 100/200% text and RTL.
2. **Controls** · In `editor_tools_smoke.rs` separate six tools from the utility. Preserve `#photo-target`, `#photo-value-{family}-{parameter}`, `#photo-scale-{family}-{parameter}`, `#adjustment-value-*`, `#straighten-slider`, geometry IDs and History IDs. Assert Photo Edit on Background. Replace raw float round-trip text assertions including the `numeric_text` unit test with display ceiling plus exact underlying focus-only stability. Include negative zero, tiny values, opacity and repeated instances.
3. **Gesture proof** · In editor and `canvas_instruments_smoke.rs` exercise actual press/many moves/release per family, knot X+Y, linked resize and geometry. Count session changes, undo entries and render submissions after settling. Expect 0/0/0 during motion and cancellation, 1/1/1 on changed commit. Verify smooth local redraw, Undo/Redo, stepper hold, keyboard repeat, Enter followed by blur, invalid text, stale target and both prompt outcomes. Replace Apply-required assertions.
4. **Curves** · The current drawing area is `#curve-plot` in `inspector.rs`. Rename it and its CSS/test lookup to `#curve-canvas`. Assert one inline plot, all 12 scope/channel combinations, insertion/removal limits and identity reset. Retire floating shell, movement and docking expectations for `#curve-instrument`, `#curve-title`, `#curve-shell`, `#instrument-dock` and `#image-curves`. Update `workspace_smoke.rs` and layout action inventories.
5. **Filmstrip** · Extend `browser_smoke.rs` and layout checks for lazy hidden model, 0/1/many, default ON, menu/button/F9 sync, Viewer ↔ Edit, fullscreen return, Browse, sorting, guarded switch and failed open. At 900 and 1280 verify no bar crowding with wipe active, exactly 72 reclaimed, HUD gap 16 to strip or stage and no blank band. Verify keyboard-only use, both contrast polarities and reduced motion.

These are implementation acceptance checks. Runtime design QA follows the developer builds.
