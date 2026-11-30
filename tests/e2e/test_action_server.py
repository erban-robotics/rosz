"""互通测试: action server. 由 jazzy 容器内 rclpy ActionClient (scripts/jazzy/action.py) 与 `ros2 action` 调.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名).
"""

import ctypes
import json
import os
import shlex
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
REPO = Path(__file__).resolve().parents[2]
FIBONACCI = "test_msgs/action/Fibonacci"
# action_msgs/msg/GoalStatus 的协议值
UNKNOWN, SUCCEEDED, CANCELED, ABORTED = 0, 4, 5, 6
# 取消应答的返回码
NONE, UNKNOWN_GOAL_ID, GOAL_TERMINATED = 0, 2, 3
# 现场 rclpy 的查询超时为 10 s, 控制通路的应答要远早于它, 秒
QUICK_SEC = 4


@pytest.fixture(scope="module")
def rz():
    return rosz.connect(msg_dirs=[str(REPO / "messages/test")])


def in_container(command, timeout=60):
    return subprocess.run(
        ["docker", "exec", CONTAINER, "bash", "-c", f"source /env.sh; {command}"],
        capture_output=True, text=True, timeout=timeout,
    )  # fmt: skip


def rclpy_client(name, *steps, action_type=FIBONACCI):
    """容器内 rclpy client 依次执行各步骤 (见 action.py), 返回各步骤的输出."""
    args = shlex.join(["client", action_type, name, json.dumps(steps)])
    out = in_container(f"cd /rosz/scripts/jazzy && python3 -B action.py {args}")
    assert out.returncode == 0, out.stderr
    return [json.loads(line[2:]) for line in out.stdout.splitlines() if line.startswith("> ")]


def fibonacci(goal, handle):
    """每算一项发一条 feedback."""
    feedback = rosz.message_class(f"{FIBONACCI}_Feedback")(sequence=[0, 1])
    while len(feedback.sequence) < goal.order:
        feedback.sequence = [*feedback.sequence, feedback.sequence[-1] + feedback.sequence[-2]]
        handle.publish_feedback(feedback)
    time.sleep(1)  # `ros2 action send_goal` 收到结果就不再处理 feedback, 紧跟在前面的会漏打印
    return {"sequence": feedback.sequence}


def test_rclpy_client_gets_feedback_and_result(rz):
    with rz.create_action_server(FIBONACCI, "/rosz/fibonacci", fibonacci):
        sent, feedback, results = rclpy_client(
            "/rosz/fibonacci", ["send", "a", {"order": 5}], ["feedback", "a", 3], ["result", "a", 1]
        )
    assert (sent["accepted"], [f["sequence"] for f in feedback], results) == (
        True,
        [[0, 1, 1], [0, 1, 1, 2], [0, 1, 1, 2, 3]],
        [[SUCCEEDED, {"sequence": [0, 1, 1, 2, 3]}]],
    )


def logged_errors(caplog, count):
    """logger "rosz" 记下的异常的类型名, 等够 count 条 (控制通路的失败在后台记)."""
    deadline = time.monotonic() + 5
    while True:
        errors = [type(record.exc_info[1]).__name__ for record in caplog.records if record.name == "rosz"]
        if len(errors) >= count or time.monotonic() > deadline:
            return errors
        time.sleep(0.05)


