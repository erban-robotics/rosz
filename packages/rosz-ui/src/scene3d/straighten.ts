// 自动转正: 让栅格里的墙与屏幕边对齐
import * as THREE from 'three'
import { estimateGridDirection } from './grid-edit'
import type { GridSample } from './grid-merge'
import { poseMatrix } from './placement'
import type { FrameResolver } from './tf-tree'

/**
 * 画面该逆时针转的角度 (度, 在[-45, 45)里). 墙在屏幕上的方向还取决于栅格原点与基座标系的朝向, 都算进去.
 * 没有占据格, 或栅格换算不到基座标系时为null
 */
export function straightRotation(grid: GridSample, frames: FrameResolver): number | null {
  const frame = frames.matrixOf(grid.frame)
  const direction = frame && estimateGridDirection(grid)
  if (!frame || direction === null) return null
  const radians = THREE.MathUtils.degToRad(direction)
  const matrix = poseMatrix(grid.origin.position, grid.origin.orientation).premultiply(frame)
  const wall = new THREE.Vector3(Math.cos(radians), Math.sin(radians), 0).transformDirection(matrix)
  const rotation = -THREE.MathUtils.radToDeg(Math.atan2(wall.y, wall.x))
  // 墙两两垂直: 多转90度一样是正的, 取转得最少的. 数字框按两位小数显示
  return Math.round((THREE.MathUtils.euclideanModulo(rotation + 45, 90) - 45) * 100) / 100
}
