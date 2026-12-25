//! QuickLookRS core logic (pure, unit-tested on Linux).
//! Codename quicklook-rust; final name is Rashed's pick.
//! Architecture: GEMINI-QUICKLOOK.md + CHATGPT-CROSSCHECK.md.

use std::collections::HashMap;
use std::path::Path;

// ---------- RAM budgets (proper RAM management, hard caps) ----------
pub const TEXT_READ_CAP: usize = 2 * 1024 * 1024; // 2 MB read, <=8MB resident
pub const TEXT_LINE_CAP: usize = 20_000;
pub const ZIP_CENTRAL_CAP: usize = 16 * 1024 * 1024;
pub const ZIP_ROW_CAP: usize = 2_000;
pub const FOLDER_SCAN_CAP: usize = 10_000;
pub const IMAGE_MAX_EDGE: u32 = 4096;
pub const IMAGE_DECODE_EDGE: u32 = 2048; // decoded preview never bigger
pub const IMAGE_MAX_PIXELS: u64 = 64_000_000;
pub const THUMB_CACHE_ENTRIES: usize = 64;
pub const THUMB_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub const ICON_CACHE_ENTRIES: usize = 256;
pub const ICON_CACHE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Image,
    Text,
    Code,
    Markdown,
    Zip,
    Folder,
    Exe,
    Video,
    Audio,
    Pdf,
    Office,
    Unknown,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Image => "Image",
            Kind::Text => "Text",
            Kind::Code => "Code",
            Kind::Markdown => "Markdown",
            Kind::Zip => "Archive",
            Kind::Folder => "Folder",
            Kind::Exe => "Program",
            Kind::Video => "Video",
            Kind::Audio => "Audio",
            Kind::Pdf => "PDF",
            Kind::Office => "Document",
            Kind::Unknown => "File",
        }
    }
    /// Types routed to a registered IPreviewHandler (isolated host process).
    pub fn uses_handler(self) -> bool {
        matches!(self, Kind::Pdf | Kind::Office)
    }
}

pub fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn detect_kind(path: &Path, is_dir: bool) -> Kind {
    if is_dir {
        return Kind::Folder;
    }
    let ext = extension_lower(path);
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "ico" | "heic"
        | "heif" | "avif" | "jfif" => Kind::Image,
        "md" | "markdown" => Kind::Markdown,
        "txt" | "log" | "ini" | "cfg" | "conf" | "csv" | "tsv" | "srt" | "nfo" => Kind::Text,
        "rs" | "py" | "js" | "ts" | "jsx" | "tsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java"
        | "go" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "xml" | "toml"
        | "yaml" | "yml" | "sh" | "bat" | "ps1" | "sql" | "lua" | "kt" | "swift" => Kind::Code,
        "zip" | "jar" | "apk" | "epub" => Kind::Zip,
        "exe" | "dll" | "msi" | "sys" => Kind::Exe,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "3gp" => {
            Kind::Video
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "wma" | "opus" => Kind::Audio,
        "pdf" => Kind::Pdf,
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf" => {
            Kind::Office
        }
        _ => {
            // Extensionless well-known text files.
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            match name.as_str() {
                "readme" | "license" | "makefile" | "dockerfile" | ".gitignore" => Kind::Text,
                _ => Kind::Unknown,
            }
        }
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else if v >= 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.2} {}", UNITS[u])
    }
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return String::new();
    }
    let s = secs.round() as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

// ---------- text decoding (bounded) ----------
#[derive(Debug)]
pub struct TextPreview {
    pub lines: Vec<String>,
    pub encoding: &'static str,
    pub truncated: bool,
    pub total_lines_seen: usize,
}

/// Decode at most the given bytes (caller caps the read). BOM-aware:
/// UTF-8, UTF-16LE/BE; lossy otherwise. Lines capped for RAM.
pub fn decode_text(bytes: &[u8], file_truncated: bool) -> TextPreview {
    let (text, encoding) = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (String::from_utf8_lossy(&bytes[3..]).into_owned(), "UTF-8 BOM")
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        (decode_utf16(&bytes[2..], true), "UTF-16LE")
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        (decode_utf16(&bytes[2..], false), "UTF-16BE")
    } else if looks_utf16le(bytes) {
        (decode_utf16(bytes, true), "UTF-16LE")
    } else {
        (String::from_utf8_lossy(bytes).into_owned(), "UTF-8")
    };
    let mut lines: Vec<String> = Vec::new();
    let mut total = 0usize;
    for line in text.lines() {
        total += 1;
        if lines.len() < TEXT_LINE_CAP {
            // Cap absurd single lines (minified) for paint + RAM.
            let mut l: String = line.chars().take(2000).collect();
            if line.chars().count() > 2000 {
                l.push_str("...");
            }
            lines.push(l);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    TextPreview {
        truncated: file_truncated || total > TEXT_LINE_CAP,
        lines,
        encoding,
        total_lines_seen: total,
    }
}

fn looks_utf16le(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let sample = &bytes[..bytes.len().min(512)];
    let pairs = sample.len() / 2;
    if pairs == 0 {
        return false;
    }
    let zeros = (0..pairs).filter(|&i| sample[i * 2 + 1] == 0 && sample[i * 2] != 0).count();
    zeros * 100 / pairs > 60
}

fn decode_utf16(bytes: &[u8], le: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

pub fn is_probably_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(4096)];
    if sample.starts_with(&[0xFF, 0xFE]) || sample.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    sample.iter().filter(|&&b| b == 0).count() > 4
}

// ---------- ZIP central directory (bounded, no extraction) ----------
#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub is_dir: bool,
}

#[derive(Debug)]
pub struct ZipPreview {
    pub entries: Vec<ZipEntry>,
    pub total_entries: usize,
    pub total_size: u64,
    pub total_packed: u64,
}

fn rd16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn rd32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Parse central directory bytes (caller reads only that bounded range).
pub fn parse_zip_central(cd: &[u8]) -> ZipPreview {
    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut total_size = 0u64;
    let mut total_packed = 0u64;
    let mut o = 0usize;
    while o + 46 <= cd.len() {
        if rd32(cd, o) != Some(0x0201_4b50) {
            break;
        }
        let packed = rd32(cd, o + 20).unwrap_or(0) as u64;
        let size = rd32(cd, o + 24).unwrap_or(0) as u64;
        let name_len = rd16(cd, o + 28).unwrap_or(0) as usize;
        let extra_len = rd16(cd, o + 30).unwrap_or(0) as usize;
        let comment_len = rd16(cd, o + 32).unwrap_or(0) as usize;
        let name_start = o + 46;
        let name_end = name_start.saturating_add(name_len).min(cd.len());
        let name = String::from_utf8_lossy(&cd[name_start..name_end]).into_owned();
        total_entries += 1;
        total_size = total_size.saturating_add(size);
        total_packed = total_packed.saturating_add(packed);
        if entries.len() < ZIP_ROW_CAP {
            entries.push(ZipEntry {
                is_dir: name.ends_with('/'),
                name,
                size,
                packed,
            });
        }
        o = name_start + name_len + extra_len + comment_len;
    }
    ZipPreview {
        entries,
        total_entries,
        total_size,
        total_packed,
    }
}