def test_ros2_action_cli_lists_and_calls_rosz_server():
    # 单独的 domain: `ros2 action info` 按节点名查, 图里只能有一个 /rosz (见 README); ros2 daemon 的端口随 domain,
    # 容器用宿主网络, 用默认的会连到并行的别的容器的 daemon
    domain = int(os.environ["ROSZ_ROUTER"].rsplit(":", 1)[1]) % 100 + 1
    session = rosz.connect(domain=domain, msg_dirs=[str(REPO / "messages/test")])
    ros2_action = f"export ROS_DOMAIN_ID={domain}; ros2 action"
    with session.create_action_server(FIBONACCI, "/rosz/cli_fibonacci", fibonacci):
        listed = in_container(f"{ros2_action} list -t").stdout
        # info 问的是 list 刚起的 daemon, 可能还没发现完
        deadline = time.monotonic() + 20
        while "Action servers: 1" not in (info := in_container(f"{ros2_action} info -t /rosz/cli_fibonacci").stdout):
            assert time.monotonic() < deadline, info
        sent = in_container(f"{ros2_action} send_goal --feedback /rosz/cli_fibonacci {FIBONACCI} '{{order: 4}}'").stdout
    assert (listed.splitlines(), f"/rosz [{FIBONACCI}]" in info) == ([f"/rosz/cli_fibonacci [{FIBONACCI}]"], True)
    assert (sent.count("Feedback:"), "Goal finished with status: SUCCEEDED" in sent) == (2, True)


def test_sessions_with_own_node_names_are_told_apart_by_ros2_cli():
    # 单独的 domain, 理由同上; 不与上一条共用, 免得受它留下的会话与 daemon 影响
    domain = int(os.environ["ROSZ_ROUTER"].rsplit(":", 1)[1]) % 100 + 101
    in_domain = f"export ROS_DOMAIN_ID={domain};"
    session = rosz.connect(domain=domain, msg_dirs=[str(REPO / "messages/test")], node_name="with_server")
    _other = rosz.connect(domain=domain, node_name="other")
    # shared() 一个进程只有一个, 放在子进程里
    code = "import rosz, sys; s = rosz.shared(); print('ready', flush=True); sys.stdin.read()"
    env = {**os.environ, "ROS_DOMAIN_ID": str(domain), "ROSZ_NODE_NAME": "from_env"}
    shared = subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
    try:
        assert shared.stdout.readline() == "ready\n"
        with session.create_action_server(FIBONACCI, "/rosz/named", fibonacci):
            # 问的是刚起的 daemon, 可能还没发现完
            deadline = time.monotonic() + 30
            while True:
                nodes = sorted(in_container(f"{in_domain} ros2 node list").stdout.splitlines())
                info = in_container(f"{in_domain} ros2 action info /rosz/named").stdout
                if (len(nodes) >= 3 and "Action servers: 1" in info) or time.monotonic() > deadline:
                    break
    finally:
        shared.communicate("")
    assert (nodes, "Action servers: 1" in info) == (["/from_env", "/other", "/with_server"], True), info


def test_invalid_node_name_is_rejected_before_connecting():
    unreachable = "tcp/127.0.0.1:1"
    for name in ("", "1a", "a-b", "/a", "节点", "a" * 256):
        with pytest.raises(ValueError, match="节点名"):
            rosz.connect(unreachable, node_name=name)
    env = {**os.environ, "ROSZ_ROUTER": unreachable, "ROSZ_NODE_NAME": "a-b"}
    out = subprocess.run([sys.executable, "-c", "import rosz; rosz.shared()"], capture_output=True, text=True, env=env, timeout=60)
    assert "ValueError: 节点名" in out.stderr


def test_outcome_follows_what_handler_returns(rz, caplog):
    def accept(goal):
        if goal.order < 0:
            raise RuntimeError("accept 坏了")
        return goal.order != 0

    def handler(goal, _handle):
        result = rosz.message_class(f"{FIBONACCI}_Result")(sequence=[goal.order])
        if goal.order == 2:
            return rosz.Aborted(result)
        if goal.order == 3:
            raise KeyError("handler 坏了")
        if goal.order == 4:
            return {"sequence": "不是数组"}
        if goal.order == 5:
            return rosz.Canceled(result)  # 没有取消请求
        return result

    def on_failure(error, result):
        result.sequence = [-1, int(getattr(error, "path", "") == "sequence")]
        return result

    orders = {"拒绝": 0, "accept 出错": -1, "成功": 1, "中止": 2, "handler 出错": 3, "结果不合定义": 4, "未请求就 Canceled": 5}
    steps = []
    for name, order in orders.items():
        steps += [["send", name, {"order": order}], ["result", name, 1]]
    with rz.create_action_server(FIBONACCI, "/rosz/outcomes", handler, accept=accept, on_failure=on_failure):
        outputs = rclpy_client("/rosz/outcomes", *steps)
    got = {
        name: (sent["accepted"], status, result["sequence"])
        for name, sent, [[status, result]] in zip(orders, outputs[::2], outputs[1::2])
    }
    assert got == {
        "拒绝": (False, UNKNOWN, []),
        "accept 出错": (False, UNKNOWN, []),
        "成功": (True, SUCCEEDED, [1]),
        "中止": (True, ABORTED, [2]),
        "handler 出错": (True, ABORTED, [-1, 0]),
        "结果不合定义": (True, ABORTED, [-1, 1]),
        "未请求就 Canceled": (True, ABORTED, [5]),
    }
    assert logged_errors(caplog, 4) == ["RuntimeError", "KeyError", "EncodeError", "RuntimeError"]


