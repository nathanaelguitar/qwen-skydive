#!/bin/zsh
# Builds, on the Spark, the TEST-ONLY binary (qwen-skydive-e2e, feature test-xtest-input) and the normal
# one (qwen-skydive, no feature: the negative control), then copies both to ~/skydive-e2e/bin so a later
# `cargo build` of the shared target dir can never swap the test binary for the shipping one (or back).
# Never run this feature for a release build: skydive-input refuses to compile it without debug_assertions.
set -e
HERE="${0:A:h}"; L="$HERE/.."
for c in core capture input ui app; do "$L/spark.sh" $c --version >/dev/null; done
"$L/spark.sh" - 'mkdir -p ~/skydive-e2e/bin'
"$L/spark.sh" app build -p skydive-app --bin qwen-skydive
"$L/spark.sh" - 'cp $CARGO_TARGET_DIR/debug/qwen-skydive ~/skydive-e2e/bin/qwen-skydive'
"$L/spark.sh" app build -p skydive-app --features test-xtest-input --bin qwen-skydive-e2e
"$L/spark.sh" - 'cp $CARGO_TARGET_DIR/debug/qwen-skydive-e2e ~/skydive-e2e/bin/qwen-skydive-e2e; ls -la ~/skydive-e2e/bin'
