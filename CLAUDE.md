# CLAUDE.md

Guidance for Claude Code when working in this repo.

## Project Overview

原生 macOS SSH 客户端：终端 + SFTP 文件管理。界面是 GPUI（Zed 的 GPU 界面框架），终端模拟是
libghostty-vt（Ghostty 内核），后端是 Rust（russh + russh-sftp）。不用 WebView / Tauri / JS。

## Layout

```
Cargo.toml            workspace（版本号在 [workspace.package]）
rust-toolchain.toml   Rust 1.100.0（只在本仓库固定）
crates/core/          sshl-core：SSH / SFTP / 存储后端，不依赖界面框架
crates/app/           sshl：GPUI 应用（工作区、侧栏、终端、文件管理、对话框）
  src/workspace.rs    工作区：状态、整体布局、切标签和视图、窗口和退出；做法按功能分在 workspace/ 下：tabs.rs（标签栏的规则，不碰界面）、
                      overlays.rs（对话框、浮层、焦点归谁）、connect.rs（连接、重连、断开、掉线）
  src/terminal/       终端：engine.rs（终端线程）、frame.rs（帧快照）、view.rs（绘制 + 输入法）、glyphs.rs（字形缓存）、keys.rs
  src/files/          文件管理（本地 / 远程两栏、传输、跟随终端用户）：view.rs 只放状态和整体布局，做法按功能分在 view/ 下
  src/editor/         内置编辑器（服务器上的文本文件）：page.rs（编辑器页：文件标签、保存、查找替换）、syntax.rs（按行扫的语法高亮）、
                      highlight.rs（接到 gpui-base 的编辑器）、palette.rs（颜色跟终端配色）、text.rs（编码、行尾、缩进）
crates/format/       sshl-format：编辑器「格式化文档」能格式化的种类（Kind）、报错，和起格式化子程序、等它的那一套（process.rs）。SSHL 主程序只链接这个
crates/formatters/   sshl-formatters：Rust 写的格式化器（dprint 插件、malva、markup_fmt、pretty_yaml、Ruff、Mago、StyLua，nginx、XML、INI 一类自己写的），只链接进格式化子程序 sshl-format
                      （crates/app/src/bin/sshl-format.rs，和 sshl 一起编、一起装在 SSHL.app/Contents/MacOS/）。不能并回 sshl-format：Ruff 依赖的 salsa 带静态构造函数，
                      链接器删不掉，放在主程序链接的包里时主程序大 2 MB
crates/format-go/    sshl-format-go：Go（gofmt）和 shell 脚本（shfmt）的格式化子程序。格式化器是 Go 写的（go/，build.rs 编成静态库链接进来），
                      所以单独一个程序、单独一个包：SSHL 和 sshl-format 不带 Go 的运行时，sshl 也不依赖它（cargo build -p sshl 不用装 Go）
crates/finder-button/ open-in-sshl：访达工具栏按钮（只依赖 objc2，不链接 GPUI）
assets/               内置字体、Lucide 图标（线宽 2.5）、服务端软件、AI 工具和系统的标志（icons/brands，Simple Icons 16.36.0，Redis 用 12.0.0 的经典标志，OpenAI 来自 gilbarbara/logos；大多 CC0，个别另有许可，逐个记在 icons/brands/LICENSE；几个系统的官方彩色版在 icons/brands/color/，许可另见那里的 LICENSE）、应用图标、Info.plist 模板；bin/sshl（命令行）、finder-button/（访达按钮的 Info.plist、图标、中文名）、entitlements.plist（Apple Events 授权，两层都用）
vendor/russh/         russh 0.45 + 四个补丁：手动接收窗口、OpenSSH 换密钥不断开、GCM 解密少拷一份、通道数据不锁内存（见 vendor/README.md）
vendor/russh-cryptovec/ russh-cryptovec 0.7.3 + 补丁：清零用 memset_s、不 mlock 的通道数据缓冲区
vendor/russh-sftp/    russh-sftp 2.4.0 + 补丁：句柄按字节来回（原来同时开不到第 129 个文件）、能并着发的定位读、服务器通告的上限、底下按请求收发的会话（见 vendor/README.md）
.cargo/config.toml    aarch64 打开 aes / polyval / chacha20 的硬件实现（RustCrypto 默认纯软件）
vendor/gpui-pre/      gpui-pre 0.3.12 + 两个补丁：缓存视图照抄时重放无障碍信息、一帧里画过的字形不再查第二遍（见 vendor/README.md）
vendor/libghostty-vt-sys/ libghostty-rs 的构建包 + 补丁：编译前给取来的 Ghostty 源码打上，匹配很多时刷新搜索不再是「匹配数 × 历史页数」（见 vendor/README.md）
scripts/              bundle.sh（构建 SSHL.app）、deploy.sh（本地安装）、release.sh（签名 + 公证的发布包）、sign.sh（三处共用的签名）、finder-button-icon.swift（访达按钮的图标）
tests/                fixtures-sudo.Dockerfile：sshl-core 集成测试用的 sshd 容器；fixtures-centos7.Dockerfile：老 OpenSSH（7.4，不通告上限）的容器
```

## Build & Run

```bash
brew install zig                   # Zig 0.17：libghostty-vt 构建用
brew install go                    # Go：sshl-format-go（gofmt、shfmt）构建用
cargo run -p sshl                  # 开发版（debug；libghostty-vt 也是 Zig Debug，刷屏很慢，测性能用 release）
                                   # 它只编 sshl 本身：编辑器的「格式化文档」用的子程序 sshl-format 要 cargo build -p sshl（两个一起编），
                                   # Go、shell 用的 sshl-format-go 要 cargo build -p sshl-format-go，不然是旧的或没有
cargo test -p sshl-core            # 后端单元测试（集成测试 #[ignore]，要 SSHL_SFTP_IT / SSHL_SUDO_IT 指向测试容器）
cargo test -p sshl                 # 界面纯逻辑测试（分组、帧、键位、设置迁移、文件管理逻辑）+ 提示框的键盘交互（gpui 的 test-support，只在测试里开）+ 格式化子程序（tests/format_process.rs）
cargo test -p sshl-formatters      # 各种格式化器的输出（种类、报错的来回在 cargo test -p sshl-format）
cargo test -p sshl-format-go       # Go、shell 脚本的格式化（经真的 sshl-format-go 跑）
python3 tests/ui/shortcuts.py     # 快捷键 × 状态矩阵（真实按键投给后台的测试实例，不抢焦点；要先 build --release --features devhook，SSHL_UI_SSH=<已存的连接> 加跑 SSH 的）
cargo clippy --workspace --all-targets   # 自己的 crate 保持零警告（vendor/russh 的 3 条不改：一条没用的 import、两条弃用的 std::u32::MAX / u8::MAX；vendor/russh-sftp 的 1 条不改：弃用的 fetch_update；补丁保持最小）
scripts/bundle.sh                  # release 构建 + 组装 target/release/bundle/SSHL.app（ad-hoc 签名）
scripts/deploy.sh                  # 装到 /Applications（Developer ID 重签 + 自定义图标），先跑 bundle.sh；先在 target/release/deploy 里签好名，才退出正在运行的 SSHL、换上
NOTARY_PROFILE=<配置名> scripts/release.sh   # 发布包：Developer ID 签名 + 公证 + 装订，产物 target/release/SSHL-v<版本>-macos.zip（每一步都过了才有，送公证的是另一个名字）
```

## Key invariants

- **版本钉死**：`gpui-pre` / `gpui-pre-platform` = 0.3.12、`gpui-base` = 0.9.1 必须配套（每周发版、常有破坏性改动），
  `libghostty-vt` 钉在 git rev（它的 `libghostty-vt-sys` 是 vendor 进来打了补丁的，换 rev 时一起重拷、补丁移植过去）。升级要一起升并重测启动和终端。gpui-pre 是 vendor 进来打了补丁的（缓存视图照抄时重放无障碍信息；
  一帧里画过的字形不再去文字系统、图集再查一遍。见 vendor/README.md），升级时补丁要移植过去、跑 `cargo test -p sshl -- a11y_cache_tests glyph_tile_tests`。
- **不用 gpui-component / gpui-kit 的样式层**：它的 init 枚举全部系统字体，冷启动多 ~170ms（实测 320ms → 488ms）。
  只用 `gpui-base`（输入框 / 输入法、焦点、弹层等行为），外观在 `ui.rs` 按纸页设计自己画。
- **冷启动**：从 `open` 到窗口显示中位 ~300ms（旧 Tauri 版 ~600ms）。启动路径上别加同步 IO、字体枚举、网络；
  系统字体列表只在设置对话框里后台加载。启动时不主动激活应用（Finder / Dock 打开时系统会激活）。
- **窗口**：透明标题栏，红绿灯在侧栏顶部单独一行；拖动区用 `workspace::drag_region`（按下移动窗口、双击缩放）。
  窗口选项 `app_owns_titlebar_drag: true`：AppKit 不再在标题栏高度内自己拖窗口（标签就在那一条里，不设的话拖标签排序时
  整个窗口跟着走，GPUI 层面拦不住；devhook 的合成事件也碰不到 AppKit 这层，测不出来）。所以能拖窗口的地方都要是 drag_region
  （顶栏的上边距算在顶栏里）。拖动区里的标签、按钮外面包 `workspace::controls`（按下不冒泡给拖动区）。
  没有底部状态栏。终端页、编辑器页（和没会话时的空页面）任何时候都贴满内容区，左贴侧栏 / 窗口、右下贴窗口，直角无阴影（同 Ghostty）；
  文件管理 / 系统页在侧栏展开时右下留 6px（`CONTENT_EDGE`），收起时也贴满；顶栏两边留 6px。设置按钮在侧栏标题行（+ 和收起按钮之间）。
  侧栏收起（⌘B，`settings.sidebar_collapsed`）= 整个不画，不留图标栏：顶栏和红绿灯同一行，左边让出 `TRAFFIC_LIGHTS_WIDTH`、
  只放展开按钮（新建连接不重复放，标签栏末尾有 +）。收起时焦点在搜索框里就交回内容区——直接问焦点句柄，
  不看 `search_focused`：窗口不在前台时 GPUI 不发 Focus / Blur 事件。
  紧凑标题栏（设置 →「外观」→「标题栏」，`settings.compact_title_bar`，默认开——2026-11-23 用户「紧凑作为默认吧」，原先默认关；用户 2026-11-22：⌘B 时最上面那栏「跟 Ghostty 的效果一样」，原来的「感觉有些大」）：
  只在侧栏收起时生效（`Settings::compact_bar`）。顶栏缩成 32pt 高的一行（`COMPACT_BAR_HEIGHT`，同 Ghostty 的标题栏），红绿灯挪到 (9, 9) 在这一行里竖直居中
  （`workspace::traffic_light_position`：开窗时 `main.rs` 按它定，之后 `Workspace::render` 里变了才调 `set_traffic_light_position`），
  标签、按钮、分段控件 24pt 高，顶栏和下面的页面之间不留缝（原来隔 10px）。配色是 `topbar::CompactBar`：底下是终端、编辑器页（或没会话的空页面）时底色取终端配色，
  字和图标同 Ghostty 用中性的白 / 黑（试过终端前景色：Carbonfox 的前景是黄的，标签成了一排黄字），没选中的按每套配色算到对底色 ≥ 4.5:1（`muted_alpha`，有测试）；
  在文件管理 / 系统页上用界面的颜色。按住 ⌘ 的角标在紧凑时小一号。
  顶栏按钮下面的弹层（命令片段 / 目录收藏面板、填充密码菜单）一律经 `topbar::dropdown` 挂上去，它在 `deferred` 里面把字色换回界面的：弹层是界面配色的卡片，
  字排版时跟着挂载处的颜色，以前继承了紧凑顶栏的白字，深色配色上收藏的名字、命令片段白字白底看不见（用户 2026-11-23 报过，有测试）。
  这些弹层按在外面就收（`topbar::closes_when_pressed_outside`；按在打开它的按钮上不收，交给按钮的开关）；填充密码菜单再点 ▾、在它的输入框里按 Esc 也收。
  窗口开在哪、多大（`screen.rs`）：屏幕一律是鼠标所在的那块（用户 2026-11-09：多屏时在哪块屏幕上点开就在哪块，不固定主屏、不进原生全屏）。
  没摆过的铺满那块屏幕的可用区域（让出菜单栏和程序坞）；用户挪过、改过大小的记住（`settings.window_frame`：左上角离所在屏幕左上角多远、多大，
  不记是哪块屏幕），下次照这个大小和位置开，这次的屏幕放不下就收进可用区域里（`screen::opening_bounds`）——V2EX 上有人报过（2026-12-20）
  「调整大小后，下次启动还是全屏的」，以前每次都铺满。和可用区域一样大的（没动过、又拉满了、双击标题栏放大了）不记：下次照旧铺满，
  而不是带着这块屏幕的大小去另一块。宽高各差不到 2pt 就算一样大（`screen::frame_to_keep`）：有程序坞的屏幕上，经辅助功能接口改大小的窗口
  （Rectangle 这类窗口管理工具走的就是这个接口；实测是直接调接口，没装那些工具）底边停在程序坞上方 1pt，真机实测可用区域 2048×982、窗口 2048×981；没有程序坞的屏幕上正好，双击标题栏的缩放也正好。
  怎么记（`screen::FrameMemory`，工作区留着它）：窗口挪了、改了大小，停下 400ms 才写一次（拖的途中每一步都有通知）；
  原生全屏里的大小不记；位置大小没变的通知不算（在小屏幕上打开时记着的是收小了摆的，把那种通知当成「铺满」的话，大屏幕上记着的就被冲掉了）；
  屏幕配置变了之后 3 秒内（`screen::REARRANGE`；插拔显示器、改分辨率，`cx.observe_displays`）窗口的变化都算系统摆的、不记，到点以窗口那时的样子为准，之后再变才算用户的：
  那是系统自己把窗口挪到剩下的屏幕上、改它的大小，SSHL 常驻、天天跟着笔记本插拔扩展坞，记了的话铺满的窗口从此按那次被系统改成的大小开。
  真机上（副屏改分辨率）系统先改窗口，屏幕的通知晚 20–40ms 到，再过约 0.3 秒还有一批窗口通知；放得下的窗口也会被按比例挪位置（1920 宽改成 1600 宽，(300,150) 挪到 (167,64)），
  分辨率改回来时系统又把它摆回原样。屏幕没了再回来（把副屏并成主屏的镜像再拆开，对应用就是 `Removed` / `Added`）也一样：
  屏幕没了系统把窗口挪到剩下的那块上、放不下的收小，屏幕回来又原样放回去，前后的通知同样都在 0.3 秒以内。
  所以不能只等窗口停稳的那 400ms（第一版是这样，系统晚一点再摆一下就被当成用户摆的），留 3 秒是实测的十倍。
  3 秒只从屏幕的通知算起，不跟着窗口的通知往后延：用户正拖着窗口时到点的，松手后照记；这 3 秒里用户自己摆的分不清是谁，不记，再动一次才记；
  测试口开着的实例也不记（自动化测试用的是真的设置文件）。`SSHL_DEV_SIZE` 照旧盖过记着的。
  真机测法：隔离主目录的开发版开在副屏，用辅助功能接口按进程号设窗口的位置大小（和用户拖动走同一条 AppKit 路径），看隔离目录里的 settings.json；
  别按绿灯、别设 AXFullScreen 测全屏：进全屏会把开发版变成前台，抢走用户正在用的窗口。
  测两块屏幕（挪到主屏、在主屏上打开）：从命令行起的开发版不是前台应用，窗口排在用户前台窗口的后面，用户的窗口铺满主屏时挪过去是看不到的；
  每挪一步先按 CGWindowList 的前后顺序确认它还在后面，跑到前面就马上挪回副屏。
  测屏幕配置变化：真的插拔做不了，写个小工具用 CoreGraphics 把副屏临时换一个分辨率（`CGConfigureDisplayWithDisplayMode`，用 `forAppOnly` 提交：
  只在工具运行期间有效，它退出、被杀掉系统都会还原），不动主屏；要测屏幕没了再回来，同样的办法把副屏并成主屏的镜像几秒再拆开
  （`CGConfigureDisplayMirrorOfDisplay`，主屏的分辨率不变，但窗口会被系统挪到主屏上，趁用户不在时做）。
  要看通知的先后就给开发版临时加带时间戳的日志，测完丢掉。
  关窗口（红点 / 没有标签时 ⌘W）只隐藏应用、进程常驻（会话、预热连接都留着），点 Dock / ⌘Tab 回来就显示；⌘Q 退出。
  关窗口一律走 `Workspace::close_window`（记下 `closed` 再藏起来），之后窗口再被激活就算重新打开 SSHL（`reopened`：没标签就开本机终端、检查更新）。
  原生全屏里 macOS 不藏应用（`hide:` 直接被忽略，用户 2026-11-25 报「全屏之后红色关闭按钮无效」；退出动画途中藏也会在动画结束时被拿回来）：
  `close_window` 在全屏时先退出全屏，等 AppKit 的「已退出全屏」通知再藏（`fullscreen.rs`，GPUI 不往上报这个时刻），回来时是普通窗口（同 Ghostty）。
  不靠 GPUI 的 `on_reopen`：它只在没有可见窗口时才调，藏起来的窗口系统照样算可见，从程序坞点回来时根本不调（实测：给藏起来的进程发 reopen 事件，回调不跑）。
  ⌘Q 开着标签时先确认（`Workspace::request_quit`，用户手滑按到过，所有会话一起没了），没有标签直接退。按住 ⌘Q 会连发：确认框开着时后面几次不叠框、也不算确认。
  这个动作要由工作区的元素接（`.on_action`），不能在全局处理函数里直接 `window.update`：按键分发途中窗口正被占着，拿不到。
  没有主窗口时（⌘M 最小化了）菜单的 ⌘Q 没人接、落到 `main.rs` 的全局处理：它 `cx.defer` 等这一轮完了再进窗口，把窗口拿出来交给 `request_quit` 问，
  不能直接退（以前就是直接退，最小化后手滑按 ⌘Q 所有会话不声不响全没了）。已经有提示框开着时 ⌘Q 不再排一个「退出」在后面。
