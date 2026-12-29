"""互通测试: Zenoh 会话级 `namespace` (`ROSZ_NAMESPACE` / `--namespace` / `namespace=`).

验证 rosz 与 `rmw_zenoh_cpp` 0.2.13 在相同/不同 `namespace` 下的话题, 历史帧, 服务,
发布, CLI, 环境变量及 `peer_interface` 互通与隔离.
由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER, ROSZ_BIN, ROSZ_ROUTER.
"""

import json
import os
import re
import select
import shlex
import subprocess
import sys
import time

import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
ROSZ_BIN = os.environ["ROSZ_BIN"]
NS_A = "NAWA2D11CE21003"
NS_B = "NAWA2D11CE21005"

PUBLISHER_SCRIPT = f"""
import sys, time
import rclpy
from rclpy.qos import DurabilityPolicy, QoSProfile, ReliabilityPolicy
from std_msgs.msg import String
from std_srvs.srv import Trigger

rclpy.init()
node = rclpy.create_node("ns_e2e_pub")
qos_latched = QoSProfile(depth=1, durability=DurabilityPolicy.TRANSIENT_LOCAL, reliability=ReliabilityPolicy.RELIABLE)
pub_live = node.create_publisher(String, "/ns_live", 10)
pub_latched = node.create_publisher(String, "/ns_latched", qos_latched)
pub_latched.publish(String(data="latched_from_a"))
node.create_service(Trigger, "/ns_srv", lambda req, res: (setattr(res, "success", True), setattr(res, "message", "ok_a")) and res)
node.create_subscription(String, "/ns_from_rosz", lambda m: print(f"GOT:{{m.data}}", flush=True), 10)
print("READY", flush=True)
while True:
    pub_live.publish(String(data="live_from_a"))
    rclpy.spin_once(node, timeout_sec=0.1)
"""


