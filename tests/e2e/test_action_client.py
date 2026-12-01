"""互通测试: action client. 对端为容器内 rclpy ActionServer (scripts/jazzy/action.py) 与另一进程的 rosz server (action_server.py).

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名).
"""

import json
import os
import signal
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

import rosz
from rosz import GoalStatus

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
REPO = Path(__file__).resolve().parents[2]
MSG_DIR = str(REPO / "messages/test")
FIBONACCI = "test_msgs/action/Fibonacci"
# 各 order 的行为见 scripts/jazzy/action.py 的文件头
REJECTED, UNTIL_CANCELED, SLOW_ACCEPT, REFUSES_CANCEL = -1, 100, 101, 102


@pytest.fixture(scope="module")
def rz():
    return rosz.connect(msg_dirs=[MSG_DIR])


class Server:
    """另一进程的 server, 出 with 时强杀."""

    def __init__(self, kind, name):
        self.kind, self.name = kind, name
        if kind == "rclpy":
            run = f"source /env.sh; cd /rosz/scripts/jazzy && exec python3 -B action.py server {name}"
            command = ["docker", "exec", "-i", CONTAINER, "bash", "-c", run]
        else:
            command = [sys.executable, str(Path(__file__).with_name("action_server.py")), MSG_DIR, name]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert self.next_event() == "ready"

    def next_event(self):
        """下一行输出: "ready", 或结束的 goal 的 [order, 状态]. 只认 "> " 开头的 (zenoh 的日志也打到 stdout)."""
        for line in self.process.stdout:
            if line.startswith("> "):
                return "ready" if line == "> ready\n" else json.loads(line[2:])
        return None

    def signal(self, name):
        if self.kind == "rclpy":
            # 方括号让模式不匹配 pkill 自己的 bash
            kill = f"pkill -{name} -f 'action[.]py server {self.name}$'"
            subprocess.run(["docker", "exec", CONTAINER, "bash", "-c", kill], check=False)
        else:
            self.process.send_signal(getattr(signal, f"SIG{name}"))

    def kill(self):
        self.signal("KILL")
        self.process.wait(timeout=10)

    def exit(self):
        """让它正常退出."""
        self.process.stdin.write("\n")
        self.process.stdin.flush()

    def __enter__(self):
        return self

    def __exit__(self, *_exception):
        self.kill()


@pytest.fixture(params=["rclpy", "rosz"])
def server(request):
    with Server(request.param, f"/{request.param}/fibonacci") as server:
        yield server


@pytest.fixture
def client(rz, server):
    with rz.create_action_client(FIBONACCI, server.name) as client:
        assert client.wait_for_server(timeout_sec=10)
        yield client


def plain(outcome):
    status, result = outcome
    return status, result.sequence.tolist()


def timed(function):
    """函数的返回值 (或抛出的 rosz.CallError) 与用时."""
    started = time.monotonic()
    try:
        result = function()
    except rosz.CallError as error:
        result = error
    return result, time.monotonic() - started


def test_goal_completes_with_feedback_and_done(client):
    events, done = [], threading.Event()

    def on_done(goal_handle):
        events.append(plain(goal_handle.result(timeout_sec=0)))
        done.set()

    goal = rosz.message_class(f"{FIBONACCI}_Goal")(order=5)
    handle = client.send_goal(goal, feedback=lambda feedback: events.append(feedback.sequence.tolist()), done=on_done)
    outcome = plain(handle.result(timeout_sec=10))
    assert done.wait(10)
    expected = (GoalStatus.SUCCEEDED, [0, 1, 1, 2, 3])
    assert events == [[0, 1, 1], [0, 1, 1, 2], [0, 1, 1, 2, 3], expected]
    assert (outcome, plain(handle.result()), handle.status, handle.cancel()) == (expected, expected, expected[0], False)
    assert plain(client.call({"order": 3}, timeout_sec=10)) == (GoalStatus.SUCCEEDED, [0, 1, 1])


def test_rejected_goal_raises(client):
    with pytest.raises(rosz.GoalRejected):
        client.call({"order": REJECTED}, timeout_sec=10)
    with pytest.raises(rosz.GoalRejected):
        client.send_goal({"order": REJECTED}, done=print)


