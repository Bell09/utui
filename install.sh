#!/bin/sh
# Dependency-aware source installer for utui.
#
#   curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh
#   sh install.sh --system
#   sh install.sh --prefix ~/bin
#   sh install.sh --uninstall
#
# Downloads the source archive (Git is not required), checks build/runtime
# dependencies, offers to install missing packages, then builds locally.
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

# Detect the package manager and create package lists for missing commands.
detect_packages() {
    PM=""
    BUILD_PACKAGES=""
    RUNTIME_PACKAGES=""
    if command -v pacman >/dev/null 2>&1; then
        PM=pacman
        BUILD_PACKAGES="base-devel rust"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    elif command -v apt-get >/dev/null 2>&1; then
        PM=apt
        BUILD_PACKAGES="build-essential cargo rustc"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    elif command -v dnf >/dev/null 2>&1; then
        PM=dnf
        BUILD_PACKAGES="gcc gcc-c++ make cargo rust"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    elif command -v zypper >/dev/null 2>&1; then
        PM=zypper
        BUILD_PACKAGES="gcc gcc-c++ make cargo rust"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    elif command -v apk >/dev/null 2>&1; then
        PM=apk
        BUILD_PACKAGES="build-base cargo rust"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    elif command -v xbps-install >/dev/null 2>&1; then
        PM=xbps
        BUILD_PACKAGES="base-devel cargo rust"
        RUNTIME_PACKAGES="curl tar yt-dlp mpv ffmpeg kitty"
    fi
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        echo "install.sh: installing packages requires root or sudo" >&2
        exit 1
    fi
}

install_packages() {
    case "$PM" in
        pacman) as_root pacman -Syu --needed $1 ;;
        apt) as_root apt-get update; as_root apt-get install -y $1 ;;
        dnf) as_root dnf install -y $1 ;;
        zypper) as_root zypper --non-interactive install $1 ;;
        apk) as_root apk add $1 ;;
        xbps) as_root xbps-install -Syu $1 ;;
        *) return 1 ;;
    esac
}

# Check essential download/build tools plus the runtime tools utui uses.
missing=""
for tool in curl tar cargo rustc yt-dlp mpv ffmpeg kitty; do
    command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
done

if [ -n "$missing" ]; then
    detect_packages
    if [ -z "$PM" ]; then
        echo "Missing dependencies:$missing" >&2
        echo "No supported package manager found. Install them manually, then rerun." >&2
        exit 1
    fi

    echo "Missing dependencies:$missing"
    echo "Detected package manager: $PM"
    echo "The installer can install the required build and runtime packages."
    if [ -t 0 ]; then
        printf "Install missing dependencies now? [Y/n] "
        read answer || answer=""
        case "$answer" in
            n|N|no|NO|No) echo "Install the dependencies listed above, then rerun."; exit 1 ;;
        *) ;;
        esac
    else
        echo "Non-interactive run: attempting package installation."
    fi

    packages=""
    for tool in $missing; do
        case "$tool" in
            curl|tar) packages="$packages $tool" ;;
            cargo|rustc)
                case "$PM" in
                    pacman) packages="$packages rust" ;;
                    apt) packages="$packages cargo rustc" ;;
                    dnf|zypper) packages="$packages cargo rust" ;;
                    apk|xbps) packages="$packages cargo rust" ;;
                esac ;;
            yt-dlp) packages="$packages yt-dlp" ;;
            mpv) packages="$packages mpv" ;;
            ffmpeg) packages="$packages ffmpeg" ;;
            kitty) packages="$packages kitty" ;;
        esac
    done
    # Remove duplicate package names before invoking the package manager.
    unique_packages=""
    for package in $packages; do
        case " $unique_packages " in
            *" $package "*) ;;
            *) unique_packages="$unique_packages $package" ;;
        esac
    done
    install_packages "$unique_packages"

    still_missing=""
    for tool in curl tar cargo rustc yt-dlp mpv ffmpeg; do
        command -v "$tool" >/dev/null 2>&1 || still_missing="$still_missing $tool"
    done
    if [ -n "$still_missing" ]; then
        echo "Still missing after package installation:$still_missing" >&2
        echo "Install these manually and rerun the installer." >&2
        exit 1
    fi
fi

# When piped from curl, this script has no source tree beside it. Download the
# repository archive and build from a temporary directory; Git is not needed.
if [ ! -f Cargo.toml ]; then
    TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/utui-install.XXXXXX")
    trap 'rm -rf "$TMP_DIR"' EXIT HUP INT TERM
    ARCHIVE="$TMP_DIR/utui.tar.gz"
    echo "Downloading utui source from master..."
    curl -fsSL "https://codeload.github.com/Bell09/utui/tar.gz/refs/heads/master" -o "$ARCHIVE"
    tar -xzf "$ARCHIVE" -C "$TMP_DIR" --strip-components=1
    cd "$TMP_DIR"
else
    HERE=$(CDPATH= cd "$(dirname "$0")" && pwd)
    cd "$HERE"
fi

echo "Building utui (release)..."
cargo build --release

if [ -d "$INSTALL_DIR" ] && [ ! -w "$INSTALL_DIR" ]; then
    as_root install -Dm755 target/release/utui "$TARGET"
else
    install -Dm755 target/release/utui "$TARGET"
fi

echo "Installed $TARGET"
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) echo "Add $INSTALL_DIR to PATH to run it by name." ;;
esac
echo "Run: $BIN"
