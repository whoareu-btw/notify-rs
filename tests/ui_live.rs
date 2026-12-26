//! The whole thing end to end: the real `notify-rs daemon` binary, a real
//! `dbus-daemon`, and the strict mock compositor. Notifications go in over
//! D-Bus; what comes out is checked as Wayland traffic, dumped pixels and the
//! D-Bus signals the applications would see. Clicks are sent from the mock at
//! coordinates computed with the same layout code the daemon uses.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use common::mixer::{node_json, Mixer};
use common::player::{Mock as Player, State};
use common::{kv, Mock};
use notify_rs::dbus::{Conn, Message, Value};
use notify_rs::gfx::text::Fonts;
use notify_rs::notify::Notification;
use notify_rs::service::{NOTIF_IFACE, NOTIF_NAME, NOTIF_PATH};
use notify_rs::ui::paint::Painter;
use notify_rs::ui::panel::{self, Frame, HitId, MediaView, PanelState};
use notify_rs::ui::preview::sample;

const OUT_H: f32 = 1080.0;

struct Surf {
    ns: String,
    layer: i32,
    anchor: i32,
    zone: i32,
    rect: [i32; 4],
    input: Option<[i32; 4]>,
}

struct Rig {
    bus: Child,
    address: String,
    mock: Mock,
    daemon: Option<Child>,
    client: Conn,
    _client_rx: Receiver<Message>,
    signals: Receiver<Message>,
    _listener: Conn,
    fonts: Fonts,
    scale: f32,
    /// extra environment for every notify-rs process the rig starts
    env: Vec<(&'static str, std::ffi::OsString)>,
}

fn nums(s: &str) -> Option<Vec<i32>> {
    if s == "-" {
        return None;
    }
    s.split(',').map(|x| x.parse().ok()).collect()
}

impl Rig {
    /// Bus + compositor + a client connection; the daemon is started separately.
    fn start(mock_args: &[&str]) -> Option<Rig> {
        let fonts = Fonts::system().ok()?;
        let mut bus = Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address=1"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let mut line = String::new();
        BufReader::new(bus.stdout.take()?).read_line(&mut line).ok()?;
        let address = line.trim().to_owned();
        let mock = Mock::start(mock_args)?;
        let (listener, signals) = Conn::connect(&address).unwrap();
        listener.add_match("type='signal',interface='org.freedesktop.Notifications'").unwrap();
        listener.add_match("type='signal',interface='dev.notifyrs.Daemon'").unwrap();
        let (client, client_rx) = Conn::connect(&address).unwrap();
        // the machine running the tests may have a real mixer: never touch it
        let env = vec![("NOTIFY_RS_VOLUME", "player".into())];
        Some(Rig { bus, address, mock, daemon: None, client, _client_rx: client_rx, signals, _listener: listener, fonts, scale: 1.0, env })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_notify-rs"));
        c.args(args)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .env("XDG_RUNTIME_DIR", &self.mock.dir)
            .env("WAYLAND_DISPLAY", "wl-test")
            .env("HOME", &self.mock.dir);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    /// Point the daemon (and the CLI) at a fake sound server, controlling the player's own *stream*.
    fn use_app_mixer(&mut self, m: &Mixer) {
        self.use_fake_server(m, "app");
    }

    /// Only the fake tools on PATH and no volume settings at all: what an ordinary install does.
    fn use_fake_path_only(&mut self, m: &Mixer) {
        self.env.retain(|(k, _)| !matches!(*k, "NOTIFY_RS_VOLUME" | "PATH"));
        self.env.push(("PATH", m.path()));
    }

    fn use_fake_server(&mut self, m: &Mixer, mode: &'static str) {
        self.env.retain(|(k, _)| *k != "NOTIFY_RS_VOLUME" && *k != "PATH");
        self.env.push(("NOTIFY_RS_VOLUME", mode.into()));
        self.env.push(("PATH", m.path()));
    }

    fn spawn_daemon(&mut self) -> Child {
        self.spawn_daemon_with(&[])
    }

    fn spawn_daemon_with(&mut self, extra: &[&str]) -> Child {
        let log = std::fs::File::create(self.mock.dir.join("daemon.err")).unwrap();
        let mut args = vec!["daemon"];
        args.extend_from_slice(extra);
        self.command(&args).stderr(Stdio::from(log)).spawn().unwrap()
    }

    /// Start the daemon and wait until it answers on the bus.
    fn run_daemon(&mut self) {
        self.run_daemon_with(&[]);
    }

    fn run_daemon_with(&mut self, extra: &[&str]) {
        let child = self.spawn_daemon_with(extra);
        self.daemon = Some(child);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            if self.command(&["state"]).output().unwrap().status.success() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the daemon did not come up:\n{}", self.daemon_log());
    }

    fn daemon_log(&self) -> String {
        std::fs::read_to_string(self.mock.dir.join("daemon.err")).unwrap_or_default()
    }

    fn cli_ok(&self, args: &[&str]) -> String {
        let o = self.command(args).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    }

    /// (open, dnd, count) as the daemon reports it.
    fn state(&self) -> (bool, bool, u32) {
        let s = self.cli_ok(&["state"]);
        let get = |k: &str| kv(&s, k).unwrap_or_else(|| panic!("no {k} in {s:?}")).to_string();
        (get("open") == "true", get("dnd") == "true", get("count").parse().unwrap())
    }

    fn notify(&self, summary: &str, body: &str, actions: &[&str], timeout: i32) -> u32 {
        let r = self
            .client
            .call(Message::call(
                NOTIF_NAME,
                NOTIF_PATH,
                NOTIF_IFACE,
                "Notify",
                vec![
                    Value::s("test-app"),
                    Value::U32(0),
                    Value::s("dialog-information"),
                    Value::s(summary),
                    Value::s(body),
                    Value::strings(actions.iter().copied()),
                    Value::dict_sv(std::iter::empty::<(String, Value)>()),
                    Value::I32(timeout),
                ],
            ))
            .expect("Notify");
        r.body[0].as_u32().unwrap()
    }

    fn signal(&self, member: &str) -> Message {
        loop {
            let m = self.signals.recv_timeout(Duration::from_secs(4)).unwrap_or_else(|_| panic!("no {member} signal\n{}", self.daemon_log()));
            if m.member.as_deref() == Some(member) {
                return m;
            }
        }
    }

    /// Poll until `f` gives something (5 s).
    fn until<T>(&mut self, what: &str, f: impl FnMut(&mut Rig) -> Option<T>) -> T {
        self.until_for(Duration::from_secs(5), what, f)
    }

    fn until_for<T>(&mut self, limit: Duration, what: &str, mut f: impl FnMut(&mut Rig) -> Option<T>) -> T {
        let end = Instant::now() + limit;
        loop {
            if let Some(v) = f(self) {
                return v;
            }
            if Instant::now() > end {
                panic!("timed out waiting for {what}\nmock:\n{}\ndaemon:\n{}", self.mock.lines().join("\n"), self.daemon_log());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Every mapped layer surface the compositor currently has.
    fn surfaces(&mut self) -> Vec<Surf> {
        let from = self.mock.pos();
        self.mock.cmd("state");
        self.mock.wait(from, "the state dump", |l| l.starts_with("state_end"));
        let lines = self.mock.lines();
        lines[from..]
            .iter()
            .filter(|l| l.starts_with("surface "))
            .filter_map(|l| {
                let ns = kv(l, "namespace")?.to_string();
                if kv(l, "mapped") != Some("true") {
                    return None;
                }
                let r = nums(kv(l, "rect")?)?;
                Some(Surf {
                    ns,
                    layer: kv(l, "layer")?.parse().ok()?,
                    anchor: kv(l, "anchor")?.parse().ok()?,
                    zone: kv(l, "zone")?.parse().ok()?,
                    rect: [r[0], r[1], r[2], r[3]],
                    input: kv(l, "input").and_then(nums).map(|v| [v[0], v[1], v[2], v[3]]),
                })
            })
            .collect()
    }

    fn surf(&mut self, ns: &str) -> Option<Surf> {
        self.surfaces().into_iter().find(|s| s.ns == ns)
    }

    /// The panel once it shows exactly `h` logical pixels of content.
    fn panel_ready(&mut self, h: u32) -> Surf {
        self.until("the panel to be drawn at its final size", |r| r.surf("notify-rs").filter(|s| s.rect[3] as u32 == h && s.input.is_some()))
    }

    // ---- layout, computed exactly like the daemon

    fn panel_frame(&mut self, items: &[Notification], hover: Option<HitId>) -> Frame {
        self.panel_frame_with(items, hover, None)
    }

    fn panel_frame_with(&mut self, items: &[Notification], hover: Option<HitId>, media: Option<&MediaView>) -> Frame {
        self.panel_frame_page(items, hover, media, 0)
    }

    fn panel_frame_page(&mut self, items: &[Notification], hover: Option<HitId>, media: Option<&MediaView>, page: usize) -> Frame {
        let refs: Vec<&Notification> = items.iter().collect(); // newest first
        let none = |_: &Notification, _: usize| None;
        let st = PanelState {
            media,
            items: &refs,
            dnd: false,
            now_unix: notify_rs::service::now_unix(),
            hover: hover.as_ref(),
            pressed: None,
            drag: None,
            page,
            max_card_h: OUT_H - 2.0 * panel::MARGIN - 70.0,
            images: &none,
        };
        panel::draw_panel(&mut Painter::new(None, self.scale, &mut self.fonts), &st)
    }

    fn toast_frame(&mut self, items: &[Notification], hover: Option<HitId>) -> Frame {
        let refs: Vec<&Notification> = items.iter().collect();
        let none = |_: &Notification, _: usize| None;
        panel::draw_toasts(&mut Painter::new(None, self.scale, &mut self.fonts), &refs, notify_rs::service::now_unix(), hover.as_ref(), None, &none)
    }

    fn hit_rect(frame: &Frame, id: &HitId) -> (f32, f32) {
        let h = frame.hits.iter().find(|h| &h.id == id).unwrap_or_else(|| panic!("no {id:?} in {:?}", frame.hits.iter().map(|h| &h.id).collect::<Vec<_>>()));
        (h.r.cx(), h.r.cy())
    }

    fn click_in(&mut self, s: &Surf, at: (f32, f32)) {
        self.mock.cmd(&format!("click {} {}", s.rect[0] as f32 + at.0, s.rect[1] as f32 + at.1));
    }

    fn move_in(&mut self, s: &Surf, at: (f32, f32)) {
        self.mock.cmd(&format!("move {} {}", s.rect[0] as f32 + at.0, s.rect[1] as f32 + at.1));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("--- daemon stderr ---\n{}", self.daemon_log());
        }
        if let Some(d) = &mut self.daemon {
            let _ = d.kill();
            let _ = d.wait();
        }
        let _ = self.bus.kill();
        let _ = self.bus.wait();
    }
}

fn note(id: u32, summary: &str, body: &str, actions: &[(&str, &str)]) -> Notification {
    let mut n = sample(id, "test-app", summary, body, 0);
    n.actions = actions.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    n
}

fn pixel(commit: &str, x: usize, y: usize) -> [u8; 4] {
    let path = kv(commit, "png").expect("png dump");
    let img = notify_rs::image::decode(&std::fs::read(path).unwrap()).unwrap();
    let i = (y * img.w + x) * 4;
    [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
}

fn is_commit(l: &str, ns: &str) -> bool {
    l.starts_with("commit") && kv(l, "namespace") == Some(ns)
}

// ---------------------------------------------------------------------------

#[test]
fn a_toast_appears_expires_and_the_notification_stays() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let from = r.mock.pos();
    r.cli_ok(&["send", "-a", "test-app", "-t", "1000", "Hello", "World"]);
    let commit = r.mock.wait(from, "the toast to be drawn", |l| is_commit(l, "notify-rs-toasts"));

    let frame = r.toast_frame(&[note(1, "Hello", "World", &[])], None);
    assert_eq!(kv(&commit, "logical"), Some(format!("{}x{}", frame.w as u32, frame.h.ceil() as u32).as_str()), "the daemon and the layout code agree on the size");
    let card = frame.card.expect("a card");
    let px = pixel(&commit, card.cx() as usize, card.y as usize + 4);
    assert_eq!(px[3], 255, "the card is opaque");
    assert!(px[0] < 70 && px[1] < 70 && px[2] < 70, "dark card, got {px:?}");
    let corner = pixel(&commit, 0, 0);
    assert!(corner[3] < 60, "outside the card it is transparent: {corner:?}");

    let s = r.surf("notify-rs-toasts").expect("toast surface");
    assert_eq!((s.layer, s.anchor, s.zone), (3, 1, 0), "overlay layer, anchored to the top, no exclusive zone");
    let input = s.input.expect("an input region");
    assert!(input[2] < s.rect[2], "only the card takes pointer input, not the transparent margin");
    assert!(r.surf("notify-rs").is_none(), "no panel for a toast");

    r.until("the toast to go away", |r| r.surf("notify-rs-toasts").is_none().then_some(()));
    assert_eq!(r.state(), (false, false, 1), "it stays in the center after the banner is gone");
    r.mock.assert_clean();
}

#[test]
fn the_panel_opens_with_a_scrim_and_a_click_away_closes_it() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let id = r.notify("Mail", "You have one new message", &[], 0);
    r.until("the toast", |r| r.surf("notify-rs-toasts").map(|_| ()));

    r.cli_ok(&["center", "open"]);
    let frame = r.panel_frame(&[note(id, "Mail", "You have one new message", &[])], None);
    let panel = r.panel_ready(frame.h.ceil() as u32);
    assert_eq!(panel.rect[2], frame.w as i32);
    assert_eq!((panel.layer, panel.anchor, panel.zone), (3, 1, 0));
    assert_eq!(panel.rect[0], (1920 - panel.rect[2]) / 2, "centered");
    assert_eq!(panel.rect[1], 0, "right under the bar edge, no margin");

    let scrim = r.surf("notify-rs-scrim").expect("a scrim");
    assert_eq!((scrim.layer, scrim.anchor, scrim.zone), (2, 15, -1), "below the panel, covering everything, never pushing windows");
    assert_eq!(scrim.rect, [0, 0, 1920, 1080]);
    assert!(r.surf("notify-rs-toasts").is_none(), "the toast gives way to the panel");
    assert_eq!(r.state(), (true, false, 1));

    let lines = r.mock.lines().join("\n");
    assert!(lines.contains("keyboard namespace=notify-rs mode=0"), "never steal the keyboard: {lines}");
    assert!(lines.contains("keyboard namespace=notify-rs-scrim mode=0"), "{lines}");

    // the card is drawn
    let commit = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs")).unwrap();
    let card = frame.card.unwrap();
    let px = pixel(&commit, card.cx() as usize, card.y as usize + 4);
    assert_eq!(px[3], 255);
    assert!(px[0] < 70 && px[1] < 70 && px[2] < 70, "{px:?}");

    // a click on empty desktop closes the panel, and only the panel
    r.mock.cmd("click 300 600");
    r.until("the panel to close", |r| (!r.state().0).then_some(()));
    r.until("the surfaces to go", |r| (r.surf("notify-rs").is_none() && r.surf("notify-rs-scrim").is_none()).then_some(()));
    assert_eq!(r.state().2, 1, "closing the panel keeps the notifications");
    r.mock.assert_clean();
}

#[test]
fn clicking_inside_the_card_does_not_close_it_and_toggle_works() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let id = r.notify("Plain", "nothing to click", &[], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(id, "Plain", "nothing to click", &[])];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);

