// 时间线的三种拖拽 (标尺擦洗, 轨道点击跳转或框选放大, 全程条平移) 的纯状态机: 事件 -> 新状态, 附带要跳到的时刻与新可见区间
import { clampView, type TimeView } from './timeline'

// 轨道上按下后移动超过该像素数算框选放大, 否则算点击跳转
const DRAG_THRESHOLD_PIXELS = 4

/**
 * 进行中的拖拽: 标尺上擦洗; 轨道上按下 (按下处的横坐标与时刻, 过了阈值后的框选区间); 全程条上拖可见窗 (抓取点距窗口起点的秒数)
 */
export type TimelineDrag =
  | { kind: 'idle' }
  | { kind: 'scrub' }
  | { kind: 'track'; x: number; time: number; selection: TimeView | null }
  | { kind: 'overview'; offset: number }

/**
 * 组件把指针事件换成的输入: `time` 为指针处在该区域时间轴上的秒数 (标尺与轨道按可见区间, 全程条按全程), `x` 为客户区横坐标 (像素).
 * 按键过滤与指针捕获留在组件里
 */
export type TimelineDragEvent =
  | { type: 'rulerDown'; time: number }
  | { type: 'rulerMove'; time: number }
  | { type: 'rulerUp' }
  | { type: 'trackDown'; x: number; time: number }
  | { type: 'trackMove'; x: number; time: number }
  | { type: 'trackUp'; time: number }
  | { type: 'overviewDown'; time: number }
  | { type: 'overviewMove'; time: number }
  | { type: 'overviewUp' }

/** 一步的结果: 新拖拽状态, 要跳到的时刻 (秒), 新可见区间 (已夹紧); 没有即不变 */
export type TimelineDragResult = { drag: TimelineDrag; seek?: number; view?: TimeView }

export const IDLE_DRAG: TimelineDrag = { kind: 'idle' }

function ordered(first: number, second: number): TimeView {
  return { start: Math.min(first, second), end: Math.max(first, second) }
}

/** `context` 为当前可见区间与总长 (秒) */
export function reduceTimelineDrag(
  drag: TimelineDrag,
  event: TimelineDragEvent,
  { view, duration }: { view: TimeView; duration: number },
): TimelineDragResult {
  const span = view.end - view.start
  switch (event.type) {
    // 标尺: 按下即跳, 拖动连续跳
    case 'rulerDown':
      return { drag: { kind: 'scrub' }, seek: event.time }
    case 'rulerMove':
      return drag.kind === 'scrub' ? { drag, seek: event.time } : { drag }
    case 'rulerUp':
      return { drag: drag.kind === 'scrub' ? IDLE_DRAG : drag }

    // 轨道: 点击跳转, 拖过阈值即框选, 松开放大到框选区间
    case 'trackDown':
      return { drag: { kind: 'track', x: event.x, time: event.time, selection: null } }
    case 'trackMove': {
      if (drag.kind !== 'track') return { drag }
      const isSelecting = drag.selection !== null || Math.abs(event.x - drag.x) > DRAG_THRESHOLD_PIXELS
      return isSelecting ? { drag: { ...drag, selection: ordered(drag.time, event.time) } } : { drag }
    }
    case 'trackUp': {
      if (drag.kind !== 'track') return { drag }
      if (drag.selection) return { drag: IDLE_DRAG, view: clampView(ordered(drag.time, event.time), duration) }
      return { drag: IDLE_DRAG, seek: event.time }
    }

    // 全程条: 按在窗内拖可见窗平移, 按在窗外即把窗口中心移过去
    case 'overviewDown': {
      if (duration <= 0) return { drag }
      const offset = event.time >= view.start && event.time <= view.end ? event.time - view.start : span / 2
      const start = event.time - offset
      return { drag: { kind: 'overview', offset }, view: clampView({ start, end: start + span }, duration) }
    }
    case 'overviewMove': {
      if (drag.kind !== 'overview') return { drag }
      const start = event.time - drag.offset
      return { drag, view: clampView({ start, end: start + span }, duration) }
    }
    case 'overviewUp':
      return { drag: drag.kind === 'overview' ? IDLE_DRAG : drag }
  }
}
