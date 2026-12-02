// 俯视地图上用鼠标编辑栅格: 框选 (矩形, 多边形) 与画笔, 位置换算成格坐标. 编辑记录与结果由调用方持有 (见`grid-edit.ts`)
import { useFrame, useThree } from '@react-three/fiber'
import { type ReactNode, type RefObject, useEffect, useRef } from 'react'
import * as THREE from 'three'
import type { GridPoint } from './grid-edit'
import type { GridSample } from './grid-merge'
import { groundPoint, pointerOnCanvas } from './ground'
import { poseMatrix } from './placement'
import type { FrameResolver } from './tf-tree'

/**
 * 在一张栅格上框选或画笔. 给了它即进入编辑, 撤掉即退出, 没画完的作废.
 * 矩形是屏幕上的正矩形, 地图转过或基座标系不同时落到格坐标里是斜的四边形
 */
export type GridEditing = {
  /** 被编辑的栅格的通道id */
  channel: string
  /** 代替原栅格显示的 (叠加编辑后的结果) */
  grid: GridSample
  tool: 'rectangle' | 'polygon' | 'brush'
  /** 画笔半径 (格) */
  brushRadius: number
  /** 已框选的区域, 画出来; null不画 */
  selection: GridPoint[] | null
  /** 开始新的框选或一笔, 之前框选的应作废 */
  onStart: () => void
  onSelect: (polygon: GridPoint[]) => void
  onStroke: (points: GridPoint[]) => void
  /** 这一次没画成的原因 */
  onFail: (reason: string) => void
  /** 叠在地图上方中间的内容, 如框选后的操作按钮 */
  overlay?: ReactNode
}

// 比这小 (像素) 的矩形当没画
const MINIMUM_RECTANGLE_PIXELS = 4
// 两次按下间隔与距离都在此内为双击. 事件的detail在pointerdown里总为0, 只能自己判断
const DOUBLE_CLICK_MS = 350
const DOUBLE_CLICK_PIXELS = 8
// 离起点这么近 (像素) 就闭合
const CLOSE_PIXELS = 12
const MINIMUM_VERTICES = 3
// 光标离上一个笔迹点超过这么多格才记新的点
const STROKE_STEP_CELLS = 0.25

type Screen = { x: number; y: number }
type Drag = { pointerId: number; from: GridPoint; at: Screen; stroke: GridPoint[] }

/** 栅格左下角在基座标系里的位姿; 换算不了为null */
function gridMatrix(grid: GridSample, frames: FrameResolver | null) {
  const frame = frames?.matrixOf(grid.frame)
  return frame ? poseMatrix(grid.origin.position, grid.origin.orientation).premultiply(frame) : null
}

/** 屏幕上以两点为对角的正矩形的四角 */
export function screenRectangle(from: Screen, to: Screen): Screen[] {
  return [from, { x: to.x, y: from.y }, to, { x: from.x, y: to.y }]
}

/** 画面上的点 (归一化坐标) 在栅格的格坐标里的位置; `matrix`为栅格左下角在基座标系里的位姿. 投不上去为null */
export function gridPointAt(camera: THREE.Camera, pointer: Screen, matrix: THREE.Matrix4, resolution: number): GridPoint | null {
  const point = groundPoint(camera, pointer, matrix)
  return point ? [point.x / resolution, point.y / resolution] : null
}

/** `gridPointAt`的反过来: 格坐标在画面上的位置 (归一化坐标) */
export function projectGridPoint(camera: THREE.Camera, [x, y]: GridPoint, matrix: THREE.Matrix4, resolution: number): Screen {
  camera.updateMatrixWorld()
  const point = new THREE.Vector3(x * resolution, y * resolution, 0).applyMatrix4(matrix).project(camera)
  return { x: point.x, y: point.y }
}

/**
 * 鼠标操作与预览. 画过的点换算后固定在格坐标里, 中途画面, 缩放或TF再动也不变; 预览画在`svgRef`上, 每画一帧按当时的相机摆放
 */
