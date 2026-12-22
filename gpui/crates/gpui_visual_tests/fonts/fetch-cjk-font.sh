#!/usr/bin/env bash
# Downloads Noto Sans CJK SC, which the visual test scenes draw Chinese, Japanese and Korean
# text with, into fonts/noto/. At 16 MB it is too large to keep in the repository. The file
# comes unmodified from a pinned commit of https://github.com/notofonts/noto-cjk and is checked
# against its SHA-256. It is licensed under the SIL Open Font License 1.1; see noto/OFL.txt.
set -euo pipefail

commit=165c01b46ea533872e002e0785ff17e44f6d97d8
url="https://raw.githubusercontent.com/notofonts/noto-cjk/$commit/Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.otf"
sha256=2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b
target="$(dirname "$0")/noto/NotoSansCJKsc-Regular.otf"

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

if [[ -f "$target" && "$(sha256_of "$target")" == "$sha256" ]]; then
  echo "$target is up to date."
  exit 0
fi

download="$target.download"
curl --fail --silent --show-error --location --retry 3 --output "$download" "$url"
actual=$(sha256_of "$download")
if [[ "$actual" != "$sha256" ]]; then
  rm -f "$download"
  echo "error: $url has SHA-256 $actual, not $sha256." >&2
  exit 1
fi
mv "$download" "$target"
echo "Downloaded $target."