    // the card's empty header area: not a button, must not close
    let card = frame.card.unwrap();
    r.click_in(&panel, (card.x + 6.0, card.y + 6.0));
    std::thread::sleep(Duration::from_millis(300));
    assert!(r.state().0, "still open");
    assert!(r.surf("notify-rs").is_some());

    r.cli_ok(&["center", "toggle"]);
    assert!(!r.state().0);
    r.until("closed", |r| r.surf("notify-rs").is_none().then_some(()));
    r.cli_ok(&["center", "toggle"]);
    assert!(r.state().0);
    r.panel_ready(frame.h.ceil() as u32);
    r.mock.assert_clean();
}

#[test]
fn clicking_an_action_button_sends_the_action_and_closes_the_notification() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let acts = [("default", "Open"), ("reply", "Reply"), ("mark", "Mark as read")];
    let id = r.notify("Mika", "dinner?", &["default", "Open", "reply", "Reply", "mark", "Mark as read"], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(id, "Mika", "dinner?", &acts)];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);

    let at = Rig::hit_rect(&frame, &HitId::Action(id, "reply".into()));
    // hovering shows the pointer cursor
    let from = r.mock.pos();
    r.move_in(&panel, at);
    r.mock.wait(from, "a pointer cursor", |l| l.starts_with("cursor") && kv(l, "shape") == Some("4") && kv(l, "valid") == Some("true"));

    r.click_in(&panel, at);
    let m = r.signal("ActionInvoked");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_str()), (Some(id), Some("reply")));
    let m = r.signal("NotificationClosed");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_u32()), (Some(id), Some(2)));
    assert_eq!(r.state().2, 0);
    r.mock.assert_clean();
}

