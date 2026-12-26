#!/bin/zsh
# Build/test on the Spark (aarch64 Linux, real GNOME/X11 session on :0).
#   linux/spark.sh <crate> <cargo args...>      e.g.  linux/spark.sh capture check -p skydive-capture
#   linux/spark.sh - <shell command>            run a command in the remote tree
# <crate> = the crate directory under crates/ whose files you changed (only that one is synced, so
# lanes do not overwrite each other). One shared target dir; cargo's own lock serialises builds.
set -e
HERE="${0:A:h}"; CRATE="$1"; shift
REMOTE=skydive-linux
ssh -o ConnectTimeout=10 spark "mkdir -p ~/$REMOTE/crates"
rsync -a "$HERE/Cargo.toml" spark:~/$REMOTE/Cargo.toml
[ -f "$HERE/Cargo.lock" ] && rsync -a "$HERE/Cargo.lock" spark:~/$REMOTE/Cargo.lock
[ "$CRATE" != "-" ] && rsync -a --delete "$HERE/crates/$CRATE/" spark:~/$REMOTE/crates/$CRATE/
ssh spark "source ~/.cargo/env; cd ~/$REMOTE && export CARGO_TARGET_DIR=\$HOME/build-tmp/cargo-target/skydive-linux CARGO_BUILD_JOBS=8 DISPLAY=:0 XAUTHORITY=\${XAUTHORITY:-/run/user/1000/gdm/Xauthority}; if [ \"$CRATE\" = - ]; then $*; else nice -n 10 cargo $*; fi"
