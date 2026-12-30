#!/bin/bash
# Double-click this file (macOS) to update TikTok Wiper and start it.
cd "$(dirname "$0")" || exit 1
echo "Updating TikTok Wiper…"
git pull --ff-only || echo "(could not update — starting the version you have)"
echo "Starting…"
exec cargo run --release
