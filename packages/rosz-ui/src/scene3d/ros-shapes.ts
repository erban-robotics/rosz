/**
 * 3D场景能画的ROS消息 (TF与点云之外): 栅格, 以及换算成图形 (`shapes.ts`) 的路径, 多边形, 位姿, MarkerArray.
 * 纯TS, 不依赖three.
 */
import type { ChannelInfo } from '../data-source/types'
import { createMarkerStore } from './markers'
import { frameName, toQuaternion, toVector3, type Xyz } from './ros-spatial'
import type { Shape, ShapesSample } from './shapes'
import type { Quaternion, Vector3 } from './spatial-layers'

export const OCCUPANCY_GRID = 'nav_msgs/msg/OccupancyGrid'
export const OCCUPANCY_GRID_UPDATE = 'map_msgs/msg/OccupancyGridUpdate'
export const MARKER_ARRAY = 'visualization_msgs/msg/MarkerArray'
export const PATH = 'nav_msgs/msg/Path'
export const POLYGON_STAMPED = 'geometry_msgs/msg/PolygonStamped'
export const POSE_STAMPED = 'geometry_msgs/msg/PoseStamped'
export const POSE_WITH_COVARIANCE_STAMPED = 'geometry_msgs/msg/PoseWithCovarianceStamped'

// 位姿箭头的尺寸 (米), 与机器人相称
const POSE_ARROW = { length: 0.5, headLength: 0.16, shaftDiameter: 0.04, headDiameter: 0.12 }
// 协方差椭圆: 95%置信区间, 即二维正态分布下的2.4477倍标准差 (自由度2的卡方分布0.95分位数5.991开方)
const ELLIPSE_SIGMAS = Math.sqrt(5.991)
const ELLIPSE_SEGMENTS = 48
const ELLIPSE_FILL_OPACITY = 0.25
// 椭圆面的厚度 (米): 画成压扁的椭球
const ELLIPSE_THICKNESS = 0.002

const IDENTITY_ROTATION: Quaternion = [0, 0, 0, 1]
const ORIGIN: Vector3 = [0, 0, 0]

type Header = { header: { frame_id: string } }
type Pose = { position: Xyz; orientation: Xyz & { w: number } }

function polyline(frame: string, points: Vector3[]): Shape[] {
  if (points.length < 2) return []
  return [
    { kind: 'line', frame, position: ORIGIN, orientation: IDENTITY_ROTATION, color: null, opacity: 1, points, width: null },
  ]
}

function fromPath(tree: Record<string, unknown>, frame: string) {
  const { poses } = tree as unknown as { poses: { pose: Pose }[] }
  return polyline(frame, poses.map(({ pose }) => toVector3(pose.position)))
}

function fromPolygon(tree: Record<string, unknown>, frame: string) {
  const points = (tree as unknown as { polygon: { points: Xyz[] } }).polygon.points.map(toVector3)
  return polyline(frame, [...points, ...points.slice(0, 1)])
}

function poseArrow(pose: Pose, frame: string): Shape {
  const { position, orientation } = pose
  return {
    kind: 'arrow',
    frame,
    position: toVector3(position),
    orientation: toQuaternion(orientation),
    color: null,
    opacity: 1,
    ...POSE_ARROW,
  }
}

// 协方差 (6x6按行存) 的xy部分在消息坐标系的xy平面上的椭圆: 描边加半透明面; xy协方差全为0 (没给) 的不画
function covarianceEllipse(position: Vector3, covariance: ArrayLike<number>, frame: string): Shape[] {
  const [xx, xy, yy] = [covariance[0], (covariance[1] + covariance[6]) / 2, covariance[7]]
  const mean = (xx + yy) / 2
  const spread = Math.hypot((xx - yy) / 2, xy)
  // 半轴长; 数值误差可能让小的特征值略小于0
  const [major, minor] = [mean + spread, mean - spread].map((value) => Math.sqrt(Math.max(value, 0)) * ELLIPSE_SIGMAS)
  if (!(major > 0)) return []
  const halfYaw = Math.atan2(2 * xy, xx - yy) / 4
  const base = { frame, position, orientation: [0, 0, Math.sin(halfYaw), Math.cos(halfYaw)] as Quaternion, color: null }
  const outline = Array.from({ length: ELLIPSE_SEGMENTS + 1 }, (_, index): Vector3 => {
    const angle = (index / ELLIPSE_SEGMENTS) * 2 * Math.PI
    return [major * Math.cos(angle), minor * Math.sin(angle), 0]
  })
  return [
    { ...base, kind: 'ellipsoid', size: [2 * major, 2 * minor, ELLIPSE_THICKNESS], opacity: ELLIPSE_FILL_OPACITY },
    { ...base, kind: 'line', points: outline, width: null, opacity: 1 },
  ]
}

// 消息小, 除了画还要看数值的ROS类型 (也可当结构化消息通道) -> 换算
const LIGHT_SHAPES: Record<string, (tree: Record<string, unknown>, frame: string) => Shape[]> = {
  [PATH]: fromPath,
  [POLYGON_STAMPED]: fromPolygon,
  [POSE_STAMPED]: (tree, frame) => [poseArrow(tree.pose as Pose, frame)],
  [POSE_WITH_COVARIANCE_STAMPED]: (tree, frame) => {
    const { pose, covariance } = tree.pose as { pose: Pose; covariance: ArrayLike<number> }
    return [...covarianceEllipse(toVector3(pose.position), covariance, frame), poseArrow(pose, frame)]
  },
}

/** 通道画成栅格还是图形: 空间通道的`type`为`grid` `shapes`或对应的ROS类型, 或结构化消息通道的ROS类型能画; 都不是为null */
export function drawingKindOf({ kind, type }: ChannelInfo): 'grid' | 'shapes' | null {
  if (kind !== 'spatial' && kind !== 'message') return null
  if (type && type in LIGHT_SHAPES) return 'shapes'
  if (kind !== 'spatial') return null
  if (type === 'grid' || type === OCCUPANCY_GRID) return 'grid'
  return type === 'shapes' || type === MARKER_ARRAY ? 'shapes' : null
}

/** 一条ROS消息 -> 图形. MarkerArray只看这一条 (不累积, 不计有效期), 实时累积用`createMarkerStore` */
export function fromRosShapes(type: string, tree: Record<string, unknown>): ShapesSample {
  if (type === MARKER_ARRAY) return createMarkerStore().apply(tree, -Infinity)
  const frame = frameName((tree as unknown as Header).header.frame_id)
  return { frame, shapes: LIGHT_SHAPES[type](tree, frame) }
}
