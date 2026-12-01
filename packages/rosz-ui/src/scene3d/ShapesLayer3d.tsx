import { useFrame } from '@react-three/fiber'
import { useCallback, useContext, useEffect, useMemo, useRef } from 'react'
import * as THREE from 'three'
import { LineMaterial } from 'three/examples/jsm/lines/LineMaterial.js'
import { LineSegments2 } from 'three/examples/jsm/lines/LineSegments2.js'
import { LineSegmentsGeometry } from 'three/examples/jsm/lines/LineSegmentsGeometry.js'
import { placeObject, type Placer, poseMatrix, TopViewContext, usePlacement } from './placement'
import { indexAtOrBefore, type SceneShapesLayer } from './scene-layers'
import type { Rgb, Shape, ShapesSample } from './shapes'

// 没给线宽 (米) 的线的屏幕宽度 (像素)
const LINE_WIDTH_PIXELS = 2.5
// 俯视地图里按米定宽的线至少这么宽 (像素), 缩小时不会闪没
const MINIMUM_LINE_WIDTH_PIXELS = 1
// 不透明度取到这一档: 同一档的合成一批画
const OPACITY_STEP = 0.05
// 基本几何都为单位尺寸, 各实例按矩阵缩放. 球的面数从简: 数千个Marker时一个球80个三角形
const SPHERE = new THREE.IcosahedronGeometry(0.5, 1)
// 杆与箭头沿x轴, 从原点到x=1, 直径1
const SHAFT = new THREE.CylinderGeometry(0.5, 0.5, 1, 12).rotateZ(-Math.PI / 2).translate(0.5, 0, 0)
const HEAD = new THREE.ConeGeometry(0.5, 1, 12).rotateZ(-Math.PI / 2).translate(0.5, 0, 0)

type Instances = { geometry: THREE.BufferGeometry; matrices: THREE.Matrix4[]; colors: THREE.Color[] }
type Lines = { width: number | null; positions: number[]; colors: number[] }
// 一个坐标系里的图形: 按样式分批, 键为样式
type Batches = { instances: Map<string, Instances & { opacity: number }>; lines: Map<string, Lines & { opacity: number }> }

function toColor(color: Rgb | null | undefined, fallback: THREE.Color) {
  return color ? new THREE.Color().setRGB(...color, THREE.SRGBColorSpace) : fallback
}

function getOrCreate<Value>(map: Map<string, Value>, key: string, create: () => Value) {
  let value = map.get(key)
  if (value === undefined) {
    value = create()
    map.set(key, value)
  }
  return value
}

// 一条折线拆成首尾相接的线段, 端点换算到图形所在坐标系
function addLine(lines: Lines, shape: Extract<Shape, { kind: 'line' }>, fallback: THREE.Color) {
  const matrix = poseMatrix(shape.position, shape.orientation)
  const points = shape.points.map((point) => new THREE.Vector3(...point).applyMatrix4(matrix))
  const colors = shape.points.map((_, index) => toColor(shape.pointColors?.[index] ?? shape.color, fallback))
  for (let index = 1; index < points.length; index += 1) {
    lines.positions.push(...points[index - 1].toArray(), ...points[index].toArray())
    lines.colors.push(...colors[index - 1].toArray(), ...colors[index].toArray())
  }
}

// 图形按坐标系与样式分批
function batchShapes(shapes: Shape[], fallback: THREE.Color) {
  const byFrame = new Map<string, Batches>()
  for (const shape of shapes) {
    const opacity = Math.min(Math.round(shape.opacity / OPACITY_STEP) * OPACITY_STEP, 1)
    if (!(opacity > 0)) continue
    const { instances, lines } = getOrCreate(byFrame, shape.frame, () => ({ instances: new Map(), lines: new Map() }))
    if (shape.kind === 'line') {
      const key = `${shape.width}/${opacity}`
      addLine(
        getOrCreate(lines, key, () => ({ width: shape.width, opacity, positions: [], colors: [] })),
        shape,
        fallback,
      )
      continue
    }
    const add = (name: string, geometry: THREE.BufferGeometry, matrix: THREE.Matrix4) => {
      const batch = getOrCreate(instances, `${name}/${opacity}`, () => ({ geometry, opacity, matrices: [], colors: [] }))
      batch.matrices.push(matrix)
      batch.colors.push(toColor(shape.color, fallback))
    }
    if (shape.kind === 'ellipsoid') {
      add('sphere', SPHERE, poseMatrix(shape.position, shape.orientation, new THREE.Vector3(...shape.size)))
      continue
    }
    const { length, headLength, shaftDiameter, headDiameter } = shape
    const shaftLength = length - headLength
    add('shaft', SHAFT, poseMatrix(shape.position, shape.orientation, new THREE.Vector3(shaftLength, shaftDiameter, shaftDiameter)))
    const head = poseMatrix(shape.position, shape.orientation)
      .multiply(new THREE.Matrix4().makeTranslation(shaftLength, 0, 0))
      .scale(new THREE.Vector3(headLength, headDiameter, headDiameter))
    add('head', HEAD, head)
  }
  return byFrame
}