def test_cancel_by_id_all_or_stamp(rz):
    def until_canceled(goal, handle):
        handle.publish_feedback({"sequence": []})
        while not handle.cancel_requested:
            time.sleep(0.01)
        result = {"sequence": [goal.order]}
        return rosz.Canceled(result) if goal.order else result  # 0: 取消请求到了也照常完成

    with rz.create_action_server(FIBONACCI, "/rosz/cancel", until_canceled):
        outputs = rclpy_client(
            "/rosz/cancel",
            *(["send", "时刻", {"order": 1}], ["feedback", "时刻", 1], ["cancel_before", "时刻", -1]),
            # 应答里的接受时刻就是按时刻取消所比的时刻
            *(["cancel_before", "时刻", 0], ["result", "时刻", 1], ["cancel", "时刻"]),
            *(["send", "id", {"order": 2}], ["feedback", "id", 1], ["cancel", "id"], ["result", "id", 1]),
            *(["send", "全部", {"order": 0}], ["feedback", "全部", 1], ["cancel_all"], ["result", "全部", 1]),
        )
    cancels = [(output["code"], output["goals"]) for output in outputs if "code" in output]
    assert cancels == [(NONE, []), (NONE, ["时刻"]), (GOAL_TERMINATED, []), (NONE, ["id"]), (NONE, ["全部"])]
    results = [outputs[index][0] for index in (4, 9, 13)]
    assert results == [[CANCELED, {"sequence": [1]}], [CANCELED, {"sequence": [2]}], [SUCCEEDED, {"sequence": [0]}]]


def test_on_cancel_interrupts_blocked_handler(rz, caplog):
    calls = []

    def blocked(_goal, handle):
        stopped = threading.Event()
        handle.on_cancel(lambda: calls.append("被换下的"))
        handle.on_cancel(stopped.set)
        handle.publish_feedback({"sequence": []})
        assert stopped.wait(20)
        # 取消已经到了: 登记时也调, 调完才返回
        handle.on_cancel(lambda: calls.append("取消之后登记的"))
        calls.append("登记返回")
        handle.on_cancel(lambda: 1 / 0)

    def withdrawn(_goal, handle):
        handle.on_cancel(lambda: calls.append("已撤掉的"))
        handle.on_cancel(None)
        handle.publish_feedback({"sequence": []})
        while not handle.cancel_requested:
            time.sleep(0.01)

    def returns_during_hook(_goal, handle):
        entered = threading.Event()

        def stop():
            entered.set()
            time.sleep(1)
            calls.append("登记的函数返回")

        handle.on_cancel(stop)
        handle.publish_feedback({"sequence": []})
        assert entered.wait(20)

    def after_hook(_goal, handle):
        calls.append("下一个 goal 开始")
        handle.publish_feedback({"sequence": []})
        while not handle.cancel_requested:
            time.sleep(0.01)

    phases = [blocked, withdrawn, returns_during_hook, after_hook]

    def handler(goal, handle):
        phases[goal.order](goal, handle)
        return rosz.Canceled({"sequence": []})

    steps = []
    for order in range(len(phases)):
        name = str(order)
        steps += [["send", name, {"order": order}], ["feedback", name, 1], ["cancel", name], ["result", name, 1]]
    with rz.create_action_server(FIBONACCI, "/rosz/on_cancel", handler):
        outputs = rclpy_client("/rosz/on_cancel", *steps)
    assert [output[0][0] for output in outputs[3::4]] == [CANCELED] * len(phases)
    assert calls == ["取消之后登记的", "登记返回", "登记的函数返回", "下一个 goal 开始"]
    assert logged_errors(caplog, 1) == ["ZeroDivisionError"]


