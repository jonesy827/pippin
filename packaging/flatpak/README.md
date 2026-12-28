# Flatpak

`dev.getpippin.Pippin.yml` builds `pippin` as a Flatpak on the freedesktop 26.08 runtime.

## Building

Install `flatpak-builder` and add Flathub, then from this directory:

```sh
./cargo-sources.py           # only after Cargo.lock changes
flatpak-builder --user --install --install-deps-from=flathub --force-clean build dev.getpippin.Pippin.yml
flatpak run dev.getpippin.Pippin my-mac.local -u alice
```

Running it without arguments opens the connect dialog, as the app menu entry does. To share a build, export a bundle:

```sh
flatpak-builder --repo=repo --force-clean build dev.getpippin.Pippin.yml
flatpak build-bundle repo pippin.flatpak dev.getpippin.Pippin
```

`flatpak-builder` builds offline, so every crate in `Cargo.lock` is listed in `cargo-sources.json`. `cargo-sources.py` regenerates it from `Cargo.lock` alone: it needs Python 3.11 or newer and no network, since `Cargo.lock` has every crate's checksum and `flatpak-builder` checks each download against it. Its output matches [flatpak-cargo-generator](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo)'s for crates.io packages; it stops with an error if a git dependency is added, which would need that tool instead. CI runs `cargo-sources.py --check`, which fails if the file is out of date.

## Permissions

| Permission | Why |
|---|---|
| `--share=network` | The control connection to the Mac (TCP) and the media streams (UDP `5900` and `5901`). |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | The viewer window. X11 is only used without Wayland; `ipc` is for X11 shared memory. |
| `--device=dri` | GPU rendering through `wgpu`, and VAAPI and CUDA decoding. It also exposes `/dev/nvidia*`. |
| `--socket=pulseaudio` | The Mac's sound. `cpal` plays through ALSA, which the runtime routes to PulseAudio or PipeWire. |
| `--talk-name=org.freedesktop.secrets` | Saving and reading passwords in the desktop keyring. Without it, the **Remember password** checkbox is hidden. |
| `--talk-name=org.freedesktop.Notifications` | Error notifications when `pippin` is launched from the app menu, where nothing sees `stderr`. |
| `--system-talk-name=org.freedesktop.Avahi` | Listing the Macs on the network in the connect dialog, and resolving `.local` names such as `my-mac.local`. The sandbox has no `nss-mdns`, so `pippin` asks Avahi over D-Bus when the system resolver fails (`src/mdns.rs`). |

`pippin` gets no access to your files. The dialog's last connection is kept in `~/.var/app/dev.getpippin.Pippin/.local/state/pippin/` instead of `~/.local/state/pippin/`.

Input capture needs no permission: the Wayland keyboard-shortcuts-inhibit protocol and X11 keyboard grabs both go through the display socket. Some desktops ask before allowing it, as they do outside Flatpak.

### Running in the Background

`pippin` needs no background permission. Desktops (through `xdg-desktop-portal`) treat a Flatpak app as running in the background only when it has no window. `pippin` always has one while it runs, the connect dialog or the viewer, and a minimized window still counts. So a session keeps streaming while minimized or on another workspace, and GNOME doesn't list `pippin` under background apps.

That changes if `pippin` ever runs without a window, for example with a tray icon or by starting at login. It would then need to ask through the [Background portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Background.html) (`RequestBackground`, with `autostart` for login). Desktops may close windowless apps that haven't asked. That permission is granted at run time, not in `finish-args`.

## What Comes From Where

* **HEVC decoding:** The runtime's own FFmpeg has no HEVC decoder. The `org.freedesktop.Platform.codecs-extra` extension provides one with VAAPI and NVDEC, and Flatpak installs it with the runtime. If it's been removed, `pippin` fails with "libavcodec has no HEVC decoder"; `flatpak install flathub org.freedesktop.Platform.codecs-extra//26.08-extra` brings it back. `build.rs` reads the SDK's FFmpeg headers, which match the extension's libraries.
* **Hardware decoding:** Flatpak installs the GPU's runtime extensions automatically. Intel's VAAPI driver comes from `org.freedesktop.Platform.VAAPI.Intel`, and CUDA from the `org.freedesktop.Platform.GL.nvidia-*` extension matching the host driver.
* **Audio:** `fdk-aac` is built into the Flatpak, since neither the runtime nor codecs-extra has it.

## Differences From a Native Install

* **Control FIFO:** The sandbox's `/tmp` is private. Put `PIPPIN_CONTROL_FIFO` under `$XDG_RUNTIME_DIR/app/dev.getpippin.Pippin/`, which the sandbox shares with the host:

  ```sh
  fifo=$XDG_RUNTIME_DIR/app/dev.getpippin.Pippin/pippin.ctl
  flatpak run --env=PIPPIN_CONTROL_FIFO="$fifo" dev.getpippin.Pippin my-mac.local -u alice
  echo 'render_scale 0.5' > "$fifo"
  ```

* **Files from the command line:** `--stats-json` and `PIPPIN_DUMP_HEVC` can only write inside the sandbox, e.g. `~/.var/app/dev.getpippin.Pippin/`. Grant more with `flatpak run --filesystem=…` if needed.
* **UDP receive buffer:** `net.core.rmem_max` is a host setting; raise it on the host as described in the main README.

## Publishing on Flathub

This package is for local builds for now. Flathub doesn't accept AI-written manifests, and this one was written with an AI agent, so a submission needs a manifest written by a person. Also open:

* **App ID:** `dev.getpippin.Pippin` assumes the owner of `getpippin.dev` verifies it on Flathub. Without the domain, use `io.github.jonesy827.Pippin`, and rename the manifest and metainfo files to match.
* **Source:** Switch the manifest's `dir` source to the release tag (the comment shows how), and add each release to the metainfo.
* **Screenshots:** Flathub requires at least one `<screenshot>` in the metainfo.
* **fdk-aac licensing:** The FSF considers the Fraunhofer FDK AAC license incompatible with the GPL. `pippin` only loads it with `dlopen`, but shipping both in one bundle may still need a decision, or a license exception, from `pippin`'s copyright holders. Otherwise, move `fdk-aac` into an optional extension that users install separately.
* **Keyring:** Flathub accepts `org.freedesktop.secrets` but prefers the Secret portal. The `keyring` crate can't use the portal; a crate like `oo7` can, and it would make the permission unnecessary.
