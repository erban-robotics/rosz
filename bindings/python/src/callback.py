"""rosz 的回调线程: 纯 Python 循环, 逐个取 Rust 侧交来的调用执行, 用户回调之下没有 Rust 栈帧 (原因见 exit.rs)."""

import logging
import threading


def start(name, count, calls):
    """起 count 个线程执行 calls (可迭代, 逐个取出调用, 阻塞到有下一个)."""
    for index in range(count):
        threading.Thread(target=_run, args=(calls,), name=f"{name}-{index}", daemon=True).start()


def log_warning(text):
    logging.getLogger("rosz").warning("%s", text)


def log_error(text, error):
    logging.getLogger("rosz").error("%s: %s", text, error, exc_info=error)


def is_accepted(accept, goal):
    return bool(accept(goal))


def _run(calls):
    for call in calls:
        _execute(call)


def _execute(call):
    try:
        function, arguments = call.prepare()
        result = function(*arguments)
    except BaseException as error:
        call.fail(error)
    else:
        call.finish(result)
