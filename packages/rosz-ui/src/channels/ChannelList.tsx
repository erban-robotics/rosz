import { ChevronRight } from 'lucide-react'
import { type ReactNode, useEffect, useMemo, useState } from 'react'
import { useCatalog } from '../data-source/react'
import type { DataSourceReader } from '../data-source/state'
import type { ChannelInfo } from '../data-source/types'
import { Hint } from '../ui/Hint'

// 频率刷新间隔 (ms): 频率按最近2秒统计, 每秒看一次足够, 不随每条消息重渲
const FREQUENCY_REFRESH_MS = 1000
// 每层缩进 (px)
const INDENT_PIXELS = 12

// 树上的一项: 按`name`分层, `id`唯一
type Named = { id: string; name: string }
// 命名空间树的一个节点: `path`为从根起的命名空间 (如`/camera/color`), 一个名字可以既是项又是命名空间 (如`/tf`与`/tf/x`)
type TreeNode<Item extends Named = ChannelInfo> = { segment: string; path: string; channel: Item | null; children: TreeNode<Item>[] }

// 按名字的`/`分层; 开头的`/`与连续的`/`不算一层. 同层按名字排, 不按目录到达顺序, 话题上下线时列表不跳
function buildTree<Item extends Named>(channels: Item[]): TreeNode<Item>[] {
  const root: TreeNode<Item> = { segment: '', path: '', channel: null, children: [] }
  for (const channel of channels) {
    let node = root
    for (const segment of channel.name.split('/').filter(Boolean)) {
      const path = `${node.path}/${segment}`
      let child = node.children.find((candidate) => candidate.segment === segment)
      if (!child) {
        child = { segment, path, channel: null, children: [] }
        node.children.push(child)
      }
      node = child
    }
    // 名字为空或只有`/`时挂在根下, 以原名显示
    if (node === root) root.children.push({ segment: channel.name, path: channel.id, channel, children: [] })
    else node.channel = channel
  }
  const sort = (nodes: TreeNode<Item>[]) => {
    nodes.sort((first, second) => first.segment.localeCompare(second.segment))
    nodes.forEach((node) => sort(node.children))
  }
  sort(root.children)
  return root.children
}

function formatFrequency(frequency: number | null) {
  return frequency === null ? null : `${frequency.toFixed(1)} Hz`
}

function ItemRow<Item extends Named>({
  node,
  depth,
  isSelected,
  hasChildren,
  isOpen,
  onToggle,
  onSelect,
  content,
  disabledReason,
}: {
  node: TreeNode<Item> & { channel: Item }
  depth: number
  isSelected: boolean
  hasChildren: boolean
  isOpen: boolean
  onToggle: () => void
  onSelect?: (item: Item) => void
  content: ReactNode
  disabledReason?: string | null
}) {
  const item = node.channel
  const row = (
    <div
      role="treeitem"
      aria-selected={isSelected}
      aria-expanded={hasChildren ? isOpen : undefined}
      aria-disabled={disabledReason ? true : undefined}
      tabIndex={0}
      className={`flex cursor-pointer items-baseline gap-1.5 rounded-sm py-0.5 pr-1.5 hover:bg-surface-hover ${isSelected ? 'bg-primary-soft text-foreground' : ''} ${disabledReason ? 'opacity-50' : ''}`}
      style={{ paddingLeft: depth * INDENT_PIXELS }}
      onClick={() => onSelect?.(item)}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          onSelect?.(item)
        }
      }}
    >
      <Toggle isVisible={hasChildren} isOpen={isOpen} onToggle={onToggle} />
      <span className="shrink-0 text-foreground">{node.segment}</span>
      {content}
    </div>
  )
  return disabledReason ? <Hint text={disabledReason}>{row}</Hint> : row
}

// 折叠箭头; 没有子项时占位, 让同层的名字对齐
function Toggle({ isVisible, isOpen, onToggle }: { isVisible: boolean; isOpen: boolean; onToggle: () => void }) {
  if (!isVisible) return <span className="size-3 shrink-0" />
  return (
    <button
      type="button"
      aria-label={isOpen ? '折叠' : '展开'}
      className="shrink-0 self-center text-foreground-tertiary"
      onClick={(event) => {
        // 点箭头只折叠, 不选中所在行
        event.stopPropagation()
        onToggle()
      }}
    >
      <ChevronRight className={`size-3 transition-transform ${isOpen ? 'rotate-90' : ''}`} />
    </button>
  )
}

/**
 * 命名空间树: 按名字的`/`折叠 (默认全展开, 名字不含`/`即平铺). 查看器的话题树与服务树, ADP的图层列表共用.
 * `selected`为项的`id`; `renderContent`给出名字之后的内容 (类型, 行尾操作等), 其中点行尾操作的应自行阻止冒泡;
 * `disabledReason`给出的项整行变灰, 悬停给原因
 */
