/**
 * 操作界面: 顶上的工具按钮与没停下的 goal (取消按钮一直看得到); 点选目标与初始位姿时, 话题与确认卡浮在地图视图上
 * (看不见地图就没有确认卡); 调服务与动作, 编辑地图与记录在面板区右侧的浮层抽屉里, 不挤动布局, 可直接关掉.
 * 状态见 operations.ts.
 */
import type { ViewPosePicking } from '@erban-robotics/rosz-ui'
import { History, X } from 'lucide-react'
import { type ReactNode, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { BUTTON, INPUT } from './controls'
import { enterFocus } from './focus'
import { type Action, type Activity, contentType, type Draft, type Operations, type Tool } from './operations'
import { PICK_TOOLS, type PickTool, poseMessage } from './poses'

const TOOLS: [Tool, string][] = [
  ['goal', PICK_TOOLS.goal.label],
  ['initialPose', PICK_TOOLS.initialPose.label],
  ['editMap', '编辑地图'],
]
const OP_TEXT: Record<Action['op'], string> = { publish: '发布', call: '调用', sendGoal: '发 goal' }
const DEFAULT_CALL_TIMEOUT_SEC = 60
// 新记录的提示停留多久 (毫秒)
const TOAST_MS = 4000

const CONTENT = 'overflow-auto rounded-sm bg-surface-2 p-1.5 font-mono text-xs whitespace-pre-wrap break-all'
// 确认: 实心警示色, 比 "放弃" 重
const CONFIRM_BUTTON = `${BUTTON} border-status-warning bg-status-warning font-medium text-surface-0`

const nameOf = (action: Action) => (action.op === 'publish' ? action.topic : action.name)

/** 服务或动作: 调用表单的对象 */
export type CallTarget = { op: 'call' | 'sendGoal'; name: string; type: string }

export function useOperations(operations: Operations) {
  return useSyncExternalStore(operations.subscribe, operations.getState)
}

/**
 * 点选工具: 选中且有看得见的俯视地图 (`mapView` 为其 id) 时, 在它上面点选, 同时只留地图相关的图层: 这个视图里本来选着的
 * 地图类话题 (`shownMapTopics`), 没有时才用全部地图类话题. 不用全部: 代价地图的各层也是栅格, 有的不在地图系里
 * (如 Nav2 局部代价地图的静态层, 按 odom 系发整张图), 画出来是一张错位的图. Esc 退出.
 * `topics` 为各工具发到的话题. 话题与确认卡浮在地图上: 地图看不见时确认卡也不在, 不会对着看不见的目标确认
 */
export function usePicking(
  operations: Operations,
  mapView: string | undefined,
  shownMapTopics: string[],
  topics: Record<PickTool, string>,
  onTopicsChange: (topics: Record<PickTool, string>) => void,
) {
  const { tool, draft, issue } = useOperations(operations)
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
      overlay: (
        <section
          aria-label={PICK_TOOLS[pickTool].label}
          className="flex w-96 max-w-full flex-col gap-1.5 rounded-md border border-line-strong bg-surface-1 p-2 text-xs shadow-[var(--floating-shadow)]"
        >
          <div className="flex items-center gap-2">
            <span className="shrink-0 font-medium text-foreground">{PICK_TOOLS[pickTool].label}</span>
            <input
              aria-label="发到的话题"
              className={`${INPUT} min-w-0 flex-1`}
              value={topics[pickTool]}
              onChange={(event) => {
                operations.discard()
                onTopicsChange({ ...topics, [pickTool]: event.target.value })
              }}
            />
            <CloseButton label={`退出${PICK_TOOLS[pickTool].label}`} onClick={() => operations.selectTool(null)} />
          </div>
          {issue && (
            <p role="alert" className="text-status-danger">
              {issue}
            </p>
          )}
          {draft && <Confirmation draft={draft} operations={operations} />}
        </section>
      ),
    }
  }, [operations, pickTool, viewId, draft, issue, topics, onTopicsChange])
}

function CloseButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      aria-label={label}
      className="press shrink-0 rounded-sm p-0.5 text-foreground-tertiary hover:bg-surface-hover hover:text-foreground"
      onClick={onClick}
    >
      <X aria-hidden className="size-4" />
    </button>
  )
}

