#!/usr/bin/env bash
# Downloads the Kawai K5000W OS v4.03 update archive (k5kw403.zip) published by Kawai
# into the folder given as $1 (outside the checkout), extracts STMATE.SYS, and verifies
# its SHA-256 digest.
#
# CI uses this so the hardware silicon tests run instead of skipping. The firmware is
# never committed, cached, or uploaded: plugins load the user's own copy at run time.
set -euo pipefail

dest="${1:?usage: fetch-os-files.sh <dest-dir>}"
mkdir -p "$dest"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

url='https://www.kawai.co.uk/service/k5kw403.zip'
curl --fail --silent --show-error --location --retry 4 --retry-delay 5 \
  --user-agent 'Mozilla/5.0 (CI)' -o "$work/k5kw403.zip" "$url"

if command -v unzip >/dev/null 2>&1; then
  unzip -q -o "$work/k5kw403.zip" -d "$work/extracted"
else
  # Git Bash on Windows has no unzip; every runner has Python.
  "$(command -v python3 || command -v python)" -m zipfile -e "$work/k5kw403.zip" "$work/extracted"
fi

src="$(find "$work/extracted" -type f -iname 'STMATE.SYS' -not -path '*/__MACOSX/*' | head -n 1)"
[[ -n "$src" ]] || { echo "error: STMATE.SYS is not in k5kw403.zip" >&2; exit 1; }

expected='33974dda166498cf3e99551a4be2eb329172cd34b295cf35fd6f6663f2dd5b37'
if command -v sha256sum >/dev/null 2>&1; then
  echo "$expected  $src" | sha256sum --check --quiet -
else
  shasum -a 256 -c <<<"$expected  $src"
fi

cp "$src" "$dest/STMATE.SYS"
ls -l "$dest"
