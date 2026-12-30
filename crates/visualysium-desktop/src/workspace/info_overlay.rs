use crate::{canvas::DisplayFrame, worker::viewing::FileStamp};
use gtk::{gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{BufReader, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    rc::Rc,
};

pub(super) type Bins = [[u64; 256]; 4];
pub(super) const ENLARGE_READOUTS: &str = " · Enlarge canvas for readouts";

pub(super) fn histogram_bins(frame: &DisplayFrame) -> Box<Bins> {
    let mut bins = Box::new([[0; 256]; 4]);
    for pixel in frame.bgra_rows().flat_map(|row| row.chunks_exact(4)) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        let [red, green, blue] = [pixel[2], pixel[1], pixel[0]]
            .map(|value| (u32::from(value) * 255 + alpha / 2) / alpha);
        let luma = (2126 * red + 7152 * green + 722 * blue + 5000) / 10_000;
        for (channel, value) in bins.iter_mut().zip([red, green, blue, luma]) {
            channel[value as usize] += 1;
        }
    }
    bins
}

#[derive(Clone, Default, PartialEq)]
pub(super) enum Data<T> {
    #[default]
    Idle,
    Waiting,
    Ready(T),
    Empty,
    Unavailable,
}

#[derive(PartialEq)]
pub(super) struct HistogramReadout {
    bins: Box<Bins>,
    edited: bool,
}

