# Visualysium

A native GTK4 photo editor using a float, linear Rec.2020 document engine.

From a local desktop session, run:

```sh
./scripts/run-local.sh
./scripts/run-local.sh "/path/to/photograph.exr"
./scripts/run-local.sh "/path/to/photographs/"
```

The script builds the real dev `visualysium` executable with one low-priority
Cargo job, then forwards each file or folder argument unchanged. It uses the existing
`/tmp/visualysium-cargo-cache`, `/tmp/visualysium-cargo-target` and native SDK when
present. Otherwise it uses normal Cargo locations and system libraries. Rust
1.96, the locked cached dependencies, GTK 4.14+, libadwaita 1.5+, and the
workspace's native imaging development libraries (including libjpeg-turbo
2.1.5) must already be available.
The script works offline; it does not install packages, run tests, start a
display server or configure a host session.
The dev profile optimizes Core, Formats (including its native bridges), Desktop,
and `sha2` at level 2. The hashing override reduces measured editable image
loading and first-render cost; see `results/T039-hash-loading.md` for evidence.
Other dependencies keep their existing build settings. Launch
the script directly as shown above: do not wrap it in `taskset -c 0` or
`nice -n 15`. Only its Cargo build runs at low priority; the app inherits the
normal calling session's scheduling and CPU affinity.

Use **Open** (`Ctrl+O`) for native `.vlys` projects, JPEG/JPG (8-bit gray/RGB,
baseline or progressive), PNG (8/16-bit gray/RGB, palette and transparency),
common single-page 8/16-bit gray/RGB TIFF, OpenEXR, RAW and HEIF imports.
The same float import backend handles command-line files and local drops;
file contents select the decoder. Embedded ICC profiles are honored. Untagged
conventional RGB is assumed to be sRGB with a retained warning.
Unsupported colour declarations require explicit library assignment or prior
conversion; CMYK, tiled/planar/float TIFF and additional format cells remain
pending. Native codec, profile and input
configuration restrictions are reported by the importer. RAW detection is limited
to inputs recognized by the current Formats importer; it is not a claim of every
camera format. Original sources, provenance and import warnings
are retained. Unknown native semantics may offer an explicitly read-only
convenience preview.

Use **Open Folder** (`Ctrl+Shift+O`) or drop a local folder to enter **Browser**.
Browser starts in Pictures when available. The **Places / Folders** sidebar
provides shortcuts and a folder tree that loads one directory at a time.
Use the Explorer-style breadcrumbs or **Back / Forward** (`Alt+Left` /
`Alt+Right` in Browser) to navigate. `Ctrl+L` edits the location; Enter navigates
and `Esc` restores the last confirmed location and its filename filter.
Search by filename and click **Sort By** to sort by name, size, type or modified
time. `Ctrl+Scroll` zooms through **Grid → List → Details** as you scroll out.
Use arrows, Home/End, Shift and Ctrl to select files. Double-click, Enter or
**Open Selected** opens an image through the same importer as Open. **Previous /
Next image in folder** follows the sorted, filtered file list in Viewer. The
menu also toggles the filmstrip, initially visible in wide windows and
collapsed in narrow windows.

Select exactly two files and choose **Compare Selected** for labelled A/B panes.
Each pane has **Change…**, Fit, 100%, zoom and retry/cancel controls; wheel zooms,
drag or arrows pan, and Home fits. View shortcuts such as `Ctrl+0` and `Ctrl+1`
apply to the focused comparison pane. Views fit independently for different
dimensions. Wipe and Hold A are available for equal canvas dimensions with a
common origin and view; no registration or pixel alignment is implied.
Comparison pins the current snapshot when it matches a chosen file, or imports
the chosen files in the background. Moving between Browser, the image and the
menu's **Comparison workspace** retains the active image and comparison choices.
Comparison and folder navigation do not add document history.

