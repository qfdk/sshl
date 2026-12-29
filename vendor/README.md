# vendor/russh

crates.io 上的 russh **0.45.0** 原样拷贝，再依次打 `russh-manual-window.patch`、`russh-rekey-strict-kex.patch`、
`russh-gcm-no-copy.patch`、`russh-unlocked-channel-data.patch`（都是 `patch -p1 -d russh`）。
由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入；russh-keys 仍来自 crates.io，russh-cryptovec、russh-sftp 也 vendor 了（见下面）。

## 为什么要补丁

russh 收到 CHANNEL_DATA 时**先补接收窗口**（`client/encrypted.rs` CHANNEL_DATA 分支 →
`session.rs` `adjust_window_size`：剩余低于 target/2 就补满），再把数据塞进每通道的
unbounded 队列。窗口与消费者是否读走无关，所以终端刷屏（`cat` 大文件、`yes`）时，
数据要么堆在 WebView / xterm（超 50MB 直接丢），要么堆在 russh 队列里，^C 后积压还得放完。
在 `Handler::data` 里 await 能挡住，但挡的是整条连接的读循环：同连接的 SFTP、开通道、
keepalive 全停（实测渲染端卡住时开通道 5s 超时）。上游 0.65 也一样，只是改成有界队列满了
挡整条 TCP。要只让终端通道停下，只能按通道控制窗口。

## 补丁内容（只对显式开启的通道生效，其余通道行为不变）

- `Handle::channel_open_session_manual_window(window_size)`：开 session 通道，初始接收窗口
  用这里给的值（不用 `Config::window_size`），且数据到达时不再自动补窗口。
- `Channel::grant_window(amount)`：应用消费完数据后发 CHANNEL_WINDOW_ADJUST。
  只对手动窗口、已确认的通道生效；累计不超过 u32::MAX。
- 实现：`ChannelParams.manual_window`；`Encrypted::adjust_window_size` 对其只扣不补；
  `Encrypted::{set_manual_window, grant_window}`；`ChannelMsg::GrantWindow`；
  `client::Msg::ChannelOpenSessionManualWindow`；`channel_open_generic` 增加 `window_size` 参数。

## 补丁二：OpenSSH 换密钥时不断开（`russh-rekey-strict-kex.patch`）

OpenSSH 9.6 起握手时谈好 strict kex（防 Terrapin），之后换密钥的 KEXINIT 里不再带那个标记（OpenSSH 的 PROTOCOL 1.10：
标记只在第一次的 KEXINIT 里算数）。russh 0.45 把换密钥时缺这个标记当成违反 strict kex，直接断开连接。OpenSSH 用 chacha20-poly1305 时
每 1 GiB 换一次密钥（GCM 是 64 GiB），所以一条连接（终端、文件管理、系统页共用）累计收或发过 1 GiB 就掉线。
补丁去掉 `client/encrypted.rs` 里换密钥那一支的这个检查（strict kex 照旧对整条连接生效，NEWKEYS 后序号照旧清零）。
测试：`crates/core/src/ssh.rs` 的 `a_rekey_started_by_openssh_keeps_the_connection`（本机 /usr/sbin/sshd，`RekeyLimit 1M`，两种 AEAD 各收发 4MB）。

## 补丁三：AES-GCM 解密不多拷一份（`russh-gcm-no-copy.patch`）

`cipher/gcm.rs` 的 `open` 每个包都 `vec!` 一份密文、拷进去，之后不用。删掉。

## 补丁四：通道数据不锁内存（`russh-unlocked-channel-data.patch`，配合 vendor/russh-cryptovec）

收到的 CHANNEL_DATA / EXTENDED_DATA 和要发出去的通道数据，每个包都装进一个新的 `CryptoVec`：分配时 mlock、释放时逐字节清零再 munlock。
大文件传输时这两样占客户端 CPU 的近四成（比 AES-GCM 本身还多）。数据交给 SSHL 后本来就拷进普通内存（终端、文件），锁着没有意义，
所以这三处改用 `CryptoVec::from_slice_unlocked`（不 mlock，释放时照样清零）。密钥、会话里的其他缓冲区照旧锁。
本机 1 GiB（AES-GCM）：读通道 CPU 1.7 → 1.04 秒，SFTP 下载 2.7 → 2.15 秒，上传 2.3 → 1.76 秒、650 → 840 MB/s。

## 升级 russh 时

