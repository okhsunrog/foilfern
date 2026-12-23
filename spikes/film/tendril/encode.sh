#!/usr/bin/env bash
# Each encoder reads the same finished camera take and language-neutral score.
set -euo pipefail
cd "$(dirname "$0")"
export OPENBLAS_NUM_THREADS=1
encode() {
    local format=$1 lang=$2 width height code file tmp
    case "$format" in
        wide) width=1920; height=1080 ;;
        tall) width=1080; height=1920 ;;
        *) return 2 ;;
    esac
    case "$lang" in
        en) code=eng ;;
        ru) code=rus ;;
        *) return 2 ;;
    esac
    file="$R/Foilfern-Tendril-$format-$lang"
    tmp="$file.part.mp4"
    LANGUAGE="$lang" FORMAT="$format" uv run --locked python compose.py |
        ffmpeg -loglevel error -y -filter_threads 1 -f rawvideo -pixel_format rgb24 \
          -video_size "${width}x${height}" -framerate 30 -i pipe:0 -i "$R/mix.wav" \
          -map 0:v -map 1:a -vf 'scale=out_color_matrix=bt709:out_range=tv,format=yuv420p' \
          -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
          -c:v libx264 -threads:v 3 -preset fast -crf 16 -c:a aac -b:a 256k -movflags +faststart \
          -metadata:s:v:0 language="$code" -metadata:s:a:0 language=zxx \
          -metadata title="Foilfern — Tendril ($lang)" "$tmp"
    ffprobe -loglevel error -show_streams -of json "$tmp" |
        jq -e --argjson w "$width" --argjson h "$height" '
        (.streams[0] | .width == $w and .height == $h and .nb_frames == "2460" and .duration == "82.000000")
        and (.streams[1] | .channels == 2 and .duration == "82.000000")'
    mv "$tmp" "$file.mp4"
}
if [[ $# -eq 2 ]]; then
    encode "$@"
else
    for format in wide tall; do
        for lang in ru en; do encode "$format" "$lang"; done
    done
fi
