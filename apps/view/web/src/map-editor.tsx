/**
 * 编辑地图的界面: 选工具, 框选后的操作, 编辑记录与保存. 只在选了 "编辑地图" 工具时生效, 期间地图视图只显示被编辑的栅格.
 * 状态见 map-edits.ts, 保存见 map-saving.ts, 鼠标操作在 rosz-ui 的 `GridEditor`.
 */
import {
  type ChannelInfo,
  type DataSourceState,
  gridChanges,
  type GridOperation,
  type GridSample,
  OCCUPANCY_GRID,
  useChannels,
  type ViewGridEditing,
  WHOLE_TIMELINE,
} from '@erban-robotics/rosz-ui'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { BUTTON, INPUT } from './controls'
import { enterFocus } from './focus'
import {
  computeEdits,
  createMapEdits,
  type EditTool,
  geometryOf,
  MAXIMUM_BRUSH_RADIUS,
  MINIMUM_BRUSH_RADIUS,
} from './map-edits'
import { readSaveReply, saveAction, summarize } from './map-saving'
import type { Operations } from './operations'

const TOOLS: [EditTool, label: string, key: string][] = [
  ['rectangle', '矩形', 'r'],
  ['polygon', '多边形', 'p'],
  ['brush', '画笔', 'a'],
]
const OPERATIONS: [GridOperation, label: string, key: string][] = [
  ['erase', '擦掉障碍', 'e'],
  ['unknown', '设为未知', 'u'],
  ['wall', '填成墙', 'w'],
]
const OPERATION_TEXT = Object.fromEntries(OPERATIONS) as Record<GridOperation, string>
const ORIGINAL_KEY = 'b'

// 正在打字时快捷键不管用. 滑块与勾选框不算: 它们点过后一直有焦点
function isTyping(target: EventTarget | null) {
  if (target instanceof HTMLInputElement) return !['range', 'checkbox'].includes(target.type)
  return target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement
}

function isGridChannel(channel: ChannelInfo) {
  return channel.type === OCCUPANCY_GRID && !channel.undecodable
}

