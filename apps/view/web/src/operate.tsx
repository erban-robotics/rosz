/**
 * 操作界面: 工具按钮与没停下的 goal (常驻一行, 取消按钮一直看得到), 右侧的操作栏 (当前工具, 等确认的内容, 发出后的记录),
 * 以及点选时的专注模式. 状态见 operations.ts.
 */
import type { ViewPosePicking } from '@erban-robotics/rosz-ui'
import { type ReactNode, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { enterFocus } from './focus'
import { BUTTON, INPUT } from './controls'
import { type Action, type Activity, contentType, type Draft, type Operations, type Tool } from './operations'
import { PICK_TOOLS, type PickTool, poseMessage } from './poses'

const TOOLS: [Tool, string][] = [
  ['goal', PICK_TOOLS.goal.label],
  ['initialPose', PICK_TOOLS.initialPose.label],
  ['call', '服务与动作'],
  ['editMap', '编辑地图'],
]
const OP_TEXT: Record<Action['op'], string> = { publish: '发布', call: '调服务', sendGoal: '发 goal' }
const DEFAULT_CALL_TIMEOUT_SEC = 60

const CONTENT = 'overflow-auto rounded-sm bg-surface-2 p-1.5 font-mono text-[11px] whitespace-pre-wrap break-all'

const nameOf = (action: Action) => (action.op === 'publish' ? action.topic : action.name)

export function useOperations(operations: Operations) {
  return useSyncExternalStore(operations.subscribe, operations.getState)
}

/**
 * 点选工具: 选中且有看得见的俯视地图 (`mapView` 为其 id) 时, 在它上面点选, 同时只留地图相关的图层: 这个视图里本来选着的
 * 地图类话题 (`shownMapTopics`), 没有时才用全部地图类话题. 不用全部: 代价地图的各层也是栅格, 有的不在地图系里
 * (如 Nav2 局部代价地图的静态层, 按 odom 系发整张图), 画出来是一张错位的图. Esc 退出.
 * `topics` 为各工具发到的话题
 */
export function usePicking(
  operations: Operations,
  mapView: string | undefined,
  shownMapTopics: string[],
  topics: Record<PickTool, string>,
) {
  const { tool, draft } = useOperations(operations)
  const pickTool = tool === 'goal' || tool === 'initialPose' ? tool : null
  const viewId = pickTool === null ? undefined : mapView
  const focusKey = shownMapTopics.join('\n')
  useEffect(() => {
    if (viewId === undefined) return
    const names = focusKey === '' ? [] : focusKey.split('\n')
    return enterFocus(viewId, names.length > 0 ? names.map((name) => ({ kind: 'drawable', name })) : [{ kind: 'map' }])
  }, [viewId, focusKey])
  useEffect(() => {
    if (pickTool === null) return
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') operations.selectTool(null)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [operations, pickTool])
  return useMemo<ViewPosePicking | undefined>(() => {
    if (pickTool === null || viewId === undefined) return undefined
    return {
      viewId,
      pose: draft?.pose ?? null,
      onStart: operations.discard,
      onFail: operations.fail,
      onPick(pose) {
        const { type } = PICK_TOOLS[pickTool]
        const json = JSON.stringify(poseMessage(pickTool, pose))
        void operations.prepare({ op: 'publish', topic: topics[pickTool], type, json, stamp: true }, pose)
      },
    }
  }, [operations, pickTool, viewId, draft, topics])
}

/** 工具按钮, 没停下的 goal */
export function OperationBar({ operations }: { operations: Operations }) {
  const { tool, isConnected, activities } = useOperations(operations)
  const goals = activities.filter(({ isActive, action }) => isActive && action.op === 'sendGoal')
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2 px-2 pt-2 text-xs">
      操作
      {TOOLS.map(([id, label]) => (
        <button
          key={id}
          type="button"
          aria-pressed={tool === id}
          disabled={!isConnected}
          className={`${BUTTON} ${tool === id ? 'border-primary bg-primary text-primary-foreground' : 'border-line-strong text-foreground'}`}
          onClick={() => operations.selectTool(id)}
        >
          {label}
        </button>
      ))}
      {goals.map(({ id, action, status }) => (
        <span key={id} className="flex items-center gap-2 rounded-sm border border-status-warning px-2 py-0.5">
          <span className="font-mono">{nameOf(action)}</span>
          {status}
          <button
            type="button"
            aria-label={`取消${nameOf(action)}`}
            className={`${BUTTON} border-status-danger text-status-danger`}
            onClick={() => operations.cancelGoal(id)}
          >
            取消
          </button>
        </span>
      ))}
    </div>
  )
}

/** 操作栏; 没选工具也没有记录时不显示 */
export function OperationPanel({
  operations,
  hasMap,
  topics,
  onTopicsChange,
  mapEditor,
}: {
  operations: Operations
  hasMap: boolean
  topics: Record<PickTool, string>
  onTopicsChange: (topics: Record<PickTool, string>) => void
  /** 编辑地图的面板, 选了这个工具才显示 */
  mapEditor: ReactNode
}) {
  const { tool, draft, issue, activities } = useOperations(operations)
  if (tool === null && activities.length === 0) return null
  return (
    <aside aria-label="操作" className="flex w-96 shrink-0 flex-col gap-3 overflow-auto text-xs">
      {(tool === 'goal' || tool === 'initialPose') && (
        <section className="flex flex-col gap-1">
          <p>
            {hasMap
              ? `在地图上按下${PICK_TOOLS[tool].label}的位置, 往要朝的方向拖动, 松开后确认. 中键或右键拖动平移, 滚轮缩放, Esc 退出`
              : '看不见地图视图, 不能点选: 先打开它, 并切到它的标签页'}
          </p>
          <label className="flex items-center gap-2">
            话题
            <input
              className={`${INPUT} flex-1`}
              value={topics[tool]}
              onChange={(event) => {
                operations.discard()
                onTopicsChange({ ...topics, [tool]: event.target.value })
              }}
            />
          </label>
        </section>
      )}
      {tool === 'call' && <CallForm operations={operations} />}
      {tool === 'editMap' && mapEditor}
      {issue && (
        <p role="alert" className="text-status-danger">
          {issue}
        </p>
      )}
      {draft && <Confirmation draft={draft} operations={operations} />}
      {activities.length > 0 && <Activities activities={activities} operations={operations} />}
    </aside>
  )
}

function Confirmation({ draft, operations }: { draft: Draft; operations: Operations }) {
  const { action, pose, isReady, summary } = draft
  if (!isReady) return <p>正在检查内容</p>
  return (
    <section aria-label="确认" className="flex flex-col gap-1 rounded-sm border-2 border-status-warning p-2">
      <p className="text-sm text-foreground">确认{OP_TEXT[action.op]}?</p>
      <p className="font-mono break-all">
        {nameOf(action)}
        <br />
        {action.type}
      </p>
      {pose && (
        <p className="font-mono">
          frame_id {pose.frame}, x {pose.x.toFixed(3)} m, y {pose.y.toFixed(3)} m, 朝向 {((pose.yaw * 180) / Math.PI).toFixed(1)}°
        </p>
      )}
      {action.op === 'call' && <p>超时 {action.timeoutSec} s</p>}
      {action.op === 'publish' && action.stamp && <p>header.stamp 在发布时换成后端当时的时间, 其余照下面的发:</p>}
      {summary ? (
        <ul className="list-inside list-disc">
          {summary.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      ) : (
        <pre className={`${CONTENT} max-h-72`}>{action.json}</pre>
      )}
      <div className="flex gap-2">
        <button
          type="button"
          className={`${BUTTON} border-status-warning text-status-warning`}
          onClick={() => operations.confirm(draft)}
        >
          确认{OP_TEXT[action.op]}
        </button>
        <button type="button" className={`${BUTTON} border-line`} onClick={operations.discard}>
          放弃
        </button>
      </div>
    </section>
  )
}

function Activities({ activities, operations }: { activities: Activity[]; operations: Operations }) {
  return (
    <section aria-label="记录" className="flex flex-col gap-2">
      <p className="flex items-center gap-2">
        记录
        <button type="button" className={`${BUTTON} border-line`} onClick={operations.clearFinished}>
          清除已结束的
        </button>
      </p>
      {activities.map(({ id, action, isActive, isProblem, status, message, feedback, result, cancel }) => (
        <article key={id} className="flex flex-col gap-1 border-t border-line pt-1">
          <p className="font-mono break-all">
            {OP_TEXT[action.op]} {nameOf(action)}
          </p>
          <p className={isProblem ? 'text-status-danger' : 'text-foreground'}>{status}</p>
          {message && <p className="break-all">{message}</p>}
          {cancel && (
            <p>
              取消: {cancel}
              {isActive && '. 还没确认停下, 可能仍在执行'}
            </p>
          )}
          {feedback && <Content label="最新反馈" text={feedback} />}
          {result && <Content label={action.op === 'call' ? '应答' : '结果'} text={result} />}
        </article>
      ))}
    </section>
  )
}

function Content({ label, text }: { label: string; text: string }) {
  return (
    <div>
      {label}
      <pre className={`${CONTENT} max-h-48`}>{text}</pre>
    </div>
  )
}

type Target = { op: 'call' | 'sendGoal'; name: string; type: string }
type Listed = { name: string; types: string[] }[]

/** 选一个在线的服务或动作, 改好 JSON, 交去确认 */
function CallForm({ operations }: { operations: Operations }) {
  const [targets, setTargets] = useState<Target[]>([])
  const [search, setSearch] = useState('')
  const [selected, setSelected] = useState<Target | null>(null)
  // 没取到模板时为null
  const [json, setJson] = useState<string | null>(null)
  const [timeoutSec, setTimeoutSec] = useState(DEFAULT_CALL_TIMEOUT_SEC)

  const refresh = () => {
    const flatten = (op: Target['op'], listed: unknown) =>
      (listed as Listed).flatMap(({ name, types }) => types.map((type) => ({ op, name, type })))
    operations.query({ op: 'listTargets' }).then(
      ({ services, actions }) => setTargets([...flatten('sendGoal', actions), ...flatten('call', services)]),
      (reason: Error) => operations.fail(reason.message),
    )
  }
  useEffect(refresh, [operations])

  useEffect(() => {
    if (!selected) return
    let isCurrent = true
    operations.fill(contentType(selected), '{}').then(
      (template) => {
        if (isCurrent) setJson(template)
      },
      (reason: Error) => {
        if (isCurrent) operations.fail(reason.message)
      },
    )
    return () => {
      isCurrent = false
    }
  }, [operations, selected])

  const terms = search.toLowerCase().split(/\s+/).filter(Boolean)
  const shown = targets.filter(({ name, type }) => terms.every((term) => `${name}\n${type}`.toLowerCase().includes(term)))
  return (
    <section className="flex flex-col gap-2">
      <div className="flex gap-2">
        <input
          aria-label="搜索服务与动作"
          placeholder="按名字或类型搜索"
          className={`${INPUT} flex-1`}
          value={search}
          onChange={(event) => setSearch(event.target.value)}
        />
        <button type="button" className={`${BUTTON} border-line`} onClick={refresh}>
          刷新
        </button>
      </div>
      <ul className="max-h-44 shrink-0 overflow-auto rounded-sm border border-line">
        {shown.length === 0 && <li className="px-1.5 py-1 text-muted-foreground">没有匹配的在线服务与动作</li>}
        {shown.map((target) => {
          const isSelected = selected?.op === target.op && selected.name === target.name && selected.type === target.type
          return (
            <li key={`${target.op} ${target.name} ${target.type}`}>
              <button
                type="button"
                aria-pressed={isSelected}
                title={target.type}
                className={`flex w-full gap-2 px-1.5 py-0.5 text-left ${isSelected ? 'bg-primary text-primary-foreground' : 'hover:bg-surface-hover'}`}
                onClick={() => {
                  operations.discard()
                  setJson(null)
                  setSelected(target)
                }}
              >
                <span className="shrink-0">{target.op === 'call' ? '服务' : '动作'}</span>
                <span className="font-mono break-all">{target.name}</span>
              </button>
            </li>
          )
        })}
      </ul>
      {selected && <p className="font-mono break-all">{selected.type}</p>}
      {selected && json !== null && (
        <>
          <textarea
            aria-label="内容 (JSON)"
            spellCheck={false}
            rows={8}
            className={`${INPUT} text-[11px]`}
            value={json}
            onChange={(event) => {
              operations.discard()
              setJson(event.target.value)
            }}
          />
          <div className="flex items-center gap-2">
            {selected.op === 'call' && (
              <label className="flex items-center gap-1">
                超时 (s)
                <input
                  type="number"
                  min={1}
                  className={`${INPUT} w-16`}
                  value={Number.isNaN(timeoutSec) ? '' : timeoutSec}
                  onChange={(event) => {
                    operations.discard()
                    setTimeoutSec(event.target.valueAsNumber)
                  }}
                />
              </label>
            )}
            <button
              type="button"
              disabled={selected.op === 'call' && !(timeoutSec > 0)}
              className={`${BUTTON} border-line-strong text-foreground`}
              onClick={() => {
                const { op, name, type } = selected
                void operations.prepare(op === 'call' ? { op, name, type, json, timeoutSec } : { op, name, type, json })
              }}
            >
              检查内容, 去确认
            </button>
          </div>
        </>
      )}
    </section>
  )
}