- **终端线程模型**：libghostty-vt 的类型都是 `!Send`，每个会话一个终端线程独占它（`terminal/engine.rs`）。
  SSH 输出、键鼠、改尺寸都以 `Input` 消息进来；界面只拿 `Frame` 快照来画，行是 `Arc<Row>`，没变的行沿用。
  程序原样重写的行（Ink 每次重画整块、vim / htop 刷新整屏，libghostty 照样标脏）按内容比，一样就沿用原来那个 `Arc`；
  整帧一样就不出新帧（`Painter::build`）。界面按 `Arc` 认出没变的行，不重画（见「终端的字按块缓存」）。
  拼一行时整行的原始格子一次拿到（`cells_raw`），字、宽度、样式号、底色直接从格子的位上读（`raw_cell`），样式在一行里第一次见到
  那个样式号才去问（`StyleCache`）；原来逐格问 libghostty，每格九次左右的 C 调用，整屏重画时占终端线程一半。格子各段的位置由
  `raw_cell_layout_matches_libghostty` 拿 libghostty 自带的类型清单（`ghostty_type_json`）逐段核对：升级 libghostty 后它失败就是格子布局变了。
  光标模式（`CursorPolicy`）、GNU screen 这类逐字节看输出的地方先用 memchr 找 ESC，一片里没有就整片跳过。
  每轮先处理控制消息（按键、^C 不排在积压输出后面），输出按 64KB 切片解析，刷屏时最多 16ms 出一帧。
  同步输出（DEC 2026，Claude Code / Ink、neovim 重画时用；libghostty 对 DECRQM 2026 答「支持」，Claude Code 据此启用）：
  `on_render_hold` 回调在 hold 开始时（vt_write 中途）就把当时完整的一帧拼好（`Painter`），hold 期间只显示这一帧，
  结束后按最新的出帧，最长 1s 超时。不认的话擦掉重写的中间状态会被画出来，整块闪。
  键盘 / 鼠标 / 粘贴 / 焦点的编码都交给 libghostty（应用光标键、Kitty 键盘协议、括号粘贴）；
  在终端里按下的键拖出终端（顶栏、侧栏、窗口外）后，移动和松开照样交给选区 / 程序（`drag_button`，元素 paint 时在捕获阶段接住：GPUI 只把它们发给鼠标下面的元素）。
  选区是 libghostty 的；回滚历史到了上限整页丢最早的行时，它把落在丢掉那页里的选区两头挪到剩下的第一格、不清掉（复制出来是一个错字）。
  所以选区两头各钉一个 `TrackedGridRef`（`SelectionGesture::ends`），出帧、复制前看两个都没了值就清掉选区；只丢了前面一截的照留着。
  普通字符走 GPUI 的输入法通道（`EntityInputHandler`），中文输入法组字画在光标处。程序藏起光标时（Claude Code / Ink 自己画光标）
  帧里照样带它的位置（`Cursor.visible` 为 false，不画也不闪），组字和候选框跟着它（同 Ghostty）。
  组字里没有可见字符就不画（`visible_composition`）：鼠须管把拼音显示在候选框里时，只往组字里塞一个占位（官方版全角空格、
  去下划线补丁版零宽空格），画出来只是光标边上一截下划线（零宽文字 GPUI 还会往左补半个字宽的下划线）。组字状态照旧，
  `key_down` 看到有组字就不把按键发给远端，所以占位不能当成没有组字。
  粘贴图片（⌘V / 右键粘贴，`view.rs` 的 `clipboard_paste`）：剪贴板里没有文字但有图片时发一次空粘贴——开了括号粘贴的程序收到一对空括号，
  Claude Code 在 macOS 上据此自己去读剪贴板里的图（同它的 Ctrl+V）；图片不经过终端，没开括号粘贴的程序什么都收不到。只对本机终端有用，
  SSH 那头的程序读不到这台机器的剪贴板。
  程序往剪贴板写（OSC 52：远程的 vim / tmux、Mistral Vibe 里复制都走这条）照写系统剪贴板（`engine.rs` 的 `on_clipboard_write` → `Event::Clipboard`，
  同 Ghostty 默认的 clipboard-write = allow；只收纯文字，primary 和清空请求不理；测试口开着时只记日志 `clipboard write: …`）。以前没接，libghostty 直接丢掉，
  在这些程序里复制什么都进不了剪贴板。读剪贴板（OSC 52 `?`）不接：远程的程序读不到这台机器的剪贴板。
  粘贴保护（同 Ghostty 的 clipboard-paste-protection）：程序没开括号粘贴（帧里的 `bracketed_paste`；CentOS 7 的 bash 4、sh、读输入的 cat）、
  字里又有换行时先问（`paste_needs_confirmation`）——换行就是回车，一粘就逐行执行。开了括号粘贴的照常贴；括号粘贴里的 ESC 由 libghostty 换成空格，提前结束不了。
  ⌥← / ⌥→ 发 ESC b / ESC f（按词移动），⌘← / ⌘→ 发 ^A / ^E、⌘⌫ 发 ^U，同 Ghostty 在 macOS 上的默认键位（`keys::text_shortcut`，Kitty 键盘协议开着也一样）；
  编码器会把 ⌥← 编成 `CSI 1;3D`，Debian / Ubuntu 的 bash 不认，命令行里打出「;3D」。
- **回滚历史**（`engine.rs` 的 `SCROLLBACK_BYTES`，每个终端 200 MB，210 列宽约 11.6 万行；用户 2026-12-29：脚本「output 一阵子之后，就没有办法看到第一行了」，原来 20 MB 只有 1.1 万行）：
  按没压缩的大小算，用到多少占多少。历史变了 1 秒后开始压缩（`Compressor`，libghostty 的增量压缩，每步不到 1ms，有积压的输出、开着搜索时不压），
  日志这类文字压到二十分之一左右。约好的时刻不随新输出往后推，不然 `tail -f` 永远轮不到。
  能放到这么大靠的是 vendor/libghostty-vt-sys 的补丁：原版每次刷新搜索，每个匹配都把所有历史页扫一遍，⌘F 搜单个字母（搜 error 也是从 e 敲起）
  在 200 MB 历史里一次要停 700ms，打了补丁 9ms（上游 main 2026-12-29 时还没修）。升级 libghostty 后、或再往上加之前，跑
  `cargo test --release -p sshl --bin sshl bench_search -- --ignored --nocapture` 看耗时。
- **终端里查找**（⌘F，`terminal/view.rs` 的搜索条 + `engine.rs` 的 `SearchDriver`）：用 libghostty 的 `Search`，搜回滚历史和屏幕（ASCII 字母不分大小写）。
  终端线程每轮最多搜 4ms（`SEARCH_SLICE`），结果（总数、第几个、屏幕上看得见的匹配按行切好的 `MatchSpan`）放进帧的 `search`；
  界面画淡黄底黑字、当前选中的橙底。一敲词就选中最新（最靠下）的那个，↵ / ⌘G 往更早的、⇧↵ / ⌘⇧G 往回，Esc 关（屏幕停在找到的地方）。
  搜索条是终端的兄弟元素、不在 `Terminal` 上下文里：放进去的话在里面敲的字会被终端的 key_down 发给远端。
  选中项由我们自己管（`SearchDriver::select`：记它第一格在整个屏幕里的位置和「第几个」），不用 libghostty 的 select_next / select_prev：
  它的匹配列表按文档是从新到旧，实际上屏幕跨几个内部页时这几页的先后是反的（`[旧页][新页][更早的历史]`，每段内部从新到旧；
  根因在它的 `search/active.zig`，页是倒着加进正向窗口的），照它的顺序走会跳来跳去，而且它只能一步步走、每步要重扫活动区。
  `frame::newest_first_segments` 只扫屏幕附近那一段找出页的交界、把列表切成真正从新到旧的几段，跳转一步到位；
  滚过去时把匹配放在离顶三分之一处（头两行被搜索条盖着，算看不见）。改尺寸后 libghostty 从头重搜，选中项按位置对回去。
  选中项还用 libghostty 的 `TrackedGridRef` 钉在那一格上（`SearchDriver::anchor`）：回滚历史到了上限整页丢最早的、行号整体前移时按它对回去，不跳到更新的匹配上。
  换了屏（进出备用屏、断线时搬画面）libghostty 改在新的那块屏上搜，选中项和锚还是另一块屏上的：丢掉、重选最新的那个（`SearchDriver::follow_screen`）。
  匹配很多时 libghostty 的 `feed` 不便宜（200 MB 回滚历史里搜一个常见字母，release 实测 feed 一次 9ms）：每次刷新只 feed 一回
  （tick 之后用一份快照取高亮），超过 `NEWEST_EXACT_MAX` 个匹配时不再每次取整张列表核对选中项，
  并且按上次刷新的耗时节流（`search_next`，搜索最多占终端线程约两成），刷屏时高亮晚一点跟上、按键和 ^C 不受拖累。
- **终端里的链接和字号**：按住 ⌘ 时鼠标下的网址画下划线、光标变手形，⌘ 点击打开（这次按下、拖动、松开都不交给选区，也不上报给程序；
  松开时才打开，按下后拖开了不算——按下就开的话浏览器抢走前台，松开收不到）。
  纯文本网址在界面线程按帧识别（`frame::link_at`：沿软换行 `Row::wrapped` 拼出整条逻辑行再找，折成几行的长链接是一个；
  结尾的标点和没配对的右括号不算）；OSC 8 超链接不在帧里，只在点击时问终端线程（`Input::LinkAt`，查那一格的 `hyperlink_uri`），
  所以悬停时只给纯文本网址画下划线。点击时 OSC 8 优先（程序明说的目标；显示的字可能是截断的或另一个网址），没有才用纯文本的。只开 http / https / mailto（`frame::openable`），file: / javascript: 之类一律不开，ftp: 也不开（访达会去挂载对方的服务器）。
  OSC 8 的目标悬停时看不到：屏幕上显示的是一个站的网址、超链接却指向另一个站（`frame::disguised`，比主机）时先弹框给用户看真正的目标；同一个站（显示的是截断的网址）直接开。
  主机照浏览器的认法找（`link_host`：协议后面的 / 和 \ 不管几个都跳过，\ 也算路径的开头——`https:///evil.example` 浏览器开的是 evil.example），认不出主机的网页地址也先问。
  例外是程序把网址后面的字也括进了超链接（`frame::link_click` → `LogicalLine::swallowed_by`）：Claude Code 给回复里的网址自动挂超链接时一直括到下一个空白，
  中文句子里网址后面直接接「，」「。」，超链接就成了 `https://a.net，我先…`（以前弹「指向别处」，点「仍然打开」浏览器开出 `xn--net,,-…` 乱码域名，用户报过）。
  超链接 = 屏幕上的网址 + 屏幕上紧跟着的字、多出来的那段从标点 / 空白开头时，开屏幕上的网址（点在被括进去的字上也是）。
  Ink 把放不下的长词硬折到下一行、在下一行重新挂上同一个超链接，所以在整屏上比（`LogicalLine::joined`：硬换行也接上，
  接口处上一行行尾、下一行行首的缩进空白不算）：点下一行被括进去的字也开网址，网址本身被折成两截时开整个网址；
  网址的主机要整个在它开头那一行上，折在主机中间的照旧按超链接先问；
  多出来的从字开头的（路径里直接写中文的维基百科网址）照旧开超链接。中文字的右半边是占位格，点在上面算点在这个字上（`LogicalLine::at`）。
  SSHL 的本机终端里（`TERM_PROGRAM=SSHL`）Claude Code 2.1.326 照样给回复里的网址和状态栏的「/rc」挂超链接（实测录下的输出）。
  **本机终端里的路径**也能 ⌘ 悬停 / 点击（用户 2026-12-05：Claude Code 回复里的截图路径「我需要里面的可以按住 cmd 打开」；它的路径是纯文本，2.1.337 实测没挂超链接）。
  认法照 Ghostty 的 `url.zig`（`frame::path_end`，用例照搬在测试里）：`/…`、`~/…`、`./…`、`../…`、`.config/…`，和有点的相对路径（`src/main.rs:12`，没点的 `and/or` 不算），
  路径里不带空格（Ghostty 的带空格那套不做）；逗号、括号、引号、全角标点（「截图：/tmp/a.png」的「：」）都是边界，句末的 `:.;!?` 不算进去。网址优先。
  SSH 会话里不认（路径在服务器上）。点了在后台找文件（`terminal/local_path.rs`）：`~/` 换主目录，相对路径接在前台进程的目录后面（`local_cwd`，跑 Claude Code 时是它的目录），
  照写的不存在就去掉结尾的 `:行:列` 再试，都没有弹「找不到这个文件」。打开不照 Ghostty 一律交给默认程序：终端里的路径是程序打印的，⌘ 点 `./build` 不该把它运行了——
  图片 / PDF / 音视频（按扩展名）交给默认程序，文本进文本编辑器（`open -t`，`.command`、没扩展名的脚本也只当文字开），普通文件夹在访达里打开，
  其余（可执行文件、安装包、磁盘映像、`.app` 这类带 `Contents/Info.plist` 的包、命名管道）只在访达里选中（`open -R`）。规则在 `files::open_with_local`，测试口开着时只记日志 `open path: …`。
  ⌘+（⌘=）/ ⌘- / ⌘0 放大 / 缩小 / 回默认字号：改的是全局字号并存盘（`settings::update`，所有终端一起变）。
- **GNU screen 不进备用屏**（`terminal/gnu_screen.rs`，效果同 `~/.screenrc` 里的 `termcapinfo xterm* ti@:te@`，服务器上不用配）：
  screen 每次连上（启动、`screen -r`、挂起后 fg）都先发 is2（`\e[!p\e[?3;4l\e[4l\e>`）再紧跟 smcup，认出连着的这一整串就把 smcup 吞掉，之后它的 rmcup 也吞掉。
  只认整串、不只看 DECSTR：别的程序先软复位再进备用屏会被认错，跑在主屏上冲掉回滚历史；认漏了只是照旧进备用屏。
  screen 留在主屏上画，滚出去的行进回滚历史（它在从第一行开始的滚动区底边换行，最后一行是 hardstatus 时 libghostty 也照样存），滚轮、⌘F 照常用。
  不这样的话：备用屏没有回滚历史，滚轮在备用屏里又换成方向键（less / man 靠它翻页），发给 screen 窗口里的程序——
  脚本在跑时被 tty 回显成一串 `^[[B`，还真进了它的输入（用户报过）。vim / less 的 smcup 前面没有 is2，照常进备用屏。
  被切在两片输出之间的半截序列留到下一片再判断；断线原地重连时状态清掉。screen 没发 rmcup 就没了（本机标签里 ssh 上去的连接断了）时，
  之后前面没有 is2 的 smcup（别的程序进备用屏，screen 自己从不这样发）也清掉状态，那个程序的 rmcup 照常交给终端。副作用同 ti@:te@：screen 退出 / 断开后它的画面留在屏幕上，
  screen 里切窗口时几个窗口的内容混在回滚历史里。tmux 不管：`set -g mouse on` 之后滚轮走鼠标上报，tmux 自己翻。
- **终端流控**：shell 通道用 vendored russh 的手动窗口（2MB）。终端线程解析完的字节攒够 64KB（`ACK_BATCH`）才 `ShellHandle::ack`，
  闲下来（没有积压、没有要等的事）时剩下的一起确认：每确认一次都要唤醒 SSH / 本机 shell 那边的线程，本机 PTY 一次只读得出 1KB，
  原来刷屏时每 1KB 确认一次。core 攒够 64KB 补窗口（测试看确认了多少用 core 的 `test-support` feature 打开的 `ShellReceiver::acked_for_tests`，只在 app 的测试里开）；刷屏时积压与 ^C 后的尾巴都以 2MB 为界（release 实测刷屏中 ^C 到 `yes` 退出 71ms）。其他通道（SFTP / exec / 探活）用自动窗口
  （`CONNECTION_WINDOW` 8MB）。不要绕过 ack：不确认的话终端在 2MB 输出后停住。
- **终端外观**：铺满内容区，四边 4px 内边距。排不下一整行的余量全放在上面（`grid_offset`）：最后一行（nvim 状态栏）下面正好只有 4px。
  底边这 4px 不铺最后一行的颜色，用内边距色（nvim 的背景）。这是试了三种之后用户定的：余量放底下 = 状态栏下一条时宽时窄的深色边；
  4px 铺状态栏的颜色 = 状态栏比别的行高出一截（「多出 4px」）；底边不留 = 贴着窗口底边太挤（「很奇怪」）；
  只在 vim 这类全屏程序里不留（按备用屏判断）也试过，用户看了还是觉得贴得太紧——所以任何时候都留 4px，别再改。左右余量平分。
  边缘整行的底色左右铺到边，上边只铺 4px（再往上是余量，用内边距色）；其余内边距取边缘格子的主色
  并把整行有底色的边缘行（除了最后一行往下）延伸进去（`frame::pick_edge_bg` / `edge_extension`）。默认光标闪烁竖线，DECSCUSR 0 和软复位（DECSTR，`CSI ! p`，同 libghostty）回到它。光标闪不闪只听 DECSCUSR，
  不认 DEC 12（vim / htop / less 退出时的 cnorm 带 `\e[?12l`，认了之后光标就一直不闪）：`engine.rs` 的 `CursorPolicy` 每片输出后把模式位设回去。
  在备用屏里设的光标样式只在备用屏里算，离开时恢复成主屏上的（`CursorPolicy::feed` 报出离开的位置，`write_output` 在那儿补一句 `CSI Ps SP q`）：
  nvim 退出前按 xterm-256color 的 terminfo（Se=`\e[2 q`，服务器上的也一样）发「不闪的方块」再离开备用屏，不恢复的话之后 shell 里光标一直不闪
  （用户 2026-11-23：「光标还是要闪烁的」「iTerm2 也是一样」；Ghostty 的 terminfo 里 Se 是 `\e[0 q`）。主屏上程序自己设的（zsh 的 vi 模式）照旧，RIS 全部归零。
  粗体 + 基本 8 色画成亮色（同旧版 xterm）。PTY 尺寸变化节流到 ~30 次/秒。
  方块字符（U+2580–U+259F：▀ ▄ █ ▌ ▐ ▛ ▜ ░ ▒ ▓…）不用字体画，按格子自己涂矩形（`terminal/blocks.rs`，同 Ghostty 的 sprite font）：
  字体里 █ 的宽是字体自己的字宽，比按设备像素取整的格子窄一点，相邻两格之间漏一条缝——Claude Code 标志（▐▛███▜▌）上的竖线，用户报过，
  Ghostty 用同一套字体没有。░ ▒ ▓ 画成整格 25% / 50% / 75% 不透明（同 Ghostty），不是字体里的网点。框线（U+2500–U+257F 里的细线、粗线、虚线、半截线、圆角 ╭╮╯╰）也自己画（`terminal/box_drawing.rs`，同 Ghostty）：
  字体里的 ─ │ 伸出格子外一点，相邻两格在接缝处叠着，暗淡（SGR 2，画成半透明）的边框叠的地方亮一截，整条线成了一串珠子
  （Mistral Vibe 的边框全是这样，用户 2026-12-01 报「用 vibe 有点毛病」）。线正好画到格子边上。直线、拐角、分叉（细 / 粗 / 双线混搭）
  照搬 Ghostty `box.zig` 的 `linesChar`，它的块会互相叠（它画在遮罩上不要紧），这里先合成设备像素的遮罩再切成互不重叠的矩形（`disjoint`，有测试逐像素查），
  按（臂, 格宽, 格高, 线宽）缓存。圆角是一条直线 + 四分之一圆 + 直线的描边，两头对准隔壁格子直线的中心。
  线宽同 Ghostty：细线 = 0.05 em（字体建议的下划线粗细）向上取整到设备像素，粗线两倍，双线是两条细线、中间隔一条细线宽。斜线（╱ ╲ ╳）还是字体画的。
  字按格子摆：每个字（按粗体 / 斜体）只排一次版、记下字形，之后每帧直接画在自己那一格的左边上（`terminal/glyphs.rs` 的 `GlyphCache`，
  `Window::paint_glyph`）：终端一格一个字、连字关着，一个字单独排和放在一段里排出来的字形一样，字体回退也是 CoreText 按这个字选的。
  一格里好几个码点的（组合字符、emoji 修饰）整格排一次，也缓存。要看上下文才排得对的字（组合附加符号、阿拉伯文、天城文…，`glyphs::needs_context`）
  照旧同样式的一段一起排，再把每个字放回自己那一格、整段宽改成格数 × 格宽（`view.rs` 的 `snap_to_cells`）。下划线、删除线按格子画成整段
  （`strokes`，中文这类宽字底下是连着的两格，同 Ghostty；原来只画在前一格下面，字之间断开）。
  别换回 GPUI 的 force_width：它只把偏出格子 1px 以上的字拉回去，格宽按设备像素取整后和字宽差一点（2 倍屏 16px：9.5 对 9.6），
  一段里前十来个字跟着段首偏零点几 px；选区、搜索高亮改了颜色就在别处分段，拖着选字时字左右跳（用户 2026-12-05 报过，有测试盯着）。
- **终端的字按块缓存**（`view.rs` 的 `TextBand`）：屏幕上的字每 4 行（`BAND_ROWS`）一块，每块是一个 GPUI 缓存视图（`Entity::cached`）。
  帧换了 `sync_bands` 把行分给各块：块里的行（`Arc` 先比指针）和落在这块里的搜索高亮都没变就不通知它，GPUI 照抄它上一帧画的东西，
  不重新排字、画字形。Claude Code 转圈、打字回显只重画变了的那一块（实测每帧只变一行的转圈 600 帧、侧栏收起：主线程 2.1s → 0.85s，连同字形缓存）。
  字体、字号、格子尺寸变了（块的 `metrics` / `family`）、窗口整个刷新（改设置时 `refresh_windows`、窗口激活）时整块重画。
  画的顺序：底色（终端元素自己画，不缓存）→ 各块的字 → ⌘ 悬停链接的下划线、光标、输入法组字（后画的盖在上面）。
  格子尺寸也不是每帧量（`TerminalView::family`），字体、字号、缩放变了才重量。
  原版 GPUI（gpui-pre 0.3.12，0.3.14 也一样）照抄缓存视图时不重放它里面的无障碍节点、焦点、无障碍动作，而无障碍树每帧整棵重建，
  照抄的那一帧缓存视图里的按钮就从树上没了（`shortcuts.py`、听写工具、VoiceOver 都读这棵树）。vendor 里的 GPUI 补上了
  （vendor/README.md，测试 `a11y_cache_tests`），所以缓存视图里可以放按钮。