@pytest.fixture(scope="module")
def ns_publisher():
    """在 jazzy 容器里起一个带 namespace=NS_A 的 rclpy 发布端与服务端 (client 模式)."""
    cmd = [
        "docker",
        "exec",
        CONTAINER,
        "bash",
        "-c",
        (
            f'source /env.sh; '
            f'export ZENOH_CONFIG_OVERRIDE=\'connect/endpoints=["tcp/127.0.0.1:\'$ROSZ_JAZZY_PORT\'\"];namespace="{NS_A}"\'; '
            f'exec python3 -c {shlex.quote(PUBLISHER_SCRIPT)}'
        ),
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        line = proc.stdout.readline().strip()
        assert line == "READY", f"rclpy 发布端未就绪: {line!r}, stderr={proc.stderr.read()}"
        yield proc
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


def _cli(*args, env=None):
    return subprocess.run([ROSZ_BIN, *args], capture_output=True, text=True, env=env, timeout=30)


def _topic_names(session):
    return {t.name for t in session.topics()}


def test_same_namespace_client_pubsub_latched_service_and_cli(ns_publisher):
    rz = rosz.connect(namespace=NS_A, node_name="ns_client_a")
    deadline = time.monotonic() + 5.0
    while "/ns_live" not in _topic_names(rz) and time.monotonic() < deadline:
        time.sleep(0.1)
    assert "/ns_live" in _topic_names(rz)
    assert "/ns_latched" in _topic_names(rz)
    assert rz.latest("/ns_live", timeout=3.0).value.data == "live_from_a"
    assert rz.latest("/ns_latched", timeout=3.0).value.data == "latched_from_a"

    client = rz.create_client("std_srvs/srv/Trigger", "/ns_srv")
    assert client.wait_for_service(timeout_sec=3.0)
    res = client.call({}, timeout_sec=3.0)
    assert res.success is True and res.message == "ok_a"

    pub = rz.create_publisher("std_msgs/msg/String", "/ns_from_rosz")
    deadline = time.monotonic() + 5.0
    got = ""
    while time.monotonic() < deadline:
        pub.publish({"data": "hello_from_rosz"})
        time.sleep(0.2)
        ready, _, _ = select.select([ns_publisher.stdout], [], [], 0.2)
        if ready:
            got = ns_publisher.stdout.readline().strip()
            if got == "GOT:hello_from_rosz":
                break
    assert got == "GOT:hello_from_rosz"

    out = _cli("topics", "--no-rate", "--json", "--namespace", NS_A)
    assert out.returncode == 0, out.stderr
    topics = {item["name"] for item in json.loads(out.stdout)["topics"]}
    assert "/ns_live" in topics


def test_different_or_empty_namespace_isolated(ns_publisher):
    rz_b = rosz.connect(namespace=NS_B, node_name="ns_client_b")
    rz_none = rosz.connect(namespace="", node_name="ns_client_none")
    time.sleep(0.6)
    assert "/ns_live" not in _topic_names(rz_b)
    assert "/ns_live" not in _topic_names(rz_none)
    assert not rz_b.create_client("std_srvs/srv/Trigger", "/ns_srv").wait_for_service(timeout_sec=0.5)
    assert not rz_none.create_client("std_srvs/srv/Trigger", "/ns_srv").wait_for_service(timeout_sec=0.5)


def test_env_var_and_empty_override(ns_publisher):
    env = {**os.environ, "ROSZ_NAMESPACE": NS_A}
    out = _cli("topics", "--no-rate", "--json", env=env)
    assert out.returncode == 0, out.stderr
    topics = {item["name"] for item in json.loads(out.stdout)["topics"]}
    assert "/ns_live" in topics

    code = (
        "import time, rosz\n"
        "s_env = rosz.shared()\n"
        "time.sleep(0.4)\n"
        "names_env = {t.name for t in s_env.topics()}\n"
        "s_clear = rosz.connect(namespace='', node_name='ns_clear')\n"
        "time.sleep(0.4)\n"
        "names_clear = {t.name for t in s_clear.topics()}\n"
        "assert '/ns_live' in names_env, names_env\n"
        "assert '/ns_live' not in names_clear, names_clear\n"
        "print('ENV_OK')\n"
    )
    proc = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env, timeout=20)
    assert proc.returncode == 0, proc.stderr + proc.stdout
    assert "ENV_OK" in proc.stdout


def _pick_non_loopback_iface():
    out = subprocess.run(
        ["ip", "-o", "-4", "addr", "show", "scope", "global"], capture_output=True, text=True, check=True
    ).stdout
    candidates = []
    for line in out.splitlines():
        match = re.search(r"^\d+:\s+(\S+)\s+inet\s+(\d+\.\d+\.\d+\.\d+)/", line)
        if not match:
            continue
        name, ip = match.group(1), match.group(2)
        if name == "lo" or name.startswith(("docker", "br-", "veth")):
            continue
        candidates.append((name, ip))
    if not candidates:
        raise RuntimeError(f"找不到可用物理/主 IPv4 网卡: {out!r}")
    # 优先选有线网卡 (en* / eth*), 避免无线网卡/特殊驱动差异
    candidates.sort(key=lambda item: (0 if item[0].startswith(("en", "eth")) else 1, item[0]))
    return candidates[0]


