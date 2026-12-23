#!/bin/sh
# Shared by the desktop app and the standalone installer.
set -eu
bin="$HOME/.local/bin"
root="$HOME/.local/share/lianyin"
state="$root/gui"
target="$state/lianyinctl"
entry="$root/lianyinctl"
standalone="$root/cli/lianyinctl"
owned() { [ "$(readlink "$bin/$1" 2>/dev/null || :)" = "$entry" ]; }
status() {
  if [ ! -x "$target" ] || [ ! -x "$entry" ]; then echo off
  elif owned ly; then echo both
  else echo full
  fi
}
case "$1" in
  status) status; exit ;;
  disable)
    mkdir -p "$state"
    : > "$state/disabled"
    if [ -L "$target" ]; then rm "$target"; fi
    if [ ! -x "$standalone" ]; then
      for name in ly lianyinctl; do
        if owned "$name"; then rm "$bin/$name"; fi
      done
      rm -f "$entry"
    fi
    status; exit ;;
  auto)
    if [ -f "$state/disabled" ]; then echo off; exit; fi
    if [ -x "$entry" ] && [ "$(readlink "$target" || :)" = "$2" ]; then status; exit; fi ;;
  enable) ;;
  headless) target="$standalone" ;;
  *) exit 2 ;;
esac
[ -x "$2" ]
mkdir -p "$bin" "$(dirname "$target")"
available() {
  [ ! -e "$bin/$1" ] && [ ! -L "$bin/$1" ] && ! command -v "$1" >/dev/null 2>&1
}
# Adopt the versioned link from earlier standalone installations.
link_full=yes
previous=$(readlink "$bin/lianyinctl" 2>/dev/null || :)
case "$previous" in
  "$root"/cli/*/lianyinctl) ln -sfn "$previous" "$standalone" ;;
  *)
    if ! owned lianyinctl && ! available lianyinctl; then
      # A manually extracted pair on PATH owns its command, even outside the installer layout.
      existing=${previous:-$(command -v lianyinctl || :)}
      if [ -n "$existing" ] && [ -x "${existing%/*}/lianyin-backend" ] && [ "$1" != headless ]; then
        link_full=no
      elif [ "$1" = headless ]; then
        echo "lianyinctl already exists" >&2; exit 1
      else
        echo conflict; exit
      fi
    fi ;;
esac
case ":${PATH:-}:" in
  *":$bin:"*) ;;
  *)
@@USER_PATH@@
    ;;
esac
ln -sfn "$2" "$target"
# Keep both names usable when either application is removed outside its installer.
cat > "$entry" <<'LAUNCHER'
#!/bin/sh
root="$HOME/.local/share/lianyin"
if [ -x "$root/cli/lianyinctl" ]; then exec "$root/cli/lianyinctl" "$@"; fi
exec "$root/gui/lianyinctl" "$@"
LAUNCHER
chmod +x "$entry"
if [ "$link_full" = yes ]; then ln -sfn "$entry" "$bin/lianyinctl"; fi
if available ly; then ln -s "$entry" "$bin/ly"; fi
if [ "$1" != headless ]; then
  rm -f "$state/disabled"
  status
fi
