# visuAlysium Native · Cycle 9 professional OS application refurbishment

**T154 · Design draft for Project Lead review · GTK4, libadwaita and Cairo · baseline `ea66a75`**

**Job** — Find a photograph quickly, judge it against another frame, adjust light and framing precisely while looking at the image, then verify or reverse the edit and export. The image earns the highest contrast and largest uninterrupted area. A straight column of values lets the eye scan an entire adjustment stack without following a zigzag of symbols.

**Assumptions** — Tier 2 Studio applies because the handoff gives no explicit tier. Measurements are logical px including borders, at normal text size. Width means client content before rail subtraction. Designs below are targets. Evidence is the supplied X11 observations and the checked-out implementation, without fresh captures. Keep the Cycle 8 interaction contract in [the previous handoff](cycle8-edit-polish-filmstrip.md) wherever this document changes presentation. No open product decision.

## 1 · Direction and task paths

Two directions fit this product. A **light table** would use warm paper, charcoal captions, monospaced measurements and a broad bottom tray of tools around a contact sheet. **Precision darkroom** keeps the existing registration marks, graphite surround and right-side working column, pairs local UI sans with tabular figures, and gives each parameter a fine track that grows from its neutral value. Choose the darkroom. The dock stays predictable at 900, and neutral controls stop competing with colour and exposure decisions. Light and Gray change materials within that same composition.

| Surface | Shortest useful path and visual hierarchy |
|---|---|
| Welcome | Registration mat → Open Photo… → Viewer. Alternatively choose a recent folder → Browser, or New Canvas → dimensions → Create. |
| Browser | Current folder and search → real contact sheet or rows → select to inspect the fitted preview → open primary file, or choose 2–4 and Compare. Preserve existing keyboard and double-click routes. |
| Comparison | Select a pane → check linked detail at 100% or blend a pair → return to Browser. The active photo and its name lead, view settings follow. |
| Viewer | Inspect fitted pixels → zoom or advance via strip → Editing. The image, then cursor RGB and optional histogram, then navigation. |
| Editing | Start on Photo Edit → adjust Light or the inline spline → release → check Before / after → History or Export. Crop and transform use the same live frame with local guides. |
| History and output | Walk actual committed states on the timeline → return to current or branch deliberately → check the captured export thumbnail, destination and validation → submit once → read receipt. |

Retain local assets and native symbolic icons. For missing glyphs use original monochrome 16 × 16 symbolic SVG paths or equivalent Cairo paths, inheriting foreground. Use 1.5 strokes with round joins and a 2 inset. Histogram uses four bars rising 4, 8, 12 and 6 from y=14. Filmstrip uses a 12 × 10 frame, two edge perforation columns and a clear central gate. Before / after uses a bisected frame with a solid left half. Keep a single shape per action across bar, tooltip context and menu. All assets offline. No decorative icon tiles.

## 2 · Shared materials

Use the 21 existing `@v_*` roles in `src/app.rs`. Keep four stepped surfaces. Stage surrounds pixels and plots, window holds header, action bar and status, dock holds sidebars, rail and Inspector, card lifts inputs, active segments and true floating panels. Use the surrounding dock itself behind disclosure rows. Change the late umbrella background assignments in `resources/style.css` so they respect this separation. Resolve Cairo paint from the same roles on theme changes.

| Role after v_ | Dark · default | Gray | Light | System |
|---|---|---|---|---|
| stage | #141618 | #2B2C2E | #DCE0E4 | @view_bg_color |
| window | #1B1D20 | #333537 | #EBEEF1 | @window_bg_color |
| dock | #24272B | #3C3E40 | #F4F6F8 | @headerbar_bg_color |
| card | #2C3035 | #46484B | #FFFFFF | @window_bg_color |
| ink | #F2F4F6 | #F4F4F4 | #20262D | @window_fg_color |
| quiet | #BCC4CD | #D0D2D4 | #515D69 | @window_fg_color |
| line | #454C55 | #626568 | #C9D0D8 | @borders |
| edge | #818C98 | #A6ACB2 | #606D7B | @window_fg_color |
| selected | #334558 | #49596A | #DCE8F2 | @accent_bg_color |
| selected_ink | #F2F4F6 | #F4F4F4 | #20262D | @accent_fg_color |
| rule | #97B6D1 | #B2C9DE | #365E83 | @accent_color |
| focus | #B7D6F2 | #C7E1F6 | #204F7B | @accent_color |
| primary | #90B1CE | #AFCBE4 | #345D80 | @accent_bg_color |
| primary_ink | #141618 | #20262D | #FFFFFF | @accent_fg_color |
| danger | #FFAEAA | #FFBDBA | #9D2929 | @error_color |
| success | #A6DAB8 | #B6E6C5 | #226344 | @success_color |

- In custom themes stage_ink and dock_ink inherit ink, selected_rule and selected_focus inherit rule and focus. In System pair view and headerbar with their native foregrounds and use selected_ink for weak selection cues. Let similar host surfaces share a hairline. Recheck composited colours on appearance changes, including already open dialogs. Require text ≥4.5∶1 and essential graphics, boundaries and focus ≥3∶1 against adjacent fill. Prefer matching foreground then the corresponding Dark or Light fallback pair, then the full fallback palette if shared roles fail. Repaint without changing values, layout state or image colours.
- **High Contrast 21∶1** overrides all four choices via native or legacy contrast, in either polarity. All four fills black, every ink, line, edge, rule, focus, danger and success white, selected and primary white with black text, markers and inner focus. Reverse every pair in light polarity. Lift transparent. Remove opacity, shadows, gradients, dimming and glass. Use solid outlines, inverse pressed/selected, check or filled marker, dashed disabled edges, dotted grid, dashed identity and solid curve. Use explicit text and distinct error/success glyphs. Preserve photograph pixels. Keep Preferences at four choices.
- Use a single inset 1 line per structural boundary. Use line at 65% for section dividers, 100% for pane seams, edge at 100% for essential boundaries. Hover mixes 7% ink into base, press 12%, both use full ink. Selected keeps its fill and adds an inset 1 selected_rule on hover. Lift = black 24%, reserved for floating surfaces at y=4, blur 12. Radius 4 for small images, 6 for buttons and fields, 8 for grouped tracks and popovers, 10 for floating cards and recents. Capsules use half height, circles half diameter.
- Set spacing in increments of 4 / 8 / 12 / 16 for adjacent controls, related rows, panel edges and major groups. Inherit GTK UI sans, local Cantarell, Noto Sans, sans-serif fallback. Reference font size/line box in px is 13/18 regular for labels, 13/18 weight 600 for section headers and selection, 12/16 for captions and status, 16/22 weight 600 for panel titles and 24/32 weight 600 for Welcome. Scale with user text settings. Use `font-feature-settings: "tnum"` on all numeric text including entry text nodes, percentages, metadata and table columns. Avoid artificial tracking.
- Focus-visible is an inset 2 focus ring with 2 clearance, selected_focus on selection, primary_ink on primary. Add a contrasting backing on pixels. Keep focus distinct from pending, selected and error. Disabled retains readable quiet ink, no elevation or hover, insensitive semantics and a reason on its label or parent. Busy gates the affected action and preserves its width. Report success in place and failures beside the field or in the existing notice with a recovery path. Announce state changes once.
- Hover and frame lift 90 ms, disclosure and HUD reveal 120 ms, ease out. No animated measure changes on gestures, layout crossing, strip toggle or focus restoration. With animations disabled, switch instantly, including search expansion, scrolling and fades. Keep the HUD inactivity timer separate.