- **侧栏、顶栏各自缓存**（`cached_part.rs`）：终端是工作区的子视图，它每出一帧工作区就跟着重画；侧栏（展开时两百来个元素）和顶栏
  原来跟着每帧整个重建、重新排版，比画终端里的字还费。现在各是一个缓存视图（`CachedPart<Workspace>`，画法照旧是 `Workspace::sidebar` /
  `top_bar`），终端出字的那些帧照抄上一帧。什么时候重画：工作区 notify 时（`CachedPart` 观察着工作区）；GPUI 整窗刷新时（设置变了的
  `refresh_windows`、焦点、拖动、窗口激活、改大小）；它里面的东西通知它时（悬停样式、滚动、气泡提示、搜索框 / 改名框这些输入框）。
  **改侧栏、顶栏画到的工作区状态，改完要 notify 工作区**：以前不 notify 也会被终端的下一帧顺带画上，现在会一直是旧的。
  工作区在 render / prepaint 里 notify 不算（GPUI 画的时候不叫观察者）。画到别的视图的状态用 `cached_part::notify_when_changed` 盯着：
  顶栏的标签画了终端断没断开、在不在问密码（`workspace.rs` 的 `tab_state`），终端每帧 notify 时比一下这两样，变了才 notify 工作区。
  顶栏的高度跟着内容走（标签换行、紧凑标题栏、侧栏收起时的上边距），GPUI 缓存视图的大小却只能写在样式里：顶栏内容自己量出高度
  （`cached_part::measured`），`cached_part::Stacked` 先排顶栏、再按量到的高度把页面排在它下面，高度变了当帧就对（不会先按旧高度给终端改一次尺寸）。
  效果（release，1900×1040、每秒 60 帧画 600 帧的 CPU 秒数，侧栏展开）：每帧只变一行的转圈主线程 1.17 → 0.65、总共 1.39 → 0.91；
  整屏滚动重画总共 2.29 → 1.77。
- **终端配色**（设置 →「终端」页的「配色」，`settings.terminal_theme` 存主题 id，默认 `carbonfox`）：内置主题在 `theme.rs` 的 `term::THEMES`
  （`term::Theme`：底色、前景、光标、选区底 / 字、16 色；`term::find` 查不到退回默认，存的 id 不改写）。默认的 Carbonfox 就是原来写死的那套
  （用户 Ghostty 配置），颜色一个都不能变（有测试盯着）。其他主题的颜色取自官方配置，出处写在每套上面；只有两处为了看得清偏离官方：
  Solarized Light 的前景 / 光标用 base01（官方 base00 对底色只有 4.1:1）、Catppuccin Latte 的光标用 Text（官方 Rosewater 只有 2.3:1）。
  测试要求每套前景对底色 ≥ 4.5:1、光标 ≥ 3:1。搜索高亮三个颜色不属于主题，是常量。
  换配色：`TerminalView` 用 `observe_global::<Settings>` 盯着（预览、保存、关对话框还原都会触发），id 变了就给终端线程发
  `Input::Theme(&'static Theme)`，不在前台的标签也发；新终端在 `engine::spawn` 时就拿当前主题。终端线程的 `apply_theme` 交给 libghostty
  改默认前景 / 背景 / 光标和调色板前 16 色（程序用 OSC 改过的照留），libghostty 因此把整屏标脏，下一帧所有行重建：格子里存的是
  「默认色 / 第几号色」，屏幕上和回滚历史里的字都跟着变，真彩色不变。选区色不在 libghostty 里，`Painter.theme` 跟着换。
  终端没出第一帧时的底色、没会话时的空页面、设置里的字体预览也跟着配色；输入法组字用帧里的 `Frame.foreground` / `background`。
- **界面外观**（设置 →「外观」页：跟随系统 / 浅色 / 深色，`settings.appearance`，默认跟随系统）：和终端配色是两回事，只管侧栏、顶栏、文件管理、系统页、对话框。
  `theme::ui` 里每个颜色角色是一个 `Token`（亮、深两个值），`theme::color` / `alpha` 画的时候按当前外观取；写死的 `0xRRGGBB` 也能传，不跟着变
  （只用在跟着终端配色走的地方，比如空页面的提示字）。新颜色一律加成 `Token`，别在界面代码里写死十六进制。
  深色的层次是反的：窗口底（`SHELL`）最暗，卡片亮一点，浮起来的东西再亮一点——所以分段控件的选中项用 `RAISED`、描边按钮用 `CONTROL` / `CONTROL_BORDER`，
  不是 `CARD`（深色下 `CARD` 比槽还暗；描边按钮用 `CARD` 的话在深底上只剩一块暗影，用户看着比旁边的主按钮小）。气泡提示用 `TOOLTIP`。
  浮起来的卡片（下拉列表、弹层、拖动预览）自己设字色（一般是 `FOREGROUND`），别靠继承：`deferred` 的内容排版时跟着挂载处的字色，paint 时却什么都不带
  （GPUI 只恢复元素 id），不传颜色的图标（`ui::Glyph`）paint 时才取色，会画成默认的黑色；拖动预览当窗口的根画，排版、paint 都是黑色。
  深色外观下就看不见了，浅色下黑色和 `FOREGROUND` 几乎一样，不容易发现（2026-11-23 修过拖动预览的名字、字体 / 分组下拉里的 ✓，有测试：
  `ui::inherited_text_color` 两个时刻都看）。字色要设在 `deferred` 里面，设在外面没用。
  当前是不是深色记在 `theme` 的一个静态开关里，`workspace::sync_appearance` 在启动、设置变了（预览 / 保存 / 还原）、系统外观变了时重新定，
  变了就换掉 gpui-base 的 token（输入框的字、占位字、光标从那里取）并重画所有窗口。测试盯着两种外观下的文字对比度。
  devhook 的 `appearance dark|light|system` 只改内存里的外观，看深色界面用；`settings::update` 只写它自己改的那几项，不会把它写盘。
- **多语言**（简体中文 / English；设置 →「外观」页的「语言」，`settings.language`，默认跟随系统「语言与地区」里排在前面、我们又有的那个，都没有用英文）：
  代码里的界面文字就写中文原文，包一层 `tr!("保存")`（带参数 `tr!("删除 {} 个项目", n)`，只认 `{}` / `{0}`，要 `{:.1}` 这类格式先自己格式化好再传）；
  当前语言不是中文时按原文查译文表，表里没有就显示原文。机制在 `sshl_core::i18n`（core 的报错文案也要译，所以放在 core；不依赖界面框架），
  译文表按语言分文件：后端的 `crates/core/src/i18n/en.rs`、界面的 `crates/app/src/i18n_en.rs`。加新文字 = 写 `tr!` + 在表里加一行；
  `i18n_en.rs` 的测试扫全部源码，缺译文、参数个数对不上、表里有用不到的都会失败。加一门语言 = 加一份表 + `Lang` 一个值 + 设置里一个选项。
  同一个词在不同地方译法不同（「端口」是列名 Port、是标签页 Ports）用 `trc!("标签页", "端口")`，表里的键是 `端口|标签页`。
  英文单复数写在译文里：`{0} hidden {0?file|files}`。别把半句话拼起来（「正在」+ 动词 + 名字）：语序各语言不同，整句写成一个模板。
  文字一律在画的时候取，别把译好的字存进状态（换语言后不跟着变）：存原因（`files/view.rs` 的 `RemoteEmpty`）或原始数据。
  建的时候就定死的两处要自己跟：输入框占位字用 `ui::input(|| tr!("…"))`（盯着设置，语言变了重设）；菜单栏在 `settings::replace` 里重建（`set_menus`）。
  `settings::replace` 先换语言再换设置，盯着设置的回调里 `tr!` 已经是新语言。语言名（简体中文 / English）用它自己的文字写，不翻译。
  测试里语言是全局的、默认中文：断言中文文案的测试照旧；测英文用 `i18n::translate(Lang::En, …)`，不要去改全局语言（测试并行）。
  系统的选文件面板等跟系统语言走（`Info.plist` 的 `CFBundleLocalizations`），不跟应用里的设置。
  英文比中文长：定宽的列头、一行里带说明的勾选项都在英文下看过一遍（文件管理的权限列头用 Mode）。devhook 的 `language zh|en|system` 只改内存里的语言，看英文界面用。
- **内置字体**：JetBrainsMono Nerd Font（非 Mono 版，图标是正常大小；Mono 版把图标压成一格，用户嫌不好看）两个字重 `include_bytes` 进二进制并在启动时注册；不要换成系统回退。
  终端里它没有的字按 设置的字体 → JetBrains Mono → Apple Color Emoji → **Menlo** → 系统按语言给的列表 找（`terminal/view.rs` 的 `Fonts::new`）。
  Menlo 不能去掉：系统列表前面是苹方、冬青黑体，里面的符号是全角的，按格子放会叠到下一格——Claude Code 进度条 `▰▰▱▱` 里的 ▱ 落到冬青黑体，
  一个比一格宽 2/3，斜边交叉处亮一截（用户 2026-12-02 报过）。Menlo 是每台 Mac 都有的等宽字体，同 Ghostty「主字体没有的字先找等宽字体」；
  它没有中文和全角标点，中文照旧走苹方。测试 `fallback_symbols_fit_one_cell` 用真实的 CoreText（`gpui_apple::AppleTextSystem`）排字量格数。
- **图标**：`ui::icon` 画 Lucide SVG，不传颜色时用继承的文字颜色（currentColor）。gpui 自带 `svg()` 只认自身的
  text_color、不继承，别直接用。图标在 `assets.rs` 的 `icons!` 表里登记。
  位图（`img()`）是双线性采样、没有 mipmap，大图缩小会发毛：侧栏标志用按 2 倍屏缩好的 `assets/sidebar-logo.png`（60px 画 30pt）。
- **字不截断**（用户 2026-11-18：「不要截断不要截断」）：界面上的字一律写全，不用 `truncate()`、不出「…」。放不下就在自己那一格里折行，行 / 卡片跟着长高
  （写死的 `.h(px(N))` 改成 `.min_h`）；按钮式的东西（标签、分区按钮）不折行，按内容变宽，所在的那一排本身会换行；面包屑放不下换到下一行。
  短值不从中间拆：数字和单位之间是不断行空格（`format_bytes` / `format_file_size` 用 U+00A0，折行时不会拆成「3.3」「GB」），
  两格并排时短的那格（地址、用户名）`flex_shrink_0` + 不换行，长的那格去折；指标卡片的数值按整段（负载的三个数各一段）换行。
  实在太长又不重要的（远程进程的完整命令行，可能几千字）整段放得下才显示、放不下就不显示，悬停看全文；小地方（矩形树图的块）先量字宽再决定，
  见磁盘页那条。表格（文件列表、进程 / 端口 / 服务、磁盘列表）因此是 gpui 的 `list`（可变行高），不是 `uniform_list`：状态用 `kit::Rows`，
  每帧 `sync(行数)`（多了少了只动末尾，滚动位置不变）、换一整张表 `reset()`；看得见的行每帧都重画重量，内容变了不用另外通知。
  系统页的行数据在 `render` 里算一次放进 `Rc`（`Table`），各行从里面取——`list` 按行调渲染函数，别在里面重新过滤排序整张表。
  气泡（`kit::tooltip`）最宽 480pt，长的折行。可编辑的输入框（地址栏）不算：内容随光标滚动。
- **圆角**：gpui 的 `overflow_hidden` 只按矩形裁，不裁圆角。卡片里贴边的有底色子元素（对话框底部按钮条、设置左栏）
  要自己加对应的 `rounded_*`。
- **提示框**：一律用 `prompts::alert / confirm / password`（应用内模态框，排队显示，回车确认、Esc 取消，关掉后焦点还给
  弹出前的地方）。不要用系统 NSAlert / `cx.prompt`：原生弹窗按钮是英文、窄、中文长句被拦腰折行，与应用风格不一。
  键盘同系统对话框：弹出时焦点就在默认按钮（关闭 / 删除 / 确定…）上；Tab / ⇧Tab 在框里的按钮（和密码框、复选框、已保存密码）之间转，
  空格或回车按下选中的那个。回车 / 空格会按下的按钮画焦点框（`kit::ring`，不管框是键盘还是鼠标点开的都画——用户：「看不出来是不是关闭」；
  gpui 的 `focus_visible` 只在上一次输入是键盘时画，鼠标一动就没了），鼠标点了框里空白（焦点到框本身）时还是默认按钮带框。
  复选框只在 Tab 选中时画（`kit::focus_ring`），空格勾它。密码框焦点在输入框里，默认按钮不画框。测试在 `prompts.rs`（GPUI 测试窗口 + 模拟按键）。
- **对话框和焦点**（用户报过「确认框键盘关不掉」：焦点不在框里，回车落在框后面）：
  - 开着什么只记在 `Overlays`（`workspace/overlays.rs`）里：对话框、浮层（⌘K、顶栏面板、填充密码、右键菜单）各最多一个，再开一个浮层就换掉前一个。
    新加的加一个 `Dialog` / `Popup`，别再给 `Workspace` 加「它开着吗」的字段：以前每样一个字段，每处各判断一遍，⌘K 开着时按 ⌘⇧P 两个叠着开。
  - 对话框的外层用 gpui-base 的 `.focus_trap(id, &焦点句柄)`，不用 `track_focus`：Root 把 Tab 绑成切到窗口里下一个能停的地方，
    不圈住的话会切到框后面（侧栏搜索框、地址栏），框还开着、敲的字和回车却去了后面。新加对话框照这个做。
  - 浮层面板（⌘K、命令片段、目录收藏）和 ⌘F 搜索条不能套陷阱：鼠标按下带焦点句柄的元素时 GPUI 会把焦点给它，
    点一下面板空白处搜索框就失焦、上下键失灵。它们在自己的 `… > Input` 上下文里把 Tab / ⇧Tab 绑成上下选（搜索条是下一个 / 上一个），
    别绑 `NoAction`：那样 Tab 落进输入框，成了搜索词里的一个制表符（终端里绑 NoAction 是对的，Tab 要发给 shell）。
  - 对话框 / 提示框开着时（`Workspace::dialog_holds_focus`），工作区快捷键不动（`modal_open`：⌘W、⌘T、⌘N、⌘,、切标签、切视图、开面板），
    后台挪焦点的地方（`refocus`、`activate`、`session_gone`）也不动——要挪焦点一律走 `refocus`，别直接 `window.focus` 到终端。
    以前按两下 ⌘W（或按住连发）会排几个一样的确认框，回车关掉第一个、关标签时 `session_gone` 又把焦点从第二个框上抢走，之后键盘全落空。
  - 焦点所在的东西没了（关掉的标签的终端）：`on_focus_lost` 交给 `refocus`，焦点回当前内容区。
  - 文件管理自己的框（改权限、新建文件夹）和右键菜单只在文件管理页上画、只属于打开它们的会话：换会话、离开这一页（含从访达打开文件夹切到终端页）
    就收掉（`FileManager::close_popups`），确定时用打开时记下的会话和目录。以前切走后框看不见却还算开着，快捷键全不动，切到另一台的文件管理时又冒出来，改到那台上。
  - 改了快捷键、对话框、面板、关标签 / 退出的逻辑，跑一遍 `tests/ui/shortcuts.py`（用户：「快捷键在各种状态下要好好测」），新状态 / 新快捷键往里加一行。
- **连接流程**（`workspace/connect.rs`）：连上才出标签，慢于 300ms 才显示连接遮罩（Esc / 取消可中止）。
  **连接 = 开一个新标签**（GitHub issue #2；用户 2026-12-18：「只要是新的连接都要给我建一个新标签」）：⌘K、侧栏双击、侧栏右键「连接」每次都开一个新标签，
  服务器已经开着也一样（以前是切回开着的那个）；新的放在这台服务器已有的标签后面（`groups::insert_at`，连上那一刻算），第二个起名字带序号（「web 2」，`groups::numbered_tab_name`）。
  回到开着的标签靠标签栏（点、⌘1…9、⌘⇧[ / ⌘⇧]）。做过又删了的：⌘⇧T「复制标签」、侧栏「在新标签中打开」——连接本身就开新标签，用户看不懂多出来的这个入口
  （浏览器里 ⌘⇧T 还是「重新打开关掉的标签」），别再加。
  **每个标签一条 SSH 连接，不复用**（定了，别改成共用一条）：文件管理身份（su / sudo -i）、SFTP 缓存、终端用户探测都挂在整条连接上，共用的话一个标签 sudo -i 了
  另一个的文件管理也成了 root；一个标签刷屏、大传输会拖慢别的标签的回显，掉线、重连、关闭也互相牵连；OpenSSH 默认 MaxSessions 10。代价是每个标签都要握手，
  没存密码的、两步验证的每个标签问一次。
  所以标签有自己的 id（`Session.id`：`ssh:<n>` / `local:<n>`），`active`、标签排序、改名、右键菜单、探活、延迟都按标签 id；连接 id（`Session.connection_id`）只管连接本身的事：
  侧栏和 ⌘K 的绿点（`Tabs::has`）、编辑器的文件、交给本机程序打开的文件、填充密码、命令片段。侧栏右键「断开连接」关掉这个连接的所有标签（开着几个时一次确认，`disconnect_connection`）。
  文件按连接归属：编辑器里的、交给本机程序打开的文件记着打开它的那个会话，经它存、经它传回（那边 sudo -i 了就是 root）；会话没了（关了那个标签、掉线、原地重连）就接到
  同一个连接里另一个连着的标签上（`rehome_files`，最近看过的优先，`Tabs::recent`），一个连着的都没有就等哪个重连上（`session_connected` 只接会话没了的，不抢别的标签还连着的）。
  关标签时只有它是这个连接的最后一个标签才问没保存的文件、才丢掉这个连接的文件；「关闭其他标签」「断开连接」关掉的若是哪个连接的最后一个标签，同样先问要不要保存（`close_tabs`）。
  切换到已开会话是乐观切换，探活在后台，失效且用户仍停在该会话上时原地重连；用户主动断开不算失效。
  探活开一个通道，2 秒没开出来时看这 2 秒里服务器发没发过东西（`ssh::Heard`，TCP 外面包一层记最后收到字节的时刻）：发过就是忙（大文件传输时开通道的请求排在几 MB 数据后面），不断开；一声不出才算断了。
  测延迟（每 5 秒）同探活：开通道放在单独的任务里，等的人 5 秒超时走了、晚开出来的通道照样关掉；每个会话同时只量一次（`ssh.rs` 的 `RoundTrip`），
  上一次没回来时等它的结果、不另开通道（以前慢链路上每 5 秒漏一个不关的通道，很快用满服务器的 MaxSessions，之后 SFTP、exec 全部 open failed）。
  远端关闭 / 掉线时标签和屏幕留着（灰点），终端里提示按 Enter 原地重连（`TerminalView::reconnect`：新 shell 通道经
  `Input::Rebind` 接到同一个终端引擎，回滚历史不丢；
  同时把断线时正跑着的程序留下的模式复位——鼠标上报、Kitty 键盘协议、括号粘贴、备用屏、隐藏的光标、滚动区、没关的 OSC 8 超链接等，`engine.rs` 的 `reset_modes`，
  不然新 shell 把鼠标移动、方向键收成 `35;97;12M`、`1:1A` 这样的乱码，写的字全挂在那个链接上；「连接已断开」这类提示行也先关掉链接和鼠标上报：断开后滚轮照样翻回滚历史、拖动照样选字）；
  提示走 `Input::Notice`（排在之前的输出后面）：写之前先结束没结束的同步输出 hold，还停在备用屏上的（vim、less、htop、tmux）把备用屏上最后的画面
  （libghostty 的 VT formatter，带颜色）搬到主屏上原处再离开备用屏（`Engine::leave_alternate_screen`）——备用屏没有回滚历史，滚轮在那儿还是方向键，
  不搬的话断开后什么都翻不了。`reset_modes` 走同一处：还没发现断开就原地重连（探活失败、标签右键「重新连接」）也留着画面，先断开再重连的已经在主屏上、不再搬。
  重连时视口回到底部（断开后可能正翻在回滚历史里，按 Enter 重连不往通道里发字）。
  每个连接一个输出去处（`view.rs` 的 `Sink`，带编号），重连时旧的在发 `Rebind` 的同一步里作废：旧通道卡在写一大段粘贴上、重连好了才报错时，
  它的断开不算新连接的，晚到的输出也不画；侧栏双击、文件管理的「重新连接」也是原地重连。
  会话没了、标签还在时终端报 `TerminalEvent::SessionEnded(旧会话 id)`：远端关了 / 掉线，或原地重连换掉了还连着的旧会话（探活失败、标签右键「重新连接」，
  旧连接的结束晚到、会被当成换掉的连接丢掉，所以在 `rebind` 时就报）。终端变成 Closed 后自己的 `session_id()` 已经是 None，只能靠这个事件带出旧 id。
  工作区据此 `forget_session`（文件管理的身份记录、排着的传输、等着的上传，系统页的磁盘扫描），当前标签显示已断开（`show_disconnected`）；
  已有标签原地重连失败 / 拒绝主机密钥时同样显示已断开。`TerminalEvent::Closed` 只表示本机 shell 退出。
  断开已连着的会话先确认，已断开的标签直接关。新建连接先连接、连上再保存；没连上（失败、拒绝了主机密钥）时照刚才填的重新打开对话框（`ConnectionDialog::retry`），错误提示在它上面。
