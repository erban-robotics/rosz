import { expect, test } from 'vitest'
import { createMarkerStore } from './markers'

const [SPHERE, CUBE] = [2, 1]
const [ADD, DELETE, DELETE_ALL] = [0, 2, 3]

function marker(ns: string, id: number, x: number, { type = SPHERE, action = ADD, lifetimeSeconds = 0 } = {}) {
  return {
    header: { frame_id: 'map' },
    ns,
    id,
    type,
    action,
    pose: { position: { x, y: 0, z: 0 }, orientation: { x: 0, y: 0, z: 0, w: 1 } },
    scale: { x: 1, y: 1, z: 1 },
    color: { r: 1, g: 0, b: 0, a: 1 },
    lifetime: { sec: lifetimeSeconds, nanosec: 0 },
    points: [],
    colors: [],
  }
}

test('Marker按命名空间与id跨消息累积, 覆盖, 删除; 到期的不再留; 不支持的类型只计数', () => {
  const store = createMarkerStore()
  const xs = (markers: unknown[], time: number) =>
    store.apply({ markers }, time).shapes.map(({ position }) => position[0])

  expect(xs([marker('a', 0, 1), marker('b', 0, 2, { lifetimeSeconds: 5 })], 0)).toEqual([1, 2])
  expect(xs([marker('a', 0, 3), marker('a', 1, 4)], 4)).toEqual([3, 2, 4])
  expect(xs([marker('a', 1, 0, { action: DELETE })], 5)).toEqual([3])
  expect(store.apply({ markers: [marker('a', 0, 0, { type: CUBE })] }, 6)).toMatchObject({ shapes: [], unsupported: { CUBE: 1 } })
  expect(xs([marker('c', 0, 9)], 7)).toEqual([9])
  expect(xs([marker('', 0, 0, { action: DELETE_ALL }), marker('d', 0, 8)], 8)).toEqual([8])
})