## 3 · One numeric control

### Composition and fit

Use one reusable **CenteredStepper** at every app-owned spin site. Build a horizontal `GtkBox.stepper` with two real flat buttons around an editable centre backed by one adjustment. Use a centred single-line entry with spin-button range semantics. The entry owns the value, both buttons act on that value. Keep no hidden native stepper or duplicate accessibility children. No outer margins, spacing, native entry frame, button relief or minimum inherited from the enclosing toolbar.

```text
                 24             64              24
              ┌──────┬──────────────────────┬──────┐
    Exposure  │  −   │        −0.35         │  +   │   28
              └──────┴──────────────────────┴──────┘
    Zoom      [  −             118%             +  ]
```

- Standard 112 × 28, end buttons 24 × 28, centre minimum 64 including 4 each side. Use equal widths in every state, 12 × 12 glyphs with 10 × 1.5 strokes centred optically. Fix physical order minus left, plus right even in RTL. Align numeric text at 0.5, with a stable midpoint. Use a 6 corner radius, card fill and inlet dividers 1 × 12 in line at 65%. Resting outline transparent, hover edge hairline, press wash on the affected end only. At limits disable that end without moving the value. Pending adds a 2 rule under the value, invalid adds a danger edge and wrapped correction below.
- Zoom uses a centred combined run such as **118%** with a quiet, noneditable suffix inside the middle cell. Allocate the run by measured text plus suffix, centre it as one, use a zero width gap for % and 4 for px or K. Input, selection and paste operate on digits/sign/decimal only. Never append a separate unit after plus. Keep units in tooltip and accessible value for compact fields. In geometry use a group caption “Pixels” where both fields share it.
- Compute required width from the longest formatted bound including sign, potential fraction, unit and 8 padding. Take max with 64, add 48. For paired geometry expand to fill each column, e.g. 132 × 28 with 84 centre. If measured minima exceed the pair, stack. During partial input scroll inside the entry. Never truncate a committed value. At increased text size use max(28, measured line + 8) for height. In an exceptionally narrow drawer drop optional units, then place full-width value between the same two ends on its own row, reducing centre minimum to the measured number plus padding. Allow text navigation within unusually long entries.

### Gesture contract

| Trigger | Result |
|---|---|
| Focus and typing | Tab enters the value once. Left/Right and native selection, clipboard, undo and IME stay local. Capture exact original before first change. Keep incomplete sign or decimal while editing. Enter or genuine focus departure commits a changed valid value once. Moving within the composite never commits. A focus visit alone changes nothing. |
| Minus or plus | On primary press focus the field without losing its candidate, step immediately, start repeat after 400 ms, repeat every 80 ms to the limit. Stop on release, cancel or unmap. Capture outside release. Consume the corresponding click so it cannot step again. Keyboard or assistive button activation without a press sequence steps once. |
| Keys and wheel | Up/Down step, Page keys use the configured page increment, preserve existing bounds keys and slider navigation. Repeats finish on key release. Only a focused value consumes wheel input. One discrete detent finishes once, accumulate smooth deltas and finish at scroll-end. Otherwise let the Inspector scroll. |
| Reset | Keep the label and scale double-click routes. Double-click a resettable readout at rest to invoke its named reset once. Leave native word selection while actively typing and keep rapid plus/minus clicks as steps. Claim the reset gesture and suppress trailing release. Retain the existing drag boundary for a real slider move. For a stationary click sequence on a resettable scale disambiguate a potential second click before publishing a first trough jump. Use the system double-click interval only for that ambiguity. |
| Cancel and failure | Escape restores exact pre-gesture values, linked controls, selection and guides before drawer, fullscreen or global handling. Lost capture, touch cancel, forced unmap or stale target abandon the candidate. Swallow late events. Invalid document input keeps focus and text, sets invalid, and explains the correction. No prompt or edit. Block navigation until corrected or cancelled. |

**Document inputs** include all adjustment sliders, Curves, Operations, opacity, geometry numbers and direct manipulation. Reuse the existing sequence boundary. Snapshot tab, revision, layer, operation instance, parameter, linked state, scope/channel/point and gesture ID before native changes including trough presses. Sync only local candidate, thumb, numbers, spline and guides under guard, at most once per frame. Keep committed pixels. During motion issue zero document drafts, history changes, redo prompts, renders, histogram requests or Inspector rebuilds.

On primary release, touch end or the matching finish event, consume the sequence before blur. Validate identity, finite range, geometry and point order. Exact no-op returns idle. A valid branch freezes the candidate for one `#redo-branch-prompt`. Cancel by default, close or Escape restores originals and redo. Continue revalidates then commits. A changed commit is one atomic edit, one undo entry and one render request. Refresh once, restore focus by key and scroll, preserve displayed pixels until a matching frame arrives. Reject stale frames. On failure resync from authoritative state and show the notice. Undo/Redo remain usable at valid boundaries. Do not replay after failure.

**Other inputs** retain their domain. Zoom, wipe, comparison opacity and guides remain view-only and responsive, with no history or document render. Preserve live zoom steps, Fit versus explicit 100%, current zoom draft protection and owner-specific invalid text recovery. Viewer Enter on invalid zoom restores the previous display and returns focus to canvas, preserving Fit. Escape abandons a dirty entry first. Selection preview, New Canvas, JPEG quality and new-point output update local fields only until their existing explicit action. Only expose double-click reset where the host defines a reset. Never invent a document edit on dialog blur.

