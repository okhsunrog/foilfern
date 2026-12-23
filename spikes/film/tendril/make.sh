#!/usr/bin/env bash
# Run with absolute paths to the assets, a new output directory and run7c.
set -euo pipefail
cd "$(dirname "$0")"
export F="${1:?source directory with states and models}"
export R="${2:?new output directory}"
run="${3:?path to run7c with the Russian SPEC.md}"
export OPENBLAS_NUM_THREADS=1
film=${FILM:-../target/release/film-spike}
mcp=${MCP:-../../../target/release/foilfern-mcp}
mkdir "$R"
mkdir "$R"/{local,stems}
cp shots.json "$R/wide.json"
jq -f portrait.jq shots.json > "$R/tall.json"
ln -s "$F/states" "$R/states"
ln -s "$F/models" "$R/models"
cp "$run/SPEC.md" "$R/spec-ru.md"
cp "$F/spec-en/SPEC.md" "$R/spec-en.md"
for state in 1-route1 3-stitched 7-usb; do
    cp -RL "$F/states/$state" "$R/local/"
    project="$R/local/$state/tendril.lpp"
    "$mcp" --project "$project" call board_get '{}' |
        jq -e '.response.structuredContent.result' > "$R/$state.json"
    if [[ $state != 1-route1 ]]; then
        nets='["USB_DP","USB_DM"]'
        if [[ $state == 7-usb ]]; then
            nets='["USB_DP","USB_DM","USB_CONN_DP","USB_CONN_DM"]'
            # Configure the temporary SVG job only on the scratch copy.
            "$mcp" --project "$project" batch @"$F/sheet.json" --save > "$R/sheet.log"
            cp "$R/local/$state/output/v1/sheet.svg" "$R/sheet.svg"
        fi
        request=$(jq -cn --argjson nets "$nets" '{reference:{signal_nets:$nets,reference_net:"GND",reference_layer:"bottom",full_width:true}}')
        "$mcp" --project "$project" call reference_coverage "$request" > "$R/$state.coverage.json"
        region='{"board":"0","side":"top","width":3200,"height":1600,"image_region":{"min":{"x":2,"y":7},"max":{"x":22,"y":17}},"copper_layer":"bot_cu"}'
        "$mcp" --project "$project" call render "$region" > "$R/$state.img.json"
        jq -er '.response.content[] | select(.type=="image") | .data' "$R/$state.img.json" |
            base64 -d > "$R/$state.png"
    fi
done
"$film" counts "$R/wide.json" > "$R/counts.json"
"$film" sound "$R/wide.json" "$R/score.wav" --stems "$R/stems"
uv run --locked python soundtrack.py
for format in wide tall; do
    "$film" render "$R/$format.json" "$R/$format.mp4"
done
./encode.sh
