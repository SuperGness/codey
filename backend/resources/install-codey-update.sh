#!/bin/sh
set -eu
umask 077
parent_pid="$1"
archive="$2"
app_bundle="$3"
expected_size="$4"
expected_sha256="$5"
app_parent="$(dirname "$app_bundle")"
archive_parent="$(dirname "$archive")"
stage_dir=""
tmp_dir=""
backup_bundle=""
replacement_committed=0

cleanup() {
  status=$?
  trap - EXIT HUP INT TERM
  if [ "$replacement_committed" -ne 1 ] && [ -n "$backup_bundle" ] && [ -e "$backup_bundle" ]; then
    rm -rf "$app_bundle"
    /bin/mv "$backup_bundle" "$app_bundle" || exit 1
  fi
  if [ -n "$stage_dir" ]; then rm -rf "$stage_dir"; fi
  if [ -n "$tmp_dir" ]; then rm -rf "$tmp_dir"; fi
  if [ "$status" -ne 0 ]; then
    echo "Codey 更新失败，阶段为 ${phase}，退出码为 $status" >&2
  fi
  exit "$status"
}
phase=等待旧版退出
trap cleanup EXIT HUP INT TERM

while kill -0 "$parent_pid" 2>/dev/null; do
  sleep 0.2
done

phase=校验更新包
stage_dir="$(/usr/bin/mktemp -d "$archive_parent/.codey-update-stage.XXXXXX")"
staged_archive="$stage_dir/$(basename "$archive")"
/bin/mv "$archive" "$staged_archive"
/bin/chmod 400 "$staged_archive"
actual_size="$(/usr/bin/stat -f '%z' "$staged_archive")"
test "$actual_size" = "$expected_size"
actual_sha256="$(/usr/bin/shasum -a 256 "$staged_archive" | /usr/bin/awk '{print $1}')"
test "$(printf '%s' "$actual_sha256" | /usr/bin/tr '[:upper:]' '[:lower:]')" = "$(printf '%s' "$expected_sha256" | /usr/bin/tr '[:upper:]' '[:lower:]')"

# 发布包里的名字固定，用户可以重命名安装在本机的应用。
phase=解压更新包
tmp_dir="$(/usr/bin/mktemp -d "$app_parent/.codey-update.XXXXXX")"
/usr/bin/ditto -x -k "$staged_archive" "$tmp_dir/payload"
new_bundle="$tmp_dir/payload/Codey.app"
test -x "$new_bundle/Contents/MacOS/codey"
# 只检查声明内置 Olem 的应用，兼容未提供该组件的版本。
if [ -f "$new_bundle/Contents/Info.plist" ] && /usr/libexec/PlistBuddy -c 'Print :CodeyOlemVersion' "$new_bundle/Contents/Info.plist" >/dev/null 2>&1; then
  phase='检查内置 Olem'
  test -x "$new_bundle/Contents/MacOS/olem"
  for item in MacOS/olem Resources/licenses/Olem/LICENSE Resources/licenses/Olem/THIRD_PARTY_NOTICES.md; do
    test -f "$new_bundle/Contents/$item"
    test -s "$new_bundle/Contents/$item"
    test ! -L "$new_bundle/Contents/$item"
  done
fi
phase=替换应用
backup_bundle="$tmp_dir/previous.app"
/bin/mv "$app_bundle" "$backup_bundle"
/bin/mv "$new_bundle" "$app_bundle"

# open 可能把请求交给另一份 Codey。只认安装位置启动的桌面进程，
# 排除同一可执行文件带参数运行的 CLI 包装器和辅助进程。
codey_running() {
  /bin/ps -xww -o command= | /usr/bin/grep -Fqx "$app_bundle/Contents/MacOS/codey"
}

phase=启动新版
for attempt in 1 2 3 4; do
  if ! codey_running; then
    /usr/bin/open -n "$app_bundle" || echo "第 $attempt 次启动 Codey 失败" >&2
  fi
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    sleep 0.2
    if codey_running; then
      replacement_committed=1
      exit 0
    fi
  done
done
echo "未检测到新版 Codey 桌面进程，正在恢复旧版" >&2
exit 1
