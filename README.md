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

**Terminal** (⌘I)
- Parsed by libghostty-vt and drawn on the GPU. JetBrainsMono Nerd Font is built in, CJK and emoji stay aligned, and input method composition is drawn at the cursor
- Works with hold-to-talk dictation: the terminal reports itself to macOS as an editable text area, so tools like [Voilà Pro](https://voilapro.app/?ref=github-sshl) can speak commands and prompts straight into it
- Local terminal (⌘T): a login shell in a new tab. A `>_` button in Finder's toolbar, `sshl <folder>` in any terminal, or a folder dropped on the Dock icon opens one in that folder (add the button and the command in Settings › Integration)
- Several tabs on one server, each its own SSH connection, so `sudo -i`, a flood of output or a large transfer in one doesn't touch the others. After a disconnect the tab and its screen stay; press Enter to reconnect in place
- Find (⌘F) searches the screen and the whole scrollback. GNU screen output goes into the scrollback too, so the mouse wheel and ⌘F work inside `screen` with nothing to change on the server
- ⌘-click opens URLs, and in a local terminal file paths too (a screenshot path Claude Code printed, `src/main.rs:12`)
- Clipboard: programs that copy through OSC 52 (tmux, Neovim) reach your Mac's clipboard, over SSH too. ⌘V pastes a copied image into Claude Code in a local terminal. Pasting several lines into a program that would run each line as it arrives asks first
- Mac editing keys, as in Ghostty: ⌘← / ⌘→, ⌘⌫, ⌥← / ⌥→
- When a sudo / su password prompt appears, fill in a saved password with one click
- Snippets (⌘⇧P): save frequent commands and run them with Enter, for all servers or just one
- Directory favorites (⌘⇧D): star the directories you use often and `cd` there with Enter; each server has its own list
- Color schemes: Carbonfox by default, plus Tokyo Night, Dracula, Catppuccin, Gruvbox, Nord, Solarized and more. The interface comes in light and dark, in English and Simplified Chinese, and the terminal can use any system font

**Connections**
- Password or private key authentication (including key passphrases). With the key set to "Auto", SSHL logs in through `~/.ssh/config` and the SSH agent without asking. Hosts can be imported from `~/.ssh/config`
- Quick connect (⌘K): type a few letters and press Enter
- Groups, with drag-and-drop to reorder and move between them. The sidebar can be hidden entirely (⌘B) so the terminal takes the full width
- Each connection shows its server's OS logo (Ubuntu, Debian, CentOS, Alpine, macOS…), detected automatically when you log in
- A background pool of pre-warmed connections makes the first connection fast
- Closing the window keeps SSHL and every session running in the background; click the Dock icon to come back. ⌘Q asks first while tabs are open

**File manager** (⌘O)
- Local and remote panes side by side
- Upload and download files and directories: transfers queue up, show speed and time remaining, and can be stopped midway. If a file with the same name exists, SSHL asks whether to overwrite or skip
- Follows the terminal: wherever you `cd` in the terminal, the file manager goes too. After `sudo -i` in the terminal, the file manager also works as root
- Drop a file onto the terminal to upload it to the terminal's current directory
- Rename in place, create directories, change permissions (common modes in one click) and ownership
- Images, PDFs and media open in Preview or QuickTime. A text file can also be opened in your own editor on the Mac, and every save there is uploaded back
- Fast transfers: AES-256-GCM is tried first and runs on the CPU's AES instructions (around 900 MB/s against an SSH server on the same Mac)

**Editor** (⌘E)
- Double-click a remote text file to edit it right in SSHL, with line numbers, undo, and find and replace. ⌘S saves it straight back to the server, keeping its permissions; without write permission SSHL offers to save with sudo, keeping the owner too
- Syntax highlighting for nginx, shell, YAML, JSON, INI / systemd, TOML, Dockerfile, Python, JavaScript, PHP, SQL, XML, Markdown and Lua, in the terminal's color scheme
- Format Document (⇧⌘F) tidies JSON, JavaScript / TypeScript, YAML, HTML, CSS, Markdown, shell scripts, Python, Go, PHP, Lua, SQL, Dockerfiles and more with each language's usual formatter (gofmt, shfmt, Ruff, …), and nginx, git, systemd and ssh configs by the rules of the program that reads them. One ⌘Z undoes it
- If the file changed on the server since you opened it, SSHL asks before overwriting. A save made while the connection is down goes through as soon as it reconnects, and unsaved files are never closed without asking

**System** (⌘P)
- Load, memory, disk and uptime, then three lists — processes, listening ports, systemd services — with search and sorting. You can kill processes, start / stop services, and toggle start-on-boot
- Processes are folded together: nginx's master and workers are one row you can expand. Well-known server software and AI tools (nginx, Redis, PostgreSQL, Docker, Claude Code, Ollama…) show their logos
- Disk usage: when a disk fills up, see which folders take the space, biggest first, with a treemap beside the list. A scan starts when you click, runs at low priority and stops when you leave the tab
- Local terminal tabs show this Mac: processes grouped by app, which process holds a port (so you can kill it), and disk usage that rescans in under a second

**Shortcuts**
- Every shortcut above can be changed in Settings → Shortcuts, and the defaults follow your keyboard layout

## Getting started

### Download

Download the latest build from [Releases](https://github.com/qfdk/sshl/releases/latest), unzip it, drag it into Applications, and open it from there. The app is signed with a Developer ID and notarized by Apple, so it opens with a double-click.

SSHL checks GitHub for a new release each time it opens. When there is one, click Update and Restart: SSHL downloads it, checks that it is signed by the same developer, and reopens. Nothing is downloaded until you click, and Settings → About turns the check off. Apart from your own servers, GitHub is the only place SSHL connects to.

When you connect to a host on your local network, macOS asks for the "Local Network" permission — allow it. If you get `No route to host`, enable SSHL in System Settings → Privacy & Security → Local Network.

### Build from source

Requirements: Rust (pinned in `rust-toolchain.toml`; rustup installs it automatically), [Zig](https://ziglang.org) 0.17 (`brew install zig`, used to build libghostty-vt) and [Go](https://go.dev) (`brew install go`, for the editor's Go and shell script formatting).

```bash
git clone https://github.com/qfdk/sshl
cd sshl
cargo run -p sshl             # development build
cargo test --workspace        # tests
scripts/bundle.sh             # build SSHL.app
```

The app is written to `target/release/bundle/SSHL.app`; `scripts/deploy.sh` installs it into /Applications.

## Data and security

- Connections, groups and encrypted credentials live in SQLite (`~/.sshl/sshl.db`). Passwords and key passphrases are encrypted with AES-256-GCM, and the key is kept apart in `~/.sshl/master.key` (mode 0600), so a copied or synced database cannot be decrypted on its own
- Host keys: on first connection SSHL shows the fingerprint and records it in `~/.sshl/known_hosts` only after you confirm. If the key changes later, you are warned and decide whether to trust the new one. Hosts already trusted in `~/.ssh/known_hosts` are trusted directly; that file is only read, never written
- Password filling happens entirely in the backend; the plaintext never reaches the UI layer

## License

[GNU General Public License v3.0](LICENSE) (GPL-3.0) — derivative works must be released under the same license.
