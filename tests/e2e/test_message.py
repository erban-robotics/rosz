"""互通测试: 类型对象 (rosz.message_class). 参照为容器内 rclpy 收到或发布的值与手写的字面值.

由 scripts/jazzy/e2e.sh 运行; 环境变量同 test_e2e.py 与 test_publish.py.
"""

import copy
import json
import os
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest
from test_publish import listen, publish_until_received

import rosz

EXPECTED = json.loads((Path(os.environ["ROSZ_E2E_REF"]) / "expected.json").read_text())
TEST_MESSAGES = str(Path(__file__).resolve().parents[2] / "messages/test")


@pytest.fixture(scope="module")
def rz():
    return rosz.connect(msg_dirs=[TEST_MESSAGES])


def test_received_messages_match_rclpy(rz):
    topics = ["/joint_states", "/tf", "/tf_static", "/hand/pressure", "/head/color/compressed", "/test/basic"]
    messages = {topic: rz.latest(topic) for topic in topics}
    joints, transform = messages["/joint_states"].value, messages["/tf"].value.transforms[2]
    assert {topic: m.value.to_dict() for topic, m in messages.items()} == {topic: EXPECTED[topic] for topic in topics}
    assert [
        all(isinstance(m.value, rosz.message_class(m.type)) and m.value.type_name == m.type for m in messages.values()),
        (type(joints.header.stamp.sec), joints.position.dtype, joints.position.flags.writeable, joints.name[1]),
        (transform.child_frame_id, transform.transform.translation.x, hasattr(transform, "position")),
    ] == [True, (int, np.float64, True, "joint1"), ("hand", 2.0, False)]


def test_rclpy_receives_message_objects_field_by_field(rz):
    arrays, basic = (rosz.message_class(f"test_msgs/msg/{name}") for name in ("Arrays", "BasicTypes"))
    given = {
        "bool_values": [True, False, True],
        "byte_values": b"\x00\x01\xff",
        "float32_values": (0.5, 1, -2.0),
        "float64_values": np.array([1, 2, 3], dtype=np.int8),
        "int8_values": [-128, 0, 127],
        "uint64_values": np.array([0, 1, 2**64 - 1], dtype=np.uint64),
        "string_values": ["你好", "", "c"],
    }
    message = arrays(**given, basic_types_values=[basic(int32_value=-7), basic().to_dict(), basic()])
    message.basic_types_values[2].uint8_value = 200
    message.alignment_check = np.int64(3)
    publisher = rz.create_publisher("test_msgs/msg/Arrays", "/rosz/arrays")
    (got,) = publish_until_received(publisher, message, listen("/rosz/arrays", "test_msgs/msg/Arrays"))
    set_fields = ("int32_value", "uint8_value")
    assert got == message.to_dict()
    assert (
        {name: got[name] for name in given},
        [[value[field] for field in set_fields] for value in got["basic_types_values"]],
        (got["alignment_check"], got["uint16_values"]),
    ) == (
        {
            "bool_values": [True, False, True],
            "byte_values": [0, 1, 255],
            "float32_values": [0.5, 1.0, -2.0],
            "float64_values": [1.0, 2.0, 3.0],
            "int8_values": [-128, 0, 127],
            "uint64_values": [0, 1, 2**64 - 1],
            "string_values": ["你好", "", "c"],
        },
        [[-7, 0], [0, 0], [0, 200]],
        (3, [0, 0, 0]),
    )


BASIC, HEADER, CAMERA_INFO, TF, STRINGS, BOUNDED = (
    "test_msgs/msg/BasicTypes", "std_msgs/msg/Header", "sensor_msgs/msg/CameraInfo",
    "tf2_msgs/msg/TFMessage", "test_msgs/msg/Strings", "test_msgs/msg/BoundedPlainSequences",
)  # fmt: skip


