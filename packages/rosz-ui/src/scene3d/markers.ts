/**
 * `visualization_msgs/MarkerArray` -> 图形. 支持SPHERE, LINE_STRIP, ARROW, 其余类型只计数. Marker按命名空间与id跨消息累积
 * (同RViz), 所以实时适配器逐条交来, 不能只取最新一条. 不看`frame_locked`: 一律按最新的TF摆放. 纯TS, 不依赖three.
 */
import { frameName, toQuaternion, toVector3, type Xyz } from './ros-spatial'
import type { Rgb, Shape, ShapesSample } from './shapes'
import type { Quaternion, Vector3 } from './spatial-layers'

/** 解MarkerArray时不要的字段 (`Decoder.decode`的`omit`): 贴图与网格的空数组会让数千个Marker的一条消息解几十毫秒 */
export const MARKER_OMITTED_FIELDS = ['texture', 'mesh_file', 'uv_coordinates']

// Marker.type与action的取值
const TYPE_NAMES = [
  'ARROW', 'CUBE', 'SPHERE', 'CYLINDER', 'LINE_STRIP', 'LINE_LIST', 'CUBE_LIST', 'SPHERE_LIST', 'POINTS',
  'TEXT_VIEW_FACING', 'MESH_RESOURCE', 'TRIANGLE_LIST', 'ARROW_STRIP',
]
const ACTION_ADD = 0
const ACTION_DELETE = 2
const ACTION_DELETE_ALL = 3
// 同RViz: 没给箭头长度时占全长的比例; 按位姿画的箭头, 箭头直径为杆的倍数
const ARROW_HEAD_RATIO = 0.23
const ARROW_HEAD_DIAMETER_FACTOR = 2

type ColorRgba = { r: number; g: number; b: number; a: number }
type Marker = {
  header: { frame_id: string }
  ns: string
  id: number
  type: number
  action: number
  pose: { position: Xyz; orientation: Xyz & { w: number } }
  scale: Xyz
  color: ColorRgba
  lifetime: { sec: number; nanosec: number }
  points: Xyz[]
  colors: ColorRgba[]
}

// 把x轴转到`direction`方向的四元数; 反向时绕z轴转半圈, 零向量不转
function rotationFromX([x, y, z]: Vector3): Quaternion {
  const length = Math.hypot(x, y, z)
  if (length === 0) return [0, 0, 0, 1]
  const w = length + x
  if (w < 1e-9 * length) return [0, 0, 1, 0]
  // x轴与direction的叉积为(0, -z, y)
  const norm = Math.hypot(w, z, y)
  return [0, -z / norm, y / norm, w / norm]
}

function rotate([x, y, z, w]: Quaternion, v: Vector3): Vector3 {
  const tx = 2 * (y * v[2] - z * v[1])
  const ty = 2 * (z * v[0] - x * v[2])
  const tz = 2 * (x * v[1] - y * v[0])
  return [v[0] + w * tx + y * tz - z * ty, v[1] + w * ty + z * tx - x * tz, v[2] + w * tz + x * ty - y * tx]
}

function multiply([ax, ay, az, aw]: Quaternion, [bx, by, bz, bw]: Quaternion): Quaternion {
  return [
    aw * bx + ax * bw + ay * bz - az * by,
    aw * by - ax * bz + ay * bw + az * bx,
    aw * bz + ax * by - ay * bx + az * bw,
    aw * bw - ax * bx - ay * by - az * bz,
  ]
}

function toShape(marker: Marker, expires: number | undefined): Shape | null {
  const { scale, color, points } = marker
  const base = {
    frame: frameName(marker.header.frame_id),
    position: toVector3(marker.pose.position),
    orientation: toQuaternion(marker.pose.orientation),
    color: [color.r, color.g, color.b] as Rgb,
    opacity: color.a,
    expires,
  }
  switch (TYPE_NAMES[marker.type]) {
    case 'SPHERE':
      return { ...base, kind: 'ellipsoid', size: toVector3(scale) }
    case 'LINE_STRIP': {
      const pointColors = marker.colors.map(({ r, g, b }): Rgb => [r, g, b])
      return {
        ...base,
        kind: 'line',
        points: points.map(toVector3),
        width: scale.x,
        ...(pointColors.length === points.length && pointColors.length > 0 && { pointColors }),
      }
    }
    case 'ARROW': {
      // 没给起终点: 按位姿沿x轴画
      if (points.length < 2)
        return {
          ...base,
          kind: 'arrow',
          length: scale.x,
          headLength: scale.x * ARROW_HEAD_RATIO,
          shaftDiameter: scale.y,
          headDiameter: scale.y * ARROW_HEAD_DIAMETER_FACTOR,
        }
      const [start, end] = points.map(toVector3)
      const direction: Vector3 = [end[0] - start[0], end[1] - start[1], end[2] - start[2]]
      const length = Math.hypot(...direction)
      const offset = rotate(base.orientation, start)
      return {
        ...base,
        kind: 'arrow',
        position: [base.position[0] + offset[0], base.position[1] + offset[1], base.position[2] + offset[2]],
        orientation: multiply(base.orientation, rotationFromX(direction)),
        length,
        headLength: scale.z > 0 ? Math.min(scale.z, length) : length * ARROW_HEAD_RATIO,
        shaftDiameter: scale.x,
        headDiameter: scale.y,
      }
    }
    default:
      return null
  }
}

/** 一路MarkerArray的累积 (换了话题或重新订阅时另建). 每条交来时给接收时刻 (会话时间轴秒数), 有效期从它算起; 返回当前全部图形 */
export function createMarkerStore() {
  const markers = new Map<string, { shape: Shape | null; type: number; expires?: number }>()
  return {
    apply(tree: Record<string, unknown>, time: number): ShapesSample {
      for (const marker of tree.markers as Marker[]) {
        const key = `${marker.id}/${marker.ns}`
        if (marker.action === ACTION_ADD) {
          // 有效期为0即一直留着
          const lifetimeSeconds = marker.lifetime.sec + marker.lifetime.nanosec / 1e9
          const expires = lifetimeSeconds > 0 ? time + lifetimeSeconds : undefined
          markers.set(key, { shape: toShape(marker, expires), type: marker.type, expires })
        } else if (marker.action === ACTION_DELETE) markers.delete(key)
        else if (marker.action === ACTION_DELETE_ALL) markers.clear()
      }
      const shapes: Shape[] = []
      const unsupported: Record<string, number> = {}
      for (const [key, { shape, type, expires }] of markers) {
        if (expires !== undefined && expires <= time) markers.delete(key)
        else if (shape) shapes.push(shape)
        else {
          const name = TYPE_NAMES[type] ?? String(type)
          unsupported[name] = (unsupported[name] ?? 0) + 1
        }
      }
      return { shapes, unsupported }
    },
  }
}

export type MarkerStore = ReturnType<typeof createMarkerStore>
