# SSHL

English | [简体中文](README.zh-CN.md)

> Connect. Type. Transfer.

A lightweight native SSH client for macOS: terminal, SFTP file manager, editor and system monitor in one window. Pure Rust — the UI is built with GPUI (GPU-rendered), terminal emulation is libghostty-vt (the Ghostty core), and the backend is russh + russh-sftp. No WebView; cold start takes about 0.3 seconds.

Built entirely by voice: every prompt to the AI coding tool was spoken through [Voilà Pro](https://voilapro.app/?ref=github-sshl).

**[Download for Mac](https://github.com/qfdk/sshl/releases/latest)**: free and open source, for Macs with Apple silicon on macOS 11 or later.

![The terminal: an SSH session, with the tabs along the top](docs/screenshots/terminal.png)

| Find in terminal (⌘F) | Quick connect (⌘K) |
| --- | --- |
| ![Search the scrollback with highlighted matches](docs/screenshots/find.png) | ![Type a few letters to open a saved connection; each shows its server's OS logo](docs/screenshots/quick-connect.png) |

| File manager (⌘O) | Editor (⌘E) |
| --- | --- |
| ![Two-pane local / remote file manager](docs/screenshots/files.png) | ![Editing nginx.conf on the server, with syntax highlighting](docs/screenshots/editor.png) |

| System (⌘P) | Disk usage, in the dark appearance |
| --- | --- |
| ![Load, memory, disk and uptime, with the process table below](docs/screenshots/system.png) | ![Which folders take the space, as a list and a treemap](docs/screenshots/disk.png) |

## Sponsor

<a href="https://voilapro.app/?ref=github-sshl">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/voila-banner-dark.webp">
    <img src="docs/voila-banner-light.webp" alt="Voilà Pro: say it in any mix of languages, and it's typed" width="600"/>
  </picture>
</a>

[Voilà Pro](https://voilapro.app/?ref=github-sshl) is voice dictation for Mac, from the developer of SSHL. Hold a shortcut, speak, and the text lands at your cursor in any app, terminals and AI coding tools included. Its own model runs entirely on your Mac, works offline and writes as you speak, and one sentence can mix Chinese, English and French. Free for 30 days, then a one-time purchase.

## Features

- **Terminal**: Nerd Font icons out of the box, CJK and input methods, find in the scrollback (⌘F), ⌘-click links, color schemes, snippets (⌘⇧P) and directory favorites (⌘⇧D)
- **Dictation**: hold-to-talk tools like [Voilà Pro](https://voilapro.app/?ref=github-sshl) type what you say straight into the terminal
- **Connections**: password, private key, or `~/.ssh/config` and the SSH agent. Quick connect with ⌘K, and after a disconnect Enter reconnects in place
- **File manager** (⌘O): local and remote panes with queued transfers. It follows the terminal's directory and user, so after `sudo -i` it works as root
- **Editor** (⌘E): edit files on the server with syntax highlighting and Format Document. ⌘S saves straight back, through sudo when you lack permission
- **System** (⌘P): load, memory, processes, listening ports, systemd services and a disk usage treemap, for a server or for this Mac
- **Local terminal** (⌘T): a login shell on this Mac. Open one in any folder from Finder's toolbar or with `sshl <folder>`

## Install

Download the latest build from [Releases](https://github.com/qfdk/sshl/releases/latest), unzip it and drag it into Applications. It is signed and notarized by Apple, and updates itself when you click Update and Restart.

If a host on your local network gives `No route to host`, enable SSHL in System Settings → Privacy & Security → Local Network.

## Build from source

Needs Rust (pinned in `rust-toolchain.toml`), [Zig](https://ziglang.org) 0.17 and [Go](https://go.dev): `brew install zig go`.

```bash
git clone https://github.com/qfdk/sshl
cd sshl
cargo run -p sshl             # development build
cargo test --workspace        # tests
scripts/bundle.sh             # build target/release/bundle/SSHL.app
```

## Security

Saved passwords and key passphrases are encrypted with AES-256-GCM, and the key is stored apart from the database (both under `~/.sshl`). On first connection SSHL shows the host key's fingerprint for you to confirm, and warns you if it ever changes. Apart from your own servers, SSHL only connects to GitHub, for updates.

## License

[GNU General Public License v3.0](LICENSE)