@pytest.mark.parametrize(
    ("type_name", "field", "value", "path", "reason"),
    [
        (HEADER, "frame", "map", "frame", "stamp, frame_id"),
        (HEADER, "stamp", {"sec": 1, "nsec": 2}, "stamp.nsec", "sec, nanosec"),
        (HEADER, "stamp", {"sec": 1}, "stamp.nanosec", "缺字段"),
        (HEADER, "stamp", {"sec": 1, "nanosec": -1}, "stamp.nanosec", "超出 u32 范围"),
        (HEADER, "stamp", ("std_msgs/msg/Header", {}), "stamp", "应为消息 builtin_interfaces/msg/Time, 实为 std_msgs/msg/Header"),
        (HEADER, "frame_id", 1, "frame_id", "应为字符串"),
        (BASIC, "int8_value", 128, "int8_value", "超出 i8 范围"),
        (BASIC, "uint64_value", 1.0, "uint64_value", "应为整数"),
        (BASIC, "int32_value", True, "int32_value", "应为整数"),
        (BASIC, "bool_value", 1, "bool_value", "应为布尔"),
        (BASIC, "float32_value", 1e300, "float32_value", "超出 float32 范围"),
        (BASIC, "float64_value", None, "float64_value", "NoneType"),
        (CAMERA_INFO, "k", np.zeros(8), "k", "应有 9 个元素"),
        (CAMERA_INFO, "k", [0] * 8 + ["x"], "k.8", "应为数值"),
        (BOUNDED, "int32_values", [1, 2, 3, 4], "int32_values", "至多 3 个元素"),
        (STRINGS, "bounded_string_value", "x" * 23, "bounded_string_value", "至多 22 个字符"),
        (TF, "transforms", [{"header": 1}], "transforms.0.header", "应为消息"),
        (TF, "transforms", {}, "transforms", "应为数组"),
    ],
)
def test_invalid_values_are_rejected_when_set_and_when_published(rz, type_name, field, value, path, reason):
    """构造, 赋值, 发布 dict 三处同一套规则: 同样的错误类型, 路径与原因."""
    message_class = rosz.message_class(type_name)
    if isinstance(value, tuple):
        value = rosz.message_class(value[0])(**value[1])
    message = message_class()
    before = copy.deepcopy(message)
    publisher = rz.create_publisher(type_name, "/rosz/invalid")
    attempts = [
        lambda: message_class(**{field: value}),
        lambda: setattr(message, field, value),
        lambda: publisher.publish({**message.to_dict(), field: value}),
    ]
    errors = []
    for attempt in attempts:
        with pytest.raises((rosz.EncodeError, AttributeError)) as caught:
            attempt()
        errors.append(caught.value)
    if field == "frame":  # 属性名写错是 AttributeError
        assert [type(e) for e in errors] == [rosz.EncodeError, AttributeError, rosz.EncodeError]
        errors[1].path = path
    assert ([(e.path, reason in str(e)) for e in errors], message == before) == ([(path, True)] * 3, True)


def test_misspelled_attribute_lists_fields(rz):
    stamp = rosz.message_class("builtin_interfaces/msg/Time")()
    with pytest.raises(AttributeError, match="sec, nanosec"):
        stamp.secs
    with pytest.raises(AttributeError):
        del stamp.sec
    with pytest.raises(LookupError, match="nope/msg/Nope"):
        rosz.message_class("nope/msg/Nope")
    with pytest.raises(LookupError, match="SetBool_Request"):
        rosz.message_class("std_srvs/srv/SetBool")


def test_constants_are_class_attributes(rz):
    constants = rosz.message_class("test_msgs/msg/Constants")
    names = [name for name in dir(constants) if name.endswith("_CONST")]
    assert {name: getattr(constants, name) for name in names} == {
        "BOOL_CONST": True, "BYTE_CONST": 50, "CHAR_CONST": 100, "FLOAT32_CONST": 1.125, "FLOAT64_CONST": 1.125,
        "INT8_CONST": -50, "UINT8_CONST": 200, "INT16_CONST": -1000, "UINT16_CONST": 2000, "INT32_CONST": -30000,
        "UINT32_CONST": 60000, "INT64_CONST": -40000000, "UINT64_CONST": 50000000,
    }  # fmt: skip
    assert [
        rosz.message_class("test_msgs/msg/Strings").STRING_CONST,
        rosz.message_class("erban_interfaces/srv/GetPreset_Request").TYPE_HAND,
    ] == ["Hello world!", "hand"]


def test_copy_and_equality(rz):
    original = rz.latest("/tf").value
    same, changed = copy.deepcopy(original), copy.deepcopy(original)
    changed.transforms[0].transform.rotation.w = 0.5
    joints = rz.latest("/joint_states").value
    moved = copy.deepcopy(joints)
    moved.position[0] += 1
    assert [
        original == same, original != changed, original.transforms[0].transform.rotation.w,
        joints == copy.copy(joints), joints != moved, joints == joints.to_dict(),
        type(original)(**json.loads(json.dumps(original.to_dict()))) == original,
        type(joints)(**joints.to_dict()) == joints,
    ] == [True, True, 1.0, True, True, False, True, True]  # fmt: skip
    with pytest.raises(TypeError):
        hash(original)