def test_peer_interface_with_namespace():
    # zenoh 不对 loopback 广告 locator, 选一张本机真实 IPv4 网卡;
    # 起 rmw_zenoh peer 发布端, 验证 rosz 只接受连入 peer + namespace 可直连互通且隔离
    iface, ip = _pick_non_loopback_iface()
    router_port = os.environ["ROSZ_ROUTER"].rsplit(":", 1)[1]
    router_endpoint = f"tcp/{ip}:{router_port}"
    peer_script = """
import rclpy
from std_msgs.msg import String

rclpy.init()
node = rclpy.create_node("ns_e2e_peer_pub")
pub = node.create_publisher(String, "/ns_peer_live", 10)
print("READY", flush=True)
while True:
    pub.publish(String(data="peer_from_a"))
    rclpy.spin_once(node, timeout_sec=0.1)
"""
    override = (
        f'mode="peer";namespace="{NS_A}";'
        f'listen/endpoints=["tcp/0.0.0.0:0#iface={iface}"];'
        f'connect/endpoints=["{router_endpoint}"];'
        "scouting/multicast/enabled=false;scouting/gossip/enabled=true;scouting/gossip/multihop=false;"
        'scouting/gossip/autoconnect_strategy={peer:{peer:"always"}}'
    )
    proc = subprocess.Popen(
        [
            "docker",
            "exec",
            CONTAINER,
            "bash",
            "-c",
            f"source /env.sh; export ZENOH_CONFIG_OVERRIDE={shlex.quote(override)}; "
            f"exec python3 -c {shlex.quote(peer_script)}",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    rz_a = rosz.connect(router=router_endpoint, peer_interface=iface, namespace=NS_A, node_name="ns_peer_a")
    rz_b = rosz.connect(router=router_endpoint, peer_interface=iface, namespace=NS_B, node_name="ns_peer_b")
    try:
        line = proc.stdout.readline().strip()
        assert line == "READY", f"rclpy peer 发布端未就绪: {line!r}, stderr={proc.stderr.read()}"
        deadline = time.monotonic() + 5.0
        while "/ns_peer_live" not in _topic_names(rz_a) and time.monotonic() < deadline:
            time.sleep(0.1)
        assert "/ns_peer_live" in _topic_names(rz_a)
        assert rz_a.latest("/ns_peer_live", timeout=3.0).value.data == "peer_from_a"
        assert "/ns_peer_live" not in _topic_names(rz_b)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


def test_rosz_peer_to_peer_with_namespace():
    # 两个同样开启 peer_interface 的 rosz 会话经 gossip 发现并直连, 同 namespace 互通, 异 namespace 隔离
    iface, ip = _pick_non_loopback_iface()
    router_port = os.environ["ROSZ_ROUTER"].rsplit(":", 1)[1]
    router_endpoint = f"tcp/{ip}:{router_port}"
    pub_a = rosz.connect(router=router_endpoint, peer_interface=iface, namespace=NS_A, node_name="ns_rosz_pub_a")
    sub_a = rosz.connect(router=router_endpoint, peer_interface=iface, namespace=NS_A, node_name="ns_rosz_sub_a")
    sub_b = rosz.connect(router=router_endpoint, peer_interface=iface, namespace=NS_B, node_name="ns_rosz_sub_b")
    try:
        publisher = pub_a.create_publisher("std_msgs/msg/String", "/ns_rosz_p2p", 10)
        deadline = time.monotonic() + 5.0
        while "/ns_rosz_p2p" not in _topic_names(sub_a) and time.monotonic() < deadline:
            publisher.publish({"data": "p2p_from_a"})
            time.sleep(0.1)
        assert "/ns_rosz_p2p" in _topic_names(sub_a)
        cache_a = sub_a.cache("/ns_rosz_p2p", depth=1)
        deadline = time.monotonic() + 5.0
        while cache_a.latest() is None and time.monotonic() < deadline:
            publisher.publish({"data": "p2p_from_a"})
            time.sleep(0.1)
        assert cache_a.latest() is not None
        assert cache_a.latest().value.data == "p2p_from_a"
        assert "/ns_rosz_p2p" not in _topic_names(sub_b)
    finally:
        sub_b.close()
        sub_a.close()
        pub_a.close()


@pytest.mark.parametrize("bad", ["bad/*/ns", "/leading", "trailing/", "a//b", "@ros2_lv", "foo/@adv"])
def test_invalid_namespace_rejected(bad):
    with pytest.raises(ValueError):
        rosz.connect(namespace=bad)
