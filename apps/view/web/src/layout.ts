/**
 * 查看器的面板布局与 "点话题加进面板".
 *
 * 默认布局有四个视图: 图像, 消息树, 以及右侧一栏里叠成标签页的 3D (在前) 与地图 (俯视). 图像与消息树的第一条绑定是关着的 "全部"
 * (点它的图层开关即看该类全部话题), 其后每条按话题名绑一路; 3D 默认为全部 TF, 地图默认为全部地图相关的话题 (按类型, 见 rosz-ui
 * 的 `isMapChannel`), 增删时按需换成按名. 同一话题可同时在几个视图里, 适配器只订阅一份; 藏在后面的标签页不订阅.
 * 点话题树即在对应视图里增删这一路: 直接改 rosz-ui 的本地布局 (`useLayoutStore`, 与面板上的
 * 图层开关同一份, 存 localStorage, 下次打开仍在), 不动布局树, 人拖过的面板不复位. rosz-ui 没有 "往视图加绑定" 的对外入口,
 * 这里按它的约定 (本地布局叠在默认布局的序列化 `base` 上) 写; 包里有了入口后改用.
 *
 * 首次打开 (本地还没有布局) 时自动选一路彩色与一路深度, 不一下订阅全部图像; 后端给了默认布局 (`--layout`, 见 startup.ts) 则用它.
 * 它只作为本地布局存下, 不换掉 `base`: 换了 `base`, 人以前存的布局就都要迁移. 叠在旧版默认布局上的, 打开时迁移到现在的 (migration.ts).
 *
 * 面板的拖动, 缩放, 关 tab 由 rosz-ui 的视图组装存进同一份本地布局. 两处补它的缺:
 * - 人关掉了图像或消息树 tab 后再点话题: 视图表里还有它, 布局树里没了, 点了看不见. 此时把该视图放回布局树 (右侧新开一栏),
 *   并让视图组装重挂 ([`useLayoutEpoch`]) 读到新布局树
 * - "恢复默认布局" 清掉整份本地布局, 已加的话题一并没了: 清掉时把各视图按名加的话题放回默认布局里的同一视图 (只复位面板排布).
 *   给了 `--layout` 时恢复成它
 */
import {
  type ChannelInfo,
  type LayerBinding,
  type LayoutDescription,
  type LayoutNode,
  parseLayoutDescription,
  referencedViews,
  toggleChannel,
  useLayoutStore,
  type ViewFocus,
  type ViewSpec,
  viewTitle,
  visibleChannels,
} from '@erban-robotics/rosz-ui'
import { useMemo, useSyncExternalStore } from 'react'
import { forgetCurves } from './curves-store'
import { DEFAULT_SHARE, type LegacyScene, legacySceneView, MAP_VIEW, migrateLayout, SCENE_VIEW, withColumn } from './migration'
import { readLegacyScene, type SceneTarget } from './scene'

export const LAYOUT_SCOPE = 'rosz-view'
const IMAGE_VIEW = 'image'
const MESSAGE_VIEW = 'message'
// 关掉的图像或消息树重新打开时占的宽度比例
const REOPENED_SHARE = 0.25

// 图像与消息树的排布, 也是旧版 (没有 3D 与地图视图时) 的默认排布
const PANELS_LAYOUT: LayoutNode = {
  type: 'split',
  direction: 'row',
  children: [
    { type: 'tabs', views: [IMAGE_VIEW], size: 3 },
    { type: 'tabs', views: [MESSAGE_VIEW], size: 2 },
  ],
}

export const DEFAULT_LAYOUT = {
  version: 1,
  views: {
    [IMAGE_VIEW]: { type: 'image', title: '图像', layers: [{ kind: 'image_stream', visible: false }] },
    [MESSAGE_VIEW]: { type: 'message', title: '消息树', layers: [{ kind: 'message', visible: false }] },
    [SCENE_VIEW]: legacySceneView({ topics: null }),
    // 优先用 REP 105 规定的固定坐标系名, 没有它时自动选
    [MAP_VIEW]: { type: 'scene3d', title: '地图', projection: 'top', frame: 'map', frameFallback: true, layers: [{ kind: 'map' }] },
  },
  layout: withColumn(PANELS_LAYOUT, [SCENE_VIEW, MAP_VIEW]),
}