**Precision** — Keep original labels for `parameter_digits`, increments and identity. Format after conversion, round halfway away from zero, trim trailing zeros and separator, normalize negative zero. Zero decimals for integer pixels, counts, Kelvin and zoom, one for straighten, flow and opacity, at most two everywhere else including summaries, errors, assistive text and status. Preserve coarser steps, including 10 K. Use at least one display unit for arrow increments. Reject exponent, nonfinite, excess fractional digits and invalid paste before insertion with a precision-specific explanation. For tiny nonzero values show rounded 0 with a separate approximation cue and explain “<0.01” or “>−0.01” at two digits. Keep exact loaded and pointer values separately. Never parse the display back on focus, refresh or linked updates. Apply percentage conversion once.

**Access** — Give the centre a real spin-button role, editable text, accessible range interface, min/max, current numeric value, formatted value text with units, label relation, disabled/invalid state and description of any error. Provide named button actions such as “Decrease Exposure” and “Increase Exposure”, reachable by assistive technology, with equivalent keys on the single tab stop. Focus within outlines the whole composite. Announce pending once and final value on commit, without narrating repeats.

### Widget identity contract

Keep the original widget name on the **editable centre**. The unnamed `.stepper` parent and `.decrement` / `.increment` children are found relative to it. One named value per original scope. A shared lookup resolves a name to its owner for adjustment, text, focus, validity and commit. Replace concrete SpinButton downcasts and assumptions about immediate parents in production and tests together. Move show/hide to the whole labelled row. Do not generate names from shortened captions.

| Scope | Keys and migration |
|---|---|
| Photo and operations | Keep `#photo-value-{f}-{p}`, `#photo-scale-{f}-{p}`, `#adjustment-value-{id:?}-{parameter}` and `#layer-opacity-value`. Enumerate each stepper once. Scale stays a GtkScale. |
| Inline curves | Keep `#curve-point-{point}-{coordinate}` with 0 input and 1 output, and `#curve-point-summary-{point}`. Add `#curve-new-output` for the separate midpoint form. |
| Geometry and tools | Resolve `#geometry-*` under the active `#panel-{tool}`. Actual dimension keys are `#geometry-width` and `#geometry-height`. Retain literal “X (px)”, “Y (px)”, “Angle (degrees)”, “Custom aspect”, affine, corner and guide keys. Keep `#straighten-slider`. Traverse in logical field order independent of grid placement, excluding inactive transform mode. |
| Zoom | Keep `#zoom-percent` and `#comparison-percent`. Move `#comparison-out` and `#comparison-in` from private spin children to the real outer buttons. One pair per HUD. |
| Dialogs | Preserve “JPEG quality” and selection field names from `tools::number`. Give previously unnamed New Canvas entries `#new-canvas-width` and `#new-canvas-height`. Keep existing accessible names. |

## 4 · Photo Edit and the Inspector

### Width and vertical rhythm

Retain the single reparented `#inspector-pane`, pinned `#inspector-tabs`, “Selected action” and “History” pages (internal `selected-action` and `layers`), independent `#inspector-scroll` and `#history-scroll`, pinned History footer and remembered splitter. At ≥900 enter Editing on Photo Edit with visible dock. Viewer hides dock and rail. Use the actual separator measurement, 6 assumed with a centred 1 line, 52 rail. Hiding the dock restores its entire width plus separator.

| Client width | Default dock | Example remaining stage | Usable page |
|---|---:|---:|---:|
| 900–1199 | 312 | 530 at 900, 550 at 920 | 272 |
| 1200–1399 | 320 | 822 at 1200, 902 at 1280 | 280 |
| 1400–1599 | 336 | 1046 at 1440 | 296 |
| 1600+ | 344 | 1518 at 1920 | 304 |

Clamp manual dock to 312–344 until reset. Stage at 900 with the widest dock is 498. Set 12 each side plus one 16 end gutter including scrollbar, subtract any excess measured scrollbar. Clear nested padding and the current 12 inter-section box spacing. Horizontal Never, vertical Automatic, no natural width propagation. Nonhomogeneous stacks, zero rigid canvas minimum, shrinkable dropdown factories on both selected and popup faces. Verify allocations, including ends of scales, instead of trusting hidden scrollbars.

Below 900 collapse to the same modal end drawer, initially closed on entry/crossing, width min(320, split allocation − 16) floored at zero. Clear dock minimum. Inspector or tool opens, scrim 36% black, close/scrim/Escape dismiss after local cancellation. Contain focus and restore opener or canvas. Preserve page, scroll, disclosures and focus key on reparent, cancel interrupted gestures, restore prior dock preference on widening. At large type stack label over complete control, then pairs and selectors vertically, then tabs if necessary. Keep English parameter names on one line from 900–1280 at standard size, with no ellipsis. At 200% or in translations use the entire row for the label before wrapping long text.

### Reading order

```text
   [ Selected action           History ]     pinned
   Photo Edit
   ─────────────────────────────────────
   Light  •                            ⌄
   Exposure                ↶  [ −  0.35  + ]
   ──────────────────┊━●────────────────────
   Brightness                 [ −    0   + ]
   ──────────────────●──────────────────────
   …                                         sample rows
   ─────────────────────────────────────
   Curves                              ›
   Colour                              ›
   Detail                              ›
   Effects                             ›
   Operations…                         ›
   Source & import        ⚠ 1 warning  ›
```

