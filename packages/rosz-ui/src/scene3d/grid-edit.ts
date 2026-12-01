/**
 * 栅格编辑: 编辑记录, 叠加到原图的结果, 改动了哪些格, 以及估计主方向 (自动转正用). 纯TS, 不依赖three.
 *
 * 格坐标以格为单位, 原点在第0格的左下角, x沿行内增大, y沿行号增大: 第`row`行第`column`列的格占
 * [column, column+1) x [row, row+1), 中心在 (column+0.5, row+0.5). 记录都存格坐标, 与怎么显示无关.
 */
import type { GridSample } from './grid-merge'

/** 格坐标里的一点 */
export type GridPoint = [x: number, y: number]

/** `erase`把有占据值的改成空闲 (未知不动), `unknown`设为未知, `wall`填成占据 */
export type GridOperation = 'erase' | 'unknown' | 'wall'

/** 区域按格中心在不在多边形里选格; 画笔按格中心到笔迹的距离不超过`radius` (格) 选格, `radius`至少为1才不会漏掉笔迹经过的格 */
export type GridArea = { kind: 'region'; polygon: GridPoint[] } | { kind: 'stroke'; points: GridPoint[]; radius: number }

export type GridEdit = { operation: GridOperation; area: GridArea }

/** 改了的格: 按行存的下标 (同`OccupancyGrid`的`data`), 改前与改后的值, 三个数组一一对应 */
export type GridChanges = { cells: number[]; before: number[]; after: number[] }

const FREE = 0
const OCCUPIED = 100
const UNKNOWN = -1

function isInside(polygon: GridPoint[], x: number, y: number) {
  let inside = false
  for (let index = 0, previous = polygon.length - 1; index < polygon.length; previous = index, index += 1) {
    const [ax, ay] = polygon[index]
    const [bx, by] = polygon[previous]
    if (ay > y !== by > y && x < ((bx - ax) * (y - ay)) / (by - ay) + ax) inside = !inside
  }
  return inside
}

function distanceToSegment([ax, ay]: GridPoint, [bx, by]: GridPoint, x: number, y: number) {
  const [dx, dy] = [bx - ax, by - ay]
  const length = dx * dx + dy * dy
  const along = length === 0 ? 0 : Math.min(Math.max(((x - ax) * dx + (y - ay) * dy) / length, 0), 1)
  return Math.hypot(x - ax - along * dx, y - ay - along * dy)
}

// 对中心在边界框里的各格做判断, 选中的交给`add`
function scan(
  { width, height }: GridSample,
  points: GridPoint[],
  margin: number,
  isChosen: (x: number, y: number) => boolean,
  add: (index: number) => void,
) {
  const xs = points.map(([x]) => x)
  const ys = points.map(([, y]) => y)
  const firstColumn = Math.max(Math.floor(Math.min(...xs) - margin), 0)
  const lastColumn = Math.min(Math.floor(Math.max(...xs) + margin), width - 1)
  const firstRow = Math.max(Math.floor(Math.min(...ys) - margin), 0)
  const lastRow = Math.min(Math.floor(Math.max(...ys) + margin), height - 1)
  for (let row = firstRow; row <= lastRow; row += 1)
    for (let column = firstColumn; column <= lastColumn; column += 1)
      if (isChosen(column + 0.5, row + 0.5)) add(row * width + column)
}

/** 一块区域或一笔选中的格的下标, 不重复. 图外的不算 */
export function gridAreaCells(grid: GridSample, area: GridArea): Set<number> {
  const cells = new Set<number>()
  const add = (index: number) => void cells.add(index)
  if (area.kind === 'region') {
    scan(grid, area.polygon, 0, (x, y) => isInside(area.polygon, x, y), add)
    return cells
  }
  const { points, radius } = area
  points.forEach((point, index) => {
    const from = points[Math.max(index - 1, 0)]
    scan(grid, [from, point], radius, (x, y) => distanceToSegment(from, point, x, y) <= radius, add)
  })
  return cells
}

function edited(value: number, operation: GridOperation) {
  if (operation === 'wall') return OCCUPIED
  if (operation === 'unknown') return UNKNOWN
  return value > FREE ? FREE : value
}

/** 原图依次叠加各条编辑, 返回新的栅格, 不改原图 */
export function applyGridEdits(grid: GridSample, edits: GridEdit[]): GridSample {
  const data = grid.data.slice()
  for (const { operation, area } of edits)
    for (const index of gridAreaCells(grid, area)) data[index] = edited(data[index], operation)
  return { ...grid, data }
}

/** 两张同尺寸栅格不同的格 */
export function gridChanges(from: GridSample, to: GridSample): GridChanges {
  const changes: GridChanges = { cells: [], before: [], after: [] }
  for (let index = 0; index < from.data.length; index += 1) {
    if (from.data[index] === to.data[index]) continue
    changes.cells.push(index)
    changes.before.push(from.data[index])
    changes.after.push(to.data[index])
  }
  return changes
}

// 占据格多时等间隔取这么多个, 够估方向
const MAX_DIRECTION_CELLS = 40000
const COARSE_STEP_DEGREES = 0.5
const FINE_STEP_DEGREES = 0.05

/**
 * 估计墙的方向 (度, 从x轴逆时针, 在[-45, 45)里; 墙两两垂直, 多转90度是一样的): 沿这个方向与垂直方向投影时, 墙各落在几条线上,
 * 投影直方图最尖 (平方和最大). 先粗搜再细搜. 没有占据格为null
 */
export function estimateGridDirection({ width, height, data }: GridSample): number | null {
  const occupied: number[] = []
  for (let index = 0; index < data.length; index += 1) if (data[index] === OCCUPIED) occupied.push(index)
  if (occupied.length === 0) return null
  const stride = Math.ceil(occupied.length / MAX_DIRECTION_CELLS)
  const sampled = occupied.filter((_, position) => position % stride === 0)
  const offset = Math.ceil(Math.hypot(width, height))
  const along = new Float64Array(2 * offset + 1)
  const across = new Float64Array(2 * offset + 1)
  const score = (degrees: number) => {
    const radians = (degrees * Math.PI) / 180
    const [cosine, sine] = [Math.cos(radians), Math.sin(radians)]
    along.fill(0)
    across.fill(0)
    for (const index of sampled) {
      const x = index % width
      const y = (index - x) / width
      along[Math.round(cosine * x + sine * y) + offset] += 1
      across[Math.round(cosine * y - sine * x) + offset] += 1
    }
    return along.reduce((sum, count) => sum + count * count, 0) + across.reduce((sum, count) => sum + count * count, 0)
  }
  // 按步数取角度, 不累加小数
  const search = (from: number, step: number, count: number) => {
    const angles = Array.from({ length: count }, (_, index) => from + index * step)
    const scores = angles.map(score)
    const best = Math.max(...scores)
    // 墙短时相邻的几个角度得分一样, 取中间的, 免得总偏向一边
    return angles[Math.round((scores.indexOf(best) + scores.lastIndexOf(best)) / 2)]
  }
  const coarse = search(-45, COARSE_STEP_DEGREES, 90 / COARSE_STEP_DEGREES)
  const fineCount = (2 * COARSE_STEP_DEGREES) / FINE_STEP_DEGREES + 1
  const fine = search(coarse - COARSE_STEP_DEGREES, FINE_STEP_DEGREES, Math.round(fineCount))
  return Math.round(fine / FINE_STEP_DEGREES) * FINE_STEP_DEGREES
}