const parsed = parseLayoutDescription(DEFAULT_LAYOUT)
if (!parsed.success) throw new Error(`默认布局不合 schema: ${parsed.issues.join('; ')}`)
const base = parsed.description
// 与 ViewComposition 判断本地布局是否叠在同一默认布局上的写法一致
const BASE_KEY = JSON.stringify(base)

type Views = Record<string, ViewSpec>

// 首次打开与 "恢复默认布局" 用的布局: 给了 `--layout` 即它, 否则为 base
let initial: LayoutDescription = base

// 打开时先把旧版的存储迁移过来
const legacyScene = readLegacyScene()
const hasStored = LAYOUT_SCOPE in useLayoutStore.getState().localLayouts
function migrate() {
  const stored = useLayoutStore.getState().localLayouts[LAYOUT_SCOPE]
  try {
    return migrateLayout(stored, legacyScene, base, PANELS_LAYOUT)
  } catch (reason) {
    // 存的布局坏了: 只迁移 3D 话题
    console.warn('旧布局读不了', reason)
    return migrateLayout(undefined, legacyScene, base, PANELS_LAYOUT)
  }
}
const migrated = migrate()
if (migrated) useLayoutStore.getState().saveLocalLayout(LAYOUT_SCOPE, migrated)
// 这次打开前本地存过布局或 3D 话题 (旧版的也算)
const isFirstOpen = !hasStored && legacyScene.topics === null

function currentViews(): Views {
  const local = useLayoutStore.getState().localLayouts[LAYOUT_SCOPE]
  return local?.base === BASE_KEY ? local.views : base.views
}

function currentLayout(): LayoutNode | null {
  const local = useLayoutStore.getState().localLayouts[LAYOUT_SCOPE]
  return local?.base === BASE_KEY ? local.layout : null
}

function saveViews(views: Views, layout = currentLayout()) {
  useLayoutStore.getState().saveLocalLayout(LAYOUT_SCOPE, { base: BASE_KEY, views, layout })
}

// 布局树里 (null 为默认布局树) 有没有这个视图
function isShown(layout: LayoutNode | null, viewId: string) {
  return referencedViews(layout ?? base.layout).includes(viewId)
}

// 布局树里看得见的视图: 每组标签页当前的那个
function frontViews(layout: LayoutNode): string[] {
  return layout.type === 'tabs' ? [layout.active ?? layout.views[0]] : layout.children.flatMap(frontViews)
}

// 视图组装的重挂计数: 本模块改了布局树 (视图组装只在挂上时读它) 时加一
let epoch = 0
const epochListeners = new Set<() => void>()
function remount() {
  epoch += 1
  for (const listener of epochListeners) listener()
}

/** 作 ViewComposition 的 key: 布局树被这里改过即变 */
export function useLayoutEpoch() {
  return useSyncExternalStore(
    (listener) => {
      epochListeners.add(listener)
      return () => void epochListeners.delete(listener)
    },
    () => epoch,
  )
}

function viewOf(channel: ChannelInfo) {
  if (channel.kind === 'image') return { id: IMAGE_VIEW, kind: 'image_stream' as const }
  if (channel.kind === 'message') return { id: MESSAGE_VIEW, kind: 'message' as const }
  return null
}

function boundNames(view: ViewSpec | undefined) {
  return (view?.layers ?? []).flatMap((binding: LayerBinding) => (binding.name ? [binding.name] : []))
}

/**
 * 话题在对应视图里有就去掉, 没有就加上; 图像与结构化消息之外的通道不处理.
 * 对应视图的 tab 已被关掉时, 重新打开它并确保话题在里面 (不去掉).
 */
