#!/bin/sh
set -eu

: "${LOOPCRAFT_DATA_DIR:=${XDG_DATA_HOME:-$HOME/.local/share}/loopcraft-nightly}"
export LOOPCRAFT_DATA_DIR
real_bin="$(dirname "$0")/.loopcraft-nightly/loopcraft"
exec "$real_bin" "$@"
