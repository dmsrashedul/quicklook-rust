//! Preview loaders. Every loader is RAM-bounded (see lib caps):
//! image decode downscaled, text read capped, zip central-dir only,
//! folder scan capped, exactly one active preview retained by the UI.
#![cfg(windows)]

use quicklook_rs::*;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIBSECTION, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICBitmapTransformRotate0,
    WICBitmapTransformRotate180, WICBitmapTransformRotate270, WICBitmapTransformRotate90,
    WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical,
    WICBitmapTransformOptions,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};

use windows::Win32::UI::Shell::{
    IShellItem, IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};

#[derive(Clone)]
pub struct Bitmap {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>, // premultiplied BGRA
}

pub enum Content {
    Image { bmp: Bitmap, orig_w: u32, orig_h: u32 },
    Text { preview: TextPreview, note: String },
    Rows { rows: Vec<(String, String)> },
    Info { bmp: Option<Bitmap>, rows: Vec<(String, String)>, hex: Vec<String> },
    /// Video/audio: poster thumbnail + metadata; main starts the
    /// IMFMediaEngine player, fallback paints poster+rows with a label.
    Media {
        bmp: Option<Bitmap>,
        rows: Vec<(String, String)>,
        duration: f64,
        vw: u32,
        vh: u32,
    },
    Handler, // PDF/Office: main spawns isolated --preview-host
    Error(String),
}

pub struct Loaded {
    pub path: PathBuf,
    pub kind: Kind,
    pub name: String,
    #[allow(dead_code)]
    pub size: u64,
    pub subtitle: String,
    pub content: Content,
}

