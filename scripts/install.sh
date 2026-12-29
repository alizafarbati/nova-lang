#!/bin/sh
# One-command POSIX installer for Nova (Linux x86_64, macOS arm64, or --from-source).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.sh | sh
#   ./scripts/install.sh --from-source
#   ./scripts/install.sh --local ./target/release/nova --install-dir /tmp/nova_bin --no-path

set -eu

REPO="alizafarbati/nova-lang"
INSTALL_DIR="${NOVA_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="latest"
LOCAL_PATH=""
FROM_SOURCE=0
NO_PATH=0
DRY_RUN=0

while [ $# -gt 0 ]; do
    case "$1" in
        --install-dir) INSTALL_DIR="$2"; shift 2 ;;
        --version)     VERSION="$2"; shift 2 ;;
        --local)       LOCAL_PATH="$2"; shift 2 ;;
        --from-source) FROM_SOURCE=1; shift ;;
        --no-path)     NO_PATH=1; shift ;;
        --dry-run)     DRY_RUN=1; shift ;;
        -h|--help)
            echo "usage: install.sh [--install-dir DIR] [--version TAG] [--local PATH] [--from-source] [--no-path] [--dry-run]"
            exit 0
            ;;
        *)
            echo "error: unknown flag '$1'" >&2
            exit 1
            ;;
    esac
done

OS="$(uname -s)"
ARCH="$(uname -m)"
ASSET=""
case "$OS/$ARCH" in
    Linux/x86_64|Linux/amd64) ASSET="nova-linux-x64" ;;
    Darwin/arm64)             ASSET="nova-macos-arm64" ;;
    *)
        if [ -z "$LOCAL_PATH" ] && [ "$FROM_SOURCE" -eq 0 ]; then
            echo "error: no prebuilt release binary for $OS/$ARCH." >&2
            echo "Install from source instead: cargo install --git https://github.com/$REPO.git" >&2
            exit 1
        fi
        ;;
esac

DEST="$INSTALL_DIR/nova"
if [ "$VERSION" = "latest" ]; then
    BASE_URL="https://github.com/$REPO/releases/latest/download"
else
    BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "[dry-run] install dir: $INSTALL_DIR"
    echo "[dry-run] destination: $DEST"
    if [ -n "$LOCAL_PATH" ]; then
        echo "[dry-run] source: local file '$LOCAL_PATH'"
    elif [ "$FROM_SOURCE" -eq 1 ]; then
        echo "[dry-run] source: cargo build --release"
    else
        echo "[dry-run] source: $BASE_URL/$ASSET"
    fi
    exit 0
fi

TMPDIR_WORK="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_WORK"' EXIT
STAGED="$TMPDIR_WORK/nova"

if [ -n "$LOCAL_PATH" ]; then
    [ -f "$LOCAL_PATH" ] || { echo "error: --local file not found: $LOCAL_PATH" >&2; exit 1; }
    cp "$LOCAL_PATH" "$STAGED"
elif [ "$FROM_SOURCE" -eq 1 ]; then
    command -v cargo >/dev/null 2>&1 || { echo "error: cargo not found on PATH (https://rustup.rs)" >&2; exit 1; }
    cargo build --release
    cp target/release/nova "$STAGED"
else
    echo "Downloading $BASE_URL/$ASSET ..."
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$BASE_URL/$ASSET" -o "$STAGED"
        curl -fsSL "$BASE_URL/SHA256SUMS.txt" -o "$TMPDIR_WORK/SHA256SUMS.txt" 2>/dev/null || true
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$STAGED" "$BASE_URL/$ASSET"
        wget -qO "$TMPDIR_WORK/SHA256SUMS.txt" "$BASE_URL/SHA256SUMS.txt" 2>/dev/null || true
    else
        echo "error: curl or wget is required" >&2
        exit 1
    fi

    if [ -s "$TMPDIR_WORK/SHA256SUMS.txt" ]; then
        EXPECTED="$(awk -v a="$ASSET" '$2 == a || $2 == "*"a { print tolower($1); exit }' "$TMPDIR_WORK/SHA256SUMS.txt")"
        if [ -n "$EXPECTED" ]; then
            if command -v sha256sum >/dev/null 2>&1; then
                ACTUAL="$(sha256sum "$STAGED" | awk '{ print tolower($1) }')"
            elif command -v shasum >/dev/null 2>&1; then
                ACTUAL="$(shasum -a 256 "$STAGED" | awk '{ print tolower($1) }')"
            else
                ACTUAL=""
            fi
            if [ -n "$ACTUAL" ] && [ "$ACTUAL" != "$EXPECTED" ]; then
                echo "error: SHA-256 mismatch for $ASSET (expected $EXPECTED, got $ACTUAL)" >&2
                exit 1
            fi
            [ -n "$ACTUAL" ] && echo "SHA-256 verified: $ACTUAL"
        fi
    else
        echo "warning: SHA256SUMS.txt not available for this release; skipping checksum verification." >&2
    fi
fi

chmod +x "$STAGED"
mkdir -p "$INSTALL_DIR"
mv "$STAGED" "$DEST"
VER_OUT="$("$DEST" --version)"
echo "Installed $VER_OUT -> $DEST"

if [ "$NO_PATH" -eq 0 ]; then
    case ":$PATH:" in
        *":$INSTALL_DIR:"*) ;;
        *) echo "Add to PATH: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
    esac
fi
echo "Run 'nova doctor' to verify your setup, or 'nova new hello' to start a project."