- Pinned 48 band with 8 inset and 32 segmented track. `#photo-target` gets 36 for the sole **Photo Edit** title, 4 below, optional quiet 16 line for a named non-Background target. Keep document title above. Locked or unsupported targets explain how to choose an editable layer. Opening, read-only and failed sessions show their specific reason and no stale controls.
- Preserve independent disclosures in diagram order, Light alone open on a new tab. Keep `#photo-section-0…3`, `#photo-section-curves`, `#photo-operations` and per-tab restoration. Flat 32 headers with inset top hairline, 13 semibold leading title, 4 gap to a 5 modified dot and a trailing 16 chevron in a 24 slot. Point to end when closed, down when open. Use a custom expander label with decorative trailing glyph, suppress the stock leading arrow and its space. Keep the expander's accessible expanded state, full-row click, Enter/Space and keyboard disclosure. Hover wash only. No card fill, radius, border or bottom gap on each section.
- Parameter = 28 baseline row + 24 scale lane + 4 separation. Remove 32 minimums on descendant boxes, repeated family headings for single controls and redundant spacers. First eight values use 448, plus 48 tabs, 40 title, 32 Light and 4 top breathing room = 572. At 900 × 720 with 48 header, 40 actions and 28 status, 604 remain before optional notices. Keep Levels after Whites. A notice or short height scrolls content only.
- Row budget at 312 dock is 272 − 112 stepper − 28 reset slot − 8 gaps = **124 for text**. Align every centre on the same x axis. Reserve a blank 28 slot even at default. Hide the actual button from paint, targeting, Tab and accessibility until committed values differ. Modified shows a 14 reset glyph with explicit scope tooltip. On reset return focus to the triggering field or disclosure before the button disappears. Keep `#photo-reset-{family}` and `.photo-modified`. Compare exact defaults, including all curve nodes and saved instances, never rounded text. A section dot and accessible “Modified” summarize any modified family. Use a single reset at the section header for a single-family section such as Curves, as a sibling outside the disclosure target. For multiple families use the dot plus existing scoped resets inside. Avoid a destructive reset-all across unrelated operations.
- Grouped reset affects the chosen operation instance only. Put a shared reset on the first row of Shadows/Highlights, Blacks/Whites, Temperature/Tint and Hue/Saturation and name both parameters. Keep RGB gain and Levels reset in their compact group header. For repeated operations provide the existing full-width instance selector above, including position and bypass. Preserve virtual defaults until the first edit. Show a modified cue on the relevant instance choice.
- Use “Source & import” as the visible short title, accessible “Source and import details”, count with warning symbol and actual singular/plural, no badge when clear. Put wrapped warnings first, then Technical import details. Keep Settings and technical disclosures at 28 high, one 8 leading indent, zero nested card borders.

| Existing families | Short labels in display order | Detail retained in tooltip, access or subordinate controls |
|---|---|---|
| Light 0, 1, 2, 3, 6, 7 | Exposure, Brightness, Contrast, Gamma, Shadows, Highlights, Blacks, Whites | EV on exposure and shadows/highlights, linear black/white limits, original ranges and coupled bounds |
| Levels 5 | Input black, Input white, Gamma, Output black, Output white | Master / Red / Green / Blue selector above, include channel in accessible name |
| Colour 8, 4, 9, 10 | Temperature, Tint, Red gain, Green gain, Blue gain, Hue, Saturation, Vibrance | K, Δuv, degrees and existing gain linkage |
| Detail 12, 13, 14 | Sharpen, Blur, Denoise | Settings 12 Radius and Threshold, 14 Spatial and Range. Preserve σ, px and Blur alpha explanation |
| Effects 15 | Vignette | EV, Settings 15 Centre X/Y, Radius X/Y and Softness |

`#photo-settings-{12,14,15}` keeps primary indices 0, 2, 5 respectively. Operations… uses 36 flat list headers with enable, order, expanding title and actions, wrapped 12 summary below, 2 leading rule on selection. Keep enable/bypass, reorder, duplicate, delete, Add, layer targeting, opacity, masks and technical details. Curves selection reveals the same inline plot. Empty copy “No operations yet”. Retain reasons for unavailable saved operations.

### Horizontal scale treatment and GTK CSS

Apply `.studio-scale` to every app horizontal GtkScale including Photo, Operations, straightening, wipe and comparison opacity. Use a real native scale for input, focus and accessibility. Disable built-in origin highlight and numeric label. Draw a passive Cairo track beneath the transparent scale, same allocation, unable to target or focus. Keep its **measured** trough 12 and paint just 4 centred within it. The old thumb sets a minimum without normalizing theme margins. Explicitly reset all sides on the slider itself in every state. Remove the old `.direct-photo`, pending, Operations highlight and secondary-bar scale overrides before installing this block at application priority after shared styles.

```css
scale.studio-scale.horizontal,
scale.studio-scale.horizontal > trough,
scale.studio-scale.horizontal > trough > highlight,
scale.studio-scale.horizontal > trough > fill,
scale.studio-scale.horizontal > trough > slider {
  margin: 0;
  padding: 0;
  border: 0;
  background: transparent;
  box-shadow: none;
}
scale.studio-scale.horizontal { min-height: 24px; min-width: 24px; }
scale.studio-scale.horizontal > trough {
  min-height: 12px;
  min-width: 12px;
}
scale.studio-scale.horizontal > trough > highlight,
scale.studio-scale.horizontal > trough > fill {
  min-height: 0;
  min-width: 0;
}
scale.studio-scale.horizontal > trough > slider {
  min-width: 12px;
  min-height: 12px;
  border-radius: 50%;
  background-color: @v_quiet;
  box-shadow: inset 0 0 0 1px @v_stage, 0 1px 2px @v_lift;
}
scale.studio-scale.horizontal:hover:not(:disabled) > trough > slider,
scale.studio-scale.horizontal:focus-visible > trough > slider {
  background-color: @v_ink;
}
scale.studio-scale.horizontal.pending-edit > trough > slider {
  box-shadow: inset 0 0 0 1px @v_stage, 0 0 0 2px @v_rule;
}
scale.studio-scale.horizontal:focus-visible {
  outline: 2px solid @v_focus;
  outline-offset: -2px;
}
.high-contrast scale.studio-scale.horizontal > trough > slider,
.legacy-high-contrast scale.studio-scale.horizontal > trough > slider {
  background-color: @v_ink;
  box-shadow: inset 0 0 0 1px @v_stage;
}
```

Measure the native thumb start and end using GtkRange slider geometry after allocation. The current centre is their midpoint. Paint a round-ended edge track between reachable endpoint centres, inset half the measured thumb from the range bounds. Map values using the actual quick domain, axis direction and inversion. Snap lines at device scale. Draw only the segment from neutral to current in rule, with an 8-high 1 tick at neutral. At default leave zero coloured length. Use zero for signed exposure, brightness, shadows, highlights, tint and angle, 1 for unit gains and gamma, actual reset point for levels and other neutral controls. Temperature uses the saved baseline (default 6504 K) through the existing nonlinear mired mapping, never the arithmetic midpoint. For one-ended quantities fill from minimum. In high contrast use a 1 base line with 4 solid segment and hollow pending ring. Paint pending ring over a contrasting gap. Redraw on local changes, range, size, scale factor or theme only.

Preserve exposure quick ±5 versus typed ±20, gamma quick 0.1–4 versus 0.05–10 and the other original domain pairs. Clamp only the thumb, keep the exact value and show “Outside slider range” beneath. Never use negative margins or size changes to centre, elevate or focus. Require zero GTK parser, measurement or allocation warnings, specifically zero `GtkGizmo (slider) reported min height -2`. CSS parsing alone cannot establish runtime compliance. Verify mapped scales across the matrix in §9.

### Inline Curves