impl Loaded {
    pub fn active_bytes(&self) -> usize {
        match &self.content {
            Content::Image { bmp, .. } => bmp.bgra.len(),
            Content::Info { bmp, .. } => bmp.as_ref().map(|b| b.bgra.len()).unwrap_or(0),
            Content::Media { bmp, .. } => bmp.as_ref().map(|b| b.bgra.len()).unwrap_or(0),
            Content::Text { preview, .. } => {
                preview.lines.iter().map(|l| l.len() + 24).sum()
            }
            Content::Rows { rows, .. } => rows.iter().map(|(a, b)| a.len() + b.len() + 48).sum(),
            _ => 0,
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn sta() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

// Thumbnail/icon cache: byte-bounded LRU (proper RAM).
static THUMB_CACHE: Mutex<Option<ByteLru<Bitmap>>> = Mutex::new(None);

pub fn thumb_cache_bytes() -> usize {
    THUMB_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|c| c.bytes())
        .unwrap_or(0)
}

fn cache_key(path: &Path, size: u64, tag: &str) -> String {
    format!("{tag}|{}|{size}", path.display())
}

fn cached_thumb(path: &Path, size: u64, tag: &str) -> Option<Bitmap> {
    let mut g = THUMB_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut()?.get(&cache_key(path, size, tag)).cloned()
}

fn store_thumb(path: &Path, size: u64, tag: &str, bmp: &Bitmap) {
    let mut g = THUMB_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = g.get_or_insert_with(|| ByteLru::new(THUMB_CACHE_ENTRIES, THUMB_CACHE_BYTES));
    cache.insert(cache_key(path, size, tag), bmp.clone(), bmp.bgra.len());
}

/// HBITMAP -> top-down premultiplied BGRA. ONE helper for every shell
/// bitmap: video/audio thumbnail, file/app icon, PDF fallback, exe icon.
///
/// v0.1.2 orientation fix: v0.1.1 read DIBSECTION bmBits directly and
/// flipped by dsBmih.biHeight sign without checking that GetObjectW
/// actually filled a DIBSECTION (return == sizeof(DIBSECTION)). For a
/// plain compatible bitmap dsBmih stays zeroed, biHeight=0 read as
/// "bottom-up", and an upright shell thumbnail was flipped upside down
/// (Rashed PC mp4 poster). Now: GetDIBits with preset dims + negative
/// biHeight first (GDI returns top-down rows whatever the source
/// orientation); DIBSECTION direct read only as fallback with the
/// sizeof proof + biHeight sign + 32bpp/stride checks. Never the
/// zero-dims GetDIBits probe (Spotlight fix-7: returns 0 / E_FAIL).
fn hbitmap_to_bitmap(hbmp: HBITMAP, label: &str) -> Option<Bitmap> {
    unsafe {
        let mut bm: BITMAP = std::mem::zeroed();
        let got_bm = GetObjectW(
            HGDIOBJ(hbmp.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        );
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if got_bm == 0 || w <= 0 || h <= 0 || w > 8192 || h > 8192 {
            crate::diag::log_line(
                "THUMB",
                &format!("label={label} conv=none getobject={got_bm} w={w} h={h}"),
            );
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            return None;
        }
        let (wu, hu) = (w as usize, h as usize);

        // 1) GetDIBits top-down (negative biHeight): orientation-safe.
        let mut bgra = vec![0u8; wu * hu * 4];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = if dc.is_invalid() {
            0
        } else {
            let n = GetDIBits(
                dc,
                hbmp,
                0,
                h as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );
            let _ = ReleaseDC(None, dc);
            n
        };
        if lines == h && bgra.iter().any(|&b| b != 0) {
            normalize_alpha(&mut bgra);
            crate::diag::log_line(
                "THUMB",
                &format!("label={label} conv=getdibits-topdown w={w} h={h}"),
            );
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            return Some(Bitmap {
                w: w as u32,
                h: h as u32,
                bgra,
            });
        }

        // 2) DIBSECTION direct fallback (blank GetDIBits: Wine/some shell
        // paths). Only trusted when GetObjectW filled the whole struct.
        let mut ds: DIBSECTION = std::mem::zeroed();
        let got_ds = GetObjectW(
            HGDIOBJ(hbmp.0),
            std::mem::size_of::<DIBSECTION>() as i32,
            Some(&mut ds as *mut _ as *mut _),
        );
        let result = if got_ds == std::mem::size_of::<DIBSECTION>() as i32 {
            let dbm: BITMAP = ds.dsBm;
            let stride = dbm.bmWidthBytes;
            if dbm.bmBitsPixel == 32 && !dbm.bmBits.is_null() && stride >= w * 4 {
                // dsBmih.biHeight < 0 => top-down; > 0 => bottom-up flip.
                let top_down = ds.dsBmih.biHeight < 0;
                let len = stride as usize * (hu - 1) + wu * 4;
                let src = std::slice::from_raw_parts(dbm.bmBits as *const u8, len);
                let conv = convert_bgra_rows(src, stride as usize, wu, hu, top_down);
                crate::diag::log_line(
                    "THUMB",
                    &format!(
                        "label={label} conv=dibsection w={w} h={h} bi_height={} top_down={top_down} ok={}",
                        ds.dsBmih.biHeight,
                        conv.is_some()
                    ),
                );
                conv.map(|bgra| Bitmap {
                    w: w as u32,
                    h: h as u32,
                    bgra,
                })
            } else {
                None
            }
        } else {
            crate::diag::log_line(
                "THUMB",
                &format!(
                    "label={label} conv=none getdibits_lines={lines} dibsection_got={got_ds} w={w} h={h}"
                ),
            );
            None
        };
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        result
    }
}

pub fn shell_image(path: &Path, px: i32, thumbnail: bool) -> Option<Bitmap> {
    sta();
    unsafe {
        let wpath = wide(&path.to_string_lossy());
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wpath.as_ptr()), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let flags = if thumbnail {
            SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT
        } else {
            SIIGBF_ICONONLY | SIIGBF_RESIZETOFIT
        };
        let hbmp = factory.GetImage(SIZE { cx: px, cy: px }, flags).ok()?;
        let bmp = hbitmap_to_bitmap(hbmp, if thumbnail { "thumbnail" } else { "icon" })?;
        if thumbnail {
            Some(bmp)
        } else {
            // Shell icons: trim transparent padding so the real icon
            // fills the header/body instead of a tiny speck (v0.1.3).
            let (w, h, bgra) = trim_bgra(bmp.w, bmp.h, &bmp.bgra);
            crate::diag::log_line(
                "ICON",
                &format!("shell icon {}x{} -> trimmed {}x{}", bmp.w, bmp.h, w, h),
            );
            if w < 16 || h < 16 {
                // Broken/tiny shell icon (Wine returns 1x1): caller falls
                // back to the professional category tile instead.
                return None;
            }
            Some(Bitmap { w, h, bgra })
        }
    }
}

/// WIC decode, downscaled to decode_target (RAM cap), EXIF orientation.
fn wic_image(path: &Path) -> Result<(Bitmap, u32, u32), String> {
    sta();
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC unavailable ({e})"))?;
        let wpath = wide(&path.to_string_lossy());
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wpath.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|_| "No image codec for this format on this PC".to_string())?;
        let frame = decoder.GetFrame(0).map_err(|e| e.to_string())?;
        let (mut ow, mut oh) = (0u32, 0u32);
        frame.GetSize(&mut ow, &mut oh).map_err(|e| e.to_string())?;
        if ow == 0 || oh == 0 || ow > 100_000 || oh > 100_000 {
            return Err("Invalid image dimensions".into());
        }
        // EXIF orientation (best effort).
        let orientation = exif_orientation(&frame);
        let swap = matches!(orientation, 5 | 6 | 7 | 8);
        let (disp_w, disp_h) = if swap { (oh, ow) } else { (ow, oh) };
        let (tw, th) = decode_target(disp_w, disp_h);

        // Source chain: frame -> flip/rotate -> scaler -> format converter.
        let mut source: IWICBitmapSource = frame.cast().map_err(|e| e.to_string())?;
        if orientation > 1 {
            if let Ok(rotator) = factory.CreateBitmapFlipRotator() {
                // All 8 EXIF orientations, applied exactly once here in
                // the WIC chain (shell thumbnails never get a 2nd flip).
                let opts = match orientation {
                    2 => WICBitmapTransformFlipHorizontal,
                    3 => WICBitmapTransformRotate180,
                    4 => WICBitmapTransformFlipVertical,
                    5 => WICBitmapTransformOptions(
                        WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
                    ),
                    6 => WICBitmapTransformRotate90,
                    7 => WICBitmapTransformOptions(
                        WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
                    ),
                    8 => WICBitmapTransformRotate270,
                    _ => WICBitmapTransformRotate0,
                };
                if rotator.Initialize(&source, opts).is_ok() {
                    if let Ok(s) = rotator.cast::<IWICBitmapSource>() {
                        source = s;
                    }
                }
            }
        }
        if tw != disp_w || th != disp_h {
            let scaler = factory.CreateBitmapScaler().map_err(|e| e.to_string())?;
            scaler
                .Initialize(&source, tw, th, WICBitmapInterpolationModeFant)
                .map_err(|e| e.to_string())?;
            source = scaler.cast().map_err(|e| e.to_string())?;
        }
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| e.to_string())?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| e.to_string())?;
        let (mut fw, mut fh) = (0u32, 0u32);
        converter.GetSize(&mut fw, &mut fh).map_err(|e| e.to_string())?;
        let stride = fw * 4;
        let mut bgra = vec![0u8; (stride * fh) as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| e.to_string())?;
        Ok((Bitmap { w: fw, h: fh, bgra }, disp_w, disp_h))
    }
}

