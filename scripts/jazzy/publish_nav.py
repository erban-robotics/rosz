"""查看器导航图层手动验收的发布端 (jazzy 容器内, source /env.sh 后运行). 话题, QoS 与发法仿 Nav2 jazzy, 不进互通测试.

用法 (先 scripts/jazzy/setup.sh 并在容器里起 rmw_zenohd, 见 start.sh; 不必起 publish.py):
    docker exec -d rosz-jazzy bash -c 'source /env.sh;
        exec python3 /rosz/scripts/jazzy/publish_nav.py [--markers 3800] [--marker-rate 20] [--room 12 8] > /tmp/publish_nav.log 2>&1'
过一会儿再开 `rosz view`, 把下列话题点进地图或 3D. `--room 49.3 34` 即 986 x 680 格的大地图.

话题 (坐标系 map -> odom -> base_link, base_link 在房间 (默认 12 x 8 m) 里每 20 秒转一圈):
- /map                              OccupancyGrid, transient_local, 只发一次: 一格厚的外墙, 右上角一块未知, 左下角一小块占据
                                    (认方向用), 原点带 10 度旋转
- /global_costmap/costmap           OccupancyGrid, transient_local: 首次与订阅数变化时才发全量
- /global_costmap/costmap_updates   OccupancyGridUpdate 5 Hz: 机器人周围 3 x 3 m, 其中障碍绕机器人转; 走过的地方留下代价渐变.
                                    没人订即不发. 全量之后画面持续变只能来自它
- /local_costmap/costmap            OccupancyGrid 2 Hz 全量, 坐标系 odom, 随机器人滚动
- /plan                             Path 1 Hz: 机器人将走的半圈
- /local_costmap/published_footprint, /polygon_stop    PolygonStamped 10 Hz, 坐标系 odom / base_link
- /goal_pose                        PoseStamped 1 Hz
- /pose                             PoseWithCovarianceStamped 10 Hz: x 方向标准差 0.3 m, y 方向 0.1 m, 相关系数 0.5
- /visualization_cloud              PointCloud2 2 Hz, 坐标系 base_link: 5000 点, 四面高 2.5 m 的墙, 按高度着色
- /view/heights                     MarkerArray 1 Hz: 查俯视有没有透视偏移. 每列的球同一平面位置, 高度为 -1, 0, 1.5, 3 m, 越高越小,
                                    俯视时应为同心圆 (红, 黄, 绿, 蓝由外到内), 另有一条绕着底座画的 LINE_STRIP (宽 0.1 m, 高 2 m)
- /view/markers                     MarkerArray 1 Hz: 静态的红球, 黄色 LINE_STRIP, 逐点变色的 LINE_STRIP, 两种写法的 ARROW,
                                    有效期 0.5 秒的蓝球 (每秒闪一次), 单双秒增删的绿球, 不支持的 CUBE
- /trajectories                     MarkerArray: 仿 MPPI 候选轨迹, 每点一个 SPHERE (--markers 个, --marker-rate Hz, 预先序列化)
- /collision_monitor_state          nav2_msgs/CollisionMonitorState 1 Hz: 在消息树看字段
"""

import argparse
import math

import numpy as np
import rclpy
from builtin_interfaces.msg import Duration
from geometry_msgs.msg import (
    Point, Point32, Polygon, PolygonStamped, Pose, PoseStamped, PoseWithCovarianceStamped, Quaternion, TransformStamped, Vector3,
)
from map_msgs.msg import OccupancyGridUpdate
from nav2_msgs.msg import CollisionMonitorState
from nav_msgs.msg import MapMetaData, OccupancyGrid, Path
from rclpy.event_handler import PublisherEventCallbacks
from rclpy.node import Node
from rclpy.qos import DurabilityPolicy, QoSProfile
from rclpy.serialization import serialize_message
from sensor_msgs.msg import PointCloud2, PointField
from std_msgs.msg import ColorRGBA, Header
from tf2_msgs.msg import TFMessage
from visualization_msgs.msg import Marker, MarkerArray

