#!/bin/sh
cd "$(dirname "$0")"
LEAN='Context hygiene rules: never run `tree` or list large directories; never cat a whole file over 150 lines (use head/sed ranges); batch work in few shell calls; stop as soon as the deliverable exists.'
./run.sh baseline
GOOSE_AUTO_COMPACT_THRESHOLD=0.3 ./run.sh compact03
./run.sh maxturns --max-turns 6
./run.sh lean --system "$LEAN"
GOOSE_AUTO_COMPACT_THRESHOLD=0.3 ./run.sh lean_compact --system "$LEAN"
echo ALLDONE
