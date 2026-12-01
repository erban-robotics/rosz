import { useCallback, useContext, useEffect, useRef } from 'react'
import * as THREE from 'three'
import { type GridSample, halveGrid, MAX_GRID_SIDE } from './grid-merge'
import { placeObject, type Placer, poseMatrix, TopViewContext, usePlacement } from './placement'
import { type GridPalette, indexAtOrBefore, type SceneGridLayer } from './scene-layers'

// 占据值: 100为占据 (代价地图的致命障碍), 99为代价地图的内切障碍, -1 (按无符号字节为255) 为未知
const OCCUPIED = 100
const INSCRIBED = 99
const UNKNOWN = 255
// 代价地图叠在地图上看: 整层半透明, 未知区更淡, 免得盖住地图
const COSTMAP_ALPHA = 170
const COSTMAP_UNKNOWN_ALPHA = 50

type Rgba = [number, number, number, number]

// 地图: 空闲近白, 占据黑, 其间为灰, 未知灰绿 (同RViz)
function mapColor(value: number): Rgba {
  if (value > OCCUPIED) return [112, 137, 134, 255]
  const level = Math.round(235 * (1 - value / OCCUPIED))
  return [level, level, level, 255]
}

// 代价地图 (同RViz): 空闲透明, 代价由蓝到红, 内切障碍青, 致命障碍品红
function costmapColor(value: number): Rgba {
  if (value === 0) return [0, 0, 0, 0]
  if (value === INSCRIBED) return [0, 255, 255, COSTMAP_ALPHA]
  if (value === OCCUPIED) return [255, 0, 255, COSTMAP_ALPHA]
  if (value > OCCUPIED) return [112, 137, 134, COSTMAP_UNKNOWN_ALPHA]
  const level = Math.round((255 * value) / OCCUPIED)
  return [level, 0, 255 - level, COSTMAP_ALPHA]
}

// 格值的无符号字节 -> 颜色. 约定之外的值 (101到254) 按未知
function colorTable(colorOf: (value: number) => Rgba) {
  return new Uint32Array(
    Uint8Array.from(Array.from({ length: 256 }, (_, value) => colorOf(value > OCCUPIED ? UNKNOWN : value)).flat()).buffer,
  )
}

const COLOR_TABLES: Record<GridPalette, Uint32Array> = {
  map: colorTable(mapColor),
  costmap: colorTable(costmapColor),
}

// 单位平面, 左下角在原点: 第0格即在左下角, 贴图第0行也在下, 不必翻转
const PLANE = new THREE.PlaneGeometry(1, 1).translate(0.5, 0.5, 0)

// 同一平面上的栅格按画的先后叠: 代价地图在地图上, 同类里面积小的 (局部代价地图) 在大的上. 都在其余透明物体之前画
function drawOrder(palette: GridPalette, { width, height, resolution }: GridSample) {
  const area = width * height * resolution ** 2
  return (palette === 'costmap' ? -1 : -2) - area / (1 + area)
}

// 俯视地图: 取格子不小于一个像素的那级贴图里最近的一格 (偏半级后四舍五入即向上取整), 墙总有整像素的原色. 若按相邻格与相邻级
// 插值, 一格厚的墙会和旁边的空闲混成接近空闲的颜色; 若取更细的一级, 像素之间会漏掉墙
function sampleCoarserLevel(shader: { fragmentShader: string }) {
  const sampling = THREE.ShaderChunk.map_fragment.replace('texture2D( map, vMapUv )', 'texture2D( map, vMapUv, 0.5 )')
  shader.fragmentShader = shader.fragmentShader.replace('#include <map_fragment>', sampling)
}

type GridMesh = THREE.Mesh<THREE.BufferGeometry, THREE.MeshBasicMaterial>

type Level = { width: number; height: number; data: Uint8Array }

function createLevel(width: number, height: number): Level {
  return { width, height, data: new Uint8Array(width * height * 4) }
}

