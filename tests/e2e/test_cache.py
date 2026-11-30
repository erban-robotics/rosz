"""互通测试: 缓存订阅 session.cache(). 对端是 jazzy 容器内的 rclpy 发布端 (scripts/jazzy/cache.py).

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名). 各用例的话题名不重复.
"""

import json
import os
import queue
import signal
import subprocess
import sys
import threading
import time

import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
# 图变化与消息传到对端的时限, 给慢的 CI runner 留余量
ARRIVE_SEC = 20


class Peer:
    def __init__(self):
        command = "source /env.sh; exec python3 /rosz/scripts/jazzy/cache.py"
        self.process = subprocess.Popen(
            ["docker", "exec", "-i", CONTAINER, "bash", "-c", command], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        )
        assert self.process.stdout.readline().strip() == "ready"

    def ask(self, **command):
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()
        return json.loads(self.process.stdout.readline())

    def create(self, name, topic, type="JointState", depth=10, latched=False):
        self.ask(create=name, topic=topic, type=type, depth=depth, latched=latched)

    def publish(self, name, *values):
        self.ask(publish=name, values=values)

    def wait_subscribers(self, name, count):
        assert wait_until(lambda: self.ask(subscribers=name) == count)


def wait_until(condition):
    deadline = time.monotonic() + ARRIVE_SEC
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.02)
    return True


def content(message):
    """缓存里一条消息的内容: JointState 为 position[0], String 为文本."""
    value = message.value
    return int(value.position[0]) if value.type_name == "sensor_msgs/msg/JointState" else value.data


def contents(cache, count=100):
    return [content(message) for message in cache.history(count)]


@pytest.fixture(scope="module")
def peer():
    peer = Peer()
    yield peer
    peer.process.stdin.close()
    peer.process.wait(timeout=10)


def test_latest_history_and_wait_newer_with_late_publisher(peer):
    """先建缓存后有发布端; 同一会话再取是同一份 (只有一个订阅端), 深度取最大, 放大不丢已有的; 没人引用即退订."""
    rz = rosz.connect()
    topic = "/cache/late"
    cache = rz.cache(topic)
    assert (cache.latest(), cache.history(5), cache.wait_newer(0, timeout_sec=0)) == (None, [], None)

    peer.create("late", topic)
    peer.wait_subscribers("late", 1)
    peer.publish("late", 1, 2)
    assert wait_until(lambda: contents(cache) == [2])

    deeper, shallower = rz.cache(topic, depth=3), rz.cache(topic, depth=2)
    peer.publish("late", 3, 4)
    assert wait_until(lambda: contents(cache) == [2, 3, 4])
    peer.publish("late", 5)
    assert content(cache.wait_newer(4, timeout_sec=ARRIVE_SEC)) == 5
    assert [contents(c) for c in (cache, deeper, shallower)] == [[3, 4, 5]] * 3
    assert (contents(cache, 2), contents(cache, 0), content(cache.latest())) == ([4, 5], [], 5)

    # 严格晚于, 先取最早到达的
    assert [content(cache.wait_newer(stamp_ns, timeout_sec=0)) for stamp_ns in (0, 3, 4)] == [3, 4, 5]
    assert cache.wait_newer(5, timeout_sec=0.2) is None
    assert abs(cache.latest().receive_time_ns - time.time_ns()) < ARRIVE_SEC * 10**9

    # 每次取到的是各自的对象, 改一个不影响别的
    mine, other = cache.latest(), cache.latest()
    mine.value.position[0] = 100
    assert (content(other), content(cache.latest())) == (5, 5)

    peer.wait_subscribers("late", 1)
    del cache, deeper
    assert contents(shallower) == [3, 4, 5]
    del shallower
    peer.wait_subscribers("late", 0)


def test_transient_local_history_and_restart(peer):
    """历史至多补到缓存深度, 放大时补到新的深度, 排在已有的之前且不重复; 发布端重启后接着收."""
    rz = rosz.connect()
    topic = "/cache/latched"
    peer.create("first", topic, depth=5, latched=True)
    peer.publish("first", 1, 2, 3)
    cache = rz.cache(topic)
    assert wait_until(lambda: contents(cache) == [3])
    rz.cache(topic, depth=5)
    assert wait_until(lambda: contents(cache) == [1, 2, 3])
    peer.publish("first", 4)
    assert wait_until(lambda: contents(cache) == [1, 2, 3, 4])

    peer.ask(destroy="first")
    peer.create("second", topic, depth=5, latched=True)
    peer.publish("second", 10, 11)
    assert wait_until(lambda: contents(cache) == [2, 3, 4, 10, 11])