def test_cancel_from_feedback_callback(server, client):
    canceled = []

    def on_feedback(_feedback):
        if not canceled:
            canceled.append(handles.result(timeout=10).cancel())

    with ThreadPoolExecutor(1) as pool:
        handles = pool.submit(lambda: client.send_goal({"order": UNTIL_CANCELED}, feedback=on_feedback))
        handle = handles.result(timeout=20)
        outcome = plain(handle.result(timeout_sec=20))
    assert (canceled, outcome, handle.status) == ([True], (GoalStatus.CANCELED, [UNTIL_CANCELED]), GoalStatus.CANCELED)
    assert (server.next_event(), handle.cancel()) == ([UNTIL_CANCELED, GoalStatus.CANCELED], False)


def test_result_timeout_does_not_cancel(client):
    handle = client.send_goal({"order": UNTIL_CANCELED})
    results = [timed(lambda: handle.result(timeout_sec=1))[0] for _ in range(2)]
    deadline = time.monotonic() + 5
    while handle.status != GoalStatus.EXECUTING and time.monotonic() < deadline:
        time.sleep(0.01)
    status = handle.status
    assert ([type(result) for result in results], status) == ([rosz.CallTimeout] * 2, GoalStatus.EXECUTING)
    assert (handle.cancel(), handle.result(timeout_sec=10)[0]) == (True, GoalStatus.CANCELED)


@pytest.mark.parametrize("order", [UNTIL_CANCELED, SLOW_ACCEPT], ids=["执行中", "还没应答接受与否"])
def test_call_timeout_cancels_goal(server, client, order):
    feedback = []
    error, elapsed = timed(lambda: client.call({"order": order}, timeout_sec=1, feedback=feedback.append))
    feedback_count = len(feedback)
    assert (type(error), "server 已接受" in str(error), elapsed < 5) == (rosz.CallTimeout, True, True)
    # 抛出之后不再回调
    assert (server.next_event(), len(feedback) - feedback_count <= 1) == ([order, GoalStatus.CANCELED], True)


def test_send_goal_timeout_cancels_goal_accepted_later(server, client):
    error, _ = timed(lambda: client.send_goal({"order": SLOW_ACCEPT}, done=print, timeout_sec=0.5))
    assert (type(error), server.next_event()) == (rosz.CallTimeout, [SLOW_ACCEPT, GoalStatus.CANCELED])


@pytest.mark.parametrize("stop", [Server.kill, Server.exit], ids=["强杀", "正常退出"])
def test_server_stopping_ends_goal_at_once(client, server, stop):
    done = threading.Event()
    handle = client.send_goal({"order": UNTIL_CANCELED}, done=lambda _handle: done.set())
    with ThreadPoolExecutor(1) as pool:
        waiting = pool.submit(timed, handle.result)
        time.sleep(1)
        started = time.monotonic()
        stop(server)
        error, _ = waiting.result(timeout=30)
        elapsed = time.monotonic() - started
    assert (type(error), elapsed < 8, done.wait(5)) == (rosz.ServerLost, True, True)
    with pytest.raises(rosz.ServiceUnavailable):
        client.call({"order": 1})
    # 同名另起的 server 与旧 goal 无关
    server.process.wait(timeout=10)
    with Server(server.kind, server.name):
        assert client.wait_for_server(timeout_sec=10)
        with pytest.raises(rosz.ServiceUnavailable):
            handle.cancel()
        with pytest.raises(rosz.ServerLost):
            handle.result()
        assert (handle.status, client.call({"order": 1}, timeout_sec=10)[0]) == (GoalStatus.UNKNOWN, GoalStatus.SUCCEEDED)


def test_answers_of_another_server_are_ignored(client, server):
    handle = client.send_goal({"order": UNTIL_CANCELED})
    server.signal("STOP")
    with Server(server.kind, server.name):
        # 停住的没有应答, 另一个答的是没有这个 goal
        error, _ = timed(lambda: handle.cancel(timeout_sec=2))
        server.kill()
        result, elapsed = timed(lambda: handle.result(timeout_sec=20))
    assert (type(error), type(result), elapsed < 8) == (rosz.CallTimeout, rosz.ServerLost, True)


def test_recreated_client_reaches_restarted_server(rz):
    """同一会话上刚撤销又重建的 client, 一见到重启的 server 就发."""
    outcomes = []
    for _ in range(15):
        with Server("rosz", "/rosz/restarted"), rz.create_action_client(FIBONACCI, "/rosz/restarted") as client:
            assert client.wait_for_server(timeout_sec=10)
            outcomes.append(plain(client.call({"order": 3}, timeout_sec=10)))
    assert outcomes == [(GoalStatus.SUCCEEDED, [0, 1, 1])] * 15


