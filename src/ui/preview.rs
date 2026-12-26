//! `notify-rs preview out.png`: the panel (or toasts) with sample content, no
//! compositor needed. Handy for checking fonts and scaling.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use super::paint::Painter;
use super::panel::{self, Art, Frame, MediaView, PanelState};
use crate::gfx::canvas::{Canvas, Color};
use crate::gfx::png_write::canvas_png;
use crate::gfx::text::Fonts;
use crate::model::Theme;
use crate::notify::{Notification, Toast, Urgency};

pub const HELP: &str = "    notify-rs preview OUT.png [--scale N] [--theme default|retro|retrodark] [--page N] [--empty] [--no-media] [--toasts] [--hover ID]
                                   draw the panel with sample content to a PNG
    notify-rs fonts                which font files are used, and which face draws what
";

/// `notify-rs fonts`: the font chain and what a few characters resolve to.
pub fn fonts() -> ExitCode {
    let (mut fonts, report) = match Fonts::system_with_report() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("notify-rs: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("fonts, in order of preference (the first one that has a character draws it):");
    for line in &report {
        println!("  {line}");
    }
    println!("\nwho draws what:");
    let samples = [
        ('A', "Latin"),
        ('1', "digit"),
        ('あ', "hiragana"),
        ('カ', "katakana"),
        ('透', "kanji"),
        ('한', "hangul"),
        ('\u{f009a}', "bell icon"),
        ('\u{f116b}', "bell with badge icon"),
        ('\u{f009b}', "bell off icon"),
    ];
    for style in [crate::gfx::text::Style::Regular, crate::gfx::text::Style::Bold] {
        for (ch, what) in samples {
            let who = fonts.which(style, ch).unwrap_or_else(|| "NOTHING: this character will not be drawn".into());
            println!("  {:<7} {ch:?} {what:<22} {who}", format!("{style:?}").to_lowercase());
        }
    }
    ExitCode::SUCCESS
}

pub fn sample(id: u32, app: &str, summary: &str, body: &str, secs_ago: i64) -> Notification {
    Notification {
        id,
        app_name: app.into(),
        app_icon: String::new(),
        summary: summary.into(),
        body: body.into(),
        actions: vec![],
        urgency: Urgency::Normal,
        category: String::new(),
        desktop_entry: String::new(),
        image: None,
        image_path: None,
        resident: false,
        transient: false,
        progress: None,
        sync_tag: None,
        timeout: None,
        created_unix: crate::service::now_unix() - secs_ago,
        toast: Toast::Hidden,
    }
}

pub fn sample_items() -> Vec<Notification> {
    let mut v = vec![
        {
            let mut n = sample(5, "Signal", "Mika", "夜ご飯、何にする？ I was thinking ramen near the station, but the one on the corner has a queue again.", 40);
            n.actions = vec![("default".into(), "Open".into()), ("reply".into(), "Reply".into()), ("mark".into(), "Mark as read".into())];
            n
        },
        {
            let mut n = sample(4, "Updates", "Download finished", "nixos-unstable-small.iso", 7 * 60);
            n.progress = Some(100);
            n
        },
        {
            let mut n = sample(3, "Battery", "Battery low", "12% remaining. Plug in the charger.", 3 * 3600);
            n.urgency = Urgency::Critical;
            n
        },
        sample(2, "calendar", "Standup in 10 minutes", "", 26 * 3600),
        sample(1, "Firefox", "A very long notification title that cannot possibly fit on a single line of this card", "short body", 3 * 86400),
    ];
    v.sort_by_key(|n| std::cmp::Reverse(n.id));
    v
}

pub fn sample_media(fonts_scale: f32) -> MediaView {
    let dev = (76.0 * fonts_scale).round() as usize;
    let mut px = vec![0u8; dev * dev * 4];
    for y in 0..dev {
        for x in 0..dev {
            let (fx, fy) = (x as f32 / dev as f32, y as f32 / dev as f32);
            let i = (y * dev + x) * 4;
            px[i] = (60.0 + 150.0 * fx) as u8;
            px[i + 1] = (40.0 + 90.0 * fy) as u8;
            px[i + 2] = (120.0 + 100.0 * (1.0 - fx)) as u8;
            px[i + 3] = 255;
        }
    }
    MediaView {
        identity: "LibreWolf".into(),
        playing: true,
        title: "夜に駆ける".into(),
        artist: "YOASOBI".into(),
        album: "THE BOOK".into(),
        position_us: 83_000_000,
        length_us: 259_000_000,
        volume: 0.64,
        muted: false,
        can_seek: true,
        art: Some(Art { dev, px: Arc::new(px) }),
    }
}

pub fn render_panel(fonts: &mut Fonts, st: &PanelState, scale: f32) -> (Canvas, Frame) {
    render_panel_themed(fonts, st, scale, Theme::Default)
}

pub fn render_panel_themed(fonts: &mut Fonts, st: &PanelState, scale: f32, theme: Theme) -> (Canvas, Frame) {
    let measure = {
        let mut p = Painter::new(None, scale, fonts).themed(theme);
        panel::draw_panel(&mut p, st)
    };
    let mut cv = Canvas::new((measure.w * scale).ceil() as usize, (measure.h * scale).ceil() as usize);
    let f = {
        let mut p = Painter::new(Some(&mut cv), scale, fonts).themed(theme);
        panel::draw_panel(&mut p, st)
    };
    (cv, f)
}

/// Draw toasts into a canvas of the right size.
pub fn render_toasts(fonts: &mut Fonts, toasts: &[&Notification], hover: Option<&panel::HitId>, images: panel::Images, scale: f32, theme: Theme) -> (Canvas, Frame) {
    let now = crate::service::now_unix();
    let measure = panel::draw_toasts(&mut Painter::new(None, scale, fonts).themed(theme), toasts, now, hover, None, images);
    let mut cv = Canvas::new((measure.w * scale).ceil() as usize, (measure.h * scale).ceil() as usize);
    let f = panel::draw_toasts(&mut Painter::new(Some(&mut cv), scale, fonts).themed(theme), toasts, now, hover, None, images);
    (cv, f)
}

pub fn run(args: &[String]) -> ExitCode {
    let Some(out) = args.get(1).filter(|a| !a.starts_with("--")) else {
        eprintln!("notify-rs: preview needs an output file, e.g. `notify-rs preview panel.png`");
        return ExitCode::from(2);
    };
    let has = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1));
    let scale: f32 = value("--scale").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let theme = match value("--theme").map(|v| Theme::parse(v)) {
        None => Theme::Default,
        Some(Some(t)) => t,
        Some(None) => {
            eprintln!("notify-rs: --theme expects default, retro or retrodark");
            return ExitCode::from(2);
        }
    };
    let mut fonts = match Fonts::system() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("notify-rs: {e}");
            return ExitCode::FAILURE;
        }
    };
    let items = if has("--empty") { Vec::new() } else { sample_items() };
    let refs: Vec<&Notification> = items.iter().collect();
    let media = sample_media(scale);
    let images = |_: &Notification, _: usize| None;
    let hover = match value("--hover").map(String::as_str) {
        Some("play") => Some(panel::HitId::PlayPause),
        Some("seek") => Some(panel::HitId::Seek),
        Some("dnd") => Some(panel::HitId::Dnd),
        Some("item") => Some(panel::HitId::Item(5)),
        Some("close") => Some(panel::HitId::Close(5)),
        Some("action") => Some(panel::HitId::Action(5, "reply".into())),
        _ => None,
    };
    let cv = if has("--toasts") {
        let toasts: Vec<&Notification> = refs.iter().take(3).copied().collect();
        render_toasts(&mut fonts, &toasts, hover.as_ref(), &images, scale, theme).0
    } else {
        let st = PanelState {
            media: if has("--no-media") { None } else { Some(&media) },
            items: &refs,
            dnd: has("--dnd"),
            now_unix: crate::service::now_unix(),
            hover: hover.as_ref(),
            pressed: None,
            drag: None,
            page: value("--page").and_then(|v| v.parse::<usize>().ok()).map(|n| n.saturating_sub(1)).unwrap_or(0),
            max_card_h: value("--max-height").and_then(|v| v.parse().ok()).unwrap_or(10_000.0),
            images: &images,
        };
        render_panel_themed(&mut fonts, &st, scale, theme).0
    };
    let t = Instant::now();
    let png = canvas_png(&cv, Some(Color::rgb(0x45, 0x4b, 0x5c)));
    match std::fs::write(out, png) {
        Ok(()) => {
            eprintln!("wrote {out} ({}x{}, {} ms to encode)", cv.w, cv.h, t.elapsed().as_millis());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("notify-rs: cannot write {out}: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything outside the card must stay fully transparent: no drop shadow.
    fn assert_no_shadow(cv: &Canvas, card: super::super::paint::R, scale: f32, what: &str) {
        let (x0, y0) = ((card.x * scale).floor() as usize, (card.y * scale).floor() as usize);
        let (x1, y1) = ((card.right() * scale).ceil() as usize, (card.bottom() * scale).ceil() as usize);
        let mut dirty = 0;
        for y in 0..cv.h {
            for x in 0..cv.w {
                let outside = x < x0 || x >= x1 || y < y0 || y >= y1;
                if outside && cv.pixel(x, y) >> 24 != 0 {
                    dirty += 1;
                }
            }
        }
        assert_eq!(dirty, 0, "{what} at scale {scale}: {dirty} pixels outside the card are not transparent");
        // and the card itself is drawn: its centre is opaque-ish
        let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
        assert!(cv.pixel(cx, cy) >> 24 > 200, "{what}: card body missing");
    }

    #[test]
    fn card_and_toasts_have_no_shadow() {
        let Ok(mut fonts) = Fonts::system() else { return };
        let items = sample_items();
        let refs: Vec<&Notification> = items.iter().collect();
        let media = sample_media(1.0);
        let images = |_: &Notification, _: usize| None;
        for scale in [1.0f32, 2.0] {
            let st = PanelState {
                media: Some(&media),
                items: &refs,
                dnd: false,
                now_unix: crate::service::now_unix(),
                hover: None,
                pressed: None,
                drag: None,
                page: 0,
                max_card_h: 10_000.0,
                images: &images,
            };
            let (cv, f) = render_panel(&mut fonts, &st, scale);
            assert_no_shadow(&cv, f.card.expect("card rect"), scale, "panel");

            let toasts: Vec<&Notification> = refs.iter().take(1).copied().collect();
            let m = panel::draw_toasts(&mut Painter::new(None, scale, &mut fonts), &toasts, crate::service::now_unix(), None, None, &images);
            let mut cv = Canvas::new((m.w * scale).ceil() as usize, (m.h * scale).ceil() as usize);
            let f = panel::draw_toasts(&mut Painter::new(Some(&mut cv), scale, &mut fonts), &toasts, crate::service::now_unix(), None, None, &images);
            assert_no_shadow(&cv, f.card.expect("toast rect"), scale, "toast");
        }
    }

    // ---- themes

    type Hover<'a> = Option<&'a panel::HitId>;

    fn render(fonts: &mut Fonts, theme: Theme, scale: f32, media: bool, items: bool, hover: Hover, pressed: Hover) -> (Canvas, Frame) {
        let all = sample_items();
        let refs: Vec<&Notification> = if items { all.iter().collect() } else { Vec::new() };
        let m = sample_media(scale);
        let images = |_: &Notification, _: usize| None;
        let st = PanelState {
            media: media.then_some(&m),
            items: &refs,
            dnd: false,
            now_unix: crate::service::now_unix(),
            hover,
            pressed,
            drag: None,
            page: 0,
            max_card_h: 10_000.0,
            images: &images,
        };
        render_panel_themed(fonts, &st, scale, theme)
    }

    /// Switching themes must never move anything: hit rectangles, sizes and
    /// scroll limits come out identical, so clicks land the same in all of them.
    #[test]
    fn all_themes_lay_out_identically() {
        let Ok(mut fonts) = Fonts::system() else { return };
        for scale in [1.0f32, 1.5, 2.0] {
            for (media, items) in [(true, true), (true, false), (false, true), (false, false)] {
                for hover in [None, Some(panel::HitId::PlayPause), Some(panel::HitId::Close(5)), Some(panel::HitId::Dnd)] {
                    let a = render(&mut fonts, Theme::Default, scale, media, items, hover.as_ref(), None).1;
                    for theme in [Theme::Retro, Theme::RetroDark] {
                        let b = render(&mut fonts, theme, scale, media, items, hover.as_ref(), None).1;
                        assert_eq!(format!("{a:?}"), format!("{b:?}"), "{theme:?}: scale {scale} media {media} items {items} hover {hover:?}");
                    }
                }
            }
        }
    }

    /// Whole device pixels of the card, as the retro theme snaps them.
    fn card_px(card: super::super::paint::R, scale: f32) -> (usize, usize, usize, usize) {
        let r = |v: f32| (v * scale).round() as usize;
        (r(card.x), r(card.y), r(card.right()), r(card.bottom()))
    }

    /// Both retro looks: the gray one and the dark one.
    fn retros() -> [(Theme, &'static super::super::paint::Pal); 2] {
        use super::super::paint::{RETRO, RETRODARK};
        [(Theme::Retro, &RETRO), (Theme::RetroDark, &RETRODARK)]
    }

    #[test]
    fn retro_is_square_flat_opaque_and_bevelled() {
        use super::super::paint::DEFAULT;
        let Ok(mut fonts) = Fonts::system() else { return };
        for (theme, pal) in retros() {
            for scale in [1.0f32, 1.25, 2.0] {
                let (cv, f) = render(&mut fonts, theme, scale, true, true, None, None);
                let card = f.card.expect("card");
                assert_no_shadow(&cv, card, scale, "retro panel");
                let (x0, y0, x1, y1) = card_px(card, scale);
                // no soft corners, no gaps: every pixel of the card is fully opaque
                for y in y0..y1 {
                    for x in x0..x1 {
                        assert_eq!(cv.pixel(x, y) >> 24, 255, "scale {scale}: pixel {x},{y} is not opaque");
                    }
                }
                // a black outline, then light on the top left and dark on the bottom right
                let bw = (scale.round() as usize).max(1);
                for (x, y) in [(x0, y0), (x1 - 1, y1 - 1), (x1 - 1, y0), (x0, y1 - 1)] {
                    assert_eq!(cv.pixel(x, y), pal.outline.0, "{theme:?}: outline at {x},{y}, scale {scale}");
                }
                assert_eq!(cv.pixel(x0 + bw, y0 + bw), pal.hi.0, "{theme:?}: light top-left edge, scale {scale}");
                assert_eq!(cv.pixel(x1 - 1 - bw, y1 - 1 - bw), pal.lo.0, "{theme:?}: dark bottom-right edge, scale {scale}");
                assert_eq!(cv.pixel(x0 + 2 * bw + 6, y0 + 2 * bw + 6), pal.panel_bg.0, "{theme:?}: then the flat face");

                // the default theme really is different here (rounded, so the corner is see-through)
                let (cv, f) = render(&mut fonts, Theme::Default, scale, true, true, None, None);
                let (x0, y0, ..) = card_px(f.card.unwrap(), scale);
                assert!(cv.pixel(x0, y0) >> 24 < 255, "default corner is rounded");
                assert_ne!(DEFAULT.panel_bg, pal.panel_bg);
            }
        }
    }

    #[test]
    fn retro_toasts_are_square_and_opaque_too() {
        let Ok(mut fonts) = Fonts::system() else { return };
        let all = sample_items();
        let one: Vec<&Notification> = all.iter().take(1).collect();
        let images = |_: &Notification, _: usize| None;
        for (theme, pal) in retros() {
            for scale in [1.0f32, 2.0] {
                let (cv, f) = render_toasts(&mut fonts, &one, None, &images, scale, theme);
                let card = f.card.expect("toast card");
                assert_no_shadow(&cv, card, scale, "retro toast");
                let (x0, y0, x1, y1) = card_px(card, scale);
                for y in y0..y1 {
                    for x in x0..x1 {
                        assert_eq!(cv.pixel(x, y) >> 24, 255, "scale {scale}: toast pixel {x},{y}");
                    }
                }
                let bw = (scale.round() as usize).max(1);
                assert_eq!(cv.pixel(x0, y0), pal.outline.0, "{theme:?}");
                assert_eq!(cv.pixel(x0 + bw, y0 + bw), pal.hi.0, "{theme:?}");
                assert_eq!(cv.pixel(x1 - 1 - bw, y1 - 1 - bw), pal.lo.0, "{theme:?}");
            }
        }
    }

    /// A pressed button is drawn sunken: the light and dark edges swap.
    #[test]
    fn retro_buttons_sink_when_pressed() {
        let Ok(mut fonts) = Fonts::system() else { return };
        for (theme, pal) in retros() {
            for scale in [1.0f32, 2.0] {
                let id = panel::HitId::Clear;
                let (up, f) = render(&mut fonts, theme, scale, true, true, None, None);
                let r = f.hits.iter().find(|h| h.id == id).expect("the Clear button").r;
                let (x0, y0, x1, y1) = card_px(r, scale);
                let bw = (scale.round() as usize).max(1);
                assert_eq!(up.pixel(x0, y0), pal.outline.0, "{theme:?}: outline");
                assert_eq!(up.pixel(x0 + bw, y0 + bw), pal.hi.0, "{theme:?}: raised: light top-left");
                assert_eq!(up.pixel(x1 - 1 - bw, y1 - 1 - bw), pal.lo.0, "{theme:?}: raised: dark bottom-right");
                let (down, _) = render(&mut fonts, theme, scale, true, true, Some(&id), Some(&id));
                assert_eq!(down.pixel(x1 - 1 - bw, y1 - 1 - bw), pal.hi.0, "{theme:?}: pressed: light bottom-right");
                assert_eq!(down.pixel(x0 + bw, y0 + bw), pal.lo.0, "{theme:?}: pressed: dark top-left");
            }
        }
    }

    /// WCAG contrast ratio of two opaque colours.
    fn contrast(a: crate::gfx::canvas::Color, b: crate::gfx::canvas::Color) -> f64 {
        let lum = |c: crate::gfx::canvas::Color| {
            let ch = |v: u32| {
                let v = v as f64 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * ch(c.r() as u32) + 0.7152 * ch(c.g() as u32) + 0.0722 * ch(c.b() as u32)
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// retrodark is the retro look on #282C34: that is the colour of the panel, the cards and
    /// every button face, and everything written on it stays easy to read.
    #[test]
    fn retrodark_is_built_on_282c34_and_stays_readable() {
        use super::super::paint::RETRODARK as P;
        use crate::gfx::canvas::Color;
        let base = Color::rgb(0x28, 0x2c, 0x34);
        for face in [P.panel_bg, P.card, P.control, P.knob] {
            assert_eq!(face, base);
        }
        let Ok(mut fonts) = Fonts::system() else { return };
        for scale in [1.0f32, 2.0] {
            let (cv, f) = render(&mut fonts, Theme::RetroDark, scale, true, true, None, None);
            let (x0, y0, ..) = card_px(f.card.unwrap(), scale);
            let bw = (scale.round() as usize).max(1);
            assert_eq!(cv.pixel(x0 + 2 * bw + 6, y0 + 2 * bw + 6), base.0, "the panel really is #282C34");
        }
        for (name, text) in [("text", P.text), ("text2", P.text2), ("text3", P.text3)] {
            for (on, bg) in [("panel", P.panel_bg), ("hovered card", P.card_hover), ("hovered button", P.control_hover)] {
                let c = contrast(text, bg);
                assert!(c >= 4.5, "{name} on a {on}: {c:.2}:1");
            }
        }
        assert!(contrast(P.active_fg, P.active_bg) >= 4.5, "the toggled-on pill");
        assert!(contrast(P.fill, P.track) >= 3.0, "the slider fill shows against its trough");
        assert!(contrast(P.critical, P.panel_bg) >= 3.0, "the critical stripe");
        assert!(contrast(P.hi, P.panel_bg) > 1.5 && contrast(P.lo, P.outline) >= 1.0, "bevel edges differ from the face");
    }

    // ---- pages

    fn many(n: u32) -> Vec<Notification> {
        (1..=n).rev().map(|i| sample(i, "app", &format!("note {i}"), "some body text", 60 * i as i64)).collect()
    }

    fn paged(fonts: &mut Fonts, theme: Theme, items: &[Notification], page: usize, max_h: f32) -> (Canvas, Frame) {
        let refs: Vec<&Notification> = items.iter().collect();
        let m = sample_media(1.0);
        let images = |_: &Notification, _: usize| None;
        let st = PanelState {
            media: Some(&m),
            items: &refs,
            dnd: false,
            now_unix: crate::service::now_unix(),
            hover: None,
            pressed: None,
            drag: None,
            page,
            max_card_h: max_h,
            images: &images,
        };
        render_panel_themed(fonts, &st, 1.0, theme)
    }

    fn shown(f: &Frame) -> Vec<u32> {
        f.hits.iter().filter_map(|h| if let panel::HitId::Item(i) = h.id { Some(i) } else { None }).collect()
    }

    fn has(f: &Frame, id: panel::HitId) -> bool {
        f.hits.iter().any(|h| h.id == id)
    }

    #[test]
    fn three_notifications_per_page_and_a_pager_only_when_there_are_more() {
        use panel::HitId::*;
        let Ok(mut fonts) = Fonts::system() else { return };
        for n in 0..=3 {
            let f = paged(&mut fonts, Theme::Default, &many(n), 0, 10_000.0).1;
            assert_eq!(f.pages, (n > 0) as usize, "{n} notifications");
            assert_eq!(shown(&f).len(), n as usize);
            assert!(!has(&f, PagePrev) && !has(&f, PageNext) && !has(&f, PageDot(0)), "no pager for {n}");
        }
        let four = many(4);
        let (a, b) = (paged(&mut fonts, Theme::Default, &four, 0, 10_000.0).1, paged(&mut fonts, Theme::Default, &four, 1, 10_000.0).1);
        assert_eq!((a.pages, a.page, shown(&a)), (2, 0, vec![4, 3, 2]), "newest first");
        assert_eq!((b.pages, b.page, shown(&b)), (2, 1, vec![1]));
        let seven = many(7);
        let at = |fonts: &mut Fonts, page| shown(&paged(fonts, Theme::Default, &seven, page, 10_000.0).1);
        assert_eq!((at(&mut fonts, 0), at(&mut fonts, 1), at(&mut fonts, 2)), (vec![7, 6, 5], vec![4, 3, 2], vec![1]));
        // a page that does not exist (the last notifications were dismissed) is the last one
        let f = paged(&mut fonts, Theme::Default, &seven, 99, 10_000.0).1;
        assert_eq!((f.page, shown(&f)), (2, vec![1]));
    }

    #[test]
    fn the_arrows_and_dots_follow_the_page_and_stay_put() {
        use panel::HitId::*;
        let Ok(mut fonts) = Fonts::system() else { return };
        let seven = many(7);
        let frames: Vec<Frame> = (0..3).map(|p| paged(&mut fonts, Theme::Default, &seven, p, 10_000.0).1).collect();
        assert!(has(&frames[0], PageNext) && !has(&frames[0], PagePrev), "first page: only forward");
        assert!(has(&frames[1], PageNext) && has(&frames[1], PagePrev), "middle: both");
        assert!(!has(&frames[2], PageNext) && has(&frames[2], PagePrev), "last page: only back");
        for f in &frames {
            for d in 0..3 {
                assert!(has(f, PageDot(d)), "a dot for page {d}");
            }
            assert!(!has(f, PageDot(3)));
        }
        // the pager does not move while paging, and neither does the card
        let rect = |f: &Frame, id: panel::HitId| f.hits.iter().find(|h| h.id == id).unwrap().r;
        assert_eq!(format!("{:?}", rect(&frames[0], PageNext)), format!("{:?}", rect(&frames[1], PageNext)));
        assert_eq!(format!("{:?}", rect(&frames[1], PagePrev)), format!("{:?}", rect(&frames[2], PagePrev)));
        assert_eq!(format!("{:?}", rect(&frames[0], PageDot(1))), format!("{:?}", rect(&frames[2], PageDot(1))));
        assert!(frames.iter().all(|f| f.h == frames[0].h), "same height on every page");
        // arrows at the two ends, the dots between them
        let (prev, next, dot) = (rect(&frames[1], PagePrev), rect(&frames[1], PageNext), rect(&frames[1], PageDot(1)));
        assert!(prev.right() < dot.x && dot.right() < next.x, "< dots >");
        assert!((dot.cx() - frames[1].card.unwrap().cx()).abs() < 1.0, "dots centred");
        // and the pager is inside the card
        let card = frames[1].card.unwrap();
        assert!(prev.y > frames[1].list_view.unwrap().bottom() && next.bottom() < card.bottom(), "under the list, inside the card");
    }

    #[test]
    fn many_pages_keep_to_a_window_of_dots_that_fits_between_the_arrows() {
        use panel::HitId::*;
        let Ok(mut fonts) = Fonts::system() else { return };
        let lots = many(90); // 30 pages
        for page in [0, 14, 29] {
            let f = paged(&mut fonts, Theme::Default, &lots, page, 10_000.0).1;
            assert_eq!((f.pages, f.page), (30, page));
            let dots: Vec<usize> = f.hits.iter().filter_map(|h| if let PageDot(n) = h.id { Some(n) } else { None }).collect();
            assert!(dots.len() <= 9 && dots.contains(&page), "page {page}: dots {dots:?}");
            let (prev, next) = (f.hits.iter().find(|h| h.id == PagePrev).map(|h| h.r), f.hits.iter().find(|h| h.id == PageNext).map(|h| h.r));
            for h in f.hits.iter().filter(|h| matches!(h.id, PageDot(_))) {
                assert!(prev.is_none_or(|p| h.r.x >= p.right()) && next.is_none_or(|n| h.r.right() <= n.x), "dots stay between the arrows");
            }
        }
    }

    #[test]
    fn a_short_screen_gets_smaller_pages_that_still_fit() {
        let Ok(mut fonts) = Fonts::system() else { return };
        let six = many(6);
        let max_h = 520.0;
        let first = paged(&mut fonts, Theme::Default, &six, 0, max_h).1;
        assert!(first.pages > 2, "too tall for 3 per page: {} pages", first.pages);
        let mut seen = Vec::new();
        for page in 0..first.pages {
            let f = paged(&mut fonts, Theme::Default, &six, page, max_h).1;
            assert!(f.card.unwrap().h <= max_h + 0.01, "page {page} is {} tall, the screen allows {max_h}", f.card.unwrap().h);
            assert!(shown(&f).len() <= 3);
            seen.extend(shown(&f));
        }
        assert_eq!(seen, vec![6, 5, 4, 3, 2, 1], "every notification is on exactly one page, newest first");
    }

    #[test]
    fn both_themes_page_identically_and_mark_the_current_dot() {
        use super::super::paint::DEFAULT;
        let Ok(mut fonts) = Fonts::system() else { return };
        let five = many(5);
        for page in 0..2 {
            let (cv, a) = paged(&mut fonts, Theme::Default, &five, page, 10_000.0);
            let rendered: Vec<_> = retros().into_iter().map(|(t, pal)| (pal, paged(&mut fonts, t, &five, page, 10_000.0))).collect();
            for (_, (_, b)) in &rendered {
                assert_eq!(format!("{a:?}"), format!("{b:?}"), "page {page}");
            }
            // the current page's dot is the bright one, the other is dim
            let centre = |f: &Frame, n: usize| {
                let r = f.hits.iter().find(|h| h.id == panel::HitId::PageDot(n)).unwrap().r;
                (r.cx() as usize, r.cy() as usize)
            };
            let (cur, other) = (centre(&a, page), centre(&a, 1 - page));
            assert_eq!(cv.pixel(cur.0, cur.1), DEFAULT.text.0, "default, current dot");
            assert_eq!(cv.pixel(other.0, other.1), DEFAULT.text3.0, "default, other dot");
            for (pal, (rcv, _)) in &rendered {
                assert_eq!(rcv.pixel(cur.0, cur.1), pal.text.0, "retro, current dot");
                assert_eq!(rcv.pixel(other.0, other.1), pal.text3.0, "retro, other dot");
            }
        }
    }
}
