#!/bin/zsh
# linux/e2e/run.sh [scenario ...]   — builds the test binaries on the Spark, runs the live safety scenarios on a
# throwaway Xvfb (docker container), prints PASS/FAIL per scenario and tears everything down.
#   E2E_SKIP_BUILD=1   reuse the binaries already in ~/skydive-e2e/bin
#   E2E_VERBOSE=1      print each app's stdout / actions.log tail for every scenario
# Needs: ssh alias `spark`, docker (image debian:bookworm-slim already local), xdotool, python3-gi on the Spark.
# Safety: every app runs with a private HOME/XDG dirs and a private D-Bus; it only ever touches :98.
# The binary with the `test-xtest-input` feature is TEST ONLY and is removed again at the end.
HERE="${0:A:h}"
[ -n "$E2E_SKIP_BUILD" ] || "$HERE/build.sh" || { echo "build failed"; exit 3; }
rsync -a --delete --exclude bin/ --exclude __pycache__/ "$HERE/" spark:~/skydive-e2e/ || exit 3
ssh spark "E2E_VERBOSE=${E2E_VERBOSE:-} bash ~/skydive-e2e/remote.sh $*"
RC=$?
echo "== teardown check"
ssh spark 'echo "docker containers named skydive-e2e: $(docker ps -a --format "{{.Names}}" | grep -c skydive-e2e)"; echo "X sockets: $(ls /tmp/.X11-unix | tr "\n" " ")"; echo "leftover processes: $(ps -eo args | grep -E "qwen-skydive|mock_model|fake_chat|dbus-daemon --session --nofork" | grep -v grep | wc -l)"; echo "temp dirs: $(ls -d /tmp/skydive-e2e-* 2>/dev/null | wc -l)"'
[ -n "$E2E_KEEP" ] || ssh spark 'rm -rf ~/skydive-e2e'
exit $RC
