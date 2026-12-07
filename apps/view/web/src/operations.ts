/**
 * 写操作 (发布, 调服务, 发 goal) 的状态: 当前工具, 等确认的内容, 发出后的记录. 协议见 apps/view/src/operate.rs.
 *
 * 要发的内容先交后端补全零值并校验, 原样显示, 确认后发的就是它. 消息内容一律是 JSON 文本, 不解析再写出 (会丢 64 位整数的精度).
 * 换工具, 改内容 (`discard`) 或断线时, 没确认的作废, 迟到的补全结果也不再要; 一次确认只发一次. 已发的 goal 随时可以取消.
 */
import type { PlanarPose } from '@erban-robotics/rosz-ui'
import type { PickTool } from './poses'

export type Tool = PickTool | 'call' | 'editMap'

export type Action =
  | { op: 'publish'; topic: string; type: string; json: string; stamp: boolean }
  | { op: 'call'; name: string; type: string; json: string; timeoutSec: number }
  | { op: 'sendGoal'; name: string; type: string; json: string }

/** 应答显示成什么 */
export type Verdict = Pick<Activity, 'isProblem' | 'status' | 'message'>

/**
 * 等确认的内容. 后端补全之后 `isReady` 才为 true; `pose` 为点选的位姿. 内容太长不便逐行看的, 确认时显示 `summary` 代替 JSON;
 * 服务按 `onReply` 判断应答, 没给的不判断
 */
export type Draft = {
  action: Action
  pose: PlanarPose | null
  isReady: boolean
  summary?: string[]
  onReply?: (json: string) => Verdict
}

/** 一次已发出的操作. `isActive` 为没有结论, goal 则为没确认停下 */
export type Activity = {
  id: number
  action: Action
  isActive: boolean
  isProblem: boolean
  status: string
  message?: string
  feedback?: string
  result?: string
  /** 取消的进展 */
  cancel?: string
  onReply?: Draft['onReply']
}

export type OperationsState = {
  isConnected: boolean
  tool: Tool | null
  draft: Draft | null
  /** 没能进到确认的原因 */
  issue: string | null
  /** 新的在前 */
  activities: Activity[]
}

type Message = { op: string; id?: number; [key: string]: unknown }

// 有了结论的记录最多留这么多条, 每段内容最多留这么长
const FINISHED_LIMIT = 20
const TEXT_LIMIT = 20000

const GOAL_STATUS: Record<string, string> = {
  UNKNOWN: '已发出, 等 server 答复接受与否',
  ACCEPTED: '已接受',
  EXECUTING: '已接受, 执行中',
  CANCELING: '正在取消, 还没停下',
  SUCCEEDED: '成功 (SUCCEEDED)',
  CANCELED: '已取消 (CANCELED)',
  ABORTED: '中止 (ABORTED)',
  REJECTED: '被拒绝, 没有执行',
}

const DISCONNECTED: Record<Action['op'], string> = {
  publish: '连接已断开, 结果未知, 可能已发布',
  call: '连接已断开, 结果未知, 请求可能已执行',
  sendGoal: '连接已断开, 后端会取消它但结果未知, 可能仍在执行',
}

/** 只含数字的数组写成一行. 换行只会是排版用的 (字符串里的是转义的), 所以内容不变 */
function foldNumbers(json: string) {
  return json.replace(/\[\n([-+.\deE,\s]+?)\n\s*\]/g, (_, numbers: string) => `[${numbers.trim().replace(/\s+/g, ' ')}]`)
}

function shorten(json: unknown) {
  if (typeof json !== 'string') return undefined
  const text = foldNumbers(json)
  return text.length > TEXT_LIMIT ? `${text.slice(0, TEXT_LIMIT)}\n... (共 ${text.length} 个字符, 只显示前 ${TEXT_LIMIT} 个)` : text
}

/** 操作要填的消息类型 */
export function contentType({ op, type }: Pick<Action, 'op' | 'type'>) {
  return op === 'publish' ? type : `${type}_${op === 'call' ? 'Request' : 'Goal'}`
}