def test_destroyed_server_answers_before_it_is_lost(rz):
    def until_canceled(goal, handle):
        while not handle.cancel_requested:
            time.sleep(0.001)
        return rosz.Canceled({"sequence": [goal.order]})

    # 用另一个会话调: 同会话里的收发不经 router
    client = rosz.connect(msg_dirs=[MSG_DIR]).create_action_client(FIBONACCI, "/rosz/destroyed")
    outcomes = []
    for order in range(10):
        server = rz.create_action_server(FIBONACCI, "/rosz/destroyed", until_canceled)
        assert client.wait_for_server(timeout_sec=10)
        handle = client.send_goal({"order": order})
        # 取结果的请求在后台发, 这里看不到它到没到 server. 等它先到: 销毁时只应答已到的 (见 README)
        time.sleep(0.5)
        server.destroy()
        outcomes.append(plain(handle.result(timeout_sec=10)))
        while client.server_is_ready():
            time.sleep(0.01)
    assert outcomes == [(GoalStatus.CANCELED, [order]) for order in range(10)]


def test_refused_cancel_is_reported(rz):
    with Server("rclpy", "/rclpy/refuses_cancel") as server:
        client = rz.create_action_client(FIBONACCI, server.name)
        assert client.wait_for_server(timeout_sec=10)
        handle = client.send_goal({"order": REFUSES_CANCEL})
        error, _ = timed(lambda: client.call({"order": REFUSES_CANCEL}, timeout_sec=1))
        outcome = (handle.cancel(), plain(handle.result(timeout_sec=10)))
        assert (type(error), "server 拒绝取消" in str(error)) == (rosz.CallTimeout, True)
        assert outcome == (False, (GoalStatus.SUCCEEDED, [REFUSES_CANCEL]))


def test_expired_goal_is_unknown(rz):
    with rz.create_action_server(FIBONACCI, "/rosz/expired", lambda *_: {"sequence": [1]}, result_timeout_sec=0):
        client = rosz.connect(msg_dirs=[MSG_DIR]).create_action_client(FIBONACCI, "/rosz/expired")
        assert client.wait_for_server(timeout_sec=10)
        # GetResult 到时 goal 多半已经过期
        outcomes = [plain(client.call({"order": 1}, timeout_sec=10)) for _ in range(5)]
    assert (GoalStatus.UNKNOWN, []) in outcomes


def test_concurrent_clients_get_only_their_own_feedback(rz):
    """每个 client 一个新会话, 连上就发: 开头的 feedback 也不丢."""

    def run(order):
        received = []
        done = threading.Event()
        client = rosz.connect(msg_dirs=[MSG_DIR]).create_action_client(FIBONACCI, "/rclpy/shared")
        for _ in range(5):
            handle = client.send_goal({"order": order}, feedback=received.append, done=lambda _handle: done.set())
            handle.result(timeout_sec=10)
            assert done.wait(10)
            done.clear()
        return [len(feedback.sequence) for feedback in received]

    with Server("rclpy", "/rclpy/shared"), ThreadPoolExecutor(4) as pool:
        assert rz.create_action_client(FIBONACCI, "/rclpy/shared").wait_for_server(timeout_sec=10)
        assert list(pool.map(run, range(3, 7))) == [list(range(3, order + 1)) * 5 for order in range(3, 7)]


def test_slow_feedback_keeps_newest_and_done_comes_last(rz):
    def burst(_goal, handle):
        for index in range(1000):
            handle.publish_feedback({"sequence": [index]})
        time.sleep(1)
        return {"sequence": []}

    received, release, done = [], threading.Event(), threading.Event()

    def on_feedback(feedback):
        if not received:
            release.wait(20)
        received.extend(feedback.sequence)
        raise RuntimeError("回调坏了")  # 只记日志

    with rz.create_action_server(FIBONACCI, "/rosz/burst", burst):
        client = rosz.connect(msg_dirs=[MSG_DIR]).create_action_client(FIBONACCI, "/rosz/burst")
        assert client.wait_for_server(timeout_sec=10)
        # 回调卡着也不影响结果
        handle = client.send_goal({"order": 1}, on_feedback, lambda _handle: (received.append("done"), done.set()))
        status, _ = handle.result(timeout_sec=10)
        release.set()
        assert done.wait(20)
    assert (status, received[-2:], len(received) < 300) == (GoalStatus.SUCCEEDED, [999, "done"], True)


