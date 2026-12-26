//! The volume of one player: its own stream in the sound server, the slider you see
//! for it in the Playback tab of pwvucontrol / pavucontrol.
//!
//! Browsers keep their own per-player volume (MPRIS `Volume`) and are free to reset
//! it, which is why moving only that one does not stick. This module finds the
//! player's playback stream with `pw-dump` and reads and sets it with `wpctl`, the
//! small command line tools that ship with PipeWire / WirePlumber. Nothing is
//! linked and no shell is involved: the tools are started directly with fixed
//! arguments, and `wpctl` is only ever given the id of that one stream. The volume
//! of the output device (what the keyboard volume keys turn) is never read or
//! written here.
//!
//! When the player has no stream (nothing is playing yet), the caller falls back to
//! the volume the player reports over MPRIS. `NOTIFY_RS_VOLUME=player` skips the
//! sound server altogether and always uses that.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use crate::json::{self, Json};
use crate::model::{Snapshot, Status};

/// Sound servers allow a little above 100 %; nothing here sets more than that.
const MAX_LEVEL: f64 = 1.5;

/// One call to a mixer tool never takes longer than this.
const TIMEOUT: Duration = Duration::from_secs(2);

/// After a search that found no stream, wait this long before searching again.
const MISS_TTL: Duration = Duration::from_secs(3);

/// The most `pw-dump` output that is read.
const DUMP_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vol {
    /// 1.0 is 100 %; the sound server may be set higher.
    pub level: f64,
    pub muted: bool,
}

impl Vol {
    /// The part a 0..100 % slider can show.
    pub fn shown(&self) -> f64 {
        self.level.clamp(0.0, 1.0)
    }
}

/// What the volume controls are wired to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The player's own stream in the sound server (default).
    App,
    /// Only the volume the player itself reports over MPRIS.
    Player,
}

/// `NOTIFY_RS_VOLUME` = `app` (default) | `player`. Anything else, including the
/// `output`, `wpctl` and `pactl` that 0.3.0 accepted, means `app`: there is no way
/// left to aim the slider at the output device.
pub fn parse_mode(volume: Option<&str>) -> Mode {
    match volume.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("player" | "mpris") => Mode::Player,
        _ => Mode::App,
    }
}

pub fn mode() -> Mode {
    parse_mode(std::env::var("NOTIFY_RS_VOLUME").ok().as_deref())
}

/// Which player a stream has to belong to.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    /// `org.mpris.MediaPlayer2.librewolf.instance_1_42`
    pub bus: String,
    /// `LibreWolf`
    pub identity: String,
    pub title: String,
    pub playing: bool,
}

impl Who {
    pub fn of(s: &Snapshot) -> Who {
        Who { bus: s.bus_name.clone(), identity: s.identity.clone(), title: s.track.title.clone(), playing: s.status == Status::Playing }
    }

    /// How well a stream's names (application.name, binary, ...) fit this player:
    /// 2 = one is the same as the player's name, 1 = one contains the other, 0 = no match.
    pub fn score(&self, names: &[&str]) -> u8 {
        let tail = self.bus.trim_start_matches("org.mpris.MediaPlayer2.");
        let tokens: Vec<String> = [self.identity.as_str(), tail.split('.').next().unwrap_or("")].iter().map(|t| norm(t)).filter(|t| t.chars().count() >= 3).collect();
        let mut best = 0;
        for n in names.iter().map(|n| norm(n)).filter(|n| n.chars().count() >= 3) {
            for t in &tokens {
                if n == *t {
                    best = 2;
                } else if n.contains(t.as_str()) || t.contains(n.as_str()) {
                    best = best.max(1);
                }
            }
        }
        best
    }
}

/// Lower case letters and digits only, so "Google Chrome" and "google-chrome" meet.
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// `wpctl`, aimed at one playback stream (a PipeWire node id).
#[derive(Clone, Debug)]
pub struct Sys {
    bin: PathBuf,
    node: u32,
}

impl Sys {
    pub fn stream(bin: PathBuf, node: u32) -> Sys {
        Sys { bin, node }
    }

    /// Volume and mute state; None when the sound server does not answer.
    pub fn get(&self) -> Option<Vol> {
        parse_wpctl(&run(&self.bin, &["get-volume", &self.node.to_string()], 64 * 1024)?)
    }

    /// Set the volume (clamped to 0..150 %; the slider and the CLI only ask for up to 100 %,
    /// the rest keeps a louder setting as it is). True when the tool accepted it.
    pub fn set(&self, level: f64) -> bool {
        if !level.is_finite() {
            return false;
        }
        let level = level.clamp(0.0, MAX_LEVEL);
        run(&self.bin, &["set-volume", &self.node.to_string(), &format!("{level:.2}")], 4096).is_some()
    }

