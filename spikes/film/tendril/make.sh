#!/usr/bin/env bash
# From spikes/film/tendril, run with absolute paths to the source and a new directory.
set -euo pipefail
cd "$(dirname "$0")"
export F="${1:?source directory with states, models and sheet.svg}"
export R="${2:?new output directory}"
export OPENBLAS_NUM_THREADS=1
film=${FILM:-../target/release/film-spike}
mcp=${MCP:-../../../target/release/foilfern-mcp}
mkdir "$R"
mkdir "$R"/{local,stems}
cp shots.json "$R/"
ln -s "$F/states" "$R/states"
ln -s "$F/models" "$R/models"
for state in 1-route1 3-stitched 4-final; do
    cp -RL "$F/states/$state" "$R/local/"
    project="$R/local/$state/tendril.lpp"
    "$mcp" --project "$project" call board_get '{}' |
        jq -e '.response.structuredContent.result' > "$R/$state.json"
    if [[ $state != 1-route1 ]]; then
        region='{"board":"0","side":"top","width":2800,"height":1400,"image_region":{"min":{"x":5,"y":8},"max":{"x":21,"y":16}},"copper_layer":"bot_cu"}'
        "$mcp" --project "$project" call render "$region" > "$R/$state.img.json"
        jq -er '.response.content[] | select(.type=="image") | .data' "$R/$state.img.json" |
            base64 -d > "$R/$state.png"
    fi
done
"$film" sound "$R/shots.json" "$R/score.wav" --stems "$R/stems"
uv run --locked python soundtrack.py
"$film" render "$R/shots.json" "$R/full.mp4"
./encode.sh
