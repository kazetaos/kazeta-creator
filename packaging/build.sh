#! /bin/bash
# Makes the AppImage, in ui/target/packaging: packaging/build.sh [version]
#   packaging/build.sh update-tools    lists Fedora's current packages in tools.lock, to build with those from then on
# Needs podman or docker. The Flatpak is made from the same files: see flatpak.sh
set -euo pipefail
version=${1:-0.0.0-dev}
here=$(dirname "$(readlink -f "$0")")
src=$(dirname "$here")
work=$src/ui/target/packaging
app=$work/AppDir

run() {
    local image=$1
    shift
    if command -v podman > /dev/null; then
        podman run --rm --security-opt label=disable -v "$src:/src:ro" -v "$work:/target" "$image" "$@"
    else
        docker run --rm -v "$src:/src:ro" -v "$work:/target" "$image" \
            sh -c '"$@"; status=$?; chown -R '"$(id -u):$(id -g)"' /target; exit $status' sh "$@"
    fi
}

download() { # url, sha256, file
    if ! echo "$2  $3" | sha256sum -c --status 2> /dev/null; then
        curl -fL -o "$3" "$1"
        echo "$2  $3" | sha256sum -c
    fi
}

mkdir -p "$work"
if [ "$version" = update-tools ]; then
    run registry.fedoraproject.org/fedora:44 /src/packaging/tools.sh /target/tools /target/tools.lock
    cp "$work/tools.lock" "$here/tools.lock"
    exit
fi
run registry.fedoraproject.org/fedora:44 /src/packaging/tools.sh /target/tools &
tools=$!
run docker.io/library/almalinux:9 env "KAZETA_CREATOR_VERSION=$version" /src/packaging/program.sh /target/kazeta-creator
wait $tools

rm -rf "$app"
install -Dm755 "$work/kazeta-creator" "$app/usr/bin/kazeta-creator"
mkdir -p "$app/usr/lib"
cp -r "$work/tools" "$app/usr/lib/kazeta-creator"
install -Dm644 "$src/contentdb.yaml" "$app/usr/share/kazeta-creator/contentdb.yaml"
install -Dm644 "$src/checksums.txt" "$app/usr/share/kazeta-creator/checksums.txt"
install -Dm644 "$src/LICENSE" "$app/usr/share/licenses/kazeta-creator/LICENSE"
install -Dm644 "$src/ui/assets/Inter-LICENSE.txt" "$app/usr/share/licenses/kazeta-creator/Inter-LICENSE.txt"
install -Dm644 "$here/org.kazeta.creator.desktop" "$app/usr/share/applications/org.kazeta.creator.desktop"
install -Dm644 "$here/org.kazeta.creator.metainfo.xml" "$app/usr/share/metainfo/org.kazeta.creator.metainfo.xml"
install -Dm644 "$src/ui/assets/icon.png" "$app/usr/share/icons/hicolor/128x128/apps/org.kazeta.creator.png"
ln -s usr/bin/kazeta-creator "$app/AppRun"
ln -s usr/share/applications/org.kazeta.creator.desktop "$app/"
ln -s usr/share/icons/hicolor/128x128/apps/org.kazeta.creator.png "$app/"
ln -s org.kazeta.creator.png "$app/.DirIcon"

download https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
    ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 "$work/appimagetool"
download https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d "$work/runtime"
chmod +x "$work/appimagetool"
image=$work/Kazeta_Creator-$version-x86_64.AppImage
ARCH=x86_64 VERSION=$version "$work/appimagetool" --appimage-extract-and-run --no-appstream \
    --runtime-file "$work/runtime" "$app" "$image.part"
# (one that is running keeps its old file)
mv "$image.part" "$image"

"$here/check.sh" "$image" --appimage-extract-and-run
echo "$image"
