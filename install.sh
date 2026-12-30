#!/bin/bash
# Builds the app and installs it for you alone. Needs Rust from https://rustup.rs.
# On Linux it goes into ~/.local, with an entry in the menu of your desktop. On a Mac it goes into ~/Applications, and
# APP_FOLDER chooses another folder. SIGN gives codesign an identity of yours, for example SIGN="Apple Development":
# with one macOS keeps your permissions after an update, without one it asks again.
set -euo pipefail
cd "$(dirname "$0")"
from_cargo() { sed -n "s/^$1 = \"\(.*\)\"/\1/p" Cargo.toml | sed -n "${2}p"; }
id="$(from_cargo name 1)" name="$(from_cargo name 2)" version="$(from_cargo version 1)"
target="${CARGO_TARGET_DIR:-target}"

# Compile first, so an error changes nothing.
cargo build --release --locked ${FEATURES:+--features "$FEATURES"}

if [ "$(uname)" = Linux ]; then
    program="$HOME/.local/bin/$id" entries="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    mkdir -p "$HOME/.local/bin" "$entries"
    cp "$target/release/$name" "$program.new"
    mv "$program.new" "$program"
    # Desktops know the app by this file, also when they ask you for permissions.
    printf '%s\n' '[Desktop Entry]' Type=Application "Name=$name" "Exec=$program" Icon=audio-input-microphone \
        'Comment=Hold a key, speak and let go' 'Categories=Utility;' > "$entries/local.$id.desktop"
    echo "$program is ready. Quit it if it runs, then start $name from the menu of your desktop."
    exit
fi

app="${APP_FOLDER:-$HOME/Applications}/$name.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp icon.icns "$app/Contents/Resources/icon.icns"
sed "s/@NAME@/$name/g; s/@ID@/$id/g; s/@VERSION@/$version/g" Info.plist > "$app/Contents/Info.plist"
cp "$target/release/$name" "$app/Contents/MacOS/$name.new"
mv "$app/Contents/MacOS/$name.new" "$app/Contents/MacOS/$name"
codesign --force --sign "${SIGN:--}" "$app"
echo "$app is ready. Quit it if it runs, then open it."
