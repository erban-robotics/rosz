"""互通测试: TF. 同一份变换喂给 jazzy 容器内的 tf2_ros (scripts/jazzy/tf.py) 并发到 /tf 与 /tf_static, 逐项对照 rosz 的查询.

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名). 用单独的 ROS domain, 与 publish.py 的 TF 隔开;
各用例的坐标系名不重复.
"""

import json
import math
import os
import random
import subprocess
import threading
import time
from contextlib import contextmanager
from itertools import count

import numpy as np
import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
DOMAIN = 57
SEC = 10**9
START = 1_763_600_000 * SEC
ERRORS = {
    "LookupException": rosz.FrameNotFound,
    "ConnectivityException": rosz.NotConnected,
    "ExtrapolationException": rosz.Extrapolation,
    "InvalidArgumentException": ValueError,
}
# 两边算式相同, 只差 libm 的末位与编译器的运算次序: 坐标在 10 量级, 链长至多 10 来段, 误差在 1e-14 量级.
# 取 1e-9 (1 nm, 1e-9 rad), 远大于舍入误差, 远小于插值端点或时刻取错带来的差别
TOLERANCE = 1e-9

TransformStamped = rosz.message_class("geometry_msgs/msg/TransformStamped")
Time = rosz.message_class("builtin_interfaces/msg/Time")


def start_in_container(command):
    command = f"source /env.sh; export ROS_DOMAIN_ID={DOMAIN}; exec {command}"
    return subprocess.Popen(
        ["docker", "exec", "-i", CONTAINER, "bash", "-c", command], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )


def about_z(degrees):
    half = math.radians(degrees) / 2
    return [0, 0, math.sin(half), math.cos(half)]


def edge(parent, child, sec, translation=(1, 0, 0), rotation=(0, 0, 0, 1)):
    """变换, 时刻为 START 之后 sec 秒."""
    return [parent, child, START + round(sec * SEC), list(translation), list(rotation)]


def at(sec):
    return START + round(sec * SEC)


class Tf2:
    """容器内的 tf2_ros 与 rosz 的 buffer, 喂同一份变换."""

    def __init__(self):
        self.process = start_in_container("python3 /rosz/scripts/jazzy/tf.py")
        assert self.process.stdout.readline().strip() == "ready"
        self.buffer = rosz.connect(domain=DOMAIN).tf()
        self.markers = count()
        # volatile 的 /tf 在两边接通前发的会丢
        assert any(self.feed([], timeout_sec=0.5) for _ in range(40))

    def ask(self, **command):
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()
        return json.loads(self.process.stdout.readline())

    def feed(self, transforms, static=False, timeout_sec=10):
        """喂一条消息, 等 rosz 收到 (消息末尾多带一个标记变换); 超时为 False."""
        marker = f"marker{next(self.markers)}"
        self.ask(feed=[*transforms, edge("markers", marker, 0)], static=static)
        try:
            return self.buffer.lookup("markers", marker, timeout_sec=timeout_sec) is not None
        except rosz.TransformError:
            return False

    def compare(self, target, source, stamp_ns):
        """同一查询 (stamp_ns 为 0 即最新), 结果不同即断言失败; 返回 tf2 的结果."""
        expected = self.ask(lookup=[target, source, stamp_ns])
        try:
            got = flatten(self.buffer.lookup(target, source, stamp_ns or None))
        except (rosz.TransformError, ValueError) as error:
            got = error
        query = (target, source, stamp_ns and (stamp_ns - START) / SEC)
        if isinstance(expected, str):
            name, _, reason = expected.partition(": ")
            assert type(got) is ERRORS[name], query
            if name == "ExtrapolationException":
                # 是链上的同一段: 说明里有它最早或最晚的时刻 (秒, 6 位小数)
                assert any(f"{ns / SEC:.6f}" in reason for ns in (got.earliest_ns, got.latest_ns)), (query, reason)
        else:
            assert isinstance(got, list) and got[:3] == expected[:3], query
            assert np.hstack(got[3:]) == pytest.approx(np.hstack(expected[3:]), abs=TOLERANCE, rel=0), query
        return expected


