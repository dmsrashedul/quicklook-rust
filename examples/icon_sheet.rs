//! Dev proof: render all category icons + brand sizes to a PPM sheet.
//! cargo run --example icon_sheet -- /tmp/icons.ppm
use quicklook_rs::{render_icon, IconKind};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "/tmp/icons.ppm".into());
    let kinds = IconKind::all();
    let cell = 128usize;
    let cols = 5usize;
    let rows = (kinds.len() + cols - 1) / cols;
    let (w, h) = (cols * cell, rows * cell + cell);
    // Light + dark halves background to check both themes.
    let mut img = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let c = [238u8, 238, 242];
            img[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&c);
        }
    }
    let blit = |img: &mut Vec<u8>, kind: IconKind, size: u32, ox: usize, oy: usize| {
        let px = render_icon(kind, size);
        for y in 0..size as usize {
            for x in 0..size as usize {
                let p = &px[(y * size as usize + x) * 4..];
                let a = p[3] as f32 / 255.0;
                let i = ((oy + y) * w + (ox + x)) * 3;
                for k in 0..3 {
                    // premultiplied BGRA over bg
                    img[i + k] = (p[2 - k] as f32 + img[i + k] as f32 * (1.0 - a)) as u8;
                }
            }
        }
    };
    for (i, kind) in kinds.iter().enumerate() {
        let (cx, cy) = ((i % cols) * cell, (i / cols) * cell);
        blit(&mut img, *kind, 96, cx + 16, cy + 16);
    }
    // Brand at app-icon sizes row: 16/24/32/48/64/96 (legibility check).
    let y = rows * cell + 16;
    let mut x = 16usize;
    for size in [16u32, 24, 32, 48, 64, 96] {
        blit(&mut img, IconKind::Brand, size, x, y + (96 - size as usize) / 2);
        x += size as usize + 24;
    }
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.extend_from_slice(&img);
    std::fs::write(&out, ppm).unwrap();
    println!("wrote {out}");
}
