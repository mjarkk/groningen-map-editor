#!/bin/sh
# Problems BeamNG logged about the level: run after loading it in the game.
# usage: scripts/log.sh [level]    (BEAMNG_USER overrides the user folder)
LEVEL=${1:-groningen}
USERDIR=${BEAMNG_USER:-$HOME/.var/app/com.valvesoftware.Steam/.local/share/BeamNG/BeamNG.drive/current}
LOG=$USERDIR/beamng.log
[ -f "$LOG" ] || { echo "no log at $LOG"; exit 1; }
echo "== $LOG ($(date -r "$LOG" '+%F %T'))"
grep -n "levels/$LEVEL\|Loading level\|loadLevel" "$LOG" | head -5
echo "== fatal Lua errors (one during loading leaves the loading screen up forever)"
grep -h -A2 "FATAL LUA ERROR" "$LOG" | cut -c1-300
echo "== what the script that loads the map by distance says (src/stream.lua)"
grep -F "map_stream" "$LOG" | sed -E 's/^([0-9.]+)\|/\1 s /' | cut -c1-420 | head -130
echo "== errors and warnings mentioning the level, materials, shapes or textures (deduplicated)"
grep -iE "\|E\||\|W\|" "$LOG" | grep -iE "$LEVEL|grn_|material|shape|texture|collada|dae|decalroad|navgraph|waterblock" \
  | sed -E 's/^[0-9.: ]+//' | sort | uniq -c | sort -rn | head -60
