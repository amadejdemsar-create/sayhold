#!/bin/bash
# Builds the app for this Mac and puts it into ~/Applications. Needs Rust from https://rustup.rs.
# APP_FOLDER chooses another folder. SIGN gives codesign an identity of yours, for example SIGN="Apple Development":
# with one macOS keeps your permissions after an update, without one it asks again.
set -euo pipefail
cd "$(dirname "$0")"
from_cargo() { sed -n "s/^$1 = \"\(.*\)\"/\1/p" Cargo.toml | sed -n "${2}p"; }
id="$(from_cargo name 1)" name="$(from_cargo name 2)" version="$(from_cargo version 1)"
target="${CARGO_TARGET_DIR:-target}"
app="${APP_FOLDER:-$HOME/Applications}/$name.app"

# Compile first, so an error changes nothing.
cargo build --release --locked ${FEATURES:+--features "$FEATURES"}
mkdir -p "$app/Contents/MacOS"
sed "s/@NAME@/$name/g; s/@ID@/$id/g; s/@VERSION@/$version/g" Info.plist > "$app/Contents/Info.plist"
cp "$target/release/$name" "$app/Contents/MacOS/$name.new"
mv "$app/Contents/MacOS/$name.new" "$app/Contents/MacOS/$name"
codesign --force --sign "${SIGN:--}" "$app"
echo "$app is ready. Quit it if it runs, then open it."