fn exif_orientation(
    frame: &windows::Win32::Graphics::Imaging::IWICBitmapFrameDecode,
) -> u32 {
    unsafe {
        let Ok(reader) = frame.GetMetadataQueryReader() else {
            return 1;
        };
        for query in ["/app1/ifd/{ushort=274}", "/ifd/{ushort=274}"] {
            let wq = wide(query);
            let mut var = windows::core::PROPVARIANT::default();
            if reader
                .GetMetadataByName(PCWSTR(wq.as_ptr()), &mut var)
                .is_ok()
            {
                // VT_UI2 = 18, value in first u16 of the union.
                let raw = &var as *const _ as *const u16;
                let vt = *raw;
                if vt == 18 || vt == 19 {
                    let v = *raw.add(4) as u32;
                    if (1..=8).contains(&v) {
                        return v;
                    }
                }
            }
        }
        1
    }
}

fn read_capped(path: &Path, cap: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; cap];
    let mut filled = 0;
    while filled < cap {
        let n = f.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    let truncated = f.read(&mut [0u8; 1]).map(|n| n > 0).unwrap_or(false);
    Ok((buf, truncated))
}

fn modified_string(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    let Ok(mtime) = meta.modified() else {
        return String::new();
    };
    let secs = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Local-ish date (UTC) yyyy-mm-dd hh:mm; good enough for info card.
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60
    )
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn base_rows(path: &Path, size: u64, kind: Kind) -> Vec<(String, String)> {
    vec![
        ("Type".into(), format!("{} ({})", kind.label(), extension_lower(path))),
        ("Size".into(), format_size(size)),
        ("Modified".into(), modified_string(path)),
        ("Path".into(), path.display().to_string()),
    ]
}