def test_control_path_answers_while_handler_holds_gil(rz):
    def hold_gil(_goal, handle):
        handle.publish_feedback({"sequence": []})
        ctypes.PyDLL(None).sleep(12)  # PyDLL 不释放 GIL
        return {"sequence": [1]}

    with rz.create_action_server(FIBONACCI, "/rosz/hold_gil", hold_gil):
        outputs = rclpy_client(
            "/rosz/hold_gil",
            *(["send", "a", {"order": 1}], ["feedback", "a", 1], ["send", "b", {"order": 1}], ["cancel", "a"]),
            *(["cancel", "a"], ["result", "b", 1], ["result", "a", 2]),
        )
    first, _, second, cancel, cancel_again, unknown, results = outputs
    assert (first["accepted"], second["accepted"]) == (True, False)
    assert [(c["code"], c["goals"]) for c in (cancel, cancel_again)] == [(NONE, ["a"]), (GOAL_TERMINATED, [])]
    assert max(output["sec"] for output in (first, second, cancel, cancel_again)) < QUICK_SEC
    # 多方同时等同一个 goal 的结果; 取消请求到了也照常完成
    assert (unknown, results) == ([[UNKNOWN, {"sequence": []}]], [[SUCCEEDED, {"sequence": [1]}]] * 2)


def test_stuck_accept_is_answered_as_rejection(rz, caplog):
    release = threading.Event()

    def accept(goal):
        return goal.order == 0 or release.wait(60)

    with rz.create_action_server(FIBONACCI, "/rosz/stuck_accept", lambda goal, _handle: {"sequence": [1]}, accept=accept):
        outputs = rclpy_client(
            "/rosz/stuck_accept",
            *(["send", "a", {"order": 0}], ["result", "a", 1]),
            # 超时按拒绝, 之后直到 accept 返回都直接拒绝, 别的请求照常
            *(["send", "b", {"order": 1}], ["send", "c", {"order": 0}], ["result", "a", 1], ["cancel", "a"]),
        )
        errors = logged_errors(caplog, 1)
        release.set()
        deadline = time.monotonic() + 20
        while not (again := rclpy_client("/rosz/stuck_accept", ["send", "d", {"order": 0}])[0])["accepted"]:
            assert time.monotonic() < deadline
    first, result, stuck, rejected, result_again, cancel = outputs
    assert [sent["accepted"] for sent in (first, stuck, rejected, again)] == [True, False, False, True]
    assert 4.5 < stuck["sec"] < 9 and max(rejected["sec"], cancel["sec"]) < QUICK_SEC
    assert (result_again, cancel["code"], errors) == (result, GOAL_TERMINATED, ["RuntimeError"])


def test_stuck_on_cancel_blocks_only_its_goal(rz):
    release = threading.Event()

    def handler(_goal, handle):
        entered = threading.Event()
        handle.on_cancel(lambda: (entered.set(), release.wait(60)))
        handle.publish_feedback({"sequence": []})
        assert entered.wait(20)
        return rosz.Canceled({"sequence": []})

    with rz.create_action_server(FIBONACCI, "/rosz/stuck_hook", handler) as server:
        sent, _, cancel, cancel_again, busy = rclpy_client(
            "/rosz/stuck_hook",
            *(["send", "a", {"order": 0}], ["feedback", "a", 1], ["cancel", "a"], ["cancel", "a"]),
            ["send", "b", {"order": 0}],
        )
        started = time.monotonic()
        server.destroy(timeout_sec=0.5)
        destroy_sec = time.monotonic() - started
    release.set()
    assert [sent["accepted"], cancel["code"], cancel_again["code"], busy["accepted"]] == [True, NONE, GOAL_TERMINATED, False]
    assert max(cancel["sec"], cancel_again["sec"], busy["sec"]) < QUICK_SEC and destroy_sec < 3