def flatten(found):
    stamp, (translation, rotation) = found.header.stamp, (found.transform.translation, found.transform.rotation)
    return [
        found.header.frame_id,
        found.child_frame_id,
        stamp.sec * SEC + stamp.nanosec,
        [translation.x, translation.y, translation.z],
        [rotation.x, rotation.y, rotation.z, rotation.w],
    ]


@pytest.fixture(scope="module")
def tf2():
    peer = Tf2()
    yield peer
    peer.process.stdin.close()
    peer.process.wait(timeout=10)


# 每项: 依次喂的消息 (是否 static, 变换), 与查询 (目标, 来源, 时刻). 各项都另查一遍最新
CASES = {
    # 静态 (时刻 0 s 早已过期也有效) 与动态混合, 经公共祖先的链, 最新取各动态段的最新公共时刻; 转 200 度按短弧插值
    "链式查询与插值": (
        [
            (True, [edge("map", "base", -1000, (1, 2, 3), about_z(30)), edge("base", "camera", 0, (0, 0, 1), (0.5, 0.5, 0.5, 0.5))]),
            (False, [edge("base", "arm", sec, (sec, 1, 0), (math.sin(sec), 0, 0, math.cos(sec))) for sec in (0, 1, 2)]),
            (False, [edge("arm", "hand", 0, (0, 1, 0)), edge("arm", "hand", 1.5, (0, 2, 0), about_z(200))]),
        ],
        [("map", "hand", at(0.7)), ("hand", "camera", at(1.2)), ("camera", "hand", at(0)), ("hand", "map", at(1.5)), ("map", "camera", at(99))]
        + [("hand", "map", 0), ("base", "arm", at(1)), ("arm", "arm", at(5)), ("arm", "arm", 0), ("base", "base", 0)],
    ),
    "查不到的各种原因": (
        [
            (False, [edge("map", "base", 1), edge("map", "base", 2), edge("base", "once", 5)]),
            (True, [edge("island", "tree", 0)]),
        ],
        [("map", "base", at(0.5)), ("base", "map", at(2.5)), ("base", "once", at(4)), ("map", "once", at(3)), ("map", "once", 0)]
        + [("map", "tree", at(1.5)), ("map", "tree", at(9)), ("tree", "map", 0), ("map", "nobody", 0), ("nobody", "nobody", at(1))]
        + [("/map", "base", 0), ("map", "", 0), ("/map", "/map", 0)],
    ),
    # 到达次序与时刻不一致, 同一时刻不同值, 完全重复, 换父坐标系 (中间时刻不插值), 最后一条过旧不收 (但坐标系名已登记)
    "乱序与换父坐标系": (
        [
            (False, [edge("map", "cart", sec, (sec, sec, 0)) for sec in (3, 1, 2, 2)]),
            (False, [edge("map", "cart", 2, (9, 9, 9)), edge("map", "cart", 1, (8, 8, 8)), edge("map", "cart", 3, (7, 7, 7))]),
            (False, [edge("map", "dock", 0), edge("map", "dock", 10), edge("dock", "cart", 4, (0, 0, 1)), edge("dock", "cart", 5)]),
            (False, [edge("early", "cart", -5.5)]),
        ],
        [("map", "cart", at(sec)) for sec in (1, 1.5, 2, 2.5, 3, 3.5, 4, 4.5)]
        + [("dock", "cart", at(3.5)), ("map", "early", at(2)), ("map", "early", 0)],
    ),
    # 到下一条时才按此前的最新时刻清理, 恰好相差 10 s 的保留; 时钟回跳超过 10 s 后的都不收, 10 s 内的照收但不是最新
    "过期清理与时钟回跳": (
        [
            (False, [edge("map", "old", sec, (sec, 0, 0)) for sec in (0, 1, 2, 11)]),
            (False, [edge("map", "cut", sec, (sec, 0, 0)) for sec in (0, 1, 2, 11, 11.5, 12)]),
            (False, [edge("map", "jump", sec, (sec, 0, 0)) for sec in (99, 100, 89.9, 90, 95)]),
        ],
        [("map", name, at(sec)) for name in ("old", "cut") for sec in (0, 0.5, 1, 1.5, 2)]
        + [("map", "jump", at(sec)) for sec in (89.9, 90, 92, 97)],
    ),
    "不合法的变换与名字开头的斜杠": (
        [
            (False, [edge("map", "long", 0, rotation=(0, 0, 3, 4)), edge("map", "negative", 0, rotation=(0.6, 0, 0, -0.8))]),
            (False, [edge("map", "tiny", 0, rotation=(0, 0, 1e-9, 1e-9)), edge("map", "half_turn", 0, rotation=(0, -1, 0, 0))]),
            (False, [edge("map", "zero", 0, rotation=(0, 0, 0, 0)), edge("map", "nan", 0, rotation=(0, 0, math.nan, 1))]),
            (False, [edge("map", "nowhere", 0, (math.nan, 0, 0)), edge("map", "", 0), edge("", "orphan", 0), edge("self", "/self", 0)]),
            (False, [edge("/map", "/slash", 0)]),
        ],
        [("map", name, 0) for name in ("long", "negative", "tiny", "half_turn", "zero", "nan", "nowhere", "orphan", "self", "slash")],
    ),
    # 换一种发布方式即清空原来的: 动态换静态后任何时刻都能查, 静态换动态后只剩一个时刻
    "静态与动态互换": (
        [
            (False, [edge("map", "a", 0), edge("map", "a", 1)]),
            (True, [edge("map", "a", 0, (5, 0, 0)), edge("map", "b", 0), edge("map", "c", 0), edge("map", "c", 0, (6, 0, 0))]),
            (False, [edge("map", "b", 1)]),
        ],
        [("map", name, at(sec)) for name in "abc" for sec in (0.5, 1, 50)],
    ),
    "环": (
        [(False, [edge("x", "y", 1), edge("y", "z", 1), edge("z", "x", 1), edge("x", "tail", 1), edge("map", "base", 1)])],
        [("x", "tail", at(1)), ("tail", "z", at(1)), ("map", "tail", at(1)), ("map", "x", at(2)), ("map", "x", 0), ("x", "base", 0)],
    ),
}