Keep `#photo-family-11` only in Curves. No floating duplicate. `win.curves` reveals, scrolls and focuses `#curve-canvas`. Preserve `win.curve-visibility`. Use `#curve-channel` with four equal 28 segments RGB / R / G / B, active raised and semibold. RGB is the existing luminance master at index 0. Arrow keys switch. Follow with `#curve-scope` Global / Shadow / Highlight and `#curve-extended` ±4 Y chip, then graph, selection summary and Points. Use 8 between groups. Changing any selector or opening the graph is view-only.

Centre plot width min(280, usable), height clamp(floor(width × 3/4), 180, 210), e.g. 272 × 204. Keep plot padding left/top/right/bottom 24/8/8/16, one mapping for hit and paint, x 0–1, upward y 0–1 or −4…4. Stage fill, 1 edge, 4 × 4 cells with 1 line, quiet 3-on/3-off identity from (0,0) to (1,1). Use existing sampled interpolation in a 2 rule stroke. Render only selected channel. Knots radius 4 with 2 stage halo, selected radius 6 with 1 ink ring, dashed outer pending ring. Keep terminal rings inside the allocation.

Click open plot to insert on release. Pick nearest knot within 16, ties lower index. Clamp to ordered neighbours with the existing minimum representable gap, fix endpoint X, cap at 64 including endpoints. Right-click, double-click, Delete or Backspace removes an interior point once. Suppress after-drag clicks. Home/End select endpoints, Page Up/Down previous/next, arrows nudge by 0.01, Shift by 0.1. Report selection and commit in `#curve-selection-summary`, e.g. “Point 2 of 3 · In 0.5 · Out 0.62”. Show Reset curve only when current scope/channel differs, distinct from Reset all curves. In `#curve-points` place each point's In and Out steppers side by side with 8 gap and labels above. Keep interval, midpoint Add Point with explicit output, and Remove Point. Explain disabled endpoints, invalid gaps and capacity. No nested scroller.

## 5 · Geometry, local tools and History

**Geometry** — Replace padded `.geometry-card` with dock fill. Title 16/22, then 12 to inputs, 8 between columns and rows, 12/16 labels above with 4 gap. Dropdowns 28 high, 8 inset and trailing 16 chevron. Independent constraints use labelled 28 toggle chips with a check when set. Retain real choices, accessible labels and the existing update guards.

| Panel | Row sequence |
|---|---|
| Crop | Pixels, X / Y then Width / Height in a 2 × 2 grid. Aspect dropdown, Custom aspect only for Custom, Swap orientation, Crop guides (thirds, golden, none). |
| Rotate / Straighten | Angle stepper ±180°, `#straighten-slider` ±45°, Inscribed crop, two equal rotate actions then two flip actions. Keep horizon points and canvas line synchronized. |
| Resize | Width / Height, Link aspect initially on. Derive dependent dimension from captured ratio and round once. |
| Transform | Affine / Perspective selector. Affine pairs Translation X/Y, single Rotation, Shear X/Y, Scale X/Y. Perspective pairs X/Y per corner clockwise from top left, then Centre X/Y. Keep Transform Reset above the footer. |

Full-width horizontal `.geometry-footer`, two equal 32 buttons with 8 gap. Cancel secondary and Apply primary with tool-specific accessible name. Disabled buttons use quiet ink on transparent base. Enable Cancel for pending input, Apply for a valid changed candidate only. Intercept Cancel before focus-leave commit. Apply and blur drain the same sequence once. Release already applies, then rebase to new dimensions or identity. Undo reverses a finished edit. Constraint-only changes create no history. Keep selection and other local tools' explicit Preview/Apply/Cancel paths, swatches, guide lists, point limits and availability explanations.

In `instruments.rs` replace the coloured `rect_handles` crop squares with 10 white squares with 1 graphite halo, midpoint handles 10 × 6 along the edge, hover/keyboard target marked by a second graphite inset, active inverted. Maintain at least 24 hit targets centred on actual geometry, nearest wins. Preserve mapping, guide choices and outside dim. Draw neutral dual strokes for horizon, transform corners and wipe grip. At an image boundary draw the visual inward and retain the real anchor. Remove the fixed bottom-left 310 × 24 geometry text rectangle. Route “Geometry pending · Release to apply” to the leading status slot during drag. For typing show “Enter to apply · Esc to cancel”. In hidden chrome use the tool's inline status or an accessible status announcement. Keep non-geometry draft explanations available.

**History** — Keep `#history-states` and `#history-state-{at}` in initial-to-newest order. 40 minimum rows, 8 side inset, 24 tabular index, 8 gap to title. Thin vertical line through marker centres broken at each 6 dot, ending at first/last. Current uses selected fill, solid ring and “Current”, earlier rows solid dots and signed distance, future rows hollow with “Undone” and positive distance. Move metadata under title if needed. One state shows “Initial state” and “Current · No edits yet” without a dangling line. On capture failure show “History unavailable” and disable navigation. Arrows focus, Enter/click travels without a new edit. Reveal current. Pinned 44 `#history-footer` with inset top line, three equal flat 28 targets Undo / Redo / Snapshots (`#history-undo`, `#history-redo`, `#history-history`). Switch all three to named symbols together if labels fail. Preserve boundary sensitivity, snapshots dialog and branch review.

## 6 · Shared shell and image stage

### Header, modes and action bar

Use a 48 AdwHeaderBar, 12 outer insets, start-aligned **Browser | Viewer | Editing**, centred flexible document title with middle ellipsis and full tooltip, then main menu and native window controls. Leave drag region intact. Use a 36 recessed stage capsule, 4 inset, 28 equal segments sized to longest caption + 24. Active segment uses card fill, ink 600, inset 1 line and a soft 1px lift. Inactive uses quiet ink. Drop linked seams, box borders and all active underlines. Use the same geometry at 32 height with 2 inset for Inspector, curve channels and Browser view modes. Current mode uses accessible selected/pressed state. Arrow keys move in a group, Space/Enter activates. Active route is a no-op.

**Routing matters.** Today `populate_chrome` has two buttons and `apply_viewer` relabels the second. Use three stable slots and a single live `#edit-image` in the opposite image slot. In Viewer it says Editing and invokes `win.edit-image`. In Editing it says Viewer and invokes `win.viewer` (currently a toggle). Render current slot as selected, never dispatch the toggle on itself. Keep focus on the activated destination after success. When outside the image page keep `win.editor` as the return to Viewer, including the existing empty Welcome route. Keep Editing insensitive until an image is available in the image workspace. Browser uses `win.browser`. Comparison has its own Back to Browser command, no false active image segment. Do not bypass preparation, review, provisional visibility or finish-input checks. Change selection only after acceptance. Remove the duplicate end placement and 132 fixed request. Retain menu and shortcut routes.

