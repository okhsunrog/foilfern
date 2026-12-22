#!/usr/bin/env bash
# Copies a project after each save: record.sh PROJECT_DIR OUT_DIR STOP_FILE
set -u
src=$1 out=$2 stop=$3
parts=(boards circuit schematics library project resources)
mark() { (cd "$src" && find ./*.lpp "${parts[@]}" -type f -printf '%p %T@ %s\n' 2>/dev/null | sort | sha256sum); }
last="" n=0 idle=0
deadline=$((SECONDS + 10800))
while ((SECONDS < deadline)); do
  now=$(mark)
  if [[ $now != "$last" ]]; then
    sleep 0.7
    [[ $(mark) == "$now" ]] || continue
    dir=$(printf '%s/%04d-%s' "$out" "$n" "$(date +%Y%m%dT%H%M%S)")
    mkdir -p "$dir"
    (cd "$src" && cp -r --preserve=timestamps ./*.lpp .librepcb-project "${parts[@]}" "$dir/" 2>/dev/null)
    # A save during the copy would mix two states.
    if [[ $(mark) == "$now" ]]; then last=$now; n=$((n + 1)); idle=0; else rm -r "$dir"; fi
  else
    idle=$((idle + 1))
    [[ -e $stop ]] && ((idle > 150)) && break
  fi
  sleep 2
done
echo "$n states recorded"