/** 地图编辑. `shownTopics` 为地图视图选了的话题, `initialService` 为保存服务的默认名 */
export function useMapEditing({
  operations,
  state,
  catalog,
  mapView,
  shownTopics,
  initialService,
}: {
  operations: Operations
  state: DataSourceState
  catalog: ChannelInfo[]
  mapView: string | undefined
  shownTopics: string[]
  initialService: string
}) {
  const { tool: selectedTool } = useSyncExternalStore(operations.subscribe, operations.getState)
  const [edits] = useState(createMapEdits)
  const editing = useSyncExternalStore(edits.subscribe, edits.getState)
  const [service, setService] = useState(initialService)
  const [chosenTopic, setChosenTopic] = useState<string | null>(null)

  // 默认编辑地图视图里显示着的, 同配色规则: 代价地图靠后
  const topics = useMemo(() => catalog.filter(isGridChannel).map(({ name }) => name), [catalog])
  const rank = (name: string) => (shownTopics.includes(name) ? 0 : 2) + (name.includes('costmap') ? 1 : 0)
  const topic = chosenTopic ?? [...topics].sort((first, second) => rank(first) - rank(second))[0]
  const isSelected = selectedTool === 'editMap'
  const viewId = isSelected && topic !== undefined ? mapView : undefined

  useEffect(() => {
    if (viewId === undefined) return
    return enterFocus(viewId, [{ kind: 'drawable', name: topic }])
  }, [viewId, topic])

  useChannels(state, topic === undefined ? [] : [topic])
  const base = topic === undefined ? undefined : (state.samplesIn(topic, WHOLE_TIMELINE).at(-1)?.payload as GridSample | undefined)
  const geometry = base && geometryOf(base)
  // 框选的区域是这张图的格坐标, 换了图就不对了
  useEffect(() => {
    edits.set({ selection: null })
  }, [edits, topic, geometry])
  const { records } = editing
  const result = useMemo(() => (base ? computeEdits(base, records) : null), [base, records])

  // 改了编辑记录或换了地图: 没确认的保存作废, 还在准备的也不再要
  const versionRef = useRef(0)
  useEffect(() => {
    versionRef.current += 1
    if (operations.getState().tool === 'editMap') operations.discard()
  }, [operations, result, service])

  const prepareSave = async () => {
    if (!base || !result) return
    versionRef.current += 1
    const version = versionRef.current
    const isCurrent = () => version === versionRef.current && operations.getState().tool === 'editMap'
    operations.discard()
    try {
      const { services } = (await operations.query({ op: 'listTargets' })) as unknown as {
        services: { name: string; types: string[] }[]
      }
      const type = services.find(({ name }) => name === service)?.types[0]
      if (!isCurrent()) return
      if (type === undefined) return operations.fail(`${service} 不在线`)
      const template = await operations.fill(`${type}_Request`, '{}')
      if (!isCurrent()) return
      const changes = gridChanges(base, result.current)
      const action = saveAction({ name: service, type }, template, base, changes)
      if (typeof action === 'string') return operations.fail(action)
      const summary = [`把 ${topic} 上的 ${result.savedIds.length} 条编辑存成地图, 共改 ${changes.cells.length} 格`, ...summarize(changes)]
      operations.prepareCall(action, summary, (json) => {
        const { isSaved, message } = readSaveReply(json)
        // 没保存的留着, 可以再试
        if (isSaved) edits.remove(result.savedIds)
        return { isProblem: !isSaved, status: isSaved ? '已保存' : '没有保存', message }
      })
    } catch (reason) {
      if (isCurrent()) operations.fail((reason as Error).message)
    }
  }

  useEffect(() => {
    if (!isSelected) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (isTyping(event.target)) return
      const key = event.key.toLowerCase()
      const { selection, brushRadius, records: current } = edits.getState()
      if (event.ctrlKey || event.metaKey) {
        if (key !== 'z' || current.length === 0) return
        edits.remove([current.at(-1)!.id])
        return event.preventDefault()
      }
      if (event.altKey) return
      const tool = TOOLS.find(([, , shortcut]) => shortcut === key)
      const operation = OPERATIONS.find(([, , shortcut]) => shortcut === key)
      if (key === ORIGINAL_KEY) edits.set({ isShowingOriginal: true })
      else if (key === 'escape') {
        if (selection) edits.set({ selection: null })
        else operations.selectTool(null)
      } else if (tool) edits.set({ tool: tool[0], selection: null })
      else if (operation && base) edits.applySelection(base, operation[0])
      else if (key === '[') edits.set({ brushRadius: Math.max(brushRadius - 1, MINIMUM_BRUSH_RADIUS) })
      else if (key === ']') edits.set({ brushRadius: Math.min(brushRadius + 1, MAXIMUM_BRUSH_RADIUS) })
    }
    // 切走窗口时收不到松开
    const hideOriginal = () => edits.set({ isShowingOriginal: false })
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() === ORIGINAL_KEY) hideOriginal()
    }
    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('keyup', onKeyUp)
    window.addEventListener('blur', hideOriginal)
    return () => {
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('keyup', onKeyUp)
      window.removeEventListener('blur', hideOriginal)
      hideOriginal()
    }
  }, [isSelected, operations, edits, base])

  const gridEditing = useMemo<ViewGridEditing | undefined>(() => {
    if (viewId === undefined || topic === undefined || !base || !result) return undefined
    const { tool, brushRadius, selection, isShowingOriginal } = editing
    return {
      viewId,
      channel: topic,
      grid: isShowingOriginal ? base : result.current,
      tool,
      brushRadius,
      selection,
      onStart: () => edits.set({ selection: null }),
      onSelect: (polygon) => edits.set({ selection: polygon }),
      onStroke: (points) => edits.addStroke(base, points),
      onFail: operations.fail,
      overlay: isShowingOriginal ? (
        <p className="rounded-sm bg-surface-2 px-2 py-1 text-xs text-foreground">原图</p>
      ) : (
        selection && (
          <div className="flex gap-1 rounded-sm border border-line-strong bg-surface-2 p-1 text-xs">
            {OPERATIONS.map(([operation, label, key]) => (
              <button
                key={operation}
                type="button"
                className={`${BUTTON} border-line-strong text-foreground`}
                onClick={() => edits.applySelection(base, operation)}
              >
                {label} {key.toUpperCase()}
              </button>
            ))}
            <button type="button" className={`${BUTTON} border-line`} onClick={() => edits.set({ selection: null })}>
              取消 Esc
            </button>
          </div>
        )
      ),
    }
  }, [viewId, topic, base, result, editing, edits, operations])

  return { edits, editing, topics, topic, setTopic: setChosenTopic, base, result, service, setService, prepareSave, gridEditing }
}

type MapEditing = ReturnType<typeof useMapEditing>

