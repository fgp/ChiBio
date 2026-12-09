#!/bin/sh
# S0 of docs/SQLITE-STORAGE-PLAN.md; runs on the device, in /tmp only, no hardware.
B=/tmp/s0/sqlite_bench
R=/tmp/s0/results
mkdir -p $R
run() { name=$1; shift; echo "$(date -u +%FT%TZ) start $name" >> $R/progress.log
  $B run --dir /tmp/s0/db-$name "$@" > $R/$name.jsonl 2> $R/$name.err
  rm -rf /tmp/s0/db-$name; echo "$(date -u +%FT%TZ) end $name" >> $R/progress.log; }
[ -e /tmp/s0/stop ] && exit 0
run idle1  --writers 0 --minutes 30
run A-tick-4096-w4      --mode tick --page-size 4096 --writers 4 --minutes 60 --history-every 15
run B-tick-1024-w4      --mode tick --page-size 1024 --writers 4 --minutes 60 --history-every 15
run C-full-4096-w4      --mode full --page-size 4096 --writers 4 --minutes 60 --history-every 15
run D-full-1024-w4      --mode full --page-size 1024 --writers 4 --minutes 60 --history-every 15
run E-tick-4096-w4-hist1 --mode tick --page-size 4096 --writers 4 --minutes 60 --history-every 1
run F-tick-4096-w2      --mode tick --page-size 4096 --writers 2 --minutes 60 --history-every 15
run idle2  --writers 0 --minutes 30
echo "$(date -u +%FT%TZ) all done" >> $R/progress.log