def named(prefix, frame):
    """给坐标系名加前缀, 留着开头的斜杠与空名."""
    slash, name = ("/", frame[1:]) if frame.startswith("/") else ("", frame)
    return f"{slash}{prefix}_{name}" if name else frame


@pytest.mark.parametrize("name", CASES)
def test_lookup_matches_tf2(tf2, name):
    messages, queries = CASES[name]
    prefix = f"case{list(CASES).index(name)}"
    for static, transforms in messages:
        transforms = [[named(prefix, parent), named(prefix, child), *rest] for parent, child, *rest in transforms]
        assert tf2.feed(transforms, static)
    queries = dict.fromkeys([*queries, *((target, source, 0) for target, source, _ in queries)])
    for target, source, stamp_ns in queries:
        tf2.compare(named(prefix, target), named(prefix, source), stamp_ns)


@pytest.mark.parametrize("seed", range(3))
def test_random_trees_match_tf2(tf2, seed):
    """随机的树与到达次序 (含换父坐标系, 重复, 成环与断开), 随机的查询时刻."""
    rng = random.Random(seed)
    frames = [f"random{seed}_{i}" for i in range(9)]

    def random_edge(child, parent, sec):
        rotation = [rng.gauss(0, 1) for _ in range(4)]
        return edge(frames[parent], frames[child], sec, [rng.uniform(-10, 10) for _ in range(3)], rotation)

    parents = {child: rng.randrange(child) for child in range(1, len(frames) - 1)}
    static = {child for child in parents if rng.random() < 0.25}
    times = [rng.randrange(0, 100) / 8 for _ in range(12)]
    moving = [random_edge(child, parent, sec) for child, parent in parents.items() if child not in static for sec in times]
    moving += [random_edge(*rng.sample(range(len(frames) - 1), 2), rng.choice(times)) for _ in range(3)]
    rng.shuffle(moving)
    assert tf2.feed([random_edge(child, parents[child], 0) for child in static], static=True)
    for start in range(0, len(moving), 10):
        assert tf2.feed(moving[start : start + 10])

    outcomes = [
        tf2.compare(*rng.sample(frames, 2), rng.choice([0, at(rng.choice(times)), at(rng.uniform(-1, 13))])) for _ in range(150)
    ]
    assert {type(outcome) for outcome in outcomes} == {str, list}