RESOLUTION = 0.05
ORBIT_RADIUS = 2.5
ORBIT_SECONDS = 20.0
FOOTPRINT = [(0.35, 0.25), (0.35, -0.25), (-0.35, -0.25), (-0.35, 0.25)]
STOP_ZONE = [(0.7, 0.5), (0.7, -0.5), (-0.5, -0.5), (-0.5, 0.5)]
LATCHED = QoSProfile(depth=1, durability=DurabilityPolicy.TRANSIENT_LOCAL)
# 一条候选轨迹的点数 (MPPI 默认 56 步每 3 步取一点)
TRAJECTORY_POINTS = 19
# 预先序列化的轨迹帧数, 循环发
TRAJECTORY_FRAMES = 20
CLOUD_POINTS = 5000
# 高度测试各列的平面位置 (米), 与一列里由低到高各球的高度, 直径 (米) 与颜色
HEIGHT_COLUMNS = [(-5.0, -3.0), (0.0, 0.0), (5.0, -3.0), (5.0, 1.0)]
HEIGHT_SPHERES = [(-1.0, 0.8, (1.0, 0.1, 0.1)), (0.0, 0.6, (1.0, 0.9, 0.0)), (1.5, 0.4, (0.1, 0.9, 0.2)), (3.0, 0.2, (0.2, 0.4, 1.0))]


def yaw_quaternion(yaw):
    return Quaternion(z=math.sin(yaw / 2), w=math.cos(yaw / 2))


def pose_at(x, y, yaw=0.0, z=0.0):
    return Pose(position=Point(x=x, y=y, z=z), orientation=yaw_quaternion(yaw))


def robot_pose(seconds):
    angle = seconds * 2 * math.pi / ORBIT_SECONDS
    return ORBIT_RADIUS * math.cos(angle), ORBIT_RADIUS * math.sin(angle), angle + math.pi / 2


def transform(points, x, y, yaw):
    return [(x + math.cos(yaw) * px - math.sin(yaw) * py, y + math.sin(yaw) * px + math.cos(yaw) * py) for px, py in points]


def polygon(points):
    return Polygon(points=[Point32(x=float(x), y=float(y)) for x, y in points])


def grid(header, cells, origin):
    height, width = cells.shape
    info = MapMetaData(resolution=RESOLUTION, width=width, height=height, origin=origin)
    return OccupancyGrid(header=header, info=info, data=cells.astype(np.int8).ravel().tolist())


def costmap_window(phase):
    """3 x 3 m 的代价: 绕中心转的致命障碍, 外圈内切障碍, 再外按距离衰减."""
    size = int(3.0 / RESOLUTION)
    y, x = (np.mgrid[0:size, 0:size] - size / 2) * RESOLUTION
    distance = np.hypot(x - math.cos(phase), y - math.sin(phase))
    cost = np.clip(98 * (1 - (distance - 0.25) / 0.7), 0, 98)
    cost[distance < 0.25] = 99
    cost[distance < 0.12] = 100
    return cost.astype(np.int8)


def wall_cloud():
    """四面墙的点云: x, y, z 与打包的颜色 (蓝低红高)."""
    random = np.random.default_rng(0)
    along, height = random.uniform(-2.0, 2.0, CLOUD_POINTS), random.uniform(0.0, 2.5, CLOUD_POINTS)
    side = np.arange(CLOUD_POINTS) % 4
    x = np.choose(side, [along, along, 2.0, -2.0])
    y = np.choose(side, [2.0, -2.0, along, along])
    level = (height / 2.5 * 255).astype(np.uint32)
    points = np.empty(CLOUD_POINTS, dtype=[("x", "<f4"), ("y", "<f4"), ("z", "<f4"), ("rgb", "<u4")])
    points["x"], points["y"], points["z"], points["rgb"] = x, y, height, (level << 16) | (255 - level)
    fields = [PointField(name=name, offset=4 * i, datatype=PointField.FLOAT32, count=1) for i, name in enumerate(points.dtype.names)]
    return PointCloud2(height=1, width=CLOUD_POINTS, fields=fields, point_step=points.itemsize,
                       row_step=points.nbytes, is_dense=True, data=points.tobytes())


