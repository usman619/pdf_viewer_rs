#!/usr/bin/env bash
# Startup/scroll/zoom stress test: launches pdfv repeatedly on a PDF, hammers it
# with synthetic scroll and zoom input (X11, needs xdotool) and fails if the
# process ever dies. Usage: scripts/stress.sh file.pdf [runs] [binary]
set -u
pdf=${1:?usage: stress.sh file.pdf [runs] [binary]}
runs=${2:-20}
bin=${3:-target/release/pdfv}
fail=0
for i in $(seq 1 "$runs"); do
    log=$(mktemp)
    "$bin" "$pdf" >"$log" 2>&1 &
    pid=$!
    win=""
    for _ in $(seq 1 50); do
        win=$(xdotool search --onlyvisible --pid "$pid" 2>/dev/null | tail -1)
        [ -n "$win" ] && break
        sleep 0.1
    done
    if [ -n "$win" ]; then
        xdotool mousemove --window "$win" 400 300 click --repeat 15 --delay 15 5
        xdotool key --window "$win" ctrl+KP_Add ctrl+KP_Add ctrl+KP_Subtract ctrl+0
        xdotool mousemove --window "$win" 400 300 click --repeat 15 --delay 15 4
    fi
    sleep 0.5
    if kill -0 "$pid" 2>/dev/null; then
        kill "$pid"; wait "$pid" 2>/dev/null
    else
        wait "$pid"; code=$?
        echo "run $i: pdfv exited early with code $code"; cat "$log"; fail=1
    fi
    grep -Ei "panick|double free|corrupt|segfault" "$log" && fail=1
    rm -f "$log"
done
[ $fail -eq 0 ] && echo "ok: $runs runs, no crashes"
exit $fail
