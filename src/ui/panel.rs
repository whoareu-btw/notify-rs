//! Layout and painting of the notification center (media card, header,
//! notification list) and of the toasts. Everything is in logical pixels; the
//! `Painter` scales it. With no canvas the same code only measures.

use std::sync::Arc;

use super::paint::{Painter, R};
use crate::gfx::canvas::Color;
use crate::gfx::icons::Icon;
use crate::gfx::text::Style;
use crate::model::fmt_time;
use crate::notify::{Notification, Urgency};

pub const CARD_W: f32 = 400.0;
/// Transparent border around the card: the gap to the bar and the screen edge.
/// Clicks there fall through to the backdrop (the input region is the card only).
pub const MARGIN: f32 = 18.0;
pub const TOAST_W: f32 = 380.0;
const PAD: f32 = 12.0;
const GAP: f32 = 8.0;
const ICON: f32 = 40.0;
/// Notifications per page.
pub const PER_PAGE: usize = 3;
/// Height of the pager row under the list.
const PAGER_H: f32 = 28.0;
/// At most this many dots are drawn; more pages slide a window of dots along.
const MAX_DOTS: usize = 9;
const DOT_SLOT: f32 = 16.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HitId {
    Prev,
    PlayPause,
    Next,
    Seek,
    Volume,
    Mute,
    Dnd,
    Clear,
    /// the body of a notification (runs its default action)
    Item(u32),
    Close(u32),
    Action(u32, String),
    /// the list area (swallows clicks between the cards)
    List,
    /// the pager under the list
    PagePrev,
    PageNext,
    PageDot(usize),
}

impl HitId {
    /// Does the pointer turn into a hand over this?
    pub fn clickable(&self) -> bool {
        !matches!(self, HitId::List)
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub r: R,
    pub id: HitId,
}

/// Cover art already resized to `dev` x `dev` device pixels (premultiplied RGBA).
#[derive(Clone)]
pub struct Art {
    pub dev: usize,
    pub px: Arc<Vec<u8>>,
}

#[derive(Clone, Default)]
pub struct MediaView {
    pub identity: String,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_us: i64,
    pub length_us: i64,
    pub volume: f64,
    /// the player's stream is muted (the slider still shows the level it will come back to)
    pub muted: bool,
    pub can_seek: bool,
    pub art: Option<Art>,
}

pub type Images<'a> = &'a dyn Fn(&Notification, usize) -> Option<Arc<Vec<u8>>>;

pub struct PanelState<'a> {
    pub media: Option<&'a MediaView>,
    /// newest first
    pub items: &'a [&'a Notification],
    pub dnd: bool,
    pub now_unix: i64,
    pub hover: Option<&'a HitId>,
    pub pressed: Option<&'a HitId>,
    /// a slider being dragged and where it currently is (0..1)
    pub drag: Option<(HitId, f64)>,
    /// which page of notifications to show (0 is the newest); clamped to what exists
    pub page: usize,
    /// the card (without its margin) never gets taller than this
    pub max_card_h: f32,
    pub images: Images<'a>,
}

/// What was laid out; the event loop uses it for hit testing.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// surface size in logical pixels
    pub w: f32,
    pub h: f32,
    /// the visible card (the only part that takes pointer input)
    pub card: Option<R>,
    pub hits: Vec<Hit>,
    pub list_view: Option<R>,
    /// the page that was drawn (after clamping) and how many there are
    pub page: usize,
    pub pages: usize,
    pub seek: Option<R>,
    pub volume: Option<R>,
}

impl Frame {
    /// Topmost thing under (x, y).
    pub fn hit(&self, x: f32, y: f32) -> Option<&Hit> {
        self.hits.iter().rev().find(|h| h.r.contains(x, y))
    }
}

pub fn surface_w() -> f32 {
    CARD_W + 2.0 * MARGIN
}

fn is_hover(st: Option<&HitId>, id: &HitId) -> bool {
    st == Some(id)
}

/// "now", "5m", "3h", "2d"
pub fn ago(now: i64, then: i64) -> String {
    let d = (now - then).max(0);
    match d {
        0..=44 => "now".into(),
        45..=3599 => format!("{}m", (d + 30) / 60),
        3600..=86_399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86_400),
    }
}

// ------------------------------------------------------------------ pieces

struct Ctx<'a> {
    now: i64,
    hover: Option<&'a HitId>,
    pressed: Option<&'a HitId>,
    images: Images<'a>,
}

