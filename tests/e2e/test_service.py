"""互通测试: 服务. rosz server 由 jazzy 容器内 rclpy client 与 `ros2 service call` 调, rosz client 调容器内 rclpy server.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名). 容器内 rclpy 对端见 scripts/jazzy/service.py,
带 Receipt 回执的 erban 服务 (使用方约定, 经 on_failure 填) 用 scripts/jazzy/erban_interfaces.sh 现编.
"""

import json
import os
import shlex
import subprocess
import sys
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
REPO = Path(__file__).resolve().parents[2]
ERBAN_SETUP = "source /ws/erban/share/erban_interfaces/local_setup.bash"


@pytest.fixture(scope="module")
def rz():
    return rosz.connect(msg_dirs=[str(REPO / "messages/test")])


def in_container(command, timeout=30):
    full = f"source /env.sh; {ERBAN_SETUP} 2>/dev/null; {command}"
    return subprocess.run(["docker", "exec", CONTAINER, "bash", "-c", full], capture_output=True, text=True, timeout=timeout)


def rclpy_call(srv_type, name, *requests):
    """容器内 rclpy client 依次调用, 返回各应答 (dict)."""
    args = shlex.join(["/rosz/scripts/jazzy/service.py", "client", srv_type, name, *map(json.dumps, requests)])
    out = in_container(f"cd /rosz/scripts/jazzy && python3 {args}")
    return [json.loads(line) for line in out.stdout.splitlines()]


def set_bool(request, response):
    response.success = not request.data
    response.message = f"rosz {request.data} {threading.current_thread() is threading.main_thread()}"
    return response


def test_rclpy_client_calls_rosz_server(rz):
    with rz.create_service("std_srvs/srv/SetBool", "/rosz/set_bool", set_bool):
        got = rclpy_call("std_srvs/srv/SetBool", "/rosz/set_bool", {"data": True}, {"data": False})
    # handler 不在主线程跑; 两次调用 (请求序号 1, 2) 都应答到
    assert got == [{"success": False, "message": "rosz True False"}, {"success": True, "message": "rosz False False"}]


def test_rclpy_client_round_trips_all_basic_types(rz):
    request = {
        "bool_value": True, "byte_value": 255, "char_value": 65, "float32_value": 1.5, "float64_value": -2.25,
        "int8_value": -128, "uint8_value": 255, "int16_value": -3, "uint16_value": 65535, "int32_value": -(2**31),
        "uint32_value": 2**32 - 1, "int64_value": -(2**63), "uint64_value": 2**64 - 1, "string_value": "你好",
    }  # fmt: skip

    def echo(req, _response):
        return req.to_dict()

    with rz.create_service("test_msgs/srv/BasicTypes", "/rosz/basic", echo):
        got = rclpy_call("test_msgs/srv/BasicTypes", "/rosz/basic", request)
    assert got == [request]


def test_ros2_service_call_reaches_rosz_server(rz):
    with rz.create_service("std_srvs/srv/SetBool", "/rosz/cli_set_bool", set_bool):
        out = in_container("ros2 service call /rosz/cli_set_bool std_srvs/srv/SetBool '{data: true}'")
    assert "SetBool_Response(success=False, message='rosz True False')" in out.stdout


@contextmanager
def rclpy_server(name, delay_sec=0.0):
    """容器内的 rclpy SetBool 服务端 (每次应答前等 delay_sec), 出 with 时 (或提前经 kill()) 强杀."""
    peer = subprocess.Popen(
        ["docker", "exec", CONTAINER, "bash", "-c", f"source /env.sh; exec python3 /rosz/scripts/jazzy/service.py server {name} {delay_sec}"],
        stdout=subprocess.PIPE,
        text=True,
    )

    def kill():
        in_container(f"pkill -9 -f 'service[.]py server {name} '")
        peer.wait(timeout=10)

    try:
        assert peer.stdout.readline().strip() == "ready"
        yield kill
    finally:
        kill()


def outcome_of(call):
    """调用的应答 (dict), 或抛出的 rosz.CallError 的类型."""
    try:
        return call().to_dict()
    except rosz.CallError as error:
        return type(error)


def test_rosz_client_calls_rclpy_server(rz):
    with rclpy_server("/rclpy/set_bool"):
        client = rz.create_client("std_srvs/srv/SetBool", "/rclpy/set_bool")
        request, response = (rosz.message_class(f"std_srvs/srv/SetBool_{part}") for part in ("Request", "Response"))
        got = [client.wait_for_service(timeout_sec=10), client.call(request(data=True), timeout_sec=10)]
        with pytest.raises(rosz.EncodeError, match="SetBool_Request, 实为 std_srvs/srv/SetBool_Response"):
            client.call(response())
    assert got == [True, response(success=True, message="rclpy True")]


