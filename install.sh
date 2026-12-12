#!/bin/sh
# Build and install Utui from the latest published GitHub release.
# Git is not required. Review this script before running it.
set -eu

BIN="utui"
PREFIX=""
SYSTEM=0
UNINSTALL=0
MIN_RUST_MAJOR=1
MIN_RUST_MINOR=86

usage() {
    cat <<'EOF'
Usage: install.sh [--system] [--prefix DIR] [--uninstall]

  --system        install to /usr/local/bin (uses sudo when needed)
  --prefix DIR    install to DIR/bin
  --uninstall     remove the utui binary; configuration and downloads stay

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
    if [ ! -e "$1" ] && [ ! -L "$1" ]; then return 0; fi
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
    exit 0
fi

# Check the minimum Rust version before attempting a build.
if ! command -v rustc >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then
    echo "Utui requires Rust/Cargo $MIN_RUST_MAJOR.$MIN_RUST_MINOR or newer." >&2
    echo "Install Rust from https://rustup.rs, then run this installer again." >&2
    exit 1
fi

RUST_VERSION=$(rustc --version | awk '{print $2}')
RUST_MAJOR=${RUST_VERSION%%.*}
RUST_REMAINDER=${RUST_VERSION#*.}
RUST_MINOR=${RUST_REMAINDER%%.*}
case "$RUST_MAJOR:$RUST_MINOR" in
    *[!0-9:]*|'':*|*:'') echo "Unable to parse rustc version: $RUST_VERSION" >&2; exit 1 ;;
esac
if [ "$RUST_MAJOR" -lt "$MIN_RUST_MAJOR" ] ||
   { [ "$RUST_MAJOR" -eq "$MIN_RUST_MAJOR" ] && [ "$RUST_MINOR" -lt "$MIN_RUST_MINOR" ]; }; then
    echo "Utui requires Rust $MIN_RUST_MAJOR.$MIN_RUST_MINOR or newer; found $RUST_VERSION." >&2
    echo "Update Rust with: rustup update stable" >&2
    exit 1
fi

# Detect a supported package manager for optional runtime dependency installation.
detect_packages() {
    PM=""
    if command -v pacman >/dev/null 2>&1; then PM=pacman
    elif command -v apt-get >/dev/null 2>&1; then PM=apt
    elif command -v dnf >/dev/null 2>&1; then PM=dnf
    elif command -v zypper >/dev/null 2>&1; then PM=zypper
    elif command -v apk >/dev/null 2>&1; then PM=apk
    elif command -v xbps-install >/dev/null 2>&1; then PM=xbps
    fi
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"
    elif command -v sudo >/dev/null 2>&1; then sudo "$@"
    else echo "Package installation requires root or sudo." >&2; return 1
    fi
}

install_packages() {
    case "$PM" in
        pacman) as_root pacman -S --needed $1 ;;
        apt) as_root apt-get update && as_root apt-get install -y $1 ;;
        dnf) as_root dnf install -y $1 ;;
        zypper) as_root zypper --non-interactive install $1 ;;
        apk) as_root apk add $1 ;;
        xbps) as_root xbps-install -S $1 ;;
        *) return 1 ;;
    esac
}

missing=""
for tool in curl tar yt-dlp mpv ffmpeg; do
    command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
done

if [ -n "$missing" ]; then
    echo "Missing runtime/download dependencies:$missing"
    detect_packages
    if [ -z "$PM" ]; then
        echo "No supported package manager found. Install the missing tools manually." >&2
        exit 1
    fi
    if [ ! -t 0 ]; then
        echo "Non-interactive install will not change your system packages." >&2
        echo "Install the missing tools manually, then rerun this script." >&2
        exit 1
    fi
    printf "Install these dependencies using $PM? [y/N] "
    read answer || answer=""
    case "$answer" in y|Y|yes|YES|Yes) ;; *) echo "Install dependencies manually, then rerun."; exit 1 ;; esac

    packages=""
    for tool in $missing; do
        case "$tool" in
            curl|tar) packages="$packages $tool" ;;
            yt-dlp) packages="$packages yt-dlp" ;;
            mpv) packages="$packages mpv" ;;
            ffmpeg) packages="$packages ffmpeg" ;;
        esac
    done
    install_packages "$packages"
    still_missing=""
    for tool in curl tar yt-dlp mpv ffmpeg; do
        command -v "$tool" >/dev/null 2>&1 || still_missing="$still_missing $tool"
    done
    if [ -n "$still_missing" ]; then
        echo "Still missing:$still_missing" >&2
        exit 1
    fi
fi

# If run from a source checkout, build that checkout. Otherwise fetch a tagged release.
if [ -f Cargo.toml ]; then
    HERE=$(CDPATH= cd "$(dirname "$0")" && pwd)
    cd "$HERE"
else
    TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/utui-install.XXXXXX")
    trap 'rm -rf "$TMP_DIR"' EXIT HUP INT TERM
    API_URL="https://api.github.com/repos/Bell09/utui/releases/latest"
    echo "Finding the latest published Utui release..."
    RELEASE_JSON=$(curl -fsSL "$API_URL") || {
        echo "Could not retrieve the latest release. Check your connection or visit https://github.com/Bell09/utui/releases." >&2
        exit 1
    }
    TAG=$(printf '%s\n' "$RELEASE_JSON" | sed -n 's/^[[:space:]]*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
    if [ -z "$TAG" ]; then
        echo "No published Utui release was found. Visit https://github.com/Bell09/utui/releases." >&2
        exit 1
    fi
    ARCHIVE="$TMP_DIR/utui.tar.gz"
    echo "Downloading Utui $TAG..."
    curl -fsSL "https://codeload.github.com/Bell09/utui/tar.gz/refs/tags/$TAG" -o "$ARCHIVE"
    tar -xzf "$ARCHIVE" -C "$TMP_DIR" --strip-components=1
    cd "$TMP_DIR"
fi

echo "Building Utui (release, locked dependencies)..."
cargo build --release --locked

mkdir -p "$INSTALL_DIR"
if [ -w "$INSTALL_DIR" ]; then
    install -m755 target/release/utui "$TARGET"
else
    as_root install -Dm755 target/release/utui "$TARGET"
fi

echo "Installed $TARGET"
if INSTALLED_VERSION=$("$TARGET" --version 2>/dev/null); then
    echo "Running: $INSTALLED_VERSION"
fi
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) echo "Add $INSTALL_DIR to PATH to run it by name." ;;
esac
echo "Run: utui"
