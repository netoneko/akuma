#!/bin/sh
# run.sh <arm> [extra goose args...]  (env vars set by the caller)
arm=$1; shift
B=$(cd "$(dirname "$0")" && pwd)
W=$B/work-$arm; rm -rf "$W"; mkdir -p "$W"; cp -r "$B/corpus" "$W/corpus"; cd "$W"
export GOOSE_PROVIDER=ollama GOOSE_MODEL=gemma4-e4b-32k OLLAMA_HOST=http://localhost:11434 GOOSE_MODE=auto
start=$(date +%s)
perl -e 'alarm shift; exec @ARGV' 900 goose run --with-builtin developer -n "bench-$arm" -i "$B/task.md" --stats "$@" > "$B/log-$arm.txt" 2>&1
rc=$?
echo "arm=$arm rc=$rc wall=$(( $(date +%s) - start ))s" | tee "$B/result-$arm.txt"
python3 -I "$B/stats.py" "bench-$arm" "$W" | tee -a "$B/result-$arm.txt"