def test_publisher_changes_durability_and_type(peer):
    rz = rosz.connect()
    topic = "/cache/changing"
    peer.create("volatile", topic)
    cache = rz.cache(topic, depth=10)
    peer.wait_subscribers("volatile", 1)
    peer.publish("volatile", 1, 2)
    assert wait_until(lambda: contents(cache) == [1, 2])

    # 重订前后 (新旧订阅都在收) 的不漏不重
    peer.create("latched", topic, depth=5, latched=True)
    for value in (3, 4, 5):
        peer.publish("latched", value)
    assert wait_until(lambda: contents(cache) == [1, 2, 3, 4, 5])
    peer.publish("volatile", 6)
    assert wait_until(lambda: contents(cache) == [1, 2, 3, 4, 5, 6])

    for name in ("volatile", "latched"):
        peer.ask(destroy=name)
    peer.create("text", topic, type="String", latched=True)
    peer.publish("text", 7)
    assert wait_until(lambda: contents(cache) == [1, 2, 3, 4, 5, 6, "7"])
    with pytest.raises(ValueError, match="std_msgs/msg/String"):
        cache.wait_newer(0, timeout_sec=0)


def test_history_is_complete_when_publisher_bursts_while_subscribing(peer):
    """发布端一建好就连发, 盖过 (重) 订的过程: 这时 zenoh-ext 可能漏掉几条, 再取一次历史补上. 单次不一定碰上, 所以多试几个话题."""
    rz = rosz.connect()
    burst = list(range(3, 43))
    caches, expected = {}, {}
    for i in range(20):
        changing, new = f"/cache/burst/changing{i}", f"/cache/burst/new{i}"
        peer.create(f"volatile{i}", changing)
        caches[changing], expected[changing] = rz.cache(changing, depth=50), [1, 2, *burst]
        peer.wait_subscribers(f"volatile{i}", 1)
        peer.publish(f"volatile{i}", 1, 2)
        assert wait_until(lambda: contents(caches[changing]) == [1, 2])
        # 比连发的条数小: 补回来的要能换掉更旧的
        caches[new], expected[new] = rz.cache(new, depth=30), burst[-30:]
        for topic in (changing, new):
            peer.create(topic, topic, depth=50, latched=True)
            for value in burst:
                peer.publish(topic, value)

    def incomplete():
        return {topic: got for topic, cache in caches.items() if (got := contents(cache)) != expected[topic]}

    wait_until(lambda: not incomplete())
    assert incomplete() == {}


def test_wait_newer_rejects_type_without_stamp(peer):
    """类型未知时先等, 得知没有 Header 或解不了就抛, 不等到时限."""
    rz = rosz.connect()
    topic = "/cache/text"
    cache = rz.cache(topic)
    timer = threading.Timer(0.5, peer.create, ("text2", topic, "String"))
    timer.start()
    started = time.monotonic()
    with pytest.raises(ValueError, match="std_msgs/msg/String"):
        cache.wait_newer(0, timeout_sec=600)
    timer.join()
    assert time.monotonic() - started < ARRIVE_SEC

    undecodable = rz.cache("/test/basic")  # publish.py 的话题, rosz 没有它的定义
    assert wait_until(lambda: undecodable.latest() is not None)
    message = undecodable.latest()
    assert message.value is None and message.error
    with pytest.raises(ValueError, match="test_msgs/msg/BasicTypes"):
        undecodable.wait_newer(0, timeout_sec=600)


def test_invalid_arguments():
    rz = rosz.connect()
    for topic, depth in (("/cache/zero", 0), ("", 1), ("/cache/bad name", 1)):
        with pytest.raises(ValueError):
            rz.cache(topic, depth)


def test_every_waiter_wakes_for_every_message():
    """几个线程各自一条接一条地等, 都拿到后才发下一条: 有一个没唤醒就会卡住.

    只覆盖多个等待者. 查缓存与登记等待之间的窗口太窄, 往返几千轮也撞不上, 不漏那一刻的靠实现里先登记再查.
    """
    rounds, waiters = 100, 4
    JointState = rosz.message_class("sensor_msgs/msg/JointState")
    publisher = rosz.connect().create_publisher("sensor_msgs/msg/JointState", "/cache/waiters")
    cache = rosz.connect().cache("/cache/waiters")
    assert wait_until(lambda: publisher.get_subscription_count() == 1)
    received = queue.Queue()

    def follow():
        for stamp_ns in range(rounds):
            received.put(cache.wait_newer(stamp_ns, timeout_sec=600).sample_time_ns)

    for _ in range(waiters):
        threading.Thread(target=follow, daemon=True).start()
    for stamp_ns in range(1, rounds + 1):
        publisher.publish(JointState(header={"stamp": {"sec": 0, "nanosec": stamp_ns}, "frame_id": ""}))
        assert [received.get(timeout=ARRIVE_SEC) for _ in range(waiters)] == [stamp_ns] * waiters


def test_ctrl_c_interrupts_wait_newer():
    code = (
        "import rosz; cache = rosz.connect().cache('/cache/nothing'); print('等待', flush=True); cache.wait_newer(0, timeout_sec=600)"
    )
    process = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert process.stdout.readline() == "等待\n"
    time.sleep(0.5)  # 让它进到等待里
    process.send_signal(signal.SIGINT)
    _, error = process.communicate(timeout=ARRIVE_SEC)
    assert (process.returncode, error.splitlines()[-1]) == (-signal.SIGINT, "KeyboardInterrupt")
