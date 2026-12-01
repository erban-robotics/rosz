/**
 * 栅格全量 (`nav_msgs/OccupancyGrid`) 与增量 (`map_msgs/OccupancyGridUpdate`) 合并成当前的栅格. 增量话题按约定为全量话题名加
 * `_updates` (Nav2代价地图平时只发增量, 且没有人订增量话题就不发). 实时适配器逐条交来 (不能只取最新一条, 每条增量只带变了的一块),
 * 把合并结果写进全量话题的通道. 纯TS, 不依赖three.
 */
import { frameName, toQuaternion, toVector3, type Xyz } from './ros-spatial'
import type { Quaternion, Vector3 } from './spatial-layers'

// 增量话题名 = 全量话题名 + 此后缀
export const GRID_UPDATES_SUFFIX = '_updates'
// 留着等全量的增量条数: 全量比增量大, 可能比它之后发的增量晚到, 差不出几条
const MAX_RECENT_UPDATES = 16
// 栅格边长超过这么多格不画: 一格一个像素贴图, 再大显卡不一定支持
export const MAX_GRID_SIDE = 8192

/**
 * 一帧栅格: `data`按行存 (0到100为占据, -1为未知), 第0格的左下角在`frame`坐标系的`origin`处, `resolution`为格边长 (米).
 * 不给`time`即取样本在当前时间轴上的时刻
 */
export type GridSample = {
  time?: number
  frame: string
  resolution: number
  width: number
  height: number
  origin: { position: Vector3; orientation: Quaternion }
  data: Int8Array
}

type Stamp = { sec: number; nanosec: number }
type OccupancyGrid = {
  header: { stamp: Stamp; frame_id: string }
  info: {
    resolution: number
    width: number
    height: number
    origin: { position: Xyz; orientation: Xyz & { w: number } }
  }
  data: Int8Array
}
type OccupancyGridUpdate = {
  header: { stamp: Stamp }
  x: number
  y: number
  width: number
  height: number
  data: Int8Array
}

/** 一条`OccupancyGrid` -> 栅格 (不复制格子); 格数与宽高不符的抛错 */
export function fromOccupancyGrid(tree: Record<string, unknown>): GridSample {
  const { header, info, data } = tree as unknown as OccupancyGrid
  const { resolution, width, height, origin } = info
  if (data.length !== width * height) throw new Error(`栅格有${data.length}格, 与宽高${width}x${height}不符`)
  return {
    frame: frameName(header.frame_id),
    resolution,
    width,
    height,
    origin: { position: toVector3(origin.position), orientation: toQuaternion(origin.orientation) },
    data,
  }
}

// 消息时间戳 (纳秒); 0为没填
function nanosecondsOf(stamp: Stamp) {
  return BigInt(stamp.sec) * 1_000_000_000n + BigInt(stamp.nanosec)
}

// 把增量写进栅格; 越界或数据不足的不写
function write(grid: GridSample, { x, y, width, height, data }: OccupancyGridUpdate) {
  if (x < 0 || y < 0 || x + width > grid.width || y + height > grid.height || data.length < width * height) return false
  for (let row = 0; row < height; row += 1)
    grid.data.set(data.subarray(row * width, (row + 1) * width), (y + row) * grid.width + x)
  return true
}

/**
 * 一路栅格的合并 (换了话题或重新订阅时另建). 两条话题各自有序, 相互可能乱序, 按消息时间戳定先后: 比当前全量旧的增量不写,
 * 比全量先到但更新的增量在全量到后补上. 没填时间戳的按到达次序.
 * 返回合并后的栅格 (格子数组原地改写, 每次为新的外层对象); 这条增量没写进去 (没有全量, 过旧, 越界) 为null
 */
export function createGridMerger() {
  let grid: GridSample | null = null
  let fullStamp = 0n
  let recent: { stamp: bigint; update: OccupancyGridUpdate }[] = []
  return {
    applyFull(tree: Record<string, unknown>): GridSample {
      grid = fromOccupancyGrid(tree)
      const previousStamp = fullStamp
      fullStamp = nanosecondsOf((tree as unknown as OccupancyGrid).header.stamp)
      // 全量的时间戳倒退 (发布端时钟调过, 仿真或录包重放) 或没填: 留着的增量与它比不出先后, 不补
      const isComparable = fullStamp !== 0n && fullStamp >= previousStamp
      recent = isComparable ? recent.filter(({ stamp }) => stamp > fullStamp) : []
      for (const { update } of recent) write(grid, update)
      return grid
    },
    applyUpdate(tree: Record<string, unknown>): GridSample | null {
      const update = tree as unknown as OccupancyGridUpdate
      const stamp = nanosecondsOf(update.header.stamp)
      if (stamp !== 0n && stamp < fullStamp) return null
      recent = [...recent, { stamp, update }].slice(-MAX_RECENT_UPDATES)
      if (!grid || !write(grid, update)) return null
      grid = { ...grid }
      return grid
    },
  }
}

export type GridMerger = ReturnType<typeof createGridMerger>

// 占据值的上限, 超出的 (约定之外) 按未知
const MAXIMUM_CELL = 100
const UNKNOWN_CELL = -1

/**
 * 栅格长宽各缩一半 (向下取整, 至少1), 每块取占据值最大的, 未知最小: 逐级缩小时一格厚的墙不会像取平均那样淡掉.
 * 边长为奇数时最后一块多含一行或一列
 */
export function halveGrid({ width, height, data }: { width: number; height: number; data: Int8Array }) {
  const halfWidth = Math.max(width >> 1, 1)
  const halfHeight = Math.max(height >> 1, 1)
  const half = new Int8Array(halfWidth * halfHeight).fill(UNKNOWN_CELL)
  for (let y = 0; y < height; y += 1) {
    const row = Math.min(y >> 1, halfHeight - 1) * halfWidth
    for (let x = 0; x < width; x += 1) {
      const value = data[y * width + x]
      const at = row + Math.min(x >> 1, halfWidth - 1)
      if (value <= MAXIMUM_CELL && value > half[at]) half[at] = value
    }
  }
  return { width: halfWidth, height: halfHeight, data: half }
}
