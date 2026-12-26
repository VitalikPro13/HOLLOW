#!/usr/bin/env bash
# Sourced by the F-Droid build scripts. `retry CMD...` for a step that only downloads: one 503
# from a package host costs a build of 25 minutes, on F-Droid's side the whole version.
retry() {
  local wait
  for wait in 10 60; do
    "$@" && return 0
    echo "retry: $1 failed, again in $wait s" >&2
    sleep "$wait"
  done
  "$@"
}
