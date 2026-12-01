import { expect, test } from 'vitest'
import { createGridMerger, halveGrid } from './grid-merge'

// 2x2栅格, 全空闲
function full(stamp: number, width = 2) {
  return {
    header: { stamp: { sec: stamp, nanosec: 0 }, frame_id: '/map' },
    info: {
      resolution: 0.05,
      width,
      height: 2,
      origin: { position: { x: 1, y: 2, z: 0 }, orientation: { x: 0, y: 0, z: 0, w: 1 } },
    },
    data: new Int8Array(width * 2),
  }
}

function update(stamp: number, x: number, y: number, width: number, height: number, data: number[]) {
  return { header: { stamp: { sec: stamp, nanosec: 0 }, frame_id: 'map' }, x, y, width, height, data: new Int8Array(data) }
}

test('增量写进它声明的那一块, 逐条累积', () => {
  const merger = createGridMerger()
  merger.applyFull(full(1, 3))
  merger.applyUpdate(update(2, 1, 0, 2, 2, [1, 2, 3, 4]))
  expect(merger.applyUpdate(update(3, 0, 1, 2, 1, [-1, 100]))?.data).toEqual(new Int8Array([0, 1, 2, -1, 100, 4]))
})

test('全量与增量走两条话题会乱序: 先到的增量在全量到后补上, 比全量旧的不写', () => {
  const merger = createGridMerger()
  expect(merger.applyUpdate(update(5, 0, 0, 1, 1, [50]))).toBeNull()
  expect(merger.applyUpdate(update(9, 1, 0, 1, 1, [90]))).toBeNull()
  const merged = merger.applyFull(full(7))
  expect(merged.data).toEqual(new Int8Array([0, 90, 0, 0]))
  expect(merger.applyUpdate(update(6, 0, 1, 1, 1, [60]))).toBeNull()
  expect(merged.data).toEqual(new Int8Array([0, 90, 0, 0]))
})

test('越出全量范围或数据不足的增量不写, 换了尺寸的全量到后再补', () => {
  const merger = createGridMerger()
  merger.applyFull(full(1))
  expect(merger.applyUpdate(update(2, 0, 0, 2, 1, [7]))).toBeNull()
  expect(merger.applyUpdate(update(4, 2, 1, 1, 1, [40]))).toBeNull()
  expect(merger.applyFull(full(3, 3)).data).toEqual(new Int8Array([0, 0, 0, 0, 0, 40]))
})

test('逐级缩小时一格厚的墙一直在, 边长为奇数时最后一行一列也不漏; 约定之外的值算未知', () => {
  const [width, height] = [7, 5]
  const data = new Int8Array(width * height)
  for (let y = 0; y < height; y += 1) data[y * width + width - 1] = 100
  data[0] = 120
  const levels = []
  for (let level = { width, height, data }; level.width > 1 || level.height > 1; ) {
    level = halveGrid(level)
    levels.push(level)
  }
  expect(levels.map((level) => [level.width, level.height, [...level.data]])).toEqual([
    [3, 2, [0, 0, 100, 0, 0, 100]],
    [1, 1, [100]],
  ])
  expect([...halveGrid({ width: 2, height: 1, data: new Int8Array([120, -1]) }).data]).toEqual([-1])
})