export function GridEditor({
  editing,
  framesRef,
  svgRef,
}: {
  editing: GridEditing
  framesRef: RefObject<FrameResolver | null>
  svgRef: RefObject<SVGSVGElement | null>
}) {
  const getThree = useThree((state) => state.get)
  const invalidate = useThree((state) => state.invalidate)
  const dragRef = useRef<Drag | null>(null)
  // 没闭合的多边形
  const verticesRef = useRef<GridPoint[]>([])
  const lastDownRef = useRef<{ time: number; at: Screen } | null>(null)
  const hoverRef = useRef<PointerEvent | null>(null)
  const latestRef = useRef(editing)
  useEffect(() => {
    latestRef.current = editing
    invalidate()
  })

  useEffect(() => {
    const canvas = getThree().gl.domElement
    const setControls = (isEnabled: boolean) => {
      const controls = getThree().controls as { enabled: boolean } | null
      if (controls) controls.enabled = isEnabled
    }
    const stop = () => {
      dragRef.current = null
      setControls(true)
      invalidate()
    }
    const locate = (event: PointerEvent): GridPoint | string => {
      const { grid } = latestRef.current
      const matrix = gridMatrix(grid, framesRef.current)
      if (!matrix) return `坐标系${grid.frame}换算不到基座标系`
      const point = gridPointAt(getThree().camera, pointerOnCanvas(canvas, event), matrix, grid.resolution)
      return point ?? '栅格与视线平行'
    }
    const fail = (reason: string) => {
      stop()
      latestRef.current.onFail(reason)
    }
    const closePolygon = () => {
      const vertices = verticesRef.current
      verticesRef.current = []
      lastDownRef.current = null
      if (vertices.length >= MINIMUM_VERTICES) latestRef.current.onSelect(vertices)
      else latestRef.current.onFail(`多边形至少要${MINIMUM_VERTICES}个顶点`)
      invalidate()
    }
    const distance = (first: Screen, second: Screen) => Math.hypot(first.x - second.x, first.y - second.y)

    const addVertex = (event: PointerEvent, point: GridPoint) => {
      const at = { x: event.clientX, y: event.clientY }
      const last = lastDownRef.current
      const vertices = verticesRef.current
      const isDouble = last !== null && event.timeStamp - last.time <= DOUBLE_CLICK_MS && distance(last.at, at) <= DOUBLE_CLICK_PIXELS
      const start = vertices.length >= MINIMUM_VERTICES ? toClient(vertices[0]) : null
      if ((isDouble && vertices.length > 0) || (start && distance(start, at) <= CLOSE_PIXELS)) return closePolygon()
      lastDownRef.current = { time: event.timeStamp, at }
      if (vertices.length === 0) latestRef.current.onStart()
      verticesRef.current = [...vertices, point]
      invalidate()
    }
    const toClient = (point: GridPoint): Screen | null => {
      const { grid } = latestRef.current
      const matrix = gridMatrix(grid, framesRef.current)
      if (!matrix) return null
      const { x, y } = projectGridPoint(getThree().camera, point, matrix, grid.resolution)
      const rect = canvas.getBoundingClientRect()
      return { x: rect.left + ((x + 1) / 2) * rect.width, y: rect.top + ((1 - y) / 2) * rect.height }
    }
    // 四角都按松开时的画面换算, 起点取它现在在屏幕上的位置
    const rectangle = (from: GridPoint, event: PointerEvent) => {
      const start = toClient(from)
      const corners = start && screenRectangle(start, { x: event.clientX, y: event.clientY })
      return corners?.map(({ x, y }) => locate({ clientX: x, clientY: y } as PointerEvent)) ?? ['栅格换算不到基座标系']
    }

    const onDown = (event: PointerEvent) => {
      if (dragRef.current) return fail('被别的按键打断')
      if (event.button !== 0) return
      const point = locate(event)
      if (typeof point === 'string') return fail(point)
      const { tool, onStart } = latestRef.current
      if (tool === 'polygon') return addVertex(event, point)
      onStart()
      canvas.setPointerCapture(event.pointerId)
      setControls(false)
      dragRef.current = { pointerId: event.pointerId, from: point, at: { x: event.clientX, y: event.clientY }, stroke: [point] }
      invalidate()
    }
    const onMove = (event: PointerEvent) => {
      hoverRef.current = event
      invalidate()
      const drag = dragRef.current
      if (drag?.pointerId !== event.pointerId) return
      // 已按下一个键再按别的键时, 浏览器只发pointermove
      if (event.buttons !== 1) return fail('被别的按键打断')
      const point = locate(event)
      if (typeof point === 'string') return fail(point)
      const [x, y] = drag.stroke.at(-1)!
      if (Math.hypot(point[0] - x, point[1] - y) >= STROKE_STEP_CELLS) drag.stroke.push(point)
    }
    const onUp = (event: PointerEvent) => {
      const drag = dragRef.current
      if (drag?.pointerId !== event.pointerId) return
      stop()
      const { tool, onSelect, onStroke, onFail } = latestRef.current
      if (tool === 'brush') return onStroke(drag.stroke)
      const isTooSmall =
        Math.min(Math.abs(event.clientX - drag.at.x), Math.abs(event.clientY - drag.at.y)) < MINIMUM_RECTANGLE_PIXELS
      if (isTooSmall) return
      const corners = rectangle(drag.from, event)
      const problem = corners.find((corner) => typeof corner === 'string')
      if (problem !== undefined) return onFail(problem as string)
      onSelect(corners as GridPoint[])
    }
    const onCancel = (event: PointerEvent) => {
      if (dragRef.current?.pointerId === event.pointerId) fail('被打断')
    }
    const onLeave = () => {
      hoverRef.current = null
      invalidate()
    }
    const onKey = (event: KeyboardEvent) => {
      if (verticesRef.current.length === 0) return
      if (event.key === 'Enter') closePolygon()
      else if (event.key === 'Escape') {
        // 先撤没闭合的多边形, 不让外层当成退出编辑
        event.stopImmediatePropagation()
        verticesRef.current = []
        invalidate()
      } else return
      event.preventDefault()
    }
    canvas.addEventListener('pointerdown', onDown)
    canvas.addEventListener('pointermove', onMove)
    canvas.addEventListener('pointerup', onUp)
    canvas.addEventListener('pointercancel', onCancel)
    canvas.addEventListener('pointerleave', onLeave)
    // 在捕获阶段, 先于外层的快捷键
    window.addEventListener('keydown', onKey, true)
    const { cursor } = canvas.style
    canvas.style.cursor = 'crosshair'
    return () => {
      canvas.removeEventListener('pointerdown', onDown)
      canvas.removeEventListener('pointermove', onMove)
      canvas.removeEventListener('pointerup', onUp)
      canvas.removeEventListener('pointercancel', onCancel)
      canvas.removeEventListener('pointerleave', onLeave)
      window.removeEventListener('keydown', onKey, true)
      canvas.style.cursor = cursor
      verticesRef.current = []
      stop()
    }
    // 换工具即重来, 没画完的作废
  }, [getThree, framesRef, invalidate, editing.tool, editing.channel])

  useFrame(({ camera, gl }) => {
    const svg = svgRef.current
    if (!svg) return
    const { grid, tool, brushRadius, selection } = latestRef.current
    const matrix = gridMatrix(grid, framesRef.current)
    const [outline, selected, stroke, cursor] = svg.children
    const { width, height } = gl.domElement.getBoundingClientRect()
    const toPixels = ({ x, y }: Screen) => ({ x: ((x + 1) / 2) * width, y: ((1 - y) / 2) * height })
    const toText = (points: Screen[]) => points.map(({ x, y }) => `${x.toFixed(1)},${y.toFixed(1)}`).join(' ')
    const project = (point: GridPoint) => toPixels(projectGridPoint(camera, point, matrix!, grid.resolution))
    const hover = hoverRef.current
    const pointer = hover && toPixels(pointerOnCanvas(gl.domElement, hover))
    const drag = dragRef.current
    const vertices = verticesRef.current
    // 一格在屏幕上的大小
    const cellPixels = grid.resolution * (camera as THREE.OrthographicCamera).zoom

    let line: Screen[] = []
    if (matrix && drag && pointer && tool === 'rectangle') line = screenRectangle(project(drag.from), pointer)
    else if (matrix && vertices.length > 0) line = [...vertices.map(project), ...(pointer ? [pointer] : [])]
    outline.setAttribute('points', toText(line))
    selected.setAttribute('points', matrix && selection ? toText(selection.map(project)) : '')
    const strokePoints = matrix && drag && tool === 'brush' ? drag.stroke.map(project) : []
    // 只有一个点的线画不出圆头, 补一个重合的
    stroke.setAttribute('points', toText(strokePoints.length === 1 ? [strokePoints[0], strokePoints[0]] : strokePoints))
    stroke.setAttribute('stroke-width', String(2 * brushRadius * cellPixels))
    const isBrushShown = matrix !== null && pointer !== null && tool === 'brush'
    cursor.setAttribute('visibility', isBrushShown ? 'visible' : 'hidden')
    if (!isBrushShown) return
    cursor.setAttribute('cx', String(pointer.x))
    cursor.setAttribute('cy', String(pointer.y))
    cursor.setAttribute('r', String(brushRadius * cellPixels))
  })
  return null
}

const EDIT_COLOR = '#ff3d9a'

/** 操作预览, 子元素的次序与`GridEditor`里取的一致 */
export function GridEditorPreview({ svgRef }: { svgRef: RefObject<SVGSVGElement | null> }) {
  return (
    <svg ref={svgRef} aria-hidden className="pointer-events-none absolute inset-0 h-full w-full">
      <polygon fill="none" stroke={EDIT_COLOR} strokeWidth={1.5} strokeDasharray="5 4" />
      <polygon fill={EDIT_COLOR} fillOpacity={0.2} stroke={EDIT_COLOR} strokeWidth={1.5} />
      <polyline fill="none" stroke={EDIT_COLOR} strokeOpacity={0.5} strokeLinecap="round" strokeLinejoin="round" />
      <circle fill="none" stroke={EDIT_COLOR} strokeWidth={1.5} visibility="hidden" />
    </svg>
  )
}
