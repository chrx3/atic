#!/usr/bin/env bash
# Cuánta gente usa Atic, según el contador anónimo (apps/atic/src/headcount.rs): solo
# suma quien dijo que sí. Necesita `gh`.
#
#   bash scripts/uso.sh
#
# «Se sumaron» es cuántas instalaciones dijeron que sí desde el comienzo. «Por día» sale
# de comparar con la consulta anterior (de hace al menos un día), que queda anotada en
# ~/.atic-uso.tsv: conviene correrlo seguido.
set -euo pipefail

history="${ATIC_USO:-$HOME/.atic-uso.tsv}"
now=$(date +%s)
counts=$(gh api repos/chrx3/atic/releases/tags/contador --jq '[.assets[] | {(.name): .download_count}] | add | [."primera-mac.txt", ."primera-windows.txt", ."dia-mac.txt", ."dia-windows.txt"] | @tsv')
read -r new_mac new_win day_mac day_win <<< "$counts"

echo "Se sumaron: $((new_mac + new_win)) (Mac $new_mac · Windows $new_win)"
touch "$history"
previous=$(awk -F'\t' -v now="$now" 'now - $1 >= 86400' "$history" | tail -1)
if [[ -n "$previous" ]]; then
  read -r at _ _ old_mac old_win <<< "$previous"
  awk -v s="$((now - at))" -v m="$((day_mac - old_mac))" -v w="$((day_win - old_win))" \
    'BEGIN { d = s / 86400; printf "Por día (últimos %.1f días): %.1f (Mac %.1f · Windows %.1f)\n", d, (m + w) / d, m / d, w / d }'
else
  echo "Por día: todavía no hay una consulta de hace un día o más para comparar."
fi
printf '%s\t%s\t%s\t%s\t%s\n' "$now" "$new_mac" "$new_win" "$day_mac" "$day_win" >> "$history"
