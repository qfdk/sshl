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

**Terminal**
- Parsed by libghostty-vt and drawn on the GPU. JetBrainsMono Nerd Font is built in, so icons and Powerline glyphs work out of the box
- Wide characters (CJK, emoji) stay aligned; input method composition is drawn at the cursor
- Works with hold-to-talk dictation: the terminal reports itself to macOS as an editable text area, so tools like [Voilà Pro](https://voilapro.app/?ref=github-sshl) can speak commands and prompts straight into it
- Adjustable font and font size; pick a system font or set a custom `fontFamily`
- Color schemes: Carbonfox by default, plus Tokyo Night, Dracula, Catppuccin, Gruvbox, Nord, One Dark, Solarized, GitHub Light and more. A new scheme applies immediately, including to text already on screen
- Dark mode for the interface: follow the system, light, or dark (Settings › Appearance)
- With the sidebar hidden (⌘B), the title bar is one thin row beside the window buttons, in the terminal's colours, like Ghostty (Settings › Appearance › Title bar)
- Interface in English and Simplified Chinese; follows the system language by default
- When a sudo / su password prompt appears, fill in a saved password with one click. One host can store several accounts
- Local terminal (⌘T, a new tab): a login shell. SSHL opens with one (can be turned off in Settings › Terminal). A new tab starts in the current local tab's directory, files dragged in from Finder insert their path, and `exit` closes the tab
- Open a folder in SSHL: a `>_` button in Finder's toolbar opens a local terminal in the folder Finder shows, `sshl <folder>` does the same from any terminal, and so does dropping a folder on the Dock icon. Add or remove the button and the command with one click in Settings › Integration; the first click asks whether SSHL may control Finder (to read which folder it shows). The button follows the system's light and dark mode
- Find (⌘F): searches the screen and the whole scrollback, highlights matches, Enter jumps through them
- GNU screen output goes into the normal scrollback, so the mouse wheel and ⌘F work inside `screen` without touching `~/.screenrc` on the server
- ⌘-click a URL to open it in the browser (wrapped long links and program-declared hyperlinks both work); ⌘+ / ⌘- / ⌘0 change the font size
- In a local terminal, ⌘-click a file path too (a screenshot path Claude Code printed, `src/main.rs:12`): images, PDFs and media open in their default app, text files in your text editor, folders in Finder
- Programs that copy through OSC 52 (tmux, Neovim and many other terminal tools) put the text on your Mac's clipboard, over SSH too
- ⌘V pastes a copied image into Claude Code running in a local terminal, the same as its own Ctrl+V
- Mac editing keys, as in Ghostty: ⌘← / ⌘→ go to the start / end of the line, ⌘⌫ deletes to the start, ⌥← / ⌥→ move by word
- Pasting several lines into a program that would run each line as it arrives (no bracketed paste) asks first
- Switch tabs with ⌘1 … ⌘9, ⌘⇧[ / ⌘⇧] (or ⌃Tab / ⌃⇧Tab); double-click or right-click a tab to rename it. Full screen with 🌐F or ⌃⌘F
- Several tabs on one server: connecting to a server that is already open (⌘K, or double-click in the sidebar) opens another tab next to its others. Each tab is its own SSH connection, so `sudo -i` in one, a flood of output or a large transfer doesn't touch the others
- Switch between Terminal / Files / System with ⌘I / ⌘O / ⌘P
- Snippets (⌘⇧P): save frequent commands and run them with Enter. A snippet can be shared by all servers or belong to one
- Directory favorites (⌘⇧D): star the directories you use often and `cd` there with Enter (in the file manager it jumps directly). Each server has its own list, and so does the local terminal; favorites can be named
- After a disconnect the tab and its screen stay; press Enter to reconnect in place

**Connections**
- Password or private key authentication (including key passphrases). With the key set to "Auto", SSHL logs in through `~/.ssh/config` and the SSH agent without asking. Hosts can be imported from `~/.ssh/config`
- Quick connect (⌘K): type a few letters and press Enter
- Groups, with drag-and-drop to reorder and move between groups in the sidebar. The sidebar can be hidden entirely (⌘B) so the terminal takes the full width
- Each connection shows its server's OS logo (Ubuntu, Debian, CentOS, Alpine, macOS…), detected automatically when you log in; Settings → Appearance can switch to a plain server icon
- A background pool of pre-warmed connections plus `TCP_NODELAY` make the first connection fast, and the first screen of output is never lost or reordered
- Closing the window keeps SSHL and every session running in the background; click the Dock icon to come back. ⌘Q asks first while tabs are open

**File manager**
- Local and remote panes side by side; drag the divider to resize
- Upload and download files and directories: transfers queue up one at a time, show speed and time remaining, and can be stopped midway. If a file with the same name exists, SSHL asks whether to overwrite or skip
- Follows the terminal: wherever you `cd` in the terminal, the file manager goes too. After `sudo -i` in the terminal, the file manager also works as root
- Drop a file onto the terminal to upload it to the terminal's current directory; star remote directories you use often (⌘D)
- Double-click a remote text file to edit it right in SSHL (⌘E switches to the editor): ⌘S saves it straight back to the server, keeping its permissions; without write permission SSHL offers to save with sudo, keeping the owner too. Line numbers, undo, find and replace (⌘F / ⌥⌘F), syntax highlighting for nginx, shell, YAML, JSON, INI / systemd, TOML, Dockerfile, Python, JavaScript, PHP, SQL, XML, Markdown and Lua, in the terminal's color scheme. Format Document (⇧⌘F or right-click; the shortcut can be changed in Settings) tidies JSON, JavaScript / TypeScript, YAML, TOML, CSS / SCSS / Less, HTML / Vue / Svelte, XML, Markdown, shell scripts, Python, Go, PHP, Lua, SQL and Dockerfiles with each language's usual formatter (gofmt, shfmt, Ruff, …), and nginx, git, systemd, ssh and other INI-style configs (php.ini, my.cnf, …) by the rules of the program that reads them, in one step that ⌘Z undoes. Right-click a remote text file and choose Edit to open it here too. If the file changed on the server since you opened it, SSHL asks before overwriting; a save made while the connection is down happens as soon as it reconnects, and unsaved files are never closed without asking
- Images, PDFs and media open in Preview or QuickTime; right-click › Open with default app opens any file in a local app, and every save there is uploaded back too
- Rename in place: select an item and press Enter, or right-click › Rename
- Create remote directories, change permissions (common modes in one click) and ownership
- SFTP reuses the existing SSH session, so no extra connection is made
- Fast transfers: AES-256-GCM is tried first and runs on the CPU's AES instructions, about three times quicker than ChaCha20 (around 900 MB/s against an SSH server on the same Mac)

**System** (⌘P)
- Load, memory, disk, uptime
- Three lists — processes, listening ports, systemd services — with search (matches are highlighted) and sorting. You can kill processes, start / stop services, and toggle start-on-boot
- Processes are folded together: on a server, nginx's master and workers or PostgreSQL and its background processes are one row you can expand; well-known server software and AI tools (nginx, Redis, PostgreSQL, Docker, Node.js, Claude Code, Codex, Gemini CLI, Ollama…) show their logos
- Disk usage: when a disk fills up, see which folders and files take the space — click Start scan, then go down folder by folder, biggest first (like ncdu), with a treemap beside the list. Scans run at low priority and stop when you leave the tab, so they never keep loading a server
- Local terminal tabs have it too, for this Mac: processes grouped by app with their icons (Chrome's helpers count as Chrome, Docker's virtual machine as Docker), listening ports (every user's port shows its process) and disk usage, so you can find what holds a port and kill it. Rescanning this Mac only revisits the folders that changed since the last scan, so it takes under a second

**Shortcuts**
- Every shortcut above can be changed in Settings → Shortcuts: click one and press the new keys. The defaults follow your keyboard layout (on a French AZERTY keyboard ⌘1 is ⌘&, as in other Mac apps)

## Getting started

### Download

Download the latest build from [Releases](https://github.com/qfdk/sshl/releases/latest), unzip it, drag it into Applications, and open it from there. SSHL needs a Mac with Apple silicon (M1 or later) and macOS 11 or later.

The app is signed with a Developer ID and notarized by Apple, so it opens with a double-click.

Each time you open SSHL it checks GitHub for a new release. When there is one, click Update and Restart: SSHL downloads it, checks that it is signed by the same developer and is exactly that version, replaces itself and reopens. Nothing is downloaded until you click. SSHL → Check for Updates… checks right away, and Settings → About turns the automatic check off. Apart from your own servers, GitHub is the only place SSHL connects to.

When you connect to a host on your local network, macOS asks for the "Local Network" permission — allow it. If you get `No route to host`, enable SSHL in System Settings → Privacy & Security → Local Network.

### Build from source

Requirements: Rust (the version is pinned in `rust-toolchain.toml`; rustup installs it automatically), [Zig](https://ziglang.org) 0.17 (`brew install zig`, used to build libghostty-vt) and [Go](https://go.dev) (`brew install go`, for the editor's Go and shell script formatting).

```bash
git clone https://github.com/qfdk/sshl
cd sshl
cargo run -p sshl             # development build
cargo test --workspace        # tests
scripts/bundle.sh             # build SSHL.app
```

The app is written to `target/release/bundle/SSHL.app`. `scripts/deploy.sh` installs it into /Applications (and re-signs it if a Developer ID certificate is available on your machine).

## Data storage

- Connections, groups, and encrypted credentials live in SQLite (`~/.sshl/sshl.db`)
- The encryption key is stored separately in `~/.sshl/master.key` (mode 0600)
- Host keys are recorded in `~/.sshl/known_hosts`. Hosts already trusted in `~/.ssh/known_hosts` are trusted directly, read the way OpenSSH reads it: host patterns, hashed names and `@revoked` keys (that file is only read, never written)

## Security

- Passwords and key passphrases are encrypted with AES-256-GCM. The key is kept apart from the database, so a copied or synced database cannot be decrypted on its own
- Host keys: on first connection SSHL shows the fingerprint and records it only after you confirm. If the key changes later, you are warned and decide whether to trust the new key (protection against man-in-the-middle attacks)
- Password filling happens entirely in the backend; the plaintext never reaches the UI layer. The fill button only appears when the terminal shows a password prompt

## License

[GNU General Public License v3.0](LICENSE) (GPL-3.0) — derivative works must be released under the same license.