/// Find End-Of-Central-Directory in the file tail; returns (cd_offset, cd_size).
pub fn find_eocd(tail: &[u8], file_len: u64) -> Option<(u64, u64)> {
    if tail.len() < 22 {
        return None;
    }
    let tail_start = file_len - tail.len() as u64;
    let mut i = tail.len() - 22;
    loop {
        if rd32(tail, i) == Some(0x0605_4b50) {
            let cd_size = rd32(tail, i + 12)? as u64;
            let cd_offset = rd32(tail, i + 16)? as u64;
            // ZIP64 sentinel: caller falls back gracefully.
            if cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
                return None;
            }
            let _ = tail_start;
            return Some((cd_offset, cd_size));
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

// ---------- hex peek ----------
pub fn hex_peek(bytes: &[u8], max: usize) -> Vec<String> {
    let mut out = Vec::new();
    for (row, chunk) in bytes.iter().take(max).collect::<Vec<_>>().chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|&&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    '·'
                }
            })
            .collect();
        out.push(format!("{:08x}  {:<47}  {}", row * 16, hex.join(" "), ascii));
    }
    out
}

// ---------- Space hook state machine (ChatGPT correction) ----------
/// Suppress only the eligible Space down + its repeats + its key-up.
/// If the first down was not eligible, everything passes through.
#[derive(Default, Debug)]
pub struct HookState {
    pub space_down: bool,
    pub suppress_space: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HookAction {
    Pass,
    Suppress,
    /// Eligible Space pressed: toggle preview (and suppress).
    ToggleSuppress,
}

impl HookState {
    pub fn on_space_down(&mut self, eligible: bool) -> HookAction {
        if self.space_down {
            // Key repeat.
            return if self.suppress_space {
                HookAction::Suppress
            } else {
                HookAction::Pass
            };
        }
        self.space_down = true;
        self.suppress_space = eligible;
        if eligible {
            HookAction::ToggleSuppress
        } else {
            HookAction::Pass
        }
    }
    pub fn on_space_up(&mut self) -> HookAction {
        let suppress = self.suppress_space && self.space_down;
        self.space_down = false;
        self.suppress_space = false;
        if suppress {
            HookAction::Suppress
        } else {
            HookAction::Pass
        }
    }
}

// ---------- byte-bounded LRU cache ----------
pub struct ByteLru<V> {
    map: HashMap<String, (V, usize, u64)>,
    order: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<V> ByteLru<V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }
    pub fn get(&mut self, key: &str) -> Option<&V> {
        self.order += 1;
        let order = self.order;
        self.map.get_mut(key).map(|(v, _, o)| {
            *o = order;
            &*v
        })
    }
    pub fn insert(&mut self, key: String, value: V, bytes: usize) {
        if bytes > self.max_bytes {
            return; // never cache an item bigger than the whole budget
        }
        if let Some((_, old, _)) = self.map.remove(&key) {
            self.bytes -= old;
        }
        self.order += 1;
        self.bytes += bytes;
        self.map.insert(key, (value, bytes, self.order));
        while self.map.len() > self.max_entries || self.bytes > self.max_bytes {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, (_, _, o))| *o)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    if let Some((_, b, _)) = self.map.remove(&k) {
                        self.bytes -= b;
                    }
                }
                None => break,
            }
        }
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }
}

/// Fit (w,h) inside (max_w,max_h) keeping aspect; never upscale past `cap_up`.
pub fn fit_size(w: u32, h: u32, max_w: u32, max_h: u32, cap_up: f64) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (max_w, max_h);
    }
    let scale = (max_w as f64 / w as f64)
        .min(max_h as f64 / h as f64)
        .min(cap_up);
    (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    )
}

/// Decode target for an image: bounded edge + pixel budget (RAM cap).
pub fn decode_target(w: u32, h: u32) -> (u32, u32) {
    let (mut tw, mut th) = fit_size(w, h, IMAGE_DECODE_EDGE, IMAGE_DECODE_EDGE, 1.0);
    while (tw as u64) * (th as u64) > IMAGE_MAX_PIXELS && tw > 1 && th > 1 {
        tw = tw * 3 / 4;
        th = th * 3 / 4;
    }
    (tw.max(1), th.max(1))
}

// ---------- Explorer candidate ranking (v0.1.1 selection fix) ----------
// Gemini: IShellWindows item per tab; Win11 GetWindow() returns the
// ShellTabWindowClass child, never the CabinetWClass frame, so strict
// browser==fg never matches. ChatGPT corrections applied on top:
// exact active tab > exact frame (unique) > focus-inside (unique) >
// same-root only if exactly one candidate; ambiguous fails closed.
// selection_count is carried for logging/tests and NEVER a tie-break:
// an inactive tab keeps a stale selection, active may have none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelCandidate {
    /// IShellBrowser::GetWindow() HWND (tab child on Win11).
    pub browser: isize,
    /// GetAncestor(browser, GA_ROOT).
    pub root: isize,
    /// browser == first ShellTabWindowClass child (active tab, Z-order).
    pub exact_active_tab: bool,
    /// browser == foreground frame HWND.
    pub exact_frame: bool,
    /// Explorer-thread focus window is the browser window or inside it.
    pub focus_inside: bool,
    /// root == foreground root. Eligibility only, never "first wins".
    pub same_root: bool,
    /// Logged only; must never influence the decision.
    pub selection_count: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelDecision {
    Chosen(usize),
    /// Several candidates tie at the strongest available rank: fail closed.
    Ambiguous,
    /// No eligible candidate at all.
    None,
}