- **检查更新 / 更新并重启**（`update.rs` + `update/install.rs`）：有新版本时提示框（和设置 →「关于」的更新那一段）是「更新并重启」
  （用户 2026-11-30 选的，取代 11-21 的「只弹框给发布页」）。不自动下载，点了才下：进度框（`prompts::progress`，回车、空格不误取消，Esc / Tab 选中「取消」才取消，
  换包那一步起不能取消）里下载发布的 `SSHL-v<版本>-macos.zip`（地址必须正是本仓库这个版本的下载地址，curl 只走 https），
  解压前用 zipinfo 看条目（只能是 SSHL.app 下面的普通文件和目录：没有 `..`、绝对路径、符号链接），zipinfo 的文字骗得过（建档系统写成 FAT 的链接不显示权限位），所以解完再按文件系统看一遍（`only_files_and_dirs`）。之后核对：`codesign --verify --deep --strict -R`
  「Apple 证书链 + 包名 me.qfdk.sshl + 和正在运行的这个同一个 Team ID」，版本号正是要装的那个（防旧版本）。curl 下载的不带隔离属性、系统不会再查，这一步不能省。
  换包：新的先 ditto 到 SSHL.app 旁边（同一个卷），旧的改名让开、新的改名就位、删旧的，中途失败放回旧的；目录写不进去时走管理员授权框。
  换好后起一个 setsid 的小脚本等本进程退出（最多 30 秒）再 `open` 新版，然后 `cx.quit()`：提示框里已经说了开着的几个标签会关闭（不再问第二次）；设置 →「关于」里点的「更新并重启」开着标签时也先这样问一句（`update::install_asking`）。
  提示框是排队时生成的：点「更新并重启」时再数一次标签，比排队时多（框在主机密钥确认框后面等着的工夫开了会话）就用 `install_asking` 再问一句。
  自己更新不了（开发版 / ad-hoc 签名的包没有 Team ID、不在 .app 里、App Translocation）时按钮照旧是「前往下载」；更新失败说原因，可以去发布页。
  `install::self_updatable` 第一次要跑 codesign，在检查更新的线程上先问好。测试口开着时只记日志 `relaunch: …`、不真的打开新版。
  端到端测法：把发布包拷一份、换上 devhook 的二进制、用 Developer ID 重签（`scripts/sign.sh`），`SSHL_DEV_VERSION=0.7.9` 起它，测试口 `check-update` 后回车。
  deploy.sh 装的包带访达自定义图标（绕开系统渲染的光环），发布包没有：换包前把它带到新包上（`install::carry_custom_icon`：包里的 `Icon\r` 连资源分支一起拷，
  目录 FinderInfo 只置「有自定义图标」那一位），放在核对签名之后——带自定义图标的包过不了 `codesign --verify --strict`。
  查 GitHub Releases 的 latest（只有正式版），用系统的 `/usr/bin/curl` 在单独的线程上请求（15 秒超时，照用户的代理环境变量走；
  不为一次请求引入 HTTP / TLS 依赖）。自动：打开 SSHL 时查一次（用户：「不是每天检查一次，打开的时候检查不就好了」）——启动，
  和关窗口后再回来（点程序坞、⌘Tab，`Workspace::reopened`，进程常驻，这也是打开）；窗口出来两秒后在后台查，不在启动路径上；离上次自动检查不满一小时不再查（`due`）。
  开发构建和开着测试口时不自动查（自动化测试一遍遍起进程）。查到新版时窗口在前台就直接弹；打开后马上切走了就先记着，
  等窗口下次激活再弹（工作区的 `observe_window_activation` 里调 `update::show_pending`）：不在打开那一刻之外抢焦点——
  终端里正敲命令、输 sudo 密码时弹框会抢走焦点，回车按到「前往下载」上。
  「以后再说」/ Esc = 这个版本不再自动提醒（`settings.skipped_update`），手动检查照样显示，更新的版本照常提醒。
  手动：菜单栏「SSHL → 检查更新…」（测试口 `check-update`）或设置 →「关于」的按钮，马上显示有新版 / 已是最新 / 失败原因（curl 的报错原样给）。
  打开时的检查可以在设置 →「关于」关掉（`settings.auto_check_updates`，默认开）。
  只打开本仓库发布页的地址（`RELEASES_PAGE`），接口返回别的一律不开。按版本号比较：覆盖发版（同一个版本号重发）不会提醒。
  开发版用 `SSHL_DEV_VERSION=0.7.0` 假装是旧版本，看「有新版本」的框；看打开时自动检查那条路要用 `--release --features devhook` 构建、不设测试口套接字。
- **设置对话框固定高度**（`SETTINGS_BODY_HEIGHT`，标题栏下 600pt，按最高的「终端」页放得下定；窗口矮时按窗口收，放不下的页在右边滚动）：
  每一页一样高，切页不再忽高忽低（用户：「关于」页「高度太低」「窗口被压扁了」）。各页最外层撑满（`flex_grow` + 不压缩），底下的保存栏 `mt_auto` 贴底。
- **设置 →「关于」**（`settings_dialog.rs` 的 `about_panel`；菜单栏「关于 SSHL」、测试口 `about` 直接打开这一页）：照 Claude Design 画布上用户选的「改法 C」
  （https://claude.ai/artifact/9CBFqyG6KXueSsMJ4rpCfE ，「更安静」：整页只用「浅底块」一种样式，所有东西靠同一条左边线）。从上到下：
  64pt 应用图标（`ABOUT_ICON`，128 像素那张；深色用带 18% 白描边的 `ABOUT_ICON_DARK`，生成命令在 `assets.rs`）、名字、「用 Rust 写的 SSH 客户端…」（不写「原生」）；
  三段状态直接并排、不套外框（同系统页指标段的同色浅底 `SEGMENT_TINT` / `RING_TRACK`，但只有两行：「版本 0.7.5」一行、能点的小字一行，圆形图标位 24pt）：
  版本（蓝，复制版本信息 → `SSHL 0.7.5 · macOS … · aarch64`）、更新（还没检查 / 检查中灰、已是最新绿、有新版橙「前往下载」、失败红「重试」悬停看原因；
  在这一页检查结果写在这里不弹框，`update::Report::Inline`）、数据目录（紫，`~/.sshl`，在访达中打开）。有动作的整段能点、悬停加深（`SEGMENT_HOVER`），小字前带图标。
  颜色取色相最远的蓝 / 绿 / 紫（以前蓝绿青，绿青分不清）。
  下面「打开 SSHL 时检查更新」的开关（点了就写盘，`settings::update` 只写这一项）；「用到的开源项目」三列两行浅灰底格子、不要边框（GPUI、libghostty-vt、russh、
  JetBrains Mono、Lucide、Simple Icons，名字 + 一句用途，点了开主页）；「特别感谢 Voilà Pro」左对齐成一节，横幅（voila-banner.png，500×120 画成 250×60pt）
  在标题下面，不写介绍文字；最底下一条分隔线，链接（源代码、更新日志、反馈问题、许可证）和版权并成一行，版权靠右。两个分节标题加粗。
  上下相邻的每两块之间一样宽，最小 12pt，固定高度多出来的空间平分；窗口高度不动，放不下就收内部间距。
  否掉过的（别再做）：居中大标题（「上面空太多」）、套卡片的横幅加大段介绍（「很难看」）、叫「赞助」、组间不留白（「挤」）、照搬 termlet（「有点抄」）、
  学 macOS 系统设置（「不是 Swift 原生」）、凭空画的网页风格新方案、居中的「特别感谢」（和左边线对不齐，「不大靠谱」）、卡片做大（「过于大了」）。
  改版流程：先在 Claude Design 上照应用现在的样子画、看好了再写进代码（SSHL 设计系统 https://claude.ai/artifact/TFxPfyVdwbJkjNwTD7Eb55 ，tokens 取自 theme.rs，改了代码同步改它）。
- **主机密钥**（`crates/core/src/known_hosts.rs`）：信任记在 `~/.sshl/known_hosts`；`~/.ssh/known_hosts` 只读不写，那里认过的直接信任。
  没记录 / 密钥变了由界面弹确认框（`HostKeyCheck` 的 prompt），确认才写入；拒绝报 `AppError::HostKeyDeclined`，界面不再弹「连接失败」。
  预热池没人可问（prompt 为 None），没确认过的主机不预热。测试用 `HostKeyCheck::trust_any_for_tests()`，不碰开发机的记录。
  记录自己逐行读（不用 russh-keys 的 `check_known_hosts_path`）：这台主机有记录、但没有这次这把密钥，不管类型一不一样都算「变了」——
  只比同类型的话，中间人换一种密钥类型，警告就降成普通的「第一次连接」。配套地，握手时把记录里有的密钥类型排在前面
  （`ssh::host_key_algorithms`，同 OpenSSH），记录里只有 ecdsa / rsa 的老主机不会因为默认先要 ed25519 而误报。
  主机名不分大小写（同 OpenSSH：先转小写再查、再记，哈希的也是小写名）：连接里写 `Server.Example.com` 也对得上 ssh 记的 `server.example.com`。
  主机栏照 OpenSSH 的写法配（`names_host`）：逗号分开的几个模式、`*` / `?` 通配、`!` 排除（配上了这一行就不管这台主机）、
  非 22 端口按 `[主机]:端口` 整串配（`[*.lab]:2222`）、`|1|…` 哈希。通配配上的行同样算这台主机的记录：密钥对不上就是「变了」，
  握手时的类型排序也算它们（以前只认写死的名字，`*.example.com` 记着的主机被中间人换了密钥只弹「第一次连接」）。
  `@revoked`：出示的密钥配上了这台主机的吊销行（哪份记录里都算，另一份里认过也不行）就直接不连，不问、不记，预热一样；
  报 `AppError::HostKeyRevoked`（说明是哪份记录），界面当连接失败显示原因。吊销行不算这台主机的记录（`@revoked *` 不会让所有主机都成「变了」）。
  `@cert-authority` 行和不认识的标记整行不算（同 OpenSSH 拿普通密钥核对时）：SSHL 不认主机证书，CA 管着的一片主机出示普通密钥时
  照第一次连接问，不当成「变了」（不然每台第一次连都弹中间人警告）。SSHL 自己只往 `~/.sshl/known_hosts` 追加写死名字的普通行，用户手写的行原样留着。
- **认证方式**（`config_store::AuthKind`，库里 `connections.auth` 列；空 = 旧数据，按有没有私钥推断）：界面上只分密码 / 私钥，
  私钥里再选「自动」（`AuthKind::Auto`，免密）或「指定文件」（`Key`，默认 `~/.ssh/id_rsa`，路径可写 `~/`）。
  自动（`auto_auth.rs`）依次试 none、SSH Agent、私钥文件，私钥和 Agent 按 `ssh -G` 解析的 `~/.ssh/config`
  （IdentityFile / IdentityAgent / IdentitiesOnly），解析不了退到 OpenSSH 的默认私钥；失败时说明试了哪些、哪把设了密码。
  密码方式没存密码时，连接前先弹框问（只用这一次）。预热池按 `user@host:port` 复用，不区分认证方式。
- **新建 / 编辑连接里的分组**（`connection_dialog.rs` 的 `group_field`，逻辑在 `groups::group_choices` / `resolve_group`）：可以敲字的下拉。
  聚焦 / 点进去列出已有分组（顺序同侧栏，空分组也在），敲字按包含过滤，↑↓ 选、↵ 选中（没选中某行时 ↵ 照旧提交表单）、Esc 先收下拉再关对话框；
  敲的名字还没有就多一行「新建分组」，保存连接时分组自然建出来；只差大小写的归到已有分组。按在下拉上要 `prevent_default`，
  否则对话框拿走焦点、输入框一失焦下拉就收了，点击落空。
- **连接图标是服务器的系统**（用户 2026-11-21：「登录之后可以自动改图标，比如 Ubuntu 或者 Debian」）：每次连上（含原地重连，`Workspace::detect_os`）
  在后台开一个 exec 通道跑 `server_info::OS_COMMAND`（`uname -s` + os-release），`parse_os` 记成小写的 `内核` 或 `内核/发行版`
  （`linux/ubuntu`、`linux`、`darwin`、`freebsd/freebsd`；值是服务器给的，只收 os-release ID 允许的字符、32 字以内，输出里没有 `@@` 标记的不认），
  存进 `connections.os`，和记着的一样不写库；没认出来就留着原来的。存原始值、画的时候再查标志（`brands::of_os`）：认得的发行版画它的，
  认不出的 Linux（Oracle Linux、Amazon Linux：Simple Icons 里没有）画企鹅，不借 ID_LIKE（Oracle Linux 的是 fedora）；macOS 画苹果；
  NetBSD（标志是一行字，小了看不清）、还没认过的画服务器图标。改了主机或端口就清空（`config_store::upsert_connection_in`），下次连上再认。
  侧栏、⌘K、设置的分组树共用 `sidebar::connection_icon`（侧栏、⌘K 20pt——用户嫌 16pt「小了一点」，分组树 14pt；放在同样大的格子里，后面的字对齐）。
  怎么画由 `brands::os_logo` 定。浅色外观：官方标志是多色或带底形的（Ubuntu、Tux、CentOS、树莓派、AlmaLinux）画官方彩色版——Simple Icons 只有单色路径，
  Ubuntu 只剩三个小人、涂成橙色像一圈虚线（用户：「不像官方图标」）。彩色版在 `assets/icons/brands/color/`（`color_logos!` 表），用 `img()` 画：
  gpui 按 SVG 自己写的宽高的 2 倍栅格化，所以 SVG 的宽高写成 20（`COLOR_LOGO_SIZE`，有测试），2 倍屏上一像素对一像素。
  其余是单色路径涂品牌色，在这一处的几种底色（平常 / 选中 / 悬停）上对比都 ≥ 2:1 才用，否则这一处整个用正文色
  （`brands::color_on`，同一处的标志不随选中变色）。
  深色外观（夜间）下一律纯色（`Logo::Plain`，用户：「纯色模式，给夜间模式用」）：单色路径用 `kit::glyph` 画，跟着所在位置的文字颜色，
  同旁边的服务器图标（连着的是正文色，没连的淡一些）。用户确认过「没连是灰色、连上之后是白色」是对的，别改成一律白色。彩色版在深色底上不好看（Tux 的黑身子融进底色），白色的单色图形就是各家给深色底用的那一版。
  设置 →「外观」的「连接图标」（`settings.connection_icons`）选「通用图标」时一律服务器图标（用户：「有些人不想显示图标」），系统照样在后台认。
  新加一个发行版：从 Simple Icons 同一版本拿 SVG 放进 `assets/icons/brands/`、`brands!` 表登记，`brands::distro` 按 os-release 的 ID 加一行；
  官方标志是多色的，另找许可宽松的彩色版（gilbarbara/logos 是 CC0、devicon 是 MIT）放进 `color/`、`color_logos!` 登记，宽高改成 20，LICENSE 记来源。
- **快捷键可改**（设置 →「快捷键」页，`keymap.rs`，`settings.key_bindings` 只存改过的：命令 id → 快捷键列表，空列表 = 不要快捷键）：
  能改的登记在 `keymap::COMMANDS`（新建连接、本机终端、⌘K、关标签、切标签、⌘1…9、终端 / 文件管理 / 编辑器 / 系统、面板、侧栏、设置、终端的拷贝粘贴查找字号、
  文件管理的全选 / 隐藏文件 / 收藏、编辑器的保存 / 查找 / 查找并替换 / 上下一个 / 格式化、退出 / 隐藏 / 最小化 / 全屏），默认值就是原来写死的那些；面板里的上下 / 回车 / Esc 这类导航键写死在各模块的 `key_bindings`，不开放。
  全屏（用户 2026-11-25 要的，同系统）默认 ⌃⌘F 和 🌐F（`fn-f`），也在菜单栏「窗口」里。系统自己往窗口菜单里加的「Enter Full Screen」关掉了
  （`fullscreen::no_system_menu_item`，登记在内存里、不写偏好设置）：GPUI 只在菜单名正好是 Window 时登记系统的窗口菜单，英文界面里本来会有两个全屏项。菜单栏上的快捷键取命令的第一个键，而 gpui 写菜单时不带 fn：
  `fn-` + 普通键排第一的话菜单登记成光秃秃的那个字母，所以 ⌃⌘F 排第一（有测试盯着所有命令）。录快捷键不收 fn + 字母（要 ⌘ / ⌃ / ⌥），🌐F 只是默认值。
  新加快捷键：能改的进 `COMMANDS`（带 id、分组、默认键、上下文），别再在模块里写死 ⌘ 组合。
  整张键位表由 `keymap::apply` 一次建好：gpui-base `init` 时绑的那些（启动时存一份）→ 能改的 → 写死的（同一层后绑的优先），设置的快捷键变了
  （`settings::replace` 里比较）或系统换了键盘布局（`on_keyboard_layout_change`）就清空重建，并重建菜单栏（菜单上的快捷键是建菜单时定的）。
  系统的这个通知（`NSTextInputContextKeyboardSelectionDidChangeNotification`）不只在换布局时发：切输入法、应用切到前台 / 后台都发；
  点开菜单栏的菜单时，系统还把键盘布局从输入法用的那个临时换成系统的英文布局（鼠须管的 ABC → U.S.），菜单关了再换回来，各发一次。
  所以只在「按新布局算出来的快捷键和生效的不一样、菜单栏上又没有菜单开着」时才重建（`keymap::follow_layout`，菜单开没开看
  `[[NSApp mainMenu] highlightedItem]`，`main.rs` 的 `menu_bar_open`）。以前每次通知都重建：`setMainMenu:` 把正开着的菜单关掉，
  中文输入法下点菜单栏「闪一下就没有了」（V2EX 用户 2026-12-20 报；实测菜单只开了 2ms）。两个条件都要：系统的英文布局是法语、德语这类
  （换过去快捷键算出来不一样）时，只比快捷键的话菜单照样被关（临时启用法语布局实测过）。
  真机测法（要把测试实例切到前台几秒，快捷键矩阵是后台跑的、测不到）：当前输入法选中文的，按 pid 把开发版设成前台，经辅助功能接口对菜单栏的项做 AXPress
  （或真的点一下），听应用的 AXMenuOpened / AXMenuClosed 通知，看菜单开了多久；修好的一直开着，到自己发 Esc 才关。
  别为了测别的布局去调系统的 `TISEnableInputSource` / `TISDisableInputSource`：实测停用临时启用的布局之后，第三方输入法（鼠须管）从输入源里整个没了
  （偏好设置里还记着已启用、已选中，`TISRegisterInputSource` 指着它的 .app 重新登记一次才回来）。
  键盘布局：默认快捷键按当前布局换算（gpui 的 key equivalents，同 macOS 原生应用：法语 AZERTY 上 ⌘1 是 ⌘&，不用再按 ⇧）；
  用户录的存的是按下时 gpui 报出来的键，原样绑定、不再换算。录的时候用 `cx.intercept_keystrokes` 抢在快捷键之前截住（⌘Q / ⌘W 也录得进来）：
  要带 ⌘ / ⌃ / ⌥（F 键可以单按），Esc 取消（不关对话框），⌫ 去掉；撞了别的命令（终端和文件管理是并排的两页，同一个键各用各的，别的都算撞）先问，
  改用的话撞上的每条命令都只去掉这一个键（⌘A 同时是终端和文件管理的「全选」，`keymap::conflicts` / `take_over`）；单条的「恢复默认」默认键已经改给了别的命令时同样先问（`keymap::reset`）。和其他设置页一样先预览、点保存才写盘。按钮气泡（`keymap::with_shortcut`）、⌘ 角标（`keymap::hint`）、空页面提示都读实际绑定，
  别在文案里写死 ⌘T / ⌘B 这类。
- **终端里的 Tab**：gpui-base 的 Root 把 tab / shift-tab 绑成切换焦点，终端上下文里用 `NoAction` 压掉（`terminal::view::key_bindings`），
  否则补全键会把焦点跳到搜索框。
- **IPC 已不存在**：界面直接调 `sshl_core`。后端跑在独立 tokio 运行时（`backend.rs`），界面用 `backend::spawn` 在 GPUI 执行器里
  await 结果；后端事件（传输进度、连接列表变化）经 `sshl_core::events::Events` 回调转回界面线程。