def test_result_is_kept_until_timeout(rz):
    with rz.create_action_server(FIBONACCI, "/rosz/expiry", fibonacci, result_timeout_sec=3):
        _, kept, kept_again, _, expired, cancel = rclpy_client(
            "/rosz/expiry",
            *(["send", "a", {"order": 3}], ["result", "a", 1], ["result", "a", 1], ["sleep", 4], ["result", "a", 1]),
            ["cancel", "a"],
        )
        # 晚到的订阅端取到最近一次 status
        topic = "/rosz/expiry/_action/status action_msgs/msg/GoalStatusArray"
        listen = in_container(f"cd /rosz/scripts/jazzy && python3 -B listen.py {topic} --transient-local --depth 1")
    assert (kept, kept_again) == ([[SUCCEEDED, {"sequence": [0, 1, 1]}]],) * 2
    assert (expired, cancel["code"]) == ([[UNKNOWN, {"sequence": []}]], UNKNOWN_GOAL_ID)
    assert [goal["status"] for goal in json.loads(listen.stdout.splitlines()[1])["status_list"]] == [SUCCEEDED]


def wait_until_gone(name):
    """等别的会话看不到这个 action (撤销经 router 传来要一点时间)."""
    other = rosz.connect()
    deadline = time.monotonic() + 5
    while any(topic.name.startswith(f"{name}/_action/") for topic in other.topics()):
        assert time.monotonic() < deadline
        time.sleep(0.01)


def test_destroy_cancels_goal_and_sends_its_result(rz):
    handling = threading.Event()

    def until_canceled(_goal, handle):
        stopped = threading.Event()
        handle.on_cancel(stopped.set)
        handle.publish_feedback({"sequence": []})
        handling.set()
        assert stopped.wait(20)
        time.sleep(1)
        return rosz.Canceled({"sequence": [1]})

    server = rz.create_action_server(FIBONACCI, "/rosz/destroyed", until_canceled)
    with ThreadPoolExecutor(1) as pool:
        client = pool.submit(rclpy_client, "/rosz/destroyed", ["send", "a", {"order": 1}], ["result", "a", 1])
        assert handling.wait(20)
        time.sleep(2)  # 让 rclpy 发出 GetResult
        server.destroy(timeout_sec=20)
        _, result = client.result(timeout=40)
    wait_until_gone("/rosz/destroyed")
    assert result == [[CANCELED, {"sequence": [1]}]]


def test_destroy_returns_at_timeout(rz, caplog):
    handling, release = threading.Event(), threading.Event()

    def stuck(_goal, handle):
        handling.set()
        release.wait(30)
        handle.publish_feedback({"sequence": []})  # 已撤销: 不发也不抛异常
        return {"sequence": []}

    server = rz.create_action_server(FIBONACCI, "/rosz/stuck", stuck)
    rclpy_client("/rosz/stuck", ["send", "a", {"order": 1}])
    assert handling.wait(5)
    started = time.monotonic()
    server.destroy(timeout_sec=0.5)
    destroy_sec = time.monotonic() - started
    wait_until_gone("/rosz/stuck")
    release.set()
    # 丢弃的结果记日志
    assert (logged_errors(caplog, 1), destroy_sec < 3) == (["RuntimeError"], True)