| Region | Order and state |
|---|---|
| `#image-action-bar` start | `#image-undo`, `#image-redo` under existing visibility and sensitivity, Edit tool options and Before / after (`#comparison-toggle`, `win.wipe`), then flexible space |
| Shared end | Histogram `#image-histogram` → EXIF `#image-properties-toggle` → Filmstrip `#image-filmstrip-toggle` in both image modes |
| Edit end | Guides ▾ `#image-guides` → Inspector `#image-inspector-toggle`. Guides remains a menu button with expanded state and the existing popover, active while open. Inspector stays synchronized with rail and action. |
| Compare | Back → flexible space → Link views → pair-only blend controls → Filenames, Histogram, EXIF, Smoothing. Preserve each `#comparison-*` hook and sensitivity. |

40 band, 8 side insets, 4 gaps, 1 bottom line. Every action face is 28 high, radius 6, 8 horizontal inset, 16 symbolic icon, 4 gap and 13 label. Transparent rest, common hover/press, selected fill with filled glyph or small end check for toggles, distinct focus ring. Use GtkToggleButton for persistent states, including Link views and all comparison checks. Use the same face for ordinary actions and menu triggers with truthful roles. Keep form checkboxes in forms. Remove higher specificity Filmstrip and checked-preset underline rules, raw toolbar checks and inherited 32 button minima. Icons retain full names, dynamic shortcuts and disabled reasons.

At ≥1280 show labels when measured widths fit. Below 1100 or earlier on measured shortage move tool options into the existing popover, keeping Before / after directly reachable as a compact icon where possible. Then remove action labels as a group. By 900 use 28 square icons, Guides 36 including disclosure. Even 10 squares, 9 gaps, 8 extra for Guides and 16 padding use 340. Keep Histogram, EXIF and Filmstrip visible. Move wipe options or less frequent Comparison settings into labelled overflow before any scrolling. In header shorten title first, then use named mode icons. Restore full faces only when the measured wide variant fits with 8 spare. Preserve focus through popover moves. No horizontal action scrolling at ≥900. Below that retain keyboard-reachable scroll arrows as last fallback.

**Rail** — 52 dock with 1 internal end seam, vertical automatic scroller, 8 top inset and 4 gaps. Centre 36 × 36 flat buttons with 20 symbolic icons and radius 8. Keep `#edit-tool-group` in Move, Photo Edit, Crop, Rotate / Flip / Straighten, Resize, Transform order and retain bare IDs. Selected uses tonal fill and 2 × 20 leading rule. Mirror cue in RTL. Keep `#edit-tool-divider` 28 × 1 with 12 above and 8 below, then `#rail-inspector` as separate utility. Keep assigned keys in tooltips.

### Zoom and contact strip

For Viewer, Editing and Comparison use one glass treatment over photographs. Derive from Dark stage #141618 at 92% alpha with #F2F4F6 ink, #BCC4CD secondary and #B7D6F2 focus, 1 inside white at 20%, lift outside. Hover/focus raises opacity to 97%. Use a dark selected pair for presets and card fill for the centre control. Restrict this dark adaptation to floating image controls across normal themes. In High Contrast use opaque polarity pairs throughout. No backdrop blur or image readback.

```text
    ‹   ›     [ −   118%   + ]    │    Fit    100%    ⛶
    ───────────── 16 clear to strip or stage ─────────────
    ▧    ▧    ▧    ▧    ▧    ▧    ▧    ▧    ▧    ▧
```

- `#zoom-hud` contains `#viewer-zoom-controls`. Height 36, 4 vertical and 8 horizontal padding, 4 gaps, radius 18. Previous/next 28 each, zoom 112, separator slot 12, Fit 36, 100% 52, Fullscreen 28. Total 336 including six gaps. Zoom 1–6400%, integer steps. Keep names `#viewer-previous`, `#viewer-next`, `#viewer-fit`, `#viewer-actual`, `#viewer-fullscreen`. Cap at stage width − 16. At shortage reduce preset labels to symbols then use existing scrollable control row. Retain physical pixel mapping, focus reveal, Viewer/fullscreen 1500 ms idle hide with hover/focus/popover/gesture hold, persistent Edit HUD and fullscreen exit.
- `#image-stage` reserves **S = 72 when visible, 0 otherwise**, once via canvas overlay bottom margin. HUD bottom is S + 16 above stage bottom. Keep status outside. Protect Crop and other direct geometry handles by reserving a fixed clear zone **inside** the reduced stage while those tools are active. Allocate the interactive canvas and its matching instrument, wipe and hit-test layers above the HUD by 12, leaving 12 + measured HUD height + 16 = 64 at normal size. HUD is a sibling over the full reduced stage. Fit, pan and inverse coordinate conversion all use actual interactive bounds. Never add S twice. Keep this zone stable through dragging and fades, release on tool exit. Even bottom-centre handles at full frame must clear the HUD.
- Session request starts ON. `win.filmstrip`, F9, menu and toolbar share requested state. Show only for Viewer or Editing with canvas, outside fullscreen, published sorted/filtered image set containing the active source and at least two images. Preserve request on ineligible routes, toggling modes and return from fullscreen. Explain “Needs two photos in this folder”. No blank shelf during indexing, Welcome, Browse or Compare. Preserve lazy model mount, invalidation and active reveal.
- Filmstrip = 1 top line + 7 inset + 56 frame + 8 scrollbar gutter. Keep `#browser-filmstrip`, 80 × 56 frames, 72 × 48 contain-fit photos, radius 4 image / 6 frame, 6 gaps and 8 ends. Centre short runs. Hover lifts image 1 inside frame without reallocation. Active has 2 rule with surrounding stage keyline and 12 × 2 bottom tick, separate from Browse selection and keyboard ring. Left/Right focuses, Enter/Space or click opens once. Announce filename and position. Current is a no-op. Keep old border during `#film-pending`, move it on accepted replacement in Viewer. Preserve unsaved-work review, previous mode and focus on cancellation/failure, with notice on failure. Missing thumbnails use a local image glyph.

## 7 · Welcome and Browser

**Welcome** — Keep the AdwStatusPage scrollable and optically centre the content stack with 16 outer breathing room. Replace the hollow double box in `#welcome-registration-mat` with a 192 × 96 stage drawing. Centre a 112 × 72 dock-colour print, a 96 × 56 inset window with four adjacent neutral tonal bands from stage to card, four 8 corner marks in edge and one small rule registration mark. No animation or fake thumbnails. In High Contrast use an outlined print and hatch densities. Decorative, excluded from focus. Place emblem above “Open a photo…” and one quiet instruction, then 16 gap to 36 primary Open Photo… and 8 to the 32 secondary Browse Pictures / Open Folder… / New Canvas row. Wrap by measured minimum. Retain opening/error titles, retry and progress.

