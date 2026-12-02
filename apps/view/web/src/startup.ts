/**
 * 后端 `--layout` 给的默认布局 (格式见仓库 README). 只在首次打开时用: 本浏览器既没存过布局, 也没选过 (旧版的) 3D 话题.
 * 用过即存进本地, 以后改动后端的文件不影响已打开过的浏览器; 它另作 "恢复默认布局" 的目标.
 *
 * 3D 与地图视图写在 `panels` 里. 早期格式 (没发版过) 另有一项 `scene3d` (那时 3D 面板固定在右侧, 不在布局里), 换成右侧的一栏;
 * `panels` 里一个 3D 或地图视图都没有的也是早期格式, 同样补上右侧一栏.
 */
import { type LayoutDescription, parseLayoutDescription } from '@erban-robotics/rosz-ui'
import { setInitialLayout, withScene } from './layout'
import type { LegacyScene } from './migration'

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function unknownKeys(value: Record<string, unknown>, known: string[], at: string) {
  return Object.keys(value).flatMap((key) => (known.includes(key) ? [] : [`${at}没有 ${key} 这一项`]))
}

function parseScene(scene: unknown): { scene: LegacyScene; issues: string[] } {
  if (!isObject(scene)) return { scene: { topics: null }, issues: ['scene3d 应为对象'] }
  const { topics, frame, share } = scene
  const issues = unknownKeys(scene, ['topics', 'frame', 'share'], 'scene3d ')
  if (!Array.isArray(topics) || topics.some((topic) => typeof topic !== 'string')) issues.push('scene3d.topics 应为话题名数组')
  if (frame !== undefined && typeof frame !== 'string') issues.push('scene3d.frame 应为坐标系名')
  if (share !== undefined && !(typeof share === 'number' && share > 0 && share < 1)) issues.push('scene3d.share 应在 0 与 1 之间')
  return { scene: { topics, frame, share } as LegacyScene, issues }
}

function parse(value: unknown): { description?: LayoutDescription; issues: string[] } {
  if (!isObject(value)) return { issues: ['顶层应为对象'] }
  const issues = unknownKeys(value, ['panels', 'scene3d', 'mapEditing'], '顶层')
  if (value.panels === undefined && value.scene3d === undefined) return { issues }
  let panels: LayoutDescription | undefined
  if (value.panels !== undefined) {
    const result = parseLayoutDescription(value.panels)
    if (result.success) panels = result.description
    else issues.push(...result.issues.map((issue) => `panels: ${issue}`))
  }
  const hasScene = Object.values(panels?.views ?? {}).some((view) => view.type === 'scene3d')
  if (value.scene3d === undefined) return { description: hasScene ? panels : withScene(panels, { topics: null }), issues }
  const parsed = parseScene(value.scene3d)
  issues.push(...parsed.issues)
  return issues.length > 0 ? { issues } : { description: withScene(panels, parsed.scene), issues }
}

/** `--layout` 给的地图编辑的保存服务, 每次打开都用, 不存进浏览器; 没给或有误为空 */
export function readSaveService(value: unknown): { service: string; issues: string[] } {
  if (!isObject(value) || value.mapEditing === undefined) return { service: '', issues: [] }
  const { mapEditing } = value
  if (!isObject(mapEditing)) return { service: '', issues: ['mapEditing 应为对象'] }
  const issues = unknownKeys(mapEditing, ['service'], 'mapEditing ')
  if (typeof mapEditing.service !== 'string') issues.push('mapEditing.service 应为服务名')
  return issues.length > 0 ? { service: '', issues } : { service: mapEditing.service as string, issues }
}

/** 须在面板渲染前调用一次. 返回格式错误, 有错则整份不用 */
export function applyStartupLayout(value: unknown): string[] {
  const { description, issues } = parse(value)
  if (issues.length === 0 && description) setInitialLayout(description)
  return [...issues, ...readSaveService(value).issues]
}