重新拉对应版本源码，按 `russh-manual-window.patch` 的意图移植（0.65 的对应位置：
`session.rs` `adjust_window_size`、`client/encrypted.rs` CHANNEL_DATA 分支、`client/mod.rs`
`handle_msg`），再跑 `crates/core/src/ssh.rs` 里的 `terminal_window_against_real_sshd` 集成测试。
另外三个补丁看上游修了没有（换密钥的检查、gcm 的拷贝），没修的照搬，跑 `a_rekey_started_by_openssh_keeps_the_connection`。
vendor 之后拿不到 0.45.x 的补丁版本，安全公告需自行关注。

# vendor/russh-cryptovec

crates.io 上的 russh-cryptovec **0.7.3**（`Cargo.toml`、`Cargo.toml.orig`、`src/`）+ `russh-cryptovec-fast-wipe.patch`
（`patch -p1 -d russh-cryptovec`），由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入。

- 清零（释放、扩容时）原来逐字节 `write_volatile`，每秒只有 1 GB 上下，比解密还慢。Apple 平台改用 `memset_s`
  （C11 规定不许被优化掉，按 memset 的速度、向量化），别的平台照旧（`wipe`）。
- `CryptoVec::from_slice_unlocked`：不 mlock 的版本（`locked` 记着，扩容、释放时不 mlock / munlock），给 russh 补丁四用。
- 上游的 `large_resize_panics` 申请 1 TB 来测「分配失败会 panic」：Linux 上分配直接失败，macOS 却给出这么多虚拟内存，
  测试收尾时把这 1 TB 写一遍零，整台 Mac 内存耗尽（2026-12-13 跑出来过）。改成申请 4 EiB（比任何机器的地址空间都大）。

# vendor/russh-sftp

crates.io 上的 russh-sftp **2.4.0**（`src/`、`Cargo.toml`、`Cargo.toml.orig`、`LICENSE`、`README.md`；示例和基准没拷，`Cargo.toml` 里对应的
`[[example]]` / `[[bench]]` 目标删掉；上游的源码是 CRLF 行尾，这里一律转成了 LF）+ `russh-sftp-small-files.patch`
（`patch -p1 -d russh-sftp`），由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入。

## 为什么要补丁

下载很多小文件时耗时几乎全是等往返（一个文件：打开、读、再读一次才知道到头、关），要快只能同时多传几个、每个文件少等几个往返。
2.4.0 在这两头各有一处挡着：

- **句柄被当成文本**。协议里句柄是一串不透明的字节，2.4.0 按 UTF-8 文本读（`String::from_utf8_lossy`）。OpenSSH 的句柄是 4 字节的序号，
  同时开着第 129 个时是 `00 00 00 80`，不是合法的 UTF-8，被换成 U+FFFD，发回去的就不是服务器给的那个句柄，服务器答 `Failure`。
  所以同时开着的文件（和目录）到不了 129 个。上游 4.0.0 把句柄改成了字节，但那一版别的接口改动很大，读也还是一问一答。
- **读只能一问一答**。`File` 的读（`AsyncRead`）要 `&mut self`，一次只有一个 READ 在途，文件再小也要读两次（第二次才答 EOF）。

## 补丁内容

1. 句柄按字节原样来回（`protocol/handle.rs` 的 `opaque`）：`Handle.handle` 和带句柄的请求（read、write、close、readdir、fstat、fsetstat、
   fsync 扩展）都经它读写。类型还是 `String`，一个字节一个 `char`（U+0000–U+00FF），发出去时还原成原来的字节。
   用这个库写的服务端（SSHL 只在测试里有）自己造的句柄得在这些字符以内。
2. `File::read_at(&self, offset, len)`：在指定位置读一次，不动文件位置，只要 `&self`，所以几个 READ 可以同时在途；到头了回 `None`。
3. `SftpSession::limits()`：服务器通告的上限（OpenSSH 8.5 起的 `limits@openssh.com`：句柄数、一次读写的长度），没通告为 `None`。
4. `SftpSession::raw()`：底下那层按请求收发的会话（`RawSftpSession`），给一次发出好几个请求的调用方用（列目录时并着发 READDIR）。

用它们的地方都在 `crates/core/src/sftp.rs`：`download_concurrency`（同时下几个）、`first_flight`（一轮读回整个小文件）、
`read_dir_ahead`（列目录）。并发的逻辑不放进 vendor：这个库不依赖 `futures`，补丁保持最小。

测试也在 `crates/core/src/sftp.rs`，用真的 `/usr/libexec/sftp-server`：`more_than_128_files_can_be_open_at_once`（同时开 200 个文件，
去掉补丁一就失败）、`a_folder_of_small_files_downloads_intact`、`a_large_folder_is_listed_completely_and_its_handle_is_closed`。

上游自带一条编译警告（`client/rawsession.rs` 用了弃用的 `fetch_update`），同 vendor/russh 的那三条一样不改。

