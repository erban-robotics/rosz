/**
 * 保存编辑过的地图: 请求, 确认时的概要与应答.
 *
 * 保存服务由使用方提供, 名字与类型都不限, 请求与应答的字段要符合:
 *
 *     nav_msgs/MapMetaData info   # 编辑的地图的分辨率, 宽高与原点 (map_load_time 不填), 核对是同一张图
 *     uint32[] cells              # 改了的格的下标, 按行存, 同 OccupancyGrid 的 data
 *     int8[] before               # 这些格改前的值, 服务端应核对与现在的一致, 免得盖掉别人的修改
 *     int8[] after                # 改后的值: 0 空闲, 100 占据, -1 未知
 *     ---
 *     bool success
 *     string message              # 没成功的原因, 或附加说明
 */
import type { GridChanges, GridSample } from '@erban-robotics/rosz-ui'
import type { Action } from './operations'

// 后端一条消息最多收 16 MiB, 留些余量
const MAXIMUM_REQUEST_LENGTH = 12 << 20
const REQUEST_FIELDS = ['info', 'cells', 'before', 'after']
const SAVE_TIMEOUT_SEC = 30

const CELL_NAMES: [name: string, matches: (value: number) => boolean][] = [
  ['空闲', (value) => value === 0],
  ['未知', (value) => value < 0],
  ['障碍', (value) => value > 0],
]

/** 改动的概要, 如 `障碍 -> 空闲: 12 格` */
export function summarize({ before, after }: GridChanges) {
  return CELL_NAMES.flatMap(([from, isFrom]) =>
    CELL_NAMES.flatMap(([to, isTo]) => {
      const count = before.filter((value, index) => isFrom(value) && isTo(after[index])).length
      return count > 0 ? [`${from} -> ${to}: ${count} 格`] : []
    }),
  )
}

/** 调保存服务的请求. `template` 为该服务请求的零值 JSON, 用来核对字段. 不能保存时为原因 */
export function saveAction(
  { name, type }: { name: string; type: string },
  template: string,
  base: GridSample,
  changes: GridChanges,
): Extract<Action, { op: 'call' }> | string {
  const fields = Object.keys(JSON.parse(template) as object)
  const missing = REQUEST_FIELDS.filter((field) => !fields.includes(field))
  if (missing.length > 0) return `${name} (${type}) 的请求没有 ${missing.join(', ')}, 不是保存地图的服务`
  if (changes.cells.length === 0) return '没有改动'
  const [x, y, z] = base.origin.position
  const [qx, qy, qz, qw] = base.origin.orientation
  const info = {
    resolution: base.resolution,
    width: base.width,
    height: base.height,
    origin: { position: { x, y, z }, orientation: { x: qx, y: qy, z: qz, w: qw } },
  }
  const json = JSON.stringify({ info, ...changes })
  if (json.length > MAXIMUM_REQUEST_LENGTH) return `改了 ${changes.cells.length} 格, 一次发不下: 先隐藏一部分记录, 分几次保存`
  return { op: 'call', name, type, json, timeoutSec: SAVE_TIMEOUT_SEC }
}

/** 保存服务的应答怎么显示. 没有 `success: true` 一律算没保存 */
export function readSaveReply(json: string): { isSaved: boolean; message: string } {
  const { success, message } = JSON.parse(json) as { success?: unknown; message?: unknown }
  return { isSaved: success === true, message: typeof message === 'string' ? message : '' }
}
