import { expect, test } from 'vitest'
import { colorByHeight, heightRange, turbo } from './point-cloud-style'

function cloud(heights: number[]) {
  return new Float32Array(heights.flatMap((z) => [0, 0, z]))
}

test('色表范围取所叠各帧高度的分位数, 不被零星离群点撑大', () => {
  const heights = Array.from({ length: 100 }, (_, index) => index / 100)
  const [low, high] = heightRange([cloud([-50, ...heights.slice(0, 50)]), cloud([...heights.slice(50), 80])])!
  expect(low).toBeCloseTo(0.01)
  expect(high).toBeCloseTo(0.98)
  expect(heightRange([])).toBeNull()
})

test('按高度上色: 低处为turbo的蓝端, 高处为红端, 超出范围的取端点色', () => {
  const colors = colorByHeight(cloud([0.2, 0.8, 1, 5]), [0, 1])
  const [low, high, top, above] = [0, 1, 2, 3].map((index) => [...colors.subarray(index * 3, index * 3 + 3)])
  expect(low[2]).toBeGreaterThan(low[0])
  expect(high[0]).toBeGreaterThan(high[2])
  expect(above).toEqual(top)
  expect(turbo(0.5)[1]).toBeGreaterThan(0.9)
})
