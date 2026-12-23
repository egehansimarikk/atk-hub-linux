//! Backdrop behind the glass surfaces.
//!
//! The wallpaper itself stays **sharp** on the window canvas. Slint has no
//! `backdrop-filter: blur`, so a second, pre-blurred copy is computed here and
//! each glass surface (sidebar, cards, drawers) draws its own window-aligned
//! slice of that copy: only the surfaces look frosted, the rest of the
//! wallpaper is untouched.
//!
//! The blurred copy keeps the wallpaper's own colours (no darkening, no highlight
//! clamp); legibility comes from the light tint in `widgets.slint`, not from
//! muddying the image. Everything here is pure pixel work (no device I/O).

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::path::Path;

/// Longest side of the blurred copy; Slint upscales it smoothly.
const MAX_SIDE: u32 = 320;
const BLUR_RADIUS: usize = 7;
const BLUR_PASSES: usize = 3;
/// Only near-white pixels are eased: a blurred copy above this luma is scaled
/// down gently (see [`frost`]) so white text stays legible on bright wallpapers
/// without turning mid-tones muddy.
pub const FROST_SOFT_KNEE: f32 = 215.0;

/// Sharp wallpaper plus the blurred copy used inside glass surfaces.
pub struct Wallpaper {
    pub sharp: Image,
    pub frosted: Image,
    /// Bright behind the page header (see [`bright_top`]): the dark theme then backs its light text.
    pub bright_top: bool,
}

pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// Default wallpaper, compiled into the binary so it is there on a fresh install and when a
/// custom image has gone missing. The same file is offered in the gallery (see [`gallery_dirs`]).
const DEFAULT_WALLPAPER: &[u8] = include_bytes!("../assets/wallpapers/04_night_windowsill_left.jpg");

/// Folders scanned by the gallery: the user's `~/.config/atk-hub-linux/wallpapers/` (next to
/// `config.toml`), then the bundled `ui/assets/wallpapers/` (in the source tree it was built from).
/// The user's folder comes first so that its copy wins when both hold the same file name.
pub fn gallery_dirs(config_dir: &Path) -> Vec<std::path::PathBuf> {
    vec![config_dir.join("wallpapers"), Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/wallpapers")]
}

const IMAGE_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const MAX_GALLERY: usize = 48;

/// Image files (`.png .jpg .jpeg .webp`, case-insensitive) in `dirs`, sorted by name, first
/// occurrence of a name wins, at most [`MAX_GALLERY`]. Missing folders are skipped.
pub fn scan_gallery(dirs: &[std::path::PathBuf]) -> Vec<(String, std::path::PathBuf)> {
    let mut out: Vec<(String, std::path::PathBuf)> = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        let mut files: Vec<std::path::PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
            })
            .collect();
        files.sort();
        for p in files {
            let name = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, p));
            }
        }
    }
    out.truncate(MAX_GALLERY);
    out
}

/// Small preview of an image file for a gallery tile (pixel data only, so it can be built off the UI thread).
pub fn thumbnail(path: &Path) -> Option<Rgba> {
    if std::fs::metadata(path).ok()?.len() > 64 * 1024 * 1024 {
        return None;
    }
    let buf = Image::load_from_path(path).ok()?.to_rgba8()?;
    let src = Rgba { w: buf.width(), h: buf.height(), data: buf.as_bytes().to_vec() };
    if src.w == 0 || src.h == 0 {
        return None;
    }
    Some(downscale(&src, 240))
}

pub fn rgba_to_image(img: &Rgba) -> Image {
    to_image(img)
}

fn luma(px: &[u8]) -> f32 {
    0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32
}

/// The blurred copy for glass surfaces: shrink, blur, and only ease near-white
/// highlights above [`FROST_SOFT_KNEE`]. Mid-tones and colours are untouched.
pub fn frost(src: &Rgba) -> Rgba {
    let mut out = downscale(src, MAX_SIDE);
    for _ in 0..BLUR_PASSES {
        box_blur(&mut out, BLUR_RADIUS);
    }
    for px in out.data.as_chunks_mut::<4>().0.iter_mut() {
        let l = luma(px);
        if l > FROST_SOFT_KNEE {
            // compress 215..255 into 215..235
            let target = FROST_SOFT_KNEE + (l - FROST_SOFT_KNEE) * 0.5;
            let k = target / l;
            for c in &mut px[..3] {
                *c = (*c as f32 * k) as u8;
            }
        }
        px[3] = 255;
    }
    out
}