pub fn decide_candidate(cands: &[SelCandidate]) -> SelDecision {
    // Ranked unique-match stages, strongest first.
    let stages: [fn(&SelCandidate) -> bool; 3] = [
        |c| c.exact_active_tab,
        |c| c.exact_frame,
        |c| c.focus_inside && c.same_root,
    ];
    for stage in stages {
        let hits: Vec<usize> = cands
            .iter()
            .enumerate()
            .filter(|(_, c)| stage(c))
            .map(|(i, _)| i)
            .collect();
        match hits.len() {
            1 => return SelDecision::Chosen(hits[0]),
            n if n > 1 => return SelDecision::Ambiguous,
            _ => {}
        }
    }
    // Same-root eligibility decides only when exactly one candidate exists.
    let same: Vec<usize> = cands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.same_root)
        .map(|(i, _)| i)
        .collect();
    match same.len() {
        1 => SelDecision::Chosen(same[0]),
        n if n > 1 => SelDecision::Ambiguous,
        _ => SelDecision::None,
    }
}

// ---------- HBITMAP row conversion (v0.1.2 thumbnail orientation) ----------
// DIB memory row order: top-down DIBs (biHeight < 0) store the top row
// first; bottom-up DIBs (biHeight > 0) store the bottom row first and
// must be flipped. Output is always top-down premultiplied BGRA.
pub fn convert_bgra_rows(
    src: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    top_down: bool,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || stride < w * 4 {
        return None;
    }
    let need = stride.checked_mul(h - 1)?.checked_add(w * 4)?;
    if src.len() < need {
        return None;
    }
    let mut bgra = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let s = &src[src_y * stride..src_y * stride + w * 4];
        bgra[y * w * 4..(y + 1) * w * 4].copy_from_slice(s);
    }
    normalize_alpha(&mut bgra);
    Some(bgra)
}

/// All-zero alpha = opaque bitmap (shell icons/thumbnails): force 255.
/// Any real alpha = premultiplied, keep as-is.
pub fn normalize_alpha(bgra: &mut [u8]) {
    if bgra.iter().skip(3).step_by(4).all(|&a| a == 0) {
        for a in bgra.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
}

// ---------- media helpers (v0.1.2 playback) ----------
/// Windows path -> file:// URL for IMFMediaEngine::SetSource.
/// Percent-encodes space/#/?/% and non-ASCII (UTF-8 bytes); keeps
/// drive colon and forward slashes. UNC \\server\share -> file://server/share.
pub fn file_url(path: &str) -> String {
    let p = path.replace('\\', "/");
    let mut out = String::from("file://");
    let body: &str = if let Some(rest) = p.strip_prefix("//") {
        // UNC: file://server/share (no extra slash).
        rest
    } else {
        out.push('/');
        &p
    };
    for &b in body.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/'
            | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Seek-bar fill fraction 0..=1 (0 when duration unknown/live).
pub fn seek_fraction(current: f64, duration: f64) -> f64 {
    if !current.is_finite() || !duration.is_finite() || duration <= 0.0 {
        return 0.0;
    }
    (current / duration).clamp(0.0, 1.0)
}

/// Clamp a seek target into [0, duration] (duration unknown -> >= 0).
pub fn clamp_seek(target: f64, duration: f64) -> f64 {
    if !target.is_finite() {
        return 0.0;
    }
    let t = target.max(0.0);
    if duration.is_finite() && duration > 0.0 {
        t.min(duration)
    } else {
        t
    }
}

// ---------- professional category icons (v0.1.3) ----------
// Original flat glyphs on gradient rounded tiles, drawn analytically at
// 4x supersample and box-downscaled: antialiased at any DPI, no emoji,
// no copied logos, no image assets to load (RAM: one 32-64px bitmap).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum IconKind {
    Brand,
    Video,
    Image,
    Pdf,
    Text,
    Code,
    Markdown,
    Archive,
    Folder,
    Exe,
    Audio,
    Doc,
    Sheet,
    Slides,
    Unknown,
}

impl IconKind {
    pub fn all() -> [IconKind; 15] {
        [
            IconKind::Brand, IconKind::Video, IconKind::Image, IconKind::Pdf,
            IconKind::Text, IconKind::Code, IconKind::Markdown, IconKind::Archive,
            IconKind::Folder, IconKind::Exe, IconKind::Audio, IconKind::Doc,
            IconKind::Sheet, IconKind::Slides, IconKind::Unknown,
        ]
    }
    pub fn name(self) -> &'static str {
        match self {
            IconKind::Brand => "QuickLookRS",
            IconKind::Video => "Video",
            IconKind::Image => "Image",
            IconKind::Pdf => "PDF",
            IconKind::Text => "Text",
            IconKind::Code => "Code",
            IconKind::Markdown => "Markdown",
            IconKind::Archive => "Archive",
            IconKind::Folder => "Folder",
            IconKind::Exe => "Program",
            IconKind::Audio => "Audio",
            IconKind::Doc => "Document",
            IconKind::Sheet => "Spreadsheet",
            IconKind::Slides => "Slides",
            IconKind::Unknown => "File",
        }
    }
}

/// Header icon for a preview: Office splits into doc/sheet/slides by ext.
pub fn icon_kind(kind: Kind, ext: &str) -> IconKind {
    match kind {
        Kind::Image => IconKind::Image,
        Kind::Text => IconKind::Text,
        Kind::Code => IconKind::Code,
        Kind::Markdown => IconKind::Markdown,
        Kind::Zip => IconKind::Archive,
        Kind::Folder => IconKind::Folder,
        Kind::Exe => IconKind::Exe,
        Kind::Video => IconKind::Video,
        Kind::Audio => IconKind::Audio,
        Kind::Pdf => IconKind::Pdf,
        Kind::Office => match ext {
            "xls" | "xlsx" | "ods" | "csv" => IconKind::Sheet,
            "ppt" | "pptx" | "odp" => IconKind::Slides,
            _ => IconKind::Doc,
        },
        Kind::Unknown => IconKind::Unknown,
    }
}

type Rgba = [f32; 4]; // straight alpha, 0..=255 rgb, 0..=1 a

fn col(r: u8, g: u8, b: u8) -> Rgba {
    [r as f32, g as f32, b as f32, 1.0]
}
fn cola(r: u8, g: u8, b: u8, a: f32) -> Rgba {
    [r as f32, g as f32, b as f32, a]
}

struct Canvas {
    n: usize,
    px: Vec<Rgba>,
}

