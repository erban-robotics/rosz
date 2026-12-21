"""互通测试: `rosz.RosoutHandler` 将 Python `logging` 输出发到 `/rosout` (`rcl_interfaces/msg/Log`).

由 scripts/jazzy/e2e.sh 运行; 另需环境变量 ROSZ_JAZZY_CONTAINER (容器名, e2e.sh 给出).
"""

import contextvars
import json
import logging
import os
import shlex
import subprocess
import time

import pytest

import rosz

CONTAINER = os.environ["ROSZ_JAZZY_CONTAINER"]
COMMAND_ID = contextvars.ContextVar("command_id", default="-")


class CommandIdFilter(logging.Filter):
    def filter(self, record):
        record.command_id = COMMAND_ID.get()
        return True


@pytest.fixture(scope="module")
def rz():
    return rosz.connect()


def listen_rosout(topic, count, *flags):
    """在容器里起 rclpy 订阅端监听 rcl_interfaces/msg/Log."""
    command = "source /env.sh; exec python3 /rosz/scripts/jazzy/listen.py " + shlex.join(
        [topic, "rcl_interfaces/msg/Log", "--count", str(count), *flags]
    )
    listener = subprocess.Popen(["docker", "exec", CONTAINER, "bash", "-c", command], stdout=subprocess.PIPE, text=True)
    if listener.stdout.readline().strip() != "ready":
        raise RuntimeError("rclpy 订阅端未就绪")
    return listener


def received(listener, timeout=15):
    out = listener.communicate(timeout=timeout)[0]
    return [json.loads(line) for line in out.splitlines()]


def test_rosout_handler_levels_fields_and_command_id(rz):
    topic = "/rosz/test_rosout_levels"
    logger = logging.getLogger("rosz_e2e.commands")
    logger.setLevel(logging.DEBUG)
    logger.propagate = False

    with rosz.RosoutHandler(rz, topic=topic) as handler:
        assert isinstance(handler, logging.Handler)
        assert handler.topic == topic
        handler.addFilter(CommandIdFilter())
        handler.setFormatter(logging.Formatter("[%(command_id)s] %(message)s"))
        logger.addHandler(handler)
        try:
            token = COMMAND_ID.set("cmd-42")
            try:
                logger.debug("d")
                logger.info("accepted cmd")
                logger.warning("warned")
                logger.error("failed")
                logger.critical("fatal")
            finally:
                COMMAND_ID.reset(token)

            time.sleep(0.5)
            # 默认 QoS 为 transient_local, 晚订阅者也能收到历史记录
            got = received(listen_rosout(topic, 5, "--depth", "10", "--transient-local"))
        finally:
            logger.removeHandler(handler)

    assert [m["level"] for m in got] == [10, 20, 30, 40, 50]
    assert [m["name"] for m in got] == ["rosz_e2e.commands"] * 5
    assert [m["msg"] for m in got] == [
        "[cmd-42] d",
        "[cmd-42] accepted cmd",
        "[cmd-42] warned",
        "[cmd-42] failed",
        "[cmd-42] fatal",
    ]
    assert all(m["file"].endswith("test_rosout.py") for m in got)
    assert all(m["function"] == "test_rosout_handler_levels_fields_and_command_id" for m in got)
    assert all(m["line"] > 0 for m in got)
    assert all(m["stamp"]["sec"] > 0 and 0 <= m["stamp"]["nanosec"] < 1_000_000_000 for m in got)


def test_rosout_handler_default_topic_and_exception_traceback(rz):
    logger = logging.getLogger("rosz_e2e.exc")
    logger.setLevel(logging.INFO)
    logger.propagate = False

    with rz.subscribe(["/rosout"]) as sub:
        handler = rosz.RosoutHandler(rz)
        assert handler.topic == "/rosout"
        logger.addHandler(handler)
        try:
            deadline = time.monotonic() + 10.0
            found = None
            while found is None and time.monotonic() < deadline:
                try:
                    raise ValueError("boom")
                except ValueError:
                    logger.exception("command failed")
                msg = sub.recv(timeout=0.3)
                if msg is not None and msg.value is not None and msg.value.name == "rosz_e2e.exc":
                    found = msg.value
        finally:
            logger.removeHandler(handler)
            handler.close()
            # close 幂等, close 后 emit 不报错
            handler.close()
            logger.info("after close")

    assert found is not None
    assert found.level == 40
    assert found.name == "rosz_e2e.exc"
    assert "command failed" in found.msg
    assert "ValueError: boom" in found.msg
