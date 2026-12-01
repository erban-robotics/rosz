"""互通测试: 服务端认出请求的发起方, 并得知其会话下线. 发起方是另一进程的 rosz, 或容器内的 rclpy.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名).
"""

import os
import subprocess
import sys
import time
from pathlib import Path
from queue import Queue

import pytest

import rosz

# Fibonacci 的定义
MSG_DIRS = [str(Path(__file__).resolve().parents[2] / "messages/test")]
CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
SERVICE = ("std_srvs/srv/SetBool", "/rosz/caller")
ACTION = ("test_msgs/action/Fibonacci", "/rosz/caller_action")

# 另一进程的发起方: 调一次服务与一次 action, 撤销 client 但不关会话, 直到被杀
PEER = f"""
import time, rosz
session = rosz.connect(msg_dirs={MSG_DIRS})
with session.create_client{SERVICE} as client:
    client.call({{"data": True}}, timeout_sec=10)
with session.create_action_client{ACTION} as client:
    client.call({{"order": 1}}, timeout_sec=10)
print("ready", flush=True)
time.sleep(60)
"""


@pytest.fixture(scope="module")
def callers():
    """服务与 action 收到的发起方, 按到达先后."""
    got = Queue()

    def callback(_request, response, caller):
        got.put(caller)
        return response

    def execute(_goal, handle):
        got.put(handle.caller())
        return {"sequence": []}

    rz = rosz.connect(msg_dirs=MSG_DIRS)
    with rz.create_service(*SERVICE, callback, with_caller=True), rz.create_action_server(*ACTION, execute):
        yield got


@pytest.fixture
def peer():
    process = subprocess.Popen([sys.executable, "-c", PEER], stdout=subprocess.PIPE, text=True)
    yield process
    process.kill()
    process.wait(timeout=10)


def test_session_is_shared_by_clients_and_gone_when_killed(callers, peer):
    assert peer.stdout.readline().strip() == "ready"
    from_service, from_action = callers.get(timeout=5), callers.get(timeout=5)
    assert from_service.session_id == from_action.session_id
    # 两个 client 都已撤销, 会话还在
    watch = from_service.watch()
    assert (watch.is_gone, watch.wait(timeout_sec=1)) == (False, False)
    peer.kill()
    started = time.monotonic()
    assert watch.wait(timeout_sec=20)
    assert (watch.is_gone, time.monotonic() - started < 5) == (True, True)
    # 下线之后才开始监视
    assert from_action.watch().is_gone


def test_new_sessions_calling_at_once_are_recognized(callers):
    """刚建的 client 立即调用, 请求可能先于它的 token 到."""
    sessions = [rosz.connect() for _ in range(5)]
    for session in sessions * 4:
        with session.create_client(*SERVICE) as client:
            client.call({"data": True}, timeout_sec=10)
    got = [callers.get(timeout=5) for _ in range(20)]
    assert None not in got
    ids = [caller.session_id for caller in got]
    assert (len(set(ids)), ids[:5] * 4) == (5, ids)


def test_rclpy_caller_is_unknown(callers):
    call = f"source /env.sh; ros2 service call {SERVICE[1]} {SERVICE[0]} '{{data: true}}'"
    out = subprocess.run(["docker", "exec", CONTAINER, "bash", "-c", call], capture_output=True, text=True, timeout=30)
    assert "SetBool_Response" in out.stdout
    assert callers.get(timeout=5) is None
