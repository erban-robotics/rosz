import { Html } from '@react-three/drei'
import { useFrame } from '@react-three/fiber'
import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import * as THREE from 'three'
import { GridLayer3d } from './GridLayer3d'
import { placeObject, type Placer, TopViewContext, usePlacement } from './placement'
import { colorByHeight, heightRange, POINT_CLOUD_DECAY_SECONDS } from './point-cloud-style'
import {
  indexAtOrBefore,
  type PointsFrame,
  type SceneLayer,
  type ScenePointsLayer,
  type ScenePoseLayer,
  type SceneTransformLayer,
} from './scene-layers'
import { ShapesLayer3d } from './ShapesLayer3d'
import { edgeAt, transformIndex } from './tf-graph'
import type { FrameResolver } from './tf-tree'

// 位姿与坐标变换的坐标轴长 (米), 比原点坐标轴短, 免得混淆
const POSE_AXIS_LENGTH_METERS = 0.06
// 俯视地图按房间大小看, 坐标轴在屏幕上至少这么长 (像素)
const MINIMUM_AXIS_PIXELS = 24
// 坐标系到其父坐标系的连线
const LINK_COLOR = 0x8a8a8a
// 点的屏幕尺寸 (像素), 不随远近缩放 (仿RViz的Flat Squares, 画成方块); 3D关键点画得大些
const POINT_SIZE_PIXELS = 3
const KEYPOINT_SIZE_PIXELS = 8

function sameList<Item>(first: Item[], second: Item[]) {
  return first.length === second.length && first.every((item, index) => item === second[index])
}

// 换掉物体的几何并释放旧的 (旧几何的GPU缓冲随之删掉; 只换属性不释放会每帧漏一份)
function replaceGeometry(object: THREE.Points | THREE.LineSegments, geometry: THREE.BufferGeometry) {
  const previous = object.geometry
  object.geometry = geometry
  previous.dispose()
}

// 连线的端点: 缓冲够用就原地改写, 不够才换更大的
function setLinks(links: THREE.LineSegments, segments: number[]) {
  let attribute = links.geometry.getAttribute('position') as THREE.BufferAttribute | undefined
  if (!attribute || attribute.array.length < segments.length) {
    attribute = new THREE.BufferAttribute(new Float32Array(Math.max(segments.length * 2, 6)), 3)
    const geometry = new THREE.BufferGeometry()
    geometry.setAttribute('position', attribute)
    replaceGeometry(links, geometry)
  }
  ;(attribute.array as Float32Array).set(segments)
  attribute.needsUpdate = true
  links.geometry.setDrawRange(0, segments.length / 3)
}

// 一组短坐标轴, 父物体定位姿
function PoseAxes() {
  const isTopView = useContext(TopViewContext)
  const axesRef = useRef<THREE.AxesHelper>(null)
  useFrame(({ camera }) => {
    if (isTopView) axesRef.current?.scale.setScalar(Math.max(MINIMUM_AXIS_PIXELS / (POSE_AXIS_LENGTH_METERS * camera.zoom), 1))
  })
  return <axesHelper ref={axesRef} args={[POSE_AXIS_LENGTH_METERS]} />
}

/**
 * 坐标变换: 该时刻有变换的各子坐标系与其父坐标系画一组短坐标轴并标名字, 子到父画连线. 坐标系集合变了才经React重渲,
 * 位姿直接写矩阵. 名字带底色, 落在近白的地图或点云上也看得清.
 */
