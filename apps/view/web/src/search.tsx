/**
 * Ctrl+K (macOS 为 Cmd+K) 搜索话题与服务, 动作: 按名与类型查, 空格分开的几个词都要命中 (名或类型里含, 不分大小写).
 * 上下键选, Enter 即同点左栏 (话题加进面板或移出, 服务与动作在右侧打开调用), Esc 关. 话题行尾的按钮与话题树相同,
 * 点它不关搜索. 参数服务不列 (同服务树的默认). rosz-ui 没有命令面板组件, 先在查看器里写.
 */
import type { ChannelInfo } from '@erban-robotics/rosz-ui'
import { type ReactNode, useEffect, useMemo, useRef, useState } from 'react'
import type { CallTarget } from './operate'
import type { Operations } from './operations'
import { isParameterService, targetId, useCallTargets } from './services'

type Result = { kind: 'topic'; channel: ChannelInfo } | { kind: 'call'; target: CallTarget }

// 列出的结果上限: 话题再多也只渲染这么些, 再多就该多打几个字
const MAX_RESULTS = 50

function matches(channel: { name: string; type?: string | null }, terms: string[]) {
  const haystack = `${channel.name}\n${channel.type ?? ''}`.toLowerCase()
  return terms.every((term) => haystack.includes(term))
}

export function TopicSearch({
  catalog,
  selected,
  onPick,
  renderAction,
  operations,
  onPickCall,
}: {
  catalog: ChannelInfo[]
  selected: string[]
  onPick: (channel: ChannelInfo) => void
  renderAction: (channel: ChannelInfo) => ReactNode
  operations: Operations
  onPickCall: (target: CallTarget) => void
}) {
  const [isOpen, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const listRef = useRef<HTMLUListElement>(null)

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        setOpen((open) => !open)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  const callTargets = useCallTargets(operations, isOpen)
  const results = useMemo<Result[]>(() => {
    const terms = query.toLowerCase().split(/\s+/).filter(Boolean)
    const byName = (first: { name: string }, second: { name: string }) => first.name.localeCompare(second.name)
    const topics = catalog.filter((channel) => matches(channel, terms)).sort(byName)
    const calls = callTargets.filter((target) => !isParameterService(target) && matches(target, terms)).sort(byName)
    return [
      ...topics.map((channel) => ({ kind: 'topic' as const, channel })),
      ...calls.map((target) => ({ kind: 'call' as const, target })),
    ].slice(0, MAX_RESULTS)
  }, [catalog, callTargets, query])

  useEffect(() => setActive(0), [query])
  useEffect(() => {
    listRef.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' })
  }, [active])

  if (!isOpen) return null
  const close = () => {
    setOpen(false)
    setQuery('')
  }
  const pick = (result: Result | undefined) => {
    if (!result) return
    if (result.kind === 'topic') onPick(result.channel)
    else onPickCall(result.target)
    close()
  }
  return (
    <div className="fixed inset-0 z-50 flex items-start justify-center bg-black/40 pt-[15vh]" onMouseDown={close}>
      <div
        role="dialog"
        aria-label="搜索"
        className="flex max-h-[60vh] w-[36rem] flex-col overflow-hidden rounded-md border border-line-strong bg-surface-1 shadow-lg"
        onMouseDown={(event) => event.stopPropagation()}
      >
        <input
          autoFocus
          role="combobox"
          aria-expanded
          aria-controls="topic-search-results"
          placeholder="话题, 服务, 动作的名字或类型"
          className="border-b border-line bg-transparent px-3 py-2 text-sm text-foreground outline-none"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Escape') close()
            else if (event.key === 'ArrowDown') setActive((index) => Math.min(index + 1, results.length - 1))
            else if (event.key === 'ArrowUp') setActive((index) => Math.max(index - 1, 0))
            else if (event.key === 'Enter') pick(results[active])
            else return
            event.preventDefault()
          }}
        />
        <ul id="topic-search-results" role="listbox" ref={listRef} className="min-h-0 flex-1 overflow-auto py-1 text-xs">
          {results.length === 0 && <li className="px-3 py-2 text-muted-foreground">没有匹配的</li>}
          {results.map((result, index) => {
            const isActive = index === active
            const row = `flex cursor-pointer items-baseline gap-2 px-3 py-1 ${isActive ? 'bg-surface-hover' : ''}`
            if (result.kind === 'call') {
              const { target } = result
              return (
                <li
                  key={targetId(target)}
                  role="option"
                  aria-selected={isActive}
                  className={row}
                  onMouseEnter={() => setActive(index)}
                  onClick={() => pick(result)}
                >
                  <span className="font-mono text-foreground">{target.name}</span>
                  <span className="truncate font-mono text-foreground-tertiary">{target.type}</span>
                </li>
              )
            }
            const { channel } = result
            return (
              <li
                key={channel.id}
                role="option"
                aria-selected={isActive}
                aria-disabled={channel.undecodable ? true : undefined}
                className={`${row} ${channel.undecodable ? 'opacity-50' : ''}`}
                onMouseEnter={() => setActive(index)}
                onClick={() => pick(result)}
              >
                <span className="font-mono text-foreground">{channel.name}</span>
                <span className="truncate font-mono text-foreground-tertiary">{channel.type}</span>
                <span className="ml-auto shrink-0" onClick={(event) => event.stopPropagation()}>
                  {renderAction(channel) ??
                    (selected.includes(channel.name) && <span className="text-foreground-secondary">已加</span>)}
                </span>
              </li>
            )
          })}
        </ul>
      </div>
    </div>
  )
}