    pub fn set_mute(&self, on: bool) -> bool {
        run(&self.bin, &["set-mute", &self.node.to_string(), if on { "1" } else { "0" }], 4096).is_some()
    }
}

/// Everything needed to read and change a player's stream, with the lookups remembered
/// between calls. One of these lives on the worker thread (or lasts one CLI call).
pub struct Control {
    mode: Mode,
    stream: Option<(Who, Sys)>,
    miss: Option<(Who, Instant)>,
}

impl Control {
    pub fn new(mode: Mode) -> Control {
        Control { mode, stream: None, miss: None }
    }

    /// The stream of this player. None: nothing but the player itself can be controlled.
    fn dest(&mut self, who: Option<&Who>) -> Option<Sys> {
        if self.mode == Mode::Player {
            return None;
        }
        let who = who?;
        if let Some((w, s)) = &self.stream {
            if w == who {
                return Some(s.clone());
            }
        }
        if let Some((w, t)) = &self.miss {
            if w == who && t.elapsed() < MISS_TTL {
                return None;
            }
        }
        self.stream = None;
        match find_stream(who).and_then(|id| Some(Sys::stream(find_tool("wpctl")?, id))) {
            Some(s) => {
                self.stream = Some((who.clone(), s.clone()));
                self.miss = None;
                Some(s)
            }
            None => {
                self.miss = Some((who.clone(), Instant::now()));
                None
            }
        }
    }

    /// Whatever was remembered may be gone (a stream that ended, a server that restarted).
    fn forget(&mut self) {
        self.stream = None;
        self.miss = None;
    }

    pub fn get(&mut self, who: Option<&Who>) -> Option<Vol> {
        for _ in 0..2 {
            let s = self.dest(who)?;
            if let Some(v) = s.get() {
                return Some(v);
            }
            self.forget();
        }
        None
    }

    pub fn set(&mut self, who: Option<&Who>, level: f64) -> bool {
        for _ in 0..2 {
            let Some(s) = self.dest(who) else { return false };
            if s.set(level) {
                return true;
            }
            self.forget();
        }
        false
    }

    pub fn set_mute(&mut self, who: Option<&Who>, on: bool) -> bool {
        for _ in 0..2 {
            let Some(s) = self.dest(who) else { return false };
            if s.set_mute(on) {
                return true;
            }
            self.forget();
        }
        false
    }
}

/// The level after a relative step: it never lifts the volume above 100 %
/// (and never drags an already louder setting down just because "up" was pressed).
pub fn stepped(level: f64, delta: f64) -> f64 {
    (level + delta).clamp(0.0, level.clamp(1.0, MAX_LEVEL))
}

// ------------------------------------------------------------------ parsing

/// `Volume: 0.45` or `Volume: 0.45 [MUTED]` (`wpctl get-volume`).
pub fn parse_wpctl(s: &str) -> Option<Vol> {
    let rest = s.lines().find_map(|l| l.trim().strip_prefix("Volume:"))?;
    let level: f64 = rest.split_whitespace().next()?.parse().ok()?;
    (level.is_finite() && (0.0..=10.0).contains(&level)).then(|| Vol { level, muted: rest.contains("[MUTED]") })
}

/// The node id of the playback stream that belongs to `who`, out of `pw-dump` output.
///
/// Streams must be audio playback and carry a name that fits the player (see `Who::score`).
/// Among those, a stream that is running beats an idle one, one whose title contains the
/// current track beats one that does not, and a newer one beats an older one.
pub fn pick_stream(dump: &str, who: &Who) -> Option<u32> {
    let root = json::parse(dump)?;
    let title = norm(&who.title);
    let mut best: Option<((u8, bool, bool, u32), u32)> = None;
    for o in root.as_array()? {
        if o.get("type").and_then(Json::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = o.path(&["info", "props"]) else { continue };
        if props.get("media.class").and_then(Json::as_str) != Some("Stream/Output/Audio") {
            continue;
        }
        let Some(id) = o.get("id").and_then(Json::as_f64).filter(|n| (0.0..4e9).contains(n) && n.fract() == 0.0).map(|n| n as u32) else { continue };
        let names: Vec<&str> = ["application.name", "application.process.binary", "application.id", "node.name"].iter().filter_map(|k| props.get(k).and_then(Json::as_str)).collect();
        let score = who.score(&names);
        if score == 0 {
            continue;
        }
        let running = o.path(&["info", "state"]).and_then(Json::as_str) == Some("running");
        let media = props.get("media.name").and_then(Json::as_str).map(norm).unwrap_or_default();
        let title_match = title.chars().count() >= 3 && media.contains(&title);
        let key = (score, running, title_match, id);
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, id));
        }
    }
    best.map(|(_, id)| id)
}