def test_waits_for_transform_and_reports_final_reason(tf2):
    def feed_later(sec, *transforms):
        timer = threading.Timer(sec, lambda: tf2.ask(feed=transforms, static=False))
        timer.start()
        return timer

    started = time.monotonic()
    with pytest.raises(rosz.FrameNotFound):
        tf2.buffer.lookup("wait_map", "wait_base")
    immediate_sec = time.monotonic() - started

    # 等待中先后到达的两条都不够, 第三条一到就返回
    timers = [feed_later(0.3 * i, edge("wait_map", "wait_base", i, (i, 0, 0))) for i in (1, 2, 3)]
    found = tf2.buffer.lookup("wait_map", "wait_base", at(2.5), timeout_sec=30)
    found_sec = time.monotonic() - started
    for timer in timers:
        timer.join()
    assert (immediate_sec < 0.5, flatten(found)[3], found_sec < 15) == (True, [2.5, 0, 0], True)

    # 开始等时还没有此坐标系, 到时限时是外推
    timer = feed_later(0.3, edge("late_map", "late_base", 1), edge("late_map", "late_base", 2))
    with pytest.raises(rosz.Extrapolation) as error:
        tf2.buffer.lookup("late_map", "late_base", at(3), timeout_sec=3)
    timer.join()
    assert (error.value.frame, error.value.earliest_ns, error.value.latest_ns) == ("late_base", at(1), at(2))


@contextmanager
def static_publisher(child, x):
    args = f"--frame-id static_map --child-frame-id {child} --x {x}"
    process = start_in_container(f"/opt/ros/jazzy/lib/tf2_ros/static_transform_publisher {args}")
    try:
        yield
    finally:
        subprocess.run(["docker", "exec", CONTAINER, "pkill", "-f", f"[-]-child-frame-id {child} "], check=True)
        process.wait(timeout=10)


def test_static_transforms_from_several_restarting_publishers():
    """static_transform_publisher 只在启动时发一次: 先后上线的几个都收得到, 下线后仍有效, 重启后取新值."""
    session = rosz.connect(domain=DOMAIN)

    def x_of(child, timeout_sec=10):
        return session.tf().lookup("static_map", child, timeout_sec=timeout_sec).transform.translation.x

    with static_publisher("first", 1):
        # 确认已发出 (另一个会话收得到) 再建 buffer, 走取历史
        assert rosz.connect(domain=DOMAIN).tf().lookup("static_map", "first", timeout_sec=20)
        before = x_of("first")
        with static_publisher("second", 2):
            joined = x_of("second", 20)
    after = [x_of("first", 0), x_of("second", 0)]
    with static_publisher("first", 3):
        deadline = time.monotonic() + 20
        while x_of("first") == 1 and time.monotonic() < deadline:
            time.sleep(0.05)
        restarted = x_of("first")
    assert (before, joined, after, restarted) == (1, 2, [1, 2], 3)


