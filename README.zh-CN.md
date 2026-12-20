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

- **终端**：内置 Nerd Font 图标，中文和输入法组字正常，在回滚历史里查找（⌘F），按住 ⌘ 点开链接，多套配色，命令片段（⌘⇧P）和目录收藏（⌘⇧D）
- **语音输入**：[Voilà Pro](https://voilapro.app/zh/?ref=github-sshl) 这类按住说话的工具，说的话直接输进终端
- **连接**：密码、私钥，或按 `~/.ssh/config` 和 SSH Agent 免密登录。⌘K 快速连接，掉线后按回车原地重连
- **文件管理**（⌘O）：本地 / 远程双栏，上传下载排队传。跟着终端的目录和用户走，终端里 `sudo -i` 之后也以 root 操作
- **编辑器**（⌘E）：直接改服务器上的文件，有语法高亮和「格式化文档」。⌘S 存回服务器，没有权限时可以用 sudo 保存
- **系统**（⌘P）：负载、内存、进程、监听端口、systemd 服务，磁盘占用带矩形树图；服务器和这台 Mac 都能看
- **本机终端**（⌘T）：这台 Mac 上的登录 shell。访达工具栏上的按钮和 `sshl 目录` 都能在指定的目录开一个

## 安装

从 [Releases](https://github.com/qfdk/sshl/releases/latest) 下载最新版本，解压后拖入「应用程序」。应用已签名并通过 Apple 公证；有新版本时点「更新并重启」就能升级。

连接局域网主机报 `No route to host` 时，到 系统设置 → 隐私与安全性 → 本地网络 打开 SSHL。

## 手动构建

需要 Rust（版本由 `rust-toolchain.toml` 固定）、[Zig](https://ziglang.org) 0.17 和 [Go](https://go.dev)：`brew install zig go`。

```bash
git clone https://github.com/qfdk/sshl
cd sshl
cargo run -p sshl             # 开发版
cargo test --workspace        # 测试
scripts/bundle.sh             # 构建 target/release/bundle/SSHL.app
```

## 安全

保存的密码和私钥密码用 AES-256-GCM 加密，密钥和数据库分开存放（都在 `~/.sshl` 下）。首次连接时显示主机密钥的指纹请你确认，之后密钥变了会提醒。除了你自己的服务器，SSHL 只连 GitHub（用来更新）。

## 许可证

[GNU General Public License v3.0](LICENSE)
