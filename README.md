# notify-rs

A GNOME-style notification center and media card for Wayland, written in Rust
with **no dependencies**: not even the standard crates. D-Bus, Wayland, fonts
(TrueType, CFF and variable CFF2 such as NixOS's Noto CJK, with CJK fallback), PNG
and JPEG decoding are all implemented in this crate on top of `std`. About 14 000
lines, a 1.1 MB binary, and nothing to vendor.

![The panel](docs/panel.png)

It is three things in one process:

- a **notification daemon** (`org.freedesktop.Notifications` 1.2), so `notify-send`,
  Firefox, Signal, Discord and friends show up as toasts and are kept in a list;
- a **media card** for whatever plays through MPRIS (Firefox, LibreWolf, Chromium,
  mpv, Spotify, ...) with cover, time, seek bar, volume and prev/play/next;
- two **waybar modules** (`notify-rs waybar`, `notify-rs bell`) and a small CLI to
  drive all of it.

Click the music or bell module and the panel drops down centred under the bar.
Click anywhere else and it closes. It never takes keyboard focus.

| Toasts | Empty |
| --- | --- |
| ![Toasts](docs/toasts.png) | ![Empty](docs/empty.png) |

There are two more looks, a flat gray Window Maker / NeXTSTEP style one and a dark version of it (**retrodark**), see [Themes](#themes).

## What you need

- A Wayland compositor that offers **wlr-layer-shell**: Sway, Hyprland, niri, river,
  labwc, Wayfire, KDE Plasma. **GNOME's Mutter does not**, and notify-rs will tell
  you so and exit.
- Fonts installed on the system. Text is drawn by notify-rs itself:
  **JetBrainsMono Nerd Font Propo** for the interface and **Noto Sans CJK** for
  Japanese, Chinese and Korean (`nerd-fonts.jetbrains-mono` and `noto-fonts-cjk-sans`
  on NixOS). Anything neither of them has falls back to your system's `sans-serif`; if
  JetBrains is missing, the system sans comes first, so Latin text is never set in a CJK
  face. Fonts are found through `fc-match` when it exists, otherwise by scanning the
  usual directories (including the NixOS ones). `notify-rs fonts` prints which files are
  used and which one draws Latin, kana, kanji and hangul.
  The waybar icons come from whatever font *waybar* uses: Nerd Fonts **v3**.
- Optional: `wpctl` (WirePlumber) and `pw-dump` (PipeWire) for the volume slider, see
  [Volume](#volume). Without them, the slider moves the player's own volume.
- Optional: `curl` on `PATH`, only to fetch `https://` cover art (Chromium and YouTube
  Music report that). `file://` covers, which Firefox and LibreWolf use, need nothing.
- Only one notification daemon can own the bus name. **Stop mako, dunst, swaync, ...**
  first; notify-rs refuses to start and says who has it otherwise.

## Install

### NixOS (flake)

```nix
# flake.nix
inputs.notify-rs.url = "path:/home/you/notify-rs";   # or a git URL
inputs.notify-rs.inputs.nixpkgs.follows = "nixpkgs";

# in your NixOS configuration
imports = [ inputs.notify-rs.nixosModules.default ];
services.notify-rs.enable = true;   # installs the binary and a systemd user service
```

Or just the package: `inputs.notify-rs.packages.${system}.default`, or the overlay
`inputs.notify-rs.overlays.default` (adds `pkgs.notify-rs`). Try it without installing:
`nix run path:/home/you/notify-rs -- daemon`.

With **Home Manager** instead of the NixOS module:

```nix
home.packages = [ inputs.notify-rs.packages.${pkgs.system}.default ];
systemd.user.services.notify-rs = {
  Unit = { Description = "notify-rs"; PartOf = [ "graphical-session.target" ]; After = [ "graphical-session.target" ]; StartLimitIntervalSec = 0; };
  Service = { ExecStart = "${inputs.notify-rs.packages.${pkgs.system}.default}/bin/notify-rs daemon"; Restart = "on-failure"; RestartSec = 2; };
  Install.WantedBy = [ "graphical-session.target" ];
};
```

Also make sure fonts are installed, e.g. `fonts.packages = with pkgs; [ nerd-fonts.jetbrains-mono noto-fonts-cjk-sans ];`.

### Anywhere else

```sh
cargo build --release          # needs only a Rust toolchain
install -Dm755 target/release/notify-rs ~/.local/bin/notify-rs
```

## Run it

Start `notify-rs daemon` once per session. Any of these works:

```
# Hyprland
exec-once = notify-rs daemon
# Sway
exec notify-rs daemon
# niri (config.kdl)
spawn-at-startup "notify-rs" "daemon"
```

or the systemd user unit in [`contrib/notify-rs.service`](contrib/notify-rs.service)
(it needs `WAYLAND_DISPLAY` in the systemd user environment; UWSM and most NixOS
setups provide it). The daemon exits with a message, instead of half-working, if it
cannot reach Wayland or if another daemon owns the notification name. It does not take
the name until the Wayland connection is up, so a broken display never swallows
notifications.

## Waybar

Merge [`contrib/waybar/config.jsonc`](contrib/waybar/config.jsonc) and
[`contrib/waybar/style.css`](contrib/waybar/style.css) into your setup. The short
version:

```jsonc
"custom/music": {
  "exec": "notify-rs waybar --icon-only", "return-type": "json", "format": "{}",
  "on-click": "notify-rs center toggle", "on-click-middle": "notify-rs toggle",
  "on-scroll-up": "notify-rs vol +5", "on-scroll-down": "notify-rs vol -5"
},
"custom/notifications": {
  "exec": "notify-rs bell", "return-type": "json", "format": "{}",
  "on-click": "notify-rs center toggle", "on-click-right": "notify-rs dnd toggle",
  "on-click-middle": "notify-rs clear"
}
```

The bell's text is always an icon followed by one space, so waybar does not clip the
glyph at the edge of the module: `󰂚 ` (U+F009A) when nothing is waiting, `󱅫 `
(U+F116B) when something is, and `󰂛 ` (U+F009B) under Do Not Disturb. The count is not
in the text; it is in the tooltip and in the JSON `percentage` field.
They are Nerd Fonts v3 glyphs, so waybar needs a v3 Nerd Font (the same
JetBrainsMono Nerd Font works).

### Quickshell

[`contrib/quickshell/shell.qml`](contrib/quickshell/shell.qml) is a complete retro bar with
a bell wired to notify-rs (it opens the panel, which holds the media card too). The core of it, for your own config:

```qml
Process {
  command: ["notify-rs", "bell"]          // or ["notify-rs", "waybar", "--icon-only"]
  running: true
  stdout: SplitParser { onRead: line => { const j = JSON.parse(line); /* j.text, j["class"], j.percentage (the count) */ } }
  onExited: retry.restart()               // plus a 2 s Timer that sets running = true again
}
// click: Quickshell.execDetached(["notify-rs", "center", "toggle"])   (no shell, one list item per argument)
```

Draw what you read as plain text (`textFormat: Text.PlainText`), and do not also create
Quickshell's own `NotificationServer`: only one program can own the notification name.

Both commands stream one JSON line per change and survive tab switches in the browser
(the track does not vanish while the player briefly reports nothing). While the panel
is open its backdrop covers the bar too, so clicking the bell or music button just
closes the panel.

## Command line

```
notify-rs daemon [--headless] [--theme default|retro|retrodark]
                                    run the daemon and panel (--headless: no window)
notify-rs center [toggle|open|close]
notify-rs dnd [toggle|on|off]       Do Not Disturb
notify-rs theme [toggle|default|retro|retrodark]
                                    switch the look while the daemon runs (toggle goes round all three)
notify-rs clear                     dismiss everything
notify-rs state                     open=false dnd=false count=3
notify-rs send [-u low|normal|critical] [-t MS] [-a APP] [-i ICON] [-r ID] [-p]
               [-h TYPE:NAME:VALUE]... SUMMARY [BODY]
notify-rs waybar [--max-len N] [--icon-only]
notify-rs bell [--hide-empty]
notify-rs status | art | toggle | play | pause | stop | next | prev | vol +5|-5|40
notify-rs preview OUT.png [--scale N] [--theme default|retro|retrodark] [--page N] [--empty] [--no-media] [--toasts] [--hover ID]
```

`notify-rs art` shows where the current cover comes from and its real pixel size.
`notify-rs preview` draws the panel with sample content into a PNG, which is how the
screenshots above were made, and a quick way to check that your fonts work.

## Themes

Three looks, same layout: the default dark rounded one, **retro**, a flat gray
Window Maker / NeXTSTEP style, and **retrodark**, the retro shapes on a dark base.
Retro has black outlines with white/dark bevels, square buttons, soft grey sliders and
a blue "pressed in" Do Not Disturb. Its colours
(`#aeaaae` face, `#555555` shadow, `#505075` blue, `#8e8a8e`/`#5a565a` sliders) are chosen to sit
next to a retro Quickshell bar; they are one table in `src/ui/paint.rs` (`RETRO`).
Retrodark keeps every shape and swaps the colours: `#282C34` face (One Dark's background)
for the panel, cards and buttons, a lighter `#596073` top-left bevel and a darker
`#1B1E23` bottom-right one, a near-black outline, `#E1E4EA` text, soft grey sliders in a
sunken trough, and the One Dark blue `#61AFEF` for a toggled-on button
(`RETRODARK` in the same file). Text keeps at least 4.5:1 contrast against the face and
the hovered face (a test checks it).

| default | retro | retrodark |
| --- | --- | --- |
| ![Default panel](docs/panel.png) | ![Retro panel](docs/retro.png) | ![Retrodark panel](docs/retrodark.png) |

```sh
notify-rs daemon --theme retrodark       # start in retrodark
NOTIFY_RS_THEME=retrodark notify-rs daemon   # same; the flag wins if both are given
notify-rs theme retrodark                # switch a running daemon (default | retro | retrodark | toggle)
notify-rs preview retrodark.png --theme retrodark
```

`retro-dark` and `retro_dark` are accepted too. Bind `notify-rs theme toggle` to a key to
go round the looks: default, retro, retrodark, and back to default. The running choice is not
saved: after a restart the daemon uses `--theme` or `NOTIFY_RS_THEME`, else the default.
With NixOS, `systemd.user.services.notify-rs.environment.NOTIFY_RS_THEME = "retrodark";`
sets it for the service from the module.

A theme only changes colours and shapes, never the layout, so clicks land the same in
all of them (a test compares the layouts). The retro looks are also much cheaper to draw: they use
plain pixel-aligned rectangles instead of anti-aliased rounded shapes, which took a
full redraw from about 10 ms to about 0.6 ms in my measurements (1x scale, one
machine; text drawing is the same in every look).

## Volume

The slider, the speaker button (mute), the wheel over the slider and `notify-rs vol` change
**the player's own stream in PipeWire**: the same slider you see for LibreWolf, Firefox, mpv...
in the Playback tab of pwvucontrol. Other apps are not touched, and **there is no code in
notify-rs that reads or sets the output (global) volume at all**: `wpctl` is only ever given
the id of that one stream. (The slider used to move the player's own MPRIS volume, which a
browser such as YouTube Music in LibreWolf is free to reset, so the change did not stick.)

- The stream is found with `pw-dump` (an audio playback stream whose application name or binary
  fits the player's name, e.g. `LibreWolf`; a running one beats an idle one, and one named after
  the current track beats the rest), and read and set with `wpctl`. They are found on `PATH`, then
  in `/run/current-system/sw/bin`, `/etc/profiles/per-user/$USER/bin`, `~/.nix-profile/bin` and
  `/usr/bin`, because a systemd user service has a tiny `PATH`. Commands run directly with fixed
  arguments, no shell, on a helper thread, so a slow sound server never freezes the panel.
- The stream is looked up again when the player, the track or play/pause changes, or when the
  stream is gone. While there is none (the browser dropped it), the slider moves the player's
  own MPRIS volume instead, and goes back to the stream as soon as it exists again (checked
  every few seconds).
- Moving the slider while muted unmutes. The mute button mutes the stream, and the slider keeps
  showing the level it will come back to.
- While the panel is open it asks the sound server once a second, so a change made in
  pwvucontrol shows up. Nothing is polled while it is closed.
- `NOTIFY_RS_VOLUME=app|player` (default `app`): `player` skips the sound server and only
  uses the volume the player itself reports over MPRIS. Any other value, including the
  `output`, `wpctl` and `pactl` that 0.3.0 accepted for the global volume, means `app`.
- `notify-rs vol +5 | -5 | 40` and `notify-rs status` follow the same rule. The waybar
  music module's `percentage` is still the player's own volume.
- The slider goes from 0 to 100 %. A louder setting is shown as full and is left alone
  until you touch the slider.

## Behaviour

Modelled on GNOME Shell:

- Toasts last 6 s (4 s for low urgency), **critical ones stay** until dismissed, and a
  toast under the pointer is not dismissed. `-t 0` means "until dismissed".
  Anything under 1 s is raised to 1 s.
- At most three toasts at a time; the rest wait in the list. Opening the panel hides the toasts.
- Do Not Disturb silences toasts (critical ones still show, as in GNOME) but everything
  is still kept in the list.
- Replacing (`replaces_id`, `x-canonical-private-synchronous`), actions, `resident`,
  `transient`, `urgency`, progress (`value` hint), `image-data`, `image-path`, and file
  icon paths are supported. Clicking a notification runs its `default` action;
  other actions become buttons. Invoking an action closes the notification unless it
  is resident. Middle-click dismisses.
- The panel shows **three notifications per page**. When there are more, a row under the
  list shows `<  • • •  >`: the arrows turn the page (dimmed on the first and last page),
  a dot jumps to its page, and the wheel over the list turns one page per notch. The
  card keeps its height from page to page, so the arrows stay where you clicked them.
  On a screen too short for three notifications, the pages are smaller instead.
  Over the volume slider the wheel changes volume by 5 % a notch. Seeking commits when
  the knob is released.

Not supported, on purpose or not yet: body markup is stripped rather than rendered,
icon *names* (`dialog-information`) are not looked up in an icon theme (a letter avatar
is shown instead), there is no kerning and no colour emoji, no WebP covers,
fonts with TrueType variations (`gvar`) draw their default instance, and `Esc` cannot close the panel because it never takes keyboard focus (click away instead).

## How it is tested

`cargo test` runs 278 tests:

- the D-Bus layer, MPRIS tracker and notification service against a real `dbus-daemon`;
- the PNG and JPEG decoders **bit for bit** against libjpeg-turbo/Pillow on 78 fixtures
  (baseline, progressive, 4:2:0/4:2:2/4:4:4, CMYK, restart intervals, truncated and
  corrupted files);
- font rendering against reference metrics, including variable CFF2 fonts checked
  against fontTools output;
- the Wayland client and the whole daemon against `tools/mock_compositor.py`, a
  deliberately strict Wayland server that checks object ids, argument types, buffer
  sizes, configure/ack ordering and shared-memory handling, dumps every committed
  buffer as a PNG, and injects pointer events. `tests/ui_live.rs` starts the real
  `notify-rs daemon` on a real session bus and drives it: toasts, panel, click-away,
  action buttons, DND, clear, media controls, seeking, cover art, fractional scaling,
  the pager (arrows, dots, wheel, dismissing the last notification of a page), and the
  volume against fake `wpctl` and `pw-dump` scripts that log what they are told, with several
  apps' streams and an output device, so the tests can prove the slider moves only the player's
  stream and nothing else (they never touch the real mixer of the machine running them).

The mock compositor tests need `python3` with Pillow and a `dbus-daemon`; those tests
skip themselves when they are missing. `nix develop` provides all of it.

**What has not been verified:** the Wayland side was only ever run against that mock,
never against Sway, Hyprland or niri, because there was no real compositor to run it
on. The protocol requests were checked against the published protocol definitions
and the mock rejects anything out of order, but real compositors differ in details
(surface stacking, output selection, scale events). If something looks wrong on yours,
run `notify-rs daemon` from a terminal: it prints the reason whenever it gives up.

## Layout

```
src/dbus/    wire format, authentication, connection
src/wl/      Wayland wire format, protocol table, client (layer-shell, shm, pointer)
src/gfx/     canvas, anti-aliased rasteriser, TrueType/CFF fonts, icons, PNG writer
src/image/   inflate, PNG and JPEG decoders
src/ui/      panel and toast drawing, the event loop (app.rs), preview
src/mpris.rs, notify.rs, service.rs   media tracking, notification model, D-Bus service
tools/       mock compositor, fixture and reference generators
```

## License

MIT
