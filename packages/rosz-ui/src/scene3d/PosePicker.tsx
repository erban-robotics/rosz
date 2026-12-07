// 俯视地图上点选平面位姿
import { useFrame, useThree } from '@react-three/fiber'
import { type ReactNode, type RefObject, useEffect, useRef } from 'react'
import * as THREE from 'three'
import { groundPoint, type PlanarPose, pointerOnCanvas, poseToward } from './ground'
import type { FrameResolver } from './tf-tree'

/** 点选平面位姿: 按下定位置, 拖动定朝向, 松开取得. 给了它即进入点选, 撤掉即退出, 没松开的作废 */
export type PosePicking = {
  /** 已取得的位姿, 画成箭头; null不画 */
  pose: PlanarPose | null
  /** 又一次按下, 之前取得的应作废 */
  onStart?: () => void
  onPick: (pose: PlanarPose) => void
  /** 这一次没取得的原因 */
  onFail?: (reason: string) => void
  /** 浮在地图上方的说明与确认 (由应用给出), 点选时显示 */
  overlay?: ReactNode
}

// 拖得比这短 (像素) 定不出朝向
const MINIMUM_DRAG_PIXELS = 10
// 在各图层之上, 相机之下
const PICK_HEIGHT = 80
const PICK_RENDER_ORDER = 1000
const PICK_COLOR = 0xff3d9a
// 箭头与圆点按屏幕像素定大小
const ARROW = new THREE.ShapeGeometry(
  new THREE.Shape(
    [
      [0, -3],
      [50, -3],
      [50, -12],
      [76, 0],
      [50, 12],
      [50, 3],
      [0, 3],
    ].map(([x, y]) => new THREE.Vector2(x, y)),
  ),
)
const DOT = new THREE.CircleGeometry(8, 24)

type Drag = { pointerId: number; clientX: number; clientY: number; frame: string; position: THREE.Vector3 }

/**
 * 点选与箭头预览. 位置与朝向都换算到`frame` (地图的坐标系, 与转正, 平移缩放, 基座标系无关): 按下的那一点换算后即固定在`frame`里,
 * 拖动中画面或TF再动也不变. 换算不了就不取并说明原因
 */
