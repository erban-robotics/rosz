/**
 * 左栏的服务与动作树: 在线的服务与动作按命名空间折叠, 样式同话题树 (rosz-ui 的 `NamespaceTree`). 显示这一页时每隔几秒
 * 向后端要一次清单. 每个节点都有的参数服务 (`describe_parameters` 等) 默认藏起, 底部开关显示. 点一项在右侧抽屉里调用.
 */
import { NamespaceTree } from '@erban-robotics/rosz-ui'
import { useEffect, useMemo, useState } from 'react'
import type { CallTarget } from './operate'
import type { Operations } from './operations'

// 清单刷新间隔 (毫秒): 节点上下线不频繁
const REFRESH_MS = 3000
// rclcpp / rclpy 节点自带的参数服务与类型描述服务
const PARAMETER_SERVICES = [
  'describe_parameters',
  'get_parameter_types',
  'get_parameters',
  'get_type_description',
  'list_parameters',
  'set_parameters',
  'set_parameters_atomically',
]

type Listed = { name: string; types: string[] }[]
type Item = CallTarget & { id: string }

export function isParameterService({ op, name }: CallTarget) {
  return op === 'call' && PARAMETER_SERVICES.includes(name.slice(name.lastIndexOf('/') + 1))
}

export function targetId({ op, name, type }: CallTarget) {
  return `${op} ${name} ${type}`
}

/** 在线的服务与动作, 每隔几秒刷新; 失败的原因交给 `operations.fail` */
export function useCallTargets(operations: Operations, isActive: boolean) {
  const [targets, setTargets] = useState<CallTarget[]>([])
  useEffect(() => {
    if (!isActive) return
    let isCurrent = true
    const flatten = (op: CallTarget['op'], listed: unknown) =>
      (listed as Listed).flatMap(({ name, types }) => types.map((type) => ({ op, name, type })))
    const refresh = () =>
      operations.query({ op: 'listTargets' }).then(
        ({ services, actions }) => {
          if (isCurrent) setTargets([...flatten('sendGoal', actions), ...flatten('call', services)])
        },
        (reason: Error) => operations.fail(reason.message),
      )
    void refresh()
    const timer = setInterval(refresh, REFRESH_MS)
    return () => {
      isCurrent = false
      clearInterval(timer)
    }
  }, [operations, isActive])
  return targets
}

export function ServiceTree({
  targets,
  selected,
  onSelect,
}: {
  targets: CallTarget[]
  selected: CallTarget | null
  onSelect: (target: CallTarget) => void
}) {
  const [showParameters, setShowParameters] = useState(false)
  const items = useMemo<Item[]>(
    () => targets.filter((target) => showParameters || !isParameterService(target)).map((target) => ({ ...target, id: targetId(target) })),
    [targets, showParameters],
  )
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1">
      {items.length === 0 ? (
        <p className="flex-1 text-xs text-muted-foreground">没有在线的服务与动作</p>
      ) : (
        <NamespaceTree
          items={items}
          label="服务与动作"
          selected={selected ? [targetId(selected)] : []}
          onSelect={onSelect}
          className="min-h-0 flex-1 overflow-auto"
          renderContent={(item, isSelected) => (
            <span className={`min-w-0 truncate font-mono ${isSelected ? 'text-foreground-secondary' : 'text-foreground-tertiary'}`}>
              {item.type}
            </span>
          )}
        />
      )}
      <label className="flex shrink-0 items-center gap-1.5 text-xs text-foreground-secondary">
        <input type="checkbox" checked={showParameters} onChange={(event) => setShowParameters(event.target.checked)} />
        参数服务
      </label>
    </div>
  )
}
