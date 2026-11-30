"""TF 互通测试的 tf2_ros 对端 (jazzy 容器内). 自己的 ROS domain (环境变量 ROS_DOMAIN_ID) 里不要有别的 TF 发布端.

从标准输入逐行读 JSON 命令, 各打印一行 JSON 结果. 时刻一律为整数纳秒, 变换写成 [父, 子, 时刻, [x, y, z], [x, y, z, w]]:
  {"feed": [变换...], "static": false}     把这些变换放进 tf2_ros Buffer, 并作为一条消息发到 /tf (static 时为 /tf_static)
  {"lookup": [目标, 来源, 时刻]}           查询 (时刻 0 为最新), 结果为变换, 失败为 "异常类名: 说明"
  {"point": [x, y, z], "by": 变换}         tf2_geometry_msgs.do_transform_point 的结果
  {"pose": [[x, y, z], [x, y, z, w]], "by": 变换}   tf2_geometry_msgs.do_transform_pose 的结果
"""

import json
import sys

import rclpy
from geometry_msgs.msg import PointStamped, Pose, TransformStamped
from rclpy.qos import DurabilityPolicy, QoSProfile
from rclpy.time import Time
from tf2_geometry_msgs import do_transform_point, do_transform_pose
from tf2_msgs.msg import TFMessage
from tf2_ros import Buffer, TransformException


def write(message, fields, values):
    for field, value in zip(fields, values):
        setattr(message, field, float(value))


def read(message, fields):
    return [getattr(message, field) for field in fields]


def to_message(parent, child, stamp_ns, translation, rotation):
    message = TransformStamped(child_frame_id=child)
    message.header.frame_id = parent
    message.header.stamp.sec, message.header.stamp.nanosec = divmod(stamp_ns, 10**9)
    write(message.transform.translation, "xyz", translation)
    write(message.transform.rotation, "xyzw", rotation)
    return message


def main():
    rclpy.init()
    node = rclpy.create_node("rosz_tf_peer")
    latched = QoSProfile(depth=1, durability=DurabilityPolicy.TRANSIENT_LOCAL)
    publishers = {False: node.create_publisher(TFMessage, "/tf", 100), True: node.create_publisher(TFMessage, "/tf_static", latched)}
    buffer = Buffer()

    def feed(transforms, static):
        messages = [to_message(*transform) for transform in transforms]
        for message in messages:
            (buffer.set_transform_static if static else buffer.set_transform)(message, "peer")
        publishers[static].publish(TFMessage(transforms=messages))

    def lookup(target, source, stamp_ns):
        try:
            found = buffer.lookup_transform(target, source, Time(nanoseconds=stamp_ns))
        except TransformException as error:
            return f"{type(error).__name__}: {error}"
        stamp, transform = found.header.stamp, found.transform
        stamp_ns = stamp.sec * 10**9 + stamp.nanosec
        return [found.header.frame_id, found.child_frame_id, stamp_ns, read(transform.translation, "xyz"), read(transform.rotation, "xyzw")]

    def transform_point(point, by):
        message = PointStamped()
        write(message.point, "xyz", point)
        return read(do_transform_point(message, to_message(*by)).point, "xyz")

    def transform_pose(position, orientation, by):
        message = Pose()
        write(message.position, "xyz", position)
        write(message.orientation, "xyzw", orientation)
        message = do_transform_pose(message, to_message(*by))
        return [read(message.position, "xyz"), read(message.orientation, "xyzw")]

    print("ready", flush=True)
    for line in sys.stdin:
        command = json.loads(line)
        if "feed" in command:
            result = feed(command["feed"], command["static"])
        elif "lookup" in command:
            result = lookup(*command["lookup"])
        elif "point" in command:
            result = transform_point(command["point"], command["by"])
        else:
            result = transform_pose(*command["pose"], command["by"])
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
