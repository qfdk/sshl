# vendor/russh

crates.io 上的 russh **0.45.0** 原样拷贝，再加 `russh-manual-window.patch`（`patch -p1 -d russh`）。
由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入；russh-keys / russh-sftp 仍来自 crates.io。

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

## 升级 russh 时

重新拉对应版本源码，按 `russh-manual-window.patch` 的意图移植（0.65 的对应位置：
`session.rs` `adjust_window_size`、`client/encrypted.rs` CHANNEL_DATA 分支、`client/mod.rs`
`handle_msg`），再跑 `crates/core/src/ssh.rs` 里的 `terminal_window_against_real_sshd` 集成测试。
vendor 之后拿不到 0.45.x 的补丁版本，安全公告需自行关注。

# vendor/gpui-pre

crates.io 上的 gpui-pre **0.3.12**，只拷了库要用的（`src/`、`build.rs`、`Cargo.toml`、`docs/`、`resources/`、许可证、README；
示例 4.9MB 和 `tests/` 没拷，`Cargo.toml` 里对应的 `[[example]]` / `[[test]]` 目标删掉），再加 `gpui-pre-a11y-replay.patch`
（`patch -p1 -d gpui-pre`）。由根目录 `Cargo.toml` 的 `[patch.crates-io]` 接入：gpui-pre-platform、gpui-pre-macos、gpui-base
照旧来自 crates.io，它们依赖的 gpui-pre 都换成这一份。不算 workspace 成员（`exclude`）：它自己的单元测试要读 Zed 仓库里的字体文件，
从 crates.io 拿到的源码本来就编不过。

## 为什么要补丁

缓存视图（`Entity::cached` / `AnyView::cached`）没被通知时，GPUI 照抄它上一帧的 prepaint / paint（命中区域、鼠标监听、画面），
不再调它的 render。无障碍树却是每帧整棵重建的（`A11yNodeBuilder::begin_frame` 清空，元素在 prepaint 时把自己的节点推进去），
照抄时元素不跑，节点就没了。跟着没的还有：节点位置（`node_bounds`：系统「按下」一个没有无障碍监听的按钮时，GPUI 按它模拟鼠标点击，
SSHL 的按钮大多是这样）、节点和焦点句柄的对应（`focus_ids`，系统「聚焦」用）、焦点、`aria_active_descendant`、
无障碍动作的监听（paint 时登记、每帧开头清空）。SSHL 的无障碍一直开着（`main.rs` 的 `warm_accessibility`，给听写工具用），
所以缓存视图里只要有按钮，照抄的那一帧按钮就从树上消失；VoiceOver、听写工具、`tests/ui/shortcuts.py` 都读这棵树。0.3.14 也一样。
终端的字块（`TextBand`）里没有带角色的元素，不受影响；侧栏、顶栏全是按钮，它们也是缓存视图（`crates/app/src/cached_part.rs`，
终端出字时照抄上一帧），靠这个补丁才不从树上消失。

## 补丁内容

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

## 升级 gpui-pre 时

先看新版是不是自己重放了无障碍信息（`reuse_prepaint` / `reuse_paint`、`A11y`）。没有的话按补丁的意图移植，再跑
`cargo test -p sshl a11y_cache_tests` 和 `tests/ui/shortcuts.py`。gpui-pre 要和 gpui-pre-platform 等一起升（见 CLAUDE.md「版本钉死」）。
