import { expect, test } from 'vitest'
import { clampView, ticksIn, tickStep, zoomView } from './timeline'

test('可见区间短于最短时长时撑开, 越界时整体平移回总长内', () => {
  expect(clampView({ start: 3, end: 3.01 }, 10)).toEqual({ start: 3, end: 3.05 })
  expect(clampView({ start: 8, end: 12 }, 10)).toEqual({ start: 6, end: 10 })
  expect(clampView({ start: -2, end: 1 }, 10)).toEqual({ start: 0, end: 3 })
})

test('总长不足最短时长时可见区间即全程, 没有总长时为空区间', () => {
  expect(clampView({ start: 0, end: 0.01 }, 0.02)).toEqual({ start: 0, end: 0.02 })
  expect(clampView({ start: 1, end: 2 }, 0)).toEqual({ start: 0, end: 0 })
})

test('以锚点为不动点缩放, 缩小超出全程即夹成全程', () => {
  expect(zoomView({ start: 0, end: 10 }, 4, 0.5, 20)).toEqual({ start: 2, end: 7 })
  expect(zoomView({ start: 2, end: 12 }, 7, 4, 20)).toEqual({ start: 0, end: 20 })
})

test('刻度间隔取满足最小像素间距的最小一档, 区间再长也取最大一档', () => {
  // 10秒铺满1000像素: 100像素/秒, 最小80像素 -> 1秒一格
  expect(tickStep(10, 1000, 80)).toBe(1)
  expect(tickStep(1e6, 1000, 80)).toBe(600)
})

test('刻度按整数倍取, 区间两端恰在刻度上时都不丢', () => {
  const ticks = ticksIn({ start: 0.3, end: 0.9 }, 0.1)
  expect(ticks).toHaveLength(7)
  expect(ticks[0]).toBeCloseTo(0.3)
  expect(ticks.at(-1)).toBeCloseTo(0.9)
})
