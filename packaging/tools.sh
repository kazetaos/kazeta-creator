#! /bin/bash
# Run by build.sh in a Fedora container: collects the programs that make carts, with their libraries
# (glibc too), so they run on any distribution and give the same bytes there. ImageMagick, zlib, lz4 and
# mkfs.erofs decide the hash of every cart: check/ tells whether Fedora's still give the recorded ones.
set -euo pipefail
out=$1

packages=(ImageMagick erofs-utils innoextract cabextract 7zip-standalone-all unzip tar gzip bzip2 xz zstd xorriso)
dnf install -qy --setopt=install_weak_deps=False "${packages[@]}" file glibc-gconv-extra >&2

rm -rf "$out"
mkdir -p "$out"/{bin,libexec,lib,magick/coders,magick/config,licenses}

declare -A programs=([magick]=magick [mkfs.erofs]=mkfs.erofs [innoextract]=innoextract [cabextract]=cabextract
    [7z]=7zz [unzip]=unzip [tar]=tar [gzip]=gzip [bzip2]=bzip2 [xz]=xz [zstd]=zstd [xorriso]=xorriso)
for name in "${!programs[@]}"; do
    cp -L "$(command -v "${programs[$name]}")" "$out/libexec/$name"
done

# only the image formats icons come in: the others bring many more libraries
coders=$(echo /usr/lib64/ImageMagick-*/modules-*/coders)
for coder in icon png dib bmp jpeg webp; do
    cp "$coders/$coder".{la,so} "$out/magick/coders/"
done
cp /etc/ImageMagick-7/*.xml /usr/share/ImageMagick-7/*.xml "$out/magick/config/"
cp /usr/lib64/ImageMagick-*/config-*/*.xml "$out/magick/config/"

ldd "$out"/libexec/* "$out"/magick/coders/*.so | grep -oE '/[^ ]+\.so[^ ]*' | sort -u | grep -v "^$out" | xargs cp -L -t "$out/lib"
cp -L /lib64/ld-linux-x86-64.so.2 /lib64/libgcc_s.so.1 "$out/lib/"
# file names in zip archives are converted from their code page
cp -r /usr/lib64/gconv "$out/gconv"
mkdir "$out/locale"
cp -r /usr/lib/locale/C.utf8 "$out/locale/"

for name in "${!programs[@]}"; do
    cat > "$out/bin/$name" << 'EOF'
#! /bin/sh
# Runs the program with the libraries next to it, the same way whatever the user's language is
dir=$(dirname "$(dirname "$(readlink -f "$0")")")
export LC_ALL=C.UTF-8 LOCPATH="$dir/locale" GCONV_PATH="$dir/gconv"
EOF
    if [ "$name" = magick ]; then
        # shellcheck disable=SC2016
        echo 'export MAGICK_CODER_MODULE_PATH="$dir/magick/coders" MAGICK_CONFIGURE_PATH="$dir/magick/config"' >> "$out/bin/$name"
    fi
    echo "exec \"\$dir/lib/ld-linux-x86-64.so.2\" --library-path \"\$dir/lib\" --argv0 $name \"\$dir/libexec/$name\" \"\$@\"" >> "$out/bin/$name"
    chmod 755 "$out/bin/$name"
done

# what's included, for its licenses and sources (Fedora's source packages have the same name and version)
# shellcheck disable=SC2046
rpm -qf --qf '%{NAME} %{VERSION}-%{RELEASE} | %{LICENSE} | %{SOURCERPM}\n' "${coders}/png.so" \
    $(for p in "${programs[@]}"; do command -v "$p"; done) \
    $(find "$out/lib" -name '*.so*' -printf '/usr/lib64/%f\n') | sort -u > "$out/licenses/packages.txt"
cut -d' ' -f1 "$out/licenses/packages.txt" | sort -u | while read -r package; do
    if [ -d "/usr/share/licenses/$package" ]; then
        cp -rL "/usr/share/licenses/$package" "$out/licenses/"
    fi
done
