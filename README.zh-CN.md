# SSHL

[English](README.md) | 简体中文

> Connect. Type. Transfer.

轻量级原生 macOS SSH 客户端：终端、SFTP 文件管理、编辑器和系统监控放在同一个窗口。纯 Rust：界面用 GPUI（GPU 渲染），终端模拟用 libghostty-vt（Ghostty 内核），后端 russh + russh-sftp。不用 WebView，冷启动约 0.3 秒。

全程用语音写成：发给 AI 编程工具的每一条提示词，都是用 [Voilà Pro](https://voilapro.app/zh/?ref=github-sshl) 说出来的。

**[下载 Mac 版](https://github.com/qfdk/sshl/releases/latest)**：免费开源，需要 Apple 芯片的 Mac，macOS 11 或更新版本。

![终端：上面一排是标签，下面是 SSH 会话](docs/screenshots/zh/terminal.png)

| 终端里查找（⌘F） | 快速连接（⌘K） |
| --- | --- |
| ![在回滚历史里查找，匹配处高亮](docs/screenshots/zh/find.png) | ![敲几个字母打开保存的连接，图标是服务器的系统](docs/screenshots/zh/quick-connect.png) |

| 文件管理（⌘O） | 编辑器（⌘E） |
| --- | --- |
| ![本地 / 远程双栏文件管理](docs/screenshots/zh/files.png) | ![直接改服务器上的 nginx.conf，带语法高亮](docs/screenshots/zh/editor.png) |

| 系统（⌘P） | 磁盘占用（深色外观） |
| --- | --- |
| ![负载、内存、磁盘、运行时间，下面是进程表](docs/screenshots/zh/system.png) | ![哪些文件夹占了空间：列表和矩形树图](docs/screenshots/zh/disk.png) |

## 赞助

<a href="https://voilapro.app/zh/?ref=github-sshl"><img src="voila-banner.png" alt="Voilà Pro" width="500"/></a>

[Voilà Pro](https://voilapro.app/zh/?ref=github-sshl) 是 SSHL 的作者做的 Mac 语音输入工具：按住快捷键说话，松手后文字就落到光标处，任何应用里都行，终端和 AI 编程工具里也行。用它自己的本地模型时全在 Mac 上离线识别、边说边出字，一句话里中文、英文、法语混着说也行。30 天免费试用，之后一次买断。

## 功能

**终端**（⌘I）
- libghostty-vt 解析、GPU 绘制，内置 JetBrainsMono Nerd Font；中文、emoji 宽字符对齐，输入法组字直接在光标处
- 可以配合按住说话的听写工具：终端向 macOS 报告自己是可输入的文本区，[Voilà Pro](https://voilapro.app/zh/?ref=github-sshl) 这类工具能把说的话直接输进终端
- 本机终端（⌘T）：在新标签里开一个登录 shell。访达工具栏上的 `>_` 按钮、在任何终端里敲 `sshl 目录`、把文件夹拖到程序坞的 SSHL 图标上，都是在那个目录开一个（按钮和命令在设置 › 集成里添加）
- 同一台服务器可以开几个标签，每个标签各是一条 SSH 连接，一个标签里 `sudo -i`、刷屏、传大文件都不影响别的。掉线后标签和屏幕内容都留着，按回车原地重连
- 查找（⌘F）：搜屏幕和全部回滚历史。GNU screen 里的输出照样进回滚历史，滚轮、⌘F 直接能用，服务器上什么都不用改
- 按住 ⌘ 点击网址用浏览器打开；本机终端里的文件路径也能点开（Claude Code 打出来的截图路径、`src/main.rs:12`）
- 剪贴板：程序经 OSC 52 复制的字（tmux、Neovim）直接进 Mac 的剪贴板，在 SSH 连着的服务器上复制也一样。⌘V 把剪贴板里的图片粘给本机终端里的 Claude Code。粘贴多行文字时，如果程序会逐行执行，先问一句再贴
- Mac 的编辑键，同 Ghostty：⌘← / ⌘→、⌘⌫、⌥← / ⌥→
- 终端出现 sudo / su 密码提示时，一键填入已保存的密码
- 命令片段（⌘⇧P）：常用命令存起来，回车执行；可以所有服务器通用，也可以只给某一台用
- 目录收藏（⌘⇧D）：常用目录点星星收藏，回车就 `cd` 过去；每台服务器一份
- 配色：默认 Carbonfox，另有 Tokyo Night、Dracula、Catppuccin、Gruvbox、Nord、Solarized 等。界面有浅色 / 深色、简体中文 / English，终端可以用任何系统字体

**连接管理**
- 密码 / 私钥（含私钥密码）认证；私钥选「自动」时按 `~/.ssh/config` 和 SSH Agent 免密登录；可从 `~/.ssh/config` 导入主机
- 快速连接（⌘K）：敲几个字母回车就连
- 分组管理，拖拽排序、跨组移动；侧边栏可整个收起（⌘B），终端占满宽度
- 连接的图标是服务器的系统（Ubuntu、Debian、CentOS、Alpine、macOS…），登录后自动认出来
- 后台预热连接池，首次连接快
- 关掉窗口时 SSHL 和所有会话都在后台留着，点程序坞图标就回来；开着标签时 ⌘Q 先问一句

**文件管理**（⌘O）
- 本地 / 远程双栏
- 文件与目录上传下载：排队传，显示速度和剩余时间，可以中途停止；遇到同名文件先问覆盖还是跳过
- 跟着终端走：终端 cd 到哪，文件管理就到哪；终端里 `sudo -i` 之后，文件管理也以 root 身份操作
- 把文件拖到终端上，直接上传到终端当前目录
- 原地改名、新建目录、修改权限（常用权限一键选）与属主
- 图片、PDF、音视频用预览或 QuickTime 打开。文本文件也可以用 Mac 上你自己的编辑器打开，每次保存自动传回服务器
- 传得快：优先用 AES-256-GCM，跑在 CPU 的 AES 指令上（连本机的 SSH 服务器约 900 MB/s）

**编辑器**（⌘E）
- 双击远程的文本文件直接在 SSHL 里改，有行号、撤销、查找替换。⌘S 存回服务器，权限不变；没有写入权限时可以用 sudo 保存，所有者也不变
- 语法高亮：nginx、shell、YAML、JSON、INI / systemd、TOML、Dockerfile、Python、JavaScript、PHP、SQL、XML、Markdown、Lua，颜色跟终端配色
- 「格式化文档」（⇧⌘F）：JSON、JavaScript / TypeScript、YAML、HTML、CSS、Markdown、shell 脚本、Python、Go、PHP、Lua、SQL、Dockerfile 等用各语言常用的格式化器（gofmt、shfmt、Ruff……），nginx、git、systemd、ssh 的配置照读它的程序的规矩排。⌘Z 一下撤回
- 打开之后服务器上的文件被改过的话，存之前先问；掉线时按的保存，重连上就存；没保存的文件关之前一定先问

**系统**（⌘P）
- 负载、内存、磁盘、运行时间，下面是进程、监听端口、systemd 服务三个列表，可搜索、排序；可以结束进程、启停服务、开关开机启动
- 进程合起来看：nginx 的 master 和 worker 是一行，点开看每个进程。常见的服务端软件和 AI 工具（nginx、Redis、PostgreSQL、Docker、Claude Code、Ollama…）带标志
- 磁盘占用：磁盘快满时看是哪些文件夹占得多，从大到小排，列表旁边是矩形树图。点了才扫描，用低优先级跑，离开这一页就停
- 本机终端标签看的是这台 Mac：进程按应用合起来，端口被哪个进程占着（可以直接结束它），磁盘占用重新扫描一秒以内就好

**快捷键**
- 上面这些快捷键都可以在 设置 →「快捷键」里改，默认快捷键跟着键盘布局走

## 快速开始

### 下载安装

从 [Releases](https://github.com/qfdk/sshl/releases/latest) 下载最新版本，解压后拖入「应用程序」，从那里打开。应用已用 Developer ID 签名并通过 Apple 公证，双击即可打开。

每次打开 SSHL 时到 GitHub 查一次有没有新版本。有的话点「更新并重启」：SSHL 下载新版，核对是同一个开发者签的名，再重新打开。不点就什么都不下载，设置 →「关于」里可以关掉这个检查。除了你自己的服务器，SSHL 只连 GitHub。

连接局域网主机时 macOS 会请求「本地网络」权限，请允许；若报 `No route to host`，到 系统设置 → 隐私与安全性 → 本地网络 打开 SSHL。

### 手动构建

需求：Rust（版本由 `rust-toolchain.toml` 固定，rustup 自动安装）、[Zig](https://ziglang.org) 0.17（`brew install zig`，编译 libghostty-vt 用）、[Go](https://go.dev)（`brew install go`，编辑器格式化 Go 和 shell 脚本用）

```bash
git clone https://github.com/qfdk/sshl
cd sshl
cargo run -p sshl             # 开发版
cargo test --workspace        # 测试
scripts/bundle.sh             # 构建 SSHL.app
```

产物在 `target/release/bundle/SSHL.app`；`scripts/deploy.sh` 把它装到 /Applications。

## 数据与安全

- 连接、分组与加密后的凭据存于 SQLite（`~/.sshl/sshl.db`）。密码与私钥密码用 AES-256-GCM 加密，密钥单独放在 `~/.sshl/master.key`（权限 0600），数据库被拷走或同步也解不出密码
- 主机密钥：首次连接时显示指纹，你确认后才记进 `~/.sshl/known_hosts`；之后密钥变了会提醒，由你决定是否信任新的。`~/.ssh/known_hosts` 里已经认可的主机直接信任，那个文件只读不写
- 自动填密码全程在后端完成，明文不经过界面

## 许可证

[GNU General Public License v3.0](LICENSE)（GPL-3.0）——衍生作品须以相同许可证开源。