export function PosePicker({
  frame,
  baseFrame,
  framesRef,
  picking,
}: {
  frame: string | null
  baseFrame: string | null
  framesRef: RefObject<FrameResolver | null>
  picking: PosePicking
}) {
  const getThree = useThree((state) => state.get)
  const invalidate = useThree((state) => state.invalidate)
  const groupRef = useRef<THREE.Group>(null)
  const arrowRef = useRef<THREE.Mesh>(null)
  const dragRef = useRef<Drag | null>(null)
  // 拖动中的预览; 拖得还不够长时yaw为null
  const previewRef = useRef<(Omit<PlanarPose, 'yaw'> & { yaw: number | null }) | null>(null)
  const latestRef = useRef({ frame, baseFrame, picking })
  useEffect(() => {
    latestRef.current = { frame, baseFrame, picking }
    invalidate()
  })

  useEffect(() => {
    const canvas = getThree().gl.domElement
    // 拖动时地图一概不动 (如同时按了右键, 滚了滚轮)
    const setControls = (isEnabled: boolean) => {
      const controls = getThree().controls as { enabled: boolean } | null
      if (controls) controls.enabled = isEnabled
    }
    const stop = () => {
      dragRef.current = null
      previewRef.current = null
      setControls(true)
      invalidate()
    }
    const fail = (reason: string) => {
      stop()
      latestRef.current.picking.onFail?.(reason)
    }
    // 指针处在`frame`里的点, 换算不了为原因
    const locate = (event: PointerEvent, inFrame: string) => {
      const matrix = framesRef.current?.matrixOf(inFrame)
      if (!matrix) return `坐标系${inFrame}换算不到基座标系${latestRef.current.baseFrame ?? ''}`
      return groundPoint(getThree().camera, pointerOnCanvas(canvas, event), matrix) ?? `坐标系${inFrame}的地面与视线平行`
    }
    const dragTo = (drag: Drag, event: PointerEvent) => {
      const isLong = Math.hypot(event.clientX - drag.clientX, event.clientY - drag.clientY) >= MINIMUM_DRAG_PIXELS
      if (!isLong) return '拖得太短, 定不出朝向: 在目标位置按下, 往要朝的方向拖动再松开'
      const toward = locate(event, drag.frame)
      return typeof toward === 'string' ? toward : poseToward(drag.frame, drag.position, toward)
    }

    const onDown = (event: PointerEvent) => {
      // 拖动中又按了别的键或第二根手指
      if (dragRef.current) return fail('点选被打断')
      if (event.button !== 0) return
      const { frame: inFrame, picking: current } = latestRef.current
      current.onStart?.()
      if (!inFrame) return fail('没有显示地图栅格 (或它没写坐标系), 不知道用哪个坐标系')
      const position = locate(event, inFrame)
      if (typeof position === 'string') return fail(position)
      canvas.setPointerCapture(event.pointerId)
      setControls(false)
      dragRef.current = { pointerId: event.pointerId, clientX: event.clientX, clientY: event.clientY, frame: inFrame, position }
      previewRef.current = { frame: inFrame, x: position.x, y: position.y, yaw: null }
      invalidate()
    }
    const onMove = (event: PointerEvent) => {
      const drag = dragRef.current
      if (drag?.pointerId !== event.pointerId) return
      // 已按下一个键再按别的键时, 浏览器只发pointermove
      if (event.buttons !== 1) return fail('点选被打断')
      const pose = dragTo(drag, event)
      const { frame: inFrame, position } = drag
      previewRef.current = typeof pose === 'string' ? { frame: inFrame, x: position.x, y: position.y, yaw: null } : pose
      invalidate()
    }
    const onUp = (event: PointerEvent) => {
      const drag = dragRef.current
      if (drag?.pointerId !== event.pointerId) return
      const pose = dragTo(drag, event)
      if (typeof pose === 'string') return fail(pose)
      stop()
      latestRef.current.picking.onPick(pose)
    }
    const onCancel = (event: PointerEvent) => {
      if (dragRef.current?.pointerId === event.pointerId) fail('点选被打断')
    }
    canvas.addEventListener('pointerdown', onDown)
    canvas.addEventListener('pointermove', onMove)
    canvas.addEventListener('pointerup', onUp)
    canvas.addEventListener('pointercancel', onCancel)
    const { cursor } = canvas.style
    canvas.style.cursor = 'crosshair'
    return () => {
      canvas.removeEventListener('pointerdown', onDown)
      canvas.removeEventListener('pointermove', onMove)
      canvas.removeEventListener('pointerup', onUp)
      canvas.removeEventListener('pointercancel', onCancel)
      canvas.style.cursor = cursor
      stop()
    }
  }, [getThree, framesRef, invalidate])

  useFrame(({ camera }) => {
    const [group, arrow] = [groupRef.current, arrowRef.current]
    if (!group || !arrow) return
    const shown = previewRef.current ?? latestRef.current.picking.pose
    const matrix = shown && framesRef.current?.matrixOf(shown.frame)
    group.visible = Boolean(matrix)
    if (!shown || !matrix) return
    const position = new THREE.Vector3(shown.x, shown.y, 0).applyMatrix4(matrix)
    group.position.set(position.x, position.y, PICK_HEIGHT)
    group.scale.setScalar(1 / (camera as THREE.OrthographicCamera).zoom)
    arrow.visible = shown.yaw !== null
    if (shown.yaw === null) return
    const direction = new THREE.Vector3(Math.cos(shown.yaw), Math.sin(shown.yaw), 0).transformDirection(matrix)
    arrow.rotation.z = Math.atan2(direction.y, direction.x)
  })
  const material = <meshBasicMaterial color={PICK_COLOR} transparent depthTest={false} side={THREE.DoubleSide} />
  return (
    <group ref={groupRef} visible={false}>
      <mesh geometry={DOT} renderOrder={PICK_RENDER_ORDER}>
        {material}
      </mesh>
      <mesh ref={arrowRef} geometry={ARROW} renderOrder={PICK_RENDER_ORDER}>
        {material}
      </mesh>
    </group>
  )
}