- **预热池**归后端所有（`sshl_core::warm::run`），界面不发预热调用。
- **加密算法**（`ssh.rs` 的 `CIPHERS`）：AES-256-GCM 排第一（russh 默认 ChaCha20-Poly1305 第一），靠 `.cargo/config.toml`
  给 aarch64 打开的 aes / polyval（PMULL）/ chacha20（NEON）硬件实现：RustCrypto 默认只用纯软件，AES-GCM 只有 130 MB/s。
  本机 1 GiB 实测（release，连同 vendor 里 russh / russh-cryptovec 的两个性能补丁）：读通道 292 → 1075 MB/s、SFTP 下载 ~270 → 895、上传 260 → 840，
  CPU 少一半以上；ChaCha20-Poly1305 卡在 ~290 MB/s（poly1305 没有硬件实现）。服务器不支持 GCM 时照旧往后挑。
  设了 RUSTFLAGS 环境变量会整个盖掉 config 里的 rustflags，AES-GCM 悄悄退回软件实现（测试 `crypto_uses_the_cpu_instructions` 会失败）：要临时加编译参数时把那三个 cfg 一起带上。
  OpenSSH 每 1 GiB（ChaCha20）/ 64 GiB（GCM）换一次密钥：russh 0.45 原来在换密钥时断开连接（vendor 补丁修了，
  测试 `a_rekey_started_by_openssh_keeps_the_connection` 用本机自带的 /usr/sbin/sshd，不用容器）。
- **SFTP 超时**：没有单请求超时；`sftp_stall.rs` 包住通道，整整 `SFTP_STALL`（60s）一个字节都没收到才让所有等待中的请求失败，
  `sftp_for` 再以同一身份重开。下载写 `.<name>.<rand>.sshl-part`，成功后改名，失败不留半截、不覆盖原文件。
  上传同理：先写远端同目录的 `.<name>.<rand>.sshl-part`，传完删旧文件再改名（SFTP rename 不覆盖），沿用原文件权限位；
  目标是符号链接、不归自己所有、或建不了临时文件时照旧直接写目标（换名会改属主 / 把链接换成文件）。
  覆盖时临时文件建出来就带原文件的权限位（0600 的文件传的途中别人也读不到），传完在打开的句柄上补齐（fsetstat，不按路径改：
  以 root 传时别的用户能把临时文件换成符号链接）。目录列表里带 `/` 的名字一律不认（`sftp::plain_name`）：名字是服务器给的，
  `../../x`、绝对路径拼到本地路径上会写到下载目录外面。
  文件夹上传 / 下载只传目录和普通文件：指向文件的链接传它指向的内容；指向目录的链接（可能绕回上层）、坏链接、命名管道、套接字、设备跳过
  （以前当文件传：报 EISDIR 整个失败，打开管道一直卡住）。单个文件的上传 / 下载（含 sudo 上传、拖到终端、打开远程文件和传回）也先看类型
  （`local_regular_file_len` / `download_file_to`，远程按 stat 给的类型），不是普通文件直接报错、不去打开：停止开关打断不了卡在打开命名管道上的等待，整个队列会卡死。
  文件管理的传输走一个队列（`files/view/transfer.rs` 的 `enqueue`）：一次传一个（多选的一批文件下载算一个、并着下，见「下载很多小文件」），后加的排在后面；进度显示速度、剩余时间、还有几个，
  底栏和终端右下角的进度卡片都有停止（清空队列 + 停下正在传的）。目标已有同名的先问覆盖还是跳过（文件夹是合并），
  还有排队的时可勾「后面再遇到同名的也这样处理」（`prompts::confirm_with_check`），只管框弹出来时已经排着的（任务按加进队列的先后编号，`remember_conflict`），之后加进来的照样问。
  会话没了（关标签、断开、标签的「重新连接」，`forget_session`）：它排着的传输不传了，正在传的停下；叫停之后传输报的错一律算「已停止」，不弹「传输失败」。
  传输可停止：`sftp::cancellable(flag, fut)` 用任务局部变量传停止开关，读写循环每块检查，停止走出错路径（`AppError::Cancelled`），临时文件照样清掉。
  停止开关只在发起传输的那个任务里看得到：传输里的并发都用 join_all / buffered 放在同一个任务里，别 `tokio::spawn` 出去。
  出错、停止时在途的请求等它们回来、各自关了句柄再返回（`transfer_with_budget`、`scan_remote`），别把在途的丢掉：russh-sftp 等到 CLOSE 的回复
  才给已开句柄的计数减一，丢掉的要么服务器上没关、要么这边的计数没减，同时传 256 个时停几次就漏满服务器的上限，之后这条连接什么都打不开
  （测试 `stopping_a_batch_again_and_again_leaves_no_file_open`，用真的 sftp-server、句柄上限压到几十个）。
- **下载很多小文件**（用户 2026-12-20：「下载一些多数小文件的时候，感觉有些慢」；`crates/core/src/sftp.rs`）：耗时几乎全是等往返，不是带宽，
  所以四处都是在省往返、多并发，别改回一问一答：
  （1）一个小文件两个往返：打开，再一轮把各块的 READ 和「末尾再读一次」同时发出去（`first_flight`）。读没读完只认服务器答的 EOF——
  不信列目录时的大小，也不把读到的比要的少当成到头（文件会变，有的服务器一次给不满）；回复按偏移接，接不上就从读到的地方照旧一块块读。
  没通告读长度的服务器按 32KB 一块要（协议只说服务器应该读得了这么多；OpenSSH 8.5 以前不通告、一次最多给 64KB：CentOS 7、Ubuntu 20.04，
  CentOS 7 的 OpenSSH 7.4 上实测过，见 `tests/fixtures-centos7.Dockerfile`）。读进内存再落盘（`write_local`：
  同时落盘的最多 8 个，macOS 给图形应用 256 个文件描述符）。关文件的请求先发出去、回复交给后台（`close_in_background`）：CLOSE 排在下一个 OPEN 前面，
  服务器上同时开着的句柄不超过同时在传的个数。
  （2）同时传几个跟着服务器走（`download_concurrency`）：通告了句柄上限的（OpenSSH 8.5 起的 limits 扩展，一般 1019）用它的一半、最多 256，没通告的 64。
  用一半是因为 russh-sftp 等到 CLOSE 的回复才给已开句柄的计数减一。上传还是 32 路（`DIR_FILE_CONCURRENCY`）。
  （3）列一个目录两个往返（`read_dir_ahead`：READDIR 几个一起发、没列完就翻倍，关目录的回复不等；原来四个，大目录每 100 项再多一个）。
  只用在下载的遍历上，文件管理自己的列表没动。遍历时也看停止开关（以前要等整棵树列完才停）。
  （4）文件管理里多选的文件合成一批并着下（`transfer.rs` 的 `next_jobs` / `run_downloads` → `sftp::file_download_files`）：队列里连着的「下载一个文件」、
  同一个会话、落在同一个本地目录的算一批；目标重名的（不分大小写，`README` / `readme` 在 Mac 上是同一个文件）留给下一批。同名的先一个个问完才开始下，
  传完只刷新一次；哪个文件下不了（没权限、没了、不是普通文件、本地写不进去）别的照下，末了一个框列出来，点了停止、连接没了才整批结束。
  一批里先 STAT 看类型再打开（命名管道一打开整条 SFTP 会话就卡住），所以是三个往返。单独下一个文件还走原来那条路（带文件名的进度）。
  多选上传还是一个一个传（用户只说了下载）。
  实测（release，本机 sshd 前面加一段只加延迟的转发，往返 50ms）：3000 个小文件、300 个目录的文件夹 19.7s → 2.7s，多选 100 个文件 22.7s → 0.19s；
  往返 200ms 时 69s → 7.6s、83s → 0.64s；没有延迟时文件夹 1.3s → 1.2s（卡在 CPU 上，这段没变）。
  真机（局域网里的 Linux，往返不到 1ms）在文件管理里多选两万个 1KB 的文件，2 秒下完。
  基准：`SSHL_SFTP_BENCH=1 cargo test -p sshl-core --release --lib bench_small_files -- --ignored --nocapture`（`SSHL_BENCH_RTT=50` 只跑一档）。
  这些要靠 vendor 里打了补丁的 russh-sftp（句柄按字节来回、能并着发的定位读，见 vendor/README.md）。
- **文件列表排序**（用户 2026-12-16：点上面的列名按名称、按时间排，正着反着都要）：两栏的列名（名称、大小、修改日期、所有者、权限）都能点，
  点了按这一列排、再点同一列反过来，正在排的那一列蓝字 + 箭头（`pane.rs` 的 `column_header`，同系统页的表头）。换一列时大小、修改日期从大、从新排起（同访达），
  别的从小到大（`FileSort::clicked`）。两栏各记一份在设置里（`localFileSort` / `remoteFileSort`），换目录、换服务器、重开都照这样排；点了就地重排、回到顶部，不重新列目录。
  先后在 `files/model.rs` 的 `compare`：文件夹总在文件前面，不管按哪一列、正着反着（用户同日：「习惯文件夹在上面」；先做过按时间排时文件夹和文件混排，
  同访达、`ls -lt`，被否），两组各自按这一列排。这一列没有值的（服务器没给修改时间、所有者、权限）不管正反都在自己那一组的最后；
  文件夹没有大小，按大小排时文件夹按名称；值一样的按名称。
- **文件管理两栏的左右不换**：左本地、右远程，不做调换的设置（V2EX 上有人问能不能设成左远程、右本地，用户 2026-12-20：
  「左右不想让它调换」「习惯的话都是左侧是本地，右侧是远程，FileZilla 也是这样」）。
- **文件管理里改名**（`files/view/rename.rs`，规则在 `files/rename.rs`）：右键「重命名」或选中一项按 ↵（同 Finder，`files-rename`），
  名字原地换成输入框，文件只选中扩展名前面那段；↵ 确认、Esc 取消、失焦也算确认；空的 / 没改的不动，带 `/`、是 `.` `..` 的不收。
  远程走 SFTP rename（文件管理当前身份），本地 `local_fs::file_rename_local`；目标已有东西一律不覆盖、报「已被占用」
  （本地的 rename(2) 会悄悄覆盖，所以先比 inode：只改大小写在不分大小写的磁盘上是同一个文件，照改）。改名的是目录时收藏跟着挪
  （`config_store::move_bookmarks`，本地栏用本机标签那份 `LOCAL_SCOPE`）。
  ↵ 改名只绑在文件列表（`FILE_LIST_CONTEXT`）上，改名框里的 ↵ / Esc 也自己绑（`FileRename > Input`）：gpui-base 的单行输入框
  处理完回车还 `cx.propagate()`，绑在整个文件管理上的话，地址栏、对话框、改名框里按回车会顺带把选中的那项再改一次名。
- **文件管理里打开文件**（`files/view/open.rs`，规则在 `files/open.rs`）：双击文件或右键「打开」。本地的交给默认程序（同 Finder）。
  远程的、能进 SSHL 编辑器的（`edits_in_sshl`：不是图片 / PDF / 音视频、不是压缩包 / 安装包 / 库这些一看扩展名就不是文本的、不超过 10MB）右键第一项叫「编辑」（同双击，进 SSHL 的编辑器），
  后面是「用默认程序打开」；别的还叫「打开」（用户 2026-12-12：右键要能用自带的编辑器，原来都叫「打开」看不出是哪个）。
  远程的文本文件进 SSHL 自己的编辑器（下一条）；图片、PDF、音视频、超过 10MB 的、不是 UTF-8 文本的，和右键「用默认程序打开」走这里的老路：先下载到 `~/Library/Caches/SSHL/open/<随机>/<原名>`（目录 0700，这次运行第一次打开时清掉上次留下的），再交给本机打开：
  文本（开头 8KB 没有零字节，含没扩展名的配置、日志）一律 `open -t` 进默认文本编辑器——`.command` 这类也只当文字打开，不会被执行；
  二进制只放行图片、PDF、音视频（`open` 给预览 / QuickTime），别的（`.jar`、`.pkg`、`.dmg`…交给默认程序会被执行、安装、挂载）拒绝打开。
  超过 50MB 先问。打开后每秒看一眼副本的修改时间，连着两轮一样（编辑器写完了）就传回原路径（`upload_with_sudo`：文件管理当前身份，
  没权限时问要不要 sudo）。传回前比服务器上的大小 + 修改时间（`sftp::file_remote_stamp`），和打开 / 上次传回时不一样就先问覆盖还是不传。
  传失败、取消、不传都算处理过这一版（不每秒重试、重复弹框，`OpenedFile::handled`），下次保存再传；但不算和服务器一致（`synced` 只在传回成功时更新）：
  再打开这个文件时副本上有没传回去的改动，就打开手上这份，不重新下载冲掉它；副本被清理工具删掉了就重新下载。打开的文件按连接记（不是按会话）：会话没了（掉线、正在重连）时保存的改动先不传、不弹框，
  也不算处理过这一版；原地重连上了、或同一个连接另一个标签还连着（`session_connected`，不在看这个标签也一样）接到那个会话上马上传回；这个连接的最后一个标签关了才丢掉（`forget_connection`）。
  传回途中会话没了就安静地放弃这一次，不弹假的「被改过了」。测试口开着时只记日志 `open file: …`、不启动别的程序。
