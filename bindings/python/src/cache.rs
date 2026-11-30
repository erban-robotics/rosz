//! 缓存订阅 (`session.cache()`). 每次取都新建 `Message`, 只共用收到的原始字节, 解码出的值各归各的.

use pyo3::prelude::*;

use crate::exit::block_on_interruptible;
use crate::service::duration;
use crate::{Message, Session, to_py_err};

/// 一个话题的缓存, 用法见 README. 由 `session.cache()` 得到, 同一会话同一话题的都是同一份数据.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct Cache {
    inner: rosz_access::Cache,
}

pub(crate) fn open(py: Python<'_>, session: &Session, topic: String, depth: usize) -> PyResult<Cache> {
    let session = session.inner.clone();
    let cache = async move { session.cache(&topic, depth).await };
    Ok(Cache { inner: block_on_interruptible(py, cache)?.map_err(|e| to_py_err(py, e))? })
}

#[pymethods]
impl Cache {
    /// 最新一条 `rosz.Message`, 还没收到过为 None. 不等.
    fn latest(&self) -> Option<Message> {
        self.inner.latest().map(Message::new)
    }

    /// 最近至多 `n` 条 `rosz.Message`, 从旧到新. 不等.
    fn history(&self, n: usize) -> Vec<Message> {
        self.inner.history(n).into_iter().map(Message::new).collect()
    }

    /// 缓存里最早到达的, `header.stamp` 严格晚于 `stamp_ns` (整数, Unix 纳秒) 的一条 `rosz.Message`; 没有就等,
    /// `timeout_sec` 秒内没有为 None. 不保证逐条不漏.
    /// 类型没有 Header, 或解不了 (没有定义等) 抛 ValueError; 还没有过发布端, 类型未知时先等, 得知后再按此判断.
    fn wait_newer(&self, py: Python<'_>, stamp_ns: i64, timeout_sec: f64) -> PyResult<Option<Message>> {
        let (cache, timeout) = (self.inner.clone(), duration(timeout_sec));
        let found = async move { cache.wait_newer(stamp_ns, timeout).await };
        let found = block_on_interruptible(py, found)?.map_err(|e| to_py_err(py, e))?;
        Ok(found.map(Message::new))
    }

    fn __repr__(&self) -> String {
        format!("<rosz.Cache {}>", self.inner.topic())
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Cache>()
}
