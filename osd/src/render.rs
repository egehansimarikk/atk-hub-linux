//! Draws the glass card: static parts once per card as SVG, then cheap per-frame composition.

use crate::{Card, Kind};
use resvg::tiny_skia::{BlendMode, Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Transform};
use resvg::usvg::{self, fontdb};
use std::sync::Arc;
use std::time::Duration;

/// Card size, and the transparent border around it that holds the shadow and the slide (logical px).
const CARD_W: f32 = 300.0;
const CARD_H: f32 = 70.0;
pub const PAD: f32 = 16.0;
pub const SURFACE_W: u32 = (CARD_W + 2.0 * PAD) as u32;
pub const SURFACE_H: u32 = (CARD_H + 2.0 * PAD) as u32;

const TEXT_X: f32 = 68.0;
const TEXT_W: f32 = CARD_W - TEXT_X - 16.0;
const TITLE: (f32, u32) = (17.0, 700); // size, weight
const BODY: (f32, u32) = (12.0, 500);
/// Plasma's default face first: fontdb's idea of plain "sans-serif" can be a Helvetica clone.
const FONTS: &str = "Noto Sans, Inter, sans-serif";
const BAR_X: f32 = 14.0;
const BAR_Y: f32 = CARD_H - 7.0;
const BAR_H: f32 = 2.5;

const FADE_IN: Duration = Duration::from_millis(220);
const FADE_OUT: Duration = Duration::from_millis(260);
const CROSSFADE: Duration = Duration::from_millis(180);
/// From appearing (or the last update) to gone.
const SHOWN: Duration = Duration::from_millis(2450);
const SLIDE: f32 = 14.0;

pub(crate) fn icon_svg(kind: Kind) -> &'static str {
    match kind {
        Kind::Battery => include_str!("../assets/osd-battery.svg"),
        Kind::Dpi => include_str!("../assets/osd-dpi.svg"),
        Kind::Profile => include_str!("../assets/osd-profile.svg"),
        Kind::AutoProfile => include_str!("../assets/osd-auto.svg"),
    }
}

/// Same colours as the badges in `assets/`.
fn accent(kind: Kind) -> (u8, u8, u8) {
    match kind {
        Kind::Battery => (0xF8, 0x71, 0x71),
        Kind::Dpi | Kind::Profile => (0x4C, 0xC9, 0xF0),
        Kind::AutoProfile => (0x34, 0xD3, 0x99),
    }
}

/// Rasterises cards. Holds the system font index, so it is created with the first card.
pub struct Painter {
    opt: usvg::Options<'static>,
}