impl Canvas {
    fn new(n: usize) -> Self {
        Canvas { n, px: vec![[0.0; 4]; n * n] }
    }
    fn blend(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x as usize >= self.n || y as usize >= self.n || c[3] <= 0.0 {
            return;
        }
        let i = y as usize * self.n + x as usize;
        let d = self.px[i];
        let a = c[3];
        let out_a = a + d[3] * (1.0 - a);
        if out_a <= 0.0 {
            return;
        }
        for k in 0..3 {
            self.px[i][k] = (c[k] * a + d[k] * d[3] * (1.0 - a)) / out_a;
        }
        self.px[i][3] = out_a;
    }
    /// Fill pixels whose normalized center satisfies `inside(x, y)`.
    fn fill(&mut self, bbox: (f32, f32, f32, f32), c: Rgba, inside: impl Fn(f32, f32) -> bool) {
        let n = self.n as f32;
        let x0 = (bbox.0 * n).floor() as i32;
        let x1 = (bbox.2 * n).ceil() as i32;
        let y0 = (bbox.1 * n).floor() as i32;
        let y1 = (bbox.3 * n).ceil() as i32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (fx, fy) = ((x as f32 + 0.5) / n, (y as f32 + 0.5) / n);
                if inside(fx, fy) {
                    self.blend(x, y, c);
                }
            }
        }
    }
    fn gradient_tile(&mut self, top: Rgba, bottom: Rgba) {
        let n = self.n;
        for y in 0..n {
            let fy = (y as f32 + 0.5) / n as f32;
            let c = [
                top[0] + (bottom[0] - top[0]) * fy,
                top[1] + (bottom[1] - top[1]) * fy,
                top[2] + (bottom[2] - top[2]) * fy,
                1.0,
            ];
            for x in 0..n {
                let fx = (x as f32 + 0.5) / n as f32;
                if rounded_rect_sdf(fx, fy, 0.015, 0.015, 0.97, 0.97, 0.235) <= 0.0 {
                    self.blend(x as i32, y as i32, c);
                }
            }
        }
        // Soft top highlight + hairline edge: depth without gloss.
        self.fill((0.0, 0.0, 1.0, 0.55), cola(255, 255, 255, 0.10), |x, y| {
            rounded_rect_sdf(x, y, 0.015, 0.015, 0.97, 0.97, 0.235) <= 0.0 && y < 0.30 + 0.10 * (1.0 - x)
        });
        self.fill((0.0, 0.0, 1.0, 1.0), cola(255, 255, 255, 0.22), |x, y| {
            let d = rounded_rect_sdf(x, y, 0.015, 0.015, 0.97, 0.97, 0.235);
            (-0.012..=0.0).contains(&d)
        });
    }
    fn rounded(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        self.fill((x, y, x + w, y + h), c, |fx, fy| {
            rounded_rect_sdf(fx, fy, x, y, w, h, r) <= 0.0
        });
    }
    fn rounded_stroke(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, lw: f32, c: Rgba) {
        self.fill((x - lw, y - lw, x + w + lw, y + h + lw), c, |fx, fy| {
            rounded_rect_sdf(fx, fy, x, y, w, h, r).abs() <= lw / 2.0
        });
    }
    fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgba) {
        self.fill((cx - r, cy - r, cx + r, cy + r), c, |x, y| {
            (x - cx).powi(2) + (y - cy).powi(2) <= r * r
        });
    }
    fn ring(&mut self, cx: f32, cy: f32, r: f32, lw: f32, c: Rgba) {
        self.fill((cx - r - lw, cy - r - lw, cx + r + lw, cy + r + lw), c, |x, y| {
            (((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r).abs() <= lw / 2.0
        });
    }
    fn polygon(&mut self, pts: &[(f32, f32)], c: Rgba) {
        let (mut x0, mut y0, mut x1, mut y1) = (1.0f32, 1.0f32, 0.0f32, 0.0f32);
        for &(x, y) in pts {
            x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y);
        }
        let pts: Vec<(f32, f32)> = pts.to_vec();
        self.fill((x0, y0, x1, y1), c, |x, y| point_in_polygon(x, y, &pts));
    }
    fn line(&mut self, a: (f32, f32), b: (f32, f32), lw: f32, c: Rgba) {
        let pad = lw;
        self.fill(
            (a.0.min(b.0) - pad, a.1.min(b.1) - pad, a.0.max(b.0) + pad, a.1.max(b.1) + pad),
            c,
            |x, y| dist_to_segment(x, y, a, b) <= lw / 2.0,
        );
    }
    fn polyline(&mut self, pts: &[(f32, f32)], lw: f32, c: Rgba) {
        for w in pts.windows(2) {
            self.line(w[0], w[1], lw, c);
        }
    }
    /// White document with folded corner; returns inner content box.
    fn doc(&mut self, accent: Rgba) -> (f32, f32, f32, f32) {
        let (x, y, w, h, fold) = (0.30, 0.20, 0.40, 0.60, 0.13);
        self.polygon(
            &[(x, y), (x + w - fold, y), (x + w, y + fold), (x + w, y + h), (x, y + h)],
            col(255, 255, 255),
        );
        self.polygon(
            &[(x + w - fold, y), (x + w, y + fold), (x + w - fold, y + fold)],
            cola(15, 23, 42, 0.22),
        );
        let _ = accent;
        (x, y, w, h)
    }
    fn doc_lines(&mut self, c: Rgba, rows: &[(f32, f32)]) {
        for &(ry, rw) in rows {
            self.rounded(0.375, ry, rw, 0.045, 0.022, c);
        }
    }
}