export function MapEditorPanel({ editing: map, hasMap }: { editing: MapEditing; hasMap: boolean }) {
  const { edits, editing, topics, topic, setTopic, base, result, service, setService, prepareSave } = map
  const { tool, brushOperation, brushRadius, records } = editing
  if (!hasMap) return <p>看不见地图视图, 不能编辑: 先打开它, 并切到它的标签页</p>
  if (topic === undefined) return <p>没有栅格话题, 不能编辑</p>
  const geometry = base && geometryOf(base)
  const elsewhere = base ? records.filter((record) => record.geometry !== geometry).length : 0
  const hasEdits = (result?.savedIds.length ?? 0) > 0
  return (
    <section aria-label="编辑地图" className="flex flex-col gap-2">
      <label className="flex items-center gap-2">
        地图
        <select className={`${INPUT} flex-1`} value={topic} onChange={(event) => setTopic(event.target.value)}>
          {[...new Set([topic, ...topics])].map((name) => (
            <option key={name}>{name}</option>
          ))}
        </select>
      </label>
      {!base && <p>等待地图数据</p>}
      <div className="flex flex-wrap gap-1">
        {TOOLS.map(([id, label, key]) => (
          <button
            key={id}
            type="button"
            aria-pressed={tool === id}
            className={`${BUTTON} ${tool === id ? 'border-primary bg-primary text-primary-foreground' : 'border-line-strong text-foreground'}`}
            onClick={() => edits.set({ tool: id, selection: null })}
          >
            {label} {key.toUpperCase()}
          </button>
        ))}
        <button
          type="button"
          className={`${BUTTON} border-line`}
          onPointerDown={(event) => {
            event.currentTarget.setPointerCapture(event.pointerId)
            edits.set({ isShowingOriginal: true })
          }}
          onLostPointerCapture={() => edits.set({ isShowingOriginal: false })}
        >
          按住看原图 {ORIGINAL_KEY.toUpperCase()}
        </button>
      </div>
      {tool === 'brush' && (
        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label="画笔操作"
            className={INPUT}
            value={brushOperation}
            onChange={(event) => edits.set({ brushOperation: event.target.value as GridOperation })}
          >
            {OPERATIONS.map(([operation, label]) => (
              <option key={operation} value={operation}>
                {label}
              </option>
            ))}
          </select>
          <label className="flex items-center gap-1">
            半径
            <input
              type="range"
              min={MINIMUM_BRUSH_RADIUS}
              max={MAXIMUM_BRUSH_RADIUS}
              className="w-28 accent-primary"
              value={brushRadius}
              onChange={(event) => edits.set({ brushRadius: event.target.valueAsNumber })}
            />
            {brushRadius} 格 ([ ] 调)
          </label>
        </div>
      )}
      <p className="text-muted-foreground">
        {tool === 'rectangle' && '按住左键拖出矩形, 再选操作. '}
        {tool === 'polygon' && '左键逐个点顶点, 双击, 点回起点或按 Enter 闭合, 再选操作. '}
        {tool === 'brush' && '按住左键涂, 松开算一条. '}
        中键或右键拖动平移, 滚轮缩放, Esc 退出. 只改栅格, 保存前不影响别处
      </p>
      <p>编辑记录 (Ctrl+Z 删最后一条)</p>
      {elsewhere > 0 && <p className="text-status-warning">有 {elsewhere} 条是别的地图上的, 没有显示, 也不会保存</p>}
      <ol className="flex flex-col gap-1">
        {records.length === 0 && <li className="text-muted-foreground">还没有</li>}
        {records.map(({ id, operation, area, isEnabled, geometry: recorded }, index) => (
          <li key={id} className={`flex items-center gap-2 rounded-sm border border-line px-1.5 py-1 ${isEnabled && recorded === geometry ? '' : 'opacity-50'}`}>
            <label className="flex flex-1 items-center gap-2">
              <input
                type="checkbox"
                aria-label={`显示第 ${index + 1} 条`}
                className="accent-primary"
                checked={isEnabled}
                onChange={() => edits.toggle(id)}
              />
              {index + 1}. {area.kind === 'stroke' ? '画笔' : '框选'}, {OPERATION_TEXT[operation]}
              {recorded !== geometry ? ', 别的地图' : isEnabled ? `, 改 ${result?.counts.get(id) ?? 0} 格` : ', 已隐藏'}
            </label>
            <button
              type="button"
              aria-label={`删除第 ${index + 1} 条`}
              className={`${BUTTON} border-line`}
              onClick={() => edits.remove([id])}
            >
              删除
            </button>
          </li>
        ))}
      </ol>
      <label className="flex items-center gap-2">
        保存服务
        <input className={`${INPUT} min-w-0 flex-1`} value={service} onChange={(event) => setService(event.target.value)} />
      </label>
      <button
        type="button"
        disabled={!hasEdits || service === ''}
        className={`${BUTTON} self-start border-line-strong text-foreground`}
        onClick={() => void prepareSave()}
      >
        {service === '' ? '没填保存服务, 不能保存' : '保存, 去确认'}
      </button>
    </section>
  )
}
