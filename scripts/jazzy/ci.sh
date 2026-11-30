#!/usr/bin/env bash
# 互通测试的完整入口, 本地与 CI (.github/workflows/e2e.yml) 同用: 起全新的 jazzy 容器, 起发布端, 现编 wheel 与 CLI 跑 tests/e2e, 完后删容器.
# 用法: [ROSZ_JAZZY_PORT=7447] [ROSZ_E2E_DIR=/tmp/rosz-e2e] scripts/jazzy/ci.sh [容器名 [pytest 参数...]]
# 依赖: docker, cargo, uv. 失败时打印容器内 router 与发布端日志. 并行跑时容器名, 端口, 工作目录都要错开.
set -euo pipefail
name=${1:-rosz-jazzy}; shift $(($# > 0))   # 余下参数交给 pytest
scripts=$(cd "$(dirname "$0")" && pwd)
# 已有的同名容器可能是别处在用的: 不复用也不删
if docker container inspect "$name" >/dev/null 2>&1; then
  echo "容器 $name 已存在: 换个容器名, 或先 docker rm -f $name" >&2; exit 1
fi

clean_up() {
  status=$?
  if ((status != 0)); then
    docker exec "$name" bash -c 'tail -n 50 /tmp/zenohd.log /tmp/publish.log' >&2 || true
  fi
  docker rm -f "$name" >/dev/null 2>&1 || true
  exit "$status"
}
trap clean_up EXIT

"$scripts/setup.sh" "$name"
"$scripts/start.sh" "$name"
"$scripts/e2e.sh" "$name" "$@"