def test_bad_goal_and_unknown_type_are_rejected(rz):
    client = rz.create_action_client(FIBONACCI, "/rosz/nobody")
    with pytest.raises(rosz.EncodeError) as bad:
        client.call({"order": "五"})
    with pytest.raises(LookupError):
        rz.create_action_client("nope/action/Nope", "/rosz/nope")
    with pytest.raises(rosz.ServiceUnavailable):
        client.send_goal({"order": 1})
    assert (bad.value.path, client.wait_for_server(timeout_sec=0.1)) == ("order", False)
    client.destroy()
    with pytest.raises(RuntimeError):
        client.call({"order": 1})


INTERRUPTED = """
import rosz

client = rosz.connect(msg_dirs=[{msg_dir!r}]).create_action_client({action_type!r}, "/rosz/interrupted")
assert client.wait_for_server(timeout_sec=10)
print("发出", flush=True)
client.{method}({{"order": 1}})
"""


@pytest.mark.parametrize("method", ["call", "send_goal"])
def test_ctrl_c_before_acceptance_still_cancels(rz, method):
    """server 还没应答接受与否时按 Ctrl-C: 进程等到取消有结论才退出."""
    asked, outcomes = threading.Event(), []

    def accept(_goal):
        asked.set()
        time.sleep(2)
        return True

    def handler(_goal, handle):
        deadline = time.monotonic() + 10
        while not handle.cancel_requested and time.monotonic() < deadline:
            time.sleep(0.01)
        outcomes.append(handle.cancel_requested)
        return {"sequence": []}

    code = INTERRUPTED.format(msg_dir=MSG_DIR, action_type=FIBONACCI, method=method)
    with rz.create_action_server(FIBONACCI, "/rosz/interrupted", handler, accept=accept):
        process = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            assert process.stdout.readline() == "发出\n" and asked.wait(10)
            process.send_signal(signal.SIGINT)
            _, stderr = process.communicate(timeout=20)
        finally:
            process.kill()
        deadline = time.monotonic() + 15
        while not outcomes and time.monotonic() < deadline:
            time.sleep(0.01)
    # 接受在打断之后, 能取消到说明进程等到了那时
    assert (stderr.splitlines()[-1], outcomes) == ("KeyboardInterrupt", [True])


# 主线程做完就结束时: 守护线程停在 call (等接受应答, 等结果), result 与 wait_for_server 里, 一个 feedback 回调占着 GIL 空转,
# 一个频繁让出, 一个 goal 不停地来 feedback
EXIT_WITH_GOALS_IN_FLIGHT = """
import threading, time, rosz

session = rosz.shared()
session.add_msg_dirs([{msg_dir!r}])
running = {{name: threading.Event() for name in ("spin", "nap", "feedback")}}

def spin(feedback):
    running["spin"].set()
    while True:
        pass

def nap(feedback):
    running["nap"].set()
    while True:
        time.sleep(0.001)

def start(function):
    threading.Thread(target=function, daemon=True).start()

def client():
    client = session.create_action_client({action_type!r}, {name!r})
    assert client.wait_for_server(timeout_sec=10)
    return client

start(session.create_action_client({action_type!r}, "/rosz/exit/missing").wait_for_server)
goal = {{"order": {until_canceled}}}
start(lambda call=client().call: call(goal, feedback=lambda feedback: running["feedback"].set()))
start(lambda call=client().call: call({{"order": {slow_accept}}}))
napping = client().send_goal(goal, feedback=nap)
start(napping.result)
assert running["feedback"].wait(10) and running["nap"].wait(10)
spinning = client().send_goal(goal, feedback=spin)
assert running["spin"].wait(10)
print("退出", flush=True)
"""


def test_process_exits_cleanly_with_goals_in_flight():
    code = EXIT_WITH_GOALS_IN_FLIGHT.format(
        msg_dir=MSG_DIR, action_type=FIBONACCI, name="/rclpy/exit",
        until_canceled=UNTIL_CANCELED, slow_accept=SLOW_ACCEPT,
    )  # fmt: skip
    results = []
    for _ in range(5):
        # 进程退出不取消 goal, 会一直占着 server 的线程, 所以每轮另起一个
        with Server("rclpy", "/rclpy/exit"):
            results.append(subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=60))
    assert [(r.returncode, r.stdout, r.stderr) for r in results] == [(0, "退出\n", "")] * 5
