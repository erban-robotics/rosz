"""互通测试: rmw_zenohd (zenoh 1.10.1) 开着 SHM 且与 rosz 共享 /dev/shm 时, 坏载荷有明确告警 (zenoh#2883); 不触发时不误报.

由 scripts/jazzy/e2e.sh 运行; 环境变量 ROSZ_JAZZY_CONTAINER, ROSZ_BIN. 触发用的 router 另起容器 (scripts/jazzy/shm_router.sh),
rosz (现编的 wheel 与 CLI) 挂进该容器里跑, 才与 router 共享 /dev/shm.
"""

import json
import os
import subprocess
import sysconfig
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
SHM_CONTAINER = f"{CONTAINER}-shm"

# 在触发容器里跑: 收大消息直到变坏 (router 的 SHM 首次用到才初始化, 头几条是好的), 再收几条, 另试服务应答与 CLI
CLIENT = """
import json, subprocess, sys, threading, time
import rosz

# 同一会话内收发不经 router, 所以发布端与服务端另用一个会话
session, peer = rosz.connect(), rosz.connect()
publisher = peer.create_publisher("std_msgs/msg/String", "/big")
stop = threading.Event()

def publish():
    while not stop.wait(0.05):
        publisher.publish({"data": "x" * 300_000})

threading.Thread(target=publish).start()
deadline = time.monotonic() + 30
while not any(t.name == "/big" for t in session.topics()) and time.monotonic() < deadline:
    time.sleep(0.1)
errors = []
with session.subscribe(["/big"]) as subscription:
    while len(errors) < 5 and time.monotonic() < deadline:
        message = subscription.recv(1)
        if message is not None and message.error:
            errors.append(message.error)

def reply(request, response):
    response["message"] = "x" * 300_000
    return response

with peer.create_service("std_srvs/srv/SetBool", "/big_reply", reply):
    client = session.create_client("std_srvs/srv/SetBool", "/big_reply")
    client.wait_for_service(timeout_sec=10)
    try:
        client.call({"data": True}, timeout_sec=10)
        service = None
    except ValueError as error:
        service = str(error)

cli = subprocess.run(["/rosz-bin", "echo", "/big", "-n", "1", "--json"], capture_output=True, text=True, timeout=30)
stop.set()
time.sleep(1)  # 告警在后台线程里记
print(json.dumps({"topic": errors, "service": service, "cli": [cli.stdout, cli.stderr]}))
"""


# 告警线程正在 logging 里跑 Python 代码 (反复让出 GIL) 时进程退出. 用 filter 而不是 handler: 后者持锁, logging 自己的 atexit 会一直等它
EXIT_WHILE_WARNING = """
import logging, threading, time
import rosz

logging_started = threading.Event()

def nap(record):
    logging_started.set()
    while True:
        time.sleep(0.001)

logging.getLogger("rosz").addFilter(nap)
session = rosz.connect()
assert logging_started.wait(10)
"""


@pytest.fixture(scope="module")
def run_in_shm_container():
    """触发容器里跑一段 Python 的函数."""
    mounts = ["-v", f"{sysconfig.get_path('platlib')}:/site-packages:ro", "-v", f"{os.environ['ROSZ_BIN']}:/rosz-bin:ro"]
    try:
        subprocess.run([REPO / "scripts/jazzy/shm_router.sh", CONTAINER, SHM_CONTAINER, *mounts], check=True, timeout=120)
        env = ["-e", "PYTHONPATH=/site-packages", "-e", "ROSZ_ROUTER=tcp/127.0.0.1:7447"]
        command = ["docker", "exec", "-i", *env, SHM_CONTAINER, "python3", "-"]
        yield lambda code: subprocess.run(command, input=code, capture_output=True, text=True, timeout=120)
    finally:
        subprocess.run(["docker", "rm", "-f", SHM_CONTAINER], capture_output=True)


@pytest.fixture(scope="module")
def shm_client(run_in_shm_container):
    """在触发容器里跑 CLIENT, 返回 (结果, stderr)."""
    out = run_in_shm_container(CLIENT)
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout.splitlines()[-1]), out.stderr


def test_corrupted_payloads_name_cause_and_workaround(shm_client):
    result, _ = shm_client
    texts = {"话题": result["topic"][-1], "服务": result["service"], "CLI": result["cli"][0]}
    assert {k: [w in (v or "") for w in ("zenoh#2883", "router")] for k, v in texts.items()} == dict.fromkeys(
        texts, [True, True]
    ), texts


def test_warned_at_connect_and_once_per_segment(shm_client):
    result, stderr = shm_client
    for log in (stderr, result["cli"][1]):
        lines = [line for line in log.splitlines() if "zenoh#2883" in line]
        # 每个 router 一条 (建会话时从 admin space 查到, 两个会话也只报一次), 收到坏载荷时一条, 之后不刷屏
        assert sorted(("router (zenoh 1.10.1)" in line, "/big" in line) for line in lines) == [(False, True), (True, False)], log


def test_process_exits_cleanly_while_warning_is_being_logged(run_in_shm_container):
    results = [run_in_shm_container(EXIT_WHILE_WARNING) for _ in range(5)]
    assert [(r.returncode, r.stderr) for r in results] == [(0, "")] * 5


def test_no_warning_on_default_rmw_zenohd():
    """主容器的 router 同为 1.10.1, 但 rmw 默认配置关着 SHM: 不告警."""
    code = "import rosz, time; s = rosz.connect(); assert s.latest('/head/color/compressed', 5).error is None; time.sleep(1)"
    out = subprocess.run(["python", "-c", code], capture_output=True, text=True, timeout=30)
    assert (out.returncode, out.stderr) == (0, "")