Browser shows real filesystem facts and available dimensions/profile information.
JPEG/PNG/common TIFF thumbnails use a read-only Formats preview helper
(40 MP / 128 MB input limits), without creating editable documents or retaining
source blobs. It honors ICC/orientation/alpha and produces bounded linear
working-colour pixels; JPEG uses native reduced decoding, while PNG/TIFF still
traverse the source. Native projects use their convenience preview.
A single bounded worker serves visible preview requests, with selected
tiles first and a cache capped at 128 previews (at most 32 MiB of pixels).
Opening cancels background previews and gives the first authoritative render
precedence. Same-folder refresh retains previews whose path, size and mtime
remain unchanged. Preview pixels are display conveniences; opening still uses
the authoritative importer and retains original sources and warnings.
RAW/HEIF/OpenEXR and other codecs without this thumbnail route show a reason and
remain available through Editor's importer. No folder-wide image decode occurs.
Camera/capture metadata and capture-time sorting are unavailable until their
metadata route exists. Recent locations are actual successful opens in the current
window's session, with Open, Remove and Clear controls.

The Formats library exports JPEG with explicit lossy quality and a linear
Rec.2020 alpha matte, and PNG/TIFF with selected 8/16-bit depth and straight
alpha. SDR output clips signed/HDR values and embeds the selected output ICC.
Common file export requires StripAll: descriptive metadata, including location
payloads, is removed while required output ICC is retained. RemoveLocation
camera-field retention and Keep remain unavailable. See `results/T023-common-formats.md` for the exact format cells
and `results/T023-common-formats-att002.md` for the corrected untagged-RGB policy
and current development-check limitations.

Viewer and Edit share one active image. Use the header's **Edit Image** /
**View Image** toggle to switch in place; `Esc` returns from Viewer to Browser.
Replacing an image with unsaved work asks whether to **Save**, **Discard**, or
**Cancel**. A failed open or cancelled Save As keeps the current image. The live
RGB/Luma **Histogram** follows the current rendered output, and the
**Properties** grid shows image information.

Edit provides fit/actual/percentage zoom, pan, an opening-reference comparison,
ordered adjustments and layers, undo/redo, and complete native project saving.
**Save** (`Ctrl+S`) retains authoritative float sources and history. Numeric
entries expose the full Core ranges; Enter commits and Escape restores.
`Ctrl+K` searches the fixed action inventory and `F1` describes keyboard
controls and unavailable features.

The scrollable tool rail and active-tool dropdown expose Move (`V`), photography,
curves, crop (`C`), rotate/flip/straighten, resize/transform, layers/masks, marquee
(`M`), freehand (`L`), contiguous selection (`W`), brush (`B`), eraser (`E`), gradient
(`G`), clone (`S`), heal (`H`), sampler (`I`) and text. Native text and numeric input
keeps its normal editing shortcuts. Tool, Photo and Layers tabs contain the controls.
Photo exposes the Tone/Colour/Detail operations, Levels channels and all twelve
curve channels with stored nodes, numeric point editing, Add/Remove and Reset.
The curve plot shows stored nodes; the Core curve trace and input histogram remain
unavailable. Numeric crop, rotate/flip/straighten, stack reorder/duplicate, isolated
group/adjustment creation and clipping use typed Core commands.

