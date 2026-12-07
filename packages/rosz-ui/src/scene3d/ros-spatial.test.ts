import { expect, test } from 'vitest'
import { fromLaserScan, LASER_SCAN, rosSpatialKind } from './ros-spatial'

test('LaserScan按角度换算成扫描坐标系z=0的点, 丢掉超出量程与非有限值的', () => {
  const scan = fromLaserScan({
    header: { frame_id: '/rear_laser' },
    angle_min: -Math.PI / 2,
    angle_increment: Math.PI / 2,
    range_min: 0.1,
    range_max: 10,
    ranges: new Float32Array([1, 2, 0.05, NaN, 11, Infinity, 3]),
  })
  expect(rosSpatialKind(LASER_SCAN)).toBe('point_cloud')
  expect(scan.frame).toBe('rear_laser')
  expect(scan.total).toBe(7)
  // 留下第0束 (-90°, 1 m), 第1束 (0°, 2 m), 第6束 (-90° + 6 * 90° = 450°, 即90°, 3 m)
  const points = Array.from(scan.positions, (value) => Math.round(value * 1e6) / 1e6 + 0)
  expect(points).toEqual([0, -1, 0, 2, 0, 0, 0, 3, 0])
})