impl Painter {
    pub fn new() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        Self { opt: usvg::Options { font_family: "sans-serif".into(), fontdb: Arc::new(db), ..Default::default() } }
    }

    /// The whole surface with a fully opaque-in-time card (no fade, no progress bar) at `scale`.
    pub fn card(&self, card: &Card, scale: f32) -> Result<Pixmap, String> {
        let title = self.fit(&card.title, TITLE)?;
        let body = self.fit(&card.body, BODY)?;
        let svg = card_svg(card.kind, &title, &body);
        let tree = usvg::Tree::from_str(&svg, &self.opt).map_err(|e| e.to_string())?;
        let (w, h) = pixel_size(scale);
        let mut out = Pixmap::new(w, h).ok_or("bad OSD size")?;
        resvg::render(&tree, Transform::from_scale(scale, scale), &mut out.as_mut());
        Ok(out)
    }

    /// Width of `s` in logical px. Visible text that measures 0 means there is no usable font.
    fn width(&self, s: &str, font: (f32, u32)) -> Result<f32, String> {
        let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>{}</svg>", text(0.0, 0.0, font, "#fff", s));
        let tree = usvg::Tree::from_str(&svg, &self.opt).map_err(|e| e.to_string())?;
        let w = tree.root().children().first().map_or(0.0, |n| n.abs_bounding_box().width());
        if w <= 0.0 && s.chars().any(char::is_alphanumeric) {
            return Err("no usable font".into());
        }
        Ok(w)
    }

    /// `s`, shortened with "…" when it is wider than the text column.
    fn fit(&self, s: &str, font: (f32, u32)) -> Result<String, String> {
        // free text (profile / process names) is unbounded; nothing near this long can fit
        let chars: Vec<char> = s.chars().take(200).collect();
        let cut = |n: usize| format!("{}…", chars[..n].iter().collect::<String>().trim_end());
        if chars.len() == s.chars().count() && self.width(s, font)? <= TEXT_W {
            return Ok(s.to_string());
        }
        let (mut lo, mut hi) = (0, chars.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if self.width(&cut(mid), font)? <= TEXT_W {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        Ok(cut(lo))
    }
}

pub fn pixel_size(scale: f32) -> (u32, u32) {
    // rounding half up, as wp_fractional_scale_v1 asks for
    let px = |v: u32| (v as f32 * scale + 0.5).floor().max(1.0) as u32;
    (px(SURFACE_W), px(SURFACE_H))
}

/// XML-safe text: markup escaped, characters XML cannot carry dropped.
fn escape(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{FFFE}' | '\u{FFFF}')).collect();
    clean.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn text(x: f32, y: f32, (size, weight): (f32, u32), fill: &str, s: &str) -> String {
    format!("<text x='{x}' y='{y}' font-family='{FONTS}' font-size='{size}' font-weight='{weight}' fill='{fill}'>{}</text>", escape(s))
}

fn card_svg(kind: Kind, title: &str, body: &str) -> String {
    let (w, h) = (CARD_W, CARD_H);
    let (r, g, b) = accent(kind);
    // rounded card outline, used to keep the shadow out from under the translucent fill
    let outline = format!("M14 0H{}A14 14 0 0 1 {w} 14V{}A14 14 0 0 1 {} {h}H14A14 14 0 0 1 0 {}V14A14 14 0 0 1 14 0Z", w - 14.0, h - 14.0, w - 14.0, h - 14.0);
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{SURFACE_W}' height='{SURFACE_H}'>\
         <defs>\
         <linearGradient id='glass' x1='0' y1='0' x2='0' y2='1'><stop offset='0' stop-color='#1E2430' stop-opacity='.74'/><stop offset='1' stop-color='#12161F' stop-opacity='.78'/></linearGradient>\
         <linearGradient id='edge' x1='0' y1='0' x2='0' y2='1'><stop offset='0' stop-color='#fff' stop-opacity='.26'/><stop offset='1' stop-color='#fff' stop-opacity='.10'/></linearGradient>\
         <filter id='blur' x='-20%' y='-50%' width='140%' height='200%'><feGaussianBlur stdDeviation='5'/></filter>\
         <clipPath id='outside'><path clip-rule='evenodd' d='M-{PAD} -{PAD}H{}V{}H-{PAD}Z{outline}'/></clipPath>\
         </defs>\
         <g transform='translate({PAD} {PAD})'>\
         <g clip-path='url(#outside)'><rect y='3' width='{w}' height='{h}' rx='14' fill='#000' fill-opacity='.42' filter='url(#blur)'/></g>\
         <path d='{outline}' fill='url(#glass)'/>\
         <rect x='.5' y='.5' width='{}' height='{}' rx='13.5' fill='none' stroke='url(#edge)'/>\
         <g transform='translate(14 12) scale(.625)'>{}</g>\
         {}{}\
         <rect x='{BAR_X}' y='{BAR_Y}' width='{}' height='{BAR_H}' rx='{}' fill='rgb({r},{g},{b})' fill-opacity='.16'/>\
         </g></svg>",
        w + PAD,
        h + PAD,
        w - 1.0,
        h - 1.0,
        icon_svg(kind),
        text(TEXT_X, 31.0, TITLE, "#FFFFFF", title),
        text(TEXT_X, 50.0, BODY, "#CBD3E1", body),
        w - 2.0 * BAR_X,
        BAR_H / 2.0,
    )
}

/// Where the animation stands `t` after the card on screen was set.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Phase {
    /// 0 hidden .. 1 fully shown (opacity and slide)
    visible: f32,
    /// share of the progress bar left
    bar: f32,
    /// blend from the previous card to this one
    cross: f32,
}

fn ease_out(x: f32) -> f32 {
    1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3)
}

/// `from`: visibility at the moment the card was set, so an update never jumps.
fn phase(t: Duration, from: f32) -> Phase {
    let ratio = |a: Duration, b: Duration| a.as_secs_f32() / b.as_secs_f32();
    let hold_end = SHOWN - FADE_OUT;
    let visible = if t < hold_end {
        from + (1.0 - from) * ease_out(ratio(t, FADE_IN))
    } else {
        1.0 - ratio(t - hold_end, FADE_OUT).min(1.0).powi(2)
    };
    Phase { visible, bar: 1.0 - ratio(t, hold_end).min(1.0), cross: ease_out(ratio(t, CROSSFADE)) }
}

/// The card on screen, animated. Time is the caller's: `t` is the time since the last [`Self::update`].
pub struct Scene {
    kind: Kind,
    now: Pixmap,
    /// what was on screen before, fading out underneath
    before: Option<Pixmap>,
    from: f32,
    scale: f32,
}

impl Scene {
    pub fn new(kind: Kind, card: Pixmap, scale: f32) -> Self {
        Self { kind, now: card, before: None, from: 0.0, scale }
    }

    /// Replace the card in place: cross-fades, and restarts the time on screen.
    pub fn update(&mut self, kind: Kind, card: Pixmap, t: Duration) {
        let p = phase(t, self.from);
        let mut shown = Pixmap::new(self.now.width(), self.now.height()).expect("same size as an existing pixmap");
        self.blend(&mut shown, p.cross, 1.0, Transform::identity());
        (self.kind, self.now, self.before, self.from) = (kind, card, Some(shown), p.visible);
    }

    /// Same card at another output scale; the animation carries on.
    pub fn rescale(&mut self, card: Pixmap, scale: f32) {
        (self.now, self.before, self.scale) = (card, None, scale);
    }

    pub fn finished(t: Duration) -> bool {
        t >= SHOWN
    }

