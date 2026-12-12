#!/usr/bin/env bash
# Regenerates the M0 synthetic fixtures (plasma + noise, photo-like entropy). Needs ImageMagick 7, Pillow.
set -euo pipefail
cd "$(dirname "$0")"
magick -size 1500x1000 -seed 7 plasma:fractal -blur 0x1 +noise Gaussian -attenuate 0.3 \
  -resize 6000x4000! -seed 3 -attenuate 0.15 +noise Gaussian base-24.png
magick base-24.png -quality 90 -sampling-factor 2x2 photo-24mp.jpg
magick base-24.png -quality 90 -sampling-factor 2x2 -interlace JPEG photo-24mp-progressive.jpg
magick base-24.png -resize 4000x3000! -quality 90 -sampling-factor 2x2 photo-12mp.jpg
magick base-24.png -resize 1920x1080! -depth 8 png-1080p.png
magick png-1080p.png -define png:bit-depth=16 -depth 16 png-1080p-16bit.png
magick base-24.png -resize 1280x853! -depth 8 floor-1280x853.png
magick floor-1280x853.png -alpha opaque BGRA:floor-1280x853.bgra
python3 -I - <<'PY'
from PIL import Image
im = Image.open("photo-12mp.jpg").transpose(Image.Transpose.ROTATE_90)
ex = Image.Exif(); ex[0x0112] = 6
im.save("photo-12mp-orient6.jpg", quality=90, subsampling=2, exif=ex.tobytes())
PY
rm base-24.png
# Engineer: ImageMagick turns chroma subsampling off at quality >= 90 unless told, which made M0's
# first fixtures 4:4:4 (cameras write 4:2:0). Refuse any JPEG fixture that is not 4:2:0.
for f in *.jpg; do
  sf=$(identify -format '%[jpeg:sampling-factor]' "$f")
  [ "$sf" = "2x2,1x1,1x1" ] || { echo "gen.sh: $f is $sf, expected 4:2:0 (2x2,1x1,1x1)" >&2; exit 1; }
done