/** 工具按钮, 没停下的 goal, 记录入口 */
export function OperationBar({
  operations,
  hasMap,
  isRecordsOpen,
  onToggleRecords,
}: {
  operations: Operations
  hasMap: boolean
  isRecordsOpen: boolean
  onToggleRecords: () => void
}) {
  const { tool, isConnected, activities } = useOperations(operations)
  const goals = activities.filter(({ isActive, action }) => isActive && action.op === 'sendGoal')
  return (
    <>
      {TOOLS.map(([id, label]) => (
        <button
          key={id}
          type="button"
          aria-pressed={tool === id}
          disabled={!isConnected}
          className={`${BUTTON} ${tool === id ? 'border-primary bg-primary text-primary-foreground' : 'border-line-strong text-foreground hover:bg-surface-hover'}`}
          onClick={() => operations.selectTool(id)}
        >
          {label}
        </button>
      ))}
      {/* 点选工具开着却看不见地图: 浮在地图上的东西都看不到, 在这里说一声 */}
      {(tool === 'goal' || tool === 'initialPose' || tool === 'editMap') && !hasMap && (
        <span role="status" className="text-status-warning">
          地图视图没打开或在后面的标签页
        </span>
      )}
      {goals.map(({ id, action, status }) => (
        <span key={id} className="flex items-center gap-2 rounded-sm border border-status-warning px-2 py-0.5">
          <span className="font-mono">{nameOf(action)}</span>
          {status}
          <button
            type="button"
            className={`${BUTTON} border-status-danger text-status-danger`}
            onClick={() => operations.cancelGoal(id)}
          >
            取消
          </button>
        </span>
      ))}
      {activities.length > 0 && (
        <button
          type="button"
          aria-pressed={isRecordsOpen}
          aria-label={`记录 (${activities.length} 条)`}
          className={`${BUTTON} flex items-center gap-1 ${isRecordsOpen ? 'border-primary bg-primary text-primary-foreground' : 'border-line-strong text-foreground hover:bg-surface-hover'}`}
          onClick={onToggleRecords}
        >
          <History aria-hidden className="size-3.5" />
          <span className="tabular-nums">{activities.length}</span>
        </button>
      )}
    </>
  )
}

/** 新记录或记录状态变化时在右下角提示几秒 (抽屉里正列着记录时不提示) */
export function ActivityToast({ operations, isRecordsOpen }: { operations: Operations; isRecordsOpen: boolean }) {
  const { activities, tool } = useOperations(operations)
  const isListed = isRecordsOpen || tool === 'call'
  const newest = activities[0]
  const [shown, setShown] = useState<Activity | null>(null)
  useEffect(() => {
    if (!newest || isListed) return
    setShown(newest)
    const timer = setTimeout(() => setShown(null), TOAST_MS)
    return () => clearTimeout(timer)
  }, [newest, isListed])
  if (!shown || isListed) return null
  return (
    <p
      role="status"
      className="pointer-events-none absolute right-3 bottom-3 z-30 max-w-sm rounded-md border border-line-strong bg-surface-1 px-3 py-2 text-xs shadow-[var(--floating-shadow)]"
    >
      <span className="font-mono">
        {OP_TEXT[shown.action.op]} {nameOf(shown.action)}
      </span>
      <br />
      <span className={shown.isProblem ? 'text-status-danger' : 'text-foreground'}>{shown.status}</span>
    </p>
  )
}

/**
 * 面板区右侧的浮层抽屉: 调服务与动作 (`callTarget`), 编辑地图, 记录. 盖在面板上, 不挤动布局; 右上角关掉, Esc 也关.
 * 关掉只是收起: 进行中的 goal 在顶上照样能取消, 记录从顶上的记录按钮再打开
 */
export function OperationDrawer({
  operations,
  callTarget,
  isRecordsOpen,
  onClose,
  mapEditor,
}: {
  operations: Operations
  callTarget: CallTarget | null
  isRecordsOpen: boolean
  onClose: () => void
  /** 编辑地图的面板, 选了这个工具才显示 */
  mapEditor: ReactNode
}) {
  const { tool, draft, issue, activities } = useOperations(operations)
  const isCall = tool === 'call' && callTarget !== null
  const isOpen = isCall || tool === 'editMap' || isRecordsOpen
  const close = () => {
    if (tool === 'call' || tool === 'editMap') operations.selectTool(null)
    onClose()
  }
  const closeRef = useRef(close)
  closeRef.current = close
  useEffect(() => {
    if (!isOpen) return
    // 有等确认的内容时 Esc 归确认卡 (放弃), 不关抽屉
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !operations.getState().draft) closeRef.current()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [isOpen, operations])
  if (!isOpen) return null
  const title = isCall ? `${callTarget.op === 'call' ? '调服务' : '发 goal'}` : tool === 'editMap' ? '编辑地图' : '记录'
  return (
    <aside
      aria-label={title}
      className="absolute top-0 right-0 bottom-0 z-20 flex w-96 max-w-full flex-col border-l border-line-strong bg-surface-1 text-xs shadow-[var(--floating-shadow)]"
    >
      <header className="flex items-center gap-2 border-b border-line px-3 py-2">
        <h2 className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">
          {title}
          {isCall && <span className="ml-2 font-mono font-normal">{callTarget.name}</span>}
        </h2>
        <CloseButton label={`关闭${title}`} onClick={close} />
      </header>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-auto p-3">
        {isCall && <CallForm key={`${callTarget.op} ${callTarget.name} ${callTarget.type}`} target={callTarget} operations={operations} />}
        {tool === 'editMap' && mapEditor}
        {issue && tool !== 'goal' && tool !== 'initialPose' && (
          <p role="alert" className="text-status-danger">
            {issue}
          </p>
        )}
        {draft && (tool === 'call' || tool === 'editMap') && <Confirmation draft={draft} operations={operations} />}
        {activities.length > 0 && (isRecordsOpen || isCall) && <Activities activities={activities} operations={operations} />}
      </div>
    </aside>
  )
}