impl HistogramReadout {
    pub(super) fn calculate(frame: &DisplayFrame, edited: bool) -> Data<Self> {
        let bins = histogram_bins(frame);
        if bins[3].iter().all(|&count| count == 0) {
            Data::Empty
        } else {
            Data::Ready(Self { bins, edited })
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct ExifFacts {
    embedded: EmbeddedFacts,
    size: Option<String>,
    size_bytes: Option<u64>,
    modified: Option<String>,
    modified_iso: Option<String>,
}

impl ExifFacts {
    pub(super) fn bits_per_pixel(&self) -> Option<u16> {
        self.embedded.bits_per_pixel
    }

    pub(super) fn short_format(&self) -> Option<&str> {
        self.embedded.short_format.as_deref()
    }

    pub(super) fn size_bytes(&self) -> Option<u64> {
        self.size_bytes
    }

    pub(super) fn footer_date(&self) -> Option<&str> {
        self.embedded
            .captured
            .as_deref()
            .or(self.modified_iso.as_deref())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct EmbeddedFacts {
    format: Option<String>,
    short_format: Option<String>,
    bits_per_pixel: Option<u16>,
    captured: Option<String>,
    camera: Option<String>,
    lens: Option<String>,
    exposure: Option<String>,
    iso_focal: Option<String>,
}

pub(super) fn format_exif_datetime(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 19 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes[4] == b':' && bytes[7] == b':' && bytes[10] == b' ' {
        return Some(format!(
            "{}-{}-{}",
            &trimmed[..4],
            &trimmed[5..7],
            &trimmed[8..19]
        ));
    }
    if bytes[4] == b'-' && bytes[7] == b'-' {
        return Some(trimmed[..19].to_string());
    }
    None
}

pub(super) fn short_format_from_path(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let label = match ext.as_str() {
        "jpg" | "jpeg" | "jpe" => "JPG",
        "tif" | "tiff" => "TIFF",
        "png" => "PNG",
        "webp" => "WEBP",
        "heic" | "heif" => "HEIF",
        "avif" => "AVIF",
        "bmp" => "BMP",
        "gif" => "GIF",
        "jxl" => "JXL",
        "svg" => "SVG",
        "exr" => "EXR",
        "vlys" => "VLYS",
        other if !other.is_empty() && other.len() <= 6 => return Some(other.to_ascii_uppercase()),
        _ => return None,
    };
    Some(label.to_string())
}

pub(super) fn format_size_compact(size: u64) -> String {
    for (unit, scale) in [("GB", 1_000_000_000u64), ("MB", 1_000_000), ("KB", 1_000)] {
        if size >= scale {
            let value = size as f64 / scale as f64;
            return if value < 10. {
                format!("{value:.2} {unit}")
            } else {
                format!("{value:.1} {unit}")
            };
        }
    }
    format!("{size} B")
}

pub(super) struct ViewerFooterInput<'a> {
    pub dimensions: [u32; 2],
    pub bits_per_pixel: Option<u16>,
    pub format: Option<&'a str>,
    pub size_bytes: Option<u64>,
    pub date: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub folder_position: Option<(usize, usize)>,
    pub zoom_percent: f64,
    pub camera_preview: bool,
    pub state: &'a str,
    pub window_width: i32,
}

pub(super) fn format_viewer_footer(input: &ViewerFooterInput<'_>) -> String {
    let [w, h] = input.dimensions;
    let mp = (f64::from(w) * f64::from(h)) / 1_000_000.0;
    let compact = input.window_width > 0 && input.window_width < 820;
    let medium = input.window_width > 0 && input.window_width < 1080;

    let mut parts: Vec<String> = Vec::with_capacity(8);
    if compact {
        parts.push(format!("{w} × {h}"));
    } else if mp >= 0.01 {
        parts.push(format!("{w} × {h} ({mp:.2} MP)"));
    } else {
        parts.push(format!("{w} × {h}"));
    }
    if let Some(bpp) = input.bits_per_pixel {
        parts.push(format!("{bpp}-bit"));
    }
    if let Some(fmt) = input.format.filter(|s| !s.is_empty()) {
        parts.push(fmt.to_string());
    }
    if !compact {
        if let Some(bytes) = input.size_bytes {
            parts.push(format_size_compact(bytes));
        }
    }
    if !medium && !compact {
        if let Some(date) = input.date.filter(|s| !s.is_empty()) {
            parts.push(date.to_string());
        }
    }
    match (
        input.filename.filter(|s| !s.is_empty()),
        input.folder_position,
    ) {
        (Some(name), Some((index, total))) if total > 0 => {
            parts.push(format!("{name} [{index} / {total}]"));
        }
        (Some(name), _) => parts.push(name.to_string()),
        (None, Some((index, total))) if total > 0 => {
            parts.push(format!("[{index} / {total}]"));
        }
        _ => {}
    }
    parts.push(format!("{:.0}%", input.zoom_percent.round()));
    if input.camera_preview {
        parts.push("Camera JPEG preview".into());
    }
    if !input.state.is_empty() {
        parts.push(input.state.to_string());
    }
    parts.join(" · ")
}

fn join(parts: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    (!text.is_empty()).then_some(text)
}

fn file_size(size: u64) -> String {
    for (unit, scale) in [("GB", 1_000_000_000), ("MB", 1_000_000), ("KB", 1_000)] {
        if size >= scale {
            let value = format!("{:.1}", size as f64 / scale as f64);
            return format!("{} {unit}", value.strip_suffix(".0").unwrap_or(&value));
        }
    }
    format!("{size} B")
}

fn read_at(reader: &mut impl Seek, offset: u64) -> Option<()> {
    reader.seek(SeekFrom::Start(offset)).ok().map(|_| ())
}

fn header<const N: usize>(reader: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn short(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    fn long(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }
}

struct Directory {
    endian: Endian,
    entries: Vec<[u8; 12]>,
}

impl Directory {
    fn read(reader: &mut (impl Read + Seek), endian: Endian, offset: u32) -> Option<Self> {
        if offset < 8 {
            return None;
        }
        read_at(reader, offset.into())?;
        let count = endian.short(header(reader)?);
        if count > 4096 {
            return None;
        }
        let entries = (0..count).map(|_| header(reader)).collect::<Option<_>>()?;
        Some(Self { endian, entries })
    }

    fn value(&self, reader: &mut (impl Read + Seek), tag: u16, kind: u16) -> Option<Vec<u8>> {
        let entry = self.entries.iter().find(|entry| {
            self.endian.short([entry[0], entry[1]]) == tag
                && self.endian.short([entry[2], entry[3]]) == kind
        })?;
        let unit = match kind {
            2 => 1,
            3 => 2,
            4 => 4,
            5 => 8,
            _ => return None,
        };
        let count = self.endian.long(entry[4..8].try_into().ok()?);
        let size = count.checked_mul(unit)? as usize;
        let field: [u8; 4] = entry[8..12].try_into().ok()?;
        match size {
            0 => None,
            1..=4 => Some(field[..size].to_vec()),
            5..=4096 => {
                let offset = self.endian.long(field);
                if offset < 8 {
                    return None;
                }
                read_at(reader, offset.into())?;
                let mut bytes = vec![0; size];
                reader.read_exact(&mut bytes).ok()?;
                Some(bytes)
            }
            _ => None,
        }
    }

    fn text(&self, reader: &mut (impl Read + Seek), tag: u16) -> Option<String> {
        let bytes = self.value(reader, tag, 2)?;
        let bytes = bytes.split(|byte| *byte == 0).next()?;
        let text = std::str::from_utf8(bytes).ok()?.trim();
        (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
    }

    fn short(&self, reader: &mut (impl Read + Seek), tag: u16) -> Option<u16> {
        Some(
            self.endian
                .short(self.value(reader, tag, 3)?.get(..2)?.try_into().ok()?),
        )
    }

    fn rational(&self, reader: &mut (impl Read + Seek), tag: u16) -> Option<(u32, u32)> {
        let value: [u8; 8] = self.value(reader, tag, 5)?.try_into().ok()?;
        let numerator = self.endian.long(value[..4].try_into().ok()?);
        let denominator = self.endian.long(value[4..].try_into().ok()?);
        (numerator > 0 && denominator > 0).then_some((numerator, denominator))
    }
}

fn decimal((numerator, denominator): (u32, u32)) -> String {
    let value = format!("{:.4}", f64::from(numerator) / f64::from(denominator));
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn shutter((numerator, denominator): (u32, u32)) -> String {
    if numerator < denominator
        && denominator.is_multiple_of(numerator)
        && denominator / numerator > 2
    {
        format!("1/{} s", denominator / numerator)
    } else if numerator < denominator && denominator > 10_000 {
        format!("{numerator}/{denominator} s")
    } else {
        format!("{} s", decimal((numerator, denominator)))
    }
}

#[derive(Default)]
struct TiffFacts {
    embedded: EmbeddedFacts,
    depth: Option<u16>,
    bits_per_pixel: Option<u16>,
    color: Option<&'static str>,
}

fn tiff_facts(reader: &mut (impl Read + Seek)) -> Option<TiffFacts> {
    let endian = match header::<4>(reader)? {
        [b'I', b'I', 42, 0] => Endian::Little,
        [b'M', b'M', 0, 42] => Endian::Big,
        _ => return None,
    };
    let offset = endian.long(header(reader)?);
    let main = Directory::read(reader, endian, offset)?;
    let make = main.text(reader, 0x010f);
    let model = main.text(reader, 0x0110);
    let camera = match (make, model) {
        (Some(make), Some(model)) if !model.starts_with(&make) => Some(format!("{make} {model}")),
        (make, model) => model.or(make),
    };
    let main_datetime = main
        .text(reader, 0x0132)
        .as_deref()
        .and_then(format_exif_datetime);
    let bps = main.value(reader, 0x0102, 3);
    let depth = bps.as_ref().and_then(|values| {
        let depth = endian.short(values.get(..2)?.try_into().ok()?);
        (depth > 0 && values.chunks_exact(2).all(|chunk| chunk == &values[..2])).then_some(depth)
    });
    let bits_per_pixel = bps.as_ref().and_then(|values| {
        let total: u16 = values
            .chunks_exact(2)
            .map(|chunk| endian.short([chunk[0], chunk[1]]))
            .try_fold(0u16, u16::checked_add)?;
        (total > 0).then_some(total)
    });
    let mut facts = TiffFacts {
        embedded: EmbeddedFacts {
            camera,
            captured: main_datetime,
            bits_per_pixel,
            ..Default::default()
        },
        depth,
        bits_per_pixel,
        color: match main.short(reader, 0x0106) {
            Some(0 | 1) => Some("Grayscale"),
            Some(2) => Some("RGB"),
            Some(3) => Some("Indexed"),
            Some(6) => Some("YCbCr"),
            _ => None,
        },
    };
    let exif = main
        .value(reader, 0x8769, 4)
        .and_then(|value| Some(endian.long(value.try_into().ok()?)))
        .filter(|exif_offset| *exif_offset != offset)
        .and_then(|exif_offset| Directory::read(reader, endian, exif_offset));
    if let Some(exif) = exif {
        if exif.short(reader, 0xa001) == Some(1) {
            facts.color = Some("sRGB");
        }
        if let Some(original) = exif
            .text(reader, 0x9003)
            .or_else(|| exif.text(reader, 0x9004))
            .as_deref()
            .and_then(format_exif_datetime)
        {
            facts.embedded.captured = Some(original);
        }
        facts.embedded.lens = exif.text(reader, 0xa434);
        facts.embedded.exposure = join([
            exif.rational(reader, 0x829a).map(shutter),
            exif.rational(reader, 0x829d)
                .map(|value| format!("f/{}", decimal(value))),
        ]);
        facts.embedded.iso_focal = join([
            exif.short(reader, 0x8827)
                .filter(|iso| (1..65_535).contains(iso))
                .map(|iso| format!("ISO {iso}")),
            exif.rational(reader, 0x920a)
                .map(|value| format!("{} mm", decimal(value))),
        ]);
    }
    Some(facts)
}

fn format_row(format: &str, depth: Option<u16>, color: Option<&str>) -> Option<String> {
    join([
        Some(format.into()),
        depth.map(|depth| format!("{depth} bit")),
        color.map(str::to_owned),
    ])
}

fn jpeg_facts(reader: impl Read) -> EmbeddedFacts {
    let mut tiff = None;
    let mut depth = None;
    let mut bpp = None;
    let mut reader = reader.take(4 * 1024 * 1024);
    while let Some([0xff]) = header(&mut reader) {
        let marker = loop {
            match header(&mut reader) {
                Some([0xff]) => continue,
                marker => break marker,
            }
        };
        let Some([marker]) = marker else { break };
        if matches!(marker, 0 | 0xd8..=0xda) {
            break;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd7) {
            continue;
        }
        let Some(size) =
            header(&mut reader).and_then(|bytes| u16::from_be_bytes(bytes).checked_sub(2))
        else {
            break;
        };
        let mut segment = reader.by_ref().take(size.into());
        match marker {
            0xe1 if tiff.is_none() && header::<6>(&mut segment) == Some(*b"Exif\0\0") => {
                let mut bytes = Vec::with_capacity(usize::from(size).saturating_sub(6));
                if segment.read_to_end(&mut bytes).is_ok() && segment.limit() == 0 {
                    tiff = tiff_facts(&mut Cursor::new(bytes));
                }
            }
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                if let Some([precision, _, _, _, _, components]) = header(&mut segment) {
                    if (1..=16).contains(&precision)
                        && components > 0
                        && segment.limit() >= u64::from(components) * 3
                    {
                        depth = Some(u16::from(precision));
                        bpp = u16::from(precision).checked_mul(u16::from(components));
                    }
                }
            }
            _ => {}
        }
        if std::io::copy(&mut segment, &mut std::io::sink()).is_err() || segment.limit() != 0 {
            break;
        }
        if tiff.is_some() && depth.is_some() {
            break;
        }
    }
    let mut facts = tiff.unwrap_or_default();
    facts.embedded.format = format_row("JPEG", depth, facts.color);
    facts.embedded.short_format = Some("JPG".into());
    facts.embedded.bits_per_pixel = bpp.or(facts.bits_per_pixel);
    facts.embedded
}

fn embedded_facts(mut reader: impl Read + Seek) -> EmbeddedFacts {
    let Some(magic) = header::<4>(&mut reader) else {
        return EmbeddedFacts::default();
    };
    match magic {
        [0xff, 0xd8, 0xff, _] if read_at(&mut reader, 2).is_some() => return jpeg_facts(reader),
        [b'I', b'I', 42, 0] | [b'M', b'M', 0, 42] if read_at(&mut reader, 0).is_some() => {
            let mut facts = tiff_facts(&mut reader).unwrap_or_default();
            facts.embedded.format = format_row("TIFF", facts.depth, facts.color);
            facts.embedded.short_format = Some("TIFF".into());
            return facts.embedded;
        }
        [137, b'P', b'N', b'G'] if header::<4>(&mut reader) == Some(*b"\r\n\x1a\n") => {
            let info = header::<25>(&mut reader).filter(|bytes| bytes[..8] == *b"\0\0\0\rIHDR");
            let (depth, color, bpp) = info.map_or((None, None, None), |bytes| {
                let (color, channels): (Option<&'static str>, u16) = match (bytes[17], bytes[16]) {
                    (0, 1 | 2 | 4 | 8 | 16) => (Some("Grayscale"), 1),
                    (2, 8 | 16) => (Some("RGB"), 3),
                    (3, 1 | 2 | 4 | 8) => (Some("Indexed"), 1),
                    (4, 8 | 16) => (Some("Grayscale + alpha"), 2),
                    (6, 8 | 16) => (Some("RGBA"), 4),
                    _ => (None, 0),
                };
                let d = color.map(|_| u16::from(bytes[16]));
                let total = d
                    .and_then(|bits| bits.checked_mul(channels))
                    .filter(|&v| v > 0);
                (d, color, total)
            });
            return EmbeddedFacts {
                format: format_row("PNG", depth, color),
                short_format: Some("PNG".into()),
                bits_per_pixel: bpp,
                ..Default::default()
            };
        }
        _ => {}
    }
    EmbeddedFacts::default()
}

fn modified_unix_secs(meta: &std::fs::Metadata) -> Option<i64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.mtime())
    }
    #[cfg(not(unix))]
    {
        let time = meta.modified().ok()?;
        match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok(),
            Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
        }
    }
}

impl ExifFacts {
    pub(super) async fn read(path: PathBuf, expected: FileStamp) -> Data<Self> {
        gio::spawn_blocking(move || Self::read_from(&path, expected))
            .await
            .ok()
            .flatten()
            .map_or(Data::Unavailable, Data::Ready)
    }

    fn read_from(path: &Path, expected: FileStamp) -> Option<Self> {
        if FileStamp::read(path) != Some(expected) {
            return None;
        }
        let file = File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        let (size, modified) = (metadata.len(), modified_unix_secs(&metadata)?);
        if !metadata.is_file() || FileStamp::from(metadata) != expected {
            return None;
        }
        let mut embedded = embedded_facts(BufReader::new(&file));
        if embedded.short_format.is_none()
            || (embedded.short_format.as_deref() == Some("TIFF")
                && short_format_from_path(path).as_deref() != Some("TIFF"))
        {
            embedded.short_format = short_format_from_path(path).or(embedded.short_format);
        }
        if FileStamp::from(file.metadata().ok()?) != expected
            || FileStamp::read(path) != Some(expected)
        {
            return None;
        }
        let dt = glib::DateTime::from_unix_local(modified).ok();
        Some(Self {
            embedded,
            size: Some(file_size(size)),
            size_bytes: Some(size),
            modified: dt
                .as_ref()
                .and_then(|date| date.format("%x %X").ok())
                .map(|date| date.to_string()),
            modified_iso: dt
                .as_ref()
                .and_then(|date| date.format("%Y-%m-%d %H:%M:%S").ok())
                .map(|date| date.to_string()),
        })
    }
}

pub(super) struct InfoModel<'a> {
    pub source: u64,
    pub histogram: &'a Data<Rc<HistogramReadout>>,
    pub exif: &'a Data<ExifFacts>,
    pub dimensions: Option<[u32; 2]>,
}

pub(super) struct InfoOverlay {
    host: glib::WeakRef<gtk::Overlay>,
    root: gtk::Box,
    content: gtk::Box,
    histogram: gtk::Box,
    exif: gtk::Box,
    plot: gtk::DrawingArea,
    legend: gtk::DrawingArea,
    summary: gtk::Label,
    exif_grid: gtk::Grid,
    exif_status: gtk::Label,
    facts: [(gtk::Label, gtk::Label); EXIF_ROWS.len()],
    presentation: RefCell<Presentation>,
    plotted: Rc<RefCell<Data<Rc<HistogramReadout>>>>,
    allocation: Cell<Option<(i32, i32, u32, gtk::TextDirection)>>,
    suppressed: Cell<bool>,
}

#[derive(Default)]
struct Presentation {
    source: u64,
    exif: Data<ExifFacts>,
    dimensions: Option<[u32; 2]>,
    checks: (bool, bool),
}

fn passive(widget: &impl IsA<gtk::Widget>) {
    widget.set_can_target(false);
    widget.set_focusable(false);
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_halign(gtk::Align::Fill);
    label.set_xalign(0.);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    passive(&label);
    label
}

const EXIF_ROWS: [(&str, &str); 8] = [
    ("Dimensions", "Size (px)"),
    ("Format", "Format"),
    ("Camera", "Camera"),
    ("Lens", "Lens"),
    ("Exposure", "Exp."),
    ("ISO / Focal", "ISO / mm"),
    ("File size", "Bytes"),
    ("Modified", "Modified"),
];

fn card(name: &str, title: &str) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .accessible_role(gtk::AccessibleRole::Group)
        .build();
    card.set_widget_name(name);
    card.add_css_class("info-card");
    card.update_property(&[gtk::accessible::Property::Label(title)]);
    let title = label(title);
    title.add_css_class("info-title");
    card.append(&title);
    passive(&card);
    card
}