## 升级 russh-sftp 时

4.0.0 起句柄已经是字节（补丁一不用了）；看 `File` 有没有能并着发的定位读、`SftpSession` 给不给 limits 和底下的会话，没有的照意图移植，
再跑上面三个测试和 `SSHL_SFTP_BENCH=1 cargo test -p sshl-core --release --lib bench_small_files -- --ignored --nocapture`。
重新拉的源码先把行尾转成 LF 再打补丁。

# vendor/gpui-pre

crates.io 上的 gpui-pre **0.3.12**，只拷了库要用的（`src/`、`build.rs`、`Cargo.toml`、`docs/`、`resources/`、许可证、README；
示例 4.9MB 和 `tests/` 没拷，`Cargo.toml` 里对应的 `[[example]]` / `[[test]]` 目标删掉），再依次打两个补丁
`gpui-pre-a11y-replay.patch`、`gpui-pre-glyph-tiles.patch`（`patch -p1 -d gpui-pre`，后一个在前一个的基础上）。
由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入：gpui-pre-platform、gpui-pre-macos、gpui-base 照旧来自 crates.io，
它们依赖的 gpui-pre 都换成这一份。不算 workspace 成员（`exclude`）：它自己的单元测试要读 Zed 仓库里的字体文件，
从 crates.io 拿到的源码本来就编不过。

## 补丁一：缓存视图照抄时重放无障碍信息（`gpui-pre-a11y-replay.patch`）

### 为什么要补丁

缓存视图（`Entity::cached` / `AnyView::cached`）没被通知时，GPUI 照抄它上一帧的 prepaint / paint（命中区域、鼠标监听、画面），
不再调它的 render。无障碍树却是每帧整棵重建的（`A11yNodeBuilder::begin_frame` 清空，元素在 prepaint 时把自己的节点推进去），
照抄时元素不跑，节点就没了。跟着没的还有：节点位置（`node_bounds`：系统「按下」一个没有无障碍监听的按钮时，GPUI 按它模拟鼠标点击，
SSHL 的按钮大多是这样）、节点和焦点句柄的对应（`focus_ids`，系统「聚焦」用）、焦点、`aria_active_descendant`、
无障碍动作的监听（paint 时登记、每帧开头清空）。SSHL 的无障碍一直开着（`main.rs` 的 `warm_accessibility`，给听写工具用），
所以缓存视图里只要有按钮，照抄的那一帧按钮就从树上消失；VoiceOver、听写工具、`tests/ui/shortcuts.py` 都读这棵树。0.3.14 也一样。
终端的字块（`TextBand`）里没有带角色的元素，不受影响；侧栏、顶栏全是按钮，它们也是缓存视图（`crates/app/src/cached_part.rs`，
终端出字时照抄上一帧），靠这个补丁才不从树上消失。

### 补丁内容

- `window/a11y.rs`：画一段可能被照抄的子树之前 `A11y::mark`，画完 `A11y::capture` 记下这段加了什么（`A11yReplay`：
  挂在外面那个节点下的最外层节点、这段画完的全部节点（子节点已经挂好）、节点位置、`set_focusable` 的记录、active descendant）。
  照抄时 `A11y::replay` 原样加回去（焦点句柄正是窗口焦点的，照样报告焦点）；`A11y::reuse_action_listeners` 把这些节点的监听
  从上一帧挪过来（`begin_frame` 不再直接清空，留一帧在 `previous_action_listeners`）。`set_focusable` 多记一份顺序（`focus_log`），
  capture 才分得出哪些是这段里登记的。
- `view.rs`：缓存视图重画时 mark / capture，存在 `ViewElementState::a11y`；照抄时 replay，paint 照抄时挪监听。
  无障碍开着、记下的却是关着时画的（空的）就不照抄、重画一次（打开无障碍时 GPUI 本来就整窗重画，这里是兜底）。
- `window.rs`：延后绘制（`deferred`，顶栏的下拉面板就是）在 `prepaint_deferred_draws` 里同样 mark / capture / replay，
  记录跟着 `DeferredDraw` 走（照抄缓存视图时重建的延后绘制也带上）；`paint_deferred_draws` 照抄时挪监听。
- 测试口（只在 `test-support` 下编进去）：`Window::activate_a11y_for_tests`（测试平台不会自己打开无障碍）、
  `a11y_tree_for_tests`（上一帧发出去的树）、`a11y_action_for_tests`（发无障碍动作）。测试在 `crates/app/src/a11y_cache_tests.rs`，
  补丁的每一部分去掉都有测试失败。
- 没补：调试版记的节点来历（`record_node_info`，只用在 `debug_a11y_tree_json` 的输出里），照抄的节点在调试输出里没有来历。

