/**
 * 俯视地图 (正交相机, 沿基座标系z轴往下看) 的相机, 图层分层与光标坐标.
 *
 * 分层: 谁盖住谁只由图层种类定, 不由真实高度定, 否则天花板的点云会盖住路径, 低于地面的足迹会被地图盖住. 做法是每类图层占一段
 * 高度, 类内的真实高度压扁后放进这一段 (同一段内仍是高的盖住低的). 正交视角下改高度不影响平面位置.
 */
import { OrbitControls } from '@react-three/drei'
import { useFrame, useThree } from '@react-three/fiber'
import { type ComponentRef, type ReactNode, type RefObject, useCallback, useEffect, useRef } from 'react'
import * as THREE from 'three'
import type { SceneLayer } from './scene-layers'
import type { FrameResolver } from './tf-tree'

// 每段高1, 真实高度压到千分之一: 离地500米以内不会越进别的段
const HEIGHT_SCALE = 0.001
const GRID_SLAB = 0
// 点云共用一段: 几路点云 (激光雷达, 深度相机) 之间高的盖住低的
const POINTS_SLAB = 1
// 图形与轨迹各占一段, 按图层顺序叠: 同在地面上的线不会随重建次序互换
const FIRST_SHAPES_SLAB = 2
// 坐标轴在最上
const TRANSFORM_SLAB = 60
// 相机离各段足够远, 上下都留足, 再高再低的内容也不被切掉
const CAMERA_HEIGHT = 100
const CAMERA_FAR = 2 * CAMERA_HEIGHT

// 缩放为每米多少屏幕像素. 上限时5厘米的格子约500像素
const MINIMUM_ZOOM = 0.1
const MAXIMUM_ZOOM = 10000
// 取景时内容占画面的比例; 内容太小 (如只有一个位姿) 时至少看这么大一块 (米)
const FRAMING_FILL = 0.92
const MINIMUM_VIEW_METERS = 2
const DEFAULT_ZOOM = 50

const MOUSE_BUTTONS = { LEFT: THREE.MOUSE.PAN, MIDDLE: THREE.MOUSE.PAN, RIGHT: THREE.MOUSE.PAN }
const TOUCHES = { ONE: THREE.TOUCH.PAN, TWO: THREE.TOUCH.DOLLY_PAN }

export const TOP_CAMERA = {
  position: [0, 0, CAMERA_HEIGHT] as [number, number, number],
  up: [0, 1, 0] as [number, number, number],
  near: 0,
  far: CAMERA_FAR,
  zoom: DEFAULT_ZOOM,
}

/** 图层在俯视地图里占哪一段; `index`为它在全部图层 (轨迹在前) 里的次序 */
export function topSlab(kind: SceneLayer['kind'] | 'track', index: number) {
  if (kind === 'grid') return GRID_SLAB
  if (kind === 'point_cloud' || kind === 'keypoints_3d') return POINTS_SLAB
  if (kind === 'transform') return TRANSFORM_SLAB
  return Math.min(FIRST_SHAPES_SLAB + index, TRANSFORM_SLAB - 1)
}

export function TopSlab({ slab, children }: { slab: number; children: ReactNode }) {
  return (
    <group position-z={slab} scale-z={HEIGHT_SCALE}>
      {children}
    </group>
  )
}

/**
 * 俯视相机: 拖动平移, 滚轮以光标为中心缩放, 不能倾斜; `rotation`为画面逆时针转过的角度 (度), 绕画面中心转.
 * 取景在内容首次非空, 换了基座标系或点了重新取景 (`framing`变了) 时做. 内容换了 (`contentKey`) 也重新取景, 如地图比足迹晚到;
 * 但人动过画面或在专注模式 (`isFocused`) 时不取, 免得把正看的地方弄丢
 */
