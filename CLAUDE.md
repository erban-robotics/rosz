# rosz

不装 ROS 也能作为对等成员接入 ROS 2 生态 (ros2 CLI, rviz, Foxglove, MCAP, 厂商驱动, rmw_zenoh 协议) 的通用开源库, 不只服务 erban-caring. 生态的好处在线的另一头, rosz 不在进程内复刻生态. 用法与语义以 `README.md` 为准, 改行为时同步改它.

## 划界

- 加功能前先问: 这是 ROS 定义成协议或标准的东西 (线协议的 topic / service / action / 图, IDL 保真, TF 语义, QoS, 协议必需的少量辅助), 还是框架 (executor, spin, launch, lifecycle, 插件), 算法 (几何, 规划, 控制) 或某个项目的私有约定? 只有前者进 rosz, 其余放调用方
- 不依赖任何 ROS 包, 包括 rclpy (但要验证与 rclpy 互通). 其他依赖尽量不加, 要加新的 Rust crate, Python 包或 npm 包先停下问 leo, 逐个讨论
- 查看器 (`rosz view`) 也要支持操作 (发布, 服务, action). 不加启动开关, 登录, 白名单这类限制, 误操作靠界面上的二次确认

## 测试

- 入口与依赖见 README "开发与测试". rosz-access 的时序语义靠 `tests/e2e` (jazzy 容器) 测, 查看器协议与界面不写自动化测试, 不写 mock
- e2e 的 wheel 与发版同样经 zig 编, CI 在 x86_64 与 aarch64 上各跑一遍, 所以进程退出用例不用另外拿发版 wheel 手动复测