/** 确认卡: Enter 确认, Esc 放弃 (输入框里打字时不算) */
function Confirmation({ draft, operations }: { draft: Draft; operations: Operations }) {
  const { action, pose, isReady, summary } = draft
  useEffect(() => {
    if (!isReady) return
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null
      if (target && ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName)) return
      if (event.key === 'Enter') operations.confirm(draft)
      else if (event.key === 'Escape') operations.discard()
      else return
      // 先于点选与抽屉的 Esc
      event.preventDefault()
      event.stopImmediatePropagation()
    }
    window.addEventListener('keydown', onKey, { capture: true })
    return () => window.removeEventListener('keydown', onKey, { capture: true })
  }, [draft, isReady, operations])
  if (!isReady) return <p className="text-foreground-secondary">正在检查内容</p>
  const buttons = (
    <div className="flex shrink-0 gap-2">
      <button type="button" className={CONFIRM_BUTTON} onClick={() => operations.confirm(draft)}>
        {OP_TEXT[action.op]}
      </button>
      <button type="button" className={`${BUTTON} border-line-strong hover:bg-surface-hover`} onClick={operations.discard}>
        放弃
      </button>
    </div>
  )
  // 点选的位姿: 话题与类型已在上面, 一行写出位姿, 紧挨着确认
  if (pose)
    return (
      <section aria-label="确认" className="flex items-center gap-3 rounded-md border border-status-warning px-2 py-1.5">
        <span className="min-w-0 flex-1 font-mono tabular-nums text-foreground">
          {pose.x.toFixed(3)}, {pose.y.toFixed(3)} m · {((pose.yaw * 180) / Math.PI).toFixed(1)}°
          <span className="ml-2 text-foreground-tertiary">{pose.frame}</span>
        </span>
        {buttons}
      </section>
    )
  return (
    <section aria-label="确认" className="flex flex-col gap-1.5 rounded-md border border-status-warning p-2">
      <p className="font-mono break-all text-foreground">
        {nameOf(action)}
        <span className="ml-2 text-foreground-tertiary">{action.type}</span>
      </p>
      {action.op === 'call' && <p className="text-foreground-secondary">超时 {action.timeoutSec} s</p>}
      {summary ? (
        <ul className="list-inside list-disc">
          {summary.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      ) : (
        <pre className={`${CONTENT} max-h-60`}>{action.json}</pre>
      )}
      {buttons}
    </section>
  )
}

function Activities({ activities, operations }: { activities: Activity[]; operations: Operations }) {
  return (
    <section aria-label="记录" className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <h3 className="flex-1 font-medium text-foreground">记录</h3>
        <button type="button" className={`${BUTTON} border-line hover:bg-surface-hover`} onClick={operations.clearFinished}>
          清除已结束的
        </button>
      </div>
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

/** 一个服务或动作的调用表单: 取到模板后改 JSON, 交去确认 */
function CallForm({ target, operations }: { target: CallTarget; operations: Operations }) {
  // 没取到模板时为null; 取不到时原因由抽屉里的错误提示写出
  const [json, setJson] = useState<string | null>(null)
  const [isFailed, setFailed] = useState(false)
  const [timeoutSec, setTimeoutSec] = useState(DEFAULT_CALL_TIMEOUT_SEC)

  useEffect(() => {
    let isCurrent = true
    operations.fill(contentType(target), '{}').then(
      (template) => {
        if (isCurrent) setJson(template)
      },
      (reason: Error) => {
        if (!isCurrent) return
        setFailed(true)
        operations.fail(reason.message)
      },
    )
    return () => {
      isCurrent = false
    }
  }, [operations, target])

  return (
    <section className="flex flex-col gap-2">
      <p className="font-mono break-all text-foreground-tertiary">{target.type}</p>
      {json === null ? (
        !isFailed && <p className="text-foreground-secondary">正在取模板</p>
      ) : (
        <>
          <textarea
            aria-label="内容 (JSON)"
            spellCheck={false}
            rows={10}
            className={`${INPUT} text-xs`}
            value={json}
            onChange={(event) => {
              operations.discard()
              setJson(event.target.value)
            }}
          />
          <div className="flex items-center gap-2">
            {target.op === 'call' && (
              <label className="flex items-center gap-1 text-foreground-secondary">
                超时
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
                s
              </label>
            )}
            <button
              type="button"
              disabled={target.op === 'call' && !(timeoutSec > 0)}
              className={`${BUTTON} ml-auto border-line-strong text-foreground hover:bg-surface-hover`}
              onClick={() => {
                const { op, name, type } = target
                void operations.prepare(op === 'call' ? { op, name, type, json, timeoutSec } : { op, name, type, json })
              }}
            >
              预览并确认
            </button>
          </div>
        </>
      )}
    </section>
  )
}
