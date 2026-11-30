"""action client 互通测试的 rosz 对端: 单独的进程, 可以强杀. 行为与 scripts/jazzy/action.py 的 rclpy server 一致 (见其文件头), 但不拒绝取消, 同时至多 1 个 goal.

用法: python3 action_server.py <消息目录> <action 名>
"""

import json
import sys
import time

import rosz

FIBONACCI = "test_msgs/action/Fibonacci"


def accept(goal):
    if goal.order == 101:
        time.sleep(3)
    return goal.order >= 0


def execute(goal, handle):
    sequence = [0, 1] if goal.order < 100 else [goal.order]
    if goal.order < 100:
        while len(sequence) < goal.order:
            sequence.append(sequence[-1] + sequence[-2])
            handle.publish_feedback({"sequence": sequence})
        print(">", json.dumps([goal.order, rosz.GoalStatus.SUCCEEDED]), flush=True)
        return {"sequence": sequence}
    while not handle.cancel_requested:
        handle.publish_feedback({"sequence": sequence})
        time.sleep(0.05)
    print(">", json.dumps([goal.order, rosz.GoalStatus.CANCELED]), flush=True)
    return rosz.Canceled({"sequence": sequence})


if __name__ == "__main__":
    session = rosz.shared()
    session.add_msg_dirs([sys.argv[1]])
    server = session.create_action_server(FIBONACCI, sys.argv[2], execute, accept=accept)
    print("> ready", flush=True)
    sys.stdin.readline()
