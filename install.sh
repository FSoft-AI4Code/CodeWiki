#!/bin/sh
# Install the `codewiki` program on Linux or macOS from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/FSoft-AI4Code/CodeWiki/main/install.sh | sh
#
# What you can set:
#   CODEWIKI_VERSION       a release tag such as v3.0.0 (default: the latest release)
#   CODEWIKI_INSTALL_DIR   where the program goes (default: ~/.local/bin)
#   CODEWIKI_DOWNLOAD_BASE where the archives are (default: the GitHub release; for mirrors)
#
# Windows: use install.ps1. The Python version (2.x): see the `python` branch.

set -eu

REPO="FSoft-AI4Code/CodeWiki"
VERSION="${CODEWIKI_VERSION:-latest}"
INSTALL_DIR="${CODEWIKI_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
fail() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

case "$(uname -s)" in
    Linux) os="unknown-linux-gnu" ;;
    Darwin) os="apple-darwin" ;;
    *) fail "this script supports Linux and macOS (on Windows use install.ps1)" ;;
esac
case "$(uname -m)" in
    x86_64 | amd64) arch="x86_64" ;;
    aarch64 | arm64) arch="aarch64" ;;
    *) fail "no prebuilt program for $(uname -m): build from source with 'cargo install --path .'" ;;
esac

name="codewiki-$arch-$os"
archive="$name.tar.gz"
if [ -n "${CODEWIKI_DOWNLOAD_BASE:-}" ]; then
    base="$CODEWIKI_DOWNLOAD_BASE"
elif [ "$VERSION" = "latest" ]; then
    base="https://github.com/$REPO/releases/latest/download"
else
    base="https://github.com/$REPO/releases/download/$VERSION"
fi

fetch() {
    if command -v curl > /dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget > /dev/null 2>&1; then
        wget -q "$1" -O "$2"
    else
        fail "curl or wget is needed"
    fi
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

say "Downloading $base/$archive"
fetch "$base/$archive" "$tmp/$archive" || fail "could not download $base/$archive"
fetch "$base/$archive.sha256" "$tmp/$archive.sha256" || fail "could not download the checksum"

want="$(cut -d ' ' -f 1 < "$tmp/$archive.sha256")"
if command -v sha256sum > /dev/null 2>&1; then
    have="$(sha256sum "$tmp/$archive" | cut -d ' ' -f 1)"
elif command -v shasum > /dev/null 2>&1; then
    have="$(shasum -a 256 "$tmp/$archive" | cut -d ' ' -f 1)"
else
    fail "sha256sum or shasum is needed to check the download"
fi
[ -n "$want" ] && [ "$want" = "$have" ] || fail "the checksum of $archive does not match"

tar -xzf "$tmp/$archive" -C "$tmp"
mkdir -p "$INSTALL_DIR"
# Put the new file next to the old one and rename it, so a running codewiki is not cut off.
cp "$tmp/$name/codewiki" "$INSTALL_DIR/.codewiki.new"
chmod 755 "$INSTALL_DIR/.codewiki.new"
mv -f "$INSTALL_DIR/.codewiki.new" "$INSTALL_DIR/codewiki"

say "Installed $("$INSTALL_DIR/codewiki" --version) to $INSTALL_DIR/codewiki"
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) say "Add $INSTALL_DIR to your PATH to run it as 'codewiki'." ;;
esac