export function NamespaceTree<Item extends Named>({
  items,
  label,
  selected,
  onSelect,
  renderContent,
  disabledReason,
  className = '',
}: {
  items: Item[]
  label: string
  selected?: string[]
  onSelect?: (item: Item) => void
  renderContent: (item: Item, isSelected: boolean) => ReactNode
  disabledReason?: (item: Item) => string | null | undefined
  className?: string
}) {
  const tree = useMemo(() => buildTree(items), [items])
  // 记折叠的而非展开的: 新上线的命名空间默认展开
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set())
  const selectedIds = new Set(selected)

  const toggle = (path: string) =>
    setCollapsed((previous) => {
      const next = new Set(previous)
      if (!next.delete(path)) next.add(path)
      return next
    })

  const renderNodes = (nodes: TreeNode<Item>[], depth: number): ReactNode =>
    nodes.map((node) => {
      const hasChildren = node.children.length > 0
      const isOpen = !collapsed.has(node.path)
      const children = hasChildren && isOpen && <div role="group">{renderNodes(node.children, depth + 1)}</div>
      if (node.channel) {
        const isSelected = selectedIds.has(node.channel.id)
        return (
          <div key={node.path}>
            <ItemRow
              node={node as TreeNode<Item> & { channel: Item }}
              depth={depth}
              isSelected={isSelected}
              hasChildren={hasChildren}
              isOpen={isOpen}
              onToggle={() => toggle(node.path)}
              onSelect={onSelect}
              content={renderContent(node.channel, isSelected)}
              disabledReason={disabledReason?.(node.channel)}
            />
            {children}
          </div>
        )
      }
      return (
        <div key={node.path}>
          <div
            role="treeitem"
            aria-selected={false}
            aria-expanded={isOpen}
            className="flex cursor-pointer items-baseline gap-1.5 rounded-sm py-0.5 pr-1.5 text-foreground-secondary hover:bg-surface-hover"
            style={{ paddingLeft: depth * INDENT_PIXELS }}
            onClick={() => toggle(node.path)}
          >
            <Toggle isVisible isOpen={isOpen} onToggle={() => toggle(node.path)} />
            <span>{node.segment}</span>
          </div>
          {children}
        </div>
      )
    })

  return (
    <div role="tree" aria-label={label} className={`flex flex-col text-xs ${className}`}>
      {renderNodes(tree, 0)}
    </div>
  )
}

/**
 * 通道列表: 查看器的话题列表与ADP的图层列表共用. 通道目录按名字的`/`折叠成命名空间树, 每项显示名称, 类型, 频率
 * (有样本统计时), 静态标记; 解不了的整行变灰, 悬停给原因. `selected`为通道`id`. `renderAction`给出行尾的操作 (如按钮),
 * 点它不触发`onSelect`.
 */
export function ChannelList({
  state,
  selected,
  onSelect,
  renderAction,
  className = '',
}: {
  state: DataSourceReader
  selected?: string[]
  onSelect?: (channel: ChannelInfo) => void
  renderAction?: (channel: ChannelInfo) => ReactNode
  className?: string
}) {
  const catalog = useCatalog(state)
  const [, setTick] = useState(0)
  useEffect(() => {
    const timer = setInterval(() => setTick((tick) => tick + 1), FREQUENCY_REFRESH_MS)
    return () => clearInterval(timer)
  }, [])
  if (catalog.length === 0) return <p className={`text-xs text-muted-foreground ${className}`}>没有通道</p>
  return (
    <NamespaceTree
      items={catalog}
      label="通道"
      selected={selected}
      onSelect={onSelect}
      className={className}
      disabledReason={(channel) => channel.undecodable && `无法解码: ${channel.undecodable}`}
      renderContent={(channel, isSelected) => {
        const frequency = state.stats(channel.id).frequency
        // 次要文字: 选中行的蓝底上三级灰对比不足, 提一级
        const quiet = isSelected ? 'text-foreground-secondary' : 'text-foreground-tertiary'
        const action = renderAction?.(channel)
        return (
          <>
            {channel.type && (
              <Hint text={channel.type}>
                <span className={`min-w-0 truncate font-mono ${quiet}`}>{channel.type}</span>
              </Hint>
            )}
            <span className={`ml-auto flex shrink-0 items-baseline gap-1.5 ${quiet}`}>
              {/* 状态不是开关: 纯文字, 不画成按钮 */}
              {channel.isStatic && (
                <Hint text="transient_local: 后来的订阅者也收得到最后一条">
                  <span>静态</span>
                </Hint>
              )}
              {frequency !== null && <span className="font-mono tabular-nums">{formatFrequency(frequency)}</span>}
              {action && (
                // 点行尾的操作不选中所在行
                <span onClick={(event) => event.stopPropagation()} onKeyDown={(event) => event.stopPropagation()}>
                  {action}
                </span>
              )}
            </span>
          </>
        )
      }}
    />
  )
}
