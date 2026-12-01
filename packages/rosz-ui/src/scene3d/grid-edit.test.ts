import { expect, test } from 'vitest'
import { applyGridEdits, estimateGridDirection, gridAreaCells, gridChanges, type GridPoint } from './grid-edit'
import type { GridSample } from './grid-merge'

function createGrid(width: number, height: number, data = new Int8Array(width * height)): GridSample {
  return { frame: 'map', resolution: 0.05, width, height, origin: { position: [0, 0, 0], orientation: [0, 0, 0, 1] }, data }
}

const sorted = (cells: Set<number>) => [...cells].sort((first, second) => first - second)

test('区域按格中心选格, 斜的也对, 图外的不算. 期望值为手算', () => {
  const grid = createGrid(4, 3)
  // 覆盖第1行第1, 2列的中心, 左边沿切过第0列但没到中心
  expect(sorted(gridAreaCells(grid, { kind: 'region', polygon: [[0.6, 1.1], [3.4, 1.1], [3.4, 1.9], [0.6, 1.9]] }))).toEqual([5, 6])
  // 以 (1.5, 1.5) 为中心的菱形, 只含上下左右与自己
  const diamond: GridPoint[] = [[0.3, 1.5], [1.5, 0.3], [2.7, 1.5], [1.5, 2.7]]
  expect(sorted(gridAreaCells(grid, { kind: 'region', polygon: diamond }))).toEqual([1, 4, 5, 6, 9])
  expect(sorted(gridAreaCells(grid, { kind: 'region', polygon: [[-9, 2], [9, 2], [9, 9], [-9, 9]] }))).toEqual([8, 9, 10, 11])
})

test('画笔选笔迹附近的格, 两次采样隔得远也不断开', () => {
  const grid = createGrid(6, 3)
  const row = sorted(gridAreaCells(grid, { kind: 'stroke', points: [[0.5, 1.5], [5.5, 1.5]], radius: 0.9 }))
  expect(row).toEqual([6, 7, 8, 9, 10, 11])
})

test('各条编辑依次叠加, 擦障碍不动未知, 不改原图; 撤掉一条等于没做过它', () => {
  const grid = createGrid(4, 1, Int8Array.from([100, -1, 0, 100]))
  const all = { kind: 'region', polygon: [[0, 0], [4, 0], [4, 1], [0, 1]] as GridPoint[] } as const
  const left = { kind: 'region', polygon: [[0, 0], [2, 0], [2, 1], [0, 1]] as GridPoint[] } as const
  const wall = { operation: 'wall', area: left } as const
  const erase = { operation: 'erase', area: all } as const
  expect([...applyGridEdits(grid, [erase]).data]).toEqual([0, -1, 0, 0])
  expect([...applyGridEdits(grid, [wall, erase]).data]).toEqual([0, 0, 0, 0])
  expect([...applyGridEdits(grid, [erase, wall]).data]).toEqual([100, 100, 0, 0])
  expect([...grid.data]).toEqual([100, -1, 0, 100])
  expect(gridChanges(grid, applyGridEdits(grid, [erase, wall]))).toEqual({ cells: [1, 3], before: [-1, 100], after: [100, 0] })
})

// 两组互相垂直的墙, 整体转过`degrees`度
function createRoom(degrees: number) {
  const grid = createGrid(400, 300)
  const radians = (degrees * Math.PI) / 180
  for (let distance = -90; distance <= 90; distance += 0.5)
    for (const [x, y] of [[distance, -60], [distance, 60], [-90, distance * 0.6], [40, distance * 0.6]]) {
      const column = Math.round(200 + Math.cos(radians) * x - Math.sin(radians) * y)
      const row = Math.round(150 + Math.sin(radians) * x + Math.cos(radians) * y)
      grid.data[row * grid.width + column] = 100
    }
  return grid
}

test.each([-30, 0, 9.45])('估计墙的方向: %f 度', (degrees) => {
  expect(Math.abs(estimateGridDirection(createRoom(degrees))! - degrees)).toBeLessThan(0.3)
})

test('没有占据格时估不出方向', () => {
  expect(estimateGridDirection(createGrid(4, 4))).toBeNull()
})
