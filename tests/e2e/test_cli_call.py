"""互通测试: `rosz call` 与 `rosz send-goal`. 对端为容器内 rclpy 的 server, 本进程与另一进程里的 rosz server.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名).
"""

import json
import os
import signal
import subprocess
import time
from contextlib import contextmanager

import pytest
from test_action_client import MSG_DIR, REFUSES_CANCEL, REJECTED, SLOW_ACCEPT, UNTIL_CANCELED, Server
from test_service import rclpy_server

import rosz
from rosz import GoalStatus

UNCONFIRMED = "取消没有确认, goal 可能仍在执行"


@pytest.fixture(scope="module")
def rz():
    return rosz.connect(msg_dirs=[MSG_DIR])


def cli(*args, stdin=""):
    """跑完的退出码, stdout 各行的 JSON, stderr."""
    command = [os.environ["ROSZ_BIN"], "--msg-dir", MSG_DIR, *args]
    out = subprocess.run(command, input=stdin, capture_output=True, text=True, timeout=60)
    return out.returncode, [json.loads(line) for line in out.stdout.splitlines()], out.stderr


# ---------------- call ----------------


def test_call_reaches_rclpy_service():
    with rclpy_server("/rclpy/cli_call"):
        from_argument = cli("call", "/rclpy/cli_call", '{"data": true}')
        from_stdin = cli("call", "rclpy/cli_call", "--type", "std_srvs/srv/SetBool", stdin="{}")
    assert from_argument == (0, [{"success": True, "message": "rclpy True"}], "")
    assert from_stdin == (0, [{"success": False, "message": "rclpy False"}], "")


def test_call_fills_missing_fields_and_keeps_precision(rz):
    received = []
    # float64_value 用默认的 serde_json 解析会差最后一位
    sent = {"int64_value": -(2**63), "uint64_value": 2**64 - 1, "float64_value": 0.12088995980580641}
    parameter = {"name": "a", "value": {"integer_value": 2**53 + 1, "byte_array_value": [0, 255], "bool_array_value": [True]}}

    def on_call(request, response):
        received.append(json.loads(json.dumps(request.to_dict(), default=list)))
        return response

    def echo(request, _response):
        return request.to_dict()

    with rz.create_service("rcl_interfaces/srv/SetParameters", "/rosz/cli_nested", on_call):
        # 数组里的消息也可以缺字段
        nested = cli("call", "/rosz/cli_nested", json.dumps({"parameters": [parameter, {"value": {"type": 4}}, {}]}))
    with rz.create_service("nav_msgs/srv/GetPlan", "/rosz/cli_plan", on_call):
        cli("call", "/rosz/cli_plan", '{"goal": {"pose": {"position": {"x": 1}}}}')
    with rz.create_service("test_msgs/srv/BasicTypes", "/rosz/cli_basic", echo):
        _, [basic], _ = cli("call", "/rosz/cli_basic", json.dumps(sent))

    zero = {
        "type": 0, "bool_value": False, "integer_value": 0, "double_value": 0.0, "string_value": "", "byte_array_value": [],
        "bool_array_value": [], "integer_array_value": [], "double_array_value": [], "string_array_value": [],
    }  # fmt: skip
    assert nested == (0, [{"results": []}], "")
    assert received[0] == {
        "parameters": [
            {"name": "a", "value": {**zero, **parameter["value"]}},
            {"name": "", "value": {**zero, "type": 4}},
            {"name": "", "value": zero},
        ]
    }
    header = {"stamp": {"sec": 0, "nanosec": 0}, "frame_id": ""}
    origin = {"x": 0.0, "y": 0.0, "z": 0.0}
    orientation = {**origin, "w": 0.0}
    assert received[1] == {
        "start": {"header": header, "pose": {"position": origin, "orientation": orientation}},
        "goal": {"header": header, "pose": {"position": {**origin, "x": 1.0}, "orientation": orientation}},
        "tolerance": 0.0,
    }
    assert {name: basic[name] for name in sent} == sent