export function createOperations(send: (message: Message) => void) {
  let state: OperationsState = { isConnected: true, tool: null, draft: null, issue: null, activities: [] }
  const listeners = new Set<() => void>()
  let lastId = 0
  const queries = new Map<number, { resolve: (reply: Message) => void; reject: (reason: Error) => void }>()

  const set = (change: Partial<OperationsState>) => {
    state = { ...state, ...change }
    for (const listener of listeners) listener()
  }
  const discard = () => set({ draft: null, issue: null })
  const update = (id: number, change: Partial<Activity>) => {
    let finished = 0
    const activities = state.activities.map((activity) => (activity.id === id ? { ...activity, ...change } : activity))
    set({ activities: activities.filter(({ isActive }) => isActive || (finished += 1) <= FINISHED_LIMIT) })
  }

  /** 不改变机器人的查询 (`listTargets` `fillMessage`) */
  const query = (message: Message) =>
    new Promise<Message>((resolve, reject) => {
      if (!state.isConnected) return reject(new Error('与后端的连接已断开'))
      lastId += 1
      queries.set(lastId, { resolve, reject })
      send({ ...message, id: lastId })
    })
  const fill = async (type: string, json: string) => foldNumbers((await query({ op: 'fillMessage', type, json })).json as string)

  const onReply = (id: number, reply: Message) => {
    const waiting = queries.get(id)
    if (waiting) {
      queries.delete(id)
      if (reply.op === 'reply') waiting.resolve(reply)
      else waiting.reject(new Error(reply.message as string))
      return
    }
    if (reply.op === 'failed') {
      const status = reply.isUnknown ? '结果未知, 请求可能已执行' : '没有发出'
      update(id, { isActive: false, isProblem: true, status, message: reply.message as string })
    } else if (typeof reply.subscriptions === 'number')
      update(id, { isActive: false, status: `已发布, 有 ${reply.subscriptions} 个订阅者` })
    else {
      const verdict = state.activities.find((activity) => activity.id === id)?.onReply?.(reply.json as string)
      update(id, { isActive: false, status: '已应答', result: verdict ? undefined : shorten(reply.json), ...verdict })
    }
  }

  return {
    getState: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => void listeners.delete(listener)
    },
    query,
    fill,
    discard,
    /** 打开某个工具 (已开着就不动); 换工具时作废等确认的内容 */
    openTool(tool: Tool) {
      if (!state.isConnected || state.tool === tool) return
      discard()
      set({ tool })
    },
    /** 选工具, 再选一次即退出 */
    selectTool(tool: Tool | null) {
      if (!state.isConnected) return
      discard()
      set({ tool: state.tool === tool ? null : tool })
    },
    fail(issue: string) {
      set({ draft: null, issue })
    },
    /** 补全内容, 等人确认 */
    async prepare(action: Action, pose: PlanarPose | null = null) {
      const draft: Draft = { action, pose, isReady: false }
      set({ draft, issue: null })
      try {
        const json = await fill(contentType(action), action.json)
        if (state.draft === draft) set({ draft: { action: { ...action, json }, pose, isReady: true } })
      } catch (reason) {
        if (state.draft === draft) set({ draft: null, issue: (reason as Error).message })
      }
    },
    /** 已经核对过的服务请求, 等人确认 */
    prepareCall(action: Extract<Action, { op: 'call' }>, summary: string[], onReply: NonNullable<Draft['onReply']>) {
      set({ draft: { action, pose: null, isReady: true, summary, onReply }, issue: null })
    },
    /** 发出等确认的内容 (须是人看到的那一份). 点选发完即退出 */
    confirm(draft: Draft) {
      if (state.draft !== draft || !draft.isReady) return
      lastId += 1
      const { action, onReply } = draft
      const activity: Activity = { id: lastId, action, isActive: true, isProblem: false, status: '已发出, 等答复', onReply }
      const tool = state.tool === 'call' || state.tool === 'editMap' ? state.tool : null
      set({ draft: null, tool, activities: [activity, ...state.activities] })
      send({ ...action, id: activity.id })
    },
    cancelGoal(id: number) {
      update(id, { cancel: '已请求取消' })
      send({ op: 'cancelGoal', id })
    },
    clearFinished() {
      set({ activities: state.activities.filter(({ isActive }) => isActive) })
    },
    /** 处理后端的回应, 别的帧不理会 */
    receive(message: Message) {
      const { op, id } = message
      if (id === undefined) return
      if (op === 'reply' || op === 'failed') return onReply(id, message)
      const feedback = message.feedback ? { feedback: shorten(message.feedback) } : {}
      const status = GOAL_STATUS[message.status as string]
      if (op === 'goalUpdate') update(id, { status, ...feedback })
      else if (op === 'goalCancel') update(id, { cancel: message.message as string })
      else if (op === 'goalEnd')
        update(id, {
          ...feedback,
          isActive: !message.isSettled,
          isProblem: message.status !== 'SUCCEEDED',
          status: message.isSettled ? status : '没有得到终态, 可能仍在执行',
          message: (message.message as string | null) ?? undefined,
          result: shorten(message.result),
        })
    },
    disconnect() {
      for (const { reject } of queries.values()) reject(new Error('与后端的连接已断开'))
      queries.clear()
      const activities = state.activities.map((activity) =>
        activity.isActive ? { ...activity, isActive: false, isProblem: true, status: DISCONNECTED[activity.action.op] } : activity,
      )
      set({ isConnected: false, tool: null, draft: null, issue: null, activities })
    },
  }
}

export type Operations = ReturnType<typeof createOperations>
