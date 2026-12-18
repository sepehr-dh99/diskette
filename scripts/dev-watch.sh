#!/usr/bin/env bash
# Development helper. Runs a fixed set of build tasks whenever a task name is
# written to .build-logs/request, and writes each task's output to
# .build-logs/<task>.log. It only ever runs the tasks listed below.
#
#   ./scripts/dev-watch.sh      # leave running in a Terminal tab; Ctrl-C stops it
set -uo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh
DIR=.build-logs
mkdir -p "$DIR"
echo "Watching $DIR/request. Tasks: check test build app fixtures open scan-home scan-disk. Ctrl-C to stop."
while true; do
  if [[ -f "$DIR/request" ]]; then
    task=$(head -n1 "$DIR/request" | tr -cd 'a-z-')
    rm -f "$DIR/request"
    log="$DIR/$task.log"
    start=$(date +%s)
    echo "[$(date +%T)] $task ..."
    echo "running" > "$DIR/$task.status"
    case "$task" in
      check)     cargo check --workspace --all-targets >"$log" 2>&1 ;;
      test)      cargo test --workspace --exclude diskette-app >"$log" 2>&1 ;;
      build)     cargo build --release -p diskette-app -p diskette-cli >"$log" 2>&1 ;;
      app)       ./scripts/build-app.sh >"$log" 2>&1 ;;
      fixtures)  ./scripts/fixtures/check.sh >"$log" 2>&1 ;;
      open)      open dist/Diskette.app >"$log" 2>&1 ;;
      scan-home) ./target/release/diskette scan "$HOME" --probes --top 25 >"$log" 2>&1 ;;
      scan-disk) ./target/release/diskette scan --probes --top 25 >"$log" 2>&1 ;;
      *)         echo "unknown task: $task" >"$log"; false ;;
    esac
    code=$?
    echo "$task exit=$code took=$(( $(date +%s) - start ))s at=$(date +%T)" > "$DIR/$task.status"
    echo "[$(date +%T)] $task finished: exit $code"
  fi
  sleep 1
done