def test_call_exit_codes_tell_usage_errors_from_failures(rz):
    set_bool = "std_srvs/srv/SetBool"

    def on_call(_request, response):
        time.sleep(1)
        return response

    def error_of(*args):
        code, [output], _ = cli("call", *args)
        return code, output["error"]

    with (
        rz.create_service(set_bool, "/rosz/cli_slow", on_call),
        rz.create_service(set_bool, "/rosz/cli_two_types", on_call),
        rz.create_service("std_srvs/srv/Trigger", "/rosz/cli_two_types", on_call),
    ):
        errors = [
            error_of("/rosz/cli_slow"),
            error_of("/rosz/cli_slow", "{"),
            error_of("/rosz/cli_slow", "[]"),
            error_of("/rosz/cli_slow", '{"data": 1}'),
            error_of("/rosz/cli_slow", '{"data": true, "date": true}'),
            error_of("/rosz/cli_slow", "{}", "--type", "nope_msgs/srv/Nope"),
            error_of("/rosz/cli_two_types", "{}"),
            error_of("/rosz/cli_slo", "{}"),
            error_of("/rosz/cli_slow", "{}", "--type", "std_srvs/srv/Trigger"),
            error_of("/rosz/cli_slow", "{}", "--timeout", "0.2"),
        ]
        bad_timeout = cli("call", "/rosz/cli_slow", "{}", "--timeout", "nan")[0]
        chosen = cli("call", "/rosz/cli_two_types", "{}", "--type", set_bool)[0]
        # 伪终端里没有 JSON 时不等输入
        terminal = subprocess.run(
            ["script", "-qec", f"{os.environ['ROSZ_BIN']} call /rosz/cli_slow", "/dev/null"],
            capture_output=True, text=True, timeout=10,
        )  # fmt: skip
    assert [(code, error["kind"]) for code, error in errors] == [
        (2, "invalid_json"),
        (2, "invalid_json"),
        (2, "encode"),
        (2, "encode"),
        (2, "encode"),
        (2, "unknown_type"),
        (2, "ambiguous_type"),
        (1, "unknown_name"),
        (1, "service_unavailable"),
        (1, "timeout"),
    ]
    messages = [error["message"] for _, error in errors]
    assert ("字段 date" in messages[4], "合法字段: data" in messages[4], "--type" in messages[7]) == (True, True, True)
    assert (errors[6][1]["candidates"], errors[7][1]["candidates"][0]) == ([set_bool, "std_srvs/srv/Trigger"], "/rosz/cli_slow")
    assert (bad_timeout, chosen, terminal.returncode, "没有给 JSON" in terminal.stdout) == (2, 0, 2, True)


# ---------------- send-goal ----------------


@contextmanager
def sending(server, order, *args):
    """发出 goal 后的 rosz send-goal 进程."""
    command = [os.environ["ROSZ_BIN"], "--msg-dir", MSG_DIR, "send-goal", server.name, json.dumps({"order": order}), *args]
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        assert "已发出" in process.stderr.readline()
        yield process
    finally:
        process.kill()


def finish(process):
    """退出码, stdout 最后一行的 JSON, 它之前是否都是 feedback, 余下的 stderr, 到退出用了多少秒."""
    started = time.monotonic()
    stdout, stderr = process.communicate(timeout=30)
    elapsed = time.monotonic() - started
    *feedback, last = [json.loads(line) for line in stdout.splitlines()]
    return process.returncode, last, all(list(line) == ["feedback"] for line in feedback), stderr, elapsed


@pytest.mark.parametrize("kind", ["rclpy", "rosz"])
def test_send_goal_prints_feedback_then_result(kind):
    with Server(kind, f"/{kind}/cli_goal") as server:
        completed = cli("send-goal", server.name, stdin='{"order": 5}')
        # 缺的字段为零值
        zero = cli("send-goal", server.name, "{}")
        rejected = cli("send-goal", server.name, json.dumps({"order": REJECTED}))
        bad_goal = cli("send-goal", server.name, '{"order": 1.5}')
    sequences = [[0, 1, 1], [0, 1, 1, 2], [0, 1, 1, 2, 3]]
    result = {"status": "SUCCEEDED", "result": {"sequence": sequences[-1]}}
    assert completed[:2] == (0, [*({"feedback": {"sequence": sequence}} for sequence in sequences), result])
    assert zero[:2] == (0, [{"status": "SUCCEEDED", "result": {"sequence": [0, 1]}}])
    assert (rejected[0], rejected[1][0]["error"]["kind"], UNCONFIRMED in rejected[2]) == (1, "goal_rejected", False)
    assert (bad_goal[0], "字段 order" in bad_goal[1][0]["error"]["message"]) == (2, True)


