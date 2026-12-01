/**
 * 旧浏览器存储与早期 `--layout` 的换算. 早先 (v0.5.0 及之后没发版的一段) 3D 面板固定在面板区右侧, 不在布局里: 话题存一个
 * localStorage 键, 宽度与坐标系存另一个.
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
 * 把旧的 3D 面板放进没有它的布局: 右侧加一栏, 后面的标签页叠默认的地图 `map` (画面不变). 话题全移出过的, 原来就不显示,
 * 这一栏也不开. 两个 id 可能已被占用 (早期的 `--layout` 可随意取): 3D 另取一个, 地图就不加
 */
export function withLegacyScene(views: Views, layout: LayoutNode, scene: LegacyScene, map: ViewSpec) {
  let id = SCENE_VIEW
  while (id in views) id += '-old'
  const hasRoomForMap = !(MAP_VIEW in views)
  return {
    views: { ...views, [id]: legacySceneView(scene), ...(hasRoomForMap && { [MAP_VIEW]: map }) },
    layout: scene.topics?.length === 0 ? layout : withColumn(layout, hasRoomForMap ? [id, MAP_VIEW] : [id], scene.share),
  }
}

/**
 * 存的布局叠在别的默认布局上 (或只存过 3D 话题) 时换成叠在现在的默认布局 `base` 上的; 不用换为 null.
 * `layoutBefore` 为当时没有存布局时的默认排布. 当时的默认布局里已有 3D 视图的, 不再看旧的 3D 话题 (旧键不删, 换回旧版仍能用)
 */
export function migrateLayout(
  stored: LocalLayout | undefined,
  legacy: LegacyScene,
  base: LayoutDescription,
  layoutBefore: LayoutNode,
): LocalLayout | null {
  const key = JSON.stringify(base)
  if (stored ? stored.base === key : legacy.topics === null) return null
  const previous = stored && (JSON.parse(stored.base) as LayoutDescription)
  const layout = stored?.layout ?? previous?.layout ?? layoutBefore
  if (previous && SCENE_VIEW in previous.views) return { base: key, views: { ...base.views, ...stored?.views }, layout }
  const { [SCENE_VIEW]: _, [MAP_VIEW]: map, ...panels } = base.views
  return { base: key, ...withLegacyScene({ ...panels, ...stored?.views }, layout, legacy, map) }
}