/// Box-average downscale so that the longest side is at most `max_side`.
fn downscale(src: &Rgba, max_side: u32) -> Rgba {
    let longest = src.w.max(src.h).max(1);
    if longest <= max_side {
        return Rgba { w: src.w, h: src.h, data: src.data.clone() };
    }
    let scale = max_side as f32 / longest as f32;
    let (w, h) = (((src.w as f32 * scale).round() as u32).max(1), ((src.h as f32 * scale).round() as u32).max(1));
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let (y0, y1) = (y * src.h / h, ((y + 1) * src.h / h).max(y * src.h / h + 1).min(src.h));
        for x in 0..w {
            let (x0, x1) = (x * src.w / w, ((x + 1) * src.w / w).max(x * src.w / w + 1).min(src.w));
            let mut acc = [0u32; 3];
            let mut n = 0u32;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let o = ((yy * src.w + xx) * 4) as usize;
                    for i in 0..3 {
                        acc[i] += src.data[o + i] as u32;
                    }
                    n += 1;
                }
            }
            let o = ((y * w + x) * 4) as usize;
            for i in 0..3 {
                data[o + i] = (acc[i] / n.max(1)) as u8;
            }
            data[o + 3] = 255;
        }
    }
    Rgba { w, h, data }
}

/// Separable box blur with edge clamping.
fn box_blur(img: &mut Rgba, radius: usize) {
    let (w, h) = (img.w as usize, img.h as usize);
    let mut tmp = img.data.clone();
    let win = (2 * radius + 1) as u32;
    // horizontal: img -> tmp
    for y in 0..h {
        for ch in 0..3 {
            let at = |x: isize| img.data[(y * w + x.clamp(0, w as isize - 1) as usize) * 4 + ch] as u32;
            let mut sum: u32 = (-(radius as isize)..=radius as isize).map(at).sum();
            for x in 0..w {
                tmp[(y * w + x) * 4 + ch] = (sum / win) as u8;
                sum = sum + at(x as isize + radius as isize + 1) - at(x as isize - radius as isize);
            }
        }
    }
    // vertical: tmp -> img
    for x in 0..w {
        for ch in 0..3 {
            let at = |y: isize| tmp[(y.clamp(0, h as isize - 1) as usize * w + x) * 4 + ch] as u32;
            let mut sum: u32 = (-(radius as isize)..=radius as isize).map(at).sum();
            for y in 0..h {
                img.data[(y * w + x) * 4 + ch] = (sum / win) as u8;
                sum = sum + at(y as isize + radius as isize + 1) - at(y as isize - radius as isize);
            }
        }
    }
}

/// White text needs a backdrop at or below this luma for a 4.5:1 contrast ratio.
const WHITE_TEXT_MAX_LUMA: f32 = 118.0;

/// True when more than a tenth of the upper half, where page headers sit, is too bright for light text.
fn bright_top(img: &Rgba) -> bool {
    let top = &img.data.as_chunks::<4>().0[..(img.w * img.h.div_ceil(2)) as usize];
    top.iter().filter(|p| luma(p.as_slice()) > WHITE_TEXT_MAX_LUMA).count() * 10 > top.len()
}

fn to_image(img: &Rgba) -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(img.w, img.h);
    buf.make_mut_bytes().copy_from_slice(&img.data);
    Image::from_rgba8(buf)
}

pub fn builtin_wallpaper() -> Wallpaper {
    let sharp = Image::load_from_data(DEFAULT_WALLPAPER, Some("jpg")).expect("the bundled wallpaper is a valid jpeg");
    with_frost(sharp).expect("the bundled wallpaper has pixels")
}

