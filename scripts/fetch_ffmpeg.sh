#!/usr/bin/env bash
# fetch_ffmpeg.sh: download a pinned static ffmpeg for macOS or Linux, for local tests.
#
# Hollow bundles no ffmpeg on macOS or Linux, and this output is never bundled: it only
# lets test/video_poster_ffmpeg_test.dart run here. Source and SHA-256 come from the
# macos-arm64 / macos-x64 / linux-x64 line of third_party/ffmpeg/ffmpeg_pins.txt; a
# download with any other digest is deleted and the script fails, with no fallback.
#
# Output: vendor/ffmpeg/ffmpeg-macos-{arm64,x64} or vendor/ffmpeg/ffmpeg-linux-x64,
# plus VERSION.txt.
#
# Usage: from the repo root run `bash scripts/fetch_ffmpeg.sh`. Safe to re-run.

set -euo pipefail

REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
PINS_FILE="${REPO_ROOT}/third_party/ffmpeg/ffmpeg_pins.txt"
VENDOR_DIR="${REPO_ROOT}/vendor/ffmpeg"
TMP_DIR="$(mktemp -d -t hollow_ffmpeg.XXXXXX)"
trap 'rm -rf "${TMP_DIR}"' EXIT

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) PLATFORM="macos-arm64"; OUT_NAME="ffmpeg-macos-arm64" ;;
  Darwin/x86_64) PLATFORM="macos-x64"; OUT_NAME="ffmpeg-macos-x64" ;;
  Linux/x86_64) PLATFORM="linux-x64"; OUT_NAME="ffmpeg-linux-x64" ;;
  *)
    echo "Unsupported platform: $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

pin="$(awk -v p="${PLATFORM}" '$1 == p' "${PINS_FILE}")"
if [[ "$(printf '%s\n' "${pin}" | grep -c .)" != "1" ]]; then
  echo "expected exactly one '${PLATFORM} <sha256> <url>' line in ${PINS_FILE}" >&2
  exit 1
fi
read -r _ SHA256 URL EXTRA <<<"${pin}"
if [[ ! "${SHA256}" =~ ^[0-9a-f]{64}$ || "${URL}" != https://* || -n "${EXTRA:-}" ]]; then
  echo "malformed ${PLATFORM} line in ${PINS_FILE}" >&2
  exit 1
fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

mkdir -p "${VENDOR_DIR}"
echo "==> Hollow ffmpeg fetcher (${PLATFORM}, local tests only)"
echo "    Source: ${URL}"
echo "    Pin:    ${SHA256}"

ARCHIVE="${TMP_DIR}/ffmpeg.zip"
curl -fL --proto '=https' --retry 3 --retry-delay 2 -o "${ARCHIVE}" "${URL}"
GOT="$(sha256_of "${ARCHIVE}")"
if [[ "${GOT}" != "${SHA256}" ]]; then
  echo "downloaded archive has sha256 ${GOT}, not the pinned ${SHA256}; refusing it" >&2
  exit 1
fi
echo "    sha256 verified"

# Only the one entry named ffmpeg leaves the verified archive.
mkdir -p "${TMP_DIR}/extract"
unzip -q -j "${ARCHIVE}" ffmpeg -d "${TMP_DIR}/extract"
FFMPEG_BIN="${TMP_DIR}/extract/ffmpeg"
if [[ ! -f "${FFMPEG_BIN}" ]]; then
  echo "the pinned archive holds no ffmpeg entry" >&2
  exit 1
fi

cp "${FFMPEG_BIN}" "${VENDOR_DIR}/${OUT_NAME}"
chmod +x "${VENDOR_DIR}/${OUT_NAME}"

{
  echo "Source: ${URL}"
  echo "SHA-256 (archive): ${SHA256}"
  echo "Version: $("${VENDOR_DIR}/${OUT_NAME}" -version | head -n1)"
  echo "Use: local tests only, never bundled"
} > "${VENDOR_DIR}/VERSION.txt"

echo "==> Done. ${VENDOR_DIR}/${OUT_NAME}"