#[test]
fn clicking_a_notification_runs_its_default_action() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let id = r.notify("Calendar", "Standup in 5 minutes", &["default", "Open"], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(id, "Calendar", "Standup in 5 minutes", &[("default", "Open")])];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);
    let at = Rig::hit_rect(&frame, &HitId::Item(id));
    r.click_in(&panel, (at.0 - 40.0, at.1)); // away from any button
    let m = r.signal("ActionInvoked");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_str()), (Some(id), Some("default")));
    r.mock.assert_clean();
}

#[test]
fn the_close_button_dismisses_one_and_clear_dismisses_the_rest() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let a = r.notify("first", "one", &[], 0);
    let b = r.notify("second", "two", &[], 0);
    let c = r.notify("third", "three", &[], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(c, "third", "three", &[]), note(b, "second", "two", &[]), note(a, "first", "one", &[])];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);

    // the X only exists while hovering: move there first, then press
    let over = Rig::hit_rect(&frame, &HitId::Item(b));
    r.move_in(&panel, (over.0 - 40.0, over.1));
    let hovered = r.panel_frame(&items, Some(HitId::Item(b)));
    let x = Rig::hit_rect(&hovered, &HitId::Close(b));
    // wait for the daemon to have drawn the hover state before clicking
    let from = r.mock.pos();
    r.mock.wait(from, "a redraw for the hover", |l| is_commit(l, "notify-rs"));
    r.click_in(&panel, x);
    let m = r.signal("NotificationClosed");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_u32()), (Some(b), Some(2)), "dismissed by the user");
    assert_eq!(r.state().2, 2);

    // "Clear" in the header
    let items = [note(c, "third", "three", &[]), note(a, "first", "one", &[])];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);
    let clear = Rig::hit_rect(&frame, &HitId::Clear);
    r.click_in(&panel, clear);
    r.until("everything cleared", |r| (r.state().2 == 0).then_some(()));
    r.mock.assert_clean();
}

#[test]
fn the_dnd_toggle_works_and_silences_toasts() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let id = r.notify("seed", "so the list is not empty", &[], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(id, "seed", "so the list is not empty", &[])];
    let frame = r.panel_frame(&items, None);
    let panel = r.panel_ready(frame.h.ceil() as u32);
    let dnd = Rig::hit_rect(&frame, &HitId::Dnd);
    r.click_in(&panel, dnd);
    r.until("do not disturb", |r| r.state().1.then_some(()));
    r.cli_ok(&["center", "close"]);
    r.until("closed", |r| r.surf("notify-rs").is_none().then_some(()));

    r.notify("quiet", "no banner please", &[], 5000);
    std::thread::sleep(Duration::from_millis(500));
    assert!(r.surf("notify-rs-toasts").is_none(), "no toast while DND is on");
    assert_eq!(r.state(), (false, true, 2), "but it is kept");
    r.mock.assert_clean();
}

#[test]
fn clicking_a_toast_hides_it_without_dismissing_the_notification() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let id = r.notify("Build", "finished", &[], 0); // never expires by itself
    let toast = r.until("the toast", |r| r.surf("notify-rs-toasts"));
    let frame = r.toast_frame(&[note(id, "Build", "finished", &[])], None);
    let at = Rig::hit_rect(&frame, &HitId::Item(id));
    let _ = toast;
    let toast = r.until("the toast, final size", |r| r.surf("notify-rs-toasts").filter(|s| s.rect[3] as u32 == frame.h.ceil() as u32));
    r.click_in(&toast, at);
    r.until("the toast to hide", |r| r.surf("notify-rs-toasts").is_none().then_some(()));
    assert_eq!(r.state(), (false, false, 1));
    r.mock.assert_clean();
}

#[test]
fn the_compositor_closing_the_panel_is_handled() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    r.notify("x", "y", &[], 0);
    r.cli_ok(&["center", "open"]);
    r.until("the panel", |r| r.surf("notify-rs"));
    r.mock.cmd("close notify-rs");
    r.until("the daemon to notice", |r| (!r.state().0).then_some(()));
    r.until("scrim gone too", |r| r.surf("notify-rs-scrim").is_none().then_some(()));
    // and it can be opened again
    r.cli_ok(&["center", "open"]);
    r.until("the panel again", |r| r.surf("notify-rs"));
    r.mock.assert_clean();
}

#[test]
fn losing_the_compositor_ends_the_daemon_with_a_message() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    r.mock.cmd("disconnect");
    let mut d = r.daemon.take().unwrap();
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = d.try_wait().unwrap() {
            break s;
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "the daemon is still running after the compositor went away");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    assert!(r.daemon_log().contains("Wayland"), "{}", r.daemon_log());
}

#[test]
fn a_compositor_without_layer_shell_is_refused_before_taking_the_name() {
    let Some(mut r) = Rig::start(&["--without", "layer_shell"]) else { return };
    let mut d = r.spawn_daemon();
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = d.try_wait().unwrap() {
            break s;
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "daemon should have exited");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    let log = r.daemon_log();
    assert!(log.contains("wlr-layer-shell"), "{log}");
    assert!(!r.command(&["state"]).output().unwrap().status.success(), "the notification name must stay free for another daemon");
}

// ---------------------------------------------------------------- media card

const PLAYER: &str = "org.mpris.MediaPlayer2.firefox.instance_1_100";

