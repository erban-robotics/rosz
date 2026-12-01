/**
 * 点话题树时把话题加到哪个 3D 或地图视图 (都是 rosz-ui 的 3D 场景视图, 地图为俯视投影), 以及旧版固定 3D 面板的存储.
 */
import { type ChannelInfo, isMapChannel } from '@erban-robotics/rosz-ui'
import type { LegacyScene } from './migration'

// 旧版 3D 面板的两个键, 只在迁移时读 (见 migration.ts)
const TOPICS_KEY = 'rosz-view.scene3d.topics'
const PANEL_KEY = 'rosz-view.scene3d.panel'

function read(key: string): unknown {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null')
  } catch {
    return null
  }
}

export function readLegacyScene(): LegacyScene {
  const topics = read(TOPICS_KEY)
  const { frame, share } = (read(PANEL_KEY) ?? {}) as Record<string, unknown>
  return {
    topics: Array.isArray(topics) ? topics.filter((item): item is string => typeof item === 'string') : null,
    frame: typeof frame === 'string' ? frame : undefined,
    share: typeof share === 'number' ? share : undefined,
  }
}

/** 一个 3D 或地图视图. `isOpen` 为在布局里, `isVisible` 为开着且没被同组别的标签页挡住; `topics` 为它选了的话题 (看得见才画, 才订阅) */
export type SceneTarget = {
  id: string
  title: string
  isTopView: boolean
  isOpen: boolean
  isVisible: boolean
  isFocused: boolean
  topics: string[]
}

/**
 * 点话题行加到哪个视图: 优先正看得见的, 免得加到看不见的地方; 都看得见 (或都看不见) 时按数据类型, 地图相关的进地图, 其余
 * (TF, 点云, Marker) 进 3D; 都关着就重新打开合适的那个. 专注模式中的视图不改. 没有可加的为 undefined
 */
export function defaultTarget(channel: ChannelInfo, targets: SceneTarget[]): SceneTarget | undefined {
  const rank = ({ isTopView, isOpen, isVisible }: SceneTarget) =>
    (isVisible ? 4 : 0) + (isOpen ? 2 : 0) + (isTopView === isMapChannel(channel) ? 1 : 0)
  return targets.filter((target) => !target.isFocused).sort((first, second) => rank(second) - rank(first))[0]
}