// 各级贴图的尺寸, 每级长宽减半到1x1
function createLevels(width: number, height: number) {
  const levels = [createLevel(width, height)]
  for (let last = levels[0]; last.width > 1 || last.height > 1; last = levels.at(-1)!)
    levels.push(createLevel(Math.max(last.width >> 1, 1), Math.max(last.height >> 1, 1)))
  return levels
}

function colorize(level: Level, data: Int8Array, table: Uint32Array) {
  const pixels = new Uint32Array(level.data.buffer)
  const cells = new Uint8Array(data.buffer, data.byteOffset, data.length)
  for (let index = 0; index < cells.length; index += 1) pixels[index] = table[cells[index]]
}

// 把栅格按配色写进平面的贴图; 尺寸不变时贴图原地改写. 俯视地图的多级贴图自己逐级缩 (见`halveGrid`), 3D场景由显卡取平均并插值
function paint(mesh: GridMesh, grid: GridSample, palette: GridPalette, isTopView: boolean) {
  const { width, height } = grid
  mesh.renderOrder = drawOrder(palette, grid)
  let texture = mesh.material.map as THREE.DataTexture | null
  if (texture?.image.width !== width || texture.image.height !== height) {
    texture?.dispose()
    const levels = isTopView ? createLevels(width, height) : [createLevel(width, height)]
    texture = new THREE.DataTexture(levels[0].data, width, height)
    texture.colorSpace = THREE.SRGBColorSpace
    texture.magFilter = THREE.NearestFilter
    texture.minFilter = isTopView ? THREE.NearestMipmapNearestFilter : THREE.LinearMipmapLinearFilter
    texture.generateMipmaps = !isTopView
    if (isTopView) texture.mipmaps = levels as unknown as typeof texture.mipmaps
    mesh.material.map = texture
    mesh.material.needsUpdate = true
  }
  const levels = isTopView ? (texture.mipmaps as unknown as Level[]) : [texture.image as unknown as Level]
  let cells: { width: number; height: number; data: Int8Array } = grid
  levels.forEach((level, index) => {
    if (index > 0) cells = halveGrid(cells)
    colorize(level, cells.data, COLOR_TABLES[palette])
  })
  texture.needsUpdate = true
}

/**
 * 栅格: 按配色换成RGBA贴图画在平面上. 放大看是清楚的格子, 缩小看用多级贴图; 俯视地图缩小后一格厚的墙也不淡掉.
 * 不写深度并略往后推, 地面上的线与图形总画在它上面
 */
export function GridLayer3d({ layer }: { layer: SceneGridLayer }) {
  const isTopView = useContext(TopViewContext)
  const meshRef = useRef<GridMesh>(null)
  const shownRef = useRef<{ grid: GridSample; palette: GridPalette } | null>(null)
  useEffect(() => {
    const mesh = meshRef.current
    return () => mesh?.material.map?.dispose()
  }, [])

  const place = useCallback<Placer>(
    (time, frames) => {
      const mesh = meshRef.current
      if (!mesh) return
      const grid = layer.samples[indexAtOrBefore(layer.samples, time)]?.grid
      const base = grid && grid.width > 0 && grid.height > 0 ? frames.matrixOf(grid.frame) : null
      if (!base || Math.max(grid.width, grid.height) > MAX_GRID_SIDE) return placeObject(mesh, null)
      const size = new THREE.Vector3(grid.width * grid.resolution, grid.height * grid.resolution, 1)
      placeObject(mesh, poseMatrix(grid.origin.position, grid.origin.orientation, size).premultiply(base))
      if (shownRef.current?.grid === grid && shownRef.current.palette === layer.palette) return
      shownRef.current = { grid, palette: layer.palette }
      paint(mesh, grid, layer.palette, isTopView)
    },
    [layer, isTopView],
  )
  usePlacement(place)
  return (
    <mesh ref={meshRef} geometry={PLANE} matrixAutoUpdate={false}>
      <meshBasicMaterial
        transparent
        depthWrite={false}
        side={THREE.DoubleSide}
        polygonOffset
        polygonOffsetFactor={1}
        polygonOffsetUnits={1}
        {...(isTopView && { onBeforeCompile: sampleCoarserLevel })}
      />
    </mesh>
  )
}
