#!/usr/bin/env bash
# Linux tauriScript for tauri-action, run from the project root.
set -euo pipefail

target="${1:?missing Rust target}"
shift
pnpm exec tauri "$@"
[[ "$1" == build ]] || exit 0

# Tauri 2.13 writes its own GTK and GStreamer plugins on every build. Apply
# our changes to the complete AppDir so neither plugin can re-add libwayland.
bundle="$PWD/src-tauri/target/$target/release/bundle/appimage"
appdir="$bundle/pumr.AppDir"
hook="$appdir/apprun-hooks/linuxdeploy-plugin-gtk.sh"
packer="$bundle/tools/linuxdeploy-plugin-appimage.AppImage"
version="$(node -p "require('./src-tauri/tauri.conf.json').version")"
image="$bundle/pumr_${version}_amd64.AppImage"
if [[ ! -f "$image" || ! -f "$hook" || ! -x "$packer" ]]; then
  echo "::error::Missing Tauri AppImage, GTK hook or AppImage packer in $bundle" >&2
  exit 1
fi

# Mesa needs the host's Wayland libraries to create an EGL display.
find "$appdir"/usr/lib* \( -type f -o -type l \) -name 'libwayland-*.so*' -print -delete
cat >> "$hook" <<'SH'

# PUMR: GTK chooses Wayland or X11. On NVIDIA, avoid a blank WebKit window
# unless the user has explicitly selected a backend.
if [ -z "${GDK_BACKEND:-}" ] && [ -e /proc/driver/nvidia/version ]; then
    export GDK_BACKEND=x11
fi
SH

# Reuse the same packer and bind the final updater signature to this version.
(
  unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD GITHUB_TOKEN
  ARCH="${target%%-*}" APPIMAGE_EXTRACT_AND_RUN=1 OUTPUT="$bundle/repacked.AppImage" \
    "$packer" --appdir "$appdir"
  bash src-tauri/appimage/verify.sh "$bundle/repacked.AppImage"
)
mv "$bundle/repacked.AppImage" "$image"
pnpm exec tauri signer sign --app-version "$version" "$image"
