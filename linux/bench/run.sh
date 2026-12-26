#!/bin/zsh
# linux/bench/run.sh [task-id ...]   — builds the release binary on the Spark, runs the benchmark suite against the
# real model server on a throwaway Xvfb :97 (docker), writes results-<date>.json next to this script, tears down.
#   BENCH_RUNS=3        runs per task        BENCH_TIMEOUT=120   seconds per run
#   BENCH_ENDPOINT / BENCH_MODEL   override the model server
#   BENCH_OUT=name.json override the results file name
HERE="${0:A:h}"; L="$HERE/.."
  for c in core capture input ui; do "$L/spark.sh" $c --version >/dev/null || exit 3; done
  "$L/spark.sh" app build --release -p skydive-app --bin qwen-skydive || exit 3
  "$L/spark.sh" - 'mkdir -p ~/skydive-bench/bin && cp $CARGO_TARGET_DIR/release/qwen-skydive ~/skydive-bench/bin/qwen-skydive' || exit 3
"$L/spark.sh" - 'mkdir -p ~/skydive-bench/src'
rsync -a --delete --exclude "results-*.json" --exclude "smoke*.json" --exclude __pycache__/ "$HERE/" spark:~/skydive-bench/src/ || exit 3
OUT="${BENCH_OUT:-results-$(date +%F).json}"
ssh spark "BENCH_RUNS=${BENCH_RUNS:-3} BENCH_TIMEOUT=${BENCH_TIMEOUT:-120} BENCH_ENDPOINT='${BENCH_ENDPOINT:-}' BENCH_MODEL='${BENCH_MODEL:-}' BENCH_OUT=/tmp/sdbench-results.json bash ~/skydive-bench/src/remote.sh $*"
RC=$?
scp -q spark:/tmp/sdbench-results.json "$HERE/$OUT" && echo "results -> $HERE/$OUT"
echo "== teardown check"
ssh spark 'rm -f /tmp/sdbench-results.json; echo "containers: $(docker ps -a --format "{{.Names}}" | grep -c skydive-bench)"; echo "X sockets: $(ls /tmp/.X11-unix | tr "\n" " ")"; echo "leftover processes: $(ps -eo args | grep -E "[q]wen-skydive|[b]ench.py" | grep -v grep | wc -l)"; echo "temp: $(ls -d /tmp/skydive-bench* 2>/dev/null | wc -l)"'
ssh spark 'rm -rf ~/skydive-bench'
exit $RC
