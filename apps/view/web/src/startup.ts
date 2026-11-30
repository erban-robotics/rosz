/**
 * 后端 `--layout` 给的默认布局 (格式见仓库 README). 只在首次打开时用: 本浏览器既没存过面板布局, 也没选过 3D 话题.
 * 用过即存进本地, 以后改动后端的文件不影响已打开过的浏览器; 面板布局另作 "恢复默认布局" 的目标.
 */
import { type LayoutDescription, parseLayoutDescription } from '@erban-robotics/rosz-ui'
import { hasStoredLayout, setInitialLayout } from './layout'
import { hasStoredScene, type InitialScene, storeInitialScene } from './scene'

type StartupLayout = { panels?: LayoutDescription; scene3d?: InitialScene }

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function unknownKeys(value: Record<string, unknown>, known: string[], at: string) {
  return Object.keys(value).flatMap((key) => (known.includes(key) ? [] : [`${at}没有 ${key} 这一项`]))
}

function parse(value: unknown): { layout: StartupLayout; issues: string[] } {
  if (!isObject(value)) return { layout: {}, issues: ['顶层应为对象'] }
  const layout: StartupLayout = {}
  const issues = unknownKeys(value, ['panels', 'scene3d'], '顶层')
  if (value.panels !== undefined) {
    const panels = parseLayoutDescription(value.panels)
    if (panels.success) layout.panels = panels.description
    else issues.push(...panels.issues.map((issue) => `panels: ${issue}`))
  }
  const scene = value.scene3d
  if (scene === undefined) return { layout, issues }
  if (!isObject(scene)) return { layout, issues: [...issues, 'scene3d 应为对象'] }
  const { topics, frame, share } = scene
  issues.push(...unknownKeys(scene, ['topics', 'frame', 'share'], 'scene3d '))
  if (!Array.isArray(topics) || topics.some((topic) => typeof topic !== 'string')) issues.push('scene3d.topics 应为话题名数组')
  if (frame !== undefined && typeof frame !== 'string') issues.push('scene3d.frame 应为坐标系名')
  if (share !== undefined && !(typeof share === 'number' && share > 0 && share < 1)) issues.push('scene3d.share 应在 0 与 1 之间')
  layout.scene3d = { topics, frame, share } as InitialScene
  return { layout, issues }
}

/** 须在面板渲染前调用一次. 返回格式错误, 有错则整份不用 */
export function applyStartupLayout(value: unknown): string[] {
  const { layout, issues } = parse(value)
  if (issues.length > 0) return issues
  const isFirstOpen = !hasStoredLayout() && !hasStoredScene()
  if (layout.panels) setInitialLayout(layout.panels, isFirstOpen)
  if (layout.scene3d && isFirstOpen) storeInitialScene(layout.scene3d)
  return []
}
