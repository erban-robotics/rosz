#!/usr/bin/env bash
# 互通测试的最后一步: 先 scripts/jazzy/setup.sh 与 scripts/jazzy/start.sh 起容器与发布端, 再跑本脚本 (一次跑完见 ci.sh).
# 现编 wheel 与 CLI (依赖 cargo, uv), 在无 ROS 的干净 venv 里装 wheel, 跑 tests/e2e 下全部用例, 连容器内 rmw_zenohd (宿主网络, 端口取 ROSZ_JAZZY_PORT, 默认 7447).
set -euo pipefail
name=${1:-rosz-jazzy}; shift $(($# > 0))   # 余下参数交给 pytest
repo=$(cd "$(dirname "$0")/../.." && pwd)
work=${ROSZ_E2E_DIR:-/tmp/rosz-e2e}
rm -rf "$work" && mkdir -p "$work"
docker cp "$name:/tmp/rosz-e2e" "$work/ref"
cargo build --release -q -p rosz-cli --manifest-path "$repo/Cargo.toml"
# 与发版同样经 zig 编 manylinux2014: zig 的 wheel 静态链了自己的 unwinder, 退出时的段错误只在它上面出现 (见 bindings/python/src/exit.rs).
# 出到工作目录, 免得装到 dist 里的旧 wheel
uvx -q --from "maturin>=1.9,<2" --with ziglang maturin build --release -q --zig --compatibility manylinux2014 \
  -m "$repo/bindings/python/Cargo.toml" --out "$work/dist"
uv venv -q --python 3.12 "$work/venv"
VIRTUAL_ENV="$work/venv" uv pip install -q "$work"/dist/rosz-*.whl pytest pillow mcap==1.4.0
export ROSZ_JAZZY_CONTAINER="$name" ROSZ_ROUTER=tcp/127.0.0.1:${ROSZ_JAZZY_PORT:-7447} ROSZ_BIN="$repo/target/release/rosz" ROSZ_E2E_REF="$work/ref"
cd "$work" && PATH="$work/venv/bin:$PATH" python -m pytest -q "$repo/tests/e2e" "$@"