/**
 * 材质按样式留着复用: 每帧换图形时若跟着换材质, 着色器会反复重编.
 * LineMaterial按米定宽 (`worldUnits`) 的算法假定是透视相机 (视线都从相机出发), 正交视角下宽度不对; 俯视地图 (`isTopView`)
 * 里改按像素画, 由`scaleLines`随缩放换算宽度
 */
function createMaterials(isTopView: boolean) {
  const meshes = new Map<string, THREE.MeshBasicMaterial>()
  const lines = new Map<string, LineMaterial>()
  return {
    mesh: (opacity: number) =>
      getOrCreate(meshes, `${opacity}`, () => new THREE.MeshBasicMaterial({ opacity, transparent: opacity < 1, depthWrite: opacity === 1 })),
    line: (width: number | null, opacity: number) =>
      getOrCreate(
        lines,
        `${width}/${opacity}`,
        () =>
          new LineMaterial({
            linewidth: width ?? LINE_WIDTH_PIXELS,
            worldUnits: width !== null && !isTopView,
            vertexColors: true,
            opacity,
            // 不透明的也放进透明一批, 在栅格之后画: 按米定宽的线有一部分面片低于地面, 先画会被栅格盖掉一截
            transparent: true,
            depthWrite: opacity === 1,
          }),
      ),
    // `zoom`为每米多少像素
    scaleLines(zoom: number) {
      for (const [key, material] of lines) {
        const width = Number.parseFloat(key)
        if (!Number.isNaN(width)) material.linewidth = Math.max(width * zoom, MINIMUM_LINE_WIDTH_PIXELS)
      }
    },
    dispose() {
      for (const material of [...meshes.values(), ...lines.values()]) material.dispose()
    },
  }
}

// 放掉一组图形的GPU缓冲 (单位几何与材质是共用的, 不放)
function clear(root: THREE.Group) {
  for (const group of root.children)
    for (const object of group.children) {
      if (object instanceof THREE.InstancedMesh) object.dispose()
      else (object as LineSegments2).geometry.dispose()
    }
  root.clear()
}

/**
 * 图形: 同坐标系同样式的合成一批, 球与箭头用实例化渲染, 折线合成一组线段, 数千个Marker只有几次绘制. 换帧或有图形到期时重建,
 * 其余时候只按坐标系摆放
 */
export function ShapesLayer3d({ layer, color }: { layer: SceneShapesLayer; color: string }) {
  const rootRef = useRef<THREE.Group>(null)
  const shownRef = useRef<{ shapes: ShapesSample; color: string; nextExpiry: number } | null>(null)
  const isTopView = useContext(TopViewContext)
  const materials = useMemo(() => createMaterials(isTopView), [isTopView])
  useFrame(({ camera }) => {
    if (isTopView) materials.scaleLines(camera.zoom)
  })
  useEffect(() => {
    const root = rootRef.current
    return () => {
      if (root) clear(root)
      shownRef.current = null
      materials.dispose()
    }
  }, [materials])

  const build = useCallback(
    (root: THREE.Group, shapes: Shape[]) => {
      clear(root)
      for (const [frame, { instances, lines }] of batchShapes(shapes, new THREE.Color(color))) {
        const group = new THREE.Group()
        group.name = frame
        group.matrixAutoUpdate = false
        for (const { geometry, opacity, matrices, colors } of instances.values()) {
          const mesh = new THREE.InstancedMesh(geometry, materials.mesh(opacity), matrices.length)
          matrices.forEach((matrix, index) => mesh.setMatrixAt(index, matrix))
          colors.forEach((instanceColor, index) => mesh.setColorAt(index, instanceColor))
          mesh.frustumCulled = false
          group.add(mesh)
        }
        for (const { width, opacity, positions, colors } of lines.values()) {
          const geometry = new LineSegmentsGeometry().setPositions(positions).setColors(colors)
          const segments = new LineSegments2(geometry, materials.line(width, opacity))
          segments.frustumCulled = false
          group.add(segments)
        }
        root.add(group)
      }
    },
    [color, materials],
  )

  const place = useCallback<Placer>(
    (time, frames) => {
      const root = rootRef.current
      if (!root) return
      const sample = layer.samples[indexAtOrBefore(layer.samples, time)]?.shapes
      root.visible = sample !== undefined
      if (!sample) return
      const shown = shownRef.current
      if (shown?.shapes !== sample || shown.color !== color || time >= shown.nextExpiry) {
        const alive = sample.shapes.filter(({ expires }) => expires === undefined || expires > time)
        const nextExpiry = alive.reduce((earliest, { expires }) => Math.min(earliest, expires ?? Infinity), Infinity)
        build(root, alive)
        shownRef.current = { shapes: sample, color, nextExpiry }
      }
      for (const group of root.children) placeObject(group, frames.matrixOf(group.name))
    },
    [layer, color, build],
  )
  usePlacement(place)
  return <group ref={rootRef} dispose={null} />
}