- **内置编辑器**（`editor/`；用户 2026-12-11：「是不是可以加一个编辑器的功能」，在 Claude Design 画布 https://claude.ai/artifact/4knmCQtjAU8vnWEKX1mccv
  上选的方案 A：单独一页、编辑区跟终端配色）：文件管理里双击服务器上的文本文件（`files::open::edits_in_sshl`：不是图片 / PDF / 音视频、不超过
  `editor::MAX_BYTES` 10MB）就开进编辑器页：这个连接已经开着就切过去，没开的 `FileManager::load_for_editor` 经 SFTP 读下来（读之前先记服务器上的大小 + 修改时间），
  `editor::text::decode` 认得出是 UTF-8 文本（带不带 BOM 都行，行尾 LF / CRLF 记着、存的时候照原样写回去）才进编辑器，不是的（GBK、二进制）照旧交给本机程序。
  顶栏分段控件只在这个连接开着文件时多一个「编辑器」（⌘E，`workspace::main_tabs_for(local, editing)`，顺序 终端 / 文件管理 / 编辑器 / 系统；本机标签没有）。
  编辑器页（`editor::EditorPage`，一个窗口一个，文件按连接分）同终端页贴满内容区：上面一行是这个连接开着的文件标签（改过没保存的带个点，悬停变 ×）、
  保存用的身份（徽标，`FileManager::file_user`，跟着终端 su / sudo -i 变）、路径、「保存」按钮；下面是 gpui-base 的 `EditorState`（行号、撤销、输入法组字），
  底色、正文、选区、光标、行号、语法色从终端配色算（`editor/palette.rs`：Carbonfox 的前景是亮黄，正文退到 16 色里的白；语法色对底色不到 3:1 的往亮 / 暗挪，色相不变，逐套配色有测试），
  字体字号同终端，也同终端不连字（`terminal::without_ligatures`：JetBrains Mono 会把 `->`、`==`、`=>` 连成箭头、长等号）。折叠那一栏开着只当行号和正文之间的空隙（高亮器不给折叠范围；不开的话 gpui-base 只隔 6px，行号贴着字）。
  语法高亮是自己写的按行扫描（`editor/syntax.rs`；`highlight.rs` 接到 gpui-base：记着每行开头的状态，改了哪行它后面的作废，画到哪儿扫到哪儿），
  按文件名、扩展名、所在目录（nginx / openresty 目录下的，含没扩展名的站点配置；/etc/systemd、/etc/ssh 下的算 INI）、第一行的 `#!` 认：
  nginx、shell、YAML、JSON、INI / systemd、TOML、Dockerfile、Python、JavaScript、PHP、SQL、XML、Markdown、Lua，认不出的不高亮。
  宁可少着色也别着错色：拿不准的不着色；heredoc、多行字符串、块注释这些跨行的记在行状态里。片段的约定（排好、不重叠、落在字符边界上）有随机行的测试盯着。
  **保存**（⌘S / 按钮）：先比服务器上的大小 + 修改时间（`remote_stamp`），打开之后被别人改过就问要不要覆盖（文件没了问要不要照样存）；按读进来时的行尾、BOM 编码，
  `FileManager::save_text` 以文件管理当前身份传回（同上传：临时文件再换上、沿用权限位；符号链接、别人的文件原地写），没写入权限时问「用 sudo 保存」：
  `sftp::file_save_sudo` 以登录用户传进 0700 暂存区，再以 root `cat` 进原来那个文件，所有者和权限不变（不像 `file_upload_sudo` 换成一个新文件）。保存不进文件管理的状态栏（`quiet`）。
  **断开**：开着的文件和改动都留着，「保存」变成「重连后保存」；按过的话原地重连上了、或接到了同一个连接另一个连着的标签上（`session_connected`，不在看这个标签也一样）自动存，不换正在看的文件、不挪焦点，
  存不上弹框说是哪个文件。关文件、关标签（⌘W）、⌘Q 遇到没保存的先问：连着时三选一「保存 / 不保存 / 取消」（`prompts::choose`，⌘D = 不保存，同系统），
  断开了只能丢掉或者不关；「更新并重启」直接拒绝，说先保存。
  **查找替换**（⌘F / ⌥⌘F / ⌘G / ⌘⇧G，都在 `keymap::COMMANDS`）：自己的查找条浮在右上角（回车、⇧↵、⌘↵、Esc、Tab 绑在 `EditorFind` / `EditorReplace > Input`），
  找用 gpui-base 的查找会话、找完马上关掉它（开着的话它拿选区色把匹配再画一遍，改字后还从屏幕顶重新算当前那个），匹配用装饰画成终端查找的淡黄 / 橙底
  （最多 `MAX_HIGHLIGHTS` 个，围着当前那个）。改了字 150ms 后重新找（`RESEARCH_DELAY`）；这之间上下找、替换、关查找条先把它找完（`settle`），
  自己替换引起的改字不重新定位（`find.searched`，不然替换完当前那个跳回屏幕上第一个）。Esc 关查找条、选中找到的那个、焦点回编辑区；
  ⌥⌘F 只在选着字（拿来当查找词）或焦点已在查找框里时进「替换为」，不然先进查找框（都同 VS Code）。
  按在这一页拿不了焦点的地方（标签行空白、路径、按钮）焦点给编辑区：页面根上接 mouse down（不用 `on_focus`：窗口不在前台时 GPUI 不发焦点事件），
  按在编辑区里的它自己拿焦点、不动光标；查找条 `occlude` 挡着后面，按它的空白处焦点留在查找框里。
  **格式化文档**（右键菜单、⇧⌘F，`keymap::COMMANDS` 的 `editor-format`，能改；用户 2026-12-12 要的，默认键是用户习惯的 ⌘⇧F——gpui-base 的编辑区也把它绑成自己的替换面板，
  那个面板关着（`searchable(false)`）时让给这里）：`editor/format.rs` 按扩展名、再按高亮认的语言定种类（`format::kind`）：JSON（先把压成一行的 `{` `[` 拆开，dprint 保留单行对象）、
  JavaScript / TypeScript / JSX（引号、分号跟着文件原来多的那种）、YAML、TOML、Markdown（代码块不动、段落不重新折行）、CSS / SCSS / Sass / Less、HTML / Vue / Svelte（里面的 script / style 也格式化）、
  nginx（`crates/formatters/src/nginx.rs`：没有现成的，按 nginx 自己读大括号的规则重排缩进，`*_by_lua_block` 整块挪，跨行字符串不动，不递归）。缩进同这个文件按 Tab 插的（`text::detect_indent`）。
  同日用户又要「sh 文件也要可以格式化」「go 这样的语言……很多都可以格式化才对」，加了（都用各语言公认的那个格式化器，宁可报错不改也别改坏）：
  XML（`crates/formatters/src/xml.rs`，自己写的，同 xmllint --format：只重排只有子元素的元素，里面有字的、`xml:space="preserve"` 的整段原样；
  markup_fmt 的 XML 会去掉文字两头的空白，plist 的值就变了）、Python（Ruff，Black 的写法；引号数的时候三引号不算）、
  PHP（Mago；按 PHP 7.0 排，不加 7.3 / 8.0 起才认的末尾逗号，heredoc 不缩进、文件末尾的 `?>` 留着——后面有空行时去掉它会少输出一个换行）、
  Lua（StyLua；调用的括号照写的，`require "x"` 不改，排完比一遍语法树）、SQL（dprint 的 SQL 插件，关键字大小写照写的，`LANGUAGE sql / plpgsql` 的函数体也排；
  方言按迹象猜（`sql_dialect`：反引号、`\'`、`#` 注释算 MySQL，`$$`、`::` 算 PostgreSQL），读错了会把字符串里的空白也重排；以前用的 sqlformat 改 `$$` 里的东西，弃了）、
  Dockerfile（dprint；老写法 `ENV 名 值` 改成 `名="值"`，值不变）、Go（gofmt，缩进一律制表符）、shell 脚本（shfmt；方言照 shfmt 认——文件名、`#!`、都没有按 bash，
  `#!/bin/sh` 按 POSIX 读不下来改按 bash（CentOS 的 sh 就是 bash）；case 分支缩不缩、`> file` 带不带空格、折行时 && 放哪头、函数的 { 另不另起一行照文件里多的那种）。
  INI 这一类配置也格式化（原先定的是「没有公认的写法、不格式化」，用户同日拿 .gitconfig 试了说「不大行啊」：服务器上最常见的就是它们）。
  没有现成的，`crates/formatters/src/ini.rs` 自己写，按是哪一家的排（`editor/format.rs` 的 `ini_kind` 按路径分）：git 的配置（.gitconfig、.git/config、x.git/config、.gitmodules）
  节顶格、变量缩进一格（照缩进了的变量多用的那种，不看编辑器量的——它把续行也算进去，再排一遍会换缩进；一个都没缩进的用制表符，同 `git config` 写的）；
  systemd（单元的扩展名、路径里有 /systemd/ 的）一律顶格；OpenSSH（ssh_config、sshd_config、它们的 .d 目录、~/.ssh/config）`Host`、`Match` 顶格，下面的设置缩进一格；
  别的（php.ini、my.cnf、supervisor、.editorconfig……）缩进不动：configparser 里比键缩进得多的行是续行。`=` 两边照文件里多的写法，对齐用的空白留着；
  键里有空白的（Ansible 清单的主机行 `web1 ansible_host=…`）不动。只动读它的程序不看的空白（照 git 的 config.c、systemd 的 conf-parser.c、OpenSSH 的 readconf.c、Python 的 configparser），
  原样不动：行尾 `\` 的续行、configparser 缩进的续行（值中间的注释、空行不打断它，空行连进值里、不并）、跨行的引号（PHP 的 ini、TOML 的多行字符串）、读的程序会报错的行；
  这几样各算各的，哪个说不动就不动（以前引号那段把 configparser 的续行吞了，随机测试比出来过）。空白只认空格、制表符、回车（换页这些 git、systemd 当成字）。
  连节都没有的（haproxy.cfg、redis.conf、.htaccess，不知道是哪一家的）只去行尾空白、并空行，`=` 不动（modprobe 的 `options snd model=auto` 加了空格是别的参数）。
  验证法：随机生成乱格式的文件，格式化前后交给真的读法比——`git config --list`、`ssh -G`、`sshd -T`、configparser、lima 虚拟机里 systemd 255 的 `systemctl show`，都要一样、排第二遍不变。
  .env（Docker 连值后面的空格都留着，`键 = 值` 在 shell 里是一条命令）、Java 的 .properties（值后面的空格算数）、纯文字不格式化。
  认不出的文件菜单里那项是灰的，按快捷键说一声能格式化哪些。
  **Go、shell 在另一个子程序 `sshl-format-go` 里**（`crates/format-go`，`Kind::program` 定用哪个）：gofmt、shfmt 是 Go 写的，go/ 下面的 Go 代码由 build.rs 编成静态库（c-archive）链接进来，
  Rust 那边照旧是 `child_main`，只换了干活的 `Formatter`。Go 的内存不经过 Rust 的分配器，上限由 Go 那边一个 goroutine 每 5 毫秒看一眼堆（`sshl_limit_memory`），栈最多 256 MB。
  单独一个程序：Go 的运行时不进 SSHL 和 sshl-format（`nm` 查过），Go 1.24 起要 macOS 12，SSHL 本身照样支持 macOS 11，只有这两种在 macOS 11 上用不了（子程序起不来，报「格式化程序出错退出了」）。
  **格式化在子进程里跑**（`sshl-format`，约定在 `crates/format/src/process.rs`）：release 实测这些格式化器碰到嵌套很深的输入会出事——一万层的 JS 数组（20 KB）dprint 跑十分钟没完，
  十万层的 CSS 把 256 MB 的栈撑爆，十万层的 HTML / YAML 每层多缩进一截、输出 20 GB。在 SSHL 里跑的话卡住的线程停不下来、栈溢出带走整个程序和所有会话。
  所以 SSHL 起子进程（`sshl_format::run`，等它的是一个普通线程），超过 `LIMITS`（10 秒、2 GiB 堆，子进程的 `CappedAllocator` 计数、超了 `_exit`）就停，崩了也只是这一次没成，各说各的原因（`format::explain`）。
  交回的字也有上限（`LIMITS.output` 64 MB，超了是 `Failure::TooLarge`）：几千层的 YAML、XML、Python 内存够用，20 KB 的文件却格式化出几百 MB，读进 SSHL、换进编辑器会卡住界面。
  读到上限就关掉管道，子程序写不出去马上退出（两个子程序都测了），不等到超时。
  正常文件远用不到上限：10 MB 的各种文件最慢 1.2 秒（YAML），内存最多 1–1.5 GiB（CSS）；小文件经子进程全程 4 ms。SSHL 主程序不链接格式化器（不然大 6 MB），冷启动不变（实测 328 → 330 ms，噪声内）。
  后加的几种（release 实测，正常写法的文件）：Python、XML、Dockerfile、Go、shell 10 MB 都在 0.7 秒以内；SQL 6 MB 0.35 秒，PHP（一个 `<?php` 块）5 MB 0.4 秒，Lua 2 MB 1.9 秒，
  再大的超 2 GiB、报内存不够（Lua 1 MB 就要 0.8 GiB）。PHP 的耗时跟「`?>…<?php` 段数 × 文件大小」成正比：几十段的模板几毫秒，几千段的大文件才碰到 10 秒上限。
  单元测试里没有子进程，`run_formatter` 在线程上直接格式化（Go、shell 格式化不了）；子进程那一套（卡死、栈溢出、内存超限、找不到程序）在 `crates/app/tests/format_process.rs` 里用真的 `sshl-format` 测，
  Go、shell 的（方言、照文件的写法、Go 那边的内存上限、深嵌套）在 `crates/format-go/tests/format_go.rs` 里用真的 `sshl-format-go` 测。
  跑完文件没再改过才换上（跑的工夫敲了字就丢掉结果）：只换前后不一样的中间那段、算一步（⌘Z 一下撤回）；光标按「前面有几个非空白字」留在原来那个字上（`follow_offset`），那一行在屏幕上不动。
  报错（语法错误）说哪一行哪一列（格式化器的英文原话，去掉代码摘录），一个字不改。
  **右键菜单**（gpui-base 的 `on_context_menu` 只在右键时叫一下、不带菜单）：格式化文档 / 剪切 / 拷贝 / 粘贴 / 全选，快捷键写实际绑定（剪切这些读 gpui-base 在编辑区上绑的）。
  菜单开着时焦点在菜单上（`EditorMenu` 上下文：敲的字不进文件，Esc 关、焦点回编辑区），换了文件就收。
  测试口 `edit <路径>` 在当前 SSH 标签的编辑器里打开服务器上的这个文件。界面测试在 `editor/page.rs`，快捷键矩阵里有编辑器的七条（SSH）。
- **SFTP 通道复用**：每个 SSH 会话缓存一个 SFTP 会话共用。文件管理身份、它的代数（`identity_generation`）和缓存一起换（`set_identity`）：
  `sftp_for` 打开期间（以 root 起 sftp-server 要等 sudo）身份换过了，打开好的不进缓存、按现在的身份重开（`settle_opened`），不然切回登录用户后还以 root 跑。
- **数据目录权限**：`~/.sshl` 是 0700（`db::private_dir`，每次开库时保证），`master.key` 建出来就是 0600。
- **文件管理跟随终端用户**：终端里 `su` / `sudo -i` 之后，文件管理以那个用户运行（`files/identity.rs`、
  `crates/core/src/terminal_user.rs`）。`file_switch_user` 用 su/sudo 起的 `sftp-server` 换掉缓存的 SFTP 会话；
  远程删除 / chmod / chown 必须走 `exec_as_file_user` / `file_shell`，不能用普通 exec。chmod 的模式一律写 5 位（`00775`）：
  GNU chmod 遇到 3、4 位数字时保留目录原来的 setuid / setgid，对话框里去掉了也不生效。只自动用所需用户自己保存的密码，
  不去试别的已保存密码。SSH 登录用户是 root 时 su 到谁都不要密码（`su_needs_password`），直接切、不弹框。
  su 的 `-c` 由目标用户的登录 shell 解析，登录 shell 不能执行命令的账户（root 登录后 `su -s /bin/bash www-data`，www-data 是 nologin）
  照 `su 用户 -c` 跟不过去：`terminal_user::su_command` 生成的脚本在服务器上现查他的登录 shell（getent → /etc/passwd → macOS 的 dscl），
  是 nologin / false 或 /etc/shells 里没有、跑 su 的又是 root 时绕开它——Linux 用 `su -s /bin/sh`，macOS / BSD 的 su 没有 -s，用 `su -m`
  （跑 root 自己的登录 shell、环境不动，所以先把 HOME / USER / LOGNAME / SHELL 换成他的）。不是 root 绕不过去（util-linux 忽略 -s、BSD 拒绝 -m）：
  脚本不跑 su、打 `SSHL_NO_LOGIN_SHELL` 退出，没密码时先跑 `login_shell_check`，不去要他多半没有的密码，界面说明白（`su_refusal`）。
  登录 shell 正常的账户照旧是 `su 用户 -c 命令`，一个字不变（有测试）。集成测试 `nologin_account_against_real_linux`（容器开了 root 登录）。
  拖文件到终端上传前先同步一次身份（`after_sync` 队列，身份对上了才传），root `su - 某人` 后传上去的文件归那个人。
  排着的上传（`WaitingUpload`）记着拖在哪个会话上，只等那个会话同步、只传到那个会话（`settle_waiting`）：同步途中切了标签、又拖到别的终端上的排着，
  同步完接着同步那个会话。
  同步途中又要同步（切到别的会话的文件管理、点徽标）不丢：记下最新的一次（`sync_again`，点过徽标的照样问密码），这次完了还是正在看的那个会话才接着同步；开始对某个会话正式同步时，记着的是同一个会话就并进这一次（`begin_sync`，问不问密码取两者之或），
  不然拖文件到终端时会连弹两次密码框。不弹框的同步被取消时为上传再正式问一次；问过被取消、切换失败、会话没了才不传。SFTP 起来之前任何失败都要 EOF + 关通道（russh drop 不关通道，挂着的 sudo 会占住时间戳锁）。
  目录也跟随：同一进程链上最深的 shell 的 cwd（Linux 读 `/proc/<pid>/cwd`，否则 lsof），以文件管理当前身份读（`file_terminal_cwd`）。
  第一次打开从终端目录开始；之后只在终端目录变了时跟过去，用户在文件管理里自己点到别处不会被拽回。不依赖服务器配 OSC 7。
  换身份后重新找终端目录的那一下远程栏没有目录（`remote.path` 为空）：右键上传、新建文件夹都不动手（空目录拼出来是 `/名字`，以 root 落在服务器根目录）。
- **从 `~/.ssh/config` 导入**（新建连接对话框左下角，`import_dialog.rs` + `crates/core/src/ssh_config.rs`）：列出不带通配的 Host，
  逐个 `ssh -G -F ~/.ssh/config 别名` 解析主机 / 用户 / 端口 / 私钥；写了 IdentityFile 的导入为私钥方式，没写的导入为自动；
  同一 用户@主机:端口 已有就不重复导入，几个别名指着同一台主机时只默认勾第一个；Host 行里 `#` 开头的词到行尾是注释；导入到分组「ssh config」。
- **「系统」页**（⌘P，顶栏顺序 终端（⌘I）/ 文件管理（⌘O）/ 编辑器（⌘E，开着文件时才有）/ 系统，系统不常用放最后，`system_panel.rs` + core 的 `server_info.rs` / `services.rs`）：负载 / 内存 / 磁盘 / 运行时间，
  下面四个列表：进程（`ps -eo`；Linux 的 procps 默认把用户名截到 8 个字加「+」（systemd-resolve → systemd+），先拿 `ps -o user:64= -p $$` 试，认得才用宽的——macOS 不认时只警告一句、照样输出缺了用户列的行，所以不能失败了再跑一遍）、监听端口（有 ss 用 ss、否则 Linux netstat -p、macOS 用 netstat -anvl、再否则 lsof）、systemd 服务（list-units + list-unit-files，
  没被载入的已停服务也列出）、磁盘（分区用量和目录占用，见下一条）。可结束进程、启停 / 重启服务、开关开机启动（停止、重启先确认）。容器管理做过又删了：用户用不到。
  看哪台机器是 `server_info::Machine`：远程会话（`Remote`）的命令走 `run_as_file_user`，切过来时先同步文件管理身份，终端 sudo -i 之后就以 root 跑；
  本机标签（`Local`）看这台 Mac，命令以 SSHL 自己的身份用 /bin/sh 跑，结束进程直接 kill(2)（`local_pid`：0 和负数是进程组，不发；本机、远程都在点「结束」时记下启动时间 `ps -o lstart`，
  结束前核对，确认框开着时进程号被别的进程复用了就不发，`server_info::kill_started`；没权限时发到终端的 sudo 命令也带着这个核对，
  `sudo sh -c <核对脚本>`，对不上在终端里说一句、不发信号，`server_info::sudo_kill_command`。读启动时间固定 `LC_ALL=C TZ=UTC0`：
  读的一次在 SSHL 的环境里，核对的一次在终端里 sudo 的环境里，macOS 的 sudo 保留 TZ），
  有进程 / 端口 / 磁盘（`system_panel::views_for`，macOS 没有 systemd）。没权限（`services::needs_root`）时不只报错，
  而是提议「在终端里用 sudo 执行」，把 sudo 命令发到终端（`SystemPanelEvent::RunInTerminal`），密码在终端里输或点填充密码。
  终端是当前标签的，所以只对出错的那台机器（`offer_sudo` 带着它）：等结果时换了标签就不问、只报错，框开着时换了点确定也不发。
  看服务日志（journalctl -f）也发到终端。只在这页显示时每 3 秒刷新：窗口看不见（最小化、关窗口藏起来、整个被盖住、在别的桌面上，
  GPUI 的 `observe_window_visibility`，来自 NSWindow 的 occlusionState）时也停，看得见了马上刷新一次；并排放着、只是不在前台的照常刷新，不按「是不是前台窗口」判断。
  外观是用户在 Claude Design 画布上从五个方案里挑的（2026-11-16，「上面 B 的卡片、下面 C 的表格」；嫌原来「太白」，A 的表格首字母方块 + 数据条又「太密」）：
  四项指标在一张卡片里，每项一段同色浅底 + 圆环（`paint_ring`，PathBuilder 画弧、两头补圆点；用量 ≥75% / ≥90% 整段换橙 / 红，`usage_color`）；
  表格铺满卡片宽、细线分行，标签页选中项实心蓝底带条数，排序列蓝字 + 箭头。进程表：用户列 root 橙、登录用户蓝（`set_machine` 的 `me`：本机 $USER、远程连接的用户名）、
  `_` 开头的系统账号淡色；CPU 0.5–5% 数字上色、≥5% 再加同色浅底（`CPU_TINT`；原来是实心色块白字，用户 2026-11-18 嫌「颜色过于重」）；内存 ≥100 MB 紫字。
  列的顺序同 Mole：进程 | 用户 | 内存 | CPU% | PID | 操作（用户：「调下顺序」）。远程：进程名加粗 + 完整命令行淡色。
  **本机的进程表按应用合（同 Mole / 活动监视器，`system_panel/apps.rs`）**：同一个 .app（最外层的，Chrome 的 Helper 算 Chrome）的进程合成一行，
  CPU、内存加起来，PID 和「结束」是主进程的（程序直接在 `Contents/MacOS` 下的），名字是访达里的显示名（`app_icons::display_name`：微信、日历），
  点一下展开看每个进程。自己不在 .app 里、由 launchd 替应用起的 XPC 服务（Docker 的虚拟机、WebContent）按系统私有的
  `responsibility_get_pid_responsible_for_pid`（dlsym 找，找不到退回只按路径）归到那个应用；终端里敲出来的程序父进程不是 launchd，照旧单独一行
  （不然 claude 算进 SSHL，SSHL 看着占 1 GB）。本机每行只有图标 + 名字，不要路径和参数（用户：「本地理论上不要这么长的路径吧」「这样的参数应该用不着了」），
  **远程按进程树合**（用户：「远程服务器理论上也可以考虑主进程还有子进程」，`apps::tree`，ps 多取一列 ppid）：一个进程和它下面同名的子孙合成一行——
  nginx 的 master 和 worker、postgres 和后台进程、php-fpm 和进程池、sshd 和登录会话；主进程是树最上面那个（PID、结束都是它），展开键 `pid:<主进程>`；
  不同名的子进程（sshd 下的 bash）单独一行。远程照旧显示完整命令行。SSHL 自己取数据的命令（带 ` @@` 分隔标记的 sh -c 和里面的 `ps -eo pid=…`）
  在 core 解析时就去掉（`server_info::is_own_probe`），本机、远程都不列。
  完整命令行在右键「复制命令」里。图标（`app_icons.rs`）：应用用系统给的图标（NSWorkspace，后台线程画成 2 倍像素的 PNG，22pt——16、20 用户都嫌小），
  Info.plist 没声明图标 / 声明的文件不在的（identityservicesd、WindowManager）系统给的是灰格子占位图，不用；不在 .app 里的画淡色线条图标：
  系统目录下的程序或 root / `_` 账号跑的是齿轮，别的是终端。不用系统的通用可执行文件图标（小尺寸下是一排黑方块）。
  远程服务器（用户问「远程的话能不能带出图标来」）没有应用图标：按进程名认出常见的服务端软件（`brands.rs`：nginx、redis、postgres、docker、
  node、python、php-fpm8.2、`*_exporter`…）画品牌标志（单色 SVG 按品牌色画，和卡片底色对比不到 2:1 的——深色下近黑的 Bun、浅色下浅黄的 Vault——用正文色）；
  认不出的同本机：系统目录下的、或不是登录用户自己跑的算系统服务（齿轮），其余终端。本机不在 .app 里的命令行程序（claude、codex、node）也用标志。
  AI 工具（用户要的）：claude、codex（OpenAI）、gemini、copilot、cursor-agent、opencode、qwen，跑模型的 ollama、vllm、Hugging Face 的 TGI、`nvidia-*`、jupyter…
  node / bun / python 跑的脚本是认得出的软件时，这一行的名字和图标用脚本的（`system_panel::known_script`：`node /usr/local/bin/gemini` 是 gemini）——
  Gemini CLI、Qwen Code 不改进程名（npm 包里查过，没设 process.title），不认脚本的话只是一个 node；认不出的脚本（`node server.js`）照旧是解释器的名字。
  名字表是照用户 10 台服务器上实际跑着的进程挑的（2026-11-21）：sshd、systemd、cron、v2ray、openresty 这些 Simple Icons 里没有，照旧齿轮；
  VMware（vmtoolsd）的标志是一行字，22pt 下看不清，不收。
  新加一个软件：从 Simple Icons 同一版本下 SVG 放进 `assets/icons/brands/`，`assets.rs` 的 `brands!` 表登记（带品牌色），`brands.rs` 的名字表加一行；
  Simple Icons 数据里这个标志带 license 字段的（不是 CC0），在 `assets/icons/brands/LICENSE` 记上许可和来源，MIT / BSD 的附原文。
  数字用界面字体的等宽数字（`tnum`），等宽字体只留给命令行和监听地址。「进程」列按进程名排（不按命令行路径；本机的应用按显示名）。
  窄窗口：指标两段一组（每段至少 `SEGMENT_MIN_WIDTH`），放不下一排四段就 2 × 2；进程名先放全（比整格还长就折行），命令行拿剩下的宽度，整段放得下才显示：
  它在一行高、能换行、超出就裁掉的格子里，前面垫一个零宽的元素，放不下时整段挤到第二行被裁掉——不会出现半截；藏起来时悬停那块空白看全文。
  进程名按 ps 的 comm 切（`ProcessInfo::program`）：macOS 的程序路径里常有空格（Chrome / Docker 的 Helper），只按第一个空格切会只剩「Google」。
  macOS（本机和远程的 Mac 一样）：端口用 `netstat -anvl`——不是 root 也带每个端口的 `进程名:pid`（lsof 只看得到自己的），名字是 16 字节的 p_comm，
  被截断的用 `ps -axo comm`（argv[0]，redis 这类会改写）里以它开头的补全；内存用 vm_stat，已用同活动监视器（匿名页 - 可清除 + 联动 + 压缩）；
  磁盘按 APFS 容器算（已用 = 总量 - 可用：/ 是只读的系统卷，它自己的已用只有十几 GB）。
  **netstat 只在进程的祖先里没有 ad-hoc 签名的程序时才列得出端口**（macOS 27 实测：同一个程序 ad-hoc 签名时一行都没有、不报错，
  Developer ID 签名后正常；读 pcblist 的 sysctl 本身对没有私有授权的进程只给空表）。装好的 SSHL（deploy.sh）和发版包都是 Developer ID 签名的；
  `cargo run`、`cargo test`、只跑 bundle.sh 的 ad-hoc 包里 netstat 是空的，命令自动退到 lsof（只有自己的进程）。验证 netstat 那条路要把二进制用
  Developer ID 签了再跑（单测见 `local_ports_of_every_user_when_signed` 的说明）。Homebrew 的 python / perl 也是 ad-hoc 的，从它们里面跑 netstat 同样是空的。
  Linux 的集成测试可以用 lima 虚拟机：`limactl start --name=sshl-test template://docker-rootful`，
  `SSHL_SYSTEMD_IT=127.0.0.1:<SSH 端口> SSHL_SYSTEMD_IT_USER=$USER SSHL_SYSTEMD_IT_KEY=~/.lima/_config/user`。
- **磁盘页**（系统页的「磁盘」标签，`system_panel/disk.rs` + core 的 `disk_usage.rs` / `disk_scan.rs` / `disk_index.rs` / `fsevents.rs`，用户 2026-11-18 要的「看服务器空间占用」，比自动更新重要）：
  用途是磁盘快满时找出哪个文件夹、哪个文件占得多。点开先看默认分区（/，没有就用得最多的那个），像 ncdu 按大小往下点；
  别的分区在顶上一排按钮切换（带使用率）。不要先列一张分区表（用户：「弄了多种目录就很奇怪」），也不按 lsblk 的物理盘分组（做过又撤了：
  用户要的是占用，不是盘的结构）。每一层子目录（来自扫描）和文件（打开那一层时现列：远程走 SFTP、本机按块算，`disk_usage::files_in`）
  放在一起从大到小（`disk::rows`），最多列 200 个最大的文件、其余合成「其余 N 个文件」，文件还没列出来时用「这一层的文件」总和代替；远程的文件不跟随符号链接（`sftp::file_sizes`，同 du 只算链接本身）；
  所有目录都能点进去（没有子目录也有文件）。
  宽的时候（≥ 760pt）列表右边是矩形树图（用户 2026-11-18 看了 Mole 的磁盘分析说「界面还是可以的」；`system_panel/treemap.rs`，squarified 排法）：
  面积 = 占用，目录蓝、文件紫、合起来的灰，越大颜色越深（靠数据上色，不按块轮换颜色）；不到这一层 0.4% 或排在第 40 名之后的合成「其余 N 项」；
  点目录块进去、右键同列表、写不下字的块悬停看名字和大小；鼠标停在块上列表那一行跟着亮，反过来也是（`DiskState::hovered`）。这时列表去掉用量条那一列；
  块里的字整段写得下才写（用户 2026-11-18 看到窄块里截成「Libr…」、大小折成「3.3 / GB」：「这是不可以的」）：画之前用真实字体量宽度（`treemap::label`），
  名字放不下一行就同访达在 `.` `-` `_` 空格 `/` 之后、中文字之间折行（`treemap::wrap_name`，「com.tencent.」「qq」，最多 3 行），每行不再让 gpui 折；
  没有断点的一段（「Library」、哈希）只在写字的地方宽过 96pt 时才在字中间断开，窄块里不写。大小只整段一行写，名字写不下时大小也不写，图标放不下就去掉图标。
  窄了只有列表。宽度要布局之后才知道：用 gpui 的 `container_query`（回调里 `entity.update` 拿到面板再画）。比缝还窄的块不画（内边距会把它撑出边界）。
  面包屑第一段是硬盘图标 +「整个磁盘」（`root_label`：/ 和 Mac 的数据卷；用户嫌单独一个「/」「很奇怪」），别的分区写挂载点；有扫描结果时右边是这个分区的用量条。
  还没有扫描结果时（没扫、扫描中、停了、失败）不是一大片空白（用户：「很空白，很难受」）：底下铺一张很淡的示意矩形树图，正中一张卡片
  （`disk::stage`：分区名和设备、粗用量条、这一步一行字和按钮；下面原来还有灰字说明，用户 2026-12-13 嫌「过于啰唆」删了，别再加）。
  用量条照 macOS「存储空间」那条（用户 2026-12-13：字在条下面另起一行、前面带圆点「很奇怪」，要放进条里）：「已用 …」「可用 …」各自写在自己那一段里、居中（`disk::usage_bar`），一段窄得写不下时字挪到隔壁那段、贴着分界，另一段字让开，
  让不开就少写一段、不截断（`disk::bar_labels`，有逐种比例的测试）。已用那段是用量色（蓝，≥75% 橙、≥90% 红），可用那段是中性灰 `SECONDARY`
  （同 macOS 的可用空间；原来是同色浅底，用户：「颜色都是绿色了」，两段分不开）。磁盘页的分区用量（这条、卡片的图标、面包屑右边的小条、切换分区的百分比）
  一律是 `disk::VOLUME` = `ui::BLUE`：原来是青，用户同日「绿色占了大多数」「比较喜欢那种蓝的配色」。`BLUE` 浅色同主色，深色比主色亮一档
  （深色的主色上深字、白字都不到 4.5:1，有测试）。上面指标卡的「磁盘已用」照旧是青：同一张卡里「负载」已经是蓝。实心色上的字取卡片色和正文色里对比高的那个（`system_panel::ink_on`：浅色下橙上是深字）。
  「总共 …」在名字那一行的右边（同 macOS 标题右边的「已使用 … / …」）：放进条里的话可用那一段（这台 Mac 用了 61%，只剩约 156pt）挤不下两段字。
  **扫描要用户点、离开就停**（用户：「扫描最好是要手动，避免让服务器宕机没资源」「切换界面要停下扫描」「避免出现死循环」）：打开页面、换分区只显示
  「开始扫描」，不自己扫；扫描中有「停止」；离开这一页（换标签 `set_view`、换到终端 / 文件管理 `set_active(false)`、换会话 `set_machine`、换分区）
  一律 `stop_scans`。停下 = `ScanProgress::stop`：本机的扫描线程拿下一个目录前收手；远程的扫描命令第一行先报进程号再 `exec` 成 du，
  `disk_usage::run_stoppable` 叫停后以同一身份 kill（只杀进程名还是 du / nice / ionice / taskpolicy 的，防进程号复用），杀的次数和等它退出的时间都有上限。
  回来时显示「扫描已停止」，失败了也只给按钮，不自己重来；停下的扫描晚回来的结果不收（`DiskState::finish_scan` / `finish_deeper` 比对是不是还在跑的那一次）。
  远程点进第 4 层往下的目录时补扫那一个（点进去就是要看），一次只补扫一个，离开那个目录就停；重新扫描后退到的那层要补扫也等用户点「扫描这个目录」。
  本机的往哪儿点都直接从索引里取（见下面「本机重新扫描」），不用补扫。
  实测（lima 虚拟机，冷缓存 du 3.4s）：开始扫描 0.6s 后切走 / 点停止 / 换会话，du 都在 0.67s 时没了。分区列表来自 `df -kP`（只留块设备、网络盘和 /，去掉 tmpfs、snap 的 loop、/proc /sys /dev /run /etc、
  macOS 上 nobrowse 的卷和只读系统卷 /；同一设备挂了几处只留路径最短的）。
  用户要「速度快、别因为太大卡顿」：远程 `du -xk` 只列 4 层（`SCAN_DEPTH`；GNU 老版本只认 `--max-depth`，
  BusyBox / macOS 只认 `-d`，拿 /dev/null 试），du 照样走完整棵树（总数准），输出几万行以内；第 4 层的目录记成「边上的」（`frontier`），
  点进去只补扫那一个目录再 `merge` 回树上（上面每一层的大小跟着改、重排；「读不了」的按路径记，补扫时替换那个目录下的，不重复加）。子目录建树时排好；当前这一层的列表按（机器, 目录, 搜索词, 扫描版本）缓存，每帧只画看得见的行。
  本机不用 du，在 SSHL 里多线程并行走目录（`disk_scan.rs`，同 gdu / dua；共享队列后进先出、每个线程先记自己的账最后合、
  硬链接只在 nlink > 1 时查重），结果和 `du -xk -d 4` 逐个目录一致（有测试比对）。扫描线程降到 utility QoS（用户要「不要卡顿我的 UI」）：
  实测这台 Mac 数据卷 454 万文件 29.4s（普通优先级 25.8s，du 117s），扫描中主线程处理测试口命令的往返 p99 1.4ms、最长 1.5ms（没有超过一帧的），CPU 占用也比普通优先级低；
  列目录用 `getattrlistbulk`（同 Mole 的 Mac 版，用户说「mole 的扫描比较快」）：一次系统调用拿回一批目录项的名字、类型、设备、inode、链接数和占用，
  不再每项 read_dir + lstat 两次系统调用；实测 ~/Library 108 万文件 7.6–8.7s 对 10.2–12.5s（快约 1.4 倍，文件数一致）。原来的列法留作非 macOS 的后备，
  测试里两种列法逐项比对（`both_ways_of_listing_agree`）。Mole 另一半的「快」是把扫过的结果按目录修改时间缓存 7 天、再开直接显示：深处变了上层看不出来，没学。
  缓冲区每个线程一块反复用。别拿上级报的子目录项数（`ATTR_DIR_ENTRYCOUNT`）跳过「空目录」（做过又撤了）：嫁接点（MobileAsset 把加密镜像嫁接到
  `…/*.asset/.AssetData`）在上级里报 0 项、进去却有东西，这台 Mac 上少算 6.5 GB，省下的只是 5% 的内核 CPU。批量列出来的挂载点是底下那个目录
  （设备号还是本分区的，autofs 的 /System/Volumes/Data/home 就是）：`ATTR_DIR_MOUNTSTATUS` 标着的另外 fstatat 一次拿真的设备号，不然 du -x 不跨的分区被走进去。**本机扫描到顶了**（2026-12-13 用户问能不能再快、能不能用 SIMD，实测）：
  CPU 98% 在内核里（打开目录、getattrlistbulk），我们的代码 1–2%，SIMD 无用。~/Library（136 万文件）1 个线程 33s、4 个 9.0s、8 / 10 个 6.6s、16 个 7.0s，
  内核 CPU 从 10s 涨到 51s（内核里抢锁）；整个数据卷 520 万文件 10 线程约 22s（6 线程 23.5s，CPU 少一半）。盘不是瓶颈（4K 随机读 10 线程每秒 13.6 万次，扫描只用到 3.5–4.5 万），
  APFS 的元数据缓存装不下 ~/Library，第二遍照样是冷的。试过没用的：换 QoS / IO 优先级、按 inode 顺序走、openat、拆成两个进程（总量卡在整机上）、
  searchfs（整卷单线程 42s，按对象号分段也照样走完整个目录树）。完整扫描快不了，所以重新扫描改成只重列改过的：
  **本机重新扫描**（用户 2026-12-13：「本地的话可以再快啊」；`disk_index.rs` + `fsevents.rs`）：完整扫描时走到的每个目录都记进索引（`DiskIndex`：名字、上级、
  直接放在里面的文件多大；整个数据卷 81 万个目录 53 MB，放在 `AppState.local_disks`，只留最近扫的那一个分区），界面要的 4 层树从索引现取。
  再扫同一个分区时问 macOS 的改动记录（FSEvents，`FSEventStreamCreateRelativeToDevice` 从上次扫描开始前的编号回放；目录级的记录报的是改动所在的目录）：
  只重列这些目录（名字、inode 都对得上的子目录照旧，新的整个走，没了的删掉），系统说「下面都要重看」的整个重走；丢了记录、编号接不上、
  积了一百万条以上就整个重扫（`Refresh::Full`）。回放完怎么知道追上了：在临时目录里建、删一个独一无二的探测目录，等到它的记录（`fsevents::probe`）；
  所以只对临时目录所在的卷（数据卷）这样重扫，外接盘每次照旧整个扫（往深处点照样从索引里取）。
  流要带 NoDefer（`kFSEventStreamCreateFlagNoDefer`）：不带的话 fseventsd 攒着最多 1.5 秒才发，带了 11–14ms；同一个进程同时开几个流、卷上改动又多时
  会丢记录（UserDropped），所以一次只开一个（`ONE_STREAM`）。改动记录看不到的四样各补一道：chmod / chown 目录只给上级记一条（重列上级时比子目录的
  状态改变时间，变了下一轮再列它）；一直开着在写的文件（虚拟机磁盘）关掉之前没有记录（上次扫到的 64 MB 以上的文件每次再 lstat 一眼）；
  在系统设置里允许访问「文稿」不留记录（读不了的目录每次都再试）；给早就在的文件加硬链接（pnpm），原来那个名字所在的目录没有记录、还按普通文件算着
  （新出现的硬链接记成「可能多算」，名字都看齐了划掉，累计超过 64 MB 整个重扫；硬链接算在路径排第一的目录名下，两次扫描一样）。
  最后拿整个卷的用量（`ATTR_VOL_SPACEUSED`）核对：卷比索引多涨 1 GB 以上就是有没看到的增长，整个重扫。系统卷和数据卷 stat 出来是同一个设备号（APFS 卷组），
  认分区的根要用 statfs 的挂载点（`is_mount_point`）。测试里加文件、删目录、改名、删了重建同名的、硬链接、开着写的大文件、chmod、半路叫停之后都和完整扫描逐个目录比对。
  实测（这台 Mac 数据卷 539 万文件）：完整扫描 23s 不变，之后重新扫描 0.07–0.34s（回放 11–13ms，重列这期间改过的目录，重算总数约 40ms），
  扫描期间有程序在大目录里写东西时第一次 2.5s（重列了 8.9 万个文件）；应用里点「重新扫描」到结果出来 0.24–0.84s。
  扫描中显示已扫多少文件、多大（`ScanProgress`）。远程服务器上跑不了我们的代码，还是 du（要并行得把扫描程序传到服务器上，没做，等用户定）。
  服务器上挂在 `ionice -c3 -t`（Linux）或 `taskpolicy -b`（macOS）+ `nice -n 19` 下跑。命令以文件管理当前身份跑（`server_info::exec`，du 读不了某些目录时退出码 1 但照样有输出，
  记下读不了几个，提示 sudo -i 后重扫）。扫描结果按（机器, 分区）留着，切走再回来不重扫；重新扫描时停在深处的话退到新树上最深的祖先再补扫。
  会话没了（关标签、掉线、原地重连）时它的扫描结果一起丢掉（`DiskState::forget`，按会话 id 记的，以后用不上）。关标签、标签右键「重新连接」时
  先停扫描，断开 / 重连等服务器上的 du 杀掉了再做（`disconnect_after`，最多等 `SCAN_STOP_WAIT` 15 秒）：终端通道一关整条连接就断了，kill 就发不出去。
  右键目录或文件：远程「在文件管理中打开」（文件打开它所在的目录，`SystemPanelEvent::OpenInFiles`），本机「在访达中显示」。本机也有这页（用户要的）：
  第一次扫描时 macOS 可能问「文稿」「桌面」等文件夹的访问权限（系统自己弹框说明，卡片上不再预先提示）；不允许的算进「读不了」，扫完后列表上面说。
- **从访达 / 命令行打开**（用户 2026-11-23：同 OpenInTerminal-Lite，「放到访达栏上就可以自动打开当前目录并切换到终端」；还有 `sshl 目录`）：
  三个入口最后都是系统的「用 SSHL 打开文件夹」事件（`open -a SSHL 目录`），SSHL 收到后每个目录开一个本机终端标签、切到终端页、窗口拿到前面
  （`open_request.rs` + `Workspace::open_requested`）。Info.plist 声明能打开 `public.directory`（排位 Alternate，同 Ghostty，不抢访达的默认），
  拖文件夹到程序坞图标上也行。事件冷启动时在窗口建好之前就到、关窗口后回来时和窗口激活前后脚到：GPUI 的 `on_open_urls` 回调里先同步记进
  `open_request` 的队列再叫工作区，`open_terminal_on_launch` 也先看队列——有请求就只开请求的目录，不再多开一个主目录的（冷启动、藏起来再叫出来都实测过）。
  设置 →「集成」两项都是一键装上、一键去掉（`launchers.rs`），每项一行：名字 + ⓘ（说明在悬停提示里，用户：「不要写这么多字」）+ 按钮。
  **访达工具栏按钮**是 `SSHL.app/Contents/Helpers/Open in SSHL.app`（`crates/finder-button`，LSUIElement，图标是灰色线框里的「>_」，
  `scripts/finder-button-icon.swift` 生成，和外框同粗的圆头线条，同 Lucide terminal / OpenInTerminal-Lite；试过的「$ |」「# |」「> |」、
  字体画的「$」、SSHL 的彩色图标都被否了，原因写在那个脚本开头）。
  点它：用 NSAppleScript 问访达最前面窗口的目录（只看当前目录，不看选中的东西——选中子文件夹时开到子文件夹里，用户说「没有在当前目录」），
  `open -a` 它外面那个 SSHL.app。不用户自己拖：它在应用包里面，按住 ⌘ 拖不上工具栏（SSHL.app 本身拖得上去，但点它只是打开 SSHL、不带目录）；
  「添加」直接改访达的工具栏配置（`finder_toolbar.js`，osascript 跑的 JXA：com.apple.finder 的 `NSToolbar Configuration Browser`，
  自定义按钮是 `com.apple.finder.loc `、指向记在 `TB Item Plists` 里、键是它在那一排里的位置；只动我们那一项，加在已有的自定义按钮后面），再 `killall Finder`。
  有测试在临时偏好设置域里演一遍，不碰真的访达配置。访达会把它存成文件引用（`file:///.file/id=…`），查「已添加」时换成路径再比。
  添加时还给它设访达自定义图标（deploy.sh 也设）：macOS 26 起不是圆角方形的应用图标会被系统套进一个浅色底框（和编译用的 SDK 版本无关，实测过），
  OpenInTerminal-Lite 没被套也是因为它有自定义图标。**深色模式**（用户：「有没有暗色模式的？」）：自定义图标不会自己跟着深浅色变，
  所以有两套（`icon.icns` 深灰、`icon-dark.icns` 浅灰，同一个脚本加 `dark` 生成），SSHL 跟着**系统**外观换（`launchers::follow_system_appearance`，
  挂在 `workspace::sync_appearance` 上：启动时、系统切深浅色时；访达跟系统走，不跟 SSHL 设置里的外观，SSHL 不改窗口外观所以 `window.appearance()` 就是系统的），
  按钮在工具栏上才换，访达不用重启当场换掉——但要先清掉旧图标、`noteFileSystemChanged`、停 0.3 秒再设新的、再通知：
  直接从一套换成另一套访达不刷新（截图取样实测：十秒后工具栏上还是旧的），从「没有」到「有」它才认。每个进程第一次也换一次：SSHL 被整个换掉后包里的自定义图标就没了，启动时补回来。
  **权限**：它在 SSHL.app 里面，系统把它算成 SSHL 的——tccd 查的是 `me.qfdk.sshl`，开了 hardened runtime 时 SSHL 自己也得带
  `com.apple.security.automation.apple-events`（`assets/entitlements.plist`，里面不能写 XML 注释，签名器不认）和 Info.plist 的 `NSAppleEventsUsageDescription`，
  不然直接拒绝（-1743），连询问框都不弹——就算「自动化」里给「在 SSHL 中打开」开了开关也没用（用户 2026-11-24 遇到过）。第一次点时系统问「SSHL」能不能控制访达。
  被拒绝、或者出了别的错，按钮弹框说清楚（-1743 带直达「自动化」那页的按钮），不悄悄开到别处。
  签名一律走 `scripts/sign.sh` 的 `sign_app`：两层都带这个授权，先签里面再签外面，不用 `--deep`（会把里面重签、冲掉授权）。
  **命令行**是 `Contents/Resources/bin/sshl`（sh 脚本，顺着链接找回自己所在的 SSHL.app），「安装」链接到 `/usr/local/bin/sshl`
  （写不进去就用系统授权框要管理员密码），「移除」只删链接；那儿是别的程序的文件或链接（Homebrew、npm 放的）一律不动——指向某个 `.app/Contents/Resources/bin/sshl` 的链接才算我们的（`launchers::ours`）。
  `cargo run` 的开发版没有打包，这一页只说一句。系统隔离出来的临时副本（App Translocation：从「下载」里直接打开、没用访达挪过的，`launchers::translocated`，自己更新那里也用它）
  同样不给装：路径下次打开就变了，装上的按钮、链接都会失效，这一页说先移到「应用程序」。命令行脚本给的相对路径前面补 `./`（单独一个 `-` 在 cd 里是「上一个目录」），
  取目录时 pwd 后面垫一个字符再去掉（命令替换吃掉结尾的换行）。测打开文件夹别用 /Applications 那个：把 bundle 拷一份、改 bundle id、换上 debug 二进制，
  `HOME=隔离目录 SSHL_DEV_DISPLAY=secondary open -a 测试包 目录`，按进程数 shell、`lsof -d cwd` 看目录；测完 `lsregister -u` 注销
  （不然访达「打开方式」里多一个）。测试口套接字路径别放 scratchpad（超过 104 字节起不来），用 /tmp/claude-501/ 下的短路径。
  只换按钮（不退出 SSHL）：拷进 `Contents/Helpers/…`，`fileicon rm` 两层、`xattr -cr`、`sign_app`、再 `fileicon set` 两层。
- **本机终端**（⌘T 新标签，新建连接是 ⌘N——用户 2026-11-22 对调的：打开 SSHL 默认就是一个本机终端标签，新标签自然也是本机的；`crates/core/src/local_shell.rs` + `TerminalView::local`）：
  打开 SSHL 时（启动、关窗口后回来）没有标签就先开一个（`Workspace::open_terminal_on_launch`，设置 →「终端」的「打开时新建本机终端」，`settings.open_terminal_on_launch`，默认开）：
  启动时在 `main.rs` 建窗口的闭包里、第一帧之前开好，窗口出来时标签已经在、焦点在终端里。开着测试口时不开（`test_hook_on`，自动化测试都从没有标签开始，同自动检查更新）。
  openpty + 用户的登录 shell，同 Ghostty / 系统终端 / iTerm 经 `/usr/bin/login` 起（`local_shell::login_launch`，用户 2026-11-23：Ghostty 第一行是
  「Last login: … on ttys000」，SSHL 第一行是空的——ys 这类主题在提示符前先换一行）：`login -flp 用户 /bin/bash --noprofile --norc -c "exec -l shell"`，
  `-f` 自己登录自己不要密码、`-p` 留着我们给的环境、`-l` 不切到主目录（新标签从当前目录开始），`-l` 也让 login 不给 argv[0] 加「-」，所以套一层 bash `exec -l`，
  shell 照旧是登录 shell（读 .zprofile）；`-l` 时 login 在当前目录找 .hushlogin，所以主目录里有就自己加 `-q`。login 打 Last login、记 utmpx（`who` / `last` 看得到），
  把 HOME 设回账户的（`-p` 时 PATH 不动，用我们给的，/etc/zprofile 的 path_helper 和 .zprofile 再补）。子进程是 login，shell 是它 fork 出来的（`shell_of`，proc_listchildpids）：
  判断「有程序在跑」、取当前目录都按 shell 算；关标签照旧挂断前台作业和子进程（login 是控制进程，它一退系统就挂断前台，shell 跟着退，有测试）。
  起不了 login（非 macOS、没有 /usr/bin/login、查不到账户）就直接起 shell（argv[0] 带 `-`）。
  接口同 SSH 终端（`ShellHandle` 进、`TerminalSink` 出）。读线程按 ack 记账，积压 2MB 就停（同 SSH 终端窗口，刷屏中 ^C 约 40ms 回到提示符）；
  键盘输入单独一个写线程，程序不读输入时卡住的写不挡确认 / 改尺寸 / 关闭。`setsid` + `TIOCSCTTY` 做控制终端，开 IUTF8；
  TERM 同 SSH（xterm-256color），LANG 一律按系统地区设 UTF-8 的。吞吐在 macOS PTY 本身的上限上
  （`seq` 这类逐行 write 的和 `script -q /dev/null` 一样慢，是内核开销，不是终端）。
  shell 的环境是白名单（`local_shell::child_env`，`env_clear` 之后只设这些）：SSHL 自己环境里只抄系统给图形应用的几项（`INHERITED`：HOME、USER、
  LOGNAME、SHELL、TMPDIR、SSH_AUTH_SOCK…），PATH 用系统默认（`DEFAULT_PATH`），再加 TERM / COLORTERM / TERM_PROGRAM / LANG；用户要的变量由登录 shell 的配置文件设。
  这样不管 SSHL 是怎么打开的，本机终端都同从程序坞打开时一样：在别的程序里 `open` SSHL（部署完重开）时那个程序的整个环境都跟进 SSHL。
  以前是黑名单（去掉 Ghostty / iTerm / Claude Code 会话标记），每来一家漏一家：Claude Code 的会话标记让终端里再开的 claude 不存对话记录；
  Codex 给自己的命令设的 `NO_COLOR=1` 让终端里的 Claude Code 一个颜色都不出（全成 Carbonfox 的黄色前景，用户 2026-11-23：「颜色不对了」），
  还带进 `PAGER=cat`、`LC_ALL=C.UTF-8`、带它临时目录的 PATH、给 git 注入凭据助手的 `GIT_CONFIG_*`。代价是 `launchctl setenv` 设的不再继承。
  查一个跑着的 SSHL 带了什么：`ps -Eww -o command= -p <pid>`。
  工作区里本机标签 id 是 `local:<n>`（`Session.local`）：没有文件管理和填充密码，顶栏只切 终端 / 系统（`workspace::main_tabs_for`，⌘O 不切），
  shell 退出标签直接关；用户关本机标签（⌘W、×、右键「关闭」）一律先问（用户 2026-11-20：「只要是关闭标签都要有一个确认框」，以前只有 shell 时直接关），有程序在跑（`tcgetpgrp` ≠ shell）时说会结束它；新标签从当前本机标签前台进程的目录开始
  （`proc_pidinfo`）；从 Finder 拖进来是把转义后的路径粘贴到命令行，不是上传。命令片段的「本机」、本机的目录收藏都归属 `local`（`workspace::LOCAL_SCOPE`），所有本机标签共用。
  标签切换 ⌘⇧] / ⌘⇧[、⌃Tab / ⌃⇧Tab（`groups::cycle_tab`，两头绕回）；⌘1 … ⌘9 切到第几个标签（`groups::nth_tab`，本机标签也算，
  没那么多就不动）。点标签、⌘ 数字、⌘⇧] 都走 `Workspace::select_tab`。按住 ⌘ 时前 9 个标签角上浮出序号，视图按钮浮出 I / O / P
  （角标写的是实际绑定，去掉 ⌘；设置里改过的照改的显示）。
