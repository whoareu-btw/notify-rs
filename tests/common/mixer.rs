//! A fake sound server for the tests: tiny `wpctl` and `pw-dump` shell scripts that keep the
//! state in files (one volume and mute per node) and log every call. Nothing here can touch the
//! real mixer of the machine running the tests.
//!
//! The default output is node "sink", reachable as `@DEFAULT_AUDIO_SINK@`. notify-rs never aims
//! at it, so the tests use it as a witness: it must still be where they put it, and the log must
//! show no call that names it.
#![allow(dead_code)]

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

pub struct Mixer {
    pub dir: PathBuf,
}

// A node that does not exist (no vol.<id> file) makes the call fail, like a stream that has ended.
const WPCTL: &str = r#"#!/bin/sh
d="${0%/*}"
echo "$@" >> "$d/log"
[ -f "$d/broken" ] && exit 1
case "$2" in @DEFAULT_AUDIO_SINK@) k=sink ;; *) k="$2" ;; esac
[ -f "$d/vol.$k" ] || exit 1
case "$1" in
get-volume)
  if [ "$(cat "$d/mute.$k")" = 1 ]; then echo "Volume: $(cat "$d/vol.$k") [MUTED]"; else echo "Volume: $(cat "$d/vol.$k")"; fi ;;
set-volume) echo "$3" > "$d/vol.$k" ;;
set-mute) echo "$3" > "$d/mute.$k" ;;
*) exit 2 ;;
esac
"#;

const PW_DUMP: &str = r#"#!/bin/sh
d="${0%/*}"
echo "pw-dump $@" >> "$d/log"
[ -f "$d/broken-dump" ] && exit 1
cat "$d/dump.json"
"#;

impl Mixer {
    /// A PipeWire box. The default output ("sink") has this volume as a fraction; add apps with `stream`.
    pub fn wpctl(level: f64) -> Mixer {
        let dir = std::env::temp_dir().join(format!("notify-rs-mixer-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = Mixer { dir };
        m.install("wpctl", WPCTL);
        m.install("pw-dump", PW_DUMP);
        std::fs::write(m.dir.join("dump.json"), "[]").unwrap();
        std::fs::write(m.dir.join("vol.sink"), format!("{level:.2}\n")).unwrap();
        std::fs::write(m.dir.join("mute.sink"), "0\n").unwrap();
        std::fs::write(m.dir.join("log"), "").unwrap();
        m
    }

    fn install(&self, name: &str, script: &str) {
        let bin = self.dir.join(name);
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// PATH with this fake in front of the real one.
    pub fn path(&self) -> OsString {
        let mut dirs = vec![self.dir.clone()];
        if let Some(p) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&p));
        }
        std::env::join_paths(dirs).unwrap()
    }

    fn read(&self, file: &str) -> Option<f64> {
        std::fs::read_to_string(self.dir.join(file)).ok()?.trim().parse().ok()
    }

    /// The default output's volume (the witness: it must not move).
    pub fn level(&self) -> Option<f64> {
        self.read("vol.sink")
    }

    /// The default output's mute (the witness: it must not change).
    pub fn muted(&self) -> bool {
        self.read("mute.sink") == Some(1.0)
    }

    // ---- application streams

    /// An app's playback stream exists, with this volume: it has a node that wpctl answers for
    /// (it still has to be in the dump for notify-rs to find it, see `dump`).
    pub fn stream(&self, id: u32, level: f64) {
        std::fs::write(self.dir.join(format!("vol.{id}")), format!("{level:.2}\n")).unwrap();
        std::fs::write(self.dir.join(format!("mute.{id}")), "0\n").unwrap();
    }

    /// The stream is gone: wpctl no longer knows its node.
    pub fn end_stream(&self, id: u32) {
        let _ = std::fs::remove_file(self.dir.join(format!("vol.{id}")));
        let _ = std::fs::remove_file(self.dir.join(format!("mute.{id}")));
    }

    pub fn stream_level(&self, id: u32) -> Option<f64> {
        self.read(&format!("vol.{id}"))
    }

    pub fn stream_muted(&self, id: u32) -> bool {
        self.read(&format!("mute.{id}")) == Some(1.0)
    }

    /// Somebody else (pwvucontrol) mutes or unmutes the stream.
    pub fn mute_stream(&self, id: u32, on: bool) {
        std::fs::write(self.dir.join(format!("mute.{id}")), if on { "1\n" } else { "0\n" }).unwrap();
    }

    /// What `pw-dump` prints: these nodes (see `node_json`) among the usual other objects.
    pub fn dump(&self, nodes: &[String]) {
        let others = r#"{"id":0,"type":"PipeWire:Interface:Core","info":{"props":{}}},{"id":57,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Audio/Sink","node.name":"alsa_output.pci-analog-stereo"}}}"#;
        std::fs::write(self.dir.join("dump.json"), format!("[{others}{}{}]", if nodes.is_empty() { "" } else { "," }, nodes.join(","))).unwrap();
    }

    pub fn break_dump(&self) {
        std::fs::write(self.dir.join("broken-dump"), "").unwrap();
    }

    /// How often notify-rs asked `pw-dump`.
    pub fn dump_calls(&self) -> usize {
        self.log().iter().filter(|l| l.starts_with("pw-dump")).count()
    }

    /// Make every call fail, like a sound server that is gone.
    pub fn break_it(&self) {
        std::fs::write(self.dir.join("broken"), "").unwrap();
    }

    pub fn repair(&self) {
        let _ = std::fs::remove_file(self.dir.join("broken"));
    }

    pub fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// Calls that changed something (not the reads).
    pub fn writes(&self) -> Vec<String> {
        self.log().into_iter().filter(|l| l.starts_with("set-")).collect()
    }
}

/// A playback stream as `pw-dump` shows it.
pub fn node_json(id: u32, state: &str, app: &str, binary: &str, media: &str) -> String {
    format!(
        r#"{{"id":{id},"type":"PipeWire:Interface:Node","info":{{"state":"{state}","props":{{"media.class":"Stream/Output/Audio","application.name":"{app}","application.process.binary":"{binary}","media.name":"{media}","application.process.id":4242,"node.name":"{app}"}},"params":{{"Props":[{{"volume":1.0,"mute":false}}]}}}}}}"#
    )
}

impl Drop for Mixer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