def test_call_right_after_connect_finds_server():
    with rclpy_server("/rclpy/fresh"):
        rosz.connect().create_client("std_srvs/srv/SetBool", "/rclpy/fresh").wait_for_service(timeout_sec=10)
        # 服务端已在图里: 每次都用新会话, 连上就调
        got = [
            outcome_of(lambda: rosz.connect().create_client("std_srvs/srv/SetBool", "/rclpy/fresh").call({"data": True}, timeout_sec=10))
            for _ in range(20)
        ]
    assert got == [{"success": True, "message": "rclpy True"}] * 20


def test_call_failures_tell_unsent_from_unknown_outcome(rz):
    nobody = rz.create_client("std_srvs/srv/SetBool", "/rosz/nobody")
    with rclpy_server("/rclpy/slow", delay_sec=60) as kill:
        client = rz.create_client("std_srvs/srv/SetBool", "/rclpy/slow")
        ready = [client.wait_for_service(timeout_sec=10), nobody.wait_for_service(timeout_sec=0.5)]
        started = time.monotonic()
        got = [
            outcome_of(lambda: nobody.call({"data": True}, timeout_sec=30)),
            outcome_of(lambda: client.call({"data": True}, timeout_sec=0.5)),
        ]
        # 服务端在调用途中死掉, 远早于应答与调用时限
        killer = threading.Timer(1, kill)
        killer.start()
        got.append(outcome_of(lambda: client.call({"data": True}, timeout_sec=50)))
        elapsed = time.monotonic() - started
        # ServerLost 之后图里已没有它: 紧接着再调不会又发给死掉的服务端
        got.append(outcome_of(lambda: client.call({"data": True}, timeout_sec=30)))
        killer.join()
    assert (ready, got, elapsed < 20) == (
        [True, False],
        [rosz.ServiceUnavailable, rosz.CallTimeout, rosz.ServerLost, rosz.ServiceUnavailable],
        True,
    )


def test_on_failure_fills_project_receipt(rz):
    """回执是使用方的约定: rosz 只把错误与零值应答交给 on_failure."""
    subprocess.run([str(REPO / "scripts/jazzy/erban_interfaces.sh"), CONTAINER], check=True)

    def get_preset(request, response):
        if request.name == "boom":
            raise RuntimeError("预设坏了")
        if request.name == "bad":
            return {"preset_yaml": 1}
        response.preset_yaml = f"name: {request.name}"
        return response

    def fill_receipt(error, response):
        detail = {"path": error.path} if isinstance(error, rosz.EncodeError) else {"lines": traceback.format_tb(error.__traceback__)}
        response.receipt = {"code": 5, "message": str(error), "detail_json": json.dumps(detail)}
        return response

    with rz.create_service("erban_interfaces/srv/GetPreset", "/rosz/get_preset", get_preset, on_failure=fill_receipt):
        ok, failed, bad = rclpy_call(
            "erban_interfaces/srv/GetPreset",
            "/rosz/get_preset",
            *({"preset_type": "mpc", "name": name} for name in ("home", "boom", "bad")),
        )
    boom_lines = json.loads(failed["receipt"]["detail_json"])["lines"]
    assert (ok, failed["receipt"]["code"], failed["receipt"]["message"], "get_preset" in boom_lines[-1]) == (
        {"receipt": {"code": 0, "message": "", "detail_json": ""}, "preset_yaml": "name: home"},
        5,
        "预设坏了",
        True,
    )
    assert (bad["receipt"]["code"], json.loads(bad["receipt"]["detail_json"])) == (5, {"path": "receipt"})


def test_failed_handler_gets_zero_response_and_logs_traceback(rz, caplog):
    def boom(_request, _response):
        raise RuntimeError("坏了")

    def bad_hook(_error, _response):
        raise RuntimeError("钩子也坏了")

    with rz.create_service("std_srvs/srv/SetBool", "/rosz/boom", boom), rz.create_service(
        "std_srvs/srv/SetBool", "/rosz/bad_hook", boom, on_failure=bad_hook
    ):
        clients = [rz.create_client("std_srvs/srv/SetBool", name) for name in ("/rosz/boom", "/rosz/bad_hook")]
        got = [c.wait_for_service(timeout_sec=5) and c.call({"data": True}, timeout_sec=5).to_dict() for c in clients]
    logged = [str(record.exc_info[1]) for record in caplog.records if record.name == "rosz"]
    assert (got, logged) == ([{"success": False, "message": ""}] * 2, ["坏了", "坏了", "钩子也坏了"])


@pytest.mark.parametrize(
    ("timeout_sec", "outcome"),
    [(10, {"success": True, "message": "做完了"}), (0.5, rosz.ServerLost)],
    ids=["等在途请求应答后退出", "到时限就退出"],
)
def test_destroy_waits_for_running_handler_up_to_timeout(rz, timeout_sec, outcome):
    handling, release = threading.Event(), threading.Event()

    def slow(_request, _response):
        handling.set()
        release.wait(2 if timeout_sec > 2 else 30)
        return {"success": True, "message": "做完了"}

    # 用另一个会话调: 同会话里服务端 token 的撤销不经 router
    client = rosz.connect().create_client("std_srvs/srv/SetBool", "/rosz/destroyed")
    service = rz.create_service("std_srvs/srv/SetBool", "/rosz/destroyed", slow)
    assert client.wait_for_service(timeout_sec=5)
    with ThreadPoolExecutor(1) as pool:
        call = pool.submit(outcome_of, lambda: client.call({"data": True}, timeout_sec=25))
        assert handling.wait(5)
        started = time.monotonic()
        service.destroy(timeout_sec=timeout_sec)
        destroy_sec = time.monotonic() - started
        got = call.result(timeout=20)
    release.set()
    # token 的撤销经 router 传到另一个会话要一点时间
    deadline = time.monotonic() + 5
    while client.service_is_ready() and time.monotonic() < deadline:
        time.sleep(0.01)
    assert (got, destroy_sec < 5, client.service_is_ready()) == (outcome, True, False)


