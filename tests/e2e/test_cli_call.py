"""互通测试: `rosz call` 与 `rosz send-goal`. 对端为容器内 rclpy 的 server, 本进程与另一进程里的 rosz server.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名).
"""

import json
import os
import subprocess
import time

import pytest
from test_action_client import MSG_DIR
from test_service import rclpy_server

import rosz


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