Use a centred 464 maximum group 12 below. “Recent Locations” at 12 semibold, gap 4, one radius-10 card with inset line. `#welcome-recents` keeps all eight stored folders, natural height capped at five 36 rows or 180, vertical scroll only. Each row has 8 insets, 16 folder icon, 8 gaps, semibold leaf capped at 48% with middle ellipsis, quiet parent end-ellipsized and sibling 32 `#recent-remove`. Root path once. `#recent-open` fills remaining space. Hover washes row, remove gains a local danger glyph on hover or focus. Full path in tooltip and accessible name. Arrows move down/up in same column, Tab separates actions. Remove affects only recents and restores next/previous focus or primary button. On unavailable path keep remove reachable. Report persistence failure even at zero. Hide entire empty group. At large type show fewer rows, each still one line.

**Browser navigation** — Use one chrome band of 40-high rows. At ≥1280 when measured space allows, order Back / Forward / Up / Refresh, flexible `#browser-breadcrumbs`, `#browser-view-modes` Grid / List / Details, `#browser-sort-menu` Sort By, `#browser-search`, then right-aligned `#browser-selection-actions`. Use 12 outer inset and 8 group gaps. Keep crumbs flat, 12 separators, current folder in selected 28 capsule. Collapse middle ancestors into an accessible overflow retaining the current folder and full path tooltip. Ctrl+L switches to `#browser-location`, Enter navigates, Escape restores, error below.

At 900–1279 or when natural minima fail use navigation and breadcrumbs on row one, view/sort, Search and actions on row two. Reserve the action group's width before selection to avoid bouncing. Move the existing group from the bottom into this end slot. Show count, Open Selected and Compare only with selection, preserving primary-open and 2–4 eligible comparison checks. Put P in tooltip. Return focus to files on deselection. Search grows from 168 to 300 on focus or active text, compact 112 to 200. Cap to available space, shrink ancestors first, compact view buttons to icons then shorten Open Selected to Open. Avoid width oscillation on focus. Below 900 wrap Search or actions to the next row, below 600 stack navigation and path. Keep sort key, direction and filter state.

**Sidebar** — Preserve 248 default through 1024, 280 through 1599, 320 above, existing first-entry collapse through 1024 and manual splitter. Match Places and Folders with identical 32 flat rows, 8 inset, 16 glyph, 8 gap, radius 6 only on interaction, 16 per tree depth and one 2 leading current rule. Remove native button relief on `#browser-places`, avoid painting both row and child in `#browser-folder-tree`. Use the same 32 disclosure headers for all three groups.

Keep Places independently scrollable. In `#browser-tree-preview` keep Folders header outside tree scroll. Reserve at least one whole 32 row plus 8 bottom padding **inside scroll content** and separate 6 divider hit region. Draw one top hairline for Preview. On focus, folder publication, expand or splitter resize, after allocation reveal the current/focused row fully including its focus ring with 4 clearance using its measured bounds and clamped adjustment. Allow deliberate scrolling away. Account for any horizontal scrollbar. Short windows cap Places first, then shrink preview content into its own scroller. Preserve saved split when collapsed.

**Preview** — `#browser-preview-panel` gets 12 inset. Use a single radius-6 stage frame with a stack of contain-fit `#browser-selected-preview` or centred 24 image symbol, 8 gap and “Select a file to preview”. Hide empty filename/facts space. For one supported file show cached image immediately, then matching decoded pixels, filename and wrapped facts below. Keep activation on eligible preview. For multiple selection show count inside frame, unsupported or failed show reason, clear stale pixels synchronously. Preserve selectable metadata.

**File area** — Keep virtualized `#browser-grid` and `#browser-rows`, existing thumbnail sizes and zoom. Use 12 outer inset, 4 tile padding, radius 6 photos, quiet single-line filename, 36 List/Details rows with aligned 32 Details header and tabular size/date. Selection uses tonal fill and leading marker, keyboard ring independent. Keep rubber band, multiple selection, sorting and keyboard navigation. Loading uses existing progress with stable placeholders. Distinguish empty folder, filtered-out results with clear-search path, decode warning and inaccessible folder with retry. Preserve asynchronous indexing, visible-item scheduling and cache keys. No per-frame model rebuild, additional decode or eager editor construction for a visual change.

## 8 · Comparison, information and system surfaces

