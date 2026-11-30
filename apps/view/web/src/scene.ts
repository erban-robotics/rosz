/**
 * 3D 面板里选了哪些话题 (TF, 点云, 栅格, 路径, 多边形, 位姿, MarkerArray). 面板本身是 rosz-ui 的 3D 场景视图 (`Scene3dView`): 画选中的话题, TF 树用目录里全部 TF 话题
 * 合成 (面板开着就都订阅), 其余按其 frame 经 TF 树放置.
 *
 * 选的话题存浏览器本地; 还没存过 (null) 时默认全部 TF 话题, 晚开查看器也直接看到静态变换. 首次打开时 `--layout` 可给话题,
 * 优先的基座标系与面板宽度 (见 startup.ts), 也存下, 以后打开照旧.
 */
import { useSyncExternalStore } from 'react'
import { type ChannelInfo, spatialKindOf } from '@erban-robotics/rosz-ui'

const STORAGE_KEY = 'rosz-view.scene3d.topics'
const PANEL_STORAGE_KEY = 'rosz-view.scene3d.panel'
// 3D 面板占右侧面板区的宽度比例
const DEFAULT_SHARE = 0.4
const selectionListeners = new Set<() => void>()
let stored: string[] | null = load()

export type ScenePanel = { frame?: string; share: number }
export type InitialScene = { topics: string[]; frame?: string; share?: number }

function load(): string[] | null {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null')
    return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : null
  } catch {
    return null
  }
}

/** 优先的基座标系与面板宽度 */
export function loadScenePanel(): ScenePanel {
  try {
    const { frame, share } = JSON.parse(localStorage.getItem(PANEL_STORAGE_KEY) ?? '{}') as Record<string, unknown>
    return { frame: typeof frame === 'string' ? frame : undefined, share: typeof share === 'number' ? share : DEFAULT_SHARE }
  } catch {
    return { share: DEFAULT_SHARE }
  }
}

export function hasStoredScene() {
  return stored !== null
}

/** 首次打开: 存下 `--layout` 给的 3D 面板设置 */
export function storeInitialScene({ topics, frame, share }: InitialScene) {
  localStorage.setItem(PANEL_STORAGE_KEY, JSON.stringify({ frame, share }))
  saveTopics(topics)
}

function saveTopics(topics: string[]) {
  stored = topics
  localStorage.setItem(STORAGE_KEY, JSON.stringify(topics))
  for (const listener of selectionListeners) listener()
}

function subscribeSelection(listener: () => void) {
  selectionListeners.add(listener)
  return () => void selectionListeners.delete(listener)
}

/** 3D 面板里的话题名; 还没选过时为目录里全部 TF 话题 */
export function useSceneTopics(catalog: ChannelInfo[]) {
  const chosen = useSyncExternalStore(subscribeSelection, () => stored)
  if (chosen) return chosen
  return catalog.filter((channel) => spatialKindOf(channel) === 'transform').map((channel) => channel.name)
}

/** 点话题树里 3D 能画的话题: 在 3D 面板里有就去掉, 没有就加上 */
export function toggleSceneTopic(channel: ChannelInfo, current: string[]) {
  saveTopics(current.includes(channel.name) ? current.filter((name) => name !== channel.name) : [...current, channel.name])
}