function TransformLayer3d({ layer }: { layer: SceneTransformLayer }) {
  const index = useMemo(() => transformIndex(layer), [layer])
  const [shown, setShown] = useState<string[]>([])
  const groups = useRef(new Map<string, THREE.Group>())
  const lastFrames = useRef<FrameResolver | null>(null)
  const links = useMemo(() => {
    const segments = new THREE.LineSegments(new THREE.BufferGeometry(), new THREE.LineBasicMaterial({ color: LINK_COLOR }))
    segments.frustumCulled = false
    return segments
  }, [])
  useEffect(
    () => () => {
      links.geometry.dispose()
      ;(links.material as THREE.Material).dispose()
    },
    [links],
  )

  const place = useCallback<Placer>(
    (time, frames) => {
      lastFrames.current = frames
      const visible = new Set<string>()
      const segments: number[] = []
      const origin = new THREE.Vector3()
      for (const [child, track] of index) {
        const found = edgeAt(track, time)
        const childMatrix = found && frames.matrixOf(child)
        if (!found || !childMatrix) continue
        visible.add(child)
        const parentMatrix = frames.matrixOf(found.edge.parent)
        if (!parentMatrix) continue
        visible.add(found.edge.parent)
        segments.push(...origin.setFromMatrixPosition(parentMatrix).toArray())
        segments.push(...origin.setFromMatrixPosition(childMatrix).toArray())
      }
      setLinks(links, segments)
      for (const [frame, group] of groups.current) placeObject(group, frames.matrixOf(frame))
      const next = [...visible].sort()
      setShown((previous) => (sameList(previous, next) ? previous : next))
    },
    [index, links],
  )
  usePlacement(place)

  // 新显示的坐标系挂上时按上次的TF树摆好, 不等下一次摆放
  const attach = useCallback((frame: string, group: THREE.Group | null) => {
    if (!group) {
      groups.current.delete(frame)
      return
    }
    groups.current.set(frame, group)
    if (lastFrames.current) placeObject(group, lastFrames.current.matrixOf(frame))
  }, [])

  return (
    <>
      <primitive object={links} />
      {shown.map((frame) => (
        <group key={frame} ref={(group) => attach(frame, group)} matrixAutoUpdate={false}>
          <PoseAxes />
          <Html
            className="pointer-events-none rounded-sm bg-surface-2/90 px-1 font-mono text-[11px] whitespace-nowrap text-foreground-secondary"
            style={{ transform: 'translate(4px, -50%)' }}
          >
            {frame}
          </Html>
        </group>
      ))}
    </>
  )
}

// 位姿: 在该时刻的位置与朝向画一组短坐标轴
function PoseLayer3d({ layer }: { layer: ScenePoseLayer }) {
  const groupRef = useRef<THREE.Group>(null)
  const place = useCallback<Placer>(
    (time, frames) => {
      const sample = layer.samples[indexAtOrBefore(layer.samples, time)]
      const base = sample ? frames.matrixOf(layer.frame) : null
      const pose =
        base &&
        new THREE.Matrix4()
          .compose(new THREE.Vector3(...sample.position), new THREE.Quaternion(...sample.orientation), new THREE.Vector3(1, 1, 1))
          .premultiply(base)
      placeObject(groupRef.current, pose)
    },
    [layer],
  )
  usePlacement(place)
  return (
    <group ref={groupRef} matrixAutoUpdate={false}>
      <PoseAxes />
    </group>
  )
}

// 3D关键点: 该时刻的一帧点, 换帧时换几何的数据 (直接用换算好的Float32Array, 不复制)
function KeypointsLayer3d({ layer, color }: { layer: ScenePointsLayer; color: string }) {
  const pointsRef = useRef<THREE.Points>(null)
  const shownRef = useRef<PointsFrame | null>(null)
  const place = useCallback<Placer>(
    (time, frames) => {
      const object = pointsRef.current
      if (!object) return
      const sample = layer.samples[indexAtOrBefore(layer.samples, time)]
      placeObject(object, sample ? frames.matrixOf(sample.points.frame) : null)
      if (!sample) return
      const material = object.material as THREE.PointsMaterial
      // 图层颜色变了 (增减图层) 时React会把它设回材质, 每次都要换回来, 否则与点自带的颜色相乘
      material.color.set(sample.points.colors ? 0xffffff : color)
      if (shownRef.current === sample.points) return
      shownRef.current = sample.points
      const { positions, colors } = sample.points
      const geometry = new THREE.BufferGeometry()
      geometry.setAttribute('position', new THREE.BufferAttribute(positions, 3))
      if (colors) geometry.setAttribute('color', new THREE.BufferAttribute(colors, 3))
      replaceGeometry(object, geometry)
      if (material.vertexColors !== (colors !== null)) {
        material.vertexColors = colors !== null
        material.needsUpdate = true
      }
    },
    [layer, color],
  )
  usePlacement(place)
  return (
    <points ref={pointsRef} matrixAutoUpdate={false} frustumCulled={false}>
      <bufferGeometry />
      <pointsMaterial color={color} size={KEYPOINT_SIZE_PIXELS} sizeAttenuation={false} />
    </points>
  )
}