@pytest.mark.parametrize("kind", ["rclpy", "rosz"])
@pytest.mark.parametrize("signum", [signal.SIGINT, signal.SIGTERM, signal.SIGHUP])
def test_signal_cancels_executing_goal(kind, signum):
    with Server(kind, f"/{kind}/cli_signal") as server, sending(server, UNTIL_CANCELED) as process:
        # 管道里也立即收到
        assert json.loads(process.stdout.readline()) == {"feedback": {"sequence": [UNTIL_CANCELED]}}
        # 紧接着重复的一个 (包装程序常转发) 不算第二次
        process.send_signal(signum)
        time.sleep(0.05)
        process.send_signal(signum)
        code, last, is_feedback_first, stderr, elapsed = finish(process)
        event = server.next_event()
    assert event == [UNTIL_CANCELED, GoalStatus.CANCELED]
    assert (code, last, is_feedback_first) == (1, {"status": "CANCELED", "result": {"sequence": [UNTIL_CANCELED]}}, True)
    assert (signum.name in stderr, "server 已接受" in stderr, UNCONFIRMED in stderr, elapsed < 5) == (True, True, False, True)


@pytest.mark.parametrize("kind", ["rclpy", "rosz"])
def test_interrupt_before_acceptance_cancels_goal_accepted_later(kind):
    with Server(kind, f"/{kind}/cli_slow_accept") as server, sending(server, SLOW_ACCEPT) as process:
        time.sleep(0.5)
        process.send_signal(signal.SIGINT)
        code, last, _, stderr, _ = finish(process)
        event = server.next_event()
    assert event == [SLOW_ACCEPT, GoalStatus.CANCELED]
    assert (code, last["status"], UNCONFIRMED in stderr) == (1, "CANCELED", False)


def test_refused_cancel_is_reported():
    with Server("rclpy", "/rclpy/cli_refuse") as server, sending(server, REFUSES_CANCEL) as process:
        time.sleep(1)
        process.send_signal(signal.SIGINT)
        code, last, _, stderr, _ = finish(process)
    assert (code, last["error"]["kind"]) == (1, "interrupted")
    assert ("server 拒绝取消" in stderr, UNCONFIRMED in stderr) == (True, True)


def test_timeout_cancels_goal():
    with Server("rosz", "/rosz/cli_timeout") as server, sending(server, UNTIL_CANCELED, "--timeout", "1") as process:
        code, last, _, stderr, _ = finish(process)
        event = server.next_event()
    assert event == [UNTIL_CANCELED, GoalStatus.CANCELED]
    assert (code, last["status"], "1 s 内没有结束" in stderr, UNCONFIRMED in stderr) == (1, "CANCELED", True, False)


@pytest.mark.parametrize(("signal_count", "limit_sec"), [(1, 12), (2, 3)])
def test_unanswered_cancel_exits_in_limited_time(signal_count, limit_sec):
    with Server("rosz", "/rosz/cli_stuck") as server, sending(server, UNTIL_CANCELED) as process:
        process.stdout.readline()
        server.signal("STOP")
        for _ in range(signal_count):
            process.send_signal(signal.SIGINT)
            time.sleep(1)
        started = time.monotonic()
        _, stderr = process.communicate(timeout=30)
        elapsed = time.monotonic() - started
    assert (process.returncode, UNCONFIRMED in stderr, elapsed < limit_sec) == (1, True, True)


def test_lost_server_is_reported():
    with Server("rosz", "/rosz/cli_lost") as server, sending(server, UNTIL_CANCELED) as process:
        process.stdout.readline()
        server.kill()
        code, last, _, stderr, _ = finish(process)
    assert (code, last["error"]["kind"], UNCONFIRMED in stderr) == (1, "server_lost", True)
