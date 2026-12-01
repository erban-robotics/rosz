# messages

- `jazzy/`: 编译期内置的 ROS 2 jazzy 消息, 服务与 action 定义, 复制自 `ros:jazzy-ros-base` 镜像 `/opt/ros/jazzy/share/*/msg`, `*/srv` 与 `*/action` (`.srv` 与 `.action` 只取此处已有的包, 另加 std_srvs 5.3.8; 另加 apt `ros-jazzy-audio-common-msgs` 0.4.1 的 `audio_common_msgs`, erban 录制近讲麦音频用, 许可证 BSD, 与 apt 的 `ros-jazzy-nav2-msgs` 1.3.14, `ros-jazzy-map-msgs` 2.4.1, 看 Nav2 话题与调它的服务和 action 用, 以及 nav2_msgs 的 action 引用的 `ros-jazzy-geographic-msgs` 1.0.6 (许可证 BSD)) (common_interfaces 5.3.8, rcl_interfaces 2.0.4, geometry2 0.36.23 等, 版本见各包 `package.xml`). 许可证同上游 (各包 `package.xml` 的 `<license>`, 多为 Apache-2.0)
- `erban/`: 编译期内置的 erban 自定义消息 (`hand/msg/PressureSensor` 来自 erban-caring `orin/robot_state/messages`)
- `test/`: test_msgs 2.0.4 (`.msg`, `.srv` 与 `.action`), 与服务互通测试用的 `erban_interfaces` (`Receipt.msg`, `GetPreset.srv`, 取自 erban-caring `.scratch/rosz/idl-draft`), 不内置, 只在测试里运行时追加
- `golden/`: 解码金样本. 由 `scripts/jazzy/golden.sh` 在一次性 jazzy 容器里生成 (现有样本生成于 rmw_zenoh_cpp 0.2.11; 容器换到 0.2.13 后核对过: 参照值与 hash 不变, 部分 `.cdr` 字节不同但长度不变, 用新样本跑解码测试全过; padding 不清零, 同一版本连续生成两次也会有字节差异): `<rmw>/<样例>.cdr` 为 rclpy `serialize_message` 输出 (rmw_zenoh_cpp 与 rmw_fastrtps_cpp 各一份, 两者 padding 内容不同), `expected.json` 为 rclpy 参照值, `hashes.json` 为 rosidl 生成的 RIHS01 (`.srv` 含顶层与 `_Request/_Response/_Event` 四个, `.action` 含顶层与全部派生类型共 13 个)

更新内置定义: 换 `jazzy/` 下文件后重新生成金样本, `cargo test -p rosz-decode` 通过即可.
