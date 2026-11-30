"""action 互通测试的 rclpy 对端 (jazzy 容器内).

用法: python3 action.py client <包/action/类型> <action 名> '<JSON 步骤列表>'
等 server (10 s, 没有则退出码 1) 后依次执行各步骤, 每步打印一行 "> " 加 JSON (zenoh 的日志也打到 stdout). goal 以步骤里给的名字称呼, 步骤为 [种类, 参数...]:
  ["send", 名字, 目标]            发 goal -> {"accepted", "sec"} (sec 为应答用时)
  ["feedback", 名字, 条数]        等收到这么多条 feedback -> 各条的值
  ["result", 名字, 次数]          同时取这么多次结果, 全部等到 -> 各次的 [状态, 结果]
  ["cancel", 名字]                按 id 取消 -> {"code", "goals": 被取消的各 goal 的名字, "sec"}
  ["cancel_all"]                  取消全部 -> 同上
  ["cancel_before", 名字, 纳秒]   取消该 goal 的接受时刻 (SendGoal 应答里的) 加这么多纳秒及以前的 goal -> 同上
  ["sleep", 秒]                   -> null
"""

import importlib
import json
import sys
import time

import rclpy
from action_msgs.srv import CancelGoal
from rclpy.action import ActionClient
from rclpy.time import Time

from listen import plain
from service import fill

# 一步最多等这么久, 秒
STEP_TIMEOUT_SEC = 30.0


class Client:
    def __init__(self, node, action_type, name):
        package, _, type_name = action_type.split("/")
        self.node = node
        self.type = getattr(importlib.import_module(f"{package}.action"), type_name)
        self.client = ActionClient(node, self.type, name)
        # ActionClient 只能按 id 取消, 其余两种直接调取消服务
        self.canceler = node.create_client(CancelGoal, f"{name}/_action/cancel_goal")
        self.handles, self.feedback_of = {}, {}

    def wait(self, *futures):
        started = time.monotonic()
        for future in futures:
            rclpy.spin_until_future_complete(self.node, future, timeout_sec=STEP_TIMEOUT_SEC)
        return [future.result() for future in futures], time.monotonic() - started

    def send(self, name, goal):
        received = self.feedback_of[name] = []
        on_feedback = lambda message: received.append(plain(message.feedback))  # noqa: E731
        future = self.client.send_goal_async(fill(self.type.Goal(), goal), feedback_callback=on_feedback)
        (handle,), sec = self.wait(future)
        self.handles[name] = handle
        return {"accepted": handle.accepted, "sec": sec}

    def feedback(self, name, count):
        deadline = time.monotonic() + STEP_TIMEOUT_SEC
        while len(self.feedback_of[name]) < count and time.monotonic() < deadline:
            rclpy.spin_once(self.node, timeout_sec=0.1)
        return self.feedback_of[name]

    def result(self, name, count):
        responses, _ = self.wait(*[self.handles[name].get_result_async() for _ in range(count)])
        return [[response.status, plain(response.result)] for response in responses]

    def canceled(self, future):
        (response,), sec = self.wait(future)
        names = {bytes(handle.goal_id.uuid): name for name, handle in self.handles.items()}
        goals = [names[bytes(info.goal_id.uuid)] for info in response.goals_canceling]
        return {"code": response.return_code, "goals": goals, "sec": sec}

    def cancel(self, name):
        return self.canceled(self.handles[name].cancel_goal_async())

    def cancel_all(self):
        return self.canceled(self.canceler.call_async(CancelGoal.Request()))

    def cancel_before(self, name, offset_ns):
        request = CancelGoal.Request()
        accepted_ns = Time.from_msg(self.handles[name].stamp).nanoseconds
        request.goal_info.stamp = Time(nanoseconds=accepted_ns + offset_ns).to_msg()
        return self.canceled(self.canceler.call_async(request))

    def sleep(self, sec):
        time.sleep(sec)


def main():
    _, _, action_type, name, steps = sys.argv
    rclpy.init()
    node = rclpy.create_node("rosz_action_peer")
    client = Client(node, action_type, name)
    if not client.client.wait_for_server(timeout_sec=10.0):
        sys.exit(1)
    for kind, *arguments in json.loads(steps):
        print(">", json.dumps(getattr(client, kind)(*arguments)), flush=True)
    node.destroy_node()
    rclpy.shutdown()


if __name__ == "__main__":
    main()