    fn blend(&self, out: &mut Pixmap, cross: f32, opacity: f32, at: Transform) {
        // premultiplied a·(1-k) + b·k
        let mut add = |p: &Pixmap, o: f32| {
            let paint = PixmapPaint { opacity: o, blend_mode: BlendMode::Plus, quality: FilterQuality::Bilinear };
            out.draw_pixmap(0, 0, p.as_ref(), &paint, at, None);
        };
        match &self.before {
            Some(b) if cross < 1.0 => {
                add(b, opacity * (1.0 - cross));
                add(&self.now, opacity * cross);
            }
            _ => add(&self.now, opacity),
        }
    }

    /// Premultiplied RGBA frame.
    pub fn frame(&self, t: Duration) -> Pixmap {
        let p = phase(t, self.from);
        let mut out = Pixmap::new(self.now.width(), self.now.height()).expect("same size as an existing pixmap");
        let shift = (1.0 - p.visible) * SLIDE;
        self.blend(&mut out, p.cross, p.visible, Transform::from_translate(0.0, shift * self.scale));
        let len = (CARD_W - 2.0 * BAR_X) * p.bar;
        if let Some(bar) = Rect::from_xywh(PAD + BAR_X, PAD + BAR_Y + shift, len, BAR_H).filter(|_| len >= BAR_H) {
            let (r, g, b) = accent(self.kind);
            let mut paint = Paint { anti_alias: true, ..Default::default() };
            paint.set_color(Color::from_rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 0.95 * p.visible).unwrap_or(Color::WHITE));
            out.fill_path(&pill(bar), &paint, FillRule::Winding, Transform::from_scale(self.scale, self.scale), None);
        }
        out
    }
}

/// A bar with fully rounded ends.
fn pill(r: Rect) -> resvg::tiny_skia::Path {
    let rad = r.height() / 2.0;
    let mut p = PathBuilder::new();
    p.push_circle(r.left() + rad, r.top() + rad, rad);
    p.push_circle(r.right() - rad, r.top() + rad, rad);
    if let Some(mid) = Rect::from_ltrb(r.left() + rad, r.top(), r.right() - rad, r.bottom()) {
        p.push_rect(mid);
    }
    p.finish().expect("two circles are never empty")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn it_fades_in_holds_and_fades_out() {
        assert_eq!(phase(MS(0), 0.0).visible, 0.0);
        assert_eq!(phase(MS(1000), 0.0).visible, 1.0);
        assert_eq!(phase(SHOWN, 0.0), Phase { visible: 0.0, bar: 0.0, cross: 1.0 });
        assert!(!Scene::finished(MS(2200)) && Scene::finished(MS(2500)));
        let mut last = 1.1;
        for t in (0..2500).step_by(50) {
            let bar = phase(MS(t), 0.0).bar;
            assert!(bar <= last, "the bar only shrinks");
            last = bar;
        }
    }

    #[test]
    fn an_update_continues_from_the_visibility_on_screen() {
        let leaving = phase(MS(2400), 0.0).visible;
        assert!(leaving > 0.0 && leaving < 1.0);
        assert_eq!(phase(MS(0), leaving).visible, leaving);
        assert_eq!(phase(MS(1000), leaving).visible, 1.0);
    }

    #[test]
    fn free_text_is_safe_in_svg() {
        assert_eq!(escape("a<b>&\u{1}\nc"), "a&lt;b&gt;&amp;c");
        let svg = card_svg(Kind::Dpi, "<&>", "]]> \u{0}");
        assert!(usvg::Tree::from_str(&svg, &usvg::Options::default()).is_ok());
    }

    #[test]
    fn the_glass_is_translucent_and_the_corners_are_clear() {
        // shapes only: test machines may have no fonts
        let tree = usvg::Tree::from_str(&card_svg(Kind::Dpi, "", ""), &usvg::Options::default()).unwrap();
        for scale in [1.0, 1.25, 2.0] {
            let (w, h) = pixel_size(scale);
            let mut card = Pixmap::new(w, h).unwrap();
            resvg::render(&tree, Transform::from_scale(scale, scale), &mut card.as_mut());
            let scene = Scene::new(Kind::Dpi, card, scale);
            let f = scene.frame(MS(1000));
            let alpha = |x: f32, y: f32| f.pixel((x * scale) as u32, (y * scale) as u32).unwrap().alpha() as f32 / 255.0;
            let glass = alpha(PAD + 200.0, PAD + 35.0);
            assert!((0.72..=0.785).contains(&glass), "{glass}");
            assert!(alpha(0.0, 0.0) < 0.02);
            assert_eq!(scene.frame(MS(0)).data().iter().max(), Some(&0), "starts invisible");
        }
    }

    #[test]
    fn long_text_is_shortened_to_the_column() {
        let p = Painter::new();
        if p.width("x", BODY).is_err() {
            return; // no fonts here
        }
        let long = p.fit(&"Çok uzun bir profil adı ".repeat(40), TITLE).unwrap();
        assert!(long.ends_with('…') && p.width(&long, TITLE).unwrap() <= TEXT_W, "{long}");
        assert_eq!(p.fit("1400 DPI", TITLE).unwrap(), "1400 DPI");
    }
}