fn rounded_rect_sdf(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (qx, qy) = ((px - cx).abs() - (w / 2.0 - r), (py - cy).abs() - (h / 2.0 - r));
    let (ax, ay) = (qx.max(0.0), qy.max(0.0));
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

fn point_in_polygon(x: f32, y: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn dist_to_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn icon_palette(kind: IconKind) -> (Rgba, Rgba) {
    match kind {
        IconKind::Brand => (col(79, 70, 229), col(13, 148, 136)),
        IconKind::Video => (col(124, 58, 237), col(168, 85, 247)),
        IconKind::Image => (col(13, 148, 136), col(34, 197, 94)),
        IconKind::Pdf => (col(220, 38, 38), col(153, 27, 27)),
        IconKind::Text => (col(100, 116, 139), col(51, 65, 85)),
        IconKind::Code => (col(30, 41, 59), col(15, 23, 42)),
        IconKind::Markdown => (col(37, 99, 235), col(29, 78, 216)),
        IconKind::Archive => (col(217, 119, 6), col(146, 64, 14)),
        IconKind::Folder => (col(37, 99, 235), col(14, 165, 233)),
        IconKind::Exe => (col(79, 70, 229), col(124, 58, 237)),
        IconKind::Audio => (col(219, 39, 119), col(147, 51, 234)),
        IconKind::Doc => (col(37, 99, 235), col(30, 64, 175)),
        IconKind::Sheet => (col(22, 163, 74), col(21, 101, 52)),
        IconKind::Slides => (col(234, 88, 12), col(194, 65, 12)),
        IconKind::Unknown => (col(100, 116, 139), col(71, 85, 105)),
    }
}

fn draw_glyph(cv: &mut Canvas, kind: IconKind) {
    let w = col(255, 255, 255);
    match kind {
        IconKind::Brand => {
            // Lens ring + iris + handle: legible even at 16px.
            cv.line((0.625, 0.625), (0.815, 0.815), 0.115, w);
            cv.ring(0.455, 0.455, 0.235, 0.105, w);
            cv.circle(0.455, 0.455, 0.105, w);
            cv.circle(0.455, 0.455, 0.052, col(30, 27, 75));
            cv.circle(0.425, 0.420, 0.020, cola(255, 255, 255, 0.9));
        }
        IconKind::Video => {
            cv.rounded_stroke(0.20, 0.26, 0.60, 0.48, 0.09, 0.065, w);
            cv.polygon(&[(0.435, 0.385), (0.435, 0.615), (0.635, 0.50)], w);
        }
        IconKind::Image => {
            cv.circle(0.645, 0.345, 0.085, col(253, 224, 71));
            cv.polygon(
                &[(0.17, 0.76), (0.40, 0.45), (0.54, 0.63), (0.65, 0.51), (0.84, 0.76)],
                w,
            );
            cv.polygon(
                &[(0.40, 0.45), (0.47, 0.55), (0.40, 0.76), (0.34, 0.76)],
                cola(13, 148, 136, 0.18),
            );
        }
        IconKind::Pdf => {
            cv.doc(col(220, 38, 38));
            cv.rounded(0.375, 0.44, 0.25, 0.085, 0.02, col(220, 38, 38));
            cv.doc_lines(cola(220, 38, 38, 0.75), &[(0.585, 0.25), (0.665, 0.185)]);
        }
        IconKind::Text => {
            cv.doc(col(71, 85, 105));
            cv.doc_lines(cola(71, 85, 105, 0.85), &[(0.42, 0.25), (0.515, 0.25), (0.61, 0.17)]);
        }
        IconKind::Code => {
            let cyan = col(56, 189, 248);
            cv.polyline(&[(0.40, 0.34), (0.24, 0.50), (0.40, 0.66)], 0.075, w);
            cv.polyline(&[(0.60, 0.34), (0.76, 0.50), (0.60, 0.66)], 0.075, w);
            cv.line((0.545, 0.30), (0.455, 0.70), 0.065, cyan);
        }
        IconKind::Markdown => {
            cv.doc(col(37, 99, 235));
            let blue = col(37, 99, 235);
            cv.polyline(
                &[(0.40, 0.68), (0.40, 0.42), (0.50, 0.57), (0.60, 0.42), (0.60, 0.68)],
                0.062,
                blue,
            );
        }
        IconKind::Archive => {
            // Box with lid seam + zipper teeth.
            cv.rounded(0.22, 0.30, 0.56, 0.44, 0.05, w);
            cv.rounded(0.22, 0.30, 0.56, 0.13, 0.05, cola(146, 64, 14, 0.28));
            let zip = col(146, 64, 14);
            for i in 0..4 {
                let y = 0.47 + i as f32 * 0.07;
                cv.rounded(0.465, y, 0.07, 0.038, 0.012, zip);
            }
            cv.rounded(0.45, 0.245, 0.10, 0.075, 0.025, w);
            cv.line((0.24, 0.43), (0.44, 0.33), 0.028, cola(146, 64, 14, 0.45));
            cv.line((0.76, 0.43), (0.56, 0.33), 0.028, cola(146, 64, 14, 0.45));
        }
        IconKind::Folder => {
            // Back tab + front panel, classic folder silhouette.
            cv.polygon(
                &[(0.16, 0.28), (0.40, 0.28), (0.48, 0.38), (0.84, 0.38), (0.84, 0.72), (0.16, 0.72)],
                col(217, 119, 6),
            );
            cv.polygon(
                &[(0.16, 0.45), (0.84, 0.45), (0.80, 0.75), (0.20, 0.75)],
                col(251, 191, 36),
            );
            cv.line((0.16, 0.46), (0.84, 0.46), 0.025, cola(255, 255, 255, 0.55));
        }
        IconKind::Exe => {
            cv.rounded_stroke(0.20, 0.24, 0.60, 0.52, 0.07, 0.06, w);
            cv.line((0.20, 0.40), (0.80, 0.40), 0.05, w);
            cv.circle(0.30, 0.32, 0.032, w);
            cv.circle(0.405, 0.32, 0.032, cola(255, 255, 255, 0.65));
            cv.polygon(&[(0.44, 0.50), (0.44, 0.68), (0.60, 0.59)], w);
        }
        IconKind::Audio => {
            let bars = [
                (0.225, 0.16), (0.335, 0.34), (0.445, 0.52),
                (0.555, 0.34), (0.665, 0.52), (0.775, 0.20),
            ];
            for (x, h) in bars {
                cv.rounded(x - 0.032, 0.50 - h / 2.0, 0.064, h, 0.032, w);
            }
        }
        IconKind::Doc => {
            cv.doc(col(37, 99, 235));
            cv.doc_lines(cola(37, 99, 235, 0.85), &[(0.42, 0.25), (0.515, 0.25), (0.61, 0.17)]);
        }
        IconKind::Sheet => {
            cv.doc(col(22, 163, 74));
            // 3x3 cell grid, header row filled.
            for r in 0..3 {
                for c in 0..3 {
                    let a = if r == 0 { 0.95 } else if (r + c) % 2 == 0 { 0.45 } else { 0.22 };
                    cv.rounded(
                        0.38 + c as f32 * 0.088,
                        0.42 + r as f32 * 0.088,
                        0.072,
                        0.072,
                        0.012,
                        cola(22, 163, 74, a),
                    );
                }
            }
        }
        IconKind::Slides => {
            cv.rounded(0.20, 0.24, 0.60, 0.44, 0.06, w);
            let orange = col(234, 88, 12);
            cv.rounded(0.30, 0.52, 0.075, 0.10, 0.015, cola(234, 88, 12, 0.55));
            cv.rounded(0.42, 0.43, 0.075, 0.19, 0.015, orange);
            cv.rounded(0.54, 0.34, 0.075, 0.28, 0.015, cola(234, 88, 12, 0.75));
            cv.line((0.50, 0.68), (0.50, 0.76), 0.045, w);
            cv.line((0.36, 0.78), (0.64, 0.78), 0.045, w);
        }
        IconKind::Unknown => {
            cv.doc(col(100, 116, 139));
            let gray = col(100, 116, 139);
            // Question mark: arc + stem + dot.
            let mut pts = Vec::new();
            for i in 0..=12 {
                let t = i as f32 / 12.0;
                let ang = std::f32::consts::PI * (1.05 - 1.55 * t);
                pts.push((0.50 + 0.085 * ang.cos(), 0.465 - 0.085 * ang.sin()));
            }
            pts.push((0.50, 0.60));
            cv.polyline(&pts, 0.058, gray);
            cv.circle(0.50, 0.685, 0.034, gray);
        }
    }
}

/// Render a category icon at `size` px, premultiplied BGRA (AlphaBlend-ready).
pub fn render_icon(kind: IconKind, size: u32) -> Vec<u8> {
    let size = size.clamp(8, 512) as usize;
    let ss = 4usize;
    let mut cv = Canvas::new(size * ss);
    let (top, bottom) = icon_palette(kind);
    cv.gradient_tile(top, bottom);
    draw_glyph(&mut cv, kind);
    // Box downscale, premultiply for AlphaBlend AC_SRC_ALPHA.
    let mut out = vec![0u8; size * size * 4];
    let area = (ss * ss) as f32;
    for y in 0..size {
        for x in 0..size {
            let (mut r, mut g, mut b, mut a) = (0.0, 0.0, 0.0, 0.0);
            for dy in 0..ss {
                for dx in 0..ss {
                    let p = cv.px[(y * ss + dy) * cv.n + (x * ss + dx)];
                    r += p[0] * p[3];
                    g += p[1] * p[3];
                    b += p[2] * p[3];
                    a += p[3];
                }
            }
            let i = (y * size + x) * 4;
            out[i] = (b / area).round().clamp(0.0, 255.0) as u8;
            out[i + 1] = (g / area).round().clamp(0.0, 255.0) as u8;
            out[i + 2] = (r / area).round().clamp(0.0, 255.0) as u8;
            out[i + 3] = (a / area * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}


/// Crop fully-transparent borders from premultiplied BGRA (shell icons
/// often sit tiny inside a 256px transparent canvas; without trim the
/// header/body icon renders as a speck). 2px padding kept.
pub fn trim_bgra(w: u32, h: u32, bgra: &[u8]) -> (u32, u32, Vec<u8>) {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return (w as u32, h as u32, bgra.to_vec());
    }
    // Background = corner pixel: transparent padding, or opaque
    // near-uniform padding some shell icons carry (Wine generic icon).
    let bg = &bgra[0..4];
    let is_content = |p: &[u8]| -> bool {
        if p[3] <= 8 {
            return false;
        }
        if bg[3] <= 8 {
            return true;
        }
        (0..4).any(|k| (p[k] as i32 - bg[k] as i32).abs() > 24)
    };
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            if is_content(&bgra[(y * w + x) * 4..(y * w + x) * 4 + 4]) {
                x0 = x0.min(x); y0 = y0.min(y);
                x1 = x1.max(x + 1); y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return (w as u32, h as u32, bgra.to_vec());
    }
    let x0 = x0.saturating_sub(2);
    let y0 = y0.saturating_sub(2);
    let x1 = (x1 + 2).min(w);
    let y1 = (y1 + 2).min(h);
    if x0 == 0 && y0 == 0 && x1 == w && y1 == h {
        return (w as u32, h as u32, bgra.to_vec());
    }
    let (nw, nh) = (x1 - x0, y1 - y0);
    let mut out = vec![0u8; nw * nh * 4];
    for y in 0..nh {
        let src = ((y0 + y) * w + x0) * 4;
        out[y * nw * 4..(y + 1) * nw * 4].copy_from_slice(&bgra[src..src + nw * 4]);
    }
    (nw as u32, nh as u32, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn kind_detect() {
        assert_eq!(detect_kind(&PathBuf::from("a.PNG"), false), Kind::Image);
        assert_eq!(detect_kind(&PathBuf::from("a.rs"), false), Kind::Code);
        assert_eq!(detect_kind(&PathBuf::from("a.md"), false), Kind::Markdown);
        assert_eq!(detect_kind(&PathBuf::from("a.zip"), false), Kind::Zip);
        assert_eq!(detect_kind(&PathBuf::from("a.pdf"), false), Kind::Pdf);
        assert_eq!(detect_kind(&PathBuf::from("a.docx"), false), Kind::Office);
        assert_eq!(detect_kind(&PathBuf::from("a.mp4"), false), Kind::Video);
        assert_eq!(detect_kind(&PathBuf::from("dir"), true), Kind::Folder);
        assert_eq!(detect_kind(&PathBuf::from("a.xyz"), false), Kind::Unknown);
        assert_eq!(detect_kind(&PathBuf::from("README"), false), Kind::Text);
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.00 MB");
        assert_eq!(format_duration(65.0), "1:05");
        assert_eq!(format_duration(3725.0), "1:02:05");
    }

    #[test]
    fn text_decode_boms() {
        let p = decode_text(&[0xEF, 0xBB, 0xBF, b'h', b'i', b'\n', b'x'], false);
        assert_eq!(p.lines, vec!["hi", "x"]);
        let utf16: Vec<u8> = [0xFF, 0xFE, b'h', 0, b'i', 0].to_vec();
        let p = decode_text(&utf16, false);
        assert_eq!(p.lines[0], "hi");
        assert_eq!(p.encoding, "UTF-16LE");
        assert!(is_probably_binary(&[0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0]));
        assert!(!is_probably_binary(b"hello world"));
    }

    #[test]
    fn zip_central_parse() {
        // One central directory entry: "a.txt" size 5 packed 5.
        let mut cd = Vec::new();
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&[0u8; 16]); // to offset 20
        cd.extend_from_slice(&5u32.to_le_bytes()); // packed @20
        cd.extend_from_slice(&5u32.to_le_bytes()); // size @24
        cd.extend_from_slice(&5u16.to_le_bytes()); // name len @28
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra @30
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment @32
        cd.extend_from_slice(&[0u8; 12]); // to 46
        cd.extend_from_slice(b"a.txt");
        let z = parse_zip_central(&cd);
        assert_eq!(z.total_entries, 1);
        assert_eq!(z.entries[0].name, "a.txt");
        assert_eq!(z.total_size, 5);
        // EOCD
        let mut tail = vec![0u8; 22];
        tail[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        tail[12..16].copy_from_slice(&51u32.to_le_bytes());
        tail[16..20].copy_from_slice(&100u32.to_le_bytes());
        assert_eq!(find_eocd(&tail, 173), Some((100, 51)));
    }

    #[test]
    fn hook_state_machine() {
        let mut h = HookState::default();
        // Ineligible (rename/search): everything passes, incl. repeats + up.
        assert_eq!(h.on_space_down(false), HookAction::Pass);
        assert_eq!(h.on_space_down(false), HookAction::Pass);
        assert_eq!(h.on_space_up(), HookAction::Pass);
        // Eligible: toggle once, repeats suppressed, up suppressed.
        assert_eq!(h.on_space_down(true), HookAction::ToggleSuppress);
        assert_eq!(h.on_space_down(true), HookAction::Suppress);
        assert_eq!(h.on_space_up(), HookAction::Suppress);
        // Next press works again.
        assert_eq!(h.on_space_down(true), HookAction::ToggleSuppress);
        assert_eq!(h.on_space_up(), HookAction::Suppress);
    }

    #[test]
    fn lru_byte_cap() {
        let mut c: ByteLru<u32> = ByteLru::new(2, 100);
        c.insert("a".into(), 1, 60);
        c.insert("b".into(), 2, 60); // evicts a (byte cap)
        assert!(c.get("a").is_none());
        assert_eq!(c.get("b"), Some(&2));
        c.insert("huge".into(), 3, 10_000); // bigger than budget: not cached
        assert!(c.get("huge").is_none());
        assert!(c.bytes() <= 100);
    }

    #[test]
    fn decode_target_caps() {
        // 100MP photo -> bounded decode.
        let (w, h) = decode_target(12000, 9000);
        assert!(w <= IMAGE_DECODE_EDGE && h <= IMAGE_DECODE_EDGE);
        assert!((w as u64) * (h as u64) * 4 <= 32 * 1024 * 1024);
        assert_eq!(decode_target(800, 600), (800, 600));
        assert_eq!(fit_size(4000, 2000, 1000, 1000, 1.0), (1000, 500));
    }

    #[test]
    fn hex_rows() {
        let rows = hex_peek(b"hello", 256);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("68 65 6c 6c 6f"));
        assert!(rows[0].contains("hello"));
    }

    #[test]
    fn bgra_rows_top_down_and_bottom_up() {
        // 1x2 image: top row red (BGRA 0,0,255,255), bottom row blue.
        let top = [0u8, 0, 255, 255];
        let bottom = [255u8, 0, 0, 255];
        // Top-down memory: [top, bottom] -> unchanged.
        let src: Vec<u8> = top.iter().chain(bottom.iter()).copied().collect();
        let out = convert_bgra_rows(&src, 4, 1, 2, true).unwrap();
        assert_eq!(&out[0..4], &top);
        assert_eq!(&out[4..8], &bottom);
        // Bottom-up memory: [bottom, top] -> flipped back upright.
        // (v0.1.1 video thumbnail bug: this flip was applied on a
        // guessed orientation, turning an upright thumb upside down.)
        let src: Vec<u8> = bottom.iter().chain(top.iter()).copied().collect();
        let out = convert_bgra_rows(&src, 4, 1, 2, false).unwrap();
        assert_eq!(&out[0..4], &top);
        assert_eq!(&out[4..8], &bottom);
        // Stride padding respected.
        let mut src = vec![0u8; 16];
        src[0..4].copy_from_slice(&top);
        src[8..12].copy_from_slice(&bottom);
        let out = convert_bgra_rows(&src, 8, 1, 2, true).unwrap();
        assert_eq!(&out[0..4], &top);
        assert_eq!(&out[4..8], &bottom);
        // Bad inputs rejected, never panic.
        assert!(convert_bgra_rows(&src, 2, 1, 2, true).is_none());
        assert!(convert_bgra_rows(&[0u8; 4], 4, 1, 2, true).is_none());
        assert!(convert_bgra_rows(&src, 8, 0, 2, true).is_none());
    }

    #[test]
    fn alpha_normalize() {
        let mut opaque = vec![10u8, 20, 30, 0, 40, 50, 60, 0];
        normalize_alpha(&mut opaque);
        assert_eq!(opaque, vec![10, 20, 30, 255, 40, 50, 60, 255]);
        let mut real = vec![10u8, 20, 30, 128, 0, 0, 0, 0];
        normalize_alpha(&mut real);
        assert_eq!(real[3], 128); // premultiplied alpha untouched
    }

    #[test]
    fn file_url_encoding() {
        assert_eq!(
            file_url(r"C:\Users\User\Downloads\clip.mp4"),
            "file:///C:/Users/User/Downloads/clip.mp4"
        );
        assert_eq!(
            file_url(r"D:\my video #1?.mp4"),
            "file:///D:/my%20video%20%231%3F.mp4"
        );
        assert_eq!(file_url(r"C:\100%.mp3"), "file:///C:/100%25.mp3");
        // Bangla name -> UTF-8 percent-encoded.
        let u = file_url("C:\\গান.mp3");
        assert!(u.starts_with("file:///C:/%"));
        assert!(u.ends_with(".mp3"));
        assert_eq!(
            file_url(r"\\server\share\a b.mp4"),
            "file://server/share/a%20b.mp4"
        );
    }

    #[test]
    fn seek_math() {
        assert_eq!(seek_fraction(30.0, 60.0), 0.5);
        assert_eq!(seek_fraction(90.0, 60.0), 1.0);
        assert_eq!(seek_fraction(5.0, 0.0), 0.0);
        assert_eq!(seek_fraction(f64::NAN, 60.0), 0.0);
        assert_eq!(clamp_seek(-5.0, 60.0), 0.0);
        assert_eq!(clamp_seek(90.0, 60.0), 60.0);
        assert_eq!(clamp_seek(30.0, 60.0), 30.0);
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(46.0), "0:46");
    }

    fn cand(browser: isize, root: isize) -> SelCandidate {
        SelCandidate {
            browser,
            root,
            exact_active_tab: false,
            exact_frame: false,
            focus_inside: false,
            same_root: false,
            selection_count: 0,
        }
    }

    #[test]
    fn sel_tabbed_active_tab_wins() {
        // Win11: fg frame=100, tabs 201 (active) + 202, browsers are tabs.
        let mut active = cand(201, 100);
        active.exact_active_tab = true;
        active.same_root = true;
        active.selection_count = 1;
        let mut inactive = cand(202, 100);
        inactive.same_root = true;
        inactive.selection_count = 3;
        assert_eq!(
            decide_candidate(&[inactive, active]),
            SelDecision::Chosen(1)
        );
    }

    #[test]
    fn sel_strict_equality_regression() {
        // v0.1.0 bug: browser (tab child 201) != fg frame (100) never
        // matched. Single tab: same-root unique candidate must be chosen.
        let fg = 100isize;
        let mut only = cand(201, 100);
        only.same_root = true;
        only.selection_count = 1;
        assert_ne!(only.browser, fg); // old predicate failed here
        assert_eq!(decide_candidate(&[only]), SelDecision::Chosen(0));
    }

    #[test]
    fn sel_inactive_tab_rejected_despite_selection() {
        // Active tab has NO selection; inactive has stale selection.
        // selection_count must never pull the decision to the inactive tab.
        let mut active = cand(201, 100);
        active.exact_active_tab = true;
        active.same_root = true;
        active.selection_count = 0;
        let mut inactive = cand(202, 100);
        inactive.same_root = true;
        inactive.selection_count = 5;
        assert_eq!(
            decide_candidate(&[active, inactive]),
            SelDecision::Chosen(0)
        );
    }

    #[test]
    fn sel_two_windows_picks_foreground() {
        // Two Explorer frames; only fg frame's tab is exact/same-root.
        let mut other = cand(301, 300);
        other.selection_count = 2;
        let mut mine = cand(201, 100);
        mine.exact_active_tab = true;
        mine.same_root = true;
        assert_eq!(decide_candidate(&[other, mine]), SelDecision::Chosen(1));
        // No exact tab known: unique same-root still picks fg window.
        mine.exact_active_tab = false;
        assert_eq!(decide_candidate(&[other, mine]), SelDecision::Chosen(1));
    }

    #[test]
    fn sel_ambiguous_same_root_fails_closed() {
        // Two tabs, no active-tab/focus signal: never guess first.
        let mut a = cand(201, 100);
        a.same_root = true;
        a.selection_count = 1;
        let mut b = cand(202, 100);
        b.same_root = true;
        b.selection_count = 1;
        assert_eq!(decide_candidate(&[a, b]), SelDecision::Ambiguous);
        // Focus corroboration uniquely resolves it.
        b.focus_inside = true;
        assert_eq!(decide_candidate(&[a, b]), SelDecision::Chosen(1));
        // Nothing eligible at all.
        assert_eq!(decide_candidate(&[cand(301, 300)]), SelDecision::None);
        assert_eq!(decide_candidate(&[]), SelDecision::None);
    }

    #[test]
    fn sel_empty_active_never_falls_back() {
        // Decision chooses active (empty); caller must stop there, not try
        // the inactive candidate with a selection.
        let mut active = cand(201, 100);
        active.exact_active_tab = true;
        active.same_root = true;
        active.selection_count = 0;
        let mut inactive = cand(202, 100);
        inactive.same_root = true;
        inactive.selection_count = 4;
        let cands = [active, inactive];
        match decide_candidate(&cands) {
            SelDecision::Chosen(i) => assert_eq!(cands[i].selection_count, 0),
            other => panic!("expected active chosen, got {other:?}"),
        }
    }

    #[test]
    fn icon_kind_mapping() {
        assert_eq!(icon_kind(Kind::Video, "mp4"), IconKind::Video);
        assert_eq!(icon_kind(Kind::Pdf, "pdf"), IconKind::Pdf);
        assert_eq!(icon_kind(Kind::Office, "docx"), IconKind::Doc);
        assert_eq!(icon_kind(Kind::Office, "xlsx"), IconKind::Sheet);
        assert_eq!(icon_kind(Kind::Office, "pptx"), IconKind::Slides);
        assert_eq!(icon_kind(Kind::Office, "ods"), IconKind::Sheet);
        assert_eq!(icon_kind(Kind::Zip, "zip"), IconKind::Archive);
        assert_eq!(icon_kind(Kind::Unknown, "xyz"), IconKind::Unknown);
        // Every kind detect_kind can return maps to a real icon.
        for k in [Kind::Image, Kind::Text, Kind::Code, Kind::Markdown, Kind::Zip,
                  Kind::Folder, Kind::Exe, Kind::Video, Kind::Audio, Kind::Pdf,
                  Kind::Office, Kind::Unknown] {
            assert!(IconKind::all().contains(&icon_kind(k, "")));
        }
    }

    #[test]
    fn icon_render_premultiplied_bounded() {
        for kind in IconKind::all() {
            for size in [16u32, 32, 64] {
                let px = render_icon(kind, size);
                assert_eq!(px.len(), (size * size * 4) as usize);
                // Corners transparent (rounded tile), center opaque.
                assert_eq!(px[3], 0, "{kind:?} corner must be transparent");
                let c = ((size / 2 * size + size / 2) * 4) as usize;
                assert!(px[c + 3] > 200, "{kind:?} center must be opaque");
                // Premultiplied: no channel exceeds alpha.
                for p in px.chunks_exact(4) {
                    assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                            "{kind:?} not premultiplied: {p:?}");
                }
                // Glyph present: some near-white pixels inside tile.
                let whites = px.chunks_exact(4)
                    .filter(|p| p[3] > 200 && ((p[0] > 200 && p[1] > 200 && p[2] > 200) || (p[2] > 200 && p[1] > 140 && p[0] < 130)))
                    .count();
                assert!(whites > (size as usize) / 2, "{kind:?} glyph missing at {size}");
            }
        }
        // Distinct categories render distinctly.
        assert_ne!(render_icon(IconKind::Video, 32), render_icon(IconKind::Audio, 32));
        assert_ne!(render_icon(IconKind::Pdf, 32), render_icon(IconKind::Doc, 32));
    }

    #[test]
    fn trim_bgra_crops_transparent_padding() {
        // 8x8, opaque 2x2 at (3,3): crops to 6x6 with 2px padding.
        let mut px = vec![0u8; 8 * 8 * 4];
        for y in 3..5 {
            for x in 3..5 {
                px[(y * 8 + x) * 4 + 3] = 255;
            }
        }
        let (w, h, out) = trim_bgra(8, 8, &px);
        assert_eq!((w, h), (6, 6));
        assert_eq!(out.len(), 6 * 6 * 4);
        // Fully opaque / fully transparent: unchanged.
        let full = vec![255u8; 4 * 4 * 4];
        assert_eq!(trim_bgra(4, 4, &full).0, 4);
        let empty = vec![0u8; 4 * 4 * 4];
        assert_eq!(trim_bgra(4, 4, &empty).0, 4);
        // Opaque white padding with tiny dark glyph: also crops.
        let mut px = vec![255u8; 16 * 16 * 4];
        for y in 7..9 {
            for x in 7..9 {
                let i = (y * 16 + x) * 4;
                px[i] = 0; px[i + 1] = 0; px[i + 2] = 0; px[i + 3] = 255;
            }
        }
        assert_eq!(trim_bgra(16, 16, &px).0, 6);

    }
}
