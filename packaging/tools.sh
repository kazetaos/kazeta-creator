#! /bin/bash
# Run by build.sh in a Fedora container: collects the programs that make carts, with their libraries
# (glibc too), so they run on any distribution and give the same bytes there. ImageMagick, zlib, lz4 and
# mkfs.erofs decide the hash of every cart, so all come from the exact packages listed in tools.lock,
# whatever Fedora's repositories and the container have now.
#   tools.sh <directory>             collect them there
#   tools.sh <directory> <lock>      the same with Fedora's current packages, and list those in a new lock file
set -euo pipefail
out=$1
new_lock=${2:-}
lock=$(dirname "$(readlink -f "$0")")/tools.lock
# Fedora's build server keeps old packages, unlike the repositories
koji=https://kojipkgs.fedoraproject.org/packages
cache=/target/rpms
root=$(mktemp -d)
mkdir -p "$cache"

download() { # sha256, path on the server
    local file=$cache/${2##*/}
    if ! echo "$1  $file" | sha256sum -c --status 2> /dev/null; then
        curl -fsSL --retry 3 -o "$file" "$koji/$2"
        echo "$1  $file" | sha256sum -c --quiet
    fi
}

if [ -n "$new_lock" ]; then
    packages=(ImageMagick erofs-utils innoextract cabextract 7zip-standalone-all unzip tar gzip bzip2 xz zstd xorriso)
    dnf install -qy --installroot="$root" --use-host-config --setopt=install_weak_deps=False \
        "${packages[@]}" glibc-gconv-extra >&2
else
    rpms=()
    filesystem=
    while read -r sum path; do
        download "$sum" "$path"
        case $path in
            filesystem/*) filesystem=$cache/${path##*/} ;;
            *) rpms+=("$cache/${path##*/}") ;;
        esac
    done < "$lock"
    # `filesystem` first: it has the links from /lib64 to /usr/lib64. (The rest of Fedora that these need isn't there,
    # as only their files are copied)
    for packages in "$filesystem" "${rpms[*]}"; do
        # shellcheck disable=SC2086
        rpm --root "$root" -i --nodeps --noscripts --nosignature $packages >&2
    done
fi

rm -rf "$out"
mkdir -p "$out"/{bin,libexec,lib,magick/coders,magick/config,licenses}

declare -A programs=([magick]=magick [mkfs.erofs]=mkfs.erofs [innoextract]=innoextract [cabextract]=cabextract
    [7z]=7zz [unzip]=unzip [tar]=tar [gzip]=gzip [bzip2]=bzip2 [xz]=xz [zstd]=zstd [xorriso]=xorriso)
for name in "${!programs[@]}"; do
    cp -L "$root/usr/bin/${programs[$name]}" "$out/libexec/$name"
done

# only the image formats icons come in: the others bring many more libraries
coders=$(echo "$root"/usr/lib64/ImageMagick-*/modules-*/coders)
for coder in icon png dib bmp jpeg webp; do
    cp "$coders/$coder".{la,so} "$out/magick/coders/"
done
cp "$root"/etc/ImageMagick-7/*.xml "$root"/usr/share/ImageMagick-7/*.xml "$out/magick/config/"
cp "$root"/usr/lib64/ImageMagick-*/config-*/*.xml "$out/magick/config/"

for file in "$out"/libexec/* "$out"/magick/coders/*.so; do
    # (as ldd does, with the packages' libraries instead of the container's)
    "$root/usr/lib64/ld-linux-x86-64.so.2" --library-path "$root/usr/lib64" --list "$file"
done > "$root/libraries"
if grep 'not found' "$root/libraries" >&2; then
    exit 1
fi
grep -oE "$root/[^ ]+\.so[^ ]*" "$root/libraries" | sort -u | xargs cp -L -t "$out/lib"
cp -L "$root"/usr/lib64/{ld-linux-x86-64.so.2,libgcc_s.so.1} "$out/lib/"
# file names in zip archives are converted from their code page
cp -r "$root/usr/lib64/gconv" "$out/gconv"
mkdir "$out/locale"
cp -r "$root/usr/lib/locale/C.utf8" "$out/locale/"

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
owners() { # rpm's query format
    # shellcheck disable=SC2046
    rpm --root "$root" -qf --qf "$1" "${coders#"$root"}/png.so" /etc/ImageMagick-7/policy.xml \
        $(printf '/usr/bin/%s\n' "${programs[@]}") \
        $(find "$out/lib" -name '*.so*' -printf '/usr/lib64/%f\n') \
        $(find "$out/gconv" -type f -printf '/usr/lib64/gconv/%P\n') \
        /usr/lib/locale/C.utf8/LC_CTYPE | sort -u
}
owners '%{NAME} %{VERSION}-%{RELEASE} | %{LICENSE} | %{SOURCERPM}\n' > "$out/licenses/packages.txt"
cut -d' ' -f1 "$out/licenses/packages.txt" | sort -u | while read -r package; do
    if [ -d "$root/usr/share/licenses/$package" ]; then
        cp -rL "$root/usr/share/licenses/$package" "$out/licenses/"
    fi
done

if [ -n "$new_lock" ]; then
    { owners '%{SOURCERPM} %{ARCH} %{NAME}-%{VERSION}-%{RELEASE} %{SHA256HEADER}\n'
      rpm --root "$root" -q --qf '%{SOURCERPM} %{ARCH} %{NAME}-%{VERSION}-%{RELEASE} %{SHA256HEADER}\n' filesystem
    } | sort -u | while read -r source arch package header; do
        source=${source%.src.rpm}
        release=${source##*-} source=${source%-*}
        path=${source%-*}/${source##*-}/$release/$arch/$package.$arch.rpm
        file=$cache/$package.$arch.rpm
        curl -fsSL --retry 3 -o "$file" "$koji/$path"
        # the server's files aren't signed, but dnf checked the signature of the same package
        if [ "$(rpm -qp --nosignature --qf '%{SHA256HEADER}' "$file")" != "$header" ]; then
            echo "$path isn't the package of Fedora's repositories" >&2
            exit 1
        fi
        echo "$(sha256sum "$file" | cut -d' ' -f1) $path"
    done > "$new_lock"
fi
rm -rf "$root"
