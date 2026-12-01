/**
 * 3D场景的图形: 椭球, 箭头, 折线, 各自带坐标系. 路径, 多边形, 位姿与Marker都换算成这几种画 (见`ros-shapes.ts` `markers.ts`),
 * 同样式的合批渲染. 纯TS, 不依赖three.
 */
import type { Quaternion, Vector3 } from './spatial-layers'

// sRGB, 0到1
export type Rgb = [number, number, number]

type ShapeBase = {
  frame: string
  position: Vector3
  orientation: Quaternion
  // null取图层的颜色
  color: Rgb | null
  opacity: number
  // 到这个时刻 (会话时间轴秒数) 起不画; 不给即一直画
  expires?: number
}
export type Shape = ShapeBase &
  (
    | {
        // `size`为各轴的直径 (米)
        kind: 'ellipsoid'
        size: Vector3
      }
    | {
        // 从`position`起沿自身x轴, 长度含箭头 (米)
        kind: 'arrow'
        length: number
        headLength: number
        shaftDiameter: number
        headDiameter: number
      }
    | {
        kind: 'line'
        points: Vector3[]
        // 线宽 (米); null为固定的屏幕宽度
        width: number | null
        // 逐点颜色, 与`points`同长
        pointColors?: Rgb[]
      }
  )

/**
 * 一帧图形. `frame`为消息自身的坐标系 (没有图形时也据此判断画在哪), 各图形坐标系不一时不给; `unsupported`为画不了而跳过的类型与个数.
 * 不给`time`即取样本在当前时间轴上的时刻
 */
export type ShapesSample = { time?: number; frame?: string; shapes: Shape[]; unsupported?: Record<string, number> }