def test_destroy_in_handler_still_sends_result(rz):
    def handler(_goal, handle):
        handle.publish_feedback({"sequence": []})
        time.sleep(2)  # 让 rclpy 发出 GetResult
        server.destroy()
        while not handle.cancel_requested:
            time.sleep(0.01)
        return {"sequence": [1]}

    server = rz.create_action_server(FIBONACCI, "/rosz/self_destroyed", handler)
    _, result = rclpy_client("/rosz/self_destroyed", ["send", "a", {"order": 1}], ["result", "a", 1])
    wait_until_gone("/rosz/self_destroyed")
    assert result == [[SUCCEEDED, {"sequence": [1]}]]


def test_goal_id_matches_unique_identifier_message(rz):
    goal_ids = []

    def handler(_goal, handle):
        goal_ids.append(handle.goal_id)
        return {"sequence": []}

    with rz.create_action_server(FIBONACCI, "/rosz/goal_id", handler) as server:
        rclpy_client("/rosz/goal_id", ["send", "a", {"order": 1}], ["result", "a", 1])
        with pytest.raises(LookupError):
            rz.create_action_server("nope/action/Nope", "/rosz/nope", handler)
        with pytest.raises(ValueError):
            rz.create_action_server(FIBONACCI, "/rosz/bad name", handler)
        status = in_container(
            "cd /rosz/scripts/jazzy && python3 -B listen.py /rosz/goal_id/_action/status"
            " action_msgs/msg/GoalStatusArray --transient-local --depth 1"
        )
        names = (server.action_name, server.action_type)
    (goal,) = json.loads(status.stdout.splitlines()[1])["status_list"]
    uuid = rosz.message_class("unique_identifier_msgs/msg/UUID")(**goal["goal_info"]["goal_id"])
    assert (goal_ids, names) == ([uuid], ("/rosz/goal_id", FIBONACCI))


# 主线程做完就结束时: 一个 handler 登记了 on_cancel 后占着 GIL 空转, 一个不停地发 feedback; 一个的 on_cancel 函数没返回,
# handler 停在再次登记里等它; 一个的 accept 没返回
EXIT_WITH_GOALS_RUNNING = """
import logging, threading, time, rosz

logging.getLogger("rosz").disabled = True  # accept 超时的日志
session = rosz.shared()
session.add_msg_dirs([{msg_dir!r}])
running = {{name: threading.Event() for name in ("spin", "feedback", "hook", "accept")}}

def spin(goal, handle):
    handle.on_cancel(lambda: None)
    running["spin"].set()
    while True:
        pass

def feedback(goal, handle):
    while True:
        handle.publish_feedback({{"sequence": [1, 2, 3]}})
        running["feedback"].set()

def hook(goal, handle):
    entered = threading.Event()

    def nap():
        entered.set()
        while True:
            time.sleep(0.001)

    handle.on_cancel(nap)
    handle.publish_feedback({{"sequence": []}})
    entered.wait()
    running["hook"].set()
    handle.on_cancel(None)

def accept(goal):
    running["accept"].set()
    while True:
        time.sleep(0.001)

servers = [session.create_action_server({action_type!r}, f"/rosz/exit/{{f.__name__}}", f) for f in (feedback, hook, spin)]
servers.append(session.create_action_server({action_type!r}, "/rosz/exit/accept", print, accept=accept))
print("就绪", flush=True)
assert all(event.wait(30) for event in running.values())
print("退出", flush=True)
"""


def test_process_exits_cleanly_with_goals_running():
    code = EXIT_WITH_GOALS_RUNNING.format(msg_dir=str(REPO / "messages/test"), action_type=FIBONACCI)
    send = ["send", "a", {"order": 1}]
    results = []
    for _ in range(3):
        process = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            assert process.stdout.readline() == "就绪\n"
            rclpy_client("/rosz/exit/feedback", send)
            rclpy_client("/rosz/exit/hook", send, ["feedback", "a", 1], ["cancel", "a"])
            rclpy_client("/rosz/exit/accept", send)  # 5 s 后按拒绝应答, accept 仍没返回
            rclpy_client("/rosz/exit/spin", send)
            stdout, stderr = process.communicate(timeout=60)
        finally:
            process.kill()
        results.append((process.returncode, stdout, stderr))
    assert results == [(0, "退出\n", "")] * 3