export function toggleTopic(channel: ChannelInfo) {
  const target = viewOf(channel)
  if (!target) return
  const views = currentViews()
  const view = views[target.id] ?? base.views[target.id]
  const layout = currentLayout()
  const shown = isShown(layout, target.id)
  const isBound = view.layers.some((binding) => binding.name === channel.name)
  const layers =
    isBound && shown
      ? view.layers.filter((binding) => binding.name !== channel.name)
      : isBound
        ? view.layers
        : [...view.layers, { kind: target.kind, name: channel.name }]
  if (isBound && shown && target.id === MESSAGE_VIEW) forgetCurves(channel.name)
  // 视图没有绑定不合 schema, 整份布局会作废: 去掉最后一路时留一条关着的 "全部" (`--layout` 给的视图可能没有)
  const kept = layers.length > 0 ? layers : [{ kind: target.kind, visible: false }]
  save(target.id, { ...view, layers: kept } as ViewSpec, REOPENED_SHARE)
}

// 存下改过的视图; 它已被关掉时放回布局树: 原布局整体在左, 该视图在右一栏
function save(viewId: string, view: ViewSpec, share: number) {
  const layout = currentLayout()
  const views = { ...currentViews(), [viewId]: view }
  if (isShown(layout, viewId)) return saveViews(views)
  saveViews(views, withColumn(layout ?? base.layout, [viewId], share))
  remount()
}

/** 话题在这个 3D 或地图视图里有就去掉, 没有就加上. 视图已被关掉时重新打开它并确保话题在里面 */
export function toggleSceneTopic(viewId: string, channel: ChannelInfo, catalog: ChannelInfo[]) {
  const view = currentViews()[viewId] ?? base.views[viewId]
  const isKept = !isShown(currentLayout(), viewId) && visibleChannels(view, [channel]).length > 0
  save(viewId, isKept ? view : toggleChannel(view, channel, catalog), DEFAULT_SHARE)
}

/** 全部 3D 与地图视图: 开着的, 以及关掉了的默认那两个 (某种投影的一个都没开着时); 地图排在前面 */
export function useSceneTargets(catalog: ChannelInfo[], focus: ViewFocus): SceneTarget[] {
  const local = useLayoutStore((state) => state.localLayouts[LAYOUT_SCOPE])
  return useMemo(() => {
    const isLocal = local?.base === BASE_KEY
    const views: Views = { ...base.views, ...(isLocal ? local.views : {}) }
    const layout = (isLocal ? local.layout : null) ?? base.layout
    const open = referencedViews(layout).filter((id) => views[id]?.type === 'scene3d')
    const front = frontViews(layout)
    const isTopView = (id: string) => {
      const view = views[id]
      return view.type === 'scene3d' && view.projection === 'top'
    }
    const closed = [MAP_VIEW, SCENE_VIEW].filter((id) => !open.includes(id) && !open.some((other) => isTopView(other) === isTopView(id)))
    return [...open, ...closed]
      .sort((first, second) => Number(isTopView(second)) - Number(isTopView(first)))
      .map((id) => ({
        id,
        title: viewTitle(views[id]),
        isTopView: isTopView(id),
        isOpen: open.includes(id),
        isVisible: front.includes(id),
        isFocused: id in focus,
        topics: open.includes(id) ? visibleChannels(views[id], catalog).map((channel) => channel.name) : [],
      }))
  }, [local, catalog, focus])
}

/** 已按名字加进面板 (且该面板开着) 的话题: 图像与结构化消息分开 */
export function useBoundTopics() {
  const local = useLayoutStore((state) => state.localLayouts[LAYOUT_SCOPE])
  const isLocal = local?.base === BASE_KEY
  const views = isLocal ? local.views : base.views
  const layout = isLocal ? local.layout : null
  const names = (id: string) => (isShown(layout, id) ? boundNames(views[id]) : [])
  return { images: names(IMAGE_VIEW), messages: names(MESSAGE_VIEW) }
}

