#!/bin/sh
# hexing-unit installer for Linux and macOS (binary + bundled C-ABI v3 plugins)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/izo0x90/hexing-unit/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/izo0x90/hexing-unit/main/install.sh | sh -s -- --version v0.1.0

set -eu

REPO="${HEXING_REPO:-izo0x90/hexing-unit}"
VERSION="${HEXING_VERSION:-}"
PREFIX=""
BIN_DIR="${HEXING_INSTALL_DIR:-}"
PLUGIN_DIR="${HEXING_PLUGIN_DIR:-}"
INSTALL_BIN=1
INSTALL_PLUGINS=1
LOCAL_ARCHIVE=""
SKIP_CHECKSUM=0

usage() {
    cat <<'EOF'
hexing-unit installer (Linux & macOS)

USAGE:
    install.sh [OPTIONS]

OPTIONS:
    -v, --version <TAG>      Install a specific release tag (e.g., v0.1.0). Default: latest
        --prefix <DIR>       Install binary to <DIR>/bin and plugins to <DIR>/lib/hexing-unit/plugins
        --bin-dir <DIR>      Install binary to <DIR> (default: $HOME/.local/bin or $HEXING_INSTALL_DIR)
        --plugin-dir <DIR>   Install plugins to <DIR> (default: $XDG_DATA_HOME/hexing-unit/plugins)
        --no-plugins         Install only the hexing-unit binary (skip C-ABI plugins)
        --plugins-only       Install/update only the bundled C-ABI plugins
        --archive <PATH>     Install from a local release .tar.gz archive instead of downloading
        --skip-checksum      Skip SHA-256 verification (for local archives without SHA256SUMS.txt)
    -h, --help               Show this help message
EOF
}

say() {
    printf 'hexing-unit: %s\n' "$*"
}

die() {
    printf 'hexing-unit: error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        -v|--version)
            [ "$#" -ge 2 ] || die "--version requires a value"
            VERSION="$2"
            shift 2
            ;;
        --prefix)
            [ "$#" -ge 2 ] || die "--prefix requires a value"
            PREFIX="$2"
            shift 2
            ;;
        --bin-dir)
            [ "$#" -ge 2 ] || die "--bin-dir requires a value"
            BIN_DIR="$2"
            shift 2
            ;;
        --plugin-dir)
            [ "$#" -ge 2 ] || die "--plugin-dir requires a value"
            PLUGIN_DIR="$2"
            shift 2
            ;;
        --no-plugins)
            INSTALL_PLUGINS=0
            shift
            ;;
        --plugins-only)
            INSTALL_BIN=0
            shift
            ;;
        --archive)
            [ "$#" -ge 2 ] || die "--archive requires a path"
            LOCAL_ARCHIVE="$2"
            shift 2
            ;;
        --skip-checksum)
            SKIP_CHECKSUM=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown option: $1 (run with --help for usage)"
            ;;
    esac
done

if [ "$INSTALL_BIN" -eq 0 ] && [ "$INSTALL_PLUGINS" -eq 0 ]; then
    die "cannot combine --no-plugins and --plugins-only"
fi

if [ -n "$PREFIX" ]; then
    [ -n "$BIN_DIR" ] || BIN_DIR="${PREFIX%/}/bin"
    [ -n "$PLUGIN_DIR" ] || PLUGIN_DIR="${PREFIX%/}/lib/hexing-unit/plugins"
else
    [ -n "$BIN_DIR" ] || BIN_DIR="${HOME}/.local/bin"
    if [ -z "$PLUGIN_DIR" ]; then
        if [ -n "${XDG_DATA_HOME:-}" ]; then
            PLUGIN_DIR="${XDG_DATA_HOME%/}/hexing-unit/plugins"
        else
            PLUGIN_DIR="${HOME}/.local/share/hexing-unit/plugins"
        fi
    fi
fi

detect_target() {
    OS="$(uname -s)"
    ARCH="$(uname -m)"

    case "$OS" in
        Linux)  OS_TRIPLE="unknown-linux-gnu" ;;
        Darwin) OS_TRIPLE="apple-darwin" ;;
        *)      die "unsupported operating system: $OS (Linux and macOS are supported)" ;;
    esac

    case "$ARCH" in
        x86_64|amd64)  ARCH_TRIPLE="x86_64" ;;
        aarch64|arm64) ARCH_TRIPLE="aarch64" ;;
        *)             die "unsupported architecture: $ARCH (x86_64 and arm64/aarch64 are supported)" ;;
    esac

    printf '%s-%s' "$ARCH_TRIPLE" "$OS_TRIPLE"
}

resolve_latest_version() {
    URL="https://github.com/${REPO}/releases/latest"
    FINAL_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "$URL" 2>/dev/null || true)"
    TAG="${FINAL_URL##*/}"
    case "$TAG" in
        v*)
            printf '%s' "$TAG"
            return 0
            ;;
    esac

    API_JSON="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" 2>/dev/null || true)"
    TAG="$(printf '%s\n' "$API_JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    [ -n "$TAG" ] || die "failed to determine latest release for ${REPO}; pass --version vX.Y.Z or build from source"
    printf '%s' "$TAG"
}

