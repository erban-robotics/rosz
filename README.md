# rosz

不装 ROS 即可接入 ROS 2 (rmw_zenoh), 读写话题, 收发服务与 action: 直连 Zenoh router, 靠 liveliness token 发现对端, 按内置 `.msg` / `.srv` / `.action` (common_interfaces jazzy 全套 + nav2_msgs + map_msgs + geographic_msgs + audio_common_msgs + erban 自定义) 通用解码, 并解码 JPEG 与深度 (`16UC1; zstd`, `16UC1; compressedDepth`). 同一份 Rust 代码出 Rust 库, Python wheel, 浏览器 WASM 与 `rosz` 命令行; 另有共享可视化 UI 包 rosz-ui (`packages/rosz-ui`, ADP, erban-caring webapp 与查看器共用).

支持订阅 (含缓存订阅), 发布, TF 查询, 采集写 MCAP, 服务与 action 的 server 与 client. 只实现协议与标准语义, 不是框架, 不依赖任何 ROS 包. 传输层建在 hiroz 0.2.1 之上 (rmw_zenoh 线协议, 按类型名 + hash 的原始订阅与 ROS 图; zenoh 钉 1.9.0, 与现场 rmw_zenoh_cpp 0.2.13 / router 1.7.2 互通), 默认以 client 模式连 router.

## 安装