fn track_view() -> MediaView {
    MediaView {
        identity: "Mock Browser".into(),
        playing: true,
        title: "Song".into(),
        artist: "Band".into(),
        album: "Album".into(),
        position_us: 12_000_000,
        length_us: 200_000_000,
        volume: 0.5,
        muted: false,
        can_seek: true,
        art: None,
    }
}

/// A rig with a playing fake browser and the panel open at its final size.
fn playing_rig(art: Option<String>) -> Option<(Rig, Player, Surf, Frame)> {
    playing_rig_in(Rig::start(&[])?, art)
}

/// The same with a rig that is already set up (environment and all).
fn playing_rig_in(mut r: Rig, art: Option<String>) -> Option<(Rig, Player, Surf, Frame)> {
    let player = Player::start(&r.address, PLAYER, State { status: "Playing".into(), art: art.unwrap_or_default(), ..State::default() });
    r.run_daemon();
    r.cli_ok(&["center", "open"]);
    let frame = r.panel_frame_with(&[], None, Some(&track_view()));
    let panel = r.panel_ready(frame.h.ceil() as u32);
    Some((r, player, panel, frame))
}

fn last_call(p: &Player, prefix: &str) -> Option<String> {
    p.calls().into_iter().rev().find(|c| c.starts_with(prefix))
}

fn wait_call(r: &mut Rig, p: &Player, what: &str, f: impl Fn(&[String]) -> bool) {
    r.until(what, |_| f(&p.calls()).then_some(()));
}

#[test]
fn the_media_buttons_control_the_player() {
    let Some((mut r, p, panel, frame)) = playing_rig(None) else { return };
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::PlayPause));
    wait_call(&mut r, &p, "PlayPause", |c| c.iter().any(|x| x == "PlayPause"));
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Next));
    wait_call(&mut r, &p, "Next", |c| c.iter().any(|x| x == "Next"));
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Prev));
    wait_call(&mut r, &p, "Previous", |c| c.iter().any(|x| x == "Previous"));
    assert_eq!(p.calls(), ["PlayPause", "Next", "Previous"], "one command per click, in order");
    r.mock.assert_clean();
}

#[test]
fn the_volume_slider_follows_clicks_drags_the_wheel_and_mute() {
    let Some((mut r, p, panel, frame)) = playing_rig(None) else { return };
    let vol = frame.volume.expect("a volume slider");
    let at = |f: f32| (vol.x + vol.w * f, vol.cy());

    // click at 80 %
    r.click_in(&panel, at(0.8));
    wait_call(&mut r, &p, "volume 0.80", |c| c.iter().any(|x| x == "SetVolume 0.80"));

    // drag down to 30 %: the last value the player gets is where the knob ended
    r.move_in(&panel, at(0.7));
    r.mock.cmd("press");
    for f in [0.6, 0.5, 0.4, 0.3] {
        r.move_in(&panel, at(f));
    }
    r.mock.cmd("release_button");
    r.until("the drag to end at 0.30", |_| (last_call(&p, "SetVolume").as_deref() == Some("SetVolume 0.30")).then_some(()));

    // the wheel over the slider: 5 % per notch (down = away from you)
    r.move_in(&panel, at(0.3));
    r.mock.cmd("axis 15");
    r.until("0.25", |_| (last_call(&p, "SetVolume").as_deref() == Some("SetVolume 0.25")).then_some(()));
    r.mock.cmd("axis -15");
    r.until("0.30 again", |_| (last_call(&p, "SetVolume").as_deref() == Some("SetVolume 0.30")).then_some(()));

    // mute remembers where it was
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Mute));
    r.until("mute", |_| (last_call(&p, "SetVolume").as_deref() == Some("SetVolume 0.00")).then_some(()));
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Mute));
    r.until("unmute", |_| (last_call(&p, "SetVolume").as_deref() == Some("SetVolume 0.30")).then_some(()));
    r.mock.assert_clean();
}


// ---------------------------------------------------------------- slider helpers

/// Is the slider's groove, at fraction `at` of its track, the colour `c` (default theme)?
fn groove_is(commit: &str, vol: notify_rs::ui::paint::R, at: f32, c: notify_rs::gfx::canvas::Color) -> bool {
    let px = pixel(commit, (vol.x + vol.w * at) as usize, vol.cy() as usize);
    px[..3] == [c.r() as u8, c.g() as u8, c.b() as u8]
}

/// Wait for a drawn panel whose slider is filled at `filled` and shows bare track at `bare`
/// (None: nothing to check there). Pick points a good 0.12 away from the level you expect: the
/// knob is about 0.16 wide, and it is neither "filled" nor "track".
fn wait_slider(r: &mut Rig, vol: notify_rs::ui::paint::R, filled: f32, bare: Option<f32>) {
    use notify_rs::ui::paint::DEFAULT;
    r.until(&format!("the slider filled at {filled} and bare at {bare:?}"), |r| {
        let c = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs"))?;
        (groove_is(&c, vol, filled, DEFAULT.fill) && bare.is_none_or(|b| groove_is(&c, vol, b, DEFAULT.track))).then_some(())
    });
}

fn near(a: Option<f64>, b: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() < 0.006)
}

/// The output device is where the test left it (80 %, not muted) and no call to the sound
/// server ever named it, not even to read it.
fn output_untouched(m: &Mixer) -> bool {
    near(m.level(), 0.80) && !m.muted() && !m.log().iter().any(|l| l.contains("DEFAULT") || l.contains("sink"))
}

// ---------------------------------------------------------------- pages

/// Notifications that only differ by id (so every page has the same height), newest first.
fn paged_items(ids: &[u32]) -> Vec<Notification> {
    let mut v: Vec<Notification> = ids.iter().map(|&id| note(id, "note", "body", &[("default", "Open")])).collect();
    v.sort_by_key(|n| std::cmp::Reverse(n.id));
    v
}

/// Click and wait until the daemon has drawn what the click caused.
fn click_and_redraw(r: &mut Rig, panel: &Surf, at: (f32, f32)) {
    let from = r.mock.pos();
    r.click_in(panel, at);
    r.mock.wait(from, "a redraw after the click", |l| is_commit(l, "notify-rs"));
}

/// Click a notification (it runs its default action and goes away) and check which one it was.
fn click_note(r: &mut Rig, panel: &Surf, frame: &Frame, id: u32) {
    let from = r.mock.pos();
    r.click_in(panel, Rig::hit_rect(frame, &HitId::Item(id)));
    let m = r.signal("ActionInvoked");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_str()), (Some(id), Some("default")), "the click should have hit notification {id}");
    r.mock.wait(from, "a redraw after the notification went away", |l| is_commit(l, "notify-rs"));
}