GPUI 重画一个缓存视图时整棵子树都不照抄（画它的时候 `refreshing` 开着），所以照抄只发生在整个缓存视图没变的时候；
嵌套的缓存视图跟着外层的记录一起回来。

## 补丁二：一帧里画过的字形不再查第二遍（`gpui-pre-glyph-tiles.patch`）

### 为什么要补丁

`Window::paint_glyph` 每画一个字形都要：去文字系统查栅格边界（读写锁 + 哈希表）、去图集查字形的位置（互斥锁 + 哈希表，
还要先拷一份键）、把颜色换成 RGB 算亮度级别（CoreGraphics 按字的颜色加粗笔画，亮度级别是键的一部分）。终端整屏重画时每帧几千个字形，
release 实测（1900×1040、整屏滚动的动画）这三样占主线程的四分之一，比把字形放进场景本身还费。同一帧里重复的字形很多
（同一个字、同一档子像素位置、同一种颜色），查一次就够了。

### 补丁内容（只有 `window.rs`）

- `Window::glyph_tiles`：这一帧画过的字形（`RenderGlyphParams` 整个当键）→ 栅格边界和图集位置（没有像素的字形记 None）。
  `paint_glyph` 先查它，查不到才走原来的路（`Window::glyph_tile`），查到的结果记下。`draw` 开头清空：只在一帧之内用，
  不依赖「图集永远不丢字形」（macOS 的 Metal 图集现在确实不丢，换了平台或升级之后不一定）。
- `Window::glyph_dilation`：上一个字形的颜色和它的亮度级别，颜色一样就不再算（亮度级别只看颜色，跨帧也成立）。
- 测试口（只在 `test-support` 下编进去）：`painted_monochrome_sprites`（上一帧画了哪些字形，同原有的 `painted_quads`）、
  `glyph_lookups_for_tests`（上一帧走了几次原来的路）。测试在 `crates/app/src/glyph_tile_tests.rs`，用真实的 CoreText：
  同一帧里交错重复画的字形，图集位置和单独一帧画时一样，相同当且仅当字形、子像素档位、亮度级别都相同（键里少一样就失败）；
  同一帧画一百遍只查一次、下一帧再查一次（不每帧清空就失败）。

## 升级 gpui-pre 时

先看新版是不是自己重放了无障碍信息（`reuse_prepaint` / `reuse_paint`、`A11y`）、`paint_glyph` 是不是还每个字形都查一遍。
没有的话按补丁的意图移植，再跑 `cargo test -p sshl -- a11y_cache_tests glyph_tile_tests` 和 `tests/ui/shortcuts.py`。gpui-pre 要和 gpui-pre-platform 等一起升（见 CLAUDE.md「版本钉死」）。

# vendor/libghostty-vt-sys

https://github.com/uzaaft/libghostty-rs 的 `768add93c54ccdba3f5c4d8763789ab6416f3151` 里的 `crates/libghostty-vt-sys` 原样拷贝，改了三处：

- `Cargo.toml`：`*.workspace = true` 换成那个仓库里写的值（在这里它不属于那个工作区）。
- `build.rs`：取来 Ghostty 源码之后 `git apply ghostty-search-prune.patch`；记着「取好了」的文件里连补丁内容一起记，补丁变了就重取。
- 多了 `ghostty-search-prune.patch`。

由根目录 `Cargo.toml` 的 `[patch."https://github.com/uzaaft/libghostty-rs"]` 接入；`libghostty-vt` 本身仍来自那个仓库。

## 为什么要补丁（`ghostty-search-prune.patch`，改 Ghostty 的 `src/terminal/search/screen.zig`）

搜完整个历史之后，每次刷新搜索都会跑 `pruneHistory`：逐个匹配核对它所在的历史页还在不在，核对一次就从头扫一遍历史页的链表，
所以耗时是「匹配数 × 页数」。200 MB 历史（512 页）里搜一个字母，刷新一次 700ms，这期间终端线程停着。上游 main 2026-12-29 时也一样。
相邻的匹配几乎都在同一页上，补丁记住上一次核对的那一页和结果，同一页不再扫，降到 9ms。
另外，去掉匹配时原来每去一个就把后面的全往前挪一格，改成一遍扫完、留下的直接挪到位。哪些匹配留下、选中项怎么跟着变，和原来一样。

验证：Ghostty 自己的搜索测试（在打好补丁的源码目录里 `zig build test-lib-vt -Dapp-runtime=none -Dtest-filter=search`），
`cargo test -p sshl matches_on_dropped_history`，耗时看 `bench_search_in_a_long_history`。
