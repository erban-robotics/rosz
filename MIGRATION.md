# 从 0.5 迁到 0.6

各项的完整语义见 [README.md](README.md).

## Python

### 服务调用失败改为抛异常

`Client.call` 失败时不再返回 `None`. 把 `if response is None` 改成捕获异常:

```python
try:
    response = client.call({"data": True}, timeout_sec=2.0)
except rosz.ServiceUnavailable:
    ...    # 没有发出, 可以放心重试
except rosz.CallError:
    ...    # CallTimeout 或 ServerLost: 已发出, 结果未知, 有副作用的请求不要直接重发
```

- `service_is_ready()` 与 `wait_for_service()` 也要求类型 hash 一致
- 服务的 `destroy()` 与出 `with` 时, 默认最多等 5 s 让已收到的请求处理完

### 收到的消息改为类型对象

收到的消息, 服务的请求与应答一律用属性访问: `msg.value["header"]["stamp"]` 改成 `msg.value.header.stamp`.

- 用到 `isinstance(value, dict)`, `.get()`, `in`, 遍历, `**value`, 或与 dict 做 `==` 的地方都要改
- 需要 dict 时用 `.to_dict()`, 其中的数组是 list, 不再是 numpy
- 发布的消息与 callback 返回的 dict 不用改
- callback 返回类型对象时会核对类型名, 不能直接 `return request`

### 失败应答不再自动填 Receipt

callback 出错时默认回零值应答. 要在应答里写明失败, 传入 `create_service(..., on_failure=fn)`, `fn(error, response) -> response`:

| 情况 | `error` | 0.5 的 Receipt `code` |
|---|---|---|
| 请求解不了 | `rosz.DecodeError` | 1 |
| 返回值不合定义 | `rosz.EncodeError` (带 `.path`) | 5 |
| callback 抛异常 | 原异常 | 5 |

## 命令行

- 用法错的退出码从 1 改为 2, 所有子命令都是, 包括没给 router 和 `--msg-dir` 加载失败
- 新增 `rosz call` 与 `rosz send-goal`. 这两个会写, 可能让机器人动起来

## Rust

| 0.5 | 0.6 |
|---|---|
| `Client::call` 返回 `Result<Option<Value>, Error>` | 返回 `Result<Value, Error>`, 调用失败为 `Error::Call(CallError)` |
| `HandlerError` | `BoxError` |
| `ServiceFailure` | `Failure` |
| `ServiceOptions.on_failure` | `ServiceOptions.failure`, 类型为 `FailureOptions { on_failure, report }` |
| `Service::close()` | `Service::close(时限)` |
| `QUERY_TIMEOUT` | `CALL_TIMEOUT_MAX` |
| `RECEIPT_*` | 已删除 |