fn folder_preview(path: &Path) -> Content {
    let mut count = 0usize;
    let mut dirs = 0usize;
    let mut total: u64 = 0;
    let mut exts: HashMap<String, usize> = HashMap::new();
    let mut names: Vec<(String, String)> = Vec::new();
    let mut capped = false;
    if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            count += 1;
            if count > FOLDER_SCAN_CAP {
                capped = true;
                break;
            }
            let p = entry.path();
            let is_dir = p.is_dir();
            if is_dir {
                dirs += 1;
            } else {
                total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
                *exts.entry(extension_lower(&p)).or_default() += 1;
            }
            if names.len() < 200 {
                names.push((
                    if is_dir { "[folder]".into() } else { "-".into() },
                    entry.file_name().to_string_lossy().into_owned(),
                ));
            }
        }
    }
    let mut top: Vec<(String, usize)> = exts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    let top_s = top
        .iter()
        .take(5)
        .map(|(e, c)| format!(".{e} ×{c}"))
        .collect::<Vec<_>>()
        .join("  ");
    let mut rows = vec![
        (
            "Items".into(),
            format!(
                "{count}{}  ({dirs} folders)",
                if capped { "+" } else { "" }
            ),
        ),
        ("Files size".into(), format_size(total)),
    ];
    if !top_s.is_empty() {
        rows.push(("Top types".into(), top_s));
    }
    rows.push(("Modified".into(), modified_string(path)));
    rows.push((String::new(), String::new()));
    rows.extend(names);
    Content::Rows { rows }
}

fn zip_preview(path: &Path, size: u64) -> Content {
    let load = || -> Option<ZipPreview> {
        let mut f = std::fs::File::open(path).ok()?;
        let tail_len = size.min(65_557) as usize;
        f.seek(SeekFrom::Start(size - tail_len as u64)).ok()?;
        let mut tail = vec![0u8; tail_len];
        f.read_exact(&mut tail).ok()?;
        let (cd_off, cd_size) = find_eocd(&tail, size)?;
        if cd_size as usize > ZIP_CENTRAL_CAP {
            return None;
        }
        f.seek(SeekFrom::Start(cd_off)).ok()?;
        let mut cd = vec![0u8; cd_size as usize];
        f.read_exact(&mut cd).ok()?;
        Some(parse_zip_central(&cd))
    };
    match load() {
        Some(z) => {
            let mut rows = vec![(
                format!("{} entries", z.total_entries),
                format!(
                    "{} → {} packed",
                    format_size(z.total_size),
                    format_size(z.total_packed)
                ),
            )];
            for e in &z.entries {
                rows.push((
                    if e.is_dir {
                        e.name.clone()
                    } else {
                        e.name.clone()
                    },
                    if e.is_dir {
                        String::new()
                    } else {
                        format_size(e.size)
                    },
                ));
            }
            if z.total_entries > z.entries.len() {
                rows.push((
                    format!("... {} more entries", z.total_entries - z.entries.len()),
                    String::new(),
                ));
            }
            Content::Rows { rows }
        }
        None => Content::Error(
            "Archive listing unavailable (ZIP64 or damaged). Press Enter to open.".into(),
        ),
    }
}