type Trace = ((f64, f64, f64), &'static [f64]);
const TRACES: [Trace; 4] = [
    ((1., 0.47, 0.52), &[]),
    ((0.47, 0.90, 0.62), &[7., 3.]),
    ((0.47, 0.73, 1.), &[1., 3.]),
    ((0.97, 0.98, 0.99), &[5., 2., 1., 2.]),
];

fn contrast(widget: &gtk::DrawingArea) -> bool {
    let mut ancestor = widget.parent();
    while let Some(parent) = ancestor {
        if parent.has_css_class("high-contrast") || parent.has_css_class("legacy-high-contrast") {
            return true;
        }
        ancestor = parent.parent();
    }
    false
}

fn ink(widget: &gtk::DrawingArea) -> (f64, f64, f64) {
    let color = widget.color();
    (
        color.red().into(),
        color.green().into(),
        color.blue().into(),
    )
}

impl InfoOverlay {
    pub(super) fn mount(host: &gtk::Overlay) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_widget_name("image-info-overlay");
        root.set_direction(gtk::TextDirection::Ltr);
        root.set_halign(gtk::Align::End);
        root.set_valign(gtk::Align::Start);
        root.set_margin_end(8);
        root.set_margin_top(8);
        root.set_visible(false);
        passive(&root);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        passive(&content);
        root.append(&content);
        let histogram = card("info-histogram-card", "Histogram");
        let plot = gtk::DrawingArea::new();
        plot.set_widget_name("info-histogram-plot");
        plot.add_css_class("info-histogram");
        passive(&plot);
        let plotted = Rc::new(RefCell::new(Data::<Rc<HistogramReadout>>::Idle));
        let draw_data = plotted.clone();
        plot.set_draw_func(move |widget, cairo, width, height| {
            let model = draw_data.borrow();
            let Data::Ready(readout) = &*model else {
                return;
            };
            let peak = readout
                .bins
                .iter()
                .flatten()
                .copied()
                .max()
                .unwrap_or(1)
                .max(1) as f64;
            let (width, height) = (f64::from(width), f64::from(height));
            let hc = contrast(widget);
            let (red, green, blue) = if hc { ink(widget) } else { (0.47, 0.52, 0.58) };
            cairo.set_source_rgb(red, green, blue);
            cairo.set_line_width(1.);
            for quarter in 1..4 {
                let x = width * f64::from(quarter) / 4.;
                cairo.move_to(x, 0.);
                cairo.line_to(x, height);
            }
            let _ = cairo.stroke();
            for (channel, (color, dash)) in readout.bins.iter().zip(TRACES) {
                let (red, green, blue) = if hc { ink(widget) } else { color };
                for (level, count) in channel.iter().enumerate() {
                    let x = 1. + level as f64 / 255. * (width - 2.);
                    let y = height - 1. - *count as f64 / peak * (height - 2.);
                    if level == 0 {
                        cairo.move_to(x, y);
                    } else {
                        cairo.line_to(x, y);
                    }
                }
                if hc {
                    cairo.set_source_rgb(1. - red, 1. - green, 1. - blue);
                    cairo.set_line_width(3.5);
                    cairo.set_dash(&[], 0.);
                    let _ = cairo.stroke_preserve();
                }
                cairo.set_source_rgb(red, green, blue);
                cairo.set_line_width(1.5);
                cairo.set_dash(dash, 0.);
                let _ = cairo.stroke();
            }
        });
        let legend = gtk::DrawingArea::new();
        legend.set_content_height(18);
        legend.update_property(&[gtk::accessible::Property::Label(
            "Red, green, blue, luminance",
        )]);
        legend.set_draw_func(|widget, cairo, width, height| {
            let cell = f64::from(width) / 4.;
            for (index, (name, (color, dash))) in
                ["R", "G", "B", "Luma"].into_iter().zip(TRACES).enumerate()
            {
                let layout = widget.create_pango_layout(Some(name));
                let (text_width, text_height) = layout.pixel_size();
                let x = index as f64 * cell;
                if cell <= f64::from(text_width) + 4. {
                    continue;
                }
                let (red, green, blue) = if contrast(widget) { ink(widget) } else { color };
                cairo.set_source_rgb(red, green, blue);
                cairo.set_font_size(f64::from(text_height) * 0.72);
                cairo.move_to(x, f64::from(height + text_height / 2) / 2.);
                let _ = cairo.show_text(name);
                let y = f64::from(height) / 2.;
                cairo.move_to(x + f64::from(text_width) + 3., y);
                cairo.line_to(x + cell - 3., y);
                cairo.set_line_width(1.5);
                cairo.set_dash(dash, 0.);
                let _ = cairo.stroke();
            }
        });
        passive(&legend);
        let summary = label("");
        summary.set_widget_name("info-histogram-summary");
        summary.add_css_class("info-detail");
        histogram.append(&plot);
        histogram.append(&legend);
        histogram.append(&summary);

        let exif = card("info-exif-card", "EXIF");
        let exif_grid = gtk::Grid::builder()
            .row_spacing(2)
            .column_spacing(8)
            .build();
        exif_grid.set_widget_name("info-exif-grid");
        exif_grid.add_css_class("info-detail");
        passive(&exif_grid);
        let facts = EXIF_ROWS.map(|(name, _)| {
            let key = label(name);
            let value = label("");
            value.set_hexpand(true);
            value.add_css_class("numeric");
            (key, value)
        });
        for (index, (key, value)) in facts.iter().enumerate() {
            exif_grid.attach(key, 0, index as i32, 1, 1);
            exif_grid.attach(value, 1, index as i32, 1, 1);
        }
        let exif_status = label("");
        exif_status.add_css_class("info-detail");
        exif.append(&exif_grid);
        exif.append(&exif_status);
        content.append(&histogram);
        content.append(&exif);
        host.add_overlay(&root);
        host.set_measure_overlay(&root, false);
        host.set_clip_overlay(&root, true);
        Self {
            host: host.downgrade(),
            root,
            content,
            histogram,
            exif,
            plot,
            legend,
            summary,
            exif_grid,
            exif_status,
            facts,
            presentation: RefCell::default(),
            plotted,
            allocation: Cell::new(None),
            suppressed: Cell::new(false),
        }
    }

    pub(super) fn set_checks(&self, histogram: bool, exif: bool) {
        let mut model = self.presentation.borrow_mut();
        if model.checks != (histogram, exif) {
            model.checks = (histogram, exif);
            self.allocation.set(None);
        }
    }

    pub(super) fn present(&self, model: &InfoModel<'_>) {
        let mut previous = self.presentation.borrow_mut();
        if previous.source != model.source || *self.plotted.borrow() != *model.histogram {
            self.plotted.replace(model.histogram.clone());
            self.plot.queue_draw();
            self.allocation.set(None);
        }
        if previous.exif != *model.exif || previous.dimensions != model.dimensions {
            self.allocation.set(None);
        }
        previous.source = model.source;
        previous.exif = model.exif.clone();
        previous.dimensions = model.dimensions;
    }

    pub(super) fn suppressed(&self) -> bool {
        self.suppressed.get()
    }

    pub(super) fn allocate(&self, width: i32, height: i32) {
        let direction = self
            .host
            .upgrade()
            .map_or(gtk::TextDirection::Ltr, |host| host.direction());
        let allocation = (
            width,
            height,
            self.summary.pango_context().serial(),
            direction,
        );
        if self.allocation.replace(Some(allocation)) == Some(allocation) {
            return;
        }
        let model = self.presentation.borrow();
        let (histogram, exif) = model.checks;
        if !(histogram || exif) || width <= 16 || height <= 16 {
            self.root.set_visible(false);
            self.suppressed.set(histogram || exif);
            return;
        }
        let width = (width - 16).min(232);
        let height = height - 16;
        self.content.set_direction(direction);
        self.root.set_width_request(width);
        self.histogram.set_visible(histogram);
        self.exif.set_visible(exif);
        let plot = self.plotted.borrow();
        let summary = match &*plot {
            Data::Ready(readout) => format!(
                "{} · Shadows {} · Highlights {}",
                if readout.edited {
                    "Current edit"
                } else {
                    "Preview"
                },
                readout.bins[3][0],
                readout.bins[3][255]
            ),
            Data::Waiting => "Updating histogram…".into(),
            Data::Empty => "No visible pixels".into(),
            Data::Unavailable | Data::Idle => "Histogram unavailable".into(),
        };
        let plot_ready = matches!(&*plot, Data::Ready(_));
        if self.summary.text() != summary {
            self.plot
                .update_property(&[gtk::accessible::Property::Description(&format!(
                    "Whole-image RGB and luminance · {summary}"
                ))]);
        }
        let dimensions = model.dimensions.map(|[width, height]| {
            format!(
                "{width} × {height} · {:.1} MP",
                f64::from(width) * f64::from(height) / 1_000_000.
            )
        });
        let mut values = [None; EXIF_ROWS.len()];
        values[0] = dimensions.as_deref();
        if let Data::Ready(facts) = &model.exif {
            values[1..].copy_from_slice(&[
                facts.embedded.format.as_deref(),
                facts.embedded.camera.as_deref(),
                facts.embedded.lens.as_deref(),
                facts.embedded.exposure.as_deref(),
                facts.embedded.iso_focal.as_deref(),
                facts.size.as_deref(),
                facts.modified.as_deref(),
            ]);
        }
        let known = values.iter().any(Option::is_some);
        let description = EXIF_ROWS
            .iter()
            .zip(values)
            .filter_map(|((name, _), value)| value.map(|value| format!("{name}: {value}")))
            .collect::<Vec<_>>()
            .join("\n");
        self.exif
            .update_property(&[gtk::accessible::Property::Description(&description)]);
        let exif_status = match model.exif {
            Data::Waiting | Data::Idle => Some("Loading EXIF…"),
            Data::Unavailable => Some("EXIF unavailable"),
            _ => None,
        };
        let mut fits = false;
        for density in 0..=4 {
            for card in [&self.histogram, &self.exif] {
                if density > 0 {
                    card.add_css_class("info-compact");
                } else {
                    card.remove_css_class("info-compact");
                }
            }
            self.plot
                .set_content_height(if density == 0 { 70 } else { 48 });
            self.plot.set_visible(plot_ready && density < 4);
            self.legend.set_visible(plot_ready && density < 4);
            self.summary.set_text(if density == 4 && plot_ready {
                "Enlarge canvas for plot"
            } else {
                &summary
            });
            let show_row = |index: usize| {
                values[index].is_some() && (density < 2 || matches!(index, 0 | 1 | 4 | 5))
            };
            let show_grid = density < 3 && (0..values.len()).any(show_row);
            self.exif_grid.set_visible(show_grid);
            self.exif_grid
                .set_row_spacing(if density == 0 { 2 } else { 0 });
            self.exif_status
                .set_visible(exif_status.is_some() || !show_grid);
            self.exif_status.set_text(exif_status.unwrap_or(if known {
                "Enlarge canvas for facts"
            } else {
                "No EXIF or file facts"
            }));
            for (index, ((key, value), text)) in self.facts.iter().zip(values).enumerate() {
                let (full_key, short_key) = EXIF_ROWS[index];
                key.set_text(if width < 196 { short_key } else { full_key });
                let visible = show_row(index);
                key.set_visible(visible);
                value.set_visible(visible);
                value.set_text(text.unwrap_or(""));
            }
            let (minimum, _, _, _) = self.content.measure(gtk::Orientation::Vertical, width);
            let (minimum_width, _, _, _) = self.content.measure(gtk::Orientation::Horizontal, -1);
            if minimum <= height && minimum_width <= width {
                fits = true;
                break;
            }
        }
        self.root.set_visible(fits);
        self.suppressed.set(!fits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires owned private X11 display; run this case alone"]
    fn checked_readouts_report_suppression_and_recover_after_resize() {
        assert_eq!(
            std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
            Ok("1")
        );
        gtk::init().unwrap();
        let host = gtk::Overlay::new();
        let info = InfoOverlay::mount(&host);
        info.set_checks(true, true);
        info.allocate(240, 17);
        assert!(info.suppressed());
        assert!(!info.root.is_visible());
        info.allocate(17, 400);
        assert!(info.suppressed());
        assert!(!info.root.is_visible());
        info.allocate(240, 400);
        assert!(!info.suppressed());
        assert!(info.root.is_visible());
        assert!(info.histogram.is_visible() && info.exif.is_visible());
        info.set_checks(false, false);
        info.allocate(240, 17);
        assert!(!info.suppressed());
    }

    fn tagged_tiff(little: bool, shutter_denominator: u32) -> Vec<u8> {
        let short = |value: u16| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        let long = |value: u32| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        let mut bytes = if little {
            b"II".to_vec()
        } else {
            b"MM".to_vec()
        };
        bytes.extend(short(42));
        bytes.extend(long(8));
        let exif_offset = 8 + 2 + 4 * 12 + 4;
        let data_offset = exif_offset + 2 + 6 * 12 + 4;
        let mut payload = Vec::new();
        let mut append_tag = |target: &mut Vec<u8>, tag, kind, count, value: &[u8]| {
            target.extend(short(tag));
            target.extend(short(kind));
            target.extend(long(count));
            if value.len() <= 4 {
                target.extend(value);
                target.extend(std::iter::repeat_n(0, 4 - value.len()));
            } else {
                target.extend(long(data_offset + payload.len() as u32));
                payload.extend_from_slice(value);
            }
        };
        let rational = |numerator, denominator| [long(numerator), long(denominator)].concat();
        bytes.extend(short(4));
        append_tag(&mut bytes, 0x0102, 3, 1, &short(16));
        append_tag(&mut bytes, 0x010f, 2, 4, b"ABC\0");
        append_tag(&mut bytes, 0x0110, 2, 8, b"ABC One\0");
        append_tag(&mut bytes, 0x8769, 4, 1, &long(exif_offset));
        bytes.extend(long(0));
        bytes.extend(short(6));
        append_tag(&mut bytes, 0x829a, 5, 1, &rational(1, shutter_denominator));
        append_tag(&mut bytes, 0x829d, 5, 1, &rational(28, 10));
        append_tag(&mut bytes, 0x8827, 3, 1, &short(400));
        append_tag(&mut bytes, 0x920a, 5, 1, &rational(50, 1));
        append_tag(&mut bytes, 0xa001, 3, 1, &short(1));
        append_tag(&mut bytes, 0xa434, 2, 8, b"Prime X\0");
        bytes.extend(long(0));
        bytes.extend(payload);
        bytes
    }

    fn jpeg_with_exif(tiff: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        if !tiff.is_empty() {
            bytes.extend([0xff, 0xe1]);
            bytes.extend(((tiff.len() + 8) as u16).to_be_bytes());
            bytes.extend(b"Exif\0\0");
            bytes.extend(tiff);
        }
        bytes.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0, 0xff, 0xd9]);
        bytes
    }

    #[test]
    fn exif_refuses_same_path_replacement_before_the_first_read() {
        let dir =
            std::env::temp_dir().join(format!("visualysium-t124-exif-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("photo.jpg");
        let replacement = dir.join("replacement.jpg");
        std::fs::write(&path, jpeg_with_exif(&tagged_tiff(true, 125))).unwrap();
        let accepted = FileStamp::read(&path).unwrap();
        std::fs::write(&replacement, jpeg_with_exif(&tagged_tiff(true, 250))).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let stale = ExifFacts::read_from(&path, accepted);
        let current = ExifFacts::read_from(&path, FileStamp::read(&path).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(stale.is_none());
        assert!(current
            .unwrap()
            .embedded
            .exposure
            .unwrap()
            .contains("1/250"));
    }

    #[test]
    fn tagged_tiff_and_jpeg_parse_source_and_photo_facts_in_both_byte_orders() {
        for little in [false, true] {
            let tiff = tagged_tiff(little, 250);
            let jpeg = jpeg_with_exif(&tagged_tiff(little, 2));
            for (bytes, format, short_format, bpp, exposure) in [
                (tiff, "TIFF · 16 bit · sRGB", "TIFF", 16, "1/250 s · f/2.8"),
                (jpeg, "JPEG · 8 bit · sRGB", "JPG", 8, "0.5 s · f/2.8"),
            ] {
                assert_eq!(
                    embedded_facts(Cursor::new(bytes)),
                    EmbeddedFacts {
                        format: Some(format.into()),
                        short_format: Some(short_format.into()),
                        bits_per_pixel: Some(bpp),
                        camera: Some("ABC One".into()),
                        lens: Some("Prime X".into()),
                        captured: None,
                        exposure: Some(exposure.into()),
                        iso_focal: Some("ISO 400 · 50 mm".into()),
                    }
                );
            }
        }
    }

    #[test]
    fn missing_or_truncated_metadata_never_invents_tags() {
        let jpeg = jpeg_with_exif(&[]);
        assert_eq!(
            embedded_facts(Cursor::new(&jpeg)),
            EmbeddedFacts {
                format: Some("JPEG · 8 bit".into()),
                short_format: Some("JPG".into()),
                bits_per_pixel: Some(8),
                ..Default::default()
            }
        );
        // A 3-component RGB SOF0 reports 24 bits per pixel.
        let rgb_jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0, 1, 0, 1, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0,
            0xff, 0xd9,
        ];
        assert_eq!(
            embedded_facts(Cursor::new(&rgb_jpeg)).bits_per_pixel,
            Some(24)
        );
        let tiff = tagged_tiff(true, 0);
        assert_eq!(
            embedded_facts(Cursor::new(&tiff)).exposure.as_deref(),
            Some("f/2.8")
        );
        assert_eq!(
            embedded_facts(Cursor::new(&tiff[..11])),
            EmbeddedFacts {
                format: Some("TIFF".into()),
                short_format: Some("TIFF".into()),
                ..Default::default()
            }
        );
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x10\x06\0\0\0\0\0\0\0";
        assert_eq!(
            embedded_facts(Cursor::new(png)),
            EmbeddedFacts {
                format: Some("PNG · 16 bit · RGBA".into()),
                short_format: Some("PNG".into()),
                bits_per_pixel: Some(64),
                ..Default::default()
            }
        );
        assert_eq!(
            embedded_facts(Cursor::new(b"unknown")),
            EmbeddedFacts::default()
        );
        assert_eq!(
            [512, 48_000, 1_400_000].map(file_size),
            ["512 B", "48 KB", "1.4 MB"]
        );
    }

    #[test]
    fn viewer_footer_formats_rich_facts_and_degrades_gracefully_when_narrow() {
        assert_eq!(
            format_exif_datetime("2010:05:23 13:57:44\0"),
            Some("2010-05-23 13:57:44".into())
        );
        assert_eq!(
            short_format_from_path(Path::new("/tmp/photo.jpeg")).as_deref(),
            Some("JPG")
        );
        assert_eq!(format_size_compact(5_872_025), "5.87 MB");
        let wide = format_viewer_footer(&ViewerFooterInput {
            dimensions: [3420, 2640],
            bits_per_pixel: Some(24),
            format: Some("JPG"),
            size_bytes: Some(5_872_025),
            date: Some("2010-05-23 13:57:44"),
            filename: Some("Sanchi Gateway.jpg"),
            folder_position: Some((95, 128)),
            zoom_percent: 21.0,
            camera_preview: false,
            state: "Saved",
            window_width: 1280,
        });
        assert!(wide.contains("3420 × 2640 (9.03 MP)"));
        assert!(wide.contains("24-bit · JPG"));
        assert!(wide.contains("5.87 MB"));
        assert!(wide.contains("2010-05-23 13:57:44"));
        assert!(wide.contains("Sanchi Gateway.jpg [95 / 128]"));
        assert!(wide.contains("21%"));

        let narrow = format_viewer_footer(&ViewerFooterInput {
            dimensions: [3420, 2640],
            bits_per_pixel: Some(24),
            format: Some("JPG"),
            size_bytes: Some(5_872_025),
            date: Some("2010-05-23 13:57:44"),
            filename: Some("Sanchi Gateway.jpg"),
            folder_position: Some((95, 128)),
            zoom_percent: 21.0,
            camera_preview: false,
            state: "Saved",
            window_width: 800,
        });
        assert!(narrow.contains("3420 × 2640"));
        assert!(narrow.contains("24-bit · JPG"));
        assert!(!narrow.contains("2010-05-23"));
        assert!(narrow.contains("[95 / 128]"));
    }

    #[test]
    fn histogram_excludes_transparent_pixels_and_padding_and_unpremultiplies() {
        let frame = DisplayFrame::new(
            3,
            2,
            16,
            vec![
                0, 0, 128, 128, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255, 0,
                0, 255, 0, 255, 0, 255, 0, 0, 0, 0,
            ],
        )
        .unwrap();
        let Data::Ready(readout) = HistogramReadout::calculate(&frame, false) else {
            panic!("an opaque pixel must produce a histogram");
        };
        for channel in readout.bins.iter() {
            assert_eq!(channel.iter().sum::<u64>(), 5);
        }
        for channel in &readout.bins[..3] {
            assert_eq!(channel[255], 2);
        }
        for value in [0, 18, 54, 182, 255] {
            assert_eq!(readout.bins[3][value], 1);
        }
    }

    #[test]
    fn histogram_uses_bgra_channels_for_rgb_and_luma() {
        for (pixel, channel, luma) in [
            ([0, 0, 255, 255], 0, 54),
            ([0, 255, 0, 255], 1, 182),
            ([255, 0, 0, 255], 2, 18),
        ] {
            let frame = DisplayFrame::new(1, 1, 4, pixel.to_vec()).unwrap();
            let bins = histogram_bins(&frame);
            for (i, bin) in bins[..3].iter().enumerate() {
                assert_eq!(bin[if i == channel { 255 } else { 0 }], 1);
            }
            assert_eq!(bins[3][luma], 1);
        }
    }

    #[test]
    fn histogram_is_empty_when_all_pixels_are_transparent() {
        let frame = DisplayFrame::new(1, 1, 4, vec![0; 4]).unwrap();
        assert!(matches!(
            HistogramReadout::calculate(&frame, false),
            Data::Empty
        ));
    }
}
