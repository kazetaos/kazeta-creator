#! /bin/bash
# Makes the cart of check/contentdb.yaml with a built Kazeta Creator, which fails if it doesn't get its
# recorded hash: the bundled tools then write other bytes, and carts wouldn't match their recipes.
#   packaging/check.sh <program> [its first options]
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp "$here/check/contentdb.yaml" "$tmp/"
KAZETA_CREATOR_DIR=$tmp HOME=$tmp XDG_DATA_HOME=$tmp/data "$@" make -o "$tmp" check < /dev/null