#[test]
fn the_panel_shows_three_notifications_and_the_pager_turns_the_pages() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let ids: Vec<u32> = (0..7).map(|_| r.notify("note", "body", &["default", "Open"], 0)).collect();
    r.cli_ok(&["center", "open"]);
    let mut items = paged_items(&ids);
    let f = |r: &mut Rig, items: &[Notification], page| r.panel_frame_page(items, None, None, page);
    let f0 = f(&mut r, &items, 0);
    assert_eq!((f0.pages, f0.page), (3, 0));
    let panel = r.panel_ready(f0.h.ceil() as u32);
    let (hi, lo) = (ids[6], ids[0]);

    // arrows forward, then back
    click_and_redraw(&mut r, &panel, Rig::hit_rect(&f0, &HitId::PageNext));
    let f1 = f(&mut r, &items, 1);
    click_and_redraw(&mut r, &panel, Rig::hit_rect(&f1, &HitId::PageNext));
    let f2 = f(&mut r, &items, 2);
    click_and_redraw(&mut r, &panel, Rig::hit_rect(&f2, &HitId::PagePrev));
    // the dots jump straight to a page
    click_and_redraw(&mut r, &panel, Rig::hit_rect(&f1, &HitId::PageDot(0)));
    click_and_redraw(&mut r, &panel, Rig::hit_rect(&f0, &HitId::PageDot(2)));
    // we are on the last page now: it holds the oldest notification, and it is the one that answers
    click_note(&mut r, &panel, &f2, lo);
    items.retain(|n| n.id != lo);

    // six left, two pages: the last page is gone, so we are shown the one before it (still 3 per page)
    let f1 = f(&mut r, &items, 1);
    assert_eq!((f1.pages, f1.page), (2, 1));
    assert_eq!(panel_ids(&f1), items[3..].iter().map(|n| n.id).collect::<Vec<_>>());
    let mid = items[3].id;
    click_note(&mut r, &panel, &f1, mid);
    items.retain(|n| n.id != mid);
    // five left: page 1 holds two
    let f1 = f(&mut r, &items, 1);
    assert_eq!(panel_ids(&f1).len(), 2);
    let next = items[3].id;
    click_note(&mut r, &panel, &f1, next);
    items.retain(|n| n.id != next);
    // four left: page 1 holds one
    let f1 = f(&mut r, &items, 1);
    assert_eq!(panel_ids(&f1).len(), 1);
    let last = items[3].id;
    click_note(&mut r, &panel, &f1, last);
    items.retain(|n| n.id != last);

    // three left: no pager any more, and the card is shorter by its row
    let f0 = f(&mut r, &items, 0);
    assert_eq!(f0.pages, 1);
    assert!(!f0.hits.iter().any(|h| matches!(h.id, HitId::PagePrev | HitId::PageNext | HitId::PageDot(_))));
    let panel = r.panel_ready(f0.h.ceil() as u32);
    click_note(&mut r, &panel, &f0, hi);
    assert_eq!(r.state().2, 2);
    r.mock.assert_clean();
}

fn panel_ids(f: &Frame) -> Vec<u32> {
    f.hits.iter().filter_map(|h| if let HitId::Item(i) = h.id { Some(i) } else { None }).collect()
}

#[test]
fn the_wheel_over_the_list_turns_one_page_per_notch() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon();
    let ids: Vec<u32> = (0..4).map(|_| r.notify("note", "body", &["default", "Open"], 0)).collect();
    r.cli_ok(&["center", "open"]);
    let items = paged_items(&ids);
    let f0 = r.panel_frame_page(&items, None, None, 0);
    let f1 = r.panel_frame_page(&items, None, None, 1);
    let panel = r.panel_ready(f0.h.ceil() as u32);
    let over_list = Rig::hit_rect(&f0, &HitId::List);
    r.move_in(&panel, (over_list.0, f0.list_view.unwrap().y + 2.0));

    // a notch down (away from you) is the next page
    let from = r.mock.pos();
    r.mock.cmd("axis 15");
    r.mock.wait(from, "page 2 drawn", |l| is_commit(l, "notify-rs"));
    // and a notch up goes back
    std::thread::sleep(Duration::from_millis(300)); // a fling's rapid notches are ignored; a deliberate one is not
    let from = r.mock.pos();
    r.mock.cmd("axis -15");
    r.mock.wait(from, "page 1 drawn again", |l| is_commit(l, "notify-rs"));
    // forward again and the oldest is on screen
    std::thread::sleep(Duration::from_millis(300));
    let from = r.mock.pos();
    r.mock.cmd("axis 15");
    r.mock.wait(from, "page 2 drawn", |l| is_commit(l, "notify-rs"));
    click_note(&mut r, &panel, &f1, ids[0]);
    r.mock.assert_clean();
}


// ---------------------------------------------------------------- per-app volume

/// The fake player is Firefox ("Mock Browser" on org.mpris.MediaPlayer2.firefox...); its track is "Song".
const FIREFOX: u32 = 77;
const OTHER_TAB: u32 = 78;
const MPV: u32 = 40;

/// A sound server with: the output at 80 %, mpv at 90 %, an idle Firefox tab at 55 %, and the
/// Firefox stream that is playing the track at 30 %.
fn app_server() -> Mixer {
    let m = Mixer::wpctl(0.80);
    m.stream(MPV, 0.90);
    m.stream(OTHER_TAB, 0.55);
    m.stream(FIREFOX, 0.30);
    m.dump(&[
        node_json(MPV, "running", "mpv", "mpv", "a video"),
        node_json(OTHER_TAB, "idle", "Firefox", "firefox", "Some other tab"),
        node_json(FIREFOX, "running", "Firefox", "firefox", "Song - YouTube Music"),
    ]);
    m
}

/// Nothing but the Firefox stream has been written to.
fn only_firefox_was_written(m: &Mixer) -> bool {
    m.writes().iter().all(|l| l.split_whitespace().nth(1) == Some(&FIREFOX.to_string()))
}

#[test]
fn the_slider_controls_only_this_players_stream() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let Some((mut r, p, panel, frame)) = playing_rig_in(r, None) else { return };
    let vol = frame.volume.expect("a volume slider");
    let at = |f: f32| (vol.x + vol.w * f, vol.cy());

    // the slider shows the stream's 30 %: not the output's 80 %, not the player's own 50 %
    wait_slider(&mut r, vol, 0.15, Some(0.45));

    r.click_in(&panel, at(0.6));
    r.until("the stream at 0.60", |_| near(mixer.stream_level(FIREFOX), 0.60).then_some(()));

    // drag
    r.move_in(&panel, at(0.6));
    r.mock.cmd("press");
    for f in [0.5, 0.4, 0.3, 0.2] {
        r.move_in(&panel, at(f));
    }
    r.mock.cmd("release_button");
    r.until("the stream at 0.20", |_| near(mixer.stream_level(FIREFOX), 0.20).then_some(()));

    // wheel
    r.move_in(&panel, at(0.2));
    r.mock.cmd("axis -15");
    r.until("0.25", |_| near(mixer.stream_level(FIREFOX), 0.25).then_some(()));

    // mute is this stream's mute
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Mute));
    r.until("stream muted", |_| mixer.stream_muted(FIREFOX).then_some(()));
    assert!(near(mixer.stream_level(FIREFOX), 0.25), "muting keeps the level");
    // moving the slider while muted brings the sound back
    r.click_in(&panel, at(0.5));
    r.until("0.50 and unmuted", |_| (near(mixer.stream_level(FIREFOX), 0.50) && !mixer.stream_muted(FIREFOX)).then_some(()));

    // somebody changes it in pwvucontrol: the open panel follows
    wait_slider(&mut r, vol, 0.35, Some(0.65));
    mixer.stream(FIREFOX, 0.90);
    wait_slider(&mut r, vol, 0.75, None);

    // nothing else moved: not the output, not mpv, not the other tab, not the player's own volume
    assert!(output_untouched(&mixer), "the output was touched: {:?}", mixer.log());
    assert!(near(mixer.stream_level(MPV), 0.90) && near(mixer.stream_level(OTHER_TAB), 0.55));
    assert!(only_firefox_was_written(&mixer), "{:?}", mixer.writes());
    assert!(p.calls().iter().all(|c| !c.starts_with("SetVolume")), "{:?}", p.calls());
    // the stream was looked up once, not on every poll
    assert!(mixer.dump_calls() <= 2, "pw-dump ran {} times", mixer.dump_calls());
    r.mock.assert_clean();
}