/** 旧格式 `--layout` 的 3D 面板换成布局右侧的一栏, 没占用 id 时地图叠在它后面; 没给 `panels` 即默认的图像与消息树 */
export function withScene(panels: LayoutDescription | undefined, scene: LegacyScene): LayoutDescription {
  const { [IMAGE_VIEW]: image, [MESSAGE_VIEW]: message, [MAP_VIEW]: map } = base.views
  const { version, views, layout } = panels ?? { version: base.version, views: { [IMAGE_VIEW]: image, [MESSAGE_VIEW]: message }, layout: PANELS_LAYOUT }
  const hasRoomForMap = !(MAP_VIEW in views)
  return {
    version,
    views: { ...views, [SCENE_VIEW]: legacySceneView(scene), ...(hasRoomForMap && { [MAP_VIEW]: map }) },
    layout:
      scene.topics?.length === 0 ? layout : withColumn(layout, hasRoomForMap ? [SCENE_VIEW, MAP_VIEW] : [SCENE_VIEW], scene.share),
  }
}

/** 设 `--layout` 给的布局; 首次打开即用它, 否则只作 "恢复默认布局" 的目标 */
export function setInitialLayout(description: LayoutDescription) {
  initial = description
  if (isFirstOpen) saveViews(initial.views, initial.layout)
}

// "恢复默认布局" 清掉本地布局时, 把按名加的话题放回默认布局的各视图 (面板排布, 图层开关照样复位)
useLayoutStore.subscribe((state, previous) => {
  const before = previous.localLayouts[LAYOUT_SCOPE]
  if (state.localLayouts[LAYOUT_SCOPE] || before?.base !== BASE_KEY) return
  const views: Views = { ...initial.views }
  for (const [id, view] of Object.entries(initial.views)) {
    // 3D 与地图: 图层整个照旧, 里面有按类型选的, 不能只看按名加的
    const previousView = before.views[id]
    if (view.type === 'scene3d') {
      if (previousView?.type === 'scene3d') views[id] = { ...view, layers: previousView.layers }
      continue
    }
    const known = boundNames(view)
    const named = (before.views[id]?.layers ?? []).filter((binding) => binding.name && !known.includes(binding.name))
    if (named.length > 0) views[id] = { ...view, layers: [...view.layers, ...named] } as ViewSpec
  }
  // 默认布局里没有的 3D 与地图 (如 `--layout` 只给了一个): 关掉, 但选的话题留着, 再打开时仍在
  for (const id of [SCENE_VIEW, MAP_VIEW]) if (!(id in views) && before.views[id]) views[id] = before.views[id]
  saveViews(views, initial === base ? null : initial.layout)
  // 按钮随后会把当前的视图组装设成 base, 重挂才会读到这里存下的
  if (initial !== base) remount()
})

// 越像 "对齐到彩色的深度 / 压缩彩色" 分越高; 不认识的插件格式 (theora, zstd_image_transport) 不加分
function colorScore(name: string) {
  if (!/color|rgb/i.test(name) || /depth/i.test(name)) return -1
  return name.endsWith('/compressed') ? 2 : 1
}

function depthScore(name: string) {
  if (!/depth/i.test(name)) return -1
  return (name.endsWith('/compressedDepth') ? 2 : 0) + (/aligned/i.test(name) ? 1 : 0) + (/\/zstd$/.test(name) ? 1 : 0)
}

function best(names: string[], score: (name: string) => number) {
  let chosen: string | null = null
  for (const name of [...names].sort()) if (score(name) >= 0 && (chosen === null || score(name) > score(chosen))) chosen = name
  return chosen
}

/** 本地还没有布局时按话题名挑一路彩色, 一路深度加进图像面板; 挑过 (或人改过布局) 即不再挑 */
export function pickDefaultImages(catalog: ChannelInfo[]) {
  const local = useLayoutStore.getState().localLayouts[LAYOUT_SCOPE]
  // 只存过 3D 话题的, 迁移出来的布局还没被改过也算没有布局
  const isUntouched = local === undefined || (!hasStored && local === migrated)
  if (!isUntouched) return
  const names = catalog.filter((channel) => channel.kind === 'image' && !channel.undecodable).map((channel) => channel.name)
  const chosen = [best(names, colorScore), best(names, depthScore)].filter((name): name is string => name !== null)
  if (chosen.length === 0) return
  const view = base.views[IMAGE_VIEW]
  const layers = [...view.layers, ...chosen.map((name) => ({ kind: 'image_stream' as const, name }))]
  saveViews({ ...currentViews(), [IMAGE_VIEW]: { ...view, layers } as ViewSpec })
}
