#!/bin/sh
# Waits until the owner has used the PC in the last 60 s (display on), then for a pause of
# at least 5 s without input (static desktop), and runs the part-two tests once.
cd "$(dirname "$0")"
B=./target/release/s2-hdr.exe
while :; do
  i=$($B p2-idle | tr -d '\r')
  if [ "$i" -lt 60000 ] && [ "$i" -gt 5000 ]; then break; fi
  sleep 3
done
for c in p2-first p2-kick p2-exclude p2-equal p2-cost; do
  i=$($B p2-idle | tr -d '\r')
  if [ "$i" -gt 240000 ]; then echo "stopped before $c: idle $i ms, display may turn off"; exit 1; fi
  $B $c > out/$c.txt 2>&1
  echo "$c done (exit $?)"
done
