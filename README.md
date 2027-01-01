# pippin

[![Support me on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/jonesy827)

`pippin` brings macOS High-Performance Screen Sharing to Linux. Website: [getpippin.dev](https://getpippin.dev).

Normally reserved for Mac-to-Mac connections, Apple's high-performance mode delivers low-latency, color-accurate remote desktop sessions. `pippin` is a native Rust client that connects directly to your Mac's built-in screen sharing server—no third-party software required on macOS.

### Features
* **Crisp Video & Audio:** Streams sharp HEVC 4:4:4 video with system audio.
* **Dynamic Display:** Automatically resizes the Mac's resolution to fit your Linux window.
* **Zero-Lag Cursor:** Renders the cursor locally so mouse movement always feels instant.
* **GPU-Accelerated:** Uses hardware decoding via CUDA or VAAPI whenever supported.
* **Two-Way Clipboard:** Copy and paste text and images seamlessly between Linux and macOS.
* **Your Shortcuts, Your Way:** Sends desktop shortcuts to the Mac when you want them there, and remaps the modifier keys to suit you.

## Requirements

* **Host (Mac):** Apple Silicon running macOS Sonoma (14.0) or later.
* **Client (Linux):** X11 or Wayland with a `wgpu`-supported GPU (Vulkan or OpenGL).
* **Network:** IPv4 with UDP ports `5900` and `5901` open.
* **Audio (Optional):** Install `libfdk-aac` (`pacman -S libfdk-aac`, `apt install libfdk-aac2`, or `dnf install fdk-aac`). Without it, `pippin` runs silently.

## Quick Start

1. On your Mac, enable **System Settings → General → Sharing → Screen Sharing**.
2. On Linux, install `pippin` (see below) and connect:

```sh
pippin my-mac.local -u alice
```

## Installation

### Arch Linux
Official AUR packages (`pippin` and `pippin-git`) are ready and will be published as soon as AUR account registration reopens. In the meantime, you can build and install the `pacman` package directly from the repository (which includes the desktop entry and icon):

```sh
git clone https://github.com/jonesy827/pippin
cd pippin/packaging/aur/pippin-git
makepkg -si
```

### Nix
A flake is provided for Nix users. Run it directly, or enter a development shell:

```sh
# Run without installing
nix run github:jonesy827/pippin -- my-mac.local -u alice

# Build and install into your profile
nix profile install github:jonesy827/pippin

# Development shell (Rust toolchain, clang, FFmpeg headers, etc.)
nix develop
```

### Flatpak
A Flatpak manifest lives in `packaging/flatpak/`. It is for local builds and isn't on Flathub; build and install it from a checkout of this repository:

```sh
cd pippin/packaging/flatpak
flatpak-builder --user --install --install-deps-from=flathub --force-clean build dev.getpippin.Pippin.yml
flatpak run dev.getpippin.Pippin my-mac.local -u alice
```

The Flatpak includes audio and hardware decoding. Its permissions, and how it differs from a native install, are described in [packaging/flatpak/README.md](packaging/flatpak/README.md).

### Cargo (All Other Distros)
Building from source requires **Rust 1.95 or newer** (use [rustup](https://rustup.rs) if your distro's package is older), along with `clang`, `pkg-config`, FFmpeg development headers, and ALSA:

```sh
# Debian 13 / Ubuntu 24.04
sudo apt install build-essential pkg-config clang libclang-dev libavcodec-dev libavutil-dev libasound2-dev

# Fedora
sudo dnf install gcc pkgconf-pkg-config clang clang-devel libavcodec-free-devel libavutil-free-devel alsa-lib-devel
```

Then install the binary via Cargo:

```sh
cargo install --locked --git https://github.com/jonesy827/pippin
```

*Optional:* `cargo install` only installs the binary. To launch `pippin` from your desktop application menu, install the `.desktop` entry and icon from a local checkout of this repository:

```sh
install -Dm644 assets/pippin.desktop ~/.local/share/applications/pippin.desktop
install -Dm644 assets/pippin.svg ~/.local/share/icons/hicolor/scalable/apps/pippin.svg
```

## Authentication

Unless `--dialog` is passed, `pippin` checks for your password in the following order:
1. `--password <PASS>` or the `PIPPIN_PASSWORD` environment variable
2. Standard input via `--password-stdin`
3. Your desktop keyring
4. An interactive terminal prompt (or the GUI connect dialog if launched from an app menu)

```sh
# Example using pass
pass show mac | pippin my-mac.local -u alice --password-stdin
```

The **🔍** button next to the host lists the Macs on your network with Screen Sharing turned on. Pick one to fill in its host name, with the mouse or with the arrow keys and Enter. The list comes from Avahi, which most desktops run; Macs on another network or behind a VPN won't show up, but you can still type their name or address.

The connect dialog has two separate checkboxes, both off until you tick them:
* **Remember host and user** fills in the last Mac you connected to the next time the dialog opens. They are stored in `~/.local/state/pippin/last-connection` (or under `$XDG_STATE_HOME`), never with the password.
* **Remember password** stores the password in your desktop keyring only. It starts out ticked if the keyring already has one for that host and user, and is hidden if there is no keyring.

With both ticked, press Enter to connect. Changes take effect once you're connected: untick a checkbox and connect to forget what it had stored. `--port` isn't remembered, and saved passwords belong to a port.

When prompted in a terminal, `pippin` offers to save your password to the desktop keyring. You can also pass `--save-password` to save it automatically, or `--forget-password` to remove an existing entry.

## Options

| Flag | Description |
|---|---|
| `--dialog` | Always show the GUI connect dialog, even when run from a terminal or with a saved password. |
| `--session share\|alt` | Share the active user's screen (default), or log into a separate background session. |
| `--scale N` | Set display scale. Defaults to `2` on HiDPI screens, `1` otherwise. |
| `--no-auto-resize` | Keep the Mac's display resolution fixed instead of resizing with the window. |
| `--render-scale 0.5` | Stream at half resolution. Softens text slightly in exchange for a 75% bandwidth reduction; on a 1× display the Mac's desktop also appears twice as large. |
| `--decoder <TYPE>` | Choose video decoder: `auto` (default), `cuda`, `vaapi`, or `software`. Use `--vaapi-device` to specify a render node. |
| `--after-loss idr\|conceal` | On packet loss, freeze until the next keyframe (`idr`, default) or continue with visual artifacts (`conceal`). |
| `--share-ports` | Allow another `pippin` session, to a different Mac, at the same time. Both sessions need this flag. |
| `--no-audio` | Mute audio and instruct the Mac not to stream sound. |
| `--keep-awake` | While the viewer has focus, nudge the Mac's pointer one pixel and back every 10 seconds of inactivity. After connecting or switching back, this waits for your first pointer input on the remote desktop. It can delay automatic locking on the Mac. Off by default. |
| `--swap-ctrl-cmd` | Map `Ctrl` to `⌘`. By default, `Super` is `⌘` and `Alt` is `⌥`. |
| `--map KEY=MODIFIER` | Choose what `ctrl`, `super` and `alt` do on the Mac: `ctrl`, `cmd`, `option` or `none`. Separate entries with commas, and prefix a key with `left-` or `right-` for one side, e.g. `--map ctrl=cmd,super=ctrl,right-alt=none`. |
| `--capture-on-click` | Capture input when you click into the Mac (see [Session Toolbar](#session-toolbar)). |
| `-v`, `-vv` | Enable debug or trace logging (passwords and clipboard contents are never logged). |

## Session Toolbar

A small handle rests at the top of the viewer. Point at it to expand the toolbar:

* **½** streams at half resolution: a quarter of the pixels, so less bandwidth and softer text. On a 2× screen the Mac's layout is unchanged; on a 1× screen the Mac's desktop also appears twice as large.
* **Touch** (the trackpad) switches the touchscreen between trackpad and direct touch. It appears after you first touch the screen. See [Touchscreens](#touchscreens).
* **Fullscreen** toggles borderless fullscreen (also **Ctrl+Alt+Enter**).
* **Capture input** (the padlock, also **Ctrl+Alt+G**) sends your desktop's own shortcuts, such as `Super` combinations, to the Mac and keeps the mouse in the window. **Ctrl+Alt+G** releases it again; so does switching to another window. Some desktops ask permission first or keep a few shortcuts; **ⓘ** shows if something isn't captured. On X11, release it before you leave: many screen lockers can't lock while input is captured.
* **Restart** reconnects the session, even with `--no-reconnect`.
* **ⓘ** shows the connection status, the active decoder and the shortcuts. It turns amber while connecting.

Drag the toolbar, by its grip or anywhere on it, to move it out of the way; it keeps its place across resizes and fullscreen. **Ctrl+Alt+M** hides or shows it. These shortcuts use the physical Ctrl and Alt keys even with `--swap-ctrl-cmd` or `--map`; every other key, including Esc, goes to the Mac.

With `--capture-on-click`, clicking into the Mac captures input. After you release it with **Ctrl+Alt+G**, clicks don't capture again until you've switched to another window and back.

The toolbar never takes the keyboard, and it only takes the mouse while the pointer is over it. Resolution persists across reconnects during this run, and changing it also resizes the remote display with `--no-auto-resize`.

## Touchscreens

On a touchscreen, `pippin` turns touches into mouse input. It starts in trackpad mode, where the pointer stays put and your finger nudges it like a laptop trackpad:

* Drag one finger to move the pointer.
* Tap to click, and tap twice to double-click. A single tap clicks after a short wait, in case a second tap follows.
* Tap, then touch again and move, to drag with the button held.
* Tap with two fingers to right-click, and swipe with two fingers to scroll.

The **Touch** button switches to direct touch: the pointer jumps to your finger, a tap clicks there at once, and touching then moving drags. Two fingers still right-click and scroll. Touches that start on the toolbar go to the toolbar.

Touch doesn't move your desktop's own pointer, so `pippin` draws a small ring where clicks land. Using a mouse hides it.

Trackpad mode needs Wayland. On X11 the pointer always jumps to your finger, so switch to direct touch there.

## Performance & Troubleshooting

### Hardware Decoding
macOS streams exclusively in HEVC 4:4:4, which requires specific hardware support:
* **NVIDIA:** Supported on Turing (GTX 16-series / RTX 20-series) or newer via CUDA.
* **Intel:** Supported on Ice Lake (10th Gen) or newer via VAAPI (verify by checking `vainfo` for `VAProfileHEVCMain444`).
* **AMD:** Hardware decoding is not supported for HEVC 4:4:4. `pippin` automatically falls back to CPU decoding, which works well at the cost of higher CPU usage.

By default, `pippin` tries `cuda` → `vaapi` → `software`.

### Slow or Lossy Networks
Apple's protocol does not retransmit dropped video packets—any lost packet stalls the video until a full keyframe arrives. Even 1% packet loss can freeze the display half the time. To smooth out unstable connections:
* Pass `--render-scale 0.5` to shrink keyframe sizes and cut bandwidth usage.
* Pass `--after-loss conceal` to keep the video moving through packet drops (the image will smear briefly until the next keyframe, rather than freezing).

### 4K Streaming
Switching to 4K can briefly backlog incoming video in the kernel (~670 KB) while the decoder initializes. If you experience dropped frames at 4K, raise Linux's maximum UDP receive buffer:

```sh
sudo sysctl -w net.core.rmem_max=8388608
```

## Limitations

* **Clipboard:** Supports text and images, but not file transfers.
* **IPv4 / Fixed Ports:** Media ports are fixed, limiting `pippin` to IPv4 and one active session per client machine. To connect to two Macs at once, start both sessions with `--share-ports`.

## Development

Run the test suite with:

```sh
cargo test
```

* **Wire Format Tests:** `src/interop_tests.rs` verifies the protocol byte-for-byte against reference test vectors.
* **Decoder Tests:** Marked `--ignored` by default as they require sample HEVC streams in `PIPPIN_TEST_HEVC_DIR`. You can generate these using FFmpeg (`testsrc2` + `libx265`); see `src/video/decoder.rs` for expected filenames.
* **Stream Dumps:** Set `PIPPIN_DUMP_HEVC=/tmp/mac.hevc` to record the decoder's input. `/tmp/mac.idx` then has one line per access unit: tile, offset, length and time in µs.
* **Network Telemetry:** Pass `--stats-json FILE` to log per-second metrics (schema in `src/session/metrics.rs`).
* **Live Control:** Set `PIPPIN_CONTROL_FIFO=/tmp/pippin.ctl` to adjust parameters on the fly (e.g., `echo 'render_scale 0.5' > /tmp/pippin.ctl`). Supported commands (`render_scale`, `after_loss`, `hold`, `recovery`, `ltr`, `fps`, `keyframe`, `restart`) are documented in `src/session/operating.rs`.
* **Flatpak Packaging:** The manifest lives in `packaging/flatpak/`. After changing `Cargo.lock`, run `packaging/flatpak/cargo-sources.py` to regenerate `cargo-sources.json` (CI checks that they match), and add new releases to the metainfo file there.
* **AUR Packaging:** AUR package definitions live in `packaging/aur/`. After tagging a release, bump `pkgver` in `packaging/aur/pippin/PKGBUILD`, then run `updpkgsums` and `makepkg --printsrcinfo > .SRCINFO` before pushing to the AUR.

## Support

If `pippin` is useful to you, you can support its development on [Ko-fi](https://ko-fi.com/jonesy827).

## Contributing

Bug reports and pull requests are welcome, including AI-assisted ones. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Credits & License

`pippin` is an independent Rust implementation built on the protocol reverse-engineering work of [iShareScreen](https://github.com/renegadelink/iShareScreen). 

Licensed under **AGPL-3.0**. See [LICENSE](LICENSE) for details.