/// Ask the sound server (`pw-dump`) which stream is this player's.
pub fn find_stream(who: &Who) -> Option<u32> {
    let bin = find_tool("pw-dump")?;
    pick_stream(&run(&bin, &[], DUMP_LIMIT)?, who)
}

// ------------------------------------------------------------------ running tools

/// Where `name` lives: the directories of `PATH` first (absolute ones only), then
/// the usual system places. A user service on NixOS starts with almost no PATH.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(fallback_dirs());
    find_in(name, &dirs)
}

fn fallback_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["/run/current-system/sw/bin", "/usr/local/bin", "/usr/bin", "/bin"].iter().map(PathBuf::from).collect();
    if let Some(user) = std::env::var_os("USER").filter(|u| !u.is_empty() && !u.to_string_lossy().contains('/')) {
        v.push(Path::new("/etc/profiles/per-user").join(user).join("bin"));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) {
        v.push(home.join(".nix-profile/bin"));
    }
    v
}

pub fn find_in(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// Run a tool with a time limit and return its output (at most `limit` bytes) if it
/// exited cleanly. The output is read while the tool runs, so a big one cannot stall it.
fn run(bin: &Path, args: &[&str], limit: usize) -> Option<String> {
    let mut child = Command::new(bin).args(args).env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(limit as u64 + 1).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let t0 = Instant::now();
    let out = match rx.recv_timeout(TIMEOUT) {
        Ok(b) if b.len() <= limit => b,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if t0.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpctl_output() {
        assert_eq!(parse_wpctl("Volume: 0.45\n"), Some(Vol { level: 0.45, muted: false }));
        assert_eq!(parse_wpctl("Volume: 0.45 [MUTED]\n"), Some(Vol { level: 0.45, muted: true }));
        assert_eq!(parse_wpctl("Volume: 1.20\n").map(|v| (v.level, v.shown())), Some((1.2, 1.0)));
        assert_eq!(parse_wpctl("Volume: 0.00\n").map(|v| v.level), Some(0.0));
        for bad in ["", "nope", "Volume: x", "Volume: nan", "Volume: -1", "Volume: 99999", "Volume:"] {
            assert_eq!(parse_wpctl(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_env_var_picks_app_or_player_and_nothing_can_pick_the_output() {
        assert_eq!(parse_mode(None), Mode::App);
        assert_eq!(parse_mode(Some("app")), Mode::App);
        assert_eq!(parse_mode(Some("garbage")), Mode::App);
        assert_eq!(parse_mode(Some("")), Mode::App);
        assert_eq!(parse_mode(Some("Player")), Mode::Player);
        assert_eq!(parse_mode(Some(" mpris ")), Mode::Player);
        // what 0.3.0 accepted for the global volume is just the default now
        for old in ["output", "system", "global", "sink", "wpctl", "pipewire", "pactl", "pulse", "pulseaudio"] {
            assert_eq!(parse_mode(Some(old)), Mode::App, "{old}");
        }
        // player mode never touches anything
        let mut c = Control::new(Mode::Player);
        let who = Who { bus: "org.mpris.MediaPlayer2.x".into(), identity: "X".into(), title: String::new(), playing: true };
        assert_eq!(c.get(Some(&who)), None);
        assert!(!c.set(Some(&who), 0.5) && !c.set_mute(Some(&who), true));
        // and with no player there is no stream to aim at, in either mode
        let mut c = Control::new(Mode::App);
        assert_eq!(c.get(None), None);
        assert!(!c.set(None, 0.5) && !c.set_mute(None, true));
    }

    #[test]
    fn relative_steps_stay_inside_the_slider() {
        assert_eq!(stepped(0.50, 0.05), 0.55);
        assert_eq!(stepped(0.98, 0.05), 1.0);
        assert_eq!(stepped(0.02, -0.05), 0.0);
        // already louder than 100 %: "up" does not lower it, "down" lowers from where it is
        assert_eq!(stepped(1.2, 0.05), 1.2);
        assert!((stepped(1.2, -0.05) - 1.15).abs() < 1e-9);
    }

    #[test]
    fn tools_are_looked_up_in_absolute_directories_only() {
        let dir = std::env::temp_dir().join(format!("notify-rs-findtool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("wpctl");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        // not executable yet
        assert_eq!(find_in("wpctl", &[dir.clone()]), None);
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_in("wpctl", &[PathBuf::from("relative/dir"), PathBuf::new(), dir.clone()]), Some(file));
        // a relative PATH entry (or "." / empty) is never searched, even if it would match
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(find_in("Cargo.toml", &[PathBuf::from("."), PathBuf::new()]), None, "cwd {cwd:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn who(bus: &str, identity: &str, title: &str, playing: bool) -> Who {
        Who { bus: format!("org.mpris.MediaPlayer2.{bus}"), identity: identity.into(), title: title.into(), playing }
    }

    fn node(id: u32, class: &str, state: &str, app: &str, binary: &str, media: &str) -> String {
        format!(
            r#"{{"id":{id},"type":"PipeWire:Interface:Node","info":{{"state":"{state}","props":{{"media.class":"{class}","application.name":"{app}","application.process.binary":"{binary}","media.name":"{media}","application.process.id":4242}},"params":{{"Props":[{{"volume":1.0,"mute":false}}]}}}}}}"#
        )
    }

    fn dump(nodes: &[String]) -> String {
        let other = r#"{"id":0,"type":"PipeWire:Interface:Core","info":{"props":{}}},{"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"LibreWolf"}}},{"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Audio/Sink","node.name":"alsa_output.pci","application.name":"LibreWolf"}}}"#;
        format!("[{other},{}]", nodes.join(","))
    }

    #[test]
    fn the_stream_is_found_by_the_players_name() {
        let lw = who("librewolf.instance_1_42", "LibreWolf", "Stargazer", true);
        let d = dump(&[
            node(40, "Stream/Output/Audio", "running", "mpv", "mpv", "some video"),
            node(78, "Stream/Output/Audio", "running", "LibreWolf", "librewolf", "Stargazer (Remix) - YouTube Music"),
        ]);
        assert_eq!(pick_stream(&d, &lw), Some(78), "not mpv's, not the sink named like the app, not the client");
        // the other player gets its own
        assert_eq!(pick_stream(&d, &who("mpv", "mpv Media Player", "", true)), Some(40));
        // nothing of this player's: no answer (so the caller falls back)
        assert_eq!(pick_stream(&d, &who("spotify", "Spotify", "x", true)), None);
        // a recording stream or a sink with the app's name is not a playback stream
        let d = dump(&[node(50, "Stream/Input/Audio", "running", "LibreWolf", "librewolf", "mic")]);
        assert_eq!(pick_stream(&d, &lw), None);
        // the browser's binary can carry a wrapper prefix; the identity can differ from the stream's name
        let d = dump(&[node(60, "Stream/Output/Audio", "running", "Firefox", ".firefox-wrapped", "t")]);
        assert_eq!(pick_stream(&d, &who("firefox.instance_1_9", "Mozilla Firefox", "", true)), Some(60));
    }

    #[test]
    fn several_streams_of_one_app_prefer_the_running_one_then_the_title_then_the_newest() {
        let lw = who("librewolf.instance_1_42", "LibreWolf", "Stargazer", true);
        let n = |id, state, media: &str| node(id, "Stream/Output/Audio", state, "LibreWolf", "librewolf", media);
        // idle tab with the same title vs the running one: running wins
        assert_eq!(pick_stream(&dump(&[n(70, "idle", "Stargazer"), n(71, "running", "Other tab")]), &lw), Some(71));
        // two running: the one named after the track
        assert_eq!(pick_stream(&dump(&[n(70, "running", "Stargazer - YouTube Music"), n(71, "running", "Other tab")]), &lw), Some(70));
        // nothing to tell apart: the newest
        assert_eq!(pick_stream(&dump(&[n(70, "idle", "a"), n(72, "idle", "b"), n(71, "idle", "c")]), &lw), Some(72));
        // a better name match beats everything else
        let exact = node(10, "Stream/Output/Audio", "idle", "LibreWolf", "librewolf", "x");
        let loose = node(99, "Stream/Output/Audio", "running", "LibreWolf Helper", "helper", "Stargazer");
        assert_eq!(pick_stream(&dump(&[exact, loose]), &lw), Some(10));
    }

    #[test]
    fn a_broken_dump_finds_nothing() {
        let w = who("librewolf", "LibreWolf", "t", true);
        for bad in ["", "null", "{}", "[", "[1,2,3]", r#"[{"id":"x","type":"PipeWire:Interface:Node"}]"#, r#"[{"id":-3,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Stream/Output/Audio","application.name":"LibreWolf"}}}]"#] {
            assert_eq!(pick_stream(bad, &w), None, "{bad:?}");
        }
    }

    #[test]
    fn names_that_are_too_short_or_empty_match_nothing() {
        let w = who("x", "", "", true);
        assert_eq!(w.score(&["x", "", "LibreWolf"]), 0);
        assert_eq!(who("librewolf", "LibreWolf", "", true).score(&["Libre Wolf"]), 2);
        assert_eq!(who("chromium.instance7", "Chromium", "", true).score(&["Google Chrome"]), 0);
    }
}