- **快速连接**（⌘K，`quick_connect.rs`）：左右居中、中间偏上的浮层（顶边在窗口高度 30% 处，矮窗口往上收，`top_offset`；用户嫌离顶 72px 太靠上，要窗口中间略偏上），只搜保存的连接（空格分开的每个词都要出现在名称 / 主机 / 用户 / 分组里，
  名称以第一个词开头的排前面），↑↓ 选、↵ 连、Esc / 点外面关；已开着的带绿点，选了照样再开一个标签（`connect_to_saved`，见「连接流程」）。
  顺序同侧栏。侧栏收起时空页面提示 ⌘K。有对话框 / 提示框 / 正在连接时不弹。
- **右键菜单**（`sidebar.rs` 的 `connection_menu_overlay`，`ConnectionMenu.on_tab` 区分；`ConnectionMenu.id` 在标签上是标签 id、在侧栏是连接 id）：
  侧栏连接项是 连接（开新标签）/ 编辑 / 断开连接 / 删除（连着时编辑、删除置灰，断开连接只在连着时有）；
  菜单背后有一层铺满窗口的遮罩，按下就关菜单；菜单面板外面要包 `occlude()`，否则按在菜单项上也会传到遮罩、菜单先没了，松开时点击落空。
  标签上只显示名字（连接名 / 改的名字），不带主机地址（用户不想让 IP 露在界面上）；鼠标悬停时气泡提示主机地址，
  名字本身就是地址的不重复提示（`groups::distinct_host`）。
  标签是 重命名 / 重新连接 / 复制主机地址 / 关闭其他标签 / 关闭（本机标签只有 重命名 / 关闭其他标签 / 关闭）。连接项上不放悬停按钮（和右键菜单、标签 × 重复）。
  标签的「重新连接」对还连着的会话先在后端断开旧会话（`reconnect_tab`；终端的 reconnect 只换 shell 通道，不关旧连接）。
