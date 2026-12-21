//! `/rosout` logging handler: 把 Python `logging` 输出发到 ROS 2 `/rosout` (`rcl_interfaces/msg/Log`).
//! 具体实现见嵌入的 `rosout.py` (`logging.Handler` 子类).

use std::ffi::CStr;

use pyo3::ffi::c_str;
use pyo3::prelude::*;

const SOURCE: &CStr = c_str!(include_str!("rosout.py"));

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let module = PyModule::from_code(py, SOURCE, c_str!("rosz/rosout.py"), c_str!("rosz._rosout"))?;
    module.setattr("_QoSProfile", m.getattr("QoSProfile")?)?;
    m.add("RosoutHandler", module.getattr("RosoutHandler")?)?;
    Ok(())
}
