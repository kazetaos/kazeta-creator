#! /bin/bash
# Run by build.sh in an AlmaLinux 9 container: builds the program for glibc 2.34 and later. It uses the
# system's glibc, not the tools', as it loads the system's OpenGL driver.
set -euo pipefail
rust=1.95.0

dnf install -qy gcc >&2
export CARGO_HOME=/target/cargo RUSTUP_HOME=/target/rustup CARGO_TARGET_DIR=/target/build
if [ ! -x "$CARGO_HOME/bin/cargo" ]; then
    curl -sSf https://sh.rustup.rs | sh -s -- -qy --profile minimal --no-modify-path --default-toolchain "$rust" >&2
fi
"$CARGO_HOME/bin/cargo" "+$rust" build --release --locked --manifest-path /src/ui/Cargo.toml
install -Dm755 "$CARGO_TARGET_DIR/release/kazeta-creator" "$1"
