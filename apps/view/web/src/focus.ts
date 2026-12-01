/**
 * 专注模式: 操作地图 (点选, 擦除等) 时让某个 3D 或地图视图暂时只显示这项操作要的图层, 退出即恢复原来的选择.
 * 只在内存里, 不写存储 (刷新即退出), 不影响其他视图. 用法:
 *
 *     const exit = enterFocus('map', [{ kind: 'drawable', name: '/map' }, { kind: 'pose' }])
 *     exit()
 *
 * 图层写法同布局里的绑定: 按名 (`drawable` 加 `name`) 或按类型 (如 `map` 为全部地图相关图层), 可以是视图原来没选的话题.
 */
import type { LayerBinding, ViewFocus } from '@erban-robotics/rosz-ui'
import { useSyncExternalStore } from 'react'

let focus: ViewFocus = {}
const listeners = new Set<() => void>()

function setFocus(next: ViewFocus) {
  focus = next
  for (const listener of listeners) listener()
}

/** 进入专注模式, 返回退出函数. 同一视图后进入的顶替先进入的, 先进入的再退出不影响后进入的 */
export function enterFocus(viewId: string, layers: LayerBinding[]): () => void {
  const entered = [...layers]
  setFocus({ ...focus, [viewId]: entered })
  return () => {
    if (focus[viewId] !== entered) return
    const { [viewId]: _, ...rest } = focus
    setFocus(rest)
  }
}

export function focusSnapshot() {
  return focus
}

export function useFocus() {
  return useSyncExternalStore((listener) => {
    listeners.add(listener)
    return () => void listeners.delete(listener)
  }, focusSnapshot)
}