fn exe_rows(path: &Path, size: u64) -> Vec<(String, String)> {
    let mut rows = base_rows(path, size, Kind::Exe);
    // Version info strings (best effort, bounded).
    unsafe {
        use windows::Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
        };
        let wpath = wide(&path.to_string_lossy());
        let mut handle = 0u32;
        let ver_size = GetFileVersionInfoSizeW(PCWSTR(wpath.as_ptr()), Some(&mut handle));
        if ver_size > 0 && ver_size < 4 * 1024 * 1024 {
            let mut buf = vec![0u8; ver_size as usize];
            if GetFileVersionInfoW(
                PCWSTR(wpath.as_ptr()),
                0,
                ver_size,
                buf.as_mut_ptr() as *mut _,
            )
            .is_ok()
            {
                for (label, key) in [
                    ("Product", "ProductName"),
                    ("Version", "FileVersion"),
                    ("Company", "CompanyName"),
                    ("Description", "FileDescription"),
                ] {
                    // Try common language/codepage blocks.
                    for lang in ["040904b0", "040904e4", "000004b0"] {
                        let sub = wide(&format!("\\StringFileInfo\\{lang}\\{key}"));
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        let mut len = 0u32;
                        if VerQueryValueW(
                            buf.as_ptr() as *const _,
                            PCWSTR(sub.as_ptr()),
                            &mut ptr,
                            &mut len,
                        )
                        .as_bool()
                            && !ptr.is_null()
                            && len > 0
                        {
                            let slice =
                                std::slice::from_raw_parts(ptr as *const u16, len as usize);
                            let s = String::from_utf16_lossy(slice)
                                .trim_end_matches('\0')
                                .to_string();
                            if !s.is_empty() {
                                rows.push((label.into(), s));
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    rows
}

fn media_rows(path: &Path, size: u64, kind: Kind) -> (Vec<(String, String)>, f64, u32, u32) {
    let mut rows = base_rows(path, size, kind);
    let (mut duration, mut vw, mut vh) = (0.0f64, 0u32, 0u32);
    sta();
    unsafe {
        let wpath = wide(&path.to_string_lossy());
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(
            PCWSTR(wpath.as_ptr()),
            None,
        ) {
            use windows::Win32::Storage::EnhancedStorage::{
                PKEY_Media_Duration, PKEY_Video_FrameHeight, PKEY_Video_FrameWidth,
            };
            if let Ok(v) = item.GetProperty(&PKEY_Media_Duration) {
                let raw = &v as *const _ as *const u16;
                // VT_UI8 = 21, u64 at offset 8.
                if *raw == 21 {
                    let ticks = *(raw.add(4) as *const u64);
                    duration = ticks as f64 / 10_000_000.0;
                    let dur = format_duration(duration);
                    if !dur.is_empty() {
                        rows.push(("Duration".into(), dur));
                    }
                }
            }
            let dim = |key: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY| {
                item.GetProperty(key).ok().and_then(|v| {
                    let raw = &v as *const _ as *const u16;
                    if *raw == 19 {
                        Some(*(raw.add(4) as *const u32))
                    } else {
                        None
                    }
                })
            };
            if let (Some(w), Some(h)) = (
                dim(&PKEY_Video_FrameWidth),
                dim(&PKEY_Video_FrameHeight),
            ) {
                vw = w;
                vh = h;
                rows.push(("Resolution".into(), format!("{w} × {h}")));
            }
        }
    }
    (rows, duration, vw, vh)
}

pub fn load(path: &Path) -> Loaded {
    let meta = std::fs::metadata(path).ok();
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let kind = detect_kind(path, is_dir);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let mut subtitle = format!("{} · {}", kind.label(), format_size(size));
    if is_dir {
        subtitle = "Folder".into();
    }

    let content = match kind {
        Kind::Image => match wic_image(path) {
            Ok((bmp, ow, oh)) => {
                subtitle = format!("Image · {ow} × {oh} · {}", format_size(size));
                Content::Image {
                    bmp,
                    orig_w: ow,
                    orig_h: oh,
                }
            }
            Err(e) => match shell_image(path, 1024, true) {
                Some(bmp) => Content::Image {
                    orig_w: bmp.w,
                    orig_h: bmp.h,
                    bmp,
                },
                None => Content::Error(format!("{e}. Press Enter to open.")),
            },
        },
        Kind::Text | Kind::Code | Kind::Markdown => match read_capped(path, TEXT_READ_CAP) {
            Ok((bytes, truncated)) => {
                if is_probably_binary(&bytes) {
                    unknown_content(path, size, kind)
                } else {
                    let preview = decode_text(&bytes, truncated);
                    let note = format!(
                        "{} · {} lines{}",
                        preview.encoding,
                        preview.total_lines_seen,
                        if preview.truncated {
                            " · preview truncated (RAM cap)"
                        } else {
                            ""
                        }
                    );
                    subtitle = format!("{} · {}", kind.label(), format_size(size));
                    Content::Text { preview, note }
                }
            }
            Err(e) => Content::Error(format!("Cannot read file ({e})")),
        },
        Kind::Zip => zip_preview(path, size),
        Kind::Folder => folder_preview(path),
        Kind::Exe => {
            let bmp = cached_thumb(path, size, "icon").or_else(|| {
                let b = shell_image(path, 256, false);
                if let Some(b) = &b {
                    store_thumb(path, size, "icon", b);
                }
                b
            });
            Content::Info {
                bmp,
                rows: exe_rows(path, size),
                hex: Vec::new(),
            }
        }
        Kind::Video | Kind::Audio => {
            let bmp = cached_thumb(path, size, "thumb").or_else(|| {
                let b = shell_image(path, 1024, true)
                    .or_else(|| shell_image(path, 256, false));
                if let Some(b) = &b {
                    store_thumb(path, size, "thumb", b);
                }
                b
            });
            let (rows, duration, vw, vh) = media_rows(path, size, kind);
            if duration > 0.0 {
                subtitle = format!(
                    "{} · {} · {}",
                    kind.label(),
                    format_duration(duration),
                    format_size(size)
                );
            }
            Content::Media {
                bmp,
                rows,
                duration,
                vw,
                vh,
            }
        }
        Kind::Pdf | Kind::Office => Content::Handler,
        Kind::Unknown => unknown_content(path, size, kind),
    };

    Loaded {
        path: path.to_path_buf(),
        kind,
        name,
        size,
        subtitle,
        content,
    }
}

fn unknown_content(path: &Path, size: u64, kind: Kind) -> Content {
    let bmp = cached_thumb(path, size, "icon").or_else(|| {
        let b = shell_image(path, 256, false);
        if let Some(b) = &b {
            store_thumb(path, size, "icon", b);
        }
        b
    });
    let hex = read_capped(path, 256)
        .map(|(b, _)| hex_peek(&b, 256))
        .unwrap_or_default();
    Content::Info {
        bmp,
        rows: base_rows(path, size, kind),
        hex,
    }
}

/// Fallback when no IPreviewHandler is registered / host died:
/// large shell thumbnail (PDF first page via shell) + info. Honest label.
pub fn load_handler_fallback(path: &Path) -> Loaded {
    let mut loaded = load_info_only(path);
    if let Content::Info { rows, .. } = &mut loaded.content {
        rows.insert(
            0,
            (
                "Preview".into(),
                "No preview handler registered on this PC — thumbnail only. Enter opens the file."
                    .into(),
            ),
        );
    }
    loaded
}

fn load_info_only(path: &Path) -> Loaded {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let kind = detect_kind(path, false);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bmp = cached_thumb(path, size, "thumb").or_else(|| {
        let b = shell_image(path, 1024, true).or_else(|| shell_image(path, 256, false));
        if let Some(b) = &b {
            store_thumb(path, size, "thumb", b);
        }
        b
    });
    Loaded {
        path: path.to_path_buf(),
        kind,
        name,
        size,
        subtitle: format!("{} · {}", kind.label(), format_size(size)),
        content: Content::Info {
            bmp,
            rows: base_rows(path, size, kind),
            hex: Vec::new(),
        },
    }
}