# 共享会话进程的退出: 主线程做完就结束, 守护线程停在 rosz 的阻塞调用里或在转换消息, 两个服务的 callback 正在跑 (一个占着 GIL,
# 一个频繁让出), 一个服务不停地收发带嵌套消息与数组的类型对象
EXIT_WITH_CALLS_IN_FLIGHT = """
import threading, time, rosz

TYPE = "std_srvs/srv/SetBool"
session = rosz.shared()
session.add_msg_dirs([{msg_dir!r}])
assert session is rosz.shared()
ECHO_TYPE = "test_msgs/srv/Arrays"  # 来自 add_msg_dirs
Request, Response = (rosz.message_class(f"{{ECHO_TYPE}}_{{part}}") for part in ("Request", "Response"))

running = [threading.Event(), threading.Event()]

def echo(request, response):
    assert (type(request), type(response)) == (Request, Response)
    response.basic_types_values = request.basic_types_values
    return Response(int32_values=request.int32_values, basic_types_values=response.basic_types_values)

def spin(request, response):
    running[0].set()
    while True:
        pass

def nap(request, response):
    running[1].set()
    while True:
        time.sleep(0.001)

def forever(function):
    def loop():
        while True:
            function()
    threading.Thread(target=loop, daemon=True).start()

services = []
for name, kind, callback, request in (
    ("echo", ECHO_TYPE, echo, Request(int32_values=[1, 2, 3])),
    ("spin", TYPE, spin, {{"data": True}}),
    ("nap", TYPE, nap, {{"data": True}}),
):
    services.append(session.create_service(kind, f"/rosz/exit/{{name}}", callback))
    client = session.create_client(kind, f"/rosz/exit/{{name}}")
    assert client.wait_for_service(timeout_sec=5)
    if name == "echo":
        assert client.call(request).int32_values.tolist() == [1, 2, 3]
    forever(lambda client=client, request=request: client.call(request))
subscription = session.subscribe(["/joint_states"])
forever(lambda: subscription.recv().value)
missing = session.create_client(TYPE, "/rosz/exit/missing")
forever(missing.wait_for_service)
tf = session.tf()
forever(lambda: tf.lookup("nowhere", "never", timeout_sec=1000))
cache = session.cache("/joint_states")
forever(lambda: cache.wait_newer(2**62, timeout_sec=1000))
assert all(event.wait(10) for event in running)
print("退出", flush=True)
"""


def test_shared_session_process_exits_cleanly_with_calls_in_flight():
    code = EXIT_WITH_CALLS_IN_FLIGHT.format(msg_dir=str(REPO / "messages/test"))
    results = [subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=60) for _ in range(5)]
    assert [(r.returncode, r.stdout, r.stderr) for r in results] == [(0, "退出\n", "")] * 5


def test_workers_run_handlers_concurrently(rz):
    def slow(request, response):
        time.sleep(1)
        return response

    with rz.create_service("std_srvs/srv/SetBool", "/rosz/parallel", slow, workers=2):
        client = rz.create_client("std_srvs/srv/SetBool", "/rosz/parallel")
        client.wait_for_service(timeout_sec=5)
        results = []
        threads = [threading.Thread(target=lambda: results.append(client.call({"data": True}))) for _ in range(2)]
        started = time.monotonic()
        for t in threads:
            t.start()
        for t in threads:
            t.join()
    assert (len([r for r in results if r is not None]), time.monotonic() - started < 1.8) == (2, True)


def test_bad_request_and_unknown_type_are_rejected(rz):
    client = rz.create_client("std_srvs/srv/SetBool", "/rosz/set_bool")
    with pytest.raises(rosz.EncodeError) as bad:
        client.call({"data": "yes"})
    with pytest.raises(LookupError) as unknown:
        rz.create_client("nope/srv/Nope", "/rosz/nope")
    assert (bad.value.path, "nope/srv/Nope" in str(unknown.value)) == ("data", True)


def test_invalid_service_name_raises_value_error(rz):
    with pytest.raises(ValueError) as client:
        rz.create_client("std_srvs/srv/SetBool", "/rosz/bad name")
    with pytest.raises(ValueError) as server:
        rz.create_service("std_srvs/srv/SetBool", "/rosz/bad-name", set_bool)
    assert ("bad name" in str(client.value), "bad-name" in str(server.value)) == (True, True)
