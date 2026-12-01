/**
 * 旧浏览器存储与旧 `--layout` 的换算. v0.5 及以前 3D 面板固定在面板区右侧, 不在布局里: 话题与宽度, 坐标系各存一个 localStorage 键.
 * 现在 3D 与地图都是布局里的视图, 把旧的 3D 面板换成布局右侧的一栏, 选过的话题不丢. 纯函数, 读写存储在 scene.ts 与 layout.ts.
 */
import type { LayerBinding, LayoutDescription, LayoutNode, LocalLayout, ViewSpec } from '@erban-robotics/rosz-ui'

export const SCENE_VIEW = 'scene3d'
export const MAP_VIEW = 'map'
// 3D 与地图那一栏占的宽度比例
export const DEFAULT_SHARE = 0.4

type Views = Record<string, ViewSpec>

/** 旧的 3D 面板. `topics` 为 null 是还没选过, 显示全部 TF */
export type LegacyScene = { topics: string[] | null; frame?: string; share?: number }

/** 旧的 3D 面板换成的视图: 按名绑定, 前面留一条全部 TF 的开关 (没选过时开着) */
export function legacySceneView({ topics, frame }: LegacyScene): ViewSpec {
  const layers: LayerBinding[] = [
    topics === null ? { kind: 'transform' } : { kind: 'transform', visible: false },
    ...(topics ?? []).map((name): LayerBinding => ({ kind: 'drawable', name })),
  ]
  return { type: 'scene3d', title: '3D', ...(frame !== undefined && { frame }), frameFallback: true, layers } as ViewSpec
}

/** 在布局树右侧加一栏标签页 */
export function withColumn(layout: LayoutNode, views: string[], share = DEFAULT_SHARE): LayoutNode {
  const percent = Math.round(share * 100)
  return {
    type: 'split',
    direction: 'row',
    children: [
      { ...layout, size: 100 - percent },
      { type: 'tabs', views, size: percent },
    ],
  }
}

/**
 * 存的布局叠在别的默认布局上 (或只存过 3D 话题) 时换成叠在现在的默认布局 `base` 上的; 不用换为 null.
 * `layoutBefore` 为当时没有存布局时的默认排布. 已经有 3D 视图的不再看旧的 3D 话题 (旧键不删, 换回旧版仍能用)
 */
export function migrateLayout(
  stored: LocalLayout | undefined,
  legacy: LegacyScene,
  base: LayoutDescription,
  layoutBefore: LayoutNode,
): LocalLayout | null {
  const key = JSON.stringify(base)
  if (stored ? stored.base === key : legacy.topics === null) return null
  const previous = stored && { views: stored.views, layout: stored.layout ?? (JSON.parse(stored.base) as LayoutDescription).layout }
  const layout = previous?.layout ?? layoutBefore
  if (previous && SCENE_VIEW in previous.views) return { base: key, views: { ...base.views, ...previous.views }, layout }
  const views: Views = { ...base.views, ...previous?.views, [SCENE_VIEW]: legacySceneView(legacy) }
  // 话题全移出过的, 原来就不显示 3D 面板. 地图放在 3D 后面的标签页, 画面不变
  const isShown = legacy.topics === null || legacy.topics.length > 0
  return { base: key, views, layout: isShown ? withColumn(layout, [SCENE_VIEW, MAP_VIEW], legacy.share) : layout }
}