fn press_shade(ctx: &Ctx, id: &HitId, base: Color, hover: Color, down: Color) -> Color {
    if ctx.pressed == Some(id) && ctx.hover == Some(id) {
        down
    } else if is_hover(ctx.hover, id) {
        hover
    } else {
        base
    }
}

/// Is this button held down with the pointer still on it?
fn is_down(ctx: &Ctx, id: &HitId) -> bool {
    ctx.pressed == Some(id) && ctx.hover == Some(id)
}

fn slider(p: &mut Painter, track: R, frac: f64, active: bool, enabled: bool) {
    let t = p.pal();
    let f = frac.clamp(0.0, 1.0) as f32;
    if p.retro() {
        return slider_retro(p, track, f, active, enabled);
    }
    let h = if active { 6.0 } else { 4.0 };
    let g = R::new(track.x, track.cy() - h / 2.0, track.w, h);
    p.rrect(g, h / 2.0, t.track);
    if f > 0.0 {
        p.rrect(R::new(g.x, g.y, (g.w * f).max(h), h), h / 2.0, if enabled { t.fill } else { t.track });
    }
    if enabled {
        let d = if active { 14.0 } else { 12.0 };
        let kx = (g.x + g.w * f).clamp(g.x + d / 2.0, g.right() - d / 2.0);
        p.rrect(R::new(kx - d / 2.0, track.cy() - d / 2.0, d, d), d / 2.0, t.knob);
    }
}

/// A sunken groove with a raised rectangular handle, as in Window Maker.
fn slider_retro(p: &mut Painter, track: R, f: f32, active: bool, enabled: bool) {
    let t = p.pal();
    let inner = p.well(R::new(track.x, track.cy() - 4.0, track.w, 8.0), 0.0, t.track);
    if enabled && f > 0.0 {
        p.rrect(R::new(inner.x, inner.y, inner.w * f, inner.h), 0.0, t.fill);
    }
    if enabled {
        let (w, h) = (10.0, 16.0);
        let kx = (track.x + track.w * f).clamp(track.x + w / 2.0, track.right() - w / 2.0);
        let face = if active { t.control_hover } else { t.knob };
        p.button(R::new(kx - w / 2.0, track.cy() - h / 2.0, w, h), 0.0, face, false);
    }
}

fn volume_icon(v: f64) -> Icon {
    if v <= 0.001 {
        Icon::Mute
    } else if v < 0.5 {
        Icon::VolumeLow
    } else {
        Icon::Volume
    }
}

