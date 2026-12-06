#!/bin/sh
# Build utui from source and install the binary.
#
#   sh install.sh                  # ~/.local/bin
#   sh install.sh --system         # /usr/local/bin (sudo when needed)
#   sh install.sh --prefix ~/bin   # anywhere else
#   sh install.sh --uninstall
#
# Can be run from a source checkout or directly with:
#   curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh
# Source is downloaded as a GitHub tarball (Git is not required); compilation
# still happens locally with cargo.
#
# Runtime dependencies: yt-dlp (search, feeds, media), mpv (playback) and
# ffmpeg (downloads). Settings live in ~/.config/utui.
set -eu

BIN="utui"
PREFIX=""
SYSTEM=0
UNINSTALL=0

usage() {
    cat <<'EOF'
Usage: install.sh [--system] [--prefix DIR] [--uninstall]

  --system        install to /usr/local/bin (uses sudo when needed)
  --prefix DIR    install to DIR/bin
  --uninstall     remove the utui binary; configuration and downloads are
                  left untouched

Environment:
  UTUI_INSTALL_DIR  destination directory (default: ~/.local/bin)
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --system) SYSTEM=1 ;;
        --prefix)
            shift
            [ $# -gt 0 ] || { echo "install.sh: --prefix needs a value" >&2; exit 1; }
            PREFIX="$1"
            ;;
        --prefix=*) PREFIX="${1#*=}" ;;
        --uninstall) UNINSTALL=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "install.sh: unknown option $1" >&2; usage >&2; exit 1 ;;
    esac
    shift
done

if [ -n "$PREFIX" ]; then
    INSTALL_DIR="$PREFIX/bin"
elif [ -n "${UTUI_INSTALL_DIR:-}" ]; then
    INSTALL_DIR="$UTUI_INSTALL_DIR"
elif [ "$SYSTEM" -eq 1 ]; then
    INSTALL_DIR="/usr/local/bin"
else
    INSTALL_DIR="$HOME/.local/bin"
fi
TARGET="$INSTALL_DIR/$BIN"

remove_file() {
    if [ ! -e "$1" ] && [ ! -L "$1" ]; then
        return 0
    fi
    if [ -w "$(dirname "$1")" ]; then
        rm -f "$1"
    elif command -v sudo >/dev/null 2>&1; then
        sudo rm -f "$1"
    else
        echo "install.sh: $1 is not writable and sudo is missing" >&2
        exit 1
    fi
}

if [ "$UNINSTALL" -eq 1 ]; then
    if [ -e "$TARGET" ] || [ -L "$TARGET" ]; then
        remove_file "$TARGET"
        echo "Removed $TARGET."
    else
        echo "install.sh: $TARGET was not installed; nothing to remove."
    fi
    echo "Configuration and downloads were left untouched."
    echo "  Settings: ~/.config/utui"
    exit 0
fi

# When piped from curl, this script has no source tree beside it. Download the
# repository archive and build from a temporary directory; Git is not needed.
if [ ! -f Cargo.toml ]; then
    for tool in curl tar; do
        command -v "$tool" >/dev/null 2>&1 || {
            echo "install.sh: $tool is required to download the source" >&2
            exit 1
        }
    done
    TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/utui-install.XXXXXX")
    trap 'rm -rf "$TMP_DIR"' EXIT HUP INT TERM
    ARCHIVE="$TMP_DIR/utui.tar.gz"
    echo "Downloading Utui source..."
    curl -fsSL "https://codeload.github.com/Bell09/utui/tar.gz/refs/heads/master" -o "$ARCHIVE"
    tar -xzf "$ARCHIVE" -C "$TMP_DIR" --strip-components=1
    cd "$TMP_DIR"
else
    HERE=$(CDPATH= cd "$(dirname "$0")" && pwd)
    cd "$HERE"
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "install.sh: cargo not found; install Rust from https://rustup.rs" >&2
    exit 1
fi

for tool in yt-dlp mpv; do
    command -v "$tool" >/dev/null 2>&1 ||
        echo "warning: $tool is not installed; utui needs it at runtime" >&2
done
command -v ffmpeg >/dev/null 2>&1 ||
    echo "warning: ffmpeg is not installed; downloads need it" >&2

echo "Building utui (release)..."
cargo build --release

if [ -d "$INSTALL_DIR" ] && [ ! -w "$INSTALL_DIR" ]; then
    sudo install -Dm755 target/release/utui "$TARGET"
else
    install -Dm755 target/release/utui "$TARGET"
fi

echo "Installed $TARGET"
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) echo "Add $INSTALL_DIR to PATH to run it by name." ;;
esac
echo "Run: $BIN"