/// The default, with nothing set: the output volume is out of reach, for the slider and the CLI alike.
#[test]
fn by_default_the_output_volume_cannot_be_changed_only_the_players_stream() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_fake_path_only(&mixer);
    let Some((mut r, _p, panel, frame)) = playing_rig_in(r, None) else { return };
    let vol = frame.volume.expect("a volume slider");
    wait_slider(&mut r, vol, 0.15, Some(0.45)); // shows the stream's 30 %, not the output's 80 %
    r.click_in(&panel, (vol.x + vol.w * 0.6, vol.cy()));
    r.until("the stream at 0.60", |_| near(mixer.stream_level(FIREFOX), 0.60).then_some(()));
    r.click_in(&panel, Rig::hit_rect(&frame, &HitId::Mute));
    r.until("the stream muted", |_| mixer.stream_muted(FIREFOX).then_some(()));
    assert_eq!(r.cli_ok(&["vol", "-10"]), "50");
    assert!(near(mixer.stream_level(FIREFOX), 0.50));
    // the output was never written to, read as a target, or muted
    assert!(output_untouched(&mixer), "{:?}", mixer.log());
    assert!(only_firefox_was_written(&mixer), "{:?}", mixer.writes());
    r.mock.assert_clean();
}

#[test]
fn a_player_without_a_stream_gets_its_own_volume_changed_and_nothing_else() {
    let mixer = Mixer::wpctl(0.80);
    mixer.stream(MPV, 0.90);
    mixer.dump(&[node_json(MPV, "running", "mpv", "mpv", "a video")]); // no Firefox stream at all
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let Some((mut r, p, panel, frame)) = playing_rig_in(r, None) else { return };
    let vol = frame.volume.expect("a volume slider");

    // the player's own 50 % is shown and moved
    wait_slider(&mut r, vol, 0.35, Some(0.65));
    r.click_in(&panel, (vol.x + vol.w * 0.8, vol.cy()));
    wait_call(&mut r, &p, "volume 0.80", |c| c.iter().any(|x| x == "SetVolume 0.80"));
    // and neither the output nor somebody else's stream was touched
    assert!(mixer.writes().is_empty(), "{:?}", mixer.writes());
    r.mock.assert_clean();
}

#[test]
fn when_the_stream_ends_the_slider_falls_back_and_finds_the_new_one() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let Some((mut r, p, panel, frame)) = playing_rig_in(r, None) else { return };
    let vol = frame.volume.expect("a volume slider");
    wait_slider(&mut r, vol, 0.15, Some(0.45));

    // the browser drops its streams (a paused tab is cleaned up, say)
    mixer.end_stream(FIREFOX);
    mixer.end_stream(OTHER_TAB);
    mixer.dump(&[node_json(MPV, "running", "mpv", "mpv", "a video")]);
    wait_slider(&mut r, vol, 0.35, Some(0.65)); // the player's own 50 % again
    r.click_in(&panel, (vol.x + vol.w * 0.8, vol.cy()));
    wait_call(&mut r, &p, "volume 0.80", |c| c.iter().any(|x| x == "SetVolume 0.80"));
    assert!(mixer.writes().is_empty(), "nothing was written to the sound server: {:?}", mixer.writes());

    // a new stream appears: the slider goes back to it
    mixer.stream(79, 0.40);
    mixer.dump(&[node_json(MPV, "running", "mpv", "mpv", "a video"), node_json(79, "running", "Firefox", "firefox", "Song")]);
    r.until_for(Duration::from_secs(12), "the new stream's 40 %", |r| {
        let c = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs"))?;
        (groove_is(&c, vol, 0.25, notify_rs::ui::paint::DEFAULT.fill) && groove_is(&c, vol, 0.55, notify_rs::ui::paint::DEFAULT.track)).then_some(())
    });
    r.click_in(&panel, (vol.x + vol.w * 0.7, vol.cy()));
    r.until("the new stream at 0.70", |_| near(mixer.stream_level(79), 0.70).then_some(()));
    assert!(output_untouched(&mixer) && near(mixer.stream_level(MPV), 0.90), "{:?}", mixer.log());
    r.mock.assert_clean();
}

#[test]
fn the_cli_changes_the_players_stream_too() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let p = Player::start(&r.address, PLAYER, State { status: "Playing".into(), ..State::default() });

    assert_eq!(r.cli_ok(&["vol", "40"]), "40");
    assert!(near(mixer.stream_level(FIREFOX), 0.40));
    assert_eq!(r.cli_ok(&["vol", "+5"]), "45");
    assert!(near(mixer.stream_level(FIREFOX), 0.45));
    assert_eq!(r.cli_ok(&["vol", "-60"]), "0", "clamped at zero");
    assert_eq!(r.cli_ok(&["vol", "250"]), "100", "and at 100 %");
    // the bar's scroll wheel is "vol +5": it brings the sound back if the stream was muted
    mixer.stream(FIREFOX, 0.30);
    mixer.mute_stream(FIREFOX, true);
    assert_eq!(r.cli_ok(&["vol", "+5"]), "35");
    assert!(!mixer.stream_muted(FIREFOX));
    // a louder-than-100 % setting is not pulled down by "up"
    mixer.stream(FIREFOX, 1.20);
    assert_eq!(r.cli_ok(&["vol", "+5"]), "120");
    assert!(near(mixer.stream_level(FIREFOX), 1.20));
    mixer.stream(FIREFOX, 0.30);
    assert!(r.cli_ok(&["status"]).ends_with("vol 30%"), "{}", r.cli_ok(&["status"]));
    assert!(output_untouched(&mixer) && near(mixer.stream_level(MPV), 0.90) && near(mixer.stream_level(OTHER_TAB), 0.55), "{:?}", mixer.log());
    assert!(only_firefox_was_written(&mixer), "{:?}", mixer.writes());
    assert!(p.calls().iter().all(|c| !c.starts_with("SetVolume")), "{:?}", p.calls());

    // no stream for the player: the player's own volume, and still nothing else
    mixer.end_stream(FIREFOX);
    mixer.dump(&[node_json(MPV, "running", "mpv", "mpv", "a video")]);
    let writes = mixer.writes().len();
    assert_eq!(r.cli_ok(&["vol", "70"]), "70");
    assert_eq!(last_call(&p, "SetVolume").as_deref(), Some("SetVolume 0.70"));
    assert_eq!(mixer.writes().len(), writes, "the sound server was left alone");
}

#[test]
fn a_broken_pw_dump_is_the_same_as_no_stream() {
    let mixer = app_server();
    mixer.break_dump();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let p = Player::start(&r.address, PLAYER, State { status: "Playing".into(), ..State::default() });
    assert_eq!(r.cli_ok(&["vol", "60"]), "60");
    assert_eq!(last_call(&p, "SetVolume").as_deref(), Some("SetVolume 0.60"));
    assert!(mixer.writes().is_empty(), "{:?}", mixer.writes());
}

