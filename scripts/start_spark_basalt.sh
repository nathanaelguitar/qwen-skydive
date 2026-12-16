#!/usr/bin/env bash
# Launch Basalt serving Qwen4-35B-A3B on the DGX Spark (GB10, sm_121 Blackwell).
#
# This mirrors the verified launch on the Spark itself (~/bin/basalt-qwen4-up):
# the locally converted Basalt pack (built from the NVFP4 safetensors already
# on the box — no HF download), served with int8 KV cache, dynamic vision, and
# direct ple-io. Run it ON the Spark, over tailnet SSH:
#
#   ssh spark 'bash -s' < scripts/start_spark_basalt.sh
#
# qwen-skydive then talks to: http://100.80.87.25:8081/v1/chat/completions
#
# If Basalt is already serving on the Spark (~/bin/basalt-qwen4-up status), skip this.
set -euo pipefail

ROOT="$HOME/basalt-engine/basalt-v0.7.3-linux-arm64"
PACK="${PACK:-$HOME/qwen4-35b/basalt/Qwen4-35B-A3B-local-df2.basalt}"   # the locally converted DFlash2 pack
HOST="${HOST:-100.80.87.25}"          # Spark tailnet address
PORT="${PORT:-8081}"                  # qwen-skydive default endpoint port

# Basalt builds its kernels for the GB10 (sm_121); make sure the toolchain
# on the Spark targets it if you rebuild from source:
#   export TORCH_CUDA_ARCH_LIST="12.1"   # sm_121
export TORCH_CUDA_ARCH_LIST="${TORCH_CUDA_ARCH_LIST:-12.1}"

cd "$ROOT"
exec ./bin/basalt serve "$PACK" \
  --python "$HOME/basalt-engine/venv/bin/python" \
  --host "$HOST" \
  --port "$PORT" \
  --kv int8 \
  --max-context 65536 \
  --max-running 4 \
  --ple-io direct \
  --vision dynamic \
  --fit-max-tokens