verify_sha256() {
    ARCHIVE_FILE="$1"
    ARCHIVE_NAME="$2"
    SUMS_FILE="$3"

    EXPECTED="$(awk -v name="$ARCHIVE_NAME" '$2 == name || $2 == ("*" name) { print $1; exit }' "$SUMS_FILE")"
    [ -n "$EXPECTED" ] || die "checksum entry not found for ${ARCHIVE_NAME} in SHA256SUMS.txt"

    if command -v sha256sum >/dev/null 2>&1; then
        ACTUAL="$(sha256sum "$ARCHIVE_FILE" | awk '{ print $1 }')"
    elif command -v shasum >/dev/null 2>&1; then
        ACTUAL="$(shasum -a 256 "$ARCHIVE_FILE" | awk '{ print $1 }')"
    else
        say "warning: neither sha256sum nor shasum found; skipping checksum verification"
        return 0
    fi

    if [ "$ACTUAL" != "$EXPECTED" ]; then
        die "SHA-256 mismatch for ${ARCHIVE_NAME} (expected ${EXPECTED}, got ${ACTUAL})"
    fi
    say "verified SHA-256 checksum"
}

need_cmd tar
need_cmd uname
need_cmd mktemp

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

if [ -n "$LOCAL_ARCHIVE" ]; then
    [ -f "$LOCAL_ARCHIVE" ] || die "local archive not found: $LOCAL_ARCHIVE"
    ARCHIVE_PATH="$LOCAL_ARCHIVE"
    if [ "$SKIP_CHECKSUM" -eq 0 ]; then
        SUMS_CANDIDATE="$(dirname "$LOCAL_ARCHIVE")/SHA256SUMS.txt"
        if [ -f "$SUMS_CANDIDATE" ]; then
            verify_sha256 "$ARCHIVE_PATH" "$(basename "$LOCAL_ARCHIVE")" "$SUMS_CANDIDATE"
        fi
    fi
else
    need_cmd curl
    TARGET="$(detect_target)"
    if [ -z "$VERSION" ]; then
        say "resolving latest release from github.com/${REPO}..."
        VERSION="$(resolve_latest_version)"
    fi
    case "$VERSION" in
        v*) ;;
        *)  VERSION="v${VERSION}" ;;
    esac

    ARCHIVE_NAME="hexing-unit-${VERSION}-${TARGET}.tar.gz"
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
    ARCHIVE_PATH="${TMP_DIR}/${ARCHIVE_NAME}"
    SUMS_PATH="${TMP_DIR}/SHA256SUMS.txt"

    say "downloading ${ARCHIVE_NAME}..."
    curl -fsSL "${BASE_URL}/${ARCHIVE_NAME}" -o "$ARCHIVE_PATH" \
        || die "download failed: ${BASE_URL}/${ARCHIVE_NAME}"

    if [ "$SKIP_CHECKSUM" -eq 0 ]; then
        curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "$SUMS_PATH" \
            || die "failed to download SHA256SUMS.txt for ${VERSION}"
        verify_sha256 "$ARCHIVE_PATH" "$ARCHIVE_NAME" "$SUMS_PATH"
    fi
fi

EXTRACT_DIR="${TMP_DIR}/extract"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"

# Locate unpacked root directory containing hexing-unit or plugins/
SRC_ROOT=""
for candidate in "$EXTRACT_DIR" "$EXTRACT_DIR"/*; do
    if [ -f "${candidate}/hexing-unit" ] || [ -d "${candidate}/plugins" ]; then
        SRC_ROOT="$candidate"
        break
    fi
done
[ -n "$SRC_ROOT" ] || die "unexpected archive structure: missing hexing-unit binary and plugins/"

if [ "$INSTALL_BIN" -eq 1 ]; then
    [ -f "${SRC_ROOT}/hexing-unit" ] || die "archive missing hexing-unit binary"
    mkdir -p "$BIN_DIR"
    cp "${SRC_ROOT}/hexing-unit" "${BIN_DIR}/hexing-unit.tmp.$$"
    chmod 755 "${BIN_DIR}/hexing-unit.tmp.$$"
    mv "${BIN_DIR}/hexing-unit.tmp.$$" "${BIN_DIR}/hexing-unit"
    say "installed binary -> ${BIN_DIR}/hexing-unit"
fi

if [ "$INSTALL_PLUGINS" -eq 1 ]; then
    if [ -d "${SRC_ROOT}/plugins" ]; then
        mkdir -p "$PLUGIN_DIR"
        PLUGIN_COUNT=0
        for plugin in "${SRC_ROOT}/plugins"/*.so "${SRC_ROOT}/plugins"/*.dylib; do
            [ -f "$plugin" ] || continue
            PNAME="$(basename "$plugin")"
            cp "$plugin" "${PLUGIN_DIR}/${PNAME}.tmp.$$"
            chmod 755 "${PLUGIN_DIR}/${PNAME}.tmp.$$"
            mv "${PLUGIN_DIR}/${PNAME}.tmp.$$" "${PLUGIN_DIR}/${PNAME}"
            PLUGIN_COUNT=$((PLUGIN_COUNT + 1))
        done
        say "installed ${PLUGIN_COUNT} plugin(s) -> ${PLUGIN_DIR}"
    else
        say "warning: archive does not contain a plugins/ directory"
    fi
fi

if [ "$INSTALL_BIN" -eq 1 ]; then
    case ":${PATH}:" in
        *":${BIN_DIR}:"*) ;;
        *)
            say "note: ${BIN_DIR} is not in your PATH. Add it with:"
            printf '  export PATH="%s:$PATH"\n' "$BIN_DIR"
            ;;
    esac
fi

say "done! Run 'hexing-unit plugins' to verify loaded C-ABI plugins."
