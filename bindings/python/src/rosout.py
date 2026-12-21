"""将 Python logging 记录发布到 ROS 2 `/rosout` (`rcl_interfaces/msg/Log`)."""

import logging
import threading

_STATE = threading.local()
_DEFAULT_TOPIC = "/rosout"
_LOG_MSG_TYPE = "rcl_interfaces/msg/Log"
_QoSProfile = None  # 由 rosout.rs 注入


def _level(levelno):
    if levelno >= 50:
        return 50  # FATAL
    if levelno >= 40:
        return 40  # ERROR
    if levelno >= 30:
        return 30  # WARN
    if levelno >= 20:
        return 20  # INFO
    return 10  # DEBUG


def _stamp(created):
    sec = int(created)
    nanosec = round((created - sec) * 1_000_000_000)
    if nanosec >= 1_000_000_000:
        sec += 1
        nanosec -= 1_000_000_000
    elif nanosec < 0:
        sec -= 1
        nanosec += 1_000_000_000
    return {"sec": sec, "nanosec": nanosec}


def _to_log_message(record, formatted):
    return {
        "stamp": _stamp(record.created),
        "level": _level(record.levelno),
        "name": str(record.name or ""),
        "msg": formatted,
        "file": str(record.pathname or ""),
        "function": str(record.funcName or ""),
        "line": max(0, min(0xFFFFFFFF, int(record.lineno or 0))),
    }


class RosoutHandler(logging.Handler):
    """把 Python logging 输出发布到 ROS 2 `/rosout` (`rcl_interfaces/msg/Log`).

    默认 QoS 与 ROS 2 `rmw_qos_profile_rosout_default` 一致: depth=1000, reliable, transient_local.
    `formatter` / `filter` 按标准 `logging.Handler` 生效; `msg` 为 `self.format(record)`.
    """

    def __init__(self, session, topic=_DEFAULT_TOPIC, qos_profile=None, level=logging.NOTSET):
        super().__init__(level=level)
        if qos_profile is None:
            qos_profile = _QoSProfile(depth=1000, reliability="reliable", durability="transient_local")
        self._publisher = session.create_publisher(_LOG_MSG_TYPE, topic, qos_profile)
        self._topic = self._publisher.topic
        self._closed = False

    @property
    def topic(self):
        return self._topic

    def emit(self, record):
        if self._closed or getattr(_STATE, "emitting", False):
            return
        publisher = self._publisher
        if publisher is None:
            return
        _STATE.emitting = True
        try:
            formatted = self.format(record)
            publisher.publish(_to_log_message(record, formatted))
        except SystemExit:
            return
        except Exception:
            if not self._closed:
                self.handleError(record)
        finally:
            _STATE.emitting = False

    def close(self):
        self.acquire()
        try:
            if not self._closed:
                self._closed = True
                publisher = self._publisher
                self._publisher = None
                if publisher is not None:
                    publisher.destroy()
            super().close()
        finally:
            self.release()

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        self.close()
