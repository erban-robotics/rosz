import { expect, test } from 'vitest'
import * as THREE from 'three'
import { gridAreaCells } from './grid-edit'
import type { GridSample } from './grid-merge'
import { gridPointAt, projectGridPoint, screenRectangle } from './GridEditor'
import { topViewUp } from './ground'
import { poseMatrix } from './placement'
import type { SceneTransformLayer } from './scene-layers'
import { straightRotation } from './straighten'
import { resolveFrames } from './tf-tree'

const yawQuaternion = (degrees: number): [number, number, number, number] => {
  const half = (degrees * Math.PI) / 360
  return [0, 0, Math.sin(half), Math.cos(half)]
}

// 地图坐标系在基座标系odom里平移并转25度, 栅格原点在地图坐标系里又转10度
const tf: SceneTransformLayer = {
  kind: 'transform',
  channel: '/tf',
  name: '/tf',
  label: '/tf',
  samples: [{ time: 0, transforms: [{ parent: 'odom', child: 'map', translation: [3, -2, 0.4], rotation: yawQuaternion(25) }] }],
}
const frames = resolveFrames([tf], 'odom', 0)
const GRID: GridSample = {
  frame: 'map',
  resolution: 0.05,
  width: 60,
  height: 40,
  origin: { position: [-1, 2, 0], orientation: yawQuaternion(10) },
  data: new Int8Array(60 * 40),
}
const matrix = poseMatrix(GRID.origin.position, GRID.origin.orientation).premultiply(frames.matrixOf('map')!)

function topCamera(rotation: number, zoom: number, center: THREE.Vector3) {
  const camera = new THREE.OrthographicCamera(-400, 400, 300, -300, 0, 200)
  camera.position.set(center.x, center.y, 100)
  camera.up.copy(topViewUp(rotation))
  camera.lookAt(center.x, center.y, 0)
  camera.zoom = zoom
  camera.updateProjectionMatrix()
  return camera
}

test.each([
  { rotation: 0, zoom: 200, dx: 0 },
  { rotation: -9.45, zoom: 90, dx: 0.7 },
  { rotation: 120, zoom: 350, dx: -0.2 },
])('屏幕上的框落到原图的格子里: 转正 $rotation 度, 缩放 $zoom', ({ rotation, zoom, dx }) => {
  // 看向第(30, 20)格附近; 地图在屏幕上一共转了 25+10+rotation 度
  const camera = topCamera(rotation, zoom, new THREE.Vector3(30 * 0.05, 20 * 0.05, 0).applyMatrix4(matrix).add(new THREE.Vector3(dx, 0, 0)))
  const target = projectGridPoint(camera, [30.5, 20.5], matrix, GRID.resolution)
  const point = gridPointAt(camera, target, matrix, GRID.resolution)!
  expect(point[0]).toBeCloseTo(30.5)
  expect(point[1]).toBeCloseTo(20.5)

  // 以这格中心为中心, 屏幕上宽9格高3格的框 (画布800x600像素)
  const cellPixels = GRID.resolution * zoom
  const [halfWidth, halfHeight] = [(4.5 * cellPixels) / 400, (1.5 * cellPixels) / 300]
  const corners = screenRectangle(
    { x: target.x - halfWidth, y: target.y - halfHeight },
    { x: target.x + halfWidth, y: target.y + halfHeight },
  ).map((corner) => gridPointAt(camera, corner, matrix, GRID.resolution)!)

  // 另一种算法: 把各格中心按已知的总转角转到屏幕方向, 看在不在框里
  const angle = ((25 + 10 + rotation) * Math.PI) / 180
  const expected = new Set<number>()
  for (let row = 0; row < GRID.height; row += 1)
    for (let column = 0; column < GRID.width; column += 1) {
      const [x, y] = [column - 30, row - 20]
      const right = Math.cos(angle) * x - Math.sin(angle) * y
      const up = Math.sin(angle) * x + Math.cos(angle) * y
      if (Math.abs(right) < 4.5 && Math.abs(up) < 1.5) expected.add(row * GRID.width + column)
    }
  const cells = gridAreaCells(GRID, { kind: 'region', polygon: corners })
  expect([...cells].sort()).toEqual([...expected].sort())
  expect(cells.size).toBeGreaterThan(20)
})

test('自动转正把栅格原点与基座标系的朝向都算进去, 取转得最少的', () => {
  const data = new Int8Array(GRID.data.length)
  for (let column = 0; column < GRID.width; column += 1) data[10 * GRID.width + column] = 100
  for (let row = 0; row < GRID.height; row += 1) data[row * GRID.width + 15] = 100
  // 墙沿格子的行列, 在基座标系里转了35度
  expect(straightRotation({ ...GRID, data }, frames)).toBeCloseTo(-35)
  expect(straightRotation(GRID, frames)).toBeNull()
  expect(straightRotation({ ...GRID, data, frame: 'elsewhere' }, frames)).toBeNull()
})
