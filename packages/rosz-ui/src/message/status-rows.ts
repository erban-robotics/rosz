/**
 * 状态视图的行: 从解码后的`diagnostic_msgs/DiagnosticStatus` (一行) 或`DiagnosticArray` (每个status一行) 拆出等级, 名字和一句话.
 * 每行带上`hardware_id`与`values`键值, 视图展开时列出, 不藏信息. 其他类型返回null, 由视图退回消息树.
 */

export type StatusLevel = 'ok' | 'warn' | 'error' | 'stale'
export type StatusRow = {
  level: StatusLevel
  name: string
  message: string
  hardwareId: string
  values: { key: string; value: string }[]
}

export const DIAGNOSTIC_STATUS_TYPE = 'diagnostic_msgs/msg/DiagnosticStatus'
export const DIAGNOSTIC_ARRAY_TYPE = 'diagnostic_msgs/msg/DiagnosticArray'

// DiagnosticStatus的level: OK=0, WARN=1, ERROR=2, STALE=3
const LEVELS: readonly StatusLevel[] = ['ok', 'warn', 'error', 'stale']

const text = (value: unknown) => (typeof value === 'string' ? value : '')

function toRow(status: Record<string, unknown>): StatusRow {
  const level = Number(status.level)
  const values = Array.isArray(status.values) ? (status.values as Record<string, unknown>[]) : []
  return {
    // 不认识的等级按错误显示, 不当成正常
    level: LEVELS[level] ?? 'error',
    name: text(status.name),
    message: text(status.message),
    hardwareId: text(status.hardware_id),
    values: values.map((pair) => ({ key: text(pair.key), value: text(pair.value) })),
  }
}

/** 状态视图能按行写的类型 */
export function isStatusType(type: string | null | undefined) {
  return type === DIAGNOSTIC_STATUS_TYPE || type === DIAGNOSTIC_ARRAY_TYPE
}

export function statusRows(type: string, tree: Record<string, unknown>): StatusRow[] | null {
  if (type === DIAGNOSTIC_STATUS_TYPE) return [toRow(tree)]
  if (type === DIAGNOSTIC_ARRAY_TYPE && Array.isArray(tree.status))
    return tree.status.map((status) => toRow(status as Record<string, unknown>))
  return null
}
