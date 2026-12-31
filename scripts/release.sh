#!/usr/bin/env bash
# OpenCopilet 发布脚本（macOS）——单个 .pkg，安装走 pkg、卸载走 CLI
#
# 产物：dist/OpenCopilet-<version>.pkg（唯一分发文件，无 dmg）
#   postinstall 只做安装：GUI/CLI/harness + uv + Python 依赖 + 冒烟测试
#   卸载走 GUI/CLI：opencopilet uninstall
#
# 流程：
#   1. cargo build --release
#   2. pkgbuild 打 payload（.app→/Applications，opencopilet→/usr/local/bin，
#      harness→/usr/local/share/opencopilet/harness）+ postinstall（仅安装）
#   3. productbuild 包成原生安装向导 .pkg（最终产物）
#   卸载：opencopilet uninstall（CLI）或 GUI 卸载按钮

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"

APP_NAME="OpenCopilet.app"
VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' cli/Cargo.toml | head -1)"
VERSION="${VERSION:-0.1.0}"
IDENTIFIER="com.tianruan.opencopilet"
PKG_NAME="OpenCopilet-$VERSION"

DIST="$REPO/dist"
ROOT="$DIST/payload"                 # pkgbuild 的 payload 根目录（镜像磁盘布局）
SCRIPTS="$DIST/pkg-scripts"          # pkgbuild 脚本目录
PKG_UNSIGNED="$DIST/$PKG_NAME-unsigned.pkg"
PKG="$DIST/$PKG_NAME.pkg"

step() { printf "\n\033[1;34m==> %s\033[0m\n" "$*"; }
info() { printf "    %s\n" "$*"; }
die()  { printf "\033[1;31m错误：%s\033[0m\n" "$*" >&2; exit 1; }

# 0. 清理
step "准备发布目录"
rm -rf "$DIST"
mkdir -p "$ROOT/Applications/$APP_NAME/Contents/MacOS" \
         "$ROOT/Applications/$APP_NAME/Contents/Resources" \
         "$ROOT/usr/local/bin" \
         "$ROOT/usr/local/share/opencopilet/harness" \
         "$SCRIPTS"
# 禁止 Spotlight/LaunchServices 索引 dist/ 下暂存的 payload .app，
# 否则 Finder/启动台会出现「两个 OpenCopilet」的幻影条目。
touch "$DIST/.metadata_never_index"

# 1. 编译 release
step "编译 release 二进制（cargo build --release）"
cargo build --release -p opencopilet-cli -p opencopilet-gui
CLI_BIN="$REPO/target/release/opencopilet"
GUI_BIN="$REPO/target/release/opencopilet-gui"
[ -x "$CLI_BIN" ] || die "缺少 $CLI_BIN"
[ -x "$GUI_BIN" ] || die "缺少 $GUI_BIN"

# 2. 组装 payload（最终会装到系统的位置）
step "组装 payload（/Applications、/usr/local/bin、/usr/local/share）"
# 2a. GUI .app -> /Applications/OpenCopilet.app
cp "$GUI_BIN" "$ROOT/Applications/$APP_NAME/Contents/MacOS/opencopilet-gui"
chmod 0755 "$ROOT/Applications/$APP_NAME/Contents/MacOS/opencopilet-gui"
cp "$REPO/packaging/Info.plist" "$ROOT/Applications/$APP_NAME/Contents/Info.plist"
# 应用图标 -> Contents/Resources/icon.icns（Info.plist 的 CFBundleIconFile 引用 icon）
info "复制应用图标…"
cp "$REPO/packaging/icon.icns" "$ROOT/Applications/$APP_NAME/Contents/Resources/icon.icns"
# 内置 harness（不含 .venv / 缓存，依赖由 postinstall 预装）
info "复制 GUI 内置 harness…"
mkdir -p "$ROOT/Applications/$APP_NAME/Contents/Resources"
rsync -a --exclude '.venv' --exclude '.pytest_cache' --exclude '__pycache__' --exclude '*.pyc' \
    "$REPO/harness/" "$ROOT/Applications/$APP_NAME/Contents/Resources/harness/"

# 2b. CLI -> /usr/local/bin/opencopilet
cp "$CLI_BIN" "$ROOT/usr/local/bin/opencopilet"
chmod 0755 "$ROOT/usr/local/bin/opencopilet"

# 2c. 系统 harness -> /usr/local/share/opencopilet/harness
info "复制系统 harness…"
rsync -a --exclude '.venv' --exclude '.pytest_cache' --exclude '__pycache__' --exclude '*.pyc' \
    "$REPO/harness/" "$ROOT/usr/local/share/opencopilet/harness/"

# 3. pkgbuild —— 打单机包
step "打安装包（pkgbuild）"
cp "$REPO/packaging/postinstall" "$SCRIPTS/postinstall"
chmod 0755 "$SCRIPTS/postinstall"
pkgbuild \
    --root "$ROOT" \
    --identifier "$IDENTIFIER" \
    --version "$VERSION" \
    --scripts "$SCRIPTS" \
    --install-location / \
    "$PKG_UNSIGNED"

# 4. productbuild —— 包成原生安装向导（最终产物）
step "包成分发包（productbuild）"
productbuild \
    --package "$PKG_UNSIGNED" \
    --version "$VERSION" \
    "$PKG"

# 5. 清理 payload 残留
# payload/ 是 pkgbuild 的暂存打包区，里面的 .app 是合法的 app 包结构，
# 留在 dist/ 下会被 Spotlight 索引，导致 Finder/启动台出现「两个 OpenCopilet」。
# 分发包已生成，payload 不再需要，直接删掉，确保系统里永远只有真正的
# /Applications/OpenCopilet.app。
step "清理 payload 残留"
rm -rf "$ROOT"
info "已删除暂存打包区 $ROOT"

step "完成"
echo
echo "发布产物：${PKG}（唯一分发文件，无 dmg）"
echo "大小：$(du -sh "$PKG" | awk '{print $1}')"
echo
echo "分发与用户安装/卸载："
echo "  1. 双击 $PKG_NAME.pkg，按向导 Next/Agree，输入一次管理员密码 → 自动安装"
echo "     · GUI -> /Applications/OpenCopilet.app（含内置 harness）"
echo "     · CLI -> /usr/local/bin/opencopilet"
echo "     · harness -> /usr/local/share/opencopilet/harness"
echo "     · 自动装 uv 并预装 Python 依赖，冒烟测试后完成"
echo "  2. 卸载：终端运行 opencopilet uninstall（输入管理员密码）→ 删除上面所有文件与收据"
echo "     或 GUI 设置页点“卸载”。保留用户数据 ~/.config/opencopilet"
echo "  3. 启动：双击 /Applications/OpenCopilet.app 或终端运行 opencopilet"
