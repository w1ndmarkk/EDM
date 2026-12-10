#!/usr/bin/env bash
# Linux: downloads the yt-dlp, ffmpeg and deno programs that get bundled into the .deb and .rpm (into Tools/linux/).
# The Windows counterpart is fetch-tools.ps1. Sources, all verified against the published SHA-256:
#   yt-dlp : https://github.com/yt-dlp/yt-dlp/releases      (yt-dlp_linux, a self-contained program)
#   ffmpeg : https://github.com/BtbN/FFmpeg-Builds/releases  (newest release branch, static linux64, GPL)
#   deno   : https://github.com/denoland/deno/releases       (deno-<arch>-unknown-linux-gnu.zip, MIT)
# Override with YTDLP_URL / FFMPEG_URL / DENO_ZIP_URL (and YTDLP_SHA256_URL / FFMPEG_SHA256_URL) to use other builds,
# e.g. an LGPL ffmpeg if you distribute builds and want to avoid the GPL obligations.
#
#   scripts/fetch-tools.sh [--force]
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tools="$root/Tools/linux"
mkdir -p "$tools"
force=0
[ "${1:-}" = "--force" ] && force=1

case "$(uname -m)" in
  x86_64)  ytdlp_name=yt-dlp_linux;         deno_arch=x86_64;  ffmpeg_arch=linux64 ;;
  aarch64) ytdlp_name=yt-dlp_linux_aarch64; deno_arch=aarch64; ffmpeg_arch=linuxarm64 ;;
  *) echo "unsupported processor: $(uname -m)" >&2; exit 1 ;;
esac

ytdlp_url="${YTDLP_URL:-https://github.com/yt-dlp/yt-dlp/releases/latest/download/$ytdlp_name}"
ytdlp_sums="${YTDLP_SHA256_URL:-https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS}"
ffmpeg_base="https://github.com/BtbN/FFmpeg-Builds/releases/latest/download"
ffmpeg_sums="${FFMPEG_SHA256_URL:-$ffmpeg_base/checksums.sha256}"
deno_url="${DENO_ZIP_URL:-https://github.com/denoland/deno/releases/latest/download/deno-$deno_arch-unknown-linux-gnu.zip}"

get() { curl -fsSL --retry 3 -o "$2" "$1"; }

# check <file> <expected sha256>
check() {
  local actual
  actual="$(sha256sum "$1" | cut -d' ' -f1)"
  if [ "$actual" != "$2" ]; then
    rm -f "$1"
    echo "checksum mismatch for $1" >&2
    exit 1
  fi
}

# expected_hash <checksum file url> <file name in it>
expected_hash() {
  local hash
  hash="$(curl -fsSL --retry 3 "$1" | awk -v n="$2" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print tolower($1); exit } }')"
  [ -n "$hash" ] || { echo "no checksum for $2 in $1" >&2; exit 1; }
  echo "$hash"
}

if [ "$force" = 1 ] || [ ! -x "$tools/yt-dlp" ]; then
  echo '-> downloading yt-dlp...'
  get "$ytdlp_url" "$tools/yt-dlp"
  check "$tools/yt-dlp" "$(expected_hash "$ytdlp_sums" "$ytdlp_name")"
  chmod 755 "$tools/yt-dlp"
fi

if [ "$force" = 1 ] || [ ! -x "$tools/ffmpeg" ]; then
  echo '-> downloading ffmpeg...'
  if [ -n "${FFMPEG_URL:-}" ]; then
    ffmpeg_url="$FFMPEG_URL"
    ffmpeg_file="$(basename "$ffmpeg_url")"
  else
    # The newest release branch (ffmpeg-n9.1-34-g0cad0744d7-linux64-gpl-9.1.tar.xz), not the daily "N-" snapshot.
    ffmpeg_file="$(curl -fsSL --retry 3 "$ffmpeg_sums" | awk '{ f = $2; sub(/^\*/, "", f); print f }' \
      | grep -E "^ffmpeg-n[0-9.]+-[^ ]*-$ffmpeg_arch-gpl-[0-9.]+\.tar\.xz$" | sort -V | tail -1)"
    [ -n "$ffmpeg_file" ] || { echo 'no ffmpeg release build found' >&2; exit 1; }
    ffmpeg_url="$ffmpeg_base/$ffmpeg_file"
  fi
  work="$(mktemp -d)"
  get "$ffmpeg_url" "$work/$ffmpeg_file"
  check "$work/$ffmpeg_file" "$(expected_hash "$ffmpeg_sums" "$ffmpeg_file")"
  tar -xJf "$work/$ffmpeg_file" -C "$work"
  found="$(find "$work" -type f -name ffmpeg -path '*/bin/*' | head -1)"
  [ -n "$found" ] || { echo 'ffmpeg not found in the archive' >&2; exit 1; }
  install -m 755 "$found" "$tools/ffmpeg"
  rm -rf "$work"
fi

if [ "$force" = 1 ] || [ ! -x "$tools/deno" ]; then
  echo '-> downloading deno...'
  work="$(mktemp -d)"
  get "$deno_url" "$work/deno.zip"
  # The checksum file is "<hash>  <name>": take the 64-hex token.
  expected="$(curl -fsSL --retry 3 "$deno_url.sha256sum" | grep -oE '[0-9a-fA-F]{64}' | head -1 | tr 'A-F' 'a-f')"
  [ -n "$expected" ] || { echo 'no checksum for deno' >&2; exit 1; }
  check "$work/deno.zip" "$expected"
  if command -v unzip >/dev/null; then
    unzip -q -o "$work/deno.zip" deno -d "$work"
  else
    python3 -m zipfile -e "$work/deno.zip" "$work"
  fi
  install -m 755 "$work/deno" "$tools/deno"
  rm -rf "$work"
fi

echo 'Tools ready:'
"$tools/yt-dlp" --version
"$tools/ffmpeg" -hide_banner -version | head -1
"$tools/deno" --version | head -1
