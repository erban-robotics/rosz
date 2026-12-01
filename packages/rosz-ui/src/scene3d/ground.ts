// 俯视地图的屏幕坐标与坐标系平面坐标的换算 (光标坐标与点选共用)
import * as THREE from 'three'

// 坐标系的地面与视线接近平行时 (夹角约0.06度以内) 投不上去
const MINIMUM_SLOPE = 1e-3

/** 画面逆时针转`rotation`度时俯视相机的上方: 画面逆时针转, 即相机的上方顺时针转 */
export function topViewUp(rotation: number) {
  const angle = THREE.MathUtils.degToRad(rotation)
  return new THREE.Vector3(Math.sin(angle), Math.cos(angle), 0)
}

/** 指针在画布上的归一化坐标 (两轴都是-1到1, y朝上) */
export function pointerOnCanvas(canvas: HTMLCanvasElement, pointer: { clientX: number; clientY: number }) {
  const rect = canvas.getBoundingClientRect()
  return {
    x: ((pointer.clientX - rect.left) / rect.width) * 2 - 1,
    y: 1 - ((pointer.clientY - rect.top) / rect.height) * 2,
  }
}

/**
 * 画面上的点 (归一化坐标) 沿竖直方向投到一个坐标系的地面 (z=0) 上, 给出它在该坐标系里的坐标; `matrix`为该坐标系在基座标系下的位姿.
 * 投不上去为null
 */
export function groundPoint(camera: THREE.Camera, pointer: { x: number; y: number }, matrix: THREE.Matrix4) {
  // 相机可能刚动过, 还没画
  camera.updateMatrixWorld()
  const inverse = matrix.clone().invert()
  const point = new THREE.Vector3(pointer.x, pointer.y, 0).unproject(camera).setZ(0).applyMatrix4(inverse)
  const down = new THREE.Vector3(0, 0, -1).transformDirection(inverse)
  if (Math.abs(down.z) < MINIMUM_SLOPE) return null
  return point.addScaledVector(down, -point.z / down.z)
}

/** 平面位姿: `frame`坐标系里的x, y (米) 与绕z轴的朝向 (弧度, 从x轴逆时针) */
export type PlanarPose = { frame: string; x: number; y: number; yaw: number }

/** 位置在`position`, 朝向`toward`的平面位姿, 两点都在`frame`里 */
export function poseToward(frame: string, position: THREE.Vector3, toward: THREE.Vector3): PlanarPose {
  return { frame, x: position.x, y: position.y, yaw: Math.atan2(toward.y - position.y, toward.x - position.x) }
}