fn with_frost(sharp: Image) -> Result<Wallpaper, String> {
    let buf = sharp.to_rgba8().ok_or_else(|| crate::i18n::t!("görsel piksel verisi okunamadı", "could not read the image pixels").to_string())?;
    let src = Rgba { w: buf.width(), h: buf.height(), data: buf.as_bytes().to_vec() };
    if src.w == 0 || src.h == 0 {
        return Err(crate::i18n::t!("görsel boş", "image is empty").into());
    }
    let frosted = frost(&src);
    Ok(Wallpaper { bright_top: bright_top(&frosted), frosted: to_image(&frosted), sharp })
}

/// Load a local image: shown as-is (sharp), plus a blurred copy. Errors are user-facing (Turkish).
pub fn custom_wallpaper(path: &str) -> Result<Wallpaper, String> {
    let p = Path::new(path.trim());
    if path.trim().is_empty() {
        return Err(crate::i18n::t!("görsel yolu boş", "image path is empty").into());
    }
    let meta = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if !meta.is_file() {
        return Err(crate::i18n::t!(format!("{} bir dosya değil", p.display()), format!("{} is not a file", p.display())));
    }
    if meta.len() > 64 * 1024 * 1024 {
        return Err(crate::i18n::t!("görsel 64 MB'tan büyük", "image is larger than 64 MB").into());
    }
    let sharp = Image::load_from_path(p).map_err(|e| crate::i18n::t!(format!("görsel açılamadı: {e:?}"), format!("could not open the image: {e:?}")))?;
    with_frost(sharp)
}

/// Optional user-supplied mouse picture next to config.toml (`mouse-black.png` / `mouse-white.png`).
pub fn user_mouse_image(dir: &Path, white: bool) -> Option<Image> {
    let p = dir.join(if white { "mouse-white.png" } else { "mouse-black.png" });
    if p.is_file() {
        Image::load_from_path(&p).ok()
    } else {
        None
    }
}

