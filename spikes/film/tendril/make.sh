#!/usr/bin/env bash
# From spikes/film/tendril, run with absolute paths to the source and a new directory.
set -euo pipefail
cd "$(dirname "$0")"
export F="${1:?source directory with states, models and sheet.svg}"
export R="${2:?new output directory}"
export INTEL_DEBUG="${INTEL_DEBUG:-sync}"
export OPENBLAS_NUM_THREADS=1
film=${FILM:-../target/release/film-spike}
mcp=${MCP:-../../../target/release/foilfern-mcp}
mkdir "$R"
mkdir "$R"/{local,stems}
cp shots.json "$R/"
ln -s "$F/states" "$R/states"
ln -s "$F/models" "$R/models"
for state in 1-route1 3-stitched 6-finished; do
    cp -RL "$F/states/$state" "$R/local/"
    project="$R/local/$state/tendril.lpp"
    "$mcp" --project "$project" call board_get '{}' |
        jq -e '.response.structuredContent.result' > "$R/$state.json"
    if [[ $state != 1-route1 ]]; then
        "$mcp" --project "$project" call reference_coverage \
            '{"reference":{"signal_nets":["USB_DP","USB_DM"],"reference_net":"GND","reference_layer":"bottom","full_width":true}}' \
            > "$R/$state.coverage.json"
        region='{"board":"0","side":"top","width":3200,"height":1600,"image_region":{"min":{"x":2,"y":7},"max":{"x":22,"y":17}},"copper_layer":"bot_cu"}'
        "$mcp" --project "$project" call render "$region" > "$R/$state.img.json"
        jq -er '.response.content[] | select(.type=="image") | .data' "$R/$state.img.json" |
            base64 -d > "$R/$state.png"
    fi
done
"$film" counts "$R/shots.json" > "$R/counts.json"
"$film" sound "$R/shots.json" "$R/score.wav" --stems "$R/stems"
uv run --locked python soundtrack.py
"$film" render "$R/shots.json" "$R/full.mp4"
./encode.sh
