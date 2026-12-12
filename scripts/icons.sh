#!/usr/bin/env bash
# Regenerate every icon file from assets/icon.svg.
#   assets/icon.png   512px, embedded in the app (window and Dock icon)
#   assets/icon.icns  macOS app bundle icon (needs macOS's iconutil)
#   assets/icon.ico   Windows icon, PNG entries from 16 to 256px
# Run with `devbox run icons`.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

render() { resvg -w "$1" assets/icon.svg "$2"; }

render 512 assets/icon.png

for s in 16 24 32 48 64 128 256; do render "$s" "$work/ico-$s.png"; done
python3 - "$work" assets/icon.ico <<'EOF'
# An .ico is a small directory followed by the images; PNG entries are allowed.
import struct, sys
work, out = sys.argv[1], sys.argv[2]
sizes = [16, 24, 32, 48, 64, 128, 256]
images = [open(f"{work}/ico-{s}.png", "rb").read() for s in sizes]
offset = 6 + 16 * len(sizes)
header = struct.pack("<HHH", 0, 1, len(sizes))
entries = b""
for s, data in zip(sizes, images):
    dim = 0 if s == 256 else s  # 0 means 256
    entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
with open(out, "wb") as f:
    f.write(header + entries + b"".join(images))
EOF

if command -v iconutil >/dev/null; then
    set_dir="$work/icon.iconset"
    mkdir "$set_dir"
    for s in 16 32 128 256 512; do
        render "$s" "$set_dir/icon_${s}x${s}.png"
        render $((s * 2)) "$set_dir/icon_${s}x${s}@2x.png"
    done
    iconutil -c icns "$set_dir" -o assets/icon.icns
else
    echo "iconutil not found (not macOS?); left assets/icon.icns as it was" >&2
fi

ls -l assets