/// Clean downscale of a picture to at most `max_h` pixels tall (Lanczos3 on premultiplied alpha,
/// so transparent edges don't bleed dark fringes). Returns `None` if it is already small enough.
pub fn downscale_thumb(img: &Image, max_h: u32) -> Option<Image> {
    let buf = img.to_rgba8()?;
    let (w, h) = (buf.width(), buf.height());
    if h <= max_h || w == 0 {
        return None;
    }
    let mut data = buf.as_bytes().to_vec();
    for p in data.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
    }
    let src = image::RgbaImage::from_raw(w, h, data)?;
    let nw = ((u64::from(w) * u64::from(max_h) + u64::from(h) / 2) / u64::from(h)).max(1) as u32;
    let mut out = image::imageops::resize(&src, nw, max_h, image::imageops::FilterType::Lanczos3);
    for p in out.pixels_mut() {
        let a = u32::from(p[3]);
        for c in &mut p.0[..3] {
            *c = ((u32::from(*c) * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8;
        }
    }
    Some(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(out.as_raw(), nw, max_h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn max_luma(img: &Rgba) -> f32 {
        img.data.as_chunks::<4>().0.iter().map(|p| luma(p)).fold(0.0, f32::max)
    }

    #[test]
    fn default_wallpaper_is_the_bundled_night_windowsill() {
        let w = builtin_wallpaper();
        assert_eq!((w.sharp.size().width, w.sharp.size().height), (1344, 756));
        assert_eq!(w.frosted.size().width, MAX_SIDE);
        assert!(!w.bright_top, "the default keeps the plain dark-theme header");
    }

    #[test]
    fn bright_top_looks_only_at_the_upper_half() {
        let halves = |top: u8, bottom: u8| Rgba { w: 10, h: 10, data: [[top; 200], [bottom; 200]].concat() };
        assert!(bright_top(&halves(255, 0)));
        assert!(!bright_top(&halves(0, 255)));
        assert!(!bright_top(&halves(100, 100)));
    }

    #[test]
    fn gallery_offers_the_default_and_prefers_the_users_copy() {
        let cfg = std::env::temp_dir().join(format!("atk-hub-galdef-{}", std::process::id()));
        let find = || scan_gallery(&gallery_dirs(&cfg)).into_iter().find(|(n, _)| n == "04_night_windowsill_left").map(|(_, p)| p);
        assert!(find().expect("bundled default is listed").starts_with(env!("CARGO_MANIFEST_DIR")));
        // same name in the user's folder: that path is what an existing config.toml points at
        let own = cfg.join("wallpapers/04_night_windowsill_left.jpg");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, b"x").unwrap();
        let got = find();
        std::fs::remove_dir_all(&cfg).unwrap();
        assert_eq!(got, Some(own));
    }

    #[test]
    fn gallery_scan_filters_extensions_and_sorts() {
        let dir = std::env::temp_dir().join(format!("atk-hub-gal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["b.png", "a.JPG", "c.webp", "d.jpeg", "notes.txt", "e.gif"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let got: Vec<String> = scan_gallery(&[dir.clone(), "/nonexistent".into()]).into_iter().map(|(n, _)| n).collect();
        assert_eq!(got, ["a", "b", "c", "d"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frost_keeps_midtones_and_only_eases_near_white() {
        // pure white is eased below 240, but a bright mid-tone (180) is untouched
        let white = frost(&Rgba { w: 64, h: 40, data: vec![255; 64 * 40 * 4] });
        assert!(max_luma(&white) <= 236.0, "white luma {}", max_luma(&white));
        let mid = frost(&Rgba { w: 64, h: 40, data: vec![180; 64 * 40 * 4] });
        assert!((mid.data[0] as i32 - 180).abs() <= 1, "mid-tones must not be clamped");
        let dim = frost(&Rgba { w: 64, h: 40, data: vec![60; 64 * 40 * 4] });
        assert!((dim.data[0] as i32 - 60).abs() <= 1);
    }

    #[test]
    fn frost_shrinks_and_blurs() {
        let (w, h) = (640u32, 400u32);
        let mut data = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 };
                let o = ((y * w + x) * 4) as usize;
                data[o..o + 3].copy_from_slice(&[v, v, v]);
            }
        }
        let out = frost(&Rgba { w, h, data });
        assert_eq!((out.w, out.h), (320, 200), "aspect ratio kept");
        let a = out.data[(100 * out.w as usize + 100) * 4] as i32;
        let b = out.data[(100 * out.w as usize + 101) * 4] as i32;
        assert!((a - b).abs() < 40, "{a} vs {b}");
        assert!(out.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn small_images_are_not_upscaled() {
        let out = frost(&Rgba { w: 4, h: 3, data: vec![100; 4 * 3 * 4] });
        assert_eq!((out.w, out.h), (4, 3));
    }

    #[test]
    fn custom_wallpaper_reports_bad_paths_and_decodes_png() {
        assert!(custom_wallpaper("").is_err());
        assert!(custom_wallpaper("/nonexistent/wall.png").is_err());
        assert!(custom_wallpaper("/tmp").is_err());
        let png = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/mouse-black.png");
        let w = custom_wallpaper(png).expect("bundled png decodes");
        // expected size comes from the file's own IHDR header, so swapping the artwork can't break this
        let bytes = std::fs::read(png).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!((w.sharp.size().width, w.sharp.size().height), (be32(16), be32(20)));
    }

    #[test]
    fn webp_wallpapers_decode() {
        // 2x2 lossless WebP (so the gallery and the Dosya Seç… filter really work for .webp)
        let webp: [u8; 38] = [
            0x52, 0x49, 0x46, 0x46, 0x1e, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c, 0x11, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x40, 0x00, 0x00, 0x07, 0x50, 0x8f, 0x22, 0xd7, 0xa3, 0xff, 0x81, 0x88, 0xe8, 0x7f, 0x00, 0x00,
        ];
        let p = std::env::temp_dir().join(format!("atk-hub-t-{}.webp", std::process::id()));
        std::fs::write(&p, webp).unwrap();
        let r = thumbnail(&p);
        std::fs::remove_file(&p).ok();
        assert!(r.is_some(), "webp must decode");
    }

    #[test]
    fn user_mouse_image_is_optional() {
        assert!(user_mouse_image(Path::new("/nonexistent"), true).is_none());
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        assert!(user_mouse_image(&dir, false).is_some());
    }
}