export function TopCameraRig({
  framing,
  contentKey,
  rotation,
  isFocused,
  computeBounds,
}: {
  framing: string
  contentKey: string
  rotation: number
  isFocused: boolean
  computeBounds: () => THREE.Box3
}) {
  const getThree = useThree((state) => state.get)
  const invalidate = useThree((state) => state.invalidate)
  const controlsRef = useRef<ComponentRef<typeof OrbitControls>>(null)
  const framedRef = useRef<{ framing: string; contentKey: string } | null>(null)
  const isMovedRef = useRef(false)

  useEffect(() => {
    const { camera } = getThree()
    const angle = THREE.MathUtils.degToRad(rotation)
    // 画面逆时针转, 即相机的上方顺时针转
    camera.up.set(Math.sin(angle), Math.cos(angle), 0)
    controlsRef.current?.update()
    invalidate()
  }, [getThree, rotation, invalidate])

  useEffect(() => {
    const framed = framedRef.current
    if (framed?.framing === framing && (framed.contentKey === contentKey || isMovedRef.current || isFocused)) return
    const bounds = computeBounds()
    if (bounds.isEmpty()) return
    framedRef.current = { framing, contentKey }
    isMovedRef.current = false
    const { camera, size } = getThree()
    const extent = bounds.getSize(new THREE.Vector3())
    const center = bounds.getCenter(new THREE.Vector3())
    const angle = THREE.MathUtils.degToRad(rotation)
    const [cosine, sine] = [Math.abs(Math.cos(angle)), Math.abs(Math.sin(angle))]
    // 转过之后内容在画面上的宽高 (米)
    const width = Math.max(extent.x * cosine + extent.y * sine, MINIMUM_VIEW_METERS)
    const height = Math.max(extent.x * sine + extent.y * cosine, MINIMUM_VIEW_METERS)
    const zoom = FRAMING_FILL * Math.min(size.width / width, size.height / height)
    camera.position.set(center.x, center.y, CAMERA_HEIGHT)
    ;(camera as THREE.OrthographicCamera).zoom = THREE.MathUtils.clamp(zoom, MINIMUM_ZOOM, MAXIMUM_ZOOM)
    camera.updateProjectionMatrix()
    controlsRef.current?.target.set(center.x, center.y, 0)
    controlsRef.current?.update()
    invalidate()
  })

  return (
    <OrbitControls
      ref={controlsRef}
      makeDefault
      enableRotate={false}
      enableDamping={false}
      screenSpacePanning
      zoomToCursor
      minZoom={MINIMUM_ZOOM}
      maxZoom={MAXIMUM_ZOOM}
      mouseButtons={MOUSE_BUTTONS}
      touches={TOUCHES}
      onStart={() => {
        isMovedRef.current = true
      }}
    />
  )
}

/**
 * 光标处的平面坐标, 直接写进`outputRef`. 坐标系为`frame` (一般为地图的), 换算不了时为基座标系: 沿竖直方向投到该坐标系的
 * 地面 (z=0) 上. 光标不动而画面或TF在动时也跟着变
 */
export function CursorCoordinates({
  frame,
  baseFrame,
  framesRef,
  outputRef,
}: {
  frame: string | null
  baseFrame: string | null
  framesRef: RefObject<FrameResolver | null>
  outputRef: RefObject<HTMLElement | null>
}) {
  const camera = useThree((state) => state.camera)
  const canvas = useThree((state) => state.gl.domElement)
  const pointerRef = useRef<{ x: number; y: number } | null>(null)

  const show = useCallback(() => {
    const output = outputRef.current
    if (!output) return
    const pointer = pointerRef.current
    if (!pointer) {
      output.textContent = ''
      return
    }
    const rect = canvas.getBoundingClientRect()
    const x = ((pointer.x - rect.left) / rect.width) * 2 - 1
    const y = 1 - ((pointer.y - rect.top) / rect.height) * 2
    const point = new THREE.Vector3(x, y, 0).unproject(camera).setZ(0)
    const matrix = frame === null ? null : (framesRef.current?.matrixOf(frame) ?? null)
    if (matrix) {
      const inverse = matrix.clone().invert()
      point.applyMatrix4(inverse)
      const down = new THREE.Vector3(0, 0, -1).transformDirection(inverse)
      point.addScaledVector(down, -point.z / down.z)
    }
    output.textContent = `${(matrix ? frame : baseFrame) ?? ''} x ${point.x.toFixed(3)} y ${point.y.toFixed(3)}`
  }, [camera, canvas, frame, baseFrame, framesRef, outputRef])

  useEffect(() => {
    const onMove = (event: PointerEvent) => {
      pointerRef.current = { x: event.clientX, y: event.clientY }
      show()
    }
    const onLeave = () => {
      pointerRef.current = null
      show()
    }
    canvas.addEventListener('pointermove', onMove)
    canvas.addEventListener('pointerleave', onLeave)
    return () => {
      canvas.removeEventListener('pointermove', onMove)
      canvas.removeEventListener('pointerleave', onLeave)
    }
  }, [canvas, show])

  // 按需渲染, 画面或TF变了才有新的一帧
  useFrame(() => {
    if (pointerRef.current) show()
  })
  return null
}