#[test]
fn a_wpctl_that_stops_answering_falls_back_to_the_player_and_recovers() {
    let mixer = app_server();
    mixer.break_it();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_app_mixer(&mixer);
    let Some((mut r, p, panel, frame)) = playing_rig_in(r, None) else { return };
    let vol = frame.volume.expect("a volume slider");
    let at = |f: f32| (vol.x + vol.w * f, vol.cy());

    // the player's own 50 % is what is shown, and what the slider moves
    wait_slider(&mut r, vol, 0.35, Some(0.65));
    r.click_in(&panel, at(0.8));
    wait_call(&mut r, &p, "volume 0.80", |c| c.iter().any(|x| x == "SetVolume 0.80"));
    assert!(only_firefox_was_written(&mixer), "even a failing write only ever names the stream: {:?}", mixer.log());

    // the sound server comes back (the panel polls once a second)
    mixer.repair();
    wait_slider(&mut r, vol, 0.15, Some(0.45)); // the stream's 30 %
    let before = p.calls().len();
    r.click_in(&panel, at(0.6));
    r.until("the stream at 0.60", |_| near(mixer.stream_level(FIREFOX), 0.60).then_some(()));
    assert_eq!(p.calls().len(), before, "back on the stream, the player is left alone");
    assert!(output_untouched(&mixer) && near(mixer.stream_level(MPV), 0.90), "{:?}", mixer.log());
    assert!(only_firefox_was_written(&mixer), "{:?}", mixer.writes());
    r.mock.assert_clean();
}

#[test]
fn player_mode_leaves_the_sound_server_alone() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    r.use_fake_server(&mixer, "player");
    let p = Player::start(&r.address, PLAYER, State { status: "Playing".into(), ..State::default() });
    assert_eq!(r.cli_ok(&["vol", "70"]), "70");
    assert_eq!(last_call(&p, "SetVolume").as_deref(), Some("SetVolume 0.70"));
    assert!(r.cli_ok(&["status"]).ends_with("vol 70%"), "status reads the player's own volume back: {}", r.cli_ok(&["status"]));
    assert!(mixer.log().is_empty(), "not even a read: {:?}", mixer.log());
}

/// 0.3.0 could aim the slider at the output device with these. They are gone now, and
/// what is left of them is the default: the player's own stream.
#[test]
fn the_old_settings_for_the_output_volume_now_mean_the_players_stream() {
    let mixer = app_server();
    let Some(mut r) = Rig::start(&[]) else { return };
    let p = Player::start(&r.address, PLAYER, State { status: "Playing".into(), ..State::default() });
    for old in ["output", "system", "global", "wpctl", "pactl", "pulse"] {
        r.use_fake_server(&mixer, old);
        r.env.push(("NOTIFY_RS_MIXER", "pactl".into())); // a variable that no longer exists
        mixer.stream(FIREFOX, 0.30);
        assert_eq!(r.cli_ok(&["vol", "40"]), "40", "{old}");
        assert!(near(mixer.stream_level(FIREFOX), 0.40), "{old}");
        assert!(r.cli_ok(&["status"]).ends_with("vol 40%"), "{old}: {}", r.cli_ok(&["status"]));
        r.env.retain(|(k, _)| *k != "NOTIFY_RS_MIXER");
    }
    assert!(output_untouched(&mixer), "{:?}", mixer.log());
    assert!(only_firefox_was_written(&mixer), "{:?}", mixer.writes());
    assert!(p.calls().iter().all(|c| !c.starts_with("SetVolume")), "{:?}", p.calls());
}

#[test]
fn seeking_commits_where_the_knob_is_released() {
    let Some((mut r, p, panel, frame)) = playing_rig(None) else { return };
    let seek = frame.seek.expect("a seek bar");
    let at = |f: f32| (seek.x + seek.w * f, seek.cy());

    // a plain click at 25 % of 200 s
    r.click_in(&panel, at(0.25));
    r.until("SetPosition near 50 s", |_| {
        last_call(&p, "SetPosition").and_then(|c| c.rsplit(' ').next().and_then(|n| n.parse::<i64>().ok())).filter(|us| (us - 50_000_000).abs() < 1_000_000).map(|_| ())
    });
    assert!(last_call(&p, "SetPosition").unwrap().contains("/org/mock/track/1"), "addressed to the track: {:?}", p.calls());

    // dragging does not seek until release
    let before = p.calls().len();
    r.move_in(&panel, at(0.5));
    r.mock.cmd("press");
    r.move_in(&panel, at(0.6));
    r.move_in(&panel, at(0.75));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(p.calls().len(), before, "no seeking while the knob is held: {:?}", p.calls());
    r.mock.cmd("release_button");
    r.until("SetPosition near 150 s", |_| {
        last_call(&p, "SetPosition").and_then(|c| c.rsplit(' ').next().and_then(|n| n.parse::<i64>().ok())).filter(|us| (us - 150_000_000).abs() < 1_000_000).map(|_| ())
    });
    assert_eq!(p.calls().len(), before + 1, "exactly one seek for the whole drag");
    r.mock.assert_clean();
}

#[test]
fn cover_art_from_a_file_url_is_drawn() {
    let Some(mut r) = Rig::start(&[]) else { return };
    let png = notify_rs::gfx::png_write::encode_rgba(300, 300, &[200, 30, 30, 255].repeat(300 * 300));
    let path = r.mock.dir.join("cover.png");
    std::fs::write(&path, png).unwrap();
    let _p = Player::start(&r.address, PLAYER, State { status: "Paused".into(), art: format!("file://{}", path.display()), ..State::default() });
    r.run_daemon();
    r.cli_ok(&["center", "open"]);
    let red = |commit: &str| {
        let img = notify_rs::image::decode(&std::fs::read(kv(commit, "png").unwrap()).unwrap()).unwrap();
        img.rgba.chunks(4).filter(|p| (p[0] as i32 - 200).abs() < 8 && (p[1] as i32 - 30).abs() < 8 && (p[2] as i32 - 30).abs() < 8 && p[3] == 255).count()
    };
    r.until("the cover to appear", |r| {
        let c = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs"))?;
        (red(&c) > 4500).then_some(())
    });
    r.mock.assert_clean();
}

#[test]
fn the_clock_redraws_once_a_second_while_playing_and_not_at_all_when_paused() {
    let Some((mut r, p, _panel, _frame)) = playing_rig(None) else { return };
    let commits = |r: &mut Rig| r.mock.lines().iter().filter(|l| is_commit(l, "notify-rs")).count();
    std::thread::sleep(Duration::from_millis(300));
    let a = commits(&mut r);
    std::thread::sleep(Duration::from_millis(2300));
    let b = commits(&mut r);
    assert!((2..=4).contains(&(b - a)), "about one redraw per second while playing, got {}", b - a);

    p.announce(|s| s.status = "Paused".into());
    std::thread::sleep(Duration::from_millis(600)); // the pause itself redraws the button
    let a = commits(&mut r);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(commits(&mut r), a, "a paused player must not make the panel redraw");
    r.mock.assert_clean();
}

#[test]
fn fractional_scales_get_matching_buffers_and_clicks_still_land() {
    let Some(mut r) = Rig::start(&[]) else { return };
    r.mock.cmd("scale 180"); // 1.5x
    r.scale = 1.5;
    r.run_daemon();
    let id = r.notify("Mika", "dinner?", &["default", "Open", "reply", "Reply"], 0);
    r.cli_ok(&["center", "open"]);
    let items = [note(id, "Mika", "dinner?", &[("default", "Open"), ("reply", "Reply")])];
    let frame = r.panel_frame(&items, None);
    let (w, h) = (frame.w as i32, frame.h.ceil() as i32);
    r.panel_ready(h as u32);
    let want = format!("{}x{}", (w * 180 + 60) / 120, (h * 180 + 60) / 120);
    r.until("a 1.5x buffer", |r| r.mock.lines().iter().rev().find(|l| is_commit(l, "notify-rs")).filter(|l| kv(l, "buffer") == Some(want.as_str()) && kv(l, "viewport") == Some(format!("{w}x{h}").as_str())).map(|_| ()));

    // the compositor moves the panel to a 2x output
    r.mock.cmd("scale 240");
    r.scale = 2.0;
    let frame2 = r.panel_frame(&items, None);
    let (w2, h2) = (frame2.w as i32, frame2.h.ceil() as i32);
    let want = format!("{}x{}", w2 * 2, h2 * 2);
    r.until("a 2x buffer", |r| r.mock.lines().iter().rev().find(|l| is_commit(l, "notify-rs")).filter(|l| kv(l, "buffer") == Some(want.as_str())).map(|_| ()));
    let panel = r.until("the panel at its 2x size", |r| r.surf("notify-rs").filter(|s| s.rect[3] == h2));

    let at = Rig::hit_rect(&frame2, &HitId::Action(id, "reply".into()));
    r.click_in(&panel, at);
    let m = r.signal("ActionInvoked");
    assert_eq!((m.body[0].as_u32(), m.body[1].as_str()), (Some(id), Some("reply")));
    r.mock.assert_clean();
}