// 一帧点云换到基座标系后的点位置 (按帧首次画出时的TF换算, 之后TF再变也不动, 叠着画的旧帧留在当时的位置)
type PlacedCloud = { positions: Float32Array; colors: Float32Array | null }

function placeCloud({ positions, colors }: PointsFrame, matrix: THREE.Matrix4): PlacedCloud {
  const placed = new Float32Array(positions)
  new THREE.BufferAttribute(placed, 3).applyMatrix4(matrix)
  return { positions: placed, colors }
}

/**
 * 点云: 叠画最近`POINT_CLOUD_DECAY_SECONDS`内的帧 (仿RViz的Decay Time), 各帧按首次画出时的TF换到基座标系, 合成一份几何.
 * 点自带颜色的用其颜色, 没带的按在基座标系的高度用turbo上色, 范围取所叠点高度的分位数. 点为固定像素的方块.
 * 所叠的帧变了才重建几何
 */
function PointCloudLayer3d({ layer }: { layer: ScenePointsLayer }) {
  const pointsRef = useRef<THREE.Points>(null)
  const placedRef = useRef(new WeakMap<PointsFrame, PlacedCloud>())
  const shownRef = useRef<PlacedCloud[]>([])
  const place = useCallback<Placer>(
    (time, frames) => {
      const object = pointsRef.current
      if (!object) return
      const shown: PlacedCloud[] = []
      for (let index = indexAtOrBefore(layer.samples, time); index >= 0; index -= 1) {
        const { time: sampleTime, points } = layer.samples[index]
        if (sampleTime < time - POINT_CLOUD_DECAY_SECONDS) break
        let placed = placedRef.current.get(points)
        if (!placed) {
          const matrix = frames.matrixOf(points.frame)
          if (!matrix) continue
          placed = placeCloud(points, matrix)
          placedRef.current.set(points, placed)
        }
        shown.push(placed)
      }
      object.visible = shown.length > 0
      if (sameList(shownRef.current, shown)) return
      shownRef.current = shown
      const positions = new Float32Array(shown.reduce((sum, cloud) => sum + cloud.positions.length, 0))
      let offset = 0
      for (const cloud of shown) {
        positions.set(cloud.positions, offset)
        offset += cloud.positions.length
      }
      const range = heightRange(shown.flatMap((cloud) => (cloud.colors ? [] : [cloud.positions])))
      const colors = new Float32Array(positions.length)
      offset = 0
      for (const cloud of shown) {
        colors.set(cloud.colors ?? colorByHeight(cloud.positions, range!), offset)
        offset += cloud.positions.length
      }
      const geometry = new THREE.BufferGeometry()
      geometry.setAttribute('position', new THREE.BufferAttribute(positions, 3))
      geometry.setAttribute('color', new THREE.BufferAttribute(colors, 3))
      replaceGeometry(object, geometry)
    },
    [layer],
  )
  usePlacement(place)
  return (
    <points ref={pointsRef} frustumCulled={false}>
      <bufferGeometry />
      <pointsMaterial vertexColors size={POINT_SIZE_PIXELS} sizeAttenuation={false} />
    </points>
  )
}

/**
 * 3D场景里的一个空间图层: 坐标变换画TF树的坐标系, 位姿画坐标轴, 点云画点, 3D关键点画大点,
 * 栅格画贴图平面, 图形 (路径, 多边形, 位姿箭头, Marker) 合批画. 都取播放时刻当时或之前最近的一条,
 * 经TF树换算到基座标系, 换算不了的不画.
 */
export function SpatialLayer3d({ layer, color }: { layer: SceneLayer; color: string }) {
  if (layer.kind === 'transform') return <TransformLayer3d layer={layer} />
  if (layer.kind === 'pose') return <PoseLayer3d layer={layer} />
  if (layer.kind === 'grid') return <GridLayer3d layer={layer} />
  if (layer.kind === 'shapes') return <ShapesLayer3d layer={layer} color={color} />
  if (layer.kind === 'point_cloud') return <PointCloudLayer3d layer={layer} />
  return <KeypointsLayer3d layer={layer} color={color} />
}
