#!/usr/bin/env bash
# Run every test, including real Bob builds, dmengine and X11 input, on a private
# virtual display. Input tests move the pointer and change focus, so never point
# them at your desktop display.
#
# Requires: DEFOLD_PATH (editor executable with ../packages/bob.jar), xvfb-run,
# xauth and a window manager (default: openbox). Override with WINDOW_MANAGER.
set -euo pipefail
: "${DEFOLD_PATH:?Set DEFOLD_PATH to the Defold editor executable}"
export LIBGL_ALWAYS_SOFTWARE=1 WINDOW_MANAGER="${WINDOW_MANAGER:-openbox --sm-disable}"
unset WAYLAND_DISPLAY
cd "$(dirname "$0")/.."
exec xvfb-run -a -s '-screen 0 1600x1000x24 -nolisten tcp' bash -ec '
  $WINDOW_MANAGER >/dev/null 2>&1 &
  wm=$!
  trap "kill $wm 2>/dev/null || true" EXIT
  sleep 0.6
  kill -0 "$wm"
  cargo test --locked --test stdio -- --include-ignored --test-threads=1 "$@"
' bash "$@"