- **标签重命名**（`topbar.rs` 的 `start_rename` / `finish_rename`）：双击标签或右键「重命名」，名字原地换成输入框（预填、全选），
  ↵ 确认、Esc 取消、点到别处 / 失焦也算确认，之后焦点回内容区。名字存在 `Session.custom_title`，只跟着这个打开的标签：
  不写库、不改保存的连接名、重启不留；原地重连、拖动排序都还在。去掉首尾空白、最多 40 个字（`groups::tab_custom_title`），
  清空或改回默认名 = 恢复默认（连接名 / 「本机」）。窗口不在前台时没有失焦事件，所以每次画顶栏还看一眼输入框丢没丢焦点（`settle_rename`）。
- **命令片段**（`snippets.rs`，库里 `snippets` 表，`config_store::snippets`）：顶栏按钮 / ⌘⇧P 打开面板，搜索、↑↓ 选、↵ 执行、⇧↵ 只填入。
  按粘贴发到终端（多行命令走括号粘贴，不会边粘边执行），执行时再补回车；发之前先发 ^E ^U 清掉命令行上敲了一半的字
  （`view::CLEAR_LINE`，`TerminalView::send_command`：收藏的 `cd`、系统页的 sudo 命令也走这里；以前敲了 `ls` 没回车再点收藏，跑的是 `lscd …`，用户 2026-12-05 报过），
  「只填入」也清（用户同日：命令片段也要一样），命令行上就是这条命令；「只填入」多行的、程序又没开括号粘贴时同粘贴先问。不在终端页会先切过去。片段可以所有服务器通用，
  也可以只属于某个连接（删连接时一起删）；新建 / 编辑里的两个选项是「所有服务器」和连接名（本机标签是「本机」），不带「仅」字。面板里的上下 / 回车 / Esc 绑在 `SnippetPanel > Input`，压过 gpui-base 输入框自己的绑定。
- **目录收藏**：按连接存在 `sshl.db` 的 `bookmarks` 表（删连接时一起删；本机标签共用 `local` 这一份）。图标一律是星星。两个入口、同一份数据：
  顶栏星星按钮 / ⌘⇧D（`favorites.rs`，在命令片段按钮右边，本机标签也有）打开面板：搜索、↑↓ 选、↵ 进入、悬停 × 删除，搜索行右端的星星收藏 / 取消当前目录。
  在终端页（和本机标签）选中 = 往终端发 `cd`（`favorites::cd_command`，文件管理跟着终端目录走），在文件管理页选中 = 文件管理直接跳过去。
  「当前目录」：本机问前台进程，文件管理页是远程栏的目录，远程终端页后台读终端目录（`file_terminal_cwd`），读到了星星才出来。
  收藏可以起名字（表里的 `name` 列，空 = 没起）：面板里悬停的铅笔把标题原地换成输入框（预填、全选），↵ / 失焦确认、Esc 取消，清空或和目录名一样 = 不起名
  （`favorites::bookmark_name`，规整同标签改名）。起了名的显示「名字 + 完整路径」，没起的「目录名 + 上一级路径」（`files::bookmark_lines`，面板和地址栏下拉共用），搜索也搜名字。
  搜索结果名字优先（`favorites::filter_bookmarks`；名字 = 列表里的标题，没起名就是目录名）：名字以第一个词开头的最前，其次名字里中的词多的，
  只在路径里中的最后（用户：搜「ct」时路径里有 projects 的几个排在 ctf 前面不对）。敲字后选中第一行，回车进的就是名字最像的。
  改名只在面板里做，地址栏下拉只显示。改名框也在 `FavoritePanel > Input` 上下文里，回车 / Esc 的动作先看是不是在改名。
  面板每次打开有个编号，后台查终端目录的结果回来时核对编号（`favorites::set_current`）：关掉再在文件管理页打开时，上一次晚到的终端目录不会盖掉现在的当前目录。
  顶栏的两个面板（命令片段、目录收藏）互斥，状态是 `Overlays::top_panel`，按钮和弹层在 `topbar.rs` 的 `panel_button`。
  文件管理里同浏览器地址栏：远程地址栏右端的星星
  一点就收藏 / 取消当前目录（实心蓝 = 已收藏，⌘D 同）；点进地址栏，下拉列出收藏（目录名 + 灰色上级路径，当前目录标蓝），
  点了过去、悬停的 × 直接删（不用先进那个目录）、↑↓ ↵ 可选，一敲字换成子目录补全。文件管理里不另放收藏按钮 / 菜单（顶栏那个星星是全局入口）。
  地址栏的两个下拉都包在 `deferred` 里画，否则会被后面的表头和文件行盖住。
- **拖放**：应用内拖动用 GPUI 的 `on_drag` / `on_drop`（连接换组排序、标签排序、文件互拖）；Finder 拖入用 `ExternalPaths`。
- **设置**：`~/.sshl/settings.json`（字号、字体、收起的分组、侧栏收起、本地栏宽度、是否显示隐藏文件、文件管理两栏的排序、选中即复制、右键粘贴、打开时新建本机终端、终端配色、界面外观、语言、连接图标、紧凑标题栏、自动检查更新、跳过的版本、窗口的大小和位置）。首次启动从旧版 WebView 的
  localStorage 迁移。设置对话框里的改动先预览（`settings::preview`），点保存才写盘，关掉不保存会还原。别处改设置（⌘B、字号、「以后再说」）用 `settings::update`：只把它自己改的几项写到磁盘上那份（`Saved`）上，
  对话框里预览着没保存的不跟着写进去。写盘先写临时文件再改名（`write_atomically`）；读的时候哪一项读不了（类型不对）只那一项回默认（`settings::parse`），
  枚举值不认识的（`Appearance` 等）用 `#[serde(other)]` 退回默认。分组改名时收起的分组跟着改名（`collapsed_after_renames`）。
  测试里 `settings::update` / `persist` 不写盘（`save` 里拦着）：测试进程的主目录就是开发机的，写了会把真的 settings.json 换掉。
- **存储**：连接与加密凭据在 `~/.sshl/sshl.db`，密钥在 `~/.sshl/master.key`（0600）；密码明文不经过界面
  （填充密码由后端解密直接写通道）。
- **无障碍**：可点击的元素给 `role` + `aria_label`（也是无头测试按名字点击的依据）。连接项鼠标双击才连，
  键盘 / 辅助功能「按下」（`on_a11y_action(Click)`）直接连。
  终端那个元素的角色是 `Role::Terminal`（macOS 上报告成 AXTextArea）并带「设置值」动作（收到的字按粘贴发进终端）：有角色，系统看到的焦点才落在终端上
  而不是窗口上，值才算可写——按住鼠标说话的听写工具（Voilà）靠这两点认出这里能输入。不要给它加文本内容（text runs）：加了会开放选区范围，
  听写工具改走无障碍直接写入、写完核对不了，字就丢了。
  还要 `main.rs` 里的 `add_focus_forwarder_to_window_class("GPUIWindow")`：GPUI 的第一响应者是它自己的视图，无障碍树（accesskit）挂在外层的内容视图上，
  系统问「焦点元素」只问到窗口；不补转发的话焦点元素永远是 AXWindow（命中测试走视图层级，不受影响，所以只测命中会漏掉这个）。
  焦点节点只在窗口是键盘窗口时才报告：验证要把窗口切到前台再用探针问 kAXFocusedUIElement。
  无障碍树是懒建的（第一次有人问才激活，那次答的是空树、没有焦点元素，之后的帧才有真树），`main.rs` 的 `warm_accessibility` 开窗后自己问一次提前激活：
  不然每次启动后头几次按住说话都落空（「时灵时不灵」）。验证要用刚启动、还没被任何探针问过的进程，第一次问就要答 AXTextArea。
- **devhook 测试口**：debug 构建、或带 `--features devhook` 的构建里才编进去（`#[cfg(any(debug_assertions, feature = "devhook"))]`），
  且要设了 `SSHL_DEV_SOCKET=/tmp/xxx.sock` 才启用（`devhook.rs`）。经 Unix 套接字注入按键（`keys ctrl-c enter` /
  `type echo hi`；`mods cmd` / `mods none` 按住 / 松开 ⌘，测快捷键角标，之后的 `click` / `move` 也带着 ⌘，测 ⌘ 悬停 / 点击链接；
  测试口开着时点链接只记日志 `open link: …`、不真的开浏览器；`press X Y` / `release X Y` 把左键按下、松开分两条发，中间会重绘一帧，
  和真实点击一样——`click` 是连着发的，「按下时就把被点的东西收掉」这类毛病它测不出来，菜单、弹层的点击要用 press / release 测），走 GPUI 完整的按键分发 + 输入法通道；无头测试终端输入用，不抢用户焦点。测 release 性能时用
  `cargo build -p sshl --release --features devhook`；`scripts/bundle.sh` 的正式构建不带这个 feature。macOS 的套接字路径上限 104 字节。
  `SSHL_DEV_DISPLAY=secondary` 把窗口开在副屏；`SSHL_DEV_SIZE=1440x880` 按这个大小开在屏幕中间、不铺满（README 截图用的就是这个尺寸，
  英文图在 `docs/screenshots/`、中文图在 `docs/screenshots/zh/`，连的是 Docker 起的演示服务器，2 倍像素，侧栏收起（⌘B，像普通终端，用户 2026-12-16 定的）；
  演示服务器的镜像和重拍步骤在 `docs/screenshots/demo/`，每套七张：terminal / find / quick-connect / files / editor / system / disk，disk 用深色外观拍、兼当深色外观的那张）。
- **Rust 后端规则**：core 不依赖界面；新增界面需求优先在 app 里做，确实要改 core 的行为（SFTP、sudo、known_hosts）
  要带测试。core 的集成测试用 `tests/fixtures-sudo.Dockerfile` 起的容器（frank 的登录 shell 是 fish，`fish_login_shell_against_real_linux`）。
  老服务器（OpenSSH 7.4：不通告上限）用 `tests/fixtures-centos7.Dockerfile`，里面只有 alice、没有 sudo：`SSHL_SFTP_IT` 指过去，
  `real_sftp` 里不靠 sudo、别的用户、句柄上限的那些跑得了（下载看 `directory_round_trip_keeps_tree_and_bytes`）。
  不用容器也能测的走 `crates/core/src/test_sshd.rs`：`local_sshd` 起一个本机自带的 /usr/sbin/sshd（换密钥、小文件下载的基准用），
  `slow_link` 在它前面加一段只加延迟的转发（数往返用）；`sftp.rs` 的 `local_server` 测试直接经管道跑 /usr/libexec/sftp-server（句柄上限照 `ulimit -n` 设）。
- **发到服务器上的命令**（`shell_command.rs`）：exec 请求由服务器上登录用户自己的 shell 解析，它可能是 fish、csh：fish 在单引号里认 `\'` `\\`，
  按 POSIX 写的引号会提前结束（文件名 `x\';id;#` 删除时会跑 `id`）；csh 在引号没配上时接着跑下一行。所以命令一律写成 POSIX sh 脚本，
  exec 时经 `shell_command::remote` 包成 `exec sh -c <词>`（`exec_capture_watching` 一处统一包，带换行的脚本编码成一行由 sh 还原；
  `exec` 让 `$PPID` 还是 sshd 会话进程，终端用户探测靠它）；脚本里的词用 `shell_command::quote`（sh / bash / zsh / dash / ksh / fish / csh 读法一样：
  `'` `\` `!` 放在单引号外加反斜杠）。发到终端里的命令（收藏的 `cd`、sudo systemctl、journalctl）也用它。别再写自己的引号函数。
  rbash 不让 `exec`，登录 shell 是 rbash 的账户发不了命令（以前也被 `2>/dev/null` 这类重定向挡着），SFTP 照常。
