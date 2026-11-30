"""互通测试: 发布端正在连发时按 transient_local 订阅, `subscribe` 与 `collect` 都不漏, 不重复, 按序. 缓存的见 test_cache.py.

由 scripts/jazzy/e2e.sh 运行. 发布端同 test_cache.py, 一建好就连发, 盖过发现与订阅的过程. 单次不一定碰上, 所以多试几个话题.
"""

import threading
import time

import rosz
from mcap.reader import make_reader
from test_cache import ARRIVE_SEC, content, peer, wait_until  # noqa: F401 (peer 是 fixture)

ROUNDS = 10
# 历史留得下全部; subscribe 的待取队列也放得下 (256)
DEPTH = 250
BURST = list(range(1, 201))


def burst(peer, topic):
    peer.create(topic, topic, depth=DEPTH, latched=True)
    peer.publish(topic, *BURST)


def subscribe_at_once(rz, topic):
    """话题一出现就订, 中间不睡眠, 免得连发已经结束."""
    deadline = time.monotonic() + ARRIVE_SEC
    while True:
        try:
            return rz.subscribe([topic])
        except rosz.TopicNotFound:
            assert time.monotonic() < deadline


def test_subscribe_while_publisher_bursts(peer):  # noqa: F811
    rz = rosz.connect()
    for i in range(ROUNDS):
        topic = f"/burst/subscribe{i}"
        publishing = threading.Thread(target=burst, args=(peer, topic))
        publishing.start()
        subscription = subscribe_at_once(rz, topic)
        received = []
        while len(received) < len(BURST) and (message := subscription.recv(timeout=2)):
            received.append(content(message))
        publishing.join()
        assert received == BURST
        assert subscription.recv(timeout=0.1) is None
        subscription.close()


def test_collect_while_publisher_bursts(peer, tmp_path):  # noqa: F811
    rz = rosz.connect()
    topics = [f"/burst/collect{i}" for i in range(ROUNDS)]
    path = tmp_path / "burst.mcap"
    collector = rz.collect(str(path), topics)
    for topic in topics:
        burst(peer, topic)
    wait_until(lambda: all(stats["received"] == len(BURST) for stats in collector.stats()["topics"].values()))
    final = collector.stop()["topics"]
    with open(path, "rb") as stream:
        messages = [(c.topic, m) for _, c, m in make_reader(stream).iter_messages(log_time_order=False)]
    for topic in topics:
        recorded = [message for name, message in messages if name == topic]
        # 发布端每发一条序号加 1; 按写入顺序, log_time 也不倒退
        assert [message.sequence for message in recorded] == BURST
        log_times = [message.log_time for message in recorded]
        assert log_times == sorted(log_times)
        assert (final[topic]["gaps"], final[topic]["publisher_restarts"]) == (0, 0)
