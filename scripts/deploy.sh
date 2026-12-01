#!/usr/bin/env bash
# 部署 SSHL.app 到 /Applications，并自动套上自定义图标。
#
# 为什么要套自定义图标：macOS 对「bundle app 图标」走 IconServices 模板+缓存渲染，
# 在铺满边角的深色 squircle 上会泛出一圈高亮/光环，且缓存顽固。把 icon.png 设为 Finder
# 自定义图标可绕开该渲染路径，直接用原图，效果与手动「显示简介→粘贴图标」一致。
#
# 用法: scripts/bundle.sh && scripts/deploy.sh   （先产出 target/release/bundle/SSHL.app）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$ROOT/target/release/bundle/SSHL.app"
DST="/Applications/SSHL.app"
ICON="$ROOT/icon.png"
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister

# bundle.sh 最后一步是签名：中途失败的半个包核对不上，不装
[ -x "$SRC/Contents/MacOS/sshl" ] && codesign --verify --strict --deep "$SRC" 2>/dev/null \
  || { echo "✗ 构建产物没有或不完整: ${SRC}（先跑 scripts/bundle.sh）"; exit 1; }
[ -f "$ICON" ] || { echo "✗ 未找到图标: $ICON"; exit 1; }
command -v fileicon >/dev/null || { echo "✗ 缺少 fileicon（brew install fileicon）"; exit 1; }

# 新的先拷一份签好名，再退出旧的、换上：签名失败（钥匙串锁着、授权框点了拒绝）时装好的那个和正在运行的 SSHL 都不动
STAGE="$ROOT/target/release/deploy"
STAGED="$STAGE/SSHL.app"
rm -rf "$STAGE"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE"
ditto "$SRC" "$STAGED"

# 本地安装用 Developer ID 重签：ad-hoc 签名每次构建身份都变，macOS「本地网络」授权随之失效，
# 连局域网报 No route to host (os error 65)。证书从钥匙串自动查找，仓库不写证书名；
# bundle/ 下的那份不受影响。必须在套图标之前签，图标的 FinderInfo 会让 codesign 拒签。
SIGN_ID=$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application/{print $2; exit}')
if [ -n "$SIGN_ID" ]; then
  xattr -cr "$STAGED"
  source "$ROOT/scripts/sign.sh"
  sign_app "$STAGED" "$SIGN_ID" --options runtime
else
  echo "⚠ 钥匙串无 Developer ID，保持 ad-hoc 签名（重装后需重新授予本地网络权限）"
fi

# 退出正在运行的实例，避免占用（关窗只是隐藏、进程常驻，必须显式退出）
osascript -e 'quit app "SSHL"' 2>/dev/null || true
pkill -f "$DST" 2>/dev/null || true

# 先删旧 bundle 再换上新的（覆盖会让图标缓存按旧 inode 残留）
rm -rf "$DST"
mv "$STAGED" "$DST"

# 套自定义图标：先清残留再用规范 icon.png 设置
fileicon rm "$DST" 2>/dev/null || true
fileicon set "$DST" "$ICON"
# 访达工具栏按钮也套自定义图标：不然系统把它的线条图标套进一个圆角底框里，和工具栏上别的图标不一样。
# 按系统外观挑深色 / 浅色那一套（SSHL 启动后、系统切换深浅色时也会自己换，见 launchers.rs）
BUTTON_ICON=icon.icns
[ "$(defaults read -g AppleInterfaceStyle 2>/dev/null)" = Dark ] && BUTTON_ICON=icon-dark.icns
fileicon set "$DST/Contents/Helpers/Open in SSHL.app" "$ROOT/assets/finder-button/$BUTTON_ICON" >/dev/null 2>&1 || true

# 刷新 LaunchServices + Dock/Finder
touch "$DST"
"$LSREGISTER" -f "$DST"
killall Dock Finder 2>/dev/null || true

echo "✓ 已部署并套用自定义图标: $DST"
