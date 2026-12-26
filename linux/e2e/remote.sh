#!/bin/bash
# Runs on the Spark. Brings up a throwaway virtual desktop in a docker container (Xvfb :98 + openbox + xcompmgr),
# runs the e2e scenarios against it, and tears everything down again (container, X socket, processes, temp files).
# Nothing here touches the Spark's real display :0 or anything it did not start.
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
NAME=skydive-e2e-x
IMG=debian:bookworm-slim
SOCK=/tmp/.X11-unix/X98

teardown() {
  # the socket is created by root inside the container: remove it from in there first
  docker exec "$NAME" sh -c 'rm -f /tmp/.X11-unix/X98 /tmp/.X98-lock' >/dev/null 2>&1
  docker rm -f "$NAME" >/dev/null 2>&1
  [ -e "$SOCK" ] && docker run --rm -v /tmp/.X11-unix:/x "$IMG" rm -f /x/X98 >/dev/null 2>&1
  rm -rf /tmp/skydive-e2e-* 2>/dev/null
}
trap teardown EXIT INT TERM

if [ -e "$SOCK" ] || docker ps -a --format '{{.Names}}' | grep -qx "$NAME"; then
  echo "refusing to start: $SOCK or container $NAME already exists (not ours to remove)"; trap - EXIT; exit 3
fi
docker run -d --name "$NAME" --network host -v /tmp/.X11-unix:/tmp/.X11-unix "$IMG" sleep infinity >/dev/null || exit 3
docker exec "$NAME" sh -c 'apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends xvfb openbox xcompmgr x11-xserver-utils >/dev/null 2>&1' || { echo "apt failed"; exit 3; }
docker exec -d "$NAME" sh -c 'Xvfb :98 -screen 0 1280x800x24 -ac >/tmp/xvfb.log 2>&1'
for i in $(seq 50); do [ -S "$SOCK" ] && break; sleep 0.2; done
export DISPLAY=:98 GDK_BACKEND=x11 GSK_RENDERER=cairo NO_AT_BRIDGE=1
unset WAYLAND_DISPLAY
for i in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.2; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb :98 did not come up"; exit 3; }
docker exec -d -e DISPLAY=:98 "$NAME" sh -c 'openbox >/tmp/ob.log 2>&1'
docker exec -d -e DISPLAY=:98 "$NAME" sh -c 'xcompmgr >/tmp/xc.log 2>&1'
sleep 2
echo "== virtual desktop :98 up: $(xdpyinfo | grep dimensions | xargs)"
cd "$HERE" && python3 e2e.py "$@"
RC=$?
exit $RC
