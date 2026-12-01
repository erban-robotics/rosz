import { expect, test } from 'vitest'
import * as THREE from 'three'
import { groundPoint, poseToward, topViewUp } from './ground'
import type { SceneTransformLayer } from './scene-layers'
import { resolveFrames } from './tf-tree'

// 看向基座标系 (10, 20) 的俯视相机, 画面为边长10米的正方形 (放大2倍后的), 逆时针转rotation度
function topCamera(rotation: number) {
  const camera = new THREE.OrthographicCamera(-10, 10, 10, -10, 0, 200)
  camera.position.set(10, 20, 100)
  camera.up.copy(topViewUp(rotation))
  camera.lookAt(10, 20, 0)
  camera.zoom = 2
  camera.updateProjectionMatrix()
  return camera
}

// 绕z轴转90度的四元数
const QUARTER_TURN: [number, number, number, number] = [0, 0, Math.SQRT1_2, Math.SQRT1_2]

function matrixOf(frame: string) {
  const tf: SceneTransformLayer = {
    kind: 'transform',
    channel: '/tf',
    name: '/tf',
    label: '/tf',
    samples: [{ time: 0, transforms: [{ parent: 'world', child: 'map', translation: [1, 2, 3], rotation: QUARTER_TURN }] }],
  }
  return resolveFrames([tf], 'world', 0).matrixOf(frame)!
}

// 按在画面中心, 往画面正上方拖半屏. 期望值为手算
test.each([
  { name: '不转', rotation: 0, frame: 'world', x: 10, y: 20, yaw: 90 },
  { name: '转正90度: 基座标系的x轴朝画面上方', rotation: 90, frame: 'world', x: 10, y: 20, yaw: 0 },
  { name: '转正-30度', rotation: -30, frame: 'world', x: 10, y: 20, yaw: 120 },
  { name: '地图坐标系相对基座标系平移并转90度', rotation: 0, frame: 'map', x: 18, y: -9, yaw: 0 },
  { name: '两种旋转都有', rotation: -30, frame: 'map', x: 18, y: -9, yaw: 30 },
])('点选的位置与朝向都在地图坐标系里: $name', ({ rotation, frame, x, y, yaw }) => {
  const camera = topCamera(rotation)
  const matrix = matrixOf(frame)
  const pose = poseToward(frame, groundPoint(camera, { x: 0, y: 0 }, matrix)!, groundPoint(camera, { x: 0, y: 1 }, matrix)!)
  expect(pose.x).toBeCloseTo(x)
  expect(pose.y).toBeCloseTo(y)
  expect(THREE.MathUtils.radToDeg(pose.yaw)).toBeCloseTo(yaw)
})

test('离画面中心的点按缩放换算; 坐标系的地面竖着时投不上去', () => {
  const point = groundPoint(topCamera(90), { x: 1, y: 0.5 }, matrixOf('world'))!
  // 画面右边为基座标系的-y方向, 上方为+x方向
  expect(point.x).toBeCloseTo(12.5)
  expect(point.y).toBeCloseTo(15)
  expect(groundPoint(topCamera(0), { x: 0, y: 0 }, new THREE.Matrix4().makeRotationX(Math.PI / 2))).toBeNull()
})
