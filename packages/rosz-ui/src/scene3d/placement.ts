// 3D场景的摆放: 场景每次按播放时刻解一次TF树, 交给各图层摆放 (不经React重渲). 图层经`usePlacement`登记
import { createContext, useContext, useEffect } from 'react'
import * as THREE from 'three'
import type { Quaternion, Vector3 } from './spatial-layers'
import type { FrameResolver } from './tf-tree'

/** 图层的摆放: `time`为播放时刻 (秒), `frames`为该时刻换算到基座标系的TF树 */
export type Placer = (time: number, frames: FrameResolver) => void

export const PlacementContext = createContext<{ register: (placer: Placer) => () => void } | null>(null)

/** 场景是否为俯视地图 (正交相机) */
export const TopViewContext = createContext(false)

/** 登记图层的摆放; 登记时若场景已摆过一次, 随即按上次的时刻与TF树摆一次 */
export function usePlacement(placer: Placer) {
  const context = useContext(PlacementContext)
  if (!context) throw new Error('图层须在3D场景内')
  useEffect(() => {
    return context.register(placer)
  }, [context, placer])
}

// 直接设物体的位姿矩阵 (物体须`matrixAutoUpdate={false}`); 换算不了的藏起
export function placeObject(object: THREE.Object3D | null, matrix: THREE.Matrix4 | null) {
  if (!object) return
  object.visible = matrix !== null
  if (!matrix) return
  object.matrix.copy(matrix)
  object.matrixWorldNeedsUpdate = true
}

const UNIT_SCALE = new THREE.Vector3(1, 1, 1)

/** 位姿的矩阵; 四元数没归一的先归一, 全0的 (消息没填) 当不转 */
export function poseMatrix(position: Vector3, orientation: Quaternion, scale = UNIT_SCALE) {
  return new THREE.Matrix4().compose(new THREE.Vector3(...position), new THREE.Quaternion(...orientation).normalize(), scale)
}
