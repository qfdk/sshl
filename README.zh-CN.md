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

**终端**
- libghostty-vt 解析、GPU 绘制，内置 JetBrainsMono Nerd Font，图标与 Powerline 字形开箱可用
- 中文、emoji 宽字符对齐；中文输入法组字直接在光标处
- 可以配合按住说话的听写工具：终端向 macOS 报告自己是可输入的文本区，[Voilà Pro](https://voilapro.app/zh/?ref=github-sshl) 这类工具能把说的话直接输进终端
- 字体、字号可调，可选系统字体或自定义 `fontFamily`
- 配色可选：默认 Carbonfox，另有 Tokyo Night、Dracula、Catppuccin、Gruvbox、Nord、One Dark、Solarized、GitHub Light 等深浅主题，选了立即生效，屏幕上已有的内容也跟着换色
- 界面深色模式：设置 › 外观里选跟随系统 / 浅色 / 深色
- 侧栏收起（⌘B）时标题栏缩成和红绿灯同一行的细条，底色同终端，像 Ghostty（设置 › 外观 › 标题栏）
- 界面语言：简体中文 / English，默认跟随系统
- 终端出现 sudo / su 密码提示时一键填入已保存的密码，同一台机器可存多个账号
- 本机终端（⌘T 新标签）：登录 shell，打开 SSHL 就有一个（设置 › 终端里可关）；新标签沿用当前本机标签的目录；从 Finder 拖文件进来填入路径；`exit` 即关标签
- 在 SSHL 里打开文件夹：访达工具栏上的 `>_` 按钮在访达当前的目录开一个本机终端；在任何终端里敲 `sshl 目录` 也一样；把文件夹拖到程序坞的 SSHL 图标上也行。按钮和命令在设置 › 集成里一键添加 / 移除；第一次点按钮时系统会问能不能让 SSHL 控制访达（用来读当前目录）。按钮跟着系统的浅色 / 深色模式换
- 查找（⌘F）：搜屏幕和全部回滚历史，匹配处高亮，回车逐个跳
- GNU screen 里的输出照样进回滚历史：滚轮、⌘F 直接能用，服务器上不用改 `~/.screenrc`
- 按住 ⌘ 点击网址用浏览器打开（折行的长链接、程序标注的超链接都认）；⌘+ / ⌘- / ⌘0 调字号
- 本机终端里的文件路径也能按住 ⌘ 点开（Claude Code 打出来的截图路径、`src/main.rs:12`）：图片、PDF、音视频用默认程序打开，文本进文本编辑器，文件夹在访达里打开
- 程序经 OSC 52 复制的字（tmux、Neovim 和不少终端工具）直接进 Mac 的剪贴板，在 SSH 连着的服务器上复制也一样
- 剪贴板里是图片时，⌘V 把它粘给本机终端里的 Claude Code，同它自己的 Ctrl+V
- Mac 的编辑键，同 Ghostty：⌘← / ⌘→ 到行首 / 行尾，⌘⌫ 删到行首，⌥← / ⌥→ 按词移动
- 粘贴多行文字时，如果程序会逐行执行（没开括号粘贴），先问一句再贴
- 标签切换 ⌘1 … ⌘9、⌘⇧[ / ⌘⇧]（或 ⌃Tab / ⌃⇧Tab）；双击标签或右键可重命名。全屏用 🌐F 或 ⌃⌘F
- 同一台服务器开几个标签：已经开着的服务器再连一次（⌘K，或侧栏双击）就在它的标签后面再开一个。每个标签各是一条 SSH 连接，一个标签里 `sudo -i`、刷屏、传大文件都不影响别的
- 终端 / 文件管理 / 系统 用 ⌘I / ⌘O / ⌘P 切换
- 命令片段（⌘⇧P）：常用命令存起来，回车执行；可以所有服务器通用，也可以只给某一台用
- 目录收藏（⌘⇧D）：常用目录点星星收藏，回车就 `cd` 过去（文件管理页里是直接跳转）；每台服务器一份，本机终端也有；收藏可以起名字
- 掉线后标签和屏幕内容都留着，按回车原地重连

**连接管理**
- 密码 / 私钥（含私钥密码）认证；私钥选「自动」时按 `~/.ssh/config` 和 SSH Agent 免密登录；可从 `~/.ssh/config` 导入主机
- 快速连接（⌘K）：敲几个字母回车就连
- 分组管理，侧边栏拖拽排序、跨组移动；侧边栏可整个收起（⌘B），终端占满宽度
- 连接的图标是服务器的系统（Ubuntu、Debian、CentOS、Alpine、macOS…），登录后自动认出来；不想要的话在设置 →「外观」里换成通用的服务器图标
- 后台预热连接池 + `TCP_NODELAY`，首次连接快，首屏输出不丢不乱序
- 关掉窗口时 SSHL 和所有会话都在后台留着，点程序坞图标就回来；开着标签时 ⌘Q 先问一句

**文件管理**
- 本地 / 远程双栏，拖动调整面板宽度
- 文件与目录上传下载：排队一个一个传，显示速度和剩余时间，可以中途停止；遇到同名文件先问覆盖还是跳过
- 跟着终端走：终端 cd 到哪，文件管理就到哪；终端里 `sudo -i` 之后，文件管理也以 root 身份操作
- 把文件拖到终端上，直接上传到终端当前目录；常用的远程目录可以收藏（⌘D）
- 双击远程的文本文件直接在 SSHL 里改（⌘E 切到编辑器）：⌘S 存回服务器，权限不变；没有写入权限时可以用 sudo 保存，所有者也不变。有行号、撤销、查找替换（⌘F / ⌥⌘F），nginx、shell、YAML、JSON、INI / systemd、TOML、Dockerfile、Python、JavaScript、PHP、SQL、XML、Markdown、Lua 语法高亮，颜色跟终端配色。「格式化文档」（⇧⌘F 或右键，快捷键可以在设置里改）整理 JSON、JavaScript / TypeScript、YAML、TOML、CSS / SCSS / Less、HTML / Vue / Svelte、XML、Markdown、shell 脚本、Python、Go、PHP、Lua、SQL 和 Dockerfile，用的是各语言常用的格式化器（gofmt、shfmt、Ruff……）；nginx、git、systemd、ssh 和 php.ini、my.cnf 这类 INI 配置照读它的程序的规矩排。算一步，⌘Z 撤得回去。右键远程的文本文件选「编辑」也是在这里打开。打开之后服务器上的文件被改过的话，存之前先问；掉线时按的保存，重连上就存；没保存的文件关之前一定先问
- 图片、PDF、音视频用预览或 QuickTime 打开；右键「用默认程序打开」用本机的程序打开任何文件，每次保存也自动传回服务器
- 原地改名：选中后按回车，或者右键「重命名」
- 新建远程目录，修改权限（常用权限一键选）与属主
- SFTP 复用已建立的 SSH 会话，不额外建连
- 传得快：优先用 AES-256-GCM，跑在 CPU 的 AES 指令上，比 ChaCha20 快三倍左右（连本机的 SSH 服务器约 900 MB/s）

**系统**（⌘P）
- 负载、内存、磁盘、运行时间
- 进程、监听端口、systemd 服务三个列表，可搜索（命中的字高亮）、排序；可以结束进程、启停服务、开关开机启动
- 进程合起来看：服务器上 nginx 的 master 和 worker、PostgreSQL 和它的后台进程各是一行，点开看每个进程；常见的服务端软件和 AI 工具（nginx、Redis、PostgreSQL、Docker、Node.js、Claude Code、Codex、Gemini CLI、Ollama…）带标志
- 磁盘占用：磁盘快满时看是哪个文件夹、哪个文件占得多——点「开始扫描」，再像 ncdu 一样按大小一层层往下点，列表旁边是矩形树图。扫描用低优先级跑，离开这一页就停，不会一直压着服务器
- 本机终端标签也有，看的是这台 Mac：进程按应用合起来、带应用图标（Chrome 的 Helper 算 Chrome，Docker 的虚拟机算 Docker），监听端口（别的用户的端口也能看到是哪个进程）和磁盘占用，端口被占了直接找到进程结束掉。重新扫描这台 Mac 时只重看上次扫描之后改过的文件夹，一秒以内就好

**快捷键**
- 上面这些快捷键都可以在 设置 →「快捷键」里改：点一下再按新的组合键。默认快捷键跟着键盘布局走（法语 AZERTY 键盘上 ⌘1 就是 ⌘&，同其他 Mac 应用）

## 快速开始

### 下载安装

从 [Releases](https://github.com/qfdk/sshl/releases/latest) 下载最新版本，解压后拖入「应用程序」，从那里打开。需要 Apple 芯片（M1 及以后）的 Mac，macOS 11 或更新版本。

应用已用 Developer ID 签名并通过 Apple 公证，双击即可打开。

每次打开 SSHL 时到 GitHub 查一次有没有新版本。有的话点「更新并重启」：SSHL 下载新版，核对是同一个开发者签的名、版本号也对得上，换掉自己再重新打开。不点就什么都不下载。菜单栏「SSHL → 检查更新…」可以马上查，设置 →「关于」里可以关掉打开时的检查。除了你自己的服务器，SSHL 只连 GitHub。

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

产物在 `target/release/bundle/SSHL.app`。`scripts/deploy.sh` 把它装到 /Applications（本机有 Developer ID 证书时重签）。

## 数据存储

- 连接、分组与加密后的凭据存于 SQLite（`~/.sshl/sshl.db`）
- 凭据加密密钥单独存放在 `~/.sshl/master.key`（权限 0600）
- 主机公钥记录在 `~/.sshl/known_hosts`；`~/.ssh/known_hosts` 里已经认可的主机直接信任，照 OpenSSH 的读法认主机通配、哈希过的主机名和 `@revoked`（只读不写）

## 安全说明

- 密码与私钥密码用 AES-256-GCM 加密；密钥与数据库分离，数据库被拷走或同步也解不出密码
- 主机密钥：首次连接时显示指纹请你确认，确认后才记录；之后密钥变了会提醒，由你决定是否信任新密钥（防中间人）
- 自动填密码全程在后端完成，明文不经过渲染层；只有终端出现密码提示时才显示填充按钮

## 许可证

[GNU General Public License v3.0](LICENSE)（GPL-3.0）——衍生作品须以相同许可证开源。
