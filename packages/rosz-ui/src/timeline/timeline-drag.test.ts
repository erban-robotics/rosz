import { expect, test } from 'vitest'
import { IDLE_DRAG, reduceTimelineDrag, type TimelineDrag, type TimelineDragEvent } from './timeline-drag'

const context = { view: { start: 0, end: 10 }, duration: 10 }

// 依次喂事件, 收集各步的跳转与新可见区间, 返回最后的拖拽状态
function run(events: TimelineDragEvent[]) {
  let drag: TimelineDrag = IDLE_DRAG
  const seeks: number[] = []
  const views = []
  for (const event of events) {
    const result = reduceTimelineDrag(drag, event, context)
    drag = result.drag
    if (result.seek !== undefined) seeks.push(result.seek)
    if (result.view) views.push(result.view)
  }
  return { drag, seeks, views }
}

test('轨道上移动不过阈值即点击跳转, 不改可见区间', () => {
  const { drag, seeks, views } = run([
    { type: 'trackDown', x: 100, time: 1 },
    { type: 'trackMove', x: 103, time: 1.03 },
    { type: 'trackUp', time: 1.03 },
  ])
  expect(seeks).toEqual([1.03])
  expect(views).toEqual([])
  expect(drag).toEqual(IDLE_DRAG)
})

test('轨道上反向拖过阈值即框选, 松开放大到框选区间', () => {
  const dragging = run([
    { type: 'trackDown', x: 500, time: 5 },
    { type: 'trackMove', x: 300, time: 3 },
  ])
  expect(dragging.drag).toMatchObject({ selection: { start: 3, end: 5 } })
  const { drag, seek, view } = reduceTimelineDrag(dragging.drag, { type: 'trackUp', time: 2 }, context)
  expect(seek).toBeUndefined()
  expect(view).toEqual({ start: 2, end: 5 })
  expect(drag).toEqual(IDLE_DRAG)
})

test('标尺按下即跳, 拖动连续跳, 松开后移动只悬停不跳', () => {
  const { seeks } = run([
    { type: 'rulerDown', time: 2 },
    { type: 'rulerMove', time: 3 },
    { type: 'rulerUp' },
    { type: 'rulerMove', time: 4 },
  ])
  expect(seeks).toEqual([2, 3])
})

test('全程条按在窗外即把窗口中心移过去并夹在全程内, 按在窗内拖动保持抓取点', () => {
  const zoomed = { view: { start: 2, end: 4 }, duration: 10 }
  const outside = reduceTimelineDrag(IDLE_DRAG, { type: 'overviewDown', time: 9.5 }, zoomed)
  expect(outside.view).toEqual({ start: 8, end: 10 })
  const inside = reduceTimelineDrag(IDLE_DRAG, { type: 'overviewDown', time: 2.5 }, zoomed)
  expect(inside.view).toEqual({ start: 2, end: 4 })
  const moved = reduceTimelineDrag(inside.drag, { type: 'overviewMove', time: 6.5 }, zoomed)
  expect(moved.view).toEqual({ start: 6, end: 8 })
  const released = reduceTimelineDrag(moved.drag, { type: 'overviewUp' }, zoomed)
  expect(reduceTimelineDrag(released.drag, { type: 'overviewMove', time: 9 }, zoomed).view).toBeUndefined()
})