/// The media card. `r` is its rectangle; returns nothing, hits go into `f`.
fn draw_media(p: &mut Painter, ctx: &Ctx, r: R, m: &MediaView, drag: &Option<(HitId, f64)>, f: &mut Frame) {
    let t = p.pal();
    p.card(r, 14.0, t.card);

    // art
    let art = R::new(r.x + 16.0, r.y + 16.0, 76.0, 76.0);
    match &m.art {
        Some(a) if a.dev == p.dev(76.0) => {
            p.image(art, &a.px, a.dev, p.radius(10.0), 1.0);
            p.image_frame(art);
        }
        _ => {
            p.well(art, 10.0, t.art_bg);
            p.icon(Icon::Note, art.cx(), art.cy(), 30.0, t.text3);
        }
    }

    // text
    let tx = art.right() + 14.0;
    let tw = r.right() - 16.0 - tx;
    let (title, artist) = if m.title.is_empty() && m.artist.is_empty() {
        (m.identity.clone(), "Nothing playing".to_string())
    } else {
        (m.title.clone(), m.artist.clone())
    };
    let title = p.ellipsize(Style::Bold, &title, 15.0, tw);
    p.text(Style::Bold, tx, r.y + 18.0, &title, 15.0, t.text);
    let artist = p.ellipsize(Style::Regular, &artist, 13.5, tw);
    p.text(Style::Regular, tx, r.y + 42.0, &artist, 13.5, t.text2);
    if !m.album.is_empty() {
        let album = p.ellipsize(Style::Regular, &m.album, 12.5, tw);
        p.text(Style::Regular, tx, r.y + 63.0, &album, 12.5, t.text3);
    }

    // seek row
    let seek_cy = r.y + 112.0;
    let dragging_seek = matches!(drag, Some((HitId::Seek, _)));
    let (pos, frac) = match drag {
        Some((HitId::Seek, f)) => ((f * m.length_us as f64) as i64, *f),
        _ => (m.position_us, if m.length_us > 0 { m.position_us as f64 / m.length_us as f64 } else { 0.0 }),
    };
    let left = fmt_time(pos);
    let right = if m.length_us > 0 { fmt_time(m.length_us) } else { "--:--".to_string() };
    p.text_mid(Style::Regular, r.x + 16.0, seek_cy, &left, 12.0, t.text3);
    p.text_mid_right(Style::Regular, r.right() - 16.0, seek_cy, &right, 12.0, t.text3);
    let track = R::new(r.x + 16.0 + 40.0, seek_cy - 8.0, r.w - 32.0 - 80.0, 16.0);
    let seekable = m.can_seek && m.length_us > 0;
    slider(p, track, frac, dragging_seek || (seekable && is_hover(ctx.hover, &HitId::Seek)), seekable);
    f.seek = Some(track);
    if seekable {
        f.hits.push(Hit { r: R::new(track.x - 6.0, track.y - 6.0, track.w + 12.0, track.h + 12.0), id: HitId::Seek });
    }

    // transport
    let cy = r.y + 150.0;
    let cx = r.cx();
    let who = p.ellipsize(Style::Regular, &m.identity, 12.0, 96.0);
    p.text_mid(Style::Regular, r.x + 16.0, cy, &who, 12.0, t.text3);
    for (id, icon, dx, d, filled) in [
        (HitId::Prev, Icon::Prev, -54.0, 36.0, false),
        (HitId::PlayPause, if m.playing { Icon::Pause } else { Icon::Play }, 0.0, 44.0, true),
        (HitId::Next, Icon::Next, 54.0, 36.0, false),
    ] {
        let b = R::new(cx + dx - d / 2.0, cy - d / 2.0, d, d);
        let hovered = is_hover(ctx.hover, &id);
        // the retro theme keeps all three buttons visible, like real buttons
        if filled || hovered || p.retro() {
            let base = if filled || p.retro() { t.control } else { Color::rgba(0, 0, 0, 0) };
            let shade = press_shade(ctx, &id, base, t.control_hover, t.control_pressed);
            // square buttons are drawn a little smaller so they clear their neighbours
            let face = if p.retro() { b.inset(4.0) } else { b };
            p.button(face, d / 2.0, shade, is_down(ctx, &id));
        }
        p.icon(icon, b.cx(), b.cy(), if filled { 22.0 } else { 18.0 }, t.text);
        f.hits.push(Hit { r: b, id });
    }

    // volume
    let vol_frac = match drag {
        Some((HitId::Volume, v)) => *v,
        _ => m.volume,
    };
    let vi = R::new(r.right() - 16.0 - 74.0 - 8.0 - 24.0, cy - 12.0, 24.0, 24.0);
    // the square retro buttons sit closer than the round ones, so the icon steps away from "next"
    let vx = if p.retro() { vi.cx() + 4.0 } else { vi.cx() };
    p.icon(if m.muted { Icon::Mute } else { volume_icon(vol_frac) }, vx, vi.cy(), 16.0, if is_hover(ctx.hover, &HitId::Mute) { t.text } else { t.text2 });
    f.hits.push(Hit { r: vi, id: HitId::Mute });
    let vt = R::new(vi.right() + 8.0, cy - 8.0, 74.0, 16.0);
    let dragging_vol = matches!(drag, Some((HitId::Volume, _)));
    slider(p, vt, vol_frac, dragging_vol || is_hover(ctx.hover, &HitId::Volume), true);
    f.volume = Some(vt);
    f.hits.push(Hit { r: R::new(vt.x - 6.0, vt.y - 6.0, vt.w + 12.0, vt.h + 12.0), id: HitId::Volume });
}

const MEDIA_H: f32 = 180.0;

fn pill(p: &mut Painter, ctx: &Ctx, id: HitId, right: f32, cy: f32, icon: Icon, label: &str, active: bool, f: &mut Frame) -> f32 {
    let t = p.pal();
    let tw = p.width(Style::Regular, label, 12.5);
    let w = 12.0 + 14.0 + 6.0 + tw + 14.0;
    let r = R::new(right - w, cy - 15.0, w, 30.0);
    let (bg, fg) = if active { (t.active_bg, t.active_fg) } else { (press_shade(ctx, &id, t.control, t.control_hover, t.control_pressed), t.text) };
    p.button(r, 15.0, bg, active || is_down(ctx, &id));
    p.icon(icon, r.x + 12.0 + 7.0, cy, 14.0, fg);
    p.text_mid(Style::Regular, r.x + 12.0 + 14.0 + 6.0, cy, label, 12.5, fg);
    f.hits.push(Hit { r, id });
    w
}

