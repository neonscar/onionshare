#!/usr/bin/env bash
# Builds the release binary; with --check, formatting, clippy and tests run first.
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo is missing, see https://rustup.rs" >&2
    exit 1
fi

case "${1:-}" in
    "") ;;
    --check)
        cargo fmt --check
        cargo clippy --all-targets -- -D warnings
        cargo test
        ;;
    *)
        echo "Usage: $0 [--check]" >&2
        exit 2
        ;;
esac

cargo build --release

# tor is only needed at runtime, so a missing one is a warning, not a failure
if ! PATH="$PATH:/usr/sbin:/usr/local/sbin" command -v tor >/dev/null 2>&1; then
    echo "Note: tor is not installed (sudo apt install tor)" >&2
fi

# Started as ./onionshare from this folder: GUI without arguments, terminal modes with them
# Copy, then rename: replacing the file in place fails while it is running ("Text file busy")
cp target/release/onionshare ./.onionshare.new
mv -f ./.onionshare.new ./onionshare
echo "Done: $(pwd)/onionshare"