Curves can float over the canvas at 520×344 (wide) or 420×304 (narrow), collapse,
dock, and move within the drawable center. **Move** supports arrows, Shift arrows,
Enter and Escape; **Reset** restores the bottom-right anchor. The same curve nodes
and numeric transactions serve both placements. Crop handles and straighten lines
share their numeric Apply actions. Selection tools prepare authoritative Core masks
on the existing worker: rectangle/ellipse drags support Shift aspect and Alt center;
freehand closes on release; polygon clicks close with double-click or Enter and
Backspace removes a point. Numeric geometry uses the same document coordinates.
Replace/Add/Subtract/Intersect persist per tool. Contiguous sampling offers **Current
layer (isolated)** and the visible **Merged** composite; isolated sampling excludes
external clipping/backdrop and ancestor participation and rejects Adjustment layers.
Feather, Grow, Shrink, Invert, Select All and Deselect have native Preview/Apply/Cancel;
preview retains document/history, and Apply creates one undo entry. Ctrl+A selects
all in Editor, Ctrl+Shift+A deselects, Ctrl+I inverts and Ctrl+Enter applies a preview.
Browser and native editable fields retain their own Ctrl+A. Escape cancels preparation.
Committed/prepared coverage displays as marching ants, a reduced-motion static
contour, or 35% accent coverage with a legend. Empty coverage differs from no
selection; selection-aware Copy and paint remain unavailable. Captured freehand
paths allow up to 65,536 points, with numeric editing in pages of 128.
Transform corners, brush footprints, gradient endpoints, clone/heal source markers
and sampler coordinate markers remain local drafts; they do not produce pixels
or sampled colours.

Move's Tool panel exposes session rulers and guide Add/Edit/Remove, and numeric
region zoom. Ctrl-drag zooms to an intersecting region; Escape or focus loss cancels
an active gesture. Document coordinates use the existing physical/logical view
mapping. Guides are session-only because the native document has no guide fields.
Opening/current wipe has vertical/horizontal orientation, an exact percentage and
a focusable diamond grip with arrows, Shift arrows, Home/End and double-click reset.
Named/history reference preview and scope/clipping/proof-gamut data remain explicitly
unconnected. The header also exposes the existing Export dialog.

The action menu and `Ctrl+K` also open History / Named Snapshots, Presets, Batch,
Export (`Ctrl+E`), Preferences (`Ctrl+,`), Shortcuts, Recovery and About.
History reads committed entries and supports native snapshot creation, restoration
and deletion. Replacing a redo branch requires confirmation. Batch inputs can be
added, removed and cleared locally, with destination/name review; they are not
queued jobs. Export captures a document revision, exposes destination, codec,
dimensions, colour/HDR, alpha, privacy and OpenRaster review controls, and labels
its real editor reference pixels separately from the unavailable output proof.
JPEG, PNG and integer TIFF now submit full-resolution committed snapshots through
the existing worker. Choose Original dimensions, Format default compression,
embedded sRGB, Black point compensation off, Proof None, SDR mapping / Clip /
0 EV, and StripAll with Preserve creator off. JPEG requires 4:4:4 and explicit
matte confirmation; PNG/TIFF offer 8/16-bit RGB for opaque sources or RGBA.
Other selected combinations show a reason and keep Export unavailable.
Ask / Fail never overwrites; Unique Name returns the actual chosen destination;
Replace confirms a captured fingerprint and refuses a changed target.
Receipts report the path, bytes, codec and captured state independently of the
source tab, without changing history, dirty state or the native save baseline.
Cancel and dialog/quit handling wait for a known publication outcome; an uncertain
directory sync retains the published receipt. Quit during export asks the user to
review that outcome and close again. Output proof, resize, custom ICC, full
metadata preservation and the other output formats remain unavailable.

Preferences provides General, Appearance, Canvas, Processing, Colour, Import/RAW,
Shortcuts and Recovery sections. Dark, Gray, Light and System themes apply for the
session. Shortcut capture, conflict resolution, clear and reset affect the current
window's native dispatcher; text/IME editing retains priority. Other preference
controls identify unavailable service application and persistence. Recovery says
**not scanned** until discovery is connected; it does not claim there are no files.
Text drafts offer Apply / Discard / Keep Editing before switching targets or saving;
Apply stays disabled while shaping and prepared fallback commit are unavailable.

This remains an intermediate UI increment. Resize/filter, affine/perspective,
paint/retouch, sampler, text fallback, masks, LUT validation and compositor
preparation connections remain explicitly unavailable where labelled; local controls
never simulate committed edits. Remaining formats/GPU,
recovery/clipboard/presets/batch processing, durable settings
and shortcut files, and final packaging/QA remain required. Independent integration and
native runtime acceptance are separate from Developer source checks.