class Publisher(Node):
    def __init__(self, marker_count, marker_rate, room):
        super().__init__("rosz_view_nav_publisher")
        self.room = room
        self.start = self.get_clock().now()
        self.tf = self.create_publisher(TFMessage, "/tf", 10)
        self.map = self.create_publisher(OccupancyGrid, "/map", LATCHED)
        self.needs_full = True
        self.global_costmap = self.create_publisher(
            OccupancyGrid, "/global_costmap/costmap", LATCHED,
            event_callbacks=PublisherEventCallbacks(matched=self.on_matched))
        self.global_updates = self.create_publisher(OccupancyGridUpdate, "/global_costmap/costmap_updates", LATCHED)
        self.local_costmap = self.create_publisher(OccupancyGrid, "/local_costmap/costmap", LATCHED)
        self.plan = self.create_publisher(Path, "/plan", 1)
        self.footprint = self.create_publisher(PolygonStamped, "/local_costmap/published_footprint", 1)
        self.stop_zone = self.create_publisher(PolygonStamped, "/polygon_stop", 1)
        self.goal = self.create_publisher(PoseStamped, "/goal_pose", 1)
        self.pose = self.create_publisher(PoseWithCovarianceStamped, "/pose", 1)
        self.markers = self.create_publisher(MarkerArray, "/view/markers", 1)
        self.collision = self.create_publisher(CollisionMonitorState, "/collision_monitor_state", 1)
        self.trajectories = self.create_publisher(MarkerArray, "/trajectories", 1)

        self.cloud = self.create_publisher(PointCloud2, "/visualization_cloud", 1)
        self.heights = self.create_publisher(MarkerArray, "/view/heights", 1)
        self.cloud_message = wall_cloud()

        self.costs = np.zeros((int(self.room[1] / RESOLUTION), int(self.room[0] / RESOLUTION)), np.int8)
        self.costs[:40, :40] = -1
        self.publish_map()
        self.marker_tick = 0
        self.trajectory_tick = 0
        self.trajectory_frames = [self.trajectory_frame(i, marker_count) for i in range(TRAJECTORY_FRAMES)]
        self.get_logger().info(f"/trajectories 每条 {marker_count} 个 Marker, {len(self.trajectory_frames[0])} 字节")
        self.create_timer(1 / 30, self.tick_tf)
        self.create_timer(1 / 10, self.tick_fast)
        self.create_timer(1 / 5, self.tick_global)
        self.create_timer(1 / 2, self.tick_local)
        self.create_timer(1, self.tick_slow)
        if marker_count:
            self.create_timer(1 / marker_rate, self.tick_trajectories)

    def on_matched(self, _):
        self.needs_full = True

    def seconds(self):
        return (self.get_clock().now() - self.start).nanoseconds / 1e9

    def header(self, frame):
        return Header(stamp=self.get_clock().now().to_msg(), frame_id=frame)

    def publish_map(self):
        cells = np.zeros((int(self.room[1] / RESOLUTION), int(self.room[0] / RESOLUTION)), np.int8)
        cells[[0, -1], :] = 100
        cells[:, [0, -1]] = 100
        cells[-50:-1, -70:-1] = -1
        cells[10:20, 10:40] = 100
        yaw = math.radians(10)
        (x, y), = transform([(-self.room[0] / 2, -self.room[1] / 2)], 0.0, 0.0, yaw)
        self.map.publish(grid(self.header("map"), cells, pose_at(x, y, yaw)))

    def tick_tf(self):
        x, y, yaw = robot_pose(self.seconds())
        transforms = []
        for parent, child, pose in [("map", "odom", pose_at(0.0, 0.0)), ("odom", "base_link", pose_at(x, y, yaw))]:
            t = TransformStamped(header=self.header(parent), child_frame_id=child)
            t.transform.translation = Vector3(x=pose.position.x, y=pose.position.y)
            t.transform.rotation = pose.orientation
            transforms.append(t)
        self.tf.publish(TFMessage(transforms=transforms))

    def tick_fast(self):
        x, y, yaw = robot_pose(self.seconds())
        self.footprint.publish(PolygonStamped(header=self.header("odom"), polygon=polygon(transform(FOOTPRINT, x, y, yaw))))
        self.stop_zone.publish(PolygonStamped(header=self.header("base_link"), polygon=polygon(STOP_ZONE)))
        pose = PoseWithCovarianceStamped(header=self.header("map"))
        pose.pose.pose = pose_at(x, y, yaw)
        covariance = [0.0] * 36
        covariance[0], covariance[7] = 0.3**2, 0.1**2
        covariance[1] = covariance[6] = 0.5 * 0.3 * 0.1
        pose.pose.covariance = covariance
        self.pose.publish(pose)

    def tick_global(self):
        x, y, _ = robot_pose(self.seconds())
        window = costmap_window(self.seconds() * 2)
        size = window.shape[0]
        column = int((x + self.room[0] / 2) / RESOLUTION) - size // 2
        row = int((y + self.room[1] / 2) / RESOLUTION) - size // 2
        self.costs[row:row + size, column:column + size] = window
        if self.needs_full:
            self.needs_full = False
            self.get_logger().info("发全局代价地图全量")
            self.global_costmap.publish(grid(self.header("map"), self.costs, pose_at(-self.room[0] / 2, -self.room[1] / 2)))
        elif self.global_updates.get_subscription_count() > 0:
            self.global_updates.publish(OccupancyGridUpdate(
                header=self.header("map"), x=column, y=row, width=size, height=size, data=window.ravel().tolist()))

    def tick_local(self):
        self.cloud_message.header = self.header("base_link")
        self.cloud.publish(self.cloud_message)
        x, y, _ = robot_pose(self.seconds())
        origin = [round((v - 1.5) / RESOLUTION) * RESOLUTION for v in (x, y)]
        self.local_costmap.publish(grid(self.header("odom"), costmap_window(-self.seconds()), pose_at(*origin)))

    def publish_heights(self, header):
        markers = []
        for column, (x, y) in enumerate(HEIGHT_COLUMNS):
            for level, (z, size, color) in enumerate(HEIGHT_SPHERES):
                markers.append(Marker(header=header, ns="heights", id=10 * column + level, type=Marker.SPHERE,
                                      pose=pose_at(x, y, z=z), scale=Vector3(x=size, y=size, z=size),
                                      color=ColorRGBA(r=color[0], g=color[1], b=color[2], a=1.0)))
            square = [Point(x=dx, y=dy) for dx, dy in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)]]
            markers.append(Marker(header=header, ns="heights", id=10 * column + 9, type=Marker.LINE_STRIP, points=square,
                                  pose=pose_at(x, y, z=2.0), scale=Vector3(x=0.1), color=ColorRGBA(r=1.0, g=0.5, b=0.0, a=1.0)))
        self.heights.publish(MarkerArray(markers=markers))

    def tick_slow(self):
        seconds = self.seconds()
        header = self.header("map")
        self.publish_heights(header)
        poses = [pose_at(*robot_pose(seconds + ORBIT_SECONDS / 2 * i / 100)) for i in range(101)]
        self.plan.publish(Path(header=header, poses=[PoseStamped(header=header, pose=pose) for pose in poses]))
        self.goal.publish(PoseStamped(header=header, pose=poses[-1]))
        self.collision.publish(CollisionMonitorState(action_type=CollisionMonitorState.SLOWDOWN, polygon_name="PolygonSlow"))

        def marker(index, kind, pose, scale, color, **fields):
            return Marker(header=header, ns="demo", id=index, type=kind, action=Marker.ADD, pose=pose,
                          scale=Vector3(x=scale[0], y=scale[1], z=scale[2]),
                          color=ColorRGBA(r=color[0], g=color[1], b=color[2], a=color[3]), **fields)

        zigzag = [Point(x=0.4 * i, y=0.4 * (i % 2)) for i in range(6)]
        rainbow = [ColorRGBA(r=i / 5, g=1 - i / 5, b=0.2, a=1.0) for i in range(6)]
        thin = (0.05, 0.0, 0.0)
        markers = [
            marker(0, Marker.SPHERE, pose_at(-5.0, 3.0, z=0.3), (0.6, 0.6, 0.6), (1.0, 0.1, 0.1, 1.0)),
            marker(1, Marker.LINE_STRIP, pose_at(-4.0, 2.8), (0.1, 0.0, 0.0), (1.0, 0.9, 0.0, 1.0), points=zigzag),
            marker(2, Marker.LINE_STRIP, pose_at(-1.0, 2.8), thin, (1.0, 1.0, 1.0, 1.0), points=zigzag, colors=rainbow),
            # 按位姿: 朝 +y, 长 1 m; 按起终点: 斜向上
            marker(3, Marker.ARROW, pose_at(2.0, 2.5, math.pi / 2), (1.0, 0.1, 0.1), (0.1, 0.8, 1.0, 1.0)),
            marker(4, Marker.ARROW, pose_at(3.0, 2.5), (0.08, 0.2, 0.3), (1.0, 0.5, 0.0, 0.5),
                   points=[Point(), Point(x=0.8, y=0.5, z=0.8)]),
            marker(5, Marker.SPHERE, pose_at(-5.0, 1.5, z=0.2), (0.4, 0.4, 0.4), (0.2, 0.3, 1.0, 1.0),
                   lifetime=Duration(nanosec=500_000_000)),
            marker(6, Marker.SPHERE, pose_at(-5.0, 0.5, z=0.2), (0.4, 0.4, 0.4), (0.1, 0.9, 0.2, 1.0)),
            marker(7, Marker.CUBE, pose_at(-5.0, -0.5), (0.4, 0.4, 0.4), (1.0, 1.0, 1.0, 1.0)),
        ]
        if self.marker_tick % 2:
            markers[6].action = Marker.DELETE
        self.marker_tick += 1
        self.markers.publish(MarkerArray(markers=markers))

    def trajectory_frame(self, frame, count):
        x, y, yaw = robot_pose(frame / TRAJECTORY_FRAMES * 2)
        markers = []
        for index in range(count):
            trajectory, step = divmod(index, TRAJECTORY_POINTS)
            progress = step / TRAJECTORY_POINTS
            curvature = math.sin(trajectory * 12.9898 + frame) * 1.2
            heading = yaw + curvature * progress
            marker = Marker(ns="Candidate Trajectories", id=index, type=Marker.SPHERE, action=Marker.ADD,
                            pose=pose_at(x + 1.5 * progress * math.cos(heading), y + 1.5 * progress * math.sin(heading), z=0.03),
                            scale=Vector3(x=0.03, y=0.03, z=0.03), color=ColorRGBA(g=progress, b=1 - progress, a=1.0))
            marker.header.frame_id = "map"
            markers.append(marker)
        return serialize_message(MarkerArray(markers=markers))

    def tick_trajectories(self):
        self.trajectories.publish(self.trajectory_frames[self.trajectory_tick % TRAJECTORY_FRAMES])
        self.trajectory_tick += 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--markers", type=int, default=3800, help="/trajectories 每条的 Marker 数, 0 为不发")
    parser.add_argument("--marker-rate", type=float, default=20, help="/trajectories 的频率 (Hz)")
    parser.add_argument("--room", type=float, nargs=2, default=[12.0, 8.0], metavar=("X", "Y"), help="房间大小 (米), 格子 5 厘米")
    args = parser.parse_args()
    rclpy.init()
    rclpy.spin(Publisher(args.markers, args.marker_rate, args.room))


if __name__ == "__main__":
    main()
