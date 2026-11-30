#!/usr/bin/env bash
# 起一个会触发 SHM 握手不兼容 (zenoh#2883) 的 rmw_zenohd, 供 tests/e2e/test_shm_mismatch.py 用.
# 用法: scripts/jazzy/shm_router.sh <主容器名> <本容器名> [docker run 的其余参数...]; 用完 `docker rm -f <本容器名>`
# 单独的容器, 断网, 私有 /dev/shm: rosz 也在容器内跑才能与 router 共享 /dev/shm, 不占宿主端口, 段文件随容器一起删.
set -euo pipefail
main=$1 name=$2; shift 2
image=$(docker inspect -f '{{.Config.Image}}' "$main")
# memlock 不放开时 router 锁不住段内存, SHM 起不来, 问题不出现; 默认 64 MB 的 /dev/shm 也放宽
docker run -d --rm --name "$name" --network none --ulimit memlock=-1 --shm-size=256m "$@" "$image" sleep infinity >/dev/null
# rmw_zenoh_cpp 从主容器拷 (同镜像, 其依赖都在镜像里), 不重新下载
docker exec "$main" bash -c '
dpkg -L ros-jazzy-rmw-zenoh-cpp ros-jazzy-zenoh-cpp-vendor | sort -u | while read -r path; do
  [[ -d $path && ! -L $path ]] || echo "$path"
done | tar -c -P -T -' | docker exec -i "$name" tar -x -P
# 不写 shared_memory: 整份替换 rmw 的默认配置后回落为 zenoh 默认的开. admin space 开着才取得到 router 版本
docker exec -i "$name" bash -c 'cat > /router.json5' <<'JSON5'
{
  mode: "router",
  listen: { endpoints: ["tcp/127.0.0.1:7447"] },
  scouting: { multicast: { enabled: false } },
  adminspace: { enabled: true, permissions: { read: true, write: false } },
}
JSON5
docker exec -d "$name" bash -c '
source /opt/ros/jazzy/setup.bash
export ZENOH_ROUTER_CONFIG_URI=/router.json5
exec ros2 run rmw_zenoh_cpp rmw_zenohd > /tmp/zenohd.log 2>&1'
for _ in $(seq 30); do
  docker exec "$name" bash -c '(: </dev/tcp/127.0.0.1/7447) 2>/dev/null' && exit 0
  sleep 1
done
echo "router 未就绪:" >&2; docker exec "$name" cat /tmp/zenohd.log >&2; exit 1