- **Compare** retains two equal columns for a pair, first pane spanning two rows with two stacked peers for three, 2 × 2 for four, active pane alone in fullscreen. Keep 12 gutters on stage, a single 1 edge per pane, 32 dock headers with 8 insets, numbered target, flexible middle-ellipsized name and quiet facts. Active has rule frame and filled number, hover edge, focus inset ring. Preserve pane-specific loading, replacement, error and stale-frame protection. `#comparison-topbar` and `#comparison-settings` use §6. Keep Link views initially on, Ctrl override, centre alignment and independent zoom. Only for a pair show mutually exclusive R→L and L→R with full accessible direction, `#comparison-overlay-opacity` 96 lane and fixed percentage readout. Preserve 0–100% view-only blending and no alignment claim. Centre `#comparison-zoom-bar` below grid with slot buttons 1–4 as applicable, same stepper and presets. On narrow widths put slots on their own centred row. Restore active pane, selection and Browser scroll on return.
- **Editing wipe** keeps Opening / Current chips, `#comparison-wipe-grip`, visible keyboard ring, orientation popover, drag, arrows, reset and cancel. Keep 1 light and 1 dark adjacent strokes on imagery. Place chips inside the actual canvas allocation clear of the grip and HUD. Keep the update indicator while committed pixels are pending.
- **Histogram/EXIF** use passive `#image-info-overlay` in each available image region, top right 8 inset, width min(232, available − 16), 8 gap and padding, 4 compact, radius 10, §6 glass. Keep 13 semibold title and 12 tabular facts. Plot on opaque Dark stage using existing four labelled, differently dashed traces, 70 high then 48. Keep actual preview/current-edit source, clipping counts, unavailable metadata, updating and no-visible-pixels states. High Contrast uses binary traces with contrasting backing. Preserve compact key variants, progressive row reduction then summary, finally suppress with “Enlarge canvas for readouts”. Exclude HUD and grip bounds from usable area. Keep toggle state and restore on resize. No pointer interception.
- **Status** — `#status-bar` 28, 12 sides, 8 gaps, 1 top line. Leading `#document-status` prioritizes failure, open/save, geometry pending, updating and unsaved state ahead of dimensions and zoom. Ellipsize lower-priority detail with full tooltip. Keep `#pointer-coordinates` trailing and measured for “RGB 255, 255, 255” in Viewer, document x/y in Edit. Only show a real available sample under the pointer. Clear on leave or route change. Avoid live announcements per pixel. Keep `#photo-opening-progress` 3 high and `#notice-bar` dismissible, wrapping actionable errors. Preserve the non-targetable `#viewer-provisional-canvas`, ticket matching and original page/focus recovery on failed open.
- **Dialogs** — Inherit theme roles into transient roots including MessageDialog content. Use window surface, 16 body inset, 12 group gaps, 8 field gaps, 28 fields, 32 actions in a pinned footer with single line and 12 padding. Form labels above when measured pairs fail. Vertical scrolling, initial focus first useful field, Tab confined, Enter follows focused control then safe default, Escape cancels innermost change, restore opener. Use Cancel as safe default on replacement and redo review. Keep platform file pickers native.
- **Export photograph** retains 640 × 600 starting size, 120 × 80 editor preview, capture identity, stale warning and Refresh preview. Follow with folder/name, policy and replace confirmation, format, relevant depth/quality, alpha/matte confirmation, summary, validation and details. Hide whole irrelevant rows. Keep validation near field and submit sensitivity tied to existing checks. Gate duplicate submit, retain receipt and recovery on errors. **New Canvas** pairs Width and Height, 1–131072 px with existing 1920 × 1080 defaults. Validate both before Create. Cancel discards.
- **Preferences** retains 720 × 560, Appearance / Shortcuts / Recovery sidebar at ≥680, synchronized `#preferences-category` below, live `#preferences-theme` changes. Use the flat sidebar and row hierarchy for Shortcuts filter and bindings, history snapshots, presets, batch inputs, recovery and action menus. Show assigned keys, conflicts and session lifetime. Retain existing validation, overwrite review, progress, availability and cancellation. Stack long values beneath their names. Selection modification keeps explicit Preview / Apply / Cancel.

## 9 · Implementation slices and proof

Paths below are under `crates/visualysium-desktop/`. Keep Rust, CSS and associated assertions in the same developer slice. This document authorizes no implementation change in T154.

| Slice | Files and responsibility |
|---|---|
| 1 · Numeric inputs and Inspector | `src/app.rs` role values, `resources/style.css` tokens, stepper, all scale normalization, sections and History. Introduce shared control in `src/workspace/stepper.rs` and register in `src/workspace.rs`, migrate focus, finishing, validity and row sizing there. Under `src/workspace/` migrate `inspector.rs`, `photo.rs`, `tools.rs`, `instruments.rs`, `selection.rs`, `dialogs.rs`, `export.rs`, `input.rs`, `floating.rs`, `comparison.rs` together, including both zoom controls, candidate sync and all searches. `workflows.rs` owns timeline. Keep `src/editor.rs` model labels, defaults and precision inputs intact. |
| 2 · Whole shell and surfaces | `src/workspace.rs` header, action bar, rail, margins, Welcome, History footer and status. Under `src/workspace/` use `floating.rs` for modes, reveal and HUD, `controller.rs` for existing route and eligibility checks, `input.rs` for focus and sampling, `instruments.rs` for wipe and safe bounds, `browser.rs` for Browser, recents and strip, `comparison.rs` for panes and toolbar, `info_overlay.rs` for readouts. Verify `canvas.rs` provisional alignment. Finish `preferences.rs`, `shortcuts.rs`, `workflows.rs`, `dialogs.rs`, `export.rs` and `resources/style.css` together. Remove obsolete selectors, including late active underlines and per-HUD spin rules. |

**Developer checks before design QA**

1. In `tests/editor_tools_smoke.rs`, `canvas_instruments_smoke.rs`, `selection_smoke.rs`, `workflow_smoke.rs`, `workspace_smoke.rs`, `browser_smoke.rs`, `workspace_layout.rs` replace spin casts and native-child counts with scoped §3 lookup and true event assertions. In `export_smoke.rs` add quality edit and visibility coverage. Assert one pair, numerical run centred within 1 logical px, equal end widths and no trailing unit. Cover limits, signed fractions, tiny values, held repeats, focused and unfocused scroll, paste, blur after Enter, cancellation and reset at defaults.
2. Verify zero changes/undo entries/render submissions during motion, cancellation and no-op, exactly one of each after changed release, including linked resize, horizon, perspective, grouped reset and knot X+Y. Check both branch answers and stale targets. Exercise all 12 curve combinations, limits, focus restoration and inline-only route. Capture GTK diagnostics from startup through hover, drag, disclosure, theme switch and shutdown. Fail on any parser, slider sizing or allocation warning.
3. In layout, workspace, canvas and Browser smoke tests migrate toolbar CheckButton expectations to ToggleButton, retain form checkboxes and Guides menu. Change rail expectation 56 → 52, assert mode slot routing, no underline, direct shared toggles and no clipped action. Update Browser selection position and label assertions to measure end alignment of the new group and action bindings. Verify F9/menu/button, single/many, hidden model, filtered republish, failed replacement, fullscreen, 72 reclaim, HUD gap and disjoint handle hit boxes.
4. Capture 899/900/920 × 720, 1200/1280 × 800, 1440 × 900 and 1920 × 1080. Cross breakpoints both ways, drag splitter to each limit, open every disclosure, test long names, 100/200% text, RTL, display scales 1 and 2, all five appearances including both System and contrast polarities. At ≥900 require disjoint stage/dock and every mapped control within the horizontal viewport, adjustment upper ≤ page size allowing rounding of 1 px. Check the first eight Light rows at 900 × 720 under §4 assumptions. Verify entire focused folder above divider, preview empty, 0/1/5/8 recents, 2/3/4 panes, status RGB and dialogs at narrow widths.
5. Keyboard-only F6 / Shift+F6 through visible regions, Tab through controls, activation, Escape precedence and restored focus. Verify range roles, label relations, hidden Reset absence, menu expanded and toggle pressed states with assistive technology. Repeat with reduced motion. Compare Browse and Viewer first preview, navigation and scrolling with baseline on identical files and cache state. Investigate additional thumbnail/decode/render work. Use existing loading and presentation probes. Record post-build findings by screen, component, state, expected versus observed, severity and capture. Product acceptance remains with review.
