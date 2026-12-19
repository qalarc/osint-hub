#!/usr/bin/env bash
# NEXUS desktop app (offline-capable): in-process server + native window.
cd "$(dirname "$0")/../nexus" || exit 1
exec ./target/release/nexus-tauri --features desktop "$@"