def test_time_argument(tf2):
    assert tf2.feed([edge("time_map", "time_base", sec, (sec, 0, 0)) for sec in (0, 1, 2)])

    def x_at(stamp):
        return tf2.buffer.lookup("time_map", "time_base", stamp).transform.translation.x

    stamps = [None, Time(), 0, Time(sec=START // SEC + 1, nanosec=SEC // 2), at(1.5), np.int64(at(1))]
    assert [x_at(stamp) for stamp in stamps] == pytest.approx([2, 2, 2, 1.5, 1.5, 1])

    def error_of(stamp):
        with pytest.raises((TypeError, ValueError)) as error:
            x_at(stamp)
        return error.type

    wrong_types = [1.5, True, np.float64(1), np.bool_(True), "1", {"sec": 1, "nanosec": 0}, TransformStamped()]
    bad_values = [-1, Time(sec=-1), 2**31 * SEC, 2**70]
    assert [error_of(stamp) for stamp in wrong_types] == [TypeError] * len(wrong_types)
    assert [error_of(stamp) for stamp in bad_values] == [ValueError] * len(bad_values)


def test_transforming_points_and_poses_matches_tf2(tf2):
    by = edge("map", "camera", 7, (1, 2, 3), (0.1, -0.4, 0.2, 2))
    position, orientation = [0.5, -1, 2], [0.3, 0.1, -0.2, 0.5]
    transform = TransformStamped(
        header={"stamp": {"sec": 7, "nanosec": 0}, "frame_id": "map"},
        child_frame_id="camera",
        transform={"translation": dict(zip("xyz", by[3])), "rotation": dict(zip("xyzw", by[4]))},
    )
    expected_point = tf2.ask(point=position, by=by)
    expected_poses = [tf2.ask(pose=[position, q], by=by) for q in (orientation, [0, 0, 0, 0])]

    header = {"stamp": {"sec": 5, "nanosec": 6}, "frame_id": "camera"}
    point = rosz.message_class("geometry_msgs/msg/Point")(**dict(zip("xyz", position)))
    stamped_point = rosz.message_class("geometry_msgs/msg/PointStamped")(header=header, point=point)
    poses = [
        rosz.message_class("geometry_msgs/msg/Pose")(position=point, orientation=dict(zip("xyzw", q)))
        for q in (orientation, [0, 0, 0, 0])
    ]
    stamped_pose = rosz.message_class("geometry_msgs/msg/PoseStamped")(header=header, pose=poses[0])
    inputs = [point, stamped_point, *poses, stamped_pose]
    originals = [message.to_dict() for message in inputs]

    got_point, got_stamped_point = (rosz.transform_point(transform, p) for p in (point, stamped_point))
    *got_poses, got_stamped_pose = (rosz.transform_pose(transform, p) for p in (*poses, stamped_pose))

    assert list(got_point.to_dict().values()) == pytest.approx(expected_point, abs=TOLERANCE)
    for got, (expected_position, expected_rotation) in zip(got_poses, expected_poses):
        assert list(got.position.to_dict().values()) == pytest.approx(expected_position, abs=TOLERANCE)
        # 正负四元数是同一旋转
        dot = np.dot(list(got.orientation.to_dict().values()), expected_rotation)
        assert abs(dot) == pytest.approx(1, abs=TOLERANCE)
    assert (rosz.as_matrix(transform) @ [*position, 1])[:3] == pytest.approx(expected_point, abs=TOLERANCE)
    # 带 header 的只改 frame_id, 时刻保留原来的 (tf2 换成变换的时刻); 输入不变
    moved = {"stamp": {"sec": 5, "nanosec": 6}, "frame_id": "map"}
    assert (got_stamped_point.to_dict(), got_stamped_pose.to_dict()) == (
        {"header": moved, "point": got_point.to_dict()},
        {"header": moved, "pose": got_poses[0].to_dict()},
    )
    assert [message.to_dict() for message in inputs] == originals
    with pytest.raises(TypeError, match="geometry_msgs/msg/Point"):
        rosz.transform_point(transform, position)