def test_assignment_references_matching_values_and_copies_the_rest():
    positions, names = np.array([1.0, 2.0]), ["a"]
    joints = rosz.message_class("sensor_msgs/msg/JointState")(position=positions, velocity=positions[::-1], name=names)
    other = rosz.message_class("sensor_msgs/msg/JointState")(header=joints.header, effort=positions.astype(np.float32))
    positions[0], joints.header.frame_id = 5.0, "shared"
    names.append("b")
    assert [
        joints.position is positions, joints.velocity.tolist(), joints.name,
        other.header.frame_id, (other.effort.dtype, other.effort.tolist()),
    ] == [True, [2.0, 5.0], ["a"], "shared", (np.float64, [1.0, 2.0])]  # fmt: skip


def test_fields_named_like_keywords_or_reserved_names_get_a_trailing_underscore(tmp_path, rz):
    (tmp_path / "odd_msgs/msg").mkdir(parents=True)
    (tmp_path / "odd_msgs/msg/Odd.msg").write_text('string from\nstring type_name  # 说明\nstring HASH="a#b"  # 说明\nint32 HEX=0x10 # 说明\n')
    rz.add_msg_dirs([str(tmp_path)])
    odd = rosz.message_class("odd_msgs/msg/Odd")
    by_attribute, by_field = odd(from_="a", type_name_="b"), odd(**{"from": "a", "type_name": "b"})
    with pytest.raises(AttributeError, match="from_, type_name_"):
        by_field.type_name = "c"
    assert [
        by_attribute == by_field, by_field.from_, by_field.type_name_, by_field.type_name, by_field.to_dict(), odd.HASH, odd.HEX,
    ] == [True, "a", "b", "odd_msgs/msg/Odd", {"from": "a", "type_name": "b"}, "a#b", 16]  # fmt: skip


def test_class_is_shared_until_its_definition_changes(tmp_path, rz):
    def definition(text):
        directory = tmp_path / str(len(list(tmp_path.iterdir())))
        (directory / "changing_msgs/msg").mkdir(parents=True)
        (directory / "changing_msgs/msg/Inner.msg").write_text(text)
        (directory / "changing_msgs/msg/Outer.msg").write_text("Inner inner\n")
        rosz.connect(msg_dirs=[str(directory)])
        return [rosz.message_class(f"changing_msgs/msg/{name}") for name in ("Inner", "Outer")]

    first, again, constant, changed = map(definition, ["int8 x\n", "# 说明\nint8 x 3\n", "int8 x\nint8 ONE=1\n", "int16 x\n"])
    assert [first == again, len({*first, *constant, *changed}), type(changed[1]().inner) is changed[0]] == [True, 6, True]
    assert (rosz.message_class("std_msgs/Header"), type(rz.latest("/joint_states").value.header)) == (
        (rosz.message_class("std_msgs/msg/Header"),) * 2
    )
    # 同名类型的旧对象: 定义还相容就按新定义校验后收下, 不相容则报错
    assert changed[1](inner=first[0](x=3)).inner == changed[0](x=3)
    with pytest.raises(rosz.EncodeError, match="超出 i8 范围"):
        first[1](inner=changed[0](x=1000))


OFFLINE = """
import sys
import rosz

directory = sys.argv[1]
GOAL, REQUEST = "test_msgs/action/Fibonacci_Goal", "test_msgs/srv/BasicTypes_Request"


def outcome(call):
    try:
        return call().to_dict()
    except Exception as e:
        return type(e).__name__


print(outcome(lambda: rosz.add_msg_dirs([directory, directory + "/missing"])), outcome(lambda: rosz.message_class(GOAL)()))
rosz.add_msg_dirs([directory])
goal, request = rosz.message_class(GOAL), rosz.message_class(REQUEST)
print(outcome(lambda: goal(order=5)), request(int32_value=-7).int32_value)
for wrong in (lambda: goal(orders=5), lambda: goal(order="5"), lambda: request(int32=1), lambda: request(bool_value="a")):
    print(outcome(wrong))
"""


def test_classes_from_added_dirs_without_router():
    # 子进程: 本进程的用例已登记过这些类型
    env = {name: value for name, value in os.environ.items() if name != "ROSZ_ROUTER"}
    out = subprocess.run([sys.executable, "-c", OFFLINE, TEST_MESSAGES], capture_output=True, text=True, env=env, timeout=60)
    assert out.stdout.splitlines() == ["ValueError LookupError", "{'order': 5} -7", *["EncodeError"] * 4], out.stderr
