/**
 * rosz 查看器: 左侧常驻话题树 (按命名空间折叠), 右侧面板区 (rosz-ui 视图组装, 实时模式) 与其下的曲线区.
 * 点话题树里的图像话题即加进 (再点即移出) 图像面板, 多路并排; 3D 能画的话题 (TF, 点云, 栅格, 路径, 位姿等) 行尾有各 3D 与地图
 * 视图的按钮, 点行等于点其中亮边的 (见 targets.tsx), 其中路径, 多边形与位姿可再点 "数值" 加进消息树面板;
 * 点其余话题加进消息树面板. 消息树面板里能解的话题另在曲线区列出数值字段.
 * 面板要看哪些话题, 适配器就订阅哪些 (见 layout.ts, adapter.ts). Ctrl+K 按名或类型搜话题 (见 search.tsx).
 * 顶上一行是操作工具 (点选目标与初始位姿, 调服务与动作, 编辑地图), 用到时右侧出操作栏 (见 operate.tsx 与 map-editor.tsx).
 * 面板排布与曲线所选字段本机记住. 处理不过来丢了小消息或 MarkerArray 时顶上提示累计条数 (见 drops.ts).
 */
import { Component, type ReactNode, StrictMode, useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import {
  type ChannelInfo,
  ChannelList,
  HintProvider,
  isMapChannel,
  type Playback,
  sceneKindOf,
  useCatalog,
  useLivePlayback,
  ViewComposition,
} from '@erban-robotics/rosz-ui'
import { connect, type ConnectionStatus, type Viewer } from './adapter'
import { Curves } from './curves'
import { useDrops } from './drops'
import { useFocus } from './focus'
import {
  DEFAULT_LAYOUT,
  LAYOUT_SCOPE,
  pickDefaultImages,
  toggleSceneTopic,
  toggleTopic,
  useBoundTopics,
  useLayoutEpoch,
  useSceneTargets,
} from './layout'
import { MapEditorPanel, useMapEditing } from './map-editor'
import { OperationBar, OperationPanel, usePicking } from './operate'
import { PICK_TOOLS } from './poses'
import { defaultTarget } from './scene'
import { TopicSearch } from './search'
import { applyStartupLayout, readSaveService } from './startup'
import { TargetButtons } from './targets'
import './style.css'

const STATUS_TEXT: Record<ConnectionStatus, string> = {
  connecting: '连接后端中',
  open: '',
  closed: '与后端的连接已断开 (rosz view 已退出?), 重新运行后刷新页面',
}
// 首个图像话题出现后等这么久再挑默认的几路, 等目录到齐
const PICK_DELAY_MS = 1000

// 丢帧提示里最多列几路
const DROP_TOPICS_SHOWN = 3

function DropNotice({ viewer }: { viewer: Viewer }) {
  const drops = useDrops(viewer.drops)
  if (drops.size === 0) return null
  const entries = [...drops].sort((first, second) => second[1] - first[1])
  const listed = entries.slice(0, DROP_TOPICS_SHOWN).map(([topic, count]) => `${topic} ${count} 条`)
  if (entries.length > DROP_TOPICS_SHOWN) listed.push(`另 ${entries.length - DROP_TOPICS_SHOWN} 路`)
  return (
    <p className="bg-surface-2 px-2 py-1 text-xs text-status-warning">
      前端处理不过来, 已丢 (累计): {listed.join(', ')}
    </p>
  )
}

/** 面板出错只在面板区提示, 不让整页白屏 (拿不到 WebGL 由 rosz-ui 的 3D 场景自己在面板内提示, 这里兜住其余渲染错误); 改选话题后重试 */
class PanelBoundary extends Component<{ resetKey: string; children: ReactNode }, { error?: Error; resetKey: string }> {
  state: { error?: Error; resetKey: string } = { resetKey: this.props.resetKey }
  static getDerivedStateFromError(error: Error) {
    return { error }
  }
  static getDerivedStateFromProps(props: { resetKey: string }, state: { resetKey: string }) {
    return props.resetKey === state.resetKey ? null : { error: undefined, resetKey: props.resetKey }
  }
  render() {
    if (!this.state.error) return this.props.children
    return <p className="p-2 text-xs text-status-warning">面板无法显示: {this.state.error.message}</p>
  }
}

const DEFAULT_PICK_TOPICS = { goal: PICK_TOOLS.goal.topic, initialPose: PICK_TOOLS.initialPose.topic }

function Workspace({ viewer }: { viewer: Viewer }) {
  const { dataSource, operations, layout } = viewer
  const epoch = useLayoutEpoch()
  const playback: Playback = useLivePlayback(dataSource)
  const catalog = useCatalog(dataSource.state)
  const bound = useBoundTopics()
  const hasImage = catalog.some((channel) => channel.kind === 'image')
  const canPickImages = hasImage && viewer.layout === null
  useEffect(() => {
    if (!canPickImages) return
    const timer = setTimeout(() => pickDefaultImages(dataSource.state.catalog()), PICK_DELAY_MS)
    return () => clearTimeout(timer)
  }, [canPickImages, dataSource])
  const focus = useFocus()
  const targets = useSceneTargets(catalog, focus)
  const mapView = targets.find((target) => target.isTopView && target.isVisible)?.id
  const [pickTopics, setPickTopics] = useState(DEFAULT_PICK_TOPICS)
  const mapTopics = targets.find((target) => target.id === mapView)?.topics ?? []
  const shownMapTopics = catalog.filter((channel) => mapTopics.includes(channel.name) && isMapChannel(channel)).map((channel) => channel.name)
  const posePicking = usePicking(operations, mapView, shownMapTopics, pickTopics)
  const mapEditing = useMapEditing({
    operations,
    state: dataSource.state,
    catalog,
    mapView,
    shownTopics: mapTopics,
    initialService: readSaveService(layout).service,
  })
  const selected = useMemo(
    () => [...bound.images, ...bound.messages, ...targets.flatMap((target) => target.topics)],
    [bound.images, bound.messages, targets],
  )
  const plotted = useMemo(
    () => catalog.filter((channel) => channel.kind === 'message' && !channel.undecodable && bound.messages.includes(channel.name)),
    [catalog, bound.messages],
  )
  // 点话题树与 Ctrl+K 选中同一处理
  const pick = (channel: ChannelInfo) => {
    if (sceneKindOf(channel) === null) return toggleTopic(channel)
    const target = defaultTarget(channel, targets)
    if (target) toggleSceneTopic(target.id, channel, catalog)
  }
  // 3D 能画的: 各视图一个按钮, 其中消息也小的 (路径, 多边形, 位姿) 另有 "数值" 加进消息树与曲线
  const renderAction = (channel: ChannelInfo) => {
    if (sceneKindOf(channel) === null || channel.undecodable) return null
    const isBound = bound.messages.includes(channel.name)
    return (
      <span className="flex gap-1">
        {channel.kind === 'message' && (
          <button
            type="button"
            aria-pressed={isBound}
            aria-label={`在消息树看${channel.name}`}
            className={`rounded-sm border px-1 text-[11px] ${isBound ? 'border-line-strong text-foreground' : 'border-line'}`}
            onClick={() => toggleTopic(channel)}
          >
            数值
          </button>
        )}
        <TargetButtons channel={channel} targets={targets} catalog={catalog} />
      </span>
    )
  }
  return (
    <>
      <DropNotice viewer={viewer} />
      <TopicSearch catalog={catalog} selected={selected} onPick={pick} renderAction={renderAction} />
      <OperationBar operations={operations} />
      <div className="flex min-h-0 flex-1 gap-2 p-2">
        <div className="flex w-96 shrink-0 flex-col gap-1">
          <p className="text-xs text-muted-foreground">点话题加进面板, 再点移出 · Ctrl+K 搜索</p>
          <p className="text-xs text-muted-foreground">行尾实心按钮为正在画它的视图 (淡色在后面的标签页), 点行等于点亮边的</p>
          <ChannelList
            state={dataSource.state}
            selected={selected}
            onSelect={pick}
            renderAction={renderAction}
            className="min-h-0 flex-1 overflow-auto"
          />
        </div>
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <div className="min-h-0 flex-[3]">
            <PanelBoundary resetKey={selected.join('\n')}>
              <ViewComposition
                key={epoch}
                dataSource={dataSource}
                playback={playback}
                scope={LAYOUT_SCOPE}
                layout={DEFAULT_LAYOUT}
                focus={focus}
                posePicking={posePicking}
                gridEditing={mapEditing.gridEditing}
              />
            </PanelBoundary>
          </div>
          {plotted.length > 0 && (
            <div className="min-h-0 flex-[2] overflow-auto">
              <Curves dataSource={dataSource} channels={plotted} />
            </div>
          )}
        </div>
        <OperationPanel
          operations={operations}
          hasMap={mapView !== undefined}
          topics={pickTopics}
          onTopicsChange={setPickTopics}
          mapEditor={<MapEditorPanel editing={mapEditing} hasMap={mapView !== undefined} />}
        />
      </div>
    </>
  )
}

function App() {
  const [viewer, setViewer] = useState<Viewer | null>(null)
  const [status, setStatus] = useState<ConnectionStatus>('connecting')
  const [layoutIssues, setLayoutIssues] = useState<string[]>([])
  useEffect(() => {
    const onReady = (next: Viewer) => {
      if (next.layout !== null) setLayoutIssues(applyStartupLayout(next.layout))
      setViewer(next)
    }
    return connect(onReady, setStatus)
  }, [])
  return (
    <div className="flex h-full flex-col">
      {STATUS_TEXT[status] && (
        <p className={`bg-surface-2 px-2 py-1 text-xs ${status === 'closed' ? 'text-status-danger' : 'text-muted-foreground'}`}>
          {STATUS_TEXT[status]}
        </p>
      )}
      {layoutIssues.length > 0 && (
        <p className="bg-surface-2 px-2 py-1 text-xs text-status-danger">--layout 的默认布局有误, 未采用: {layoutIssues.join('; ')}</p>
      )}
      {viewer && <Workspace viewer={viewer} />}
    </div>
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <HintProvider>
      <App />
    </HintProvider>
  </StrictMode>,
)