产物都挂在 [GitHub Release](https://github.com/erban-robotics/rosz/releases), 不发公共平台. 以 `v0.15.1` 为例:

- Python (x86_64 / aarch64, Python 3.8+, glibc 2.17+; ROS1 Noetic 容器的系统 python3.8 可直接装): `pip install rosz --find-links https://github.com/erban-robotics/rosz/releases/expanded_assets/v0.15.1`
- uv 项目: 在 `pyproject.toml` 里钉住版本, 并写同一版本的 Release 地址, 升级时两处一起改:

  ```toml
  [project]
  dependencies = ["rosz==0.15.1"]

  [tool.uv]
  find-links = ["https://github.com/erban-robotics/rosz/releases/expanded_assets/v0.15.1"]
  ```
- CLI 与查看器: 下载 `rosz-0.15.1-linux-x86_64` (或 `-aarch64`), musl 静态单文件, 查看器前端已嵌入, `chmod +x` 即用 (`rosz view` 即查看器)
- npm (浏览器解码): `"@erban-robotics/rosz-wasm": "https://github.com/erban-robotics/rosz/releases/download/v0.15.1/erban-robotics-rosz-wasm-0.15.1.tgz"`. npm 12 起默认 `allow-remote=none`, 拒装远程 tgz, 需在项目 `.npmrc` 写 `allow-remote=all` (或安装时加 `--allow-remote=all`)
- npm (共享 UI 包): `"@erban-robotics/rosz-ui": "https://github.com/erban-robotics/rosz/releases/download/v0.15.1/erban-robotics-rosz-ui-0.15.1.tgz"`, 同样需 `allow-remote=all`, 依赖的同版本 rosz-wasm 随之装上. 接入方式见 [packages/rosz-ui/README.md](packages/rosz-ui/README.md)
- Rust: `rosz-access = { git = "https://github.com/erban-robotics/rosz", tag = "v0.15.1" }` (只解码用 `rosz-decode`)

从 0.5 升级到 0.6 有不兼容的改动, 见 [MIGRATION.md](MIGRATION.md).

## router 地址与节点名

`--router` (Python 为 `connect(router=...)`) 优先, 其次环境变量 `ROSZ_ROUTER`, 都没有则报错; 不内置默认地址. 写法 `tcp/192.168.1.10:7447`, `192.168.1.10:7447` 或 `192.168.1.10` (端口默认 7447). ROS domain 取 `ROS_DOMAIN_ID` (默认 0). 环境变量 `ZENOH_CONFIG_OVERRIDE` (与 rmw_zenoh 同写法, `键=值;键=值`) 会叠加到连接配置上.

`--namespace` (Python 为 `connect(namespace=...)`) 优先, 其次环境变量 `ROSZ_NAMESPACE`, 没有或为空时不设前缀 (传空串可忽略环境变量). 写入 Zenoh 会话顶层 `namespace` 配置, 与 `rmw_zenoh` 的 `namespace` / `ZENOH_CONFIG_OVERRIDE='namespace="..."'` 直接互通; `shared()`, 命令行与查看器都读该环境变量. 前缀须为无通配符的合法 key expression, 首尾不能有 `/`, 不能含空段或 `@` 开头的保留段.

每个会话在 ROS 图里是一个节点 (根命名空间), 默认叫 `rosz`. Python 用 `connect(node_name="...")` 设, `shared()` 取环境变量 `ROSZ_NODE_NAME` (未设或为空为 `rosz`, `connect` 不看它), Rust 用 `Session::open_as`; 命令行与查看器固定为 `rosz`. 名字须合 ROS 节点名规则 (字母, 数字, 下划线, 不以数字开头, 至多 255 个字符), 不合的在连 router 之前报错 (Python 为 ValueError). 不查重名: 同名会话收发不受影响, 但 `ros2 node info`, `ros2 action info` 等按节点名查询的工具分不清它们, 同一 domain 里有多个会话时各取一个名字.

### 同机大消息走共享内存 (绑定网卡的 peer 模式)

默认的 client 只连 router, 图像这类大消息都经 router 走 TCP. 同机或机器人内网收发大消息可以改用绑定指定网卡的 peer 模式: 配合会话级 `namespace` 隔离多车, 经 router gossip 发现同 namespace 对端并主动直连, 同机可走共享内存 (不再经 router 转发).

```python
session = rosz.connect(peer_interface="eth0")   # 参数优先, 其次环境变量 ROSZ_PEER_INTERFACE; 没有或为空为 client
```

Rust 用 `Session::open_with`. `shared()`, 命令行与查看器只看环境变量. 监听与连 router 都只经这个网卡, 并关闭 `gossip.multihop`, 启用 `autoconnect: { peer: ["peer"] }` 与 `autoconnect_strategy: { peer: { peer: "always" } }`. 不读 `ZENOH_SESSION_CONFIG_URI`, 但 `ZENOH_CONFIG_OVERRIDE` 仍会叠加上来, 能改掉这些限制.

- 只支持 Linux. 网卡要存在, 已启用, 有 IPv4, 而且 router 要能经它到达. 不满足, 或 5 s 内连不上 router 时, 抛 `ConnectionError` (Rust 为 `Error::Connect`), 不退回 client. 网卡地址在进程里只查一次, 换地址后要重启进程.
- 要走共享内存, 两端须同一用户, 共用 `/dev/shm` (容器用 `ipc: host`), 都开着共享内存, memlock 都不限. 本端的 memlock 不是 unlimited 时告警, 关掉共享内存, 走 TCP. 同机的 peer 直连进来但没协商成共享内存时也告警 (每个 peer 一次).
- 协商成了 (zenoh 的 `is_shm` 为 true) 也不证明收得到图像: 收端 memlock 不够时, zenoh 1.9 会丢掉消息, 不报错也没有日志. 收到的内容照样要检查.
- 两个都用本模式的 rosz 会话在同 namespace 下会经 gossip 发现并主动建立直连, 无需经过 router 转发大流量; 跨机器人隔离靠 `namespace` 承担.
- 要靠 router 互相发现: router 停着时已有的直连不断, 但不能新建直连. peer 的话题要等它连进来才看得到, 所以建会话时多等 0.5 s, 更晚连进来的随后出现.
- 与 rosz 共用 `/dev/shm` 的程序, zenoh 都不要高于 1.9.0 (rmw_zenoh_cpp 0.2.11 是 1.8.0). 0.2.13 (zenoh 1.10.1) 直连 rosz 并走共享内存时出现过坏数据.
- 只给收发大消息的会话用. 控制类的服务与 action server 仍用 client; 容器里设了 `ROSZ_PEER_INTERFACE` 时, 给它们传 `peer_interface=""`.
- 绑网卡看的是从哪个网卡进出, 不看来源 IP: 经路由或 NAT 转进这个网卡的连接拦不住.

### rmw_zenohd 作 router 时的大消息

router 为 zenoh 1.10.0 / 1.10.1 (如 rmw_zenoh_cpp 0.2.13 的 `rmw_zenohd`), 开着 SHM, 且与 rosz 共享 `/dev/shm` 时, 两端 SHM 握手不兼容 ([zenoh#2883](https://github.com/eclipse-zenoh/zenoh/pull/2883)), 大消息 (默认阈值 3072 字节) 会收成坏载荷. rmw_zenohd 的默认配置关着 SHM, 不受影响; 用 `ZENOH_ROUTER_CONFIG_URI` 换成自己的配置而没写 `shared_memory` 时, SHM 是开的. 绕开: 换用其他版本的 router (如 zenohd 1.7.2), 或在 router 配置里写 `transport: { shared_memory: { enabled: false } }`.

rosz 不关 SHM, 遇到时告警并说明原因: router 开着 admin space 时建会话即告警 (每个 router 一次), 收到坏载荷时再告警 (每个共享内存段一次, 只在 Linux 上认得出), 解码错误也写明原因. 告警 Python 记到 `logging.getLogger("rosz")` (warning), 命令行 (含查看器) 写 stderr, Rust 默认记 `tracing` warn, 可用 `set_warning_hook` 改去处. 查看器页面上的解码错误仍是 "不支持的封装", 原因看启动它的终端.

## 命令行

终端里为人读格式; stdout 是管道或加 `--json` 时为结构固定的 JSON. 出错时退出码为 1, 命令行给的东西有错 (参数不对, 没给 router, 没有类型的定义等) 时为 2; JSON 模式下在 stdout 输出 `{"error": {"kind", "message", "candidates"}}`, 话题写错附最相近的候选.

```bash
export ROSZ_ROUTER=tcp/192.168.1.10:7447
rosz topics                         # 名称, 类型, 约 1 秒实测频率, 能否解码 (--no-rate 不测)
rosz echo /joint_states -n 1        # 大数组只显长度与开头; JSON 里 uint8[] 为 {"length", "head"}
rosz snapshot --out shots           # 默认全部图像话题, 每话题一条落文件, 输出清单
rosz stats /joint_states --seconds 3
rosz call /enable '{"data": true}'  # 调服务 (会写)
rosz send-goal /manip/action/exec_preset '{"preset_name": "home"}' --timeout 30   # 发 goal (会写)
```

| | 子命令 |
|---|---|
| 只读 | `topics`, `echo`, `snapshot`, `stats`, [`collect`](#采集-mcap) |
| 会写 | `call`, `send-goal`: 机器人可能因此动起来. 没有确认步骤, 也没有写开关, 能不能执行由 server 把关 |
| 能看也能写 | [`view`](#查看器): 页面上的[操作](#在页面上操作)每次都要确认 |

`snapshot` 落文件: 彩色为 JPEG (压缩图原样, 原始图编码), 深度为 16 位 PNG (毫米) 加伪彩色预览 PNG, 其他消息为 JSON; 清单 (`manifest.json`, 同时打印) 含每个文件路径, 接收时间, 采样时间及二者相对快照时刻的偏差 (毫秒).

`--msg-dir <目录>` 可追加 `.msg`, `.srv` 与 `.action` (目录内为 `<包>/msg/<类型>.msg` 等).

### 调服务与 action

`rosz call <服务名> ['<JSON>']` 与 `rosz send-goal <action 名> ['<JSON>']`, 不给 JSON 则从 stdin 读到 EOF.

- 类型取自在线的 server, 也可用 `--type` 指定 (如 `std_srvs/srv/SetBool`, `test_msgs/action/Fibonacci`), 给了就以它为准. 没有在线的 server 时报错; 同名的 server 有几种类型时也报错并列出, 要用 `--type` 选. 本地须有该类型的定义, 且 hash 与 server 的一致.
- JSON 里缺的字段填零值, 嵌套消息与数组里的每个消息也是. 数组本身不补元素, 定长数组给了就要给全. 多出的字段报错并列出合法字段, 其余校验同发布. 不收 `null`. 整数与浮点数不丢精度. 参数与 stdin 都没有内容 (或 stdin 是终端) 时报错, 不当作零值, 免得漏写参数触发动作; 全取零值写 `'{}'`.
- stdout 只有 JSON, 一行一个, 终端里也是, 提示与告警写 stderr. 字段全部输出, 数组不缩略, NaN 与无穷为 `null`. `call` 输出应答. `send-goal` 逐行输出 `{"feedback": {...}}` (打印跟不上时丢最旧的), 最后一行为 `{"status": "SUCCEEDED", "result": {...}}`. 失败时最后一行为上述 `{"error": ...}`, 但不加 `--json` 时终端里改为 stderr 上的一行文字.
- 退出码: 0 成功, `send-goal` 还须终态为 SUCCEEDED 且没有超时或被打断 (取消后照常完成的也是 1); 1 调用失败或 goal 没有成功 (拒绝, 超时, server 下线, 终态为 CANCELED, ABORTED 或 UNKNOWN); 2 用法错, 包括请求或 goal 不合定义, 没有类型的定义, 有几种类型, 这些都在发出之前发现.
- `--timeout` 默认 60 s, 从发出算起. `call` 最长 600 s, 超时或 Ctrl-C 后只是不再等, 请求照常处理. `send-goal` 的算到 goal 结束.
- `send-goal` 超时, 或收到 Ctrl-C (SIGINT), SIGTERM, SIGHUP (断开终端, `nohup` 也挡不住) 时先取消, 还没应答接受与否时也一样, 再等 goal 结束, 总共最多 8 s, 所以总用时可能比 `--timeout` 多约 10 s. server 的取消应答写在 stderr. 接受了取消不等于已停下, 收到终态才算. server 没能取消 (如拒绝) 就不再等. 确认不了 goal 已停下时, stderr 写明 "取消没有确认, goal 可能仍在执行", server 下线与终态为 UNKNOWN 时也是.
- 再来一个信号就立即退出, 不再等, 也没有最后一行 JSON, 没有确认停下时同样写明上面那句. 距第一个 0.3 s 以内的不算, 因为包装程序 (如 `uv run`) 会把 Ctrl-C 再转发一次. 超时后的第一个信号不算数, 要两个才立即退出.
- 被 SIGKILL 等直接杀死, 崩溃或断网时不会取消, Ctrl-Z 只挂起 rosz, goal 都照常执行. 进程没了就必须停下的, 要由 server 一侧保证.

## 查看器

```bash
rosz view --router tcp/192.168.1.10:7447    # 或 export ROSZ_ROUTER 后直接 rosz view
```

本机起 HTTP + WebSocket 服务 (默认只听 127.0.0.1, 端口 7450, 被占用时随机; `--port` 指定), 以 Chromium 系浏览器的 `--app` 独立窗口打开: 按 xdg 默认浏览器, 再扫 PATH 找 Chrome / Chromium / Edge / Brave / Vivaldi / Deepin 浏览器, 浏览器配置用独立目录 `~/.local/share/rosz/browser-profile`; 都没有则在默认浏览器开标签页. 关窗即退出 (浏览器子进程退出, 或 WebSocket 全断超过 5 秒), Ctrl+C 同时关窗. `--no-open` 只打印地址不开窗口, 页面全关掉也不退出.

界面: 左栏 (可收起, 拖右边调宽, 宽度存本地) 在话题树与服务与动作树间切换; 话题树按命名空间折叠, 已订阅的显示频率, 解不了的类型变灰, transient_local 标 "静态". 右侧面板区 (图像, 消息树, 状态, 3D 与地图等面板, 可拖动成并排或标签页, 可关掉, "添加视图" 可加别的面板) 与其下的曲线区. 界面上不铺说明文字, 操作说明与快捷键在顶栏右端的 "?" 里. 面板要看哪些话题才订阅哪些:

- 点话题树里的话题 (或 Ctrl+K 按名与类型搜索话题, 服务与动作, 空格分开多个词, 回车) 即加进面板, 再点移出. 图像话题进图像面板, 多路并排; 3D 能画的进 3D 或地图 (见下), 其余进消息树面板, 能解的另在曲线区列出数值字段 (不含 `header`), 点字段画最近 10 秒的曲线, 点组名 (如 `position`) 整组加或去. 曲线横轴为收到的时刻: 查看器只有实时接收, 没有按消息时间戳回放的模式. 消息树里的小数按 10 位有效数字显示. 加了哪些, 面板的拖动排布与曲线所选字段都存在浏览器本地 (固定端口 7450 同源才保留), 下次打开仍在; 首次打开自动挑一路彩色, 一路深度 (给了 `--layout` 就不挑). 关掉了图像或消息树面板后再点话题, 面板在右侧重新打开; "恢复默认布局" 只复位排布, 不清已加的话题 (自己用 "添加视图" 加的面板除外)
- 图像: `CompressedImage` 的 JPEG / PNG 彩色, `16UC1; zstd` 与 `16UC1; compressedDepth` 深度 (伪彩色, 悬停显示该点毫米值); 原始 `Image` 的 `rgb8` `bgr8` `rgba8` `bgra8` `mono8` 彩色与 `16UC1` `mono16` `32FC1` 深度. 不支持的格式 (如 zstd_image_transport 的 `zstd`) 与空数据整路变灰, 面板上写明原因
- 无定义的类型变灰, 消息树里只显示名称, 类型与原因
- 3D 与地图是两个视图, 各选各的话题, 默认叠成右侧一栏的标签页 (3D 在前). 两边都选的话题只订阅一份, 藏在后面的标签页不订阅. 话题行尾每个视图一个按钮: 实心的正在画它 (淡色为选了但在后面的标签页里), 点一下只增删那个视图, 虚线框的点了会重新打开该视图; 点话题行 (或 Ctrl+K 后回车) 等于点亮边的那个按钮. 亮边的优先是正看得见的视图, 几个都看得见时栅格, 路径, 多边形与位姿归地图, 其余归 3D
- 地图: 从上往下看的正交视角, 没有透视偏移, 不能倾斜. 拖动平移, 滚轮以光标为中心缩放, "转正" 的滑块 (正负 45 度, 选中后可用方向键微调) 或数字框绕竖直轴转画面 (双击滑块回 0; 只转显示, 不改数据, 角度存本地), 左上角的 "自动转正" 按第一张画出的地图里的墙估出角度, 让墙与屏幕边对齐 (没有地图时没有这个按钮); 右上角显示光标处的坐标 (地图栅格的坐标系, 没有地图时为基座标系). 没选过时默认画全部栅格, 路径, 多边形与位姿 (按类型, 不看话题名; Marker, TF 坐标轴与点云要自己加), TF 照常在后台订阅作换算. 谁盖住谁按种类定, 不看真实高度: 从下到上为栅格, 点云, 图形, 坐标轴, 点云之间仍是高的盖住低的. 换话题时重新取景, 自己动过画面后不再自动取景 (换基座标系除外). 默认优先用 `map` 作基座标系. 地图不参与 "同步视角"
- 3D 与地图里选了但还没收到消息的话题只在视图上方合成一句 "N个话题还没有消息", 悬停看是哪些. 多半不是出错: 没有发布者, 或只在某些时候才发 (如导航时才有的路径, 有速度指令时才发的停车区)
- 3D 没选过时默认全部 TF 话题. 视图为 rosz-ui 的 3D 场景 (与 ADP 回放同一套): `TFMessage` (`/tf` `/tf_static` 等), `PointCloud2` 与 `LaserScan` 话题, 坐标系画成坐标轴, 名字与指向父坐标系的连线; `LaserScan` 按 `angle_min` `angle_increment` 换算成扫描坐标系 z=0 的点 (丢掉超出 `range_min` 到 `range_max` 与非有限值的), 之后与点云一样画; 点云按其 frame 经 TF 树换算后画成固定像素的方块, 叠画最近 1.5 s 的帧 (各帧按收到时的 TF 换算, 类似 RViz 的 Decay Time), 有 `rgb` 字段时用其颜色, 没有的按在基座标系的高度用 turbo 色表上色 (范围取所叠点高度的 2% 到 98% 分位); 超过 20 万点等间隔抽取. 一切换算到 "基座标系" (默认最大那棵 TF 树的根, 可选); TF 取各边最新的一条, 不按点云时间戳插值. 3D 或地图视图看得见时就订阅全部 TF 话题 (换算要用). 视角只在打开或换了话题, 基座标系时取景一次, 数据更新不复位 ("重新取景" 可手动再取). 浏览器拿不到 WebGL 时只在视图内提示. 不显示机器人模型
- 3D 与地图还画下列话题, 也都按各自的 frame 换算, 用最新的 TF (不看 `frame_locked`):
  - `OccupancyGrid`: 话题名含 `costmap` 的用代价地图配色 (空闲透明, 代价渐变, 内切与致命障碍各一色, 半透明叠在地图上; 照 RViz 的排法但饱和度低; 名字还含 `local` 的偏橙, 其余偏蓝紫, 叠在一起分得清), 其余用地图配色. 选了它就一并订 `<话题>_updates` (`map_msgs/OccupancyGridUpdate`) 并合并, 不必另选; 两路相互乱序时按消息时间戳定先后. 边长超过 8192 格的不画
  - `Path`, `PolygonStamped` (折线), `PoseStamped` (箭头), `PoseWithCovarianceStamped` (箭头加 xy 平面的 95% 置信椭圆, xy 协方差全 0 不画椭圆). 话题行尾的 "消息树" 另把它加进消息树与曲线
  - `MarkerArray` 的 SPHERE, LINE_STRIP, ARROW: 按 ns 与 id 累积, 支持 DELETE, DELETEALL 与 lifetime (按接收时刻算, 有新消息到才会走到期); 其余类型不画并标出个数
- transient_local 话题 (如 `/tf_static`) 订阅时先取各发布端缓存的历史 (rmw_zenoh 的 AdvancedPublisher 缓存, 深度为发布端 QoS 的 history depth), 所以晚于发布打开查看器也看得到; 同一话题的发布端 durability 不一时, 有一个 transient_local 即按 transient_local 订阅. 从未发布过的 transient_local 话题 (如没有过目标的 action `_action/status`) 自然取不到

### 在页面上操作

顶上一行是工具 (目标, 初始位姿, 编辑地图), 默认都不选, 此时在地图上点拖只是平移. 发布, 调服务与发 goal 都先显示要发的内容 (缺的字段已补零值), 再确认才发 (实心按钮, 或 Enter; Esc 放弃). 换工具, 改内容或断线时, 没确认的作废; 一次确认只发一次, 失败不重试. 调服务与动作, 编辑地图与记录在面板区右侧的浮层抽屉里, 不挤动布局, 右上角或 Esc 关掉 (只是收起, 记录从顶栏的记录按钮再打开); 新的结果另在右下角提示几秒. 刷新页面后工具, 改过的话题名与记录都复位.

- 点选 (目标, 初始位姿): 在看得见的地图视图上按下定位置, 往要朝的方向拖动, 松开后在地图底部浮着的卡片里确认 (话题名也在卡片里改). 地图切到后面的标签页时卡片随之不见, 不能对着看不见的目标确认. 工具选中时地图只留这个视图里本来选着的地图类图层 (栅格, 路径, 多边形与位姿, 一个也没选时才是全部地图类话题. 不用全部: Nav2 代价地图的各层也发栅格, 有的坐标系不对, 如局部代价地图的静态层按 odom 系发整张图, 画出来是一张错位的图), 左键不平移, 可用中键或右键平移, 滚轮缩放. Esc, 再点一次工具或发完即退出, 图层恢复原样
  - 默认发到 `/goal_pose` (`PoseStamped`) 与 `/initialpose` (`PoseWithCovarianceStamped`, 协方差同 RViz 默认: x, y 为 0.25, yaw 为 0.0685), 话题名可改
  - `frame_id` 为地图的坐标系 (同右上角的光标坐标), 确认时显示. 有几张不同坐标系的地图时取第一张画出的. 没有地图, 或它换算不到基座标系时不能发, 并说明原因. `header.stamp` 为后端发布时的时间
  - 发布前先查订阅者, 最多等 2 s. 只认类型与定义都一致的, 不算本查看器自己的订阅, 没有就不发
- 服务与动作: 左栏切到 "服务与动作", 按命名空间列出在线的 (每 3 s 刷新, 不含 action 的内部服务; 各节点自带的参数服务默认藏起, 底部开关显示), 点一项在右侧抽屉里给出各字段都是零值的 JSON 来改
  - 服务显示应答或错误. 超时默认 60 s, 最长 600 s. 超时或 server 中途下线时结果未知, 请求可能已执行
  - 动作显示接受与否, 最新的反馈 (最多每秒约 10 次, 中间的不显示), 终态与结果. 没停下的 goal 常驻在顶上一行, 随时可以取消, 不必确认. server 接受取消不等于 goal 已停下, 没有到终态就仍可能在执行
- 页面断开 (关掉, 刷新) 时, 后端取消这个页面发的, 还没停下的 goal, 别的页面发的不受影响. 已发出的服务请求照常执行. 点选发的目标只是一条消息, 断开后不会取消, Nav2 照常走. 网络直接断开或电脑休眠时没有关闭帧, 最长要过 30 到 40 s 才发现断开, 期间 goal 照常执行
- `rosz view` 退出 (关窗, Ctrl+C, SIGTERM 或 SIGHUP) 时也先取消, 最多等 5 s, 确认不了就在 stderr 写明 "取消没有确认, goal 可能仍在执行". 被 SIGKILL 杀死, 崩溃, 或后端与 router 断开时不会取消

### 编辑地图

选 "编辑地图" 后, 在地图视图里改一张 `OccupancyGrid`, 期间这个视图只显示它 (换别的栅格在右侧抽屉里选; 默认选地图视图里显示着的, 代价地图排在后面). 编辑只在本页面上显示, 保存时才发给保存服务. 再点一次工具退出, 编辑记录仍在, 刷新页面就没了.

- 矩形 (R): 按住左键拖出屏幕上的正矩形, 地图转过时落到地图上是斜的四边形. 多边形 (P): 逐个点顶点, 双击, 点回起点或按 Enter 闭合. 两种都先框选再选操作, 把选中的格设成三种状态之一: 占用 (W), 空闲 (F, 未知也改成空闲), 未知 (U). 格中心在框里的才算选中
- 画笔 (A): 按住左键涂, 同样三种操作, 半径用滑块或 `[` `]` 调 (1 到 30 格)
- 框选的一次操作或画笔的一笔算一条记录, 写明改了多少格. 显示的是原图依次叠加各条的结果, 每条可以单独隐藏或删除, 隐藏的不保存. Ctrl+Z 删最后一条. 按住 "按住看原图" 或 B 键看原图
- 编辑时中键或右键拖动平移, 滚轮缩放. Esc 依次取消没闭合的多边形, 取消框选, 退出编辑. 打字时这些快捷键不管用
- 位置换算到格子里, 与转正, 平移缩放和基座标系无关, 中途再动也不变
- 记录只对同一张地图 (坐标系, 分辨率, 宽高和原点都相同) 有效. 换成别的地图后, 原来的记录标为别的地图的, 不显示也不保存, 换回来又有效

保存: 填保存服务的名字, 点 "保存, 去确认", 看过改动概要再确认. 类型从在线服务里查, 名字和类型都不限, 请求要有下面四个字段 (别的字段填零值), 应答要有 `success` 和 `message`:

```
nav_msgs/MapMetaData info   # 正在编辑的地图的分辨率, 宽高和原点, map_load_time 为 0
uint32[] cells              # 改了的格的下标, 按行存, 同 OccupancyGrid 的 data
int8[] before               # 这些格改之前的值
int8[] after                # 改之后的值: 0 空闲, 100 占据, -1 未知
---
bool success
string message
```

- 只发改了的格. 服务应核对 `info` 是同一张图, 各格现在的值与 `before` 一致, 不一致就拒绝, 免得两个人同时编辑时盖掉对方的. 存在哪里, 怎么生效由服务决定
- 应答的 `success` 为 true 才算保存了, 删掉这次保存的记录. 没保存, 超时 (30 s) 或断线时记录都留着. 超时或断线时结果未知, 可能已经存了
- 一次最多发 12 MiB (约 80 万格), 超出时先隐藏一部分记录, 分几次保存
- 自定义类型要用 `--msg-dir` 给出定义. 服务名的默认值写在 `--layout` 文件的顶层 `"mapEditing": {"service": "/save_map"}`, 每次打开都用 (不像布局只在首次打开时用)

### 常驻与局域网访问

```bash
rosz view --no-open --listen 192.168.1.10 --port 7450 --layout layout.json   # 别的电脑打开 http://192.168.1.10:7450
```

- `--listen` 给监听的 IP (`0.0.0.0` 为全部网卡). 服务没有登录, 连得上这个地址的人都能看 router 上的全部话题, 也能发布, 调服务 (含保存地图) 与发 goal (可能让机器人动). 传输是明文 HTTP, 不要对公网开放. 常驻时把 `--port` 写明, 免得端口被占用后换成随机的
- 用 IP 或 `localhost` 打开, 用域名 (含 `.local`) 打开会被拒绝. 来自其他网页的 WebSocket 连接也拒绝. 两条检查 (见 `apps/view/src/access.rs`) 防的是别的网站借用户的浏览器连进来, 不是访问控制, 默认只听本机时也生效
- 没人打开页面时只发现话题, 不订阅. 关掉页面即退订; 电脑断网或休眠时没有回应, 一分钟内也会断开并退订, 回来后刷新页面
- `--layout` 给首次打开的默认布局, 也是 "恢复默认布局" 恢复成的排布. 首次打开指这个浏览器在这个地址上既没存过布局, 也没选过 (v0.5.0 及以前的) 3D 话题; 用过即存在浏览器里, 以后改文件不影响它. 文件在启动时读一次, 不是 JSON 就报错退出, 内容有误则在页面顶上提示并且不用

```json
{
  "panels": {
    "version": 1,
    "views": {
      "map": {
        "type": "scene3d", "title": "地图", "projection": "top", "frame": "map", "frameFallback": true,
        "layers": [{ "kind": "drawable", "name": "/map" }, { "kind": "drawable", "name": "/plan" }]
      },
      "scene3d": {
        "type": "scene3d", "title": "3D", "frame": "map", "frameFallback": true,
        "layers": [{ "kind": "transform" }, { "kind": "drawable", "name": "/points" }]
      },
      "message": { "type": "message", "title": "消息树", "layers": [{ "kind": "message", "name": "/odom" }] }
    },
    "layout": {
      "type": "split", "direction": "row",
      "children": [{ "type": "tabs", "views": ["map"], "size": 60 }, { "type": "tabs", "views": ["scene3d", "message"], "size": 40 }]
    }
  }
}
```

`panels` 为面板区的布局描述 (schema 见 `packages/rosz-ui/src/views/catalog.ts`), 点话题树会把话题加进 id 为 `image` (图像) 与 `message` (消息树) 的视图. 3D 与地图视图都是 `scene3d` 类型, `"projection": "top"` 的是地图, id 用 `scene3d` 与 `map` (关掉后由话题行尾的按钮按这两个 id 重新打开; 没给的用内置默认). `"type": "status"` 的状态视图与消息树取同样的话题 (`{"kind": "message", "name": "/话题"}`), `diagnostic_msgs/DiagnosticStatus` 与 `DiagnosticArray` 的每条状态写成一行: 等级 (正常, 警告, 错误, 过时, 按 `level` 着色), 名字, `message`, 以及距页面最新收到的数据过了几秒 (每秒刷新, 发布方停了能看出来); 点一行展开 `hardware_id` 与全部 `values` 键值, 话题右上的 "原始" 切回整条消息树; 其他类型仍显示为消息树. 图层用 `{"kind": "drawable", "name": "/话题"}` 按名选, `{"kind": "transform"}` 为全部 TF, `{"kind": "map"}` 为全部地图相关的; 都不给 `name` 的 `drawable` 为一切能画的. `frame` 配 `"frameFallback": true` 时为优先的基座标系, 它出现前自动选, 不配则只用它. `rotation` 为转正角度. 布局树没引用的视图先不打开.


早期格式 (没发版过) 的顶层 `scene3d` 仍可用: `{"topics": ["/map", "/tf"], "frame": "map", "share": 0.8}`, `topics` 必填, `share` 为那一栏的宽度比例 (默认 0.4). 它换成右侧一栏的 3D 视图, `panels` 里没有 id 为 `map` 的视图时后面另叠默认的地图 (id `scene3d` 已被占用时 3D 另取一个). 两处都没有 3D 或地图视图的文件, 也照旧在右侧加一栏 (不要的给 `"scene3d": {"topics": []}`). 旧浏览器里存的排布与选过的 3D 话题, 打开时同样换成右侧一栏; 旧的存储键不删.

后端与前端之间为 `foxglove.websocket.v1` 的子集 (见 `apps/view/src/protocol.rs`): 后端只转原始 CDR 不解码, 数据帧带后端 PC 时钟的接收时间, 前端以它为接收时刻; 解码与渲染在前端 (共享 UI 包 rosz-ui + rosz-wasm).

背压 (前端处理不过来时, 见 `apps/view/src/outbox.rs`): 每个订阅一个发送队列. `CompressedImage` `Image` `PointCloud2` `LaserScan` `CompressedVideo` 每路只留最新一条, 连接待发字节低于 4 MB 才入队 (降帧, 不通知); `OccupancyGrid` 也排在低优先级并只留最新一条 (不通知), 但空队列时无条件入队, 保证只发一次的 `transient_local` 地图必达; 其余话题各留约 1 秒, 满了丢最旧的并发 "已丢 N 条" (`status` 帧附 `subscriptionId` 与 `dropped`), 前端记一次不连续并在顶上提示累计条数. 先发小消息再发大消息, 图像和代价地图不挡在小消息前面. `MarkerArray` 到前端后再排队限速解码 (`apps/view/web/src/paced.ts`), 至多占主线程约一半, 每路积压超过 0.3 秒丢最旧的, 计入同一提示.

## transient_local 的历史

`subscribe`, `collect`, 缓存与 TF 按 transient_local 订阅时:

- 先给各发布端的历史, 再接实时消息. 同一发布端的按序, 不重复; 不同发布端之间不排序
- 每个发布端至多取订阅的深度: `subscribe` 为代表发布端的 history depth, `collect` 与 `/tf_static` 为 1000, 缓存为缓存深度. 补取时 (见下) 若发布端留的历史比这多, 可能再多给至多 `深度 - 1` 条 (从代码推断, 没有实测)
- 发布端正在发时订阅也不缺: zenoh-ext 这时会漏掉较早的, 所以收到某个发布端的第一条时, 如果它前面还发过, rosz 就再向它取一次更早的, 取到后一起按序交付. 其间扣住这个发布端的消息 (别的发布端不受影响), 通常是一次往返, 最多 5 s. volatile 话题, 深度为 1 的订阅 (如 action client 的 status) 与只取一条的 `latest` 都不扣也不补. 补取的历史没有自己的接收时刻, 取后面第一条的
- 补不回来的 (除 best_effort 外都是从代码推断, 没有专门实测): 补取的查询到达时已被挤出发布端历史的 (历史越浅, 发得越快越容易); 这时发布端已下线, 或 5 s 内没取全 (告警一次, 已取到的照常交付); 没有 zenoh 序号的不补取 (如 rmw_zenoh 的 best_effort 发布端, 不是 zenoh-ext 的发布端); 建订阅的几毫秒里到达的超过订阅深度时, 最旧的会丢, 某个发布端的全丢了又不再发就补不回来
- `subscribe` 没取走的满 256 条后丢新到的, 补取的历史不算在内

## 采集 (MCAP)

按话题清单把收到的消息原样写成 MCAP (ros2 profile), Rust, Python, CLI 三种用法:

```bash
rosz collect /joint_states /tf /tf_static --out ep.mcap --seconds 10 --compression zstd   # 不给 --seconds 则到 Ctrl-C / SIGTERM
```

```python
collector = rz.collect("ep.mcap", ["/joint_states", "/head/color/compressed"], compression=None, chunk_size=768 * 1024)
collector.stats()        # 运行中随时读
summary = collector.stop()   # 写完队列并封口, 返回最终统计; 也可 with rz.collect(...) as c:
```

```rust
let collector = session.collect("ep.mcap", &["/joint_states"], rosz_access::CollectOptions::default()).await?;
let stats = collector.stop().await?;
```

- 发现驱动订阅: 清单里开录时还没有发布端的话题 (含发布进程中途重启) 一上线即订上; transient_local 话题先取发布端缓存的历史 (至多 1000 条); 已按 volatile 订上的话题后来出现 transient_local 发布端时改用 transient_local 重订补取其历史, 按 (发布端 gid, 序号) 去重. 重订前已录了某个发布端后面的消息时, 它更早的历史写在后面 (从代码推断, 没有实测到). 收不到的话题不报错, 只是不在统计里
- 已到达的不丢: zenoh 回调只入无界队列, 独立写盘线程写 MCAP; `stop` 先撤掉订阅, 等正在补取的历史 (最多 5 s, 没在补取就不等), 写完队列再封口. 历史补不回来的情况见 [transient_local 的历史](#transient_local-的历史); 订阅时取的历史到 `stop` 还没到的不会录
- 每话题一个 channel, 消息编码 `cdr`; `log_time` = 本机接收时刻 (补取的历史取同一发布端后面第一条的, 不会排到它后面), `publish_time` = attachment 源时间戳, `sequence` = 发布端序号低 32 位 (无 attachment 时为接收时刻与 0). schema 为 `ros2msg` 文本, 由 rosz 注册表生成, 与 rosbags `generate_msgdef` (erban-caring 原录制器) 逐字一致; 注册表没有的类型 schema 留空照写
- chunk 压缩 `none` (默认) / `zstd` / `lz4`, chunk 大小默认 768 KiB
- 统计 (Python dict, CLI JSON 同结构): `topics` 每话题 `type`, `received`, `written`, `gaps` (按发布端 gid 各自的序号缺口), `publisher_restarts`, `last_receive_time_ns`, `last_header_stamp_ns` (最近一条的 Header.stamp), `latency_ns` (`p50` / `p95` / `max`, 接收减源时间戳, 不含补取的历史, 只算最近 1000 条的滑动窗口, 最近秩分位); 另有 `written`, `queue_depth`, `last_write_time_ns`, `errors`
- 不内置 "就绪" 与 "追到停止时刻": 由调用方看统计自己判 (如等各话题 `received > 0`, 等 `last_header_stamp_ns` 追过停止时刻再 `stop`)

订阅到的 `Message` 带发布端序号 `sequence` (attachment, 每个发布端从 1 起).

## Python

```python
import rosz

rz = rosz.connect()                                  # 或 rosz.connect("tcp/192.168.1.10:7447")
for t in rz.topics():
    print(t.name, t.type, t.decodable, t.reason)

msg = rz.latest("/head/color/compressed", timeout=2.0)   # 超时为 None
rgb = msg.image()                                    # (高, 宽, 3) uint8
depth = rz.latest("/head/depth/zstd").depth()        # (高, 宽) uint16 毫米, 原分辨率
msg.value                                            # 类型对象 (见下), 如 msg.value.header.stamp.sec; 解不了为 None, 原因见 msg.error

frame = rz.aligned(depth="/head/depth/zstd", color="/head/color/compressed").latest()
frame.depth_at(640, 360)                             # 彩色像素 (列, 行) 处深度 (毫米); 未对齐时为 None, 原因见 frame.error

with rz.subscribe(["/joint_states", "/tf"]) as sub:
    for msg in sub:
        print(msg.topic, msg.receive_time_ns, msg.sample_time_ns)
```

### 类型对象

收到的消息, 服务的请求与应答, action 的 goal, feedback 与结果都是类型对象: 按 `.msg` / `.srv` / `.action` 在运行时生成的类的实例. 发布, `call`, feedback, callback 的返回值既收类型对象也收 dict.

```python
PoseStamped = rosz.message_class("geometry_msgs/msg/PoseStamped")   # 服务用 "std_srvs/srv/SetBool_Request" 与 "..._Response", action 用 "..._Goal", "..._Result" 与 "..._Feedback"
pose = PoseStamped(header={"stamp": {"sec": 1, "nanosec": 0}, "frame_id": "base"})   # 没给的字段为零值
pose.pose.position.x = 0.5                   # 赋值即校验; 字段写错抛 AttributeError 并列出合法字段
pose.type_name                               # "geometry_msgs/msg/PoseStamped", 类上也有
pose.to_dict()                               # 嵌套 dict, 数组为 list, 可直接 json.dumps (NaN 与无穷除外); PoseStamped(**pose.to_dict()) == pose
isinstance(pose, PoseStamped); copy.deepcopy(pose); rosz.message_class("sensor_msgs/msg/Image")(data=frame.ravel())
rosz.message_class("diagnostic_msgs/msg/DiagnosticStatus").ERROR     # 常量在类上
```

- 读: 只有属性访问, 没有 `msg["x"]`. 整数 (含 `byte`, `char`) 为 `int`, 浮点为 `float`, 数值数组为一维 numpy (`byte[]`, `char[]`, `uint8[]` 都是 uint8), 字符串与消息的数组为 list. `.msg` 里写的默认值不取, 一律零值. 没有 `.pyi`, 字段见 `help(类)`.
- 校验: 构造与赋值时按与发布相同的规则查, 不合抛 `rosz.EncodeError` (未知字段, 类型, 整数越界, 定长数组长度, 有界序列与字符串等; `path` 为字段路径如 `header.stamp.sec`, 未知字段的报错列出合法字段). `msg.字段` 的字段名写错 (读或赋值) 抛 `AttributeError`. `float32` 字段的值收窄到 float32, 与对方收到的一样. 嵌套字段可给类型对象或 dict, dict 须给全该消息的字段; 类型对象的类型名须与字段相同. 直接改数组或 list 的内容不查, 发布时再查. 收到的消息不再校验.
- 引用还是拷贝: 赋值 (含构造) 时, 本类的对象 (含消息数组的元素) 与 dtype 正好的一维 numpy 数组直接引用, 不拷贝, 之后改原对象也会改到消息; 数组原来只读就仍只读. 其他输入 (list, bytes, 别的 dtype, 多维数组按 C 序展平) 转成新的可写数组, list 总是新建. 收到的消息里的数组可写, 归该消息独占, 不与 rosz 内部共用内存. 发布时编码成一份, 之后改消息不影响已发出的.
- 字段名是 Python 关键字或 `to_dict`, `type_name` 时, 属性名加后缀 `_` (如 `from_`, `type_name_`; rosidl 不许字段名以 `_` 结尾, 不会再撞). 构造时用属性名或原字段名都行, `to_dict()`, 传入的 dict 与 `EncodeError.path` 一律用原字段名.
- 同名同类: `message_class` 在本进程已加载的定义里找 (内置的, 与 `rosz.add_msg_dirs`, 各会话 `msg_dirs` / `add_msg_dirs` 追加的, 同名以后加的为准), 定义不变时总是返回同一个类, 与各会话收到的消息的类相同. 定义指字段, 常量与嵌套类型, 注释与默认值不算. 同名类型被追加的目录换成不同的定义后是另一个类: 之前建的端点与订阅仍给旧类的对象. 新旧类的对象互相赋值, 或发给按另一份定义建的端点时, 按接收方的定义重新校验, 相容才收.
- 可比较 (`==`: 同一个类且逐字段相等, 数组逐元素), 不可哈希, 不支持 pickle. 派生子类的实例不能发布, 也不能赋给消息字段.

不连 router 也能取类, 用来离线构造与校验请求, 自定义类型先登记目录:

```python
rosz.add_msg_dirs(["/opt/erban_interfaces"])   # .msg / .srv / .action, 同名类型以后加的为准; 任一目录失败抛 ValueError, 都不登记
Goal = rosz.message_class("erban_interfaces/action/ExecActionPreset_Goal")
```

它只登记给 `message_class`, 不给会话: 已有的, 之后 `connect()` 的与 `shared()` 的会话都一样, 能用的自定义类型只看自己的 `msg_dirs` 与 `session.add_msg_dirs()`, 不受进程里别处登记过什么或先后顺序影响. 要收发这些类型, 在会话上也登记同样的目录, 定义相同时类也相同, 离线建好的对象可直接发.

### 发布

发布 (仿 rclpy 命名, 类型从内置与 `connect(msg_dirs=[...])` 追加的 `.msg` 目录运行时解析, 目录按 `<包>/msg/<类型>.msg` 递归查找, 如 erban_interfaces):

```python
rz = rosz.connect(msg_dirs=["/opt/erban_interfaces"])
pub = rz.create_publisher("sensor_msgs/msg/JointState", "/joint_states")      # qos_profile 默认 10: reliable, volatile, keep_last(10)
JointState = rosz.message_class("sensor_msgs/msg/JointState")
pub.publish(JointState(name=["j1"], position=[0.1]))                          # 或 dict, 须给全字段:
pub.publish({"header": {"stamp": {"sec": 0, "nanosec": 0}, "frame_id": "base"},
             "name": ["j1"], "position": np.array([0.1]), "velocity": [], "effort": []})
static = rz.create_publisher("tf2_msgs/msg/TFMessage", "/tf_static",
                             rosz.QoSProfile(depth=1, reliability="reliable", durability="transient_local"))
pub.get_subscription_count(); pub.destroy()                                 # 或 with rz.create_publisher(...) as pub:
```

消息为类型对象或 dict. 类型对象须是该话题的类型; dict 须给全全部字段 (不取默认值), 嵌套消息为 dict 或类型对象, 数组可为 list/tuple, numpy 数组 (多维按 C 序展平) 或 bytes. 整数按字段类型查范围, 浮点字段也收整数. 字段缺失, 多出, 类型不符, 越界, 定长数组长度不符, 有界序列/字符串超界都抛 `rosz.EncodeError` (ValueError 子类, `path` 为字段路径如 `header.stamp.sec`), 什么也不发; 类型未知抛 `LookupError`. `QoSProfile` 的 reliability 取 `reliable`/`best_effort`, durability 取 `volatile`/`transient_local`. 发布端声明 liveliness token, 每条带 attachment (序号, 源时间戳), 与 rclpy 发布端一致.

#### `/rosout` logging handler

```python
import logging
import rosz

handler = rosz.RosoutHandler(rz)   # 默认 topic="/rosout", QoS 为 reliable + transient_local + depth=1000
handler.setFormatter(logging.Formatter("[%(command_id)s] %(message)s"))
logging.getLogger("my_app").addHandler(handler)
```

`RosoutHandler` 是标准 `logging.Handler` 子类, 可直接挂载 `Formatter` / `Filter` (如从 `contextvars` 注入命令 id), 并支持 `with` 上下文管理与 `close()` (幂等撤销发布端). 每条记录发布为 `rcl_interfaces/msg/Log`: `stamp` 取 `record.created`, `level` 映射为 ROS 2 级别常量 (10/20/30/40/50), `name` 为 `record.name`, `msg` 为 `self.format(record)` (含异常 traceback), `file`/`function`/`line` 取记录位置. 同一线程内防重入, 避免 `rosz` 自身告警触发递归.

### 服务

仿 rclpy 命名, 无 executor/spin. 类型从内置与 `msg_dirs` 追加目录的 `<包>/srv/<类型>.srv` 运行时解析 (服务 type hash 由 `.srv` 算出, 同 rosidl). 请求与应答都是类型对象 (见上), 给出时也可用 dict, 校验同发布.

```python
rz = rosz.connect(msg_dirs=["/opt/erban_interfaces"])

def get_preset(request, response):           # response 为零值应答 (数值 0, 字符串空, 嵌套逐字段零值), 改了返回即可
    response.preset_yaml = load(request.name)
    return response                          # 也可返回新建的应答对象, 或给全字段的 dict

srv = rz.create_service("erban_interfaces/srv/GetPreset", "/manip/presets/get", get_preset)   # workers=1
srv.destroy()                                # 或 with rz.create_service(...) as srv: ; 最多等 timeout_sec=5.0 让已收到的请求处理完

cli = rz.create_client("std_srvs/srv/SetBool", "/robot/enable")
cli.wait_for_service(timeout_sec=5.0)        # 只看服务端 liveliness token; None 为一直等 (同 rclpy); 超时为 False
try:
    response = cli.call({"data": True}, timeout_sec=2.0)    # 应答的类型对象, 如 response.success
except rosz.ServiceUnavailable:
    ...                                      # 没有发出, 什么都没发生: 可以放心重试
except rosz.CallError:                       # CallTimeout 或 ServerLost: 已发出, 结果未知, 有副作用的请求不要直接重发
    ...
```

- callback 只在服务自有的线程里跑 (默认 1 个, `workers=N` 时最多 N 个并发), 永不在 zenoh 接收线程; 进程不必 spin, 主线程照常干别的. 请求在线程都忙时排队, 不丢. 跨服务的互斥由应用自己管.
- 每个请求必回应答 (带回请求序号), 不用 `reply_err`: rmw_zenoh 把它当作没有应答, rclpy client 会一直等. 所以 callback 出错时 rosz 不学 rclpy (rclpy 回调抛异常时 executor 退出, 对端永远等不到应答), 而是记日志 (`logging.getLogger("rosz")`, error, 含 traceback) 并回失败应答:
  - 默认为零值应答 (如 Trigger 为 `success=False, message=""`). 应答里怎么表示失败是各项目自己的约定, 用 `create_service(..., on_failure=fn)` 填: `fn(error, response) -> response`, 与 callback 在同样的线程里跑, `response` 为零值应答的类型对象, 返回值同 callback. `error` 为 callback 抛出的异常 (带 traceback), 返回值不合定义时为 `rosz.EncodeError`, 请求解不了时为 `rosz.DecodeError`. `on_failure` 自己出错或返回值不合定义时另记一条日志, 回零值应答.
  - 业务失败 (请求合法但执行没成功) 由 callback 自己填应答返回, 不要抛异常.
- `destroy(timeout_sec=5.0)` (出 `with` 时同此) 先停收新请求, 在时限内等已收到的请求处理完, 再撤销. 到时限就撤销返回: 没开始的请求不再处理, 正在跑的 callback 不会被打断, 但其应答丢弃, rosz 的调用方得到 `ServerLost`. 在自己的 callback 里调时不等.
- `call` 先按服务端 liveliness token 判断服务端在不在, 没有就不发. 失败都是 `rosz.CallError` 的子类:

  | 异常 | 什么时候 | 请求 |
  |---|---|---|
  | `ServiceUnavailable` | 调用时没有服务端 (同名, 类型与 type hash 一致) | 没有发出 |
  | `CallTimeout` | 时限内没有应答 | 已发出, 结果未知 |
  | `ServerLost` | 调用时在的服务端在应答前全部下线 (与 router 断开也算; 留 1 s 等可能后到的应答), 或不应答就结束了请求 | 已发出, 结果未知 |

  连接建立时已取得当时的全部服务端, 所以刚 `connect()` 就调不会误报 `ServiceUnavailable`. 没有 "没有服务端就等一会儿" 的参数: 依赖启动顺序的程序在初始化时调一次 `wait_for_service`. rosz 不重试.
- `call` 的请求不合定义抛 `rosz.EncodeError`, 什么也不发; 应答解不了抛 `rosz.DecodeError` (都是 ValueError 子类). `timeout_sec` 最长 600 s, 为 `None` 时取此值 (同 rmw_zenoh 自带默认配置的 `queries_default_timeout`). 等待中释放 GIL, 可 Ctrl-C. `service_is_ready()` 即时查.
- 连续调用时内存会先涨, 到一定程度后停住: zenoh 1.9 的每次查询都留一个任务, 应答后也不回收, 约 605 s 后才结束. x86_64 上用小请求 (`SetBool`) 每秒调用 100 次, 共 25 分钟, client 进程的 RSS 前 600 s 从约 31 MiB 涨到约 69 MiB, 每次调用约 0.64 KiB, 之后停在 69 到 70 MiB. 停涨的时刻与这个任务的时限一致, 没有逐个数过任务. action client 取结果的查询没有时限, 从源码看, 每个 goal 都留一个这样的任务, 到会话关闭才回收 (没有实测).
- 服务名为相对名时补成 `/名` (根命名空间). 服务端与客户端的 token 都挂在会话的节点下.

### action server

rclpy `ActionClient` 与 `ros2 action list / info / send_goal` 都能用. `ros2 action info` 按节点名查端点: 同一 domain 里有同名的会话时它仍会数错, 用节点名分开即可 (见 "router 地址与节点名"), `list` 与 `send_goal` 不受影响. 类型从内置与 `msg_dirs` 追加目录的 `<包>/action/<类型>.action` 运行时解析, goal, result, feedback 都是类型对象 (见上), 给出时也可用给全字段的 dict.

```python
rz = rosz.connect(msg_dirs=["/opt/erban_interfaces"])
ACTION = "erban_interfaces/action/ExecActionPreset"
Result, Feedback = (rosz.message_class(f"{ACTION}_{part}") for part in ("Result", "Feedback"))

def execute(goal, handle):
    if goal.preset_name not in presets:
        return rosz.Aborted(Result(receipt=not_found))      # 要带原因的拒绝: 先接受, 再中止并把原因放进结果
    handle.on_cancel(controller.stop)                       # 取消时打断下面阻塞的 move
    for index, step in enumerate(presets[goal.preset_name]):
        if handle.cancel_requested:
            return rosz.Canceled(Result(receipt=canceled))
        handle.publish_feedback(Feedback(step_index=index, step_name=step.name))
        controller.move(step)
    return Result(step_count=index + 1)                     # 普通返回值即 SUCCEEDED

server = rz.create_action_server(ACTION, "/manip/action/exec_preset", execute)   # 留着引用, 没人引用即撤销
server.destroy()                             # 或 with rz.create_action_server(...) as server: ; 取消在途 goal, 最多等 timeout_sec=5.0
```

- 终态由 handler 的返回定: 普通返回值为 SUCCEEDED, `rosz.Canceled(结果)` / `rosz.Aborted(结果)` 为 CANCELED / ABORTED. 取消只是请求, 到了之后 handler 仍可以普通返回 (SUCCEEDED, 同 rclpy). 没有取消请求就返回 `Canceled` 不合状态机, 记日志并改为 ABORTED, 结果照用.
- handler 抛异常或结果不合定义时为 ABORTED, 记日志 (含 traceback), 结果为 `create_action_server(..., on_failure=fn)` 的 `fn(error, result) -> result` 的返回值, 规则同服务的 `on_failure`, 没给时为零值.
- 同时至多执行 1 个 goal, 不排队不抢占: 忙时 (含在问 `accept`, 正在撤销) 立即拒绝. 空闲时由可选的 `accept(goal) -> bool` 决定, 没给就都接受. 协议的拒绝带不出原因, 要带原因就用上面 "先接受再 `Aborted`" 的写法.
- 取消按协议支持按 id, 全部, 按接受时刻. 返回码同 rcl: 0 (没有选中的也是 0, 列表为空), 按 id 时另有 2 (没有这个 goal) 与 3 (已结束, 或已经在取消). 应答, status 与按时刻取消用的是同一个接受时刻.
- 结果在 goal 结束后保留 `result_timeout_sec` (默认 900, 同 rclpy), 过期后再取是 UNKNOWN 与零值. 结束前可以有多方同时等结果. status 在每次状态变化时发全部 goal (transient_local, 深度 1), 过期本身不发.

handler (与 `on_failure`) 在一个线程里跑, `accept` 与 `on_cancel` 登记的函数在另一个里跑. 应答 SendGoal / CancelGoal / GetResult 与发 status 的控制通路是单独的 Rust 线程, 不拿 GIL 也不等用户代码 (记日志也在别处), handler 在跑, 占着 GIL 或慢慢发 feedback 时都照常应答. 例外是网络拥塞: feedback 与应答走同一连接. 跨 server 的互斥由应用自己管.

`handle` 可以交给别的线程用:

- `handle.cancel_requested`: 已请求取消 (对端取消, 或 `destroy` 在等).
- `handle.publish_feedback(feedback)`: 不合定义抛 `rosz.EncodeError`, 什么也不发. goal 已结束或 server 已撤销时不发也不抛. feedback 与结果分开传, 紧挨着结果发的最后几条, 对端可能先处理结果 (`ros2 action send_goal` 就会因此漏打印).
- `handle.goal_id`: `unique_identifier_msgs/msg/UUID` 的类型对象.
- `handle.on_cancel(fn)`: 登记取消时要调的 `fn()`, 供阻塞在外部调用里的 handler 打断自己. 可以在各阶段换着登记:
  - 只留最后登记的, `on_cancel(None)` 为撤掉. 每次登记至多调一次. 返回时, 之前登记的要么不会再调, 要么已经调完, 所以撤掉之后再释放它用的资源是安全的.
  - 登记时取消已经到了也会调, 调完才返回. 所以登记之后, 开始阻塞之前要查一次 `cancel_requested`. 查完与外部调用真正开始之间仍可能到取消, 外部的停止接口要能让紧接着开始的调用也停下, 否则 handler 还得自己再查.
  - handler 返回后不再开始调. 已经在调的等它返回, goal 才结束, 所以它停不到之后的 goal.
  - 在 `fn` 里再登记抛 `RuntimeError`.

`accept` 与 `fn` 必须快. 它们出错或卡住时:

| | 抛异常 | 卡住 |
|---|---|---|
| `accept` | 按拒绝应答, 记日志 | 5 s 后按拒绝应答并记日志, 之后返回什么都不算. 返回之前新 goal 一律立即拒绝, 取消与取结果照常 |
| `on_cancel` 登记的 `fn` | 记日志, 取消照常 (`cancel_requested` 已为 True) | handler 返回了 goal 也停在 CANCELING, 等结果的一直等, 新 goal 一律拒绝, 取消照常应答. handler 再调 `on_cancel` 也会等 |

`destroy(timeout_sec=5.0)` (出 `with` 时同此) 先拒绝新 goal, 置在途 goal 的 `cancel_requested` 并调 `on_cancel` 登记的函数 (状态转 CANCELING), 在时限内等它结束并把结果发给已在等的各方, 再撤销. goal 结束后不再等还没到的取结果请求: goal 刚被接受就销毁时, client 的这个请求可能还在路上, 这样 client 就得不到结果, rosz 的会得到 `ServerLost` (结果未知). 到时限就撤销返回: 不打断 handler, 其结果丢弃 (记日志), rosz 的调用方据 token 消失得知 server 下线, rclpy 的会一直等. 在自己的 handler, `accept`, `on_failure` 或 `on_cancel` 登记的函数里调时不等, 撤销在后台照样进行.

### 发起方

服务端可以知道请求来自哪个会话, 以及这个会话何时下线, 例如独占资源的一方没了就停下:

```python
def acquire(request, response, caller):      # with_caller=True 时多一个参数, 认不出为 None
    if caller is not None:
        watch = caller.watch()               # 从现在起监视; 已经下线的, is_gone 马上为 True
        threading.Thread(target=lambda: watch.wait() and release(caller.session_id), daemon=True).start()
    return response

srv = rz.create_service("std_srvs/srv/Trigger", "/acquire", acquire, with_caller=True)

def execute(goal, handle):
    caller = handle.caller()                 # action 在 handler 一开始就取, 对方撤销 client 后就认不出了
    ...
```

- `session_id`: 同一会话上的 client (服务与 action) 都相同, 各会话不同, 进程重启后也不同.
- 只认得 rosz 的 client. rclpy, rclcpp 与 `ros2` 命令行的请求一律为 None: 认的方法是由请求里的 gid 查 client 的 token, 而 rmw_zenoh 算 gid 的方法不同.
- gid 由对端自己填, 可以冒充, 不能用来做鉴权.
- 请求可能先于 client 的 token 到, 所以最多等 1 s, 认不出的要等满. 只在服务的 callback 线程里或调 `handle.caller()` 的线程里等, 不影响别的端点与 action 的应答; 没用 `with_caller` 的服务不等.
- 只撤销 client 不算下线, 会话关闭或进程退出才算. 进程被杀时马上就知道; 断网要等 zenoh 的租约到期 (默认 10 s, 没有实测).
- `watch` 判为下线后不再变回, 断开又重连的会话也算下线过. 本端与 router 断开时, 看到的其他会话都算下线. `watch` 没人引用即停止, `wait(timeout_sec=None)` 超时为 False.

### action client

对端可以是 rclpy 的 `ActionServer` 或 rosz 的 server. 类型, goal 的给法同上.

```python
client = rz.create_action_client(ACTION, "/manip/action/exec_preset")
client.wait_for_server(timeout_sec=5.0)      # 同 wait_for_service

# 阻塞到结束. 这次调用拥有这个 goal: 超时或 Ctrl-C 都先取消
status, result = client.call({"preset_name": "home"}, timeout_sec=60, feedback=lambda f: print(f.step_name))
if status != rosz.GoalStatus.SUCCEEDED:      # CANCELED, ABORTED, UNKNOWN 也是正常返回
    ...

# 拿句柄. 等到 server 接受就返回, 之后 goal 与句柄在不在无关
handle = client.send_goal({"preset_name": "pour"}, feedback=on_step, done=lambda h: print(h.status))
handle.status                                # 已知的最新状态
handle.cancel()                              # 请求取消
status, result = handle.result(timeout_sec=10)   # 等到结束, 超时不取消, 可以再调
```

取消是请求. server 接受了 (`cancel()` 返回 True, 状态转 CANCELING) 之后还要自己停下, 停之前 goal 仍在执行, 也可能照常完成. 确认停下只有一个办法: `result()` 返回终态.

失败都是 `rosz.CallError` 的子类:

| 异常 | 什么时候 | goal |
|---|---|---|
| `ServiceUnavailable` | 调用时没有 server | 没有发出. 来自 `cancel()` 时是取消没有发出, goal 可能仍在执行 |
| `GoalRejected` | server 拒绝 (忙, 或不同意; 协议里没有原因) | 没有执行 |
| `CallTimeout` | 时限内没有等到要等的 | 见下, 按抛它的方法不同 |
| `ServerLost` | 发出后 server 下线 (判断方法同服务) | 未知. 可能仍在执行 (如只是网络断开), 没有取消, 也不会再去取消 |

goal 不合定义抛 `rosz.EncodeError`, 什么也不发. 应答解不了抛 `rosz.DecodeError`: 来自 `call` 或 `send_goal` 时处理同超时, 来自 `cancel()` 时取消有没有生效未知.

超时与打断:

- `call` 的 `timeout_sec` 从发出算到结束, `send_goal` 的 (默认 10 s) 只算到应答接受与否. 这个应答无论如何最多等 600 s, 所以 `call` 的 `timeout_sec` 为 `None` 时也只是不限结果. 超时后先取消, 最多再等 5 s 取消的结论, 再抛 `CallTimeout`, 结论写在异常文字里: server 已接受 (可能还没停下), 已结束或已在取消, 被拒绝而没有执行, server 拒绝取消, 或还没得到确认等. 抛出时 goal 都可能还没停下, 要等它停下就用 `send_goal` 自己取消再等结果. 抛出后不再调 `feedback` 与 `done`, 正在跑的除外.
- 还没应答接受与否时也一样处理. 先取消一次, 这时 server 可能还不认识这个 goal, 之后一收到接受应答就再取消. 5 s 内没有结论就在后台继续, 直到 server 接受或拒绝取消, goal 结束, server 下线, 或 600 s 没有应答. 没能取消时由 logger `rosz` 记 warning. server 拒绝取消就不再试.
- Ctrl-C 打断 `call` 与 `send_goal` 时同样先取消, 最多等 5 s 才抛 `KeyboardInterrupt`. 再按一次就不等了. Ctrl-C 只打断主线程的等待. `send_goal` 返回之后, 以及在 `result()` 里时, Ctrl-C 都不取消 goal. 要保证按 Ctrl-C 就取消, 用 `call`, 或自己捕获后 `cancel()`.
- 后台取消只在本进程还在时进行. 进程退出不会取消在途的 goal. 只有守护线程里的 `call` 或 `send_goal` 被退出打断时会试着取消, 但不等, 不保证发得出去; `send_goal` 已经返回的不取消. 上面 5 s 内没有得到确认就退出, 或被强杀时, server 随后仍可能接受并一直执行这个 goal. 进程没了就必须停下的, 要由 server 一侧保证, 例如盯着发起方的会话.

句柄:

- `cancel(timeout_sec=5.0)` 只有 server 接受了这次取消才返回 True, 即返回码 0 且列表里有这个 goal. 返回 False 时 goal 可能仍在执行: 返回码 1, 或 0 加空列表 (rclpy 拒绝取消时就是这样), 是 server 拒绝; 3 是已结束, 或之前的取消已接受而还没停下, 应答分不出是哪种; 2 是 server 没有这个 goal 了. 所以第二次取消通常是 False. 时限内没有应答抛 `CallTimeout`, 已发出的取消随后仍可能生效. 已知 goal 结束时不发, 直接返回 False.
- `status` 不发请求, 只前进不后退. 接受后为 ACCEPTED, 之后由 status 话题, 取消应答与结果推进, 比 server 上的晚. 没等到终态 server 就下线, 则为 UNKNOWN. 先从 status 话题得知了终态的, 下线后仍是那个终态, 但拿不到结果, `result()` 抛 `ServerLost`.
- `result(timeout_sec=None)` 超时抛 `CallTimeout`, goal 不受影响. 可以反复调, 也可以几个线程同时等. 等待没有上限 (与会话的查询超时无关). 终态为 UNKNOWN 且结果为零值, 是说 server 在线但没有这个 goal 了 (结果保留时间太短, 已过期), 怎么结束的未知. `call` 也可能这样返回.
- `goal_id`: 由 client 生成的 UUID.
- 句柄没人持有时 goal 照常执行, 回调照常调. `client.destroy()` (出 `with` 时同此) 也一样, 只是不能再发新的.

server 的身份: goal 归接受它的那个会话上的 server, 只认这个 server 的 token 与应答. 它下线后同名另起的与这个 goal 无关: 仍是 `ServerLost`, `cancel()` 抛 `ServiceUnavailable`. 不要让几个同名 server 同时在线. 协议会把 goal 发给每一个, 只有最先应答的算数, 别的可能也在执行. 下线只看 token, 与 feedback 来不来无关. 下线时若结果已经发出, 仍会收到结果. 与 router 的连接短暂断开又恢复时, 若 goal 还没判为下线就重新去取结果.

回调: `feedback(feedback)` 与 `done(goal_handle)` 在 client 自有的一个线程里逐个调, 各 goal 共用. 抛异常只记日志.

- 早于接受应答到的 feedback 也会回调, 所以可能在 `send_goal` 返回之前就调. 按 goal id 区分, 几个 client 或几个 goal 同时用也不会串.
- 结果不等回调: `call` 与 `result()` 返回时, 已收到的 feedback 可能还没回调完. `done` 一定在这些 feedback 之后, 且只调一次 (server 下线也调), 里面 `goal_handle.result()` 立即返回或抛出. feedback 与结果分开传, 结果之后才到的丢弃.
- 回调比 feedback 慢时, 每个 goal 最多积压 256 条, 再来就丢最旧的.
- 回调里可以调本 client 与句柄的任何方法, 不会死锁, 如在 `feedback` 里 `handle.cancel()`. 但回调没返回时后面的回调都在等, 在里面调 `call` 或 `result()` 就要等它们返回后才继续回调.

### TF

```python
tf = rz.tf()                                 # 首次调用时订阅 /tf 与 /tf_static, 此后一直收; 同一会话共用一份, 配合 rosz.shared() 即一个进程一份
t = tf.lookup("base", "camera", msg.header.stamp, timeout_sec=0.5)   # geometry_msgs/msg/TransformStamped 类型对象, 把 camera 里的坐标换到 base 里
t.header.frame_id, t.child_frame_id          # "base", "camera"; t.header.stamp 为所取的时刻
tf.lookup("base", "camera")                  # 最新

point_in_base = rosz.transform_point(t, point)    # Point 或 PointStamped
pose_in_base = rosz.transform_pose(t, pose)       # Pose 或 PoseStamped
points_in_base = points @ rosz.as_matrix(t)[:3, :3].T + rosz.as_matrix(t)[:3, 3]   # as_matrix 为 4x4 float64; points 为 (N, 3) 数组

try:
    tf.lookup("base", "camera", stamp_ns, timeout_sec=0.5)
except rosz.Extrapolation as error:          # 还有 rosz.FrameNotFound, rosz.NotConnected, 都是 rosz.TransformError 子类
    print(error.frame, error.earliest_ns, error.latest_ns)   # 链上缺变换的那一段的子坐标系, 与这一段现有变换的时刻范围 (含两端)
```

语义与数值逐项对照 jazzy 的 tf2 (0.36.23), 互通测试把同一份变换喂给两边来比:

- 时刻: `time` 为 `None`, `builtin_interfaces/msg/Time` 类型对象或整数 (含 numpy 整数) 纳秒. `None` 为最新, 0 (如没填的 `stamp`) 也是: 取链上各动态段最新时刻里最早的一个, 不是各段各取自己的最新. 链上全是静态变换时 `header.stamp` 为 0. 指定时刻时平移线性插值, 旋转 slerp (取短弧), 不外推; 前后两条的父坐标系不同时不插值, 用前一条. 静态变换任何时刻都有效. 两个坐标系同名时总是单位变换, 不管有没有此坐标系. 浮点, bool 与别的类型抛 `TypeError`, 负数与超出 Time (int32 秒) 的抛 `ValueError`.
- 失败: 没收到过此坐标系或树有环为 `FrameNotFound` (tf2 `LookupException`), 不连通为 `NotConnected` (`ConnectivityException`), 缺该时刻的变换为 `Extrapolation` (`ExtrapolationException`). 坐标系名为空或以 `/` 开头是用法不对, 立即抛 `ValueError` (tf2 为 `InvalidArgumentException`, 属于 `TransformException`, 且会先等到时限).
- 等待: 查不到时最多等 `timeout_sec` 秒, 每收到变换即重查 (tf2_ros 每 20 ms 查一次), 到时限抛当时的那种失败; 为 0 不等. 等待中释放 GIL, 可 Ctrl-C. 刚启动时缓存是空的, 靠等待覆盖.
- 缓存: 动态变换保留 10 s, 按各子坐标系自己最新的时刻算, 不看系统时钟, 收到下一条时才清理, 所以停发后留着的不会过期. 静态变换不过期, 发布端下线后仍有效; 先后上线或重启的发布端的静态变换都收得到, 同一子坐标系以后到的为准. 同一子坐标系先后从 `/tf` 与 `/tf_static` 收到时, 丢掉原来那种.
- 乱序到达的按时刻插到中间; 同一时刻的不同值都留着, 一般用后到的 (查到的恰是范围最早一端时用先到的, 同 tf2). 比已有的最新一条早 10 s 以上的不收.
- 系统时钟往回跳: 不清空缓存 (tf2 只在仿真时间回跳时清). 跳回不足 10 s 时新变换照收, 但 "最新" 仍是跳之前的; 超过 10 s 时新变换都不收, 直到时钟追上. 要立即恢复就另建会话或重启进程.
- 收到的名字去掉开头的一个 `/`. 没归一化的四元数归一化后收下. 四元数全零, 含 NaN, 父子同名或名字为空的不收. 不收的变换每个子坐标系每种原因只告警一次 (Python 为 logger "rosz"; tf2 每条都记).

`transform_point` 与 `transform_pose` 只收类型对象, 返回同类型的新对象, 输入不变. 带 header 的只把 `frame_id` 换成变换的, `stamp` 保留输入的 (tf2 的 `do_transform_*` 连 `stamp` 也换成变换的); 都不核对输入的 `frame_id` 是不是变换的 `child_frame_id` (同 tf2). 四元数不必归一化, 全零的当作不旋转 (同 tf2), 结果是归一化的.

### 缓存订阅

不写回调, 后台收消息进有界缓存, 要用时再取 (类似 ROS 的 `message_filters.Cache`):

```python
cache = rz.cache("/head/color/compressed", depth=10)   # 默认 depth=1; 留着引用, 没人引用即退订
msg = cache.latest()                         # 最新一条 rosz.Message, 还没收到过为 None; 不等
messages = cache.history(5)                  # 最近至多 5 条, 从旧到新; 不等

moved_ns = time.time_ns()                    # 如动作做完的时刻
msg = cache.wait_newer(moved_ns, timeout_sec=2.0)      # header.stamp 严格晚于它的一条, 超时为 None
```

- 取到的与 `latest()` / `subscribe()` 的相同, 是 `rosz.Message`: 内容在 `.value`, 另有 `.receive_time_ns`, `image()`, `depth()` 等. 收到时只存原始字节, 访问 `.value` 等时才解码, 没人取的不解码. 解不了的也照样放进缓存, `.value` 为 None, 原因见 `.error`.
- 每次取都是新的 `Message`, 只共用原始字节 (只读), 各自解码. 所以改一个的 `.value` 不影响别处取到的, 而同一条取两次并访问 `.value` 就解码两次; 同一个 `Message` 的 `.value` 总是同一个对象.
- `wait_newer` 比的是消息的 `header.stamp` (采样时刻), 不是接收时刻:
  - 先取缓存里最早到达的符合项, 没有再等. 不保证逐条不漏: 消息可能在取走之前被挤出缓存, stamp 相同或往回走的也会跳过. 每条都要处理就用 `subscribe`.
  - 时刻取自本机时钟时, 两边的时钟要对齐: 发布端偏快会放过动作前的旧消息, 偏慢会拒掉新的. stamp 为 0 的照常比较.
  - 类型没有 Header (第一个字段不是 `std_msgs/Header`), 或解不了 (没有定义, hash 不符) 而取不到 stamp 时, 抛 `ValueError` 并写明类型. 还没有过发布端时类型未知, 先等, 得知后再按此判断, 到时限仍未知为 None.
  - 几个线程可以同时等. 等待中释放 GIL, 可 Ctrl-C, 进程退出时也会返回 (见下面 "共享会话与进程退出").
- 同一会话同一话题共用一份缓存与一个订阅, 深度取各次的最大值, 放大不丢已有的, 共用期间不缩小. 缓存跟着引用走, 会话不替你留着: 全部 `Cache` 对象都没人引用时在后台退订并丢掉缓存 (按需发布的话题因此停发), 之后再取是空的新缓存, 深度也重新算. 所以不要每次都写 `rz.cache(topic).latest()`. `rosz.shared()` 的会话也一样.
- 类型定义用这份缓存首次建立时会话的. 之后 `add_msg_dirs` 对它没有影响, 再次 `cache()` 取到的也还是这份, 所以先追加目录再建缓存. 要换成新的定义, 得等全部引用都释放后再建.
- 还没有发布端也能建, 上线即订; 已有发布端时, 返回时已订上, 但消息 (含历史) 可能稍后才到. 订阅失败记一次告警并在后台重试. 发布端下线后缓存里的仍可取. 同类型的重启后接着收; 只剩别的类型 (含 hash 不同) 的发布端时换订那种, 缓存里已有的留着, `wait_newer` 按新类型判断有没有 Header.
- QoS 跟着发布端走: 有 transient_local 发布端时取历史, 每个发布端至多 `depth` 条, 之后上线的也补; 原来只有 volatile 的也会改订. 缓存放大时再取一次历史, 补到新的深度. 发布端正在发时也不缺, 补不回来的情况见 [transient_local 的历史](#transient_local-的历史).
- 顺序: 一般按到达顺序. 重订时重复到达的去掉; 晚到的旧消息 (序号比该发布端已收到的小) 放到该发布端较新的那条之前, 没有较新的就丢掉; 缓存满时只能换掉最旧的一条, 且它须是同一发布端更旧的, 否则也丢掉. 所以晚到的不会让 `latest()` 退回该发布端的旧消息. 不同发布端之间不按时间重排, 所以后上线的发布端补来的历史可以成为最新一条 (同 rclpy). 去重和排序靠 rmw_zenoh 的 attachment, 没有 attachment 的消息在重订时可能重复, 也可能乱序.
- `depth` 小于 1 或话题名不合法抛 `ValueError`.

### 共享会话与进程退出

同一进程里的多个使用方用 `rosz.shared()` 共用一个会话, 不必各自 `connect`:

```python
rz = rosz.shared()                           # 首次调用时连接 (router 取 ROSZ_ROUTER, 节点名取 ROSZ_NODE_NAME, 网卡取 ROSZ_PEER_INTERFACE), 之后都是同一个; 连不上抛 ConnectionError, 下次再试
rz.add_msg_dirs(["/opt/erban_interfaces"])   # 追加 .msg / .srv / .action 目录, 对之后新建的端点与订阅生效, 同名类型以后加的为准; connect() 的会话也能用
```

两个环境变量只在建会话时读, 共享会话已有之后再改不起作用, 也不会重建. 共享会话不用关, 进程退出时自动关. 要隔离大流量的另开 `connect()`.

会阻塞的 rosz 调用 (`connect()` 与 `rosz.shared()` 的连接, 建端点, 订阅, 缓存与 TF, 各种等待, 服务与 action 调用) 都在等待中释放 GIL, 可 Ctrl-C (抛 `KeyboardInterrupt`), 进程退出时也会返回. 被打断时调用立即返回, 但建连与声明在后台线程里照样做完, 做完后随即撤销; 所以打断后立刻重连, 旧会话可能还在后台建立, 两者短暂并存. `rosz.shared()` 被打断后下次调用重新连接. Ctrl-C 只打断主线程的等待. 例外是 `destroy()` 与采集的 `stop()`: 撤销与封口要做完, 不打断.

进程退出时 (Python 的 atexit, 在非守护线程都结束之后), rosz 先让还停在阻塞调用里的守护线程返回 (抛 `SystemExit`, 线程静默结束), 再关共享会话, 对 `connect()` 的会话同样管用, 不清理也不会段错误. 这之后 (包括在 import rosz 之前登记的 atexit 函数里) 不能再用 rosz 收发. 退出不等正在跑的服务 callback 与 action handler, 也不调 `on_cancel` 登记的函数, 服务与 action 的调用方得到 `ServerLost`; 要等就先 `destroy()`. 自己发出的 goal 不会因此取消, 见 action client. 非守护线程停在没有时限的 rosz 调用里时, Python 会一直等它, 到不了这一步.

按彩色像素查深度只支持深度已对齐到彩色 (视场相同, 分辨率成同一整数倍, 最近邻换算); 未对齐需内外参投影, 不做. 取消息的预期内失败用返回值, 服务与 action 调用失败抛 `rosz.CallError`, 查不到变换抛 `rosz.TransformError`; 另外只有程序错误 (话题不存在抛 `rosz.TopicNotFound`, 带 `candidates`) 与连接失败 (`ConnectionError`) 抛异常.

## Rust

```rust
let session = rosz_access::connect(Some("tcp/192.168.1.10:7447")).await?;
if let Some(msg) = session.latest("/joint_states", std::time::Duration::from_secs(2)).await? {
    println!("{:?}", msg.value()?.get("position"));
}
```

发布: `session.create_publisher("std_msgs/msg/String", "/chatter", QosProfile::default()).await?`, 再 `publisher.publish(&value)?` (`Value` 值树, 校验不过为 `Error::Encode`).

服务: `session.create_service("std_srvs/srv/SetBool", "/enable", ServiceOptions::default(), |request, response| Ok(response)).await?` (handler 为 `Fn(请求, 零值应答) -> Result<应答, BoxError>`, 跑在服务自有的工作线程; 失败语义同 Python, 由 `ServiceOptions::failure` 的 `on_failure` 定应答, `report` 定上报, 默认 `tracing` 记 warn; `service.close(时限)` 同 Python 的 `destroy`); `session.create_client(类型, 名).await?` 后 `client.wait_for_service(Some(超时)).await` (bool), `client.call(&value, Some(超时)).await?` (失败为 `Error::Call(CallError)`, 三种与 Python 相同, 应答解不了为 `Error::Decode`; `error.is_outcome_unknown()` 为 true 时已发出而结论未知, 为 false 时什么都没发出或确知没有执行). action server: `session.create_action_server("包/action/类型", "/名", ActionServerOptions::default(), |goal, handle| Ok(Outcome::Succeeded(result))).await?` (handler 为 `Fn(目标, ServerGoalHandle) -> Result<Outcome, BoxError>`, 语义同 Python, `accept` / `result_timeout` / `failure` 在选项里; `handle.on_cancel(Some(Box::new(|| Ok(()))))`, 在登记的函数里再登记会 panic; `server.close(时限)` 同 `destroy`; drop 即取消并撤销, 不等). action client: `session.create_action_client("包/action/类型", "/名").await?` 后 `client.call(goal, Some(时限), feedback).await?` 给出 `(GoalStatus, Value)`, `client.send_goal(goal, Some(时限), GoalCallbacks { feedback, done }).await?` 给出 `GoalHandle` (`status()`, `is_settled()` (到了终态或被拒绝, 确知不在执行), `result(Some(时限)).await`, `wait_for_feedback().await` (有结果后等已收到的 feedback 回调完, 最多 2 s), `cancel(时限).await`). 语义同 Python, 区别: 取消应答给出 `CancelOutcome` (四种应答分开); 拒绝为 `CallError::GoalRejected`, 超时为 `CallError::GoalTimeout` (`cancel` 为取消的结论); 中途 drop `call` 或 `send_goal` 的 future (如 `select!`) 即在后台取消, 再 `client.wait_for_cancels(时限).await` 等结论; `handle.abandon()` 主动放弃; `client.start_goal(goal, 回调)?` 不等接受应答就给出句柄, 不会自动取消, 配合 `handle.cancel_until_settled().await` (取消到有结论) 与 `result` 可以在任何时候取消并确认停下; 回调在自有线程里跑; tokio 运行时要一直开着. 指定节点名用 `Session::open_as(节点名, router, domain, Registry::builtin())`, 追加类型目录用 `session.add_msg_dirs(目录)`, 要与自己建的端点用同一份定义时用 `session.snapshot()` (同一连接, 注册表固定), 关闭连接用 `session.close().await`. 在线的服务与 action 及其类型用 `session.services()` 与 `session.actions()`.

缓存订阅: `session.cache("/joint_states", 10).await?` 后 `cache.latest()`, `cache.history(5)`, `cache.wait_newer(stamp_ns, 超时).await?`, 语义同 Python, 消息为 `Arc<Message>`, 参数不合法或类型取不到 stamp 为 `Error::InvalidArgument`. 会话 `close()` 后缓存里的仍可取, 不再收新的.

TF: `session.tf().await?` 后 `tf.lookup("base", "camera", Some(stamp_ns), 超时).await?` (最新用 `None`), 语义同 Python, 返回 `TransformStamped` 结构体 (`transform` 有 `transform_point`, `transform_pose`, `as_matrix`; `to_value` / `from_value` 与值树互转), 查不到为 `Error::Transform(TransformError)`.

`rosz_decode::Registry` 可单独用: `Registry::builtin()` 含全部内置类型, `add_dir` 运行时追加 (`.msg`, `.srv` 与 `.action`; `包/srv/X` 登记为 `X_Request`, `X_Response` 与只用于算 hash 的 `X_Event`, `X`; `包/action/X` 登记为 `X_Goal`, `X_Result`, `X_Feedback`, `X_FeedbackMessage`, `X_SendGoal` 与 `X_GetResult` 两个服务, 以及只用于算 hash 的 `X`), `zero_value(类型)` 为零值, `decode(类型, CDR)` 出保持字段顺序的值树 (`uint8[]` 零拷贝), `encode(类型, &值树)` 反向编码为 CDR (按定义收窄与校验, 宽松输入: 整数 `I64`/`U64`, 浮点 `F64`, 数组 `List` 或数值数组), `coerce(字段类型, &值)` 按编码的规则校验收窄单个值, `rihs01(类型)` 由定义算 type hash, `Constant::parse` 给出常量的值. `json` 开关下 `request::to_message(&registry, 类型, &json)` 把 JSON 按定义转成值树 (各层消息缺的字段填零值, 其余由编码校验), 命令行与查看器的写操作用它, `rosz_access::to_message` 同此.

## 浏览器 (WASM)

见 [bindings/wasm/README.md](bindings/wasm/README.md). 解码, zstd, 16 位 PNG 同一个模块.

## 仓库布局

| 目录 | 内容 |
|---|---|
| `crates/decode` | `rosz-decode`: `.msg` 注册表, XCDR1 解码与编码, RIHS01, MCAP schema 文本, 媒体解码 (JPEG 在 `jpeg` 开关后) |
| `crates/access` | `rosz-access`: rmw_zenoh 话题发现, 订阅, 缓存订阅, 发布, 采集 (MCAP), 服务, action 与 TF |
| `apps/cli` | `rosz` 命令行 |
| `apps/view` | `rosz-view`: 查看器后端 (`rosz view`); `web/` 为前端 (Vite + React + rosz-ui 源码), 构建产物编进二进制 |
| `bindings/python` | PyO3 wheel |
| `bindings/wasm` | wasm-bindgen 模块与 npm 包 |
| `packages/rosz-ui` | 共享可视化 UI 包 `@erban-robotics/rosz-ui` (原 erban-robotics/rosz-ui 仓库, 带历史并入), 见 [其 README](packages/rosz-ui/README.md) |
| `messages` | 内置 `.msg` / `.srv` / `.action` 与解码金样本, 见 [messages/README.md](messages/README.md) |
| `scripts/jazzy` | 一次性 jazzy 容器 (rmw_zenoh_cpp 0.2.13): 生成金样本, 互通测试的发布端, rclpy 订阅端 (`listen.py`), 服务对端 (`service.py`), action 对端 (`action.py`), tf2_ros 对端 (`tf.py`) 与缓存订阅的发布端 (`cache.py`), 触发 SHM 握手不兼容的 router (`shm_router.sh`), 测试用 erban_interfaces 现编 (`erban_interfaces.sh`) |
| `tests/e2e` | 互通测试 (pytest) |

## 开发与测试

```bash
cargo test -p rosz-decode                  # 金样本回归: 逐字段对照 rclpy, 再编码与 rclpy 逐字节对照, 228 个消息, 71 个服务 (各含请求/应答/事件) 与 22 个 action (各含全部派生类型) RIHS01 对照 rosidl
bindings/wasm/build.sh && node --test bindings/wasm/test/decode.test.mjs
npm install && npm run check -w @erban-robotics/rosz-ui    # rosz-ui: tsc + eslint + vitest
node --test apps/view/web/test/*.test.ts                   # 查看器: 旧存储的迁移, 专注模式, 操作的确认与点选的消息, 订阅账本, MarkerArray 限速队列 (Node 24+, 直接跑 TypeScript)
```

前端 (WASM 包, rosz-ui, 查看器前端) 为仓库根的一个 npm workspace, 依赖装在根 `node_modules`, 锁文件为根 `package-lock.json`. WASM 包的 workspace 成员是 `bindings/wasm/pkg` (由 `build.sh` 生成), 所以 `npm install` 前须先 `bindings/wasm/build.sh`. rosz-ui 依赖本地 WASM 包, 查看器前端经 vite alias 与 tsconfig `paths` 直接用 rosz-ui 源码, 改解码或 UI 不用先发版.

互通测试用一次性 jazzy 容器作对端 (不连机器人), 本机在无 ROS 的 venv 里装现编的 wheel 来测. wheel 与发版同样经 zig 编 manylinux2014: 进程退出时的段错误只在 zig 编的 wheel 上出现 (见 `bindings/python/src/exit.rs`), 退出用例 (`-k exits`) 因此每次都在发版式 wheel 上跑. 依赖 docker, cargo, uv. 本地与 CI (`.github/workflows/e2e.yml`, 任意分支推送与 PR 都跑, x86_64 与 aarch64 各一遍) 用同一个入口, 从全新容器开始, 跑完删容器:

```bash
scripts/jazzy/ci.sh
ROSZ_JAZZY_PORT=7460 ROSZ_E2E_DIR=/tmp/rosz-e2e-b scripts/jazzy/ci.sh rosz-jazzy-b -k service   # 并行跑须错开端口, 工作目录与容器名; 容器名后的参数交给 pytest
```

端口默认 7447, 已被占用时报错退出, 不会误连别的 router. `tests/e2e` 下新增的 `test_*.py` 自动收集. 反复改代码时可留着容器, 分步跑:

```bash
scripts/jazzy/setup.sh                     # 起容器 rosz-jazzy (宿主网络, 镜像按摘要钉住, apt 源为 ROS 快照, 钉 rmw_zenoh_cpp 0.2.13, 两种架构的包构建时刻不同, 只钉上游版本)
scripts/jazzy/start.sh                     # 容器内起 rmw_zenohd (7447) 与测试发布端
scripts/jazzy/e2e.sh                       # 现编 wheel 与 CLI 并跑测试, 改完代码重跑这一步即可
docker rm -f rosz-jazzy
```

换内置 `.msg` 后用 `scripts/jazzy/golden.sh` 重新生成金样本. 采集测试的额外发布端 (晚上线, transient_local, 发布进程重启) 为 `scripts/jazzy/publish_collect.py`, 由测试经 `docker exec` 拉起; SHM 告警测试用 `scripts/jazzy/shm_router.sh` 另起断网的容器 `<容器名>-shm` (docker 须允许 `--ulimit memlock=-1`), 测完即删; 服务测试的 rclpy 对端为 `scripts/jazzy/service.py`, 带 Receipt 回执的 erban 服务 (`messages/test/erban_interfaces`, 取自 erban-caring IDL 草案, 作为项目约定经 `on_failure` 填写的例子) 由测试调 `scripts/jazzy/erban_interfaces.sh` 在容器里现编 (几秒, 不进 setup.sh); schema 对照 `tests/e2e/message_schema.json` 用 `tests/e2e/gen_message_schema.py` 从 erban-caring 录制器重新生成 (用法见其开头).

查看器前端须先构建, 产物 (`apps/view/web/dist`) 在编译 `rosz` 时编进二进制; 未构建时页面只提示先构建. 查看器的协议与界面 (纯函数与状态逻辑除外) 不写自动化测试, 靠手动验收 (可用上面的 jazzy 容器发布):

```bash
bindings/wasm/build.sh && npm install && npm run build -w rosz-view-web && cargo build --release -p rosz-cli
target/release/rosz view --router tcp/127.0.0.1:7447
# 3D 面板: 容器里另起 scripts/jazzy/publish_3d.py (static_transform_publisher, 动态 /tf, 两路点云; 用法见其开头), 过一会儿再开查看器
# 导航图层: 容器里另起 scripts/jazzy/publish_nav.py (地图, 只发增量的代价地图, 路径, 足迹, 位姿, 点云, 各种 Marker, 同一位置不同高度的球, 数千个 Marker 的轨迹; 用法见其开头)
# 操作: 容器里起订阅 /goal_pose 与 /initialpose 的节点, 以及服务与动作的 server. 不要连机器人试
# 量帧率要用真实显卡: 无头浏览器默认用 CPU 软渲染 (SwiftShader), 数字不能当真
# 改前端时: 一边 rosz view --no-open 起后端, 一边在 apps/view/web 里 npm run dev (WebSocket 经代理转到 7450)
# 查看器前端直接用 packages/rosz-ui 的源码, 改 rosz-ui 即时生效
```

## 发版

整个仓库统一版本号: `Cargo.toml` 的 `workspace.package.version` 为准, Python 包同此, `bindings/wasm/package.json` 与 `packages/rosz-ui/package.json` 的 `version` 须手动改成同一个 (发版时检查; 打包时也从 `Cargo.toml` 取), 改后 `cargo check` 与 `bindings/wasm/build.sh && npm install` 更新两个锁文件. 合进 main 后手动推 `vX.Y.Z` tag, GitHub 托管 runner (`.github/workflows/release.yml`) 先调 `e2e.yml` 跑互通测试 (不过则不建 Release), 并构建 wheel (两架构), WASM tgz, rosz-ui tgz (`packages/rosz-ui/pack.sh`, 其对 rosz-wasm 的依赖改写为同版本 Release 地址), 查看器前端与 CLI 二进制并挂到 Release. CLI 二进制编进同一任务构建的查看器前端, 构建后检查前端已嵌入, 所以 Release 上的 `rosz` 即带界面的查看器单文件.
