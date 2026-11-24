#!/bin/sh
set -eu

real_bin="$(dirname "$0")/.loopcraft-nightly/loopcraft"
exec "$real_bin" "$@"