#[test]
fn the_retro_theme_reaches_toasts_and_panel_and_can_be_switched_while_open() {
    use notify_rs::ui::paint::RETRO;
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon_with(&["--theme", "retro"]);
    let bw = (r.scale.round() as usize).max(1);
    let outline = [0, 0, 0, 255];
    let hi = [0xff, 0xff, 0xff, 255];
    assert_eq!([RETRO.outline.r() as u8, RETRO.outline.g() as u8, RETRO.outline.b() as u8, RETRO.outline.a() as u8], outline);
    assert_eq!([RETRO.hi.r() as u8, RETRO.hi.g() as u8, RETRO.hi.b() as u8, RETRO.hi.a() as u8], hi);

    // a toast: square, with a bevel, so its very corner pixel is the light edge
    let from = r.mock.pos();
    let id = r.notify("Mail", "You have one new message", &[], 0);
    let commit = r.mock.wait(from, "the toast to be drawn", |l| is_commit(l, "notify-rs-toasts"));
    let toast = r.toast_frame(&[note(id, "Mail", "You have one new message", &[])], None).card.unwrap();
    assert_eq!(pixel(&commit, toast.x as usize, toast.y as usize), outline, "retro toast corner is a black outline");
    assert_eq!(pixel(&commit, toast.x as usize + bw, toast.y as usize + bw), hi, "then the light bevel");

    // the panel
    r.cli_ok(&["center", "open"]);
    let frame = r.panel_frame(&[note(id, "Mail", "You have one new message", &[])], None);
    r.panel_ready(frame.h.ceil() as u32);
    let card = frame.card.unwrap();
    let corner = |r: &mut Rig| {
        let c = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs")).unwrap();
        (pixel(&c, card.x as usize, card.y as usize), pixel(&c, card.x as usize + bw, card.y as usize + bw))
    };
    assert_eq!(corner(&mut r), (outline, hi), "retro panel: black outline, then the light bevel");
    let body = {
        let c = r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs")).unwrap();
        pixel(&c, card.cx() as usize, card.y as usize + 4)
    };
    assert!(body[0] > 150 && body[3] == 255, "a light gray window, got {body:?}");

    // back to the default look without closing anything
    let from = r.mock.pos();
    r.cli_ok(&["theme", "default"]);
    let commit = r.mock.wait(from, "the open panel to be redrawn", |l| is_commit(l, "notify-rs"));
    assert!(pixel(&commit, card.x as usize, card.y as usize)[3] < 255, "rounded again");
    let body = pixel(&commit, card.cx() as usize, card.y as usize + 4);
    assert!(body[0] < 70 && body[1] < 70 && body[2] < 70, "dark again, got {body:?}");
    assert_eq!(r.state(), (true, false, 1), "switching changed nothing else");

    // and forth
    let from = r.mock.pos();
    r.cli_ok(&["theme", "toggle"]);
    let commit = r.mock.wait(from, "the panel to be redrawn", |l| is_commit(l, "notify-rs"));
    assert_eq!(pixel(&commit, card.x as usize, card.y as usize), outline, "retro again");

    // the layout did not move: clicks computed for one theme land in the other
    let panel = r.surf("notify-rs").expect("panel");
    assert_eq!(panel.rect[3], frame.h.ceil() as i32, "same height in both themes");
    r.mock.assert_clean();
}

#[test]
fn the_retrodark_theme_reaches_toasts_and_panel_and_toggle_goes_round_all_three() {
    use notify_rs::ui::paint::RETRODARK;
    let Some(mut r) = Rig::start(&[]) else { return };
    r.run_daemon_with(&["--theme", "retrodark"]);
    let bw = (r.scale.round() as usize).max(1);
    let rgba = |c: notify_rs::gfx::canvas::Color| [c.r() as u8, c.g() as u8, c.b() as u8, 255];
    let (outline, hi, base) = (rgba(RETRODARK.outline), rgba(RETRODARK.hi), [0x28, 0x2c, 0x34, 255]);

    // a toast: square and bevelled like retro, on the dark base
    let from = r.mock.pos();
    let id = r.notify("Mail", "You have one new message", &[], 0);
    let commit = r.mock.wait(from, "the toast to be drawn", |l| is_commit(l, "notify-rs-toasts"));
    let toast = r.toast_frame(&[note(id, "Mail", "You have one new message", &[])], None).card.unwrap();
    assert_eq!(pixel(&commit, toast.x as usize, toast.y as usize), outline, "the corner is the outline");
    assert_eq!(pixel(&commit, toast.x as usize + bw, toast.y as usize + bw), hi, "then the light bevel");
    assert_eq!(pixel(&commit, toast.cx() as usize, toast.y as usize + 4), base, "on the #282C34 face");

    // the panel
    r.cli_ok(&["center", "open"]);
    let frame = r.panel_frame(&[note(id, "Mail", "You have one new message", &[])], None);
    r.panel_ready(frame.h.ceil() as u32);
    let card = frame.card.unwrap();
    let look = |c: &str| {
        (pixel(c, card.x as usize, card.y as usize), pixel(c, card.x as usize + bw, card.y as usize + bw), pixel(c, card.cx() as usize, card.y as usize + 4))
    };
    let last = |r: &mut Rig| r.mock.lines().into_iter().rev().find(|l| is_commit(l, "notify-rs")).unwrap();
    let c = last(&mut r);
    assert_eq!(look(&c), (outline, hi, base), "retrodark panel: outline, light bevel, #282C34");

    // toggle goes retrodark -> default -> retro -> retrodark, redrawing the open panel each time
    let mut seen = Vec::new();
    for _ in 0..3 {
        let from = r.mock.pos();
        r.cli_ok(&["theme", "toggle"]);
        let commit = r.mock.wait(from, "the panel to be redrawn", |l| is_commit(l, "notify-rs"));
        seen.push(look(&commit));
    }
    let [def, retro, dark] = [&seen[0], &seen[1], &seen[2]];
    assert!(def.0[3] < 255, "first toggle: default, rounded: {def:?}");
    assert!(def.2[0] < 70 && def.2[1] < 70 && def.2[2] < 70, "default is dark but not retrodark: {def:?}");
    assert_ne!(def.2, base, "default has its own colours");
    assert_eq!(retro.0, [0, 0, 0, 255], "second toggle: retro, black outline");
    assert!(retro.2[0] > 150, "retro: light gray face, got {:?}", retro.2);
    assert_eq!(dark, &(outline, hi, base), "third toggle: back to retrodark");
    assert_eq!(r.state(), (true, false, 1), "switching changed nothing else");

    // the layout did not move
    let panel = r.surf("notify-rs").expect("panel");
    assert_eq!(panel.rect[3], frame.h.ceil() as i32, "same height in every theme");
    r.mock.assert_clean();
}
