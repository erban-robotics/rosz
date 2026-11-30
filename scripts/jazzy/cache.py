"""缓存订阅互通测试的 rclpy 发布端 (jazzy 容器内).

从标准输入逐行读 JSON 命令, 各打印一行 JSON 结果. "pub" 是自取的发布端名, 同一话题可以有多个:
  {"create": pub, "topic": 话题, "type": "JointState" 或 "String", "depth": 深度, "latched": 是否 transient_local}
  {"publish": pub, "values": [整数...]}    依次发, JointState 放在 position 与 header.stamp (纳秒), String 为其十进制文本
  {"destroy": pub}
  {"subscribers": pub}                     该发布端看到的订阅端个数
"""

import json
import sys

import rclpy
from rclpy.qos import DurabilityPolicy, QoSProfile
from sensor_msgs.msg import JointState
from std_msgs.msg import String


def to_message(kind, value):
    if kind is String:
        return String(data=str(value))
    message = JointState(position=[float(value)])
    message.header.stamp.sec, message.header.stamp.nanosec = divmod(value, 10**9)
    return message


def main():
    rclpy.init()
    node = rclpy.create_node("rosz_cache_peer")
    publishers = {}
    print("ready", flush=True)
    for line in sys.stdin:
        command = json.loads(line)
        result = None
        if "create" in command:
            durability = DurabilityPolicy.TRANSIENT_LOCAL if command["latched"] else DurabilityPolicy.VOLATILE
            qos = QoSProfile(depth=command["depth"], durability=durability)
            kind = {"JointState": JointState, "String": String}[command["type"]]
            publishers[command["create"]] = node.create_publisher(kind, command["topic"], qos)
        elif "publish" in command:
            publisher = publishers[command["publish"]]
            for value in command["values"]:
                publisher.publish(to_message(publisher.msg_type, value))
        elif "destroy" in command:
            node.destroy_publisher(publishers.pop(command["destroy"]))
        else:
            result = publishers[command["subscribers"]].get_subscription_count()
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
