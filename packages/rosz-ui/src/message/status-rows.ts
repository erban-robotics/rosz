/**
 * 状态视图的行: 从解码后的`diagnostic_msgs/DiagnosticStatus` (一行) 或`DiagnosticArray` (每个status一行) 拆出等级, 名字和一句话.
 * 其他类型返回null, 由视图退回消息树.
 */

export type StatusLevel = 'ok' | 'warn' | 'error' | 'stale'
export type StatusRow = { level: StatusLevel; name: string; message: string }

export const DIAGNOSTIC_STATUS_TYPE = 'diagnostic_msgs/msg/DiagnosticStatus'
export const DIAGNOSTIC_ARRAY_TYPE = 'diagnostic_msgs/msg/DiagnosticArray'

// DiagnosticStatus的level: OK=0, WARN=1, ERROR=2, STALE=3
const LEVELS: readonly StatusLevel[] = ['ok', 'warn', 'error', 'stale']

function toRow(status: Record<string, unknown>): StatusRow {
  const level = Number(status.level)
  return {
    // 不认识的等级按错误显示, 不当成正常
    level: LEVELS[level] ?? 'error',
    name: typeof status.name === 'string' ? status.name : '',
    message: typeof status.message === 'string' ? status.message : '',
  }
}

export function statusRows(type: string, tree: Record<string, unknown>): StatusRow[] | null {
  if (type === DIAGNOSTIC_STATUS_TYPE) return [toRow(tree)]
  if (type === DIAGNOSTIC_ARRAY_TYPE && Array.isArray(tree.status))
    return tree.status.map((status) => toRow(status as Record<string, unknown>))
  return null
}
