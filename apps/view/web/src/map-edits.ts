/**
 * 地图编辑的状态: 编辑记录与当前工具. 只改显示, 保存时才把改了的格子发给保存服务 (见 map-saving.ts).
 *
 * 编辑记录绑定一张地图的几何 (坐标系, 分辨率, 宽高与原点), 换了别的地图就不显示也不能保存, 换回来仍在.
 */
import { applyGridEdits, type GridArea, gridChanges, type GridEdit, type GridOperation, type GridPoint, type GridSample } from '@erban-robotics/rosz-ui'

export type EditTool = 'rectangle' | 'polygon' | 'brush'

export type EditRecord = GridEdit & { id: number; isEnabled: boolean; geometry: string }

export type MapEditsState = {
  tool: EditTool
  brushOperation: GridOperation
  /** 格 */
  brushRadius: number
  /** 框选了还没选操作的区域 */
  selection: GridPoint[] | null
  isShowingOriginal: boolean
  /** 旧的在前 */
  records: EditRecord[]
}

export const MINIMUM_BRUSH_RADIUS = 1
export const MAXIMUM_BRUSH_RADIUS = 30

/** 地图的几何, 用来判断是不是同一张 */
export function geometryOf({ frame, resolution, width, height, origin }: GridSample) {
  return JSON.stringify([frame, resolution, width, height, origin.position, origin.orientation])
}

export function createMapEdits() {
  let state: MapEditsState = {
    tool: 'rectangle',
    brushOperation: 'erase',
    brushRadius: 3,
    selection: null,
    isShowingOriginal: false,
    records: [],
  }
  const listeners = new Set<() => void>()
  let lastId = 0
  const set = (change: Partial<MapEditsState>) => {
    state = { ...state, ...change }
    for (const listener of listeners) listener()
  }
  const add = (grid: GridSample, operation: GridOperation, area: GridArea) => {
    lastId += 1
    const record = { id: lastId, operation, area, isEnabled: true, geometry: geometryOf(grid) }
    set({ records: [...state.records, record], selection: null })
  }
  return {
    getState: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => void listeners.delete(listener)
    },
    set,
    addStroke(grid: GridSample, points: GridPoint[]) {
      add(grid, state.brushOperation, { kind: 'stroke', points, radius: state.brushRadius })
    },
    /** 对框选的区域做一种操作; 没框选时不做 */
    applySelection(grid: GridSample, operation: GridOperation) {
      if (state.selection) add(grid, operation, { kind: 'region', polygon: state.selection })
    },
    toggle(id: number) {
      set({ records: state.records.map((record) => (record.id === id ? { ...record, isEnabled: !record.isEnabled } : record)) })
    },
    remove(ids: number[]) {
      set({ records: state.records.filter((record) => !ids.includes(record.id)) })
    },
  }
}

export type MapEdits = ReturnType<typeof createMapEdits>

/** 叠加了这张地图上启用的各条记录的结果, 各条改了多少格 (没启用的没有), 以及要保存的 */
export function computeEdits(grid: GridSample, records: EditRecord[]) {
  const counts = new Map<number, number>()
  let current = grid
  for (const record of records) {
    if (!record.isEnabled || record.geometry !== geometryOf(grid)) continue
    const next = applyGridEdits(current, [record])
    counts.set(record.id, gridChanges(current, next).cells.length)
    current = next
  }
  return { current, counts, savedIds: [...counts.keys()] }
}
