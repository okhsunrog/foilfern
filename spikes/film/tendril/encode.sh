#!/usr/bin/env bash
# R is the output directory and F holds the original schematic.
set -euo pipefail
cd "$(dirname "$0")"
export OPENBLAS_NUM_THREADS=1
uv run --locked python compose.py |
    ffmpeg -loglevel error -y -f rawvideo -pixel_format rgb24 -video_size 1920x1080 \
        -framerate 30 -i pipe:0 -i "$R/mix.wav" -map 0:v -map 1:a \
        -vf 'scale=out_color_matrix=bt709:out_range=tv,format=yuv420p' \
        -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
        -c:v libx264 -preset fast -crf 16 -c:a aac -b:a 256k -movflags +faststart \
        -metadata title="Foilfern — Spec in. Board out." "$R/encode.mp4"
ffprobe -loglevel error -show_streams -of json "$R/encode.mp4" | jq -e '
  (.streams[0] | .width == 1920 and .height == 1080 and .nb_frames == "2460")
  and (.streams[1] | .channels == 2 and .duration == "82.000000")'
mv "$R/encode.mp4" "$R/Foilfern-Tendril.mp4"
