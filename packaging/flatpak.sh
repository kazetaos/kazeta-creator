#! /bin/bash
# Makes the Flatpak from the files build.sh collected: packaging/flatpak.sh [version]
# Needs flatpak with org.freedesktop.Platform//26.08 installed
set -euo pipefail
version=${1:-0.0.0-dev}
id=org.kazeta.creator
runtime=26.08
work=$(dirname "$(dirname "$(readlink -f "$0")")")/ui/target/packaging
dir=$work/flatpak

rm -rf "$dir"
# nothing is compiled here, so the platform does as SDK
flatpak build-init "$dir" $id org.freedesktop.Platform org.freedesktop.Platform $runtime
cp -r "$work"/AppDir/usr/* "$dir/files/"
# steamcmd is a 32-bit program
mkdir -p "$dir/files/lib/i386-linux-gnu"
i386=org.freedesktop.Platform.Compat.i386

# - home, media: games of Steam and Heroic, carts for Kazeta, SD cards and drives
# - all devices: disc drives, to burn discs (and the graphics card)
# - FileManager1: selects files in the file manager
# - Flatpak: runs the system's Kazeta (Play) and pkexec (DLC is mounted on its base game)
options=(
    --command=kazeta-creator
    --share=network --share=ipc --socket=wayland --socket=fallback-x11 --device=all
    --filesystem=home --filesystem=/run/media --filesystem=/media --filesystem=/mnt
    --system-talk-name=org.freedesktop.UDisks2 --talk-name=org.freedesktop.Flatpak
    --talk-name=org.freedesktop.FileManager1
    --allow=multiarch
    "--extension=$i386=directory=lib/i386-linux-gnu" "--extension=$i386=version=$runtime"
)
flatpak build-finish "$dir" "${options[@]}"
flatpak build-export "$work/flatpak-repo" "$dir"
bundle=$work/Kazeta_Creator-$version-x86_64.flatpak
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo "$work/flatpak-repo" "$bundle" $id
echo "$bundle"