fn avatar_letter(app: &str) -> String {
    app.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

/// One notification card at (x, y) with width `w`. Returns its height.
/// `clip` limits the hit rectangles to what is actually visible.
fn draw_item(p: &mut Painter, ctx: &Ctx, x: f32, y: f32, w: f32, n: &Notification, show_close: bool, clip: Option<R>, f: &mut Frame) -> f32 {
    let t = p.pal();
    let tx = x + PAD + ICON + 10.0;
    let tw = x + w - PAD - tx;
    let item_id = HitId::Item(n.id);
    let close_id = HitId::Close(n.id);
    let hovered = is_hover(ctx.hover, &item_id) || is_hover(ctx.hover, &close_id) || matches!(ctx.hover, Some(HitId::Action(i, _)) if *i == n.id);

    // measure first: the card background needs the final height
    let body_lines = if n.body.is_empty() { Vec::new() } else { p.wrap(Style::Regular, &n.body, 13.0, tw, 4) };
    let body_lh = p.line_h(Style::Regular, 13.0) + 1.5;
    let name_lh = p.line_h(Style::Regular, 11.5);
    let sum_lh = p.line_h(Style::Bold, 14.0);
    let mut cy = y + PAD;
    let name_y = cy;
    cy += name_lh + 2.0;
    let sum_y = cy;
    cy += sum_lh + 4.0;
    let body_y = cy;
    cy += body_lh * body_lines.len() as f32;
    let progress_y = if n.progress.is_some() {
        cy += 6.0;
        let v = cy;
        cy += 4.0;
        Some(v)
    } else {
        None
    };
    let actions: Vec<&(String, String)> = n.button_actions().take(3).collect();
    let actions_y = if !actions.is_empty() {
        cy += 8.0;
        let v = cy;
        cy += 28.0;
        Some(v)
    } else {
        None
    };
    let h = (cy - y).max(ICON) + PAD;
    let h = h.max(PAD * 2.0 + ICON);

    let card = R::new(x, y, w, h);
    let clickable = n.has_default_action();
    let bg = if hovered && clickable { t.card_hover } else { t.card };
    p.card(card, 12.0, bg);
    if n.urgency == Urgency::Critical {
        // inside the bevel when there is one
        let ax = if p.retro() { x + 3.0 } else { x + 1.0 };
        p.rrect(R::new(ax, y + 12.0, 3.0, h - 24.0), 1.5, t.critical);
    }

    // hits (the body first, so buttons on top win)
    let visible = |r: R| -> Option<R> {
        match clip {
            Some(c) => r.intersect(&c),
            None => Some(r),
        }
    };
    if let Some(r) = visible(card) {
        f.hits.push(Hit { r, id: item_id });
    }

    // icon / image / avatar
    let ir = R::new(x + PAD, y + PAD, ICON, ICON);
    match (ctx.images)(n, p.dev(ICON)) {
        Some(px) => {
            p.image(ir, &px, p.dev(ICON), p.radius(9.0), 1.0);
            p.image_frame(ir);
        }
        None => {
            p.well(ir, ICON / 2.0, t.control);
            p.text_center(Style::Bold, ir.cx(), ir.cy(), &avatar_letter(&n.app_name), 17.0, t.text2);
        }
    }

    // app name and age
    let mut head = if n.app_name.is_empty() { "Notification".to_string() } else { n.app_name.clone() };
    head.push_str("  ·  ");
    head.push_str(&ago(ctx.now, n.created_unix));
    let head = p.ellipsize(Style::Regular, &head, 11.5, tw - 28.0);
    p.text(Style::Regular, tx, name_y, &head, 11.5, t.text3);

    if show_close || hovered {
        let c = R::new(x + w - PAD - 22.0 + 4.0, y + 6.0, 22.0, 22.0);
        if is_hover(ctx.hover, &close_id) {
            p.button(c, 11.0, press_shade(ctx, &close_id, t.control, t.control_hover, t.control_pressed), is_down(ctx, &close_id));
        }
        p.icon(Icon::Close, c.cx(), c.cy(), 12.0, if is_hover(ctx.hover, &close_id) { t.text } else { t.text3 });
        if let Some(r) = visible(c) {
            f.hits.push(Hit { r, id: close_id });
        }
    }

    // summary and body
    let summary = if n.summary.is_empty() { "(no title)" } else { n.summary.as_str() };
    let summary = p.ellipsize(Style::Bold, summary, 14.0, tw);
    p.text(Style::Bold, tx, sum_y, &summary, 14.0, t.text);
    for (i, line) in body_lines.iter().enumerate() {
        p.text(Style::Regular, tx, body_y + body_lh * i as f32, line, 13.0, t.text2);
    }

    // progress
    if let (Some(py), Some(v)) = (progress_y, n.progress) {
        let groove = p.well(R::new(tx, py, tw, 4.0), 2.0, t.track);
        let f = (v.clamp(0, 100) as f32) / 100.0;
        if f > 0.0 {
            p.rrect(R::new(groove.x, groove.y, (groove.w * f).max(groove.h), groove.h), groove.h / 2.0, t.fill);
        }
    }

    // action buttons
    if let Some(ay) = actions_y {
        let mut bx = tx;
        for (key, label) in actions {
            let label = p.ellipsize(Style::Regular, label, 12.5, 130.0);
            let bw = p.width(Style::Regular, &label, 12.5) + 24.0;
            if bx + bw > x + w - PAD + 0.5 {
                break;
            }
            let b = R::new(bx, ay, bw, 28.0);
            let id = HitId::Action(n.id, key.clone());
            p.button(b, 14.0, press_shade(ctx, &id, t.control, t.control_hover, t.control_pressed), is_down(ctx, &id));
            p.text_center(Style::Regular, b.cx(), b.cy(), &label, 12.5, t.text);
            if let Some(r) = visible(b) {
                f.hits.push(Hit { r, id });
            }
            bx += bw + 8.0;
        }
    }
    h
}

fn empty_state(p: &mut Painter, r: R) {
    let t = p.pal();
    p.icon(Icon::Bell, r.cx(), r.y + 38.0, 28.0, t.text3);
    p.text_center(Style::Regular, r.cx(), r.y + 72.0, "No Notifications", 14.0, t.text3);
}

// ------------------------------------------------------------------ the panel

/// Lay out and (with a canvas) paint the whole panel.
pub fn draw_panel(p: &mut Painter, st: &PanelState) -> Frame {
    let t = p.pal();
    let ctx = Ctx { now: st.now_unix, hover: st.hover, pressed: st.pressed, images: st.images };
    let mut f = Frame { w: surface_w(), ..Default::default() };

    // pass 1: heights
    let media_h = if st.media.is_some() { MEDIA_H + GAP + 4.0 } else { 0.0 };
    let header_h = 44.0;
    let mut heights = Vec::with_capacity(st.items.len());
    {
        let mut scratch = Frame::default();
        for n in st.items {
            let h = draw_item_measure(p, &ctx, n, &mut scratch);
            heights.push(h);
        }
    }
    let chrome = PAD + media_h + header_h + PAD;
    let avail = (st.max_card_h - chrome).max(120.0);
    // one page when everything fits; otherwise the pager takes its row out of the space
    let mut pages = paginate(&heights, avail);
    let pager = pages.len() > 1;
    if pager {
        pages = paginate(&heights, avail - GAP - PAGER_H);
    }
    let page = st.page.min(pages.len().saturating_sub(1));
    f.page = page;
    f.pages = pages.len();
    // every page gets the height of the tallest one, so the pager does not move while paging
    let tallest = pages.iter().map(|r| span_h(&heights, r)).fold(0.0f32, f32::max);
    let view_h = if st.items.is_empty() { 104.0 } else { tallest.min(avail) };
    let pager_h = if pager { GAP + PAGER_H } else { 0.0 };
    let card_h = chrome + view_h + pager_h;
    f.h = card_h + 2.0 * MARGIN;
    let card = R::new(MARGIN, MARGIN, CARD_W, card_h);
    f.card = Some(card);

    // card
    p.panel(card, 18.0);

    let mut y = card.y + PAD;
    if let Some(m) = st.media {
        draw_media(p, &ctx, R::new(card.x + PAD, y, CARD_W - 2.0 * PAD, MEDIA_H), m, &st.drag, &mut f);
        y += MEDIA_H + GAP + 4.0;
    }

    // header
    let hcy = y + header_h / 2.0 - 2.0;
    p.text_mid(Style::Bold, card.x + PAD + 4.0, hcy, "Notifications", 15.0, t.text);
    let mut right = card.right() - PAD;
    let dnd_w = pill(p, &ctx, HitId::Dnd, right, hcy, Icon::BellOff, "Do Not Disturb", st.dnd, &mut f);
    right -= dnd_w + 8.0;
    if !st.items.is_empty() {
        pill(p, &ctx, HitId::Clear, right, hcy, Icon::Trash, "Clear", false, &mut f);
    }
    y += header_h;

    // list: the notifications of this page
    let view = R::new(card.x + PAD, y, CARD_W - 2.0 * PAD, view_h);
    f.list_view = Some(view);
    f.hits.push(Hit { r: view, id: HitId::List });
    if st.items.is_empty() {
        empty_state(p, view);
    } else {
        p.clip(Some(view));
        let mut iy = view.y;
        for i in pages[page].clone() {
            draw_item(p, &ctx, view.x, iy, view.w, st.items[i], false, Some(view), &mut f);
            iy += heights[i] + GAP;
        }
        p.clip(None);
        if pager {
            draw_pager(p, &ctx, R::new(view.x, view.bottom() + GAP, view.w, PAGER_H), page, pages.len(), &mut f);
        }
    }
    f
}

/// Split the items into pages of at most `PER_PAGE`, and fewer when they would not fit `avail`
/// (a page always holds at least one).
pub fn paginate(heights: &[f32], avail: f32) -> Vec<std::ops::Range<usize>> {
    let mut pages = Vec::new();
    let (mut start, mut used) = (0usize, 0.0f32);
    for (i, &h) in heights.iter().enumerate() {
        let count = i - start;
        let with = if count == 0 { h } else { used + GAP + h };
        if count > 0 && (count == PER_PAGE || with > avail) {
            pages.push(start..i);
            start = i;
            used = h;
        } else {
            used = with;
        }
    }
    if start < heights.len() {
        pages.push(start..heights.len());
    }
    pages
}

fn span_h(heights: &[f32], r: &std::ops::Range<usize>) -> f32 {
    heights[r.clone()].iter().sum::<f32>() + GAP * (r.len() as f32 - 1.0).max(0.0)
}

/// Which dots to draw for `pages` pages when `page` is current: a window of at most `MAX_DOTS`.
fn dot_window(page: usize, pages: usize) -> std::ops::Range<usize> {
    if pages <= MAX_DOTS {
        return 0..pages;
    }
    let first = page.saturating_sub(MAX_DOTS / 2).min(pages - MAX_DOTS);
    first..first + MAX_DOTS
}

/// `<  . o .  >`: arrows at both ends, a dot per page between them (the current one is bigger and brighter).
fn draw_pager(p: &mut Painter, ctx: &Ctx, row: R, page: usize, pages: usize, f: &mut Frame) {
    let t = p.pal();
    let (aw, ah) = (36.0, PAGER_H - 2.0);
    for (id, icon, x, enabled) in [
        (HitId::PagePrev, Icon::ChevronLeft, row.x, page > 0),
        (HitId::PageNext, Icon::ChevronRight, row.right() - aw, page + 1 < pages),
    ] {
        let b = R::new(x, row.cy() - ah / 2.0, aw, ah);
        if enabled {
            let shade = press_shade(ctx, &id, t.control, t.control_hover, t.control_pressed);
            p.button(b, ah / 2.0, shade, is_down(ctx, &id));
            p.icon(icon, b.cx(), b.cy(), 16.0, t.text);
            f.hits.push(Hit { r: b, id });
        } else {
            // at the first / last page: shown, but dim and not clickable
            p.button(b, ah / 2.0, t.control, false);
            p.icon(icon, b.cx(), b.cy(), 16.0, t.text3);
        }
    }
    let dots = dot_window(page, pages);
    let x0 = row.cx() - dots.len() as f32 * DOT_SLOT / 2.0;
    for (k, n) in dots.enumerate() {
        let slot = R::new(x0 + k as f32 * DOT_SLOT, row.cy() - ah / 2.0, DOT_SLOT, ah);
        let id = HitId::PageDot(n);
        let hovered = is_hover(ctx.hover, &id);
        let (d, color) = if n == page {
            (8.0, t.text)
        } else if hovered {
            (7.0, t.text2)
        } else {
            (6.0, t.text3)
        };
        let r = R::new(slot.cx() - d / 2.0, slot.cy() - d / 2.0, d, d);
        p.rrect(r, if p.retro() { 0.0 } else { d / 2.0 }, color);
        f.hits.push(Hit { r: slot, id });
    }
}

/// Height of an item without painting it.
fn draw_item_measure(p: &mut Painter, ctx: &Ctx, n: &Notification, scratch: &mut Frame) -> f32 {
    // run the real layout with painting switched off
    let cv = p.cv.take();
    let h = draw_item(p, ctx, 0.0, 0.0, CARD_W - 2.0 * PAD, n, false, None, scratch);
    p.cv = cv;
    h
}

// ------------------------------------------------------------------ toasts

/// Stack of toast cards, newest on top.
pub fn draw_toasts(p: &mut Painter, items: &[&Notification], now_unix: i64, hover: Option<&HitId>, pressed: Option<&HitId>, images: Images) -> Frame {
    let ctx = Ctx { now: now_unix, hover, pressed, images };
    let mut f = Frame { w: TOAST_W + 2.0 * MARGIN, ..Default::default() };
    let mut y = MARGIN;
    let mut scratch = Frame::default();
    for n in items {
        let cv = p.cv.take();
        let h = draw_item(p, &ctx, 0.0, 0.0, TOAST_W, n, true, None, &mut scratch);
        p.cv = cv;
        let hh = draw_item(p, &ctx, MARGIN, y, TOAST_W, n, true, None, &mut f);
        debug_assert!((hh - h).abs() < 0.01);
        y += h + 10.0;
    }
    if !items.is_empty() {
        y -= 10.0;
        f.card = Some(R::new(MARGIN, MARGIN, TOAST_W, y - MARGIN));
    }
    f.h = y + MARGIN;
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_hold_three_and_never_come_out_empty() {
        let h = |n: usize| vec![100.0f32; n];
        assert_eq!(paginate(&h(0), 500.0), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(paginate(&h(1), 500.0), vec![0..1]);
        assert_eq!(paginate(&h(3), 500.0), vec![0..3]);
        assert_eq!(paginate(&h(4), 500.0), vec![0..3, 3..4]);
        assert_eq!(paginate(&h(7), 500.0), vec![0..3, 3..6, 6..7]);
    }

    #[test]
    fn a_short_screen_makes_pages_smaller_but_not_empty() {
        // two 100 px items and the gap need 208: only one fits in 150
        assert_eq!(paginate(&[100.0; 3], 150.0), vec![0..1, 1..2, 2..3]);
        assert_eq!(paginate(&[100.0; 3], 210.0), vec![0..2, 2..3]);
        // one item taller than the screen still gets a page of its own
        assert_eq!(paginate(&[400.0, 50.0], 120.0), vec![0..1, 1..2]);
        // every item lands on exactly one page, in order
        let h: Vec<f32> = (0..23).map(|i| 60.0 + (i * 37 % 90) as f32).collect();
        for avail in [80.0, 200.0, 330.0, 900.0] {
            let pages = paginate(&h, avail);
            let flat: Vec<usize> = pages.iter().flat_map(|r| r.clone()).collect();
            assert_eq!(flat, (0..h.len()).collect::<Vec<_>>(), "avail {avail}");
            assert!(pages.iter().all(|r| !r.is_empty() && r.len() <= PER_PAGE), "avail {avail}");
        }
    }

    #[test]
    fn a_window_of_dots_follows_the_current_page() {
        assert_eq!(dot_window(0, 2), 0..2);
        assert_eq!(dot_window(4, 9), 0..9);
        assert_eq!(dot_window(0, 30), 0..9);
        assert_eq!(dot_window(4, 30), 0..9);
        assert_eq!(dot_window(5, 30), 1..10);
        assert_eq!(dot_window(15, 30), 11..20);
        assert_eq!(dot_window(29, 30), 21..30);
        for pages in 1..40 {
            for page in 0..pages {
                let w = dot_window(page, pages);
                assert!(w.contains(&page) && w.len() <= MAX_DOTS && w.end <= pages, "{page}/{pages}: {w:?}");
            }
        }
    }
}
