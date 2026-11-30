import { useCallback, useEffect, useRef } from 'react'
import * as THREE from 'three'
import { type GridSample, MAX_GRID_SIDE } from './grid-merge'
import { placeObject, type Placer, poseMatrix, usePlacement } from './placement'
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

type GridMesh = THREE.Mesh<THREE.BufferGeometry, THREE.MeshBasicMaterial>

// 把栅格按配色写进平面的贴图; 尺寸不变时贴图原地改写
function paint(mesh: GridMesh, grid: GridSample, palette: GridPalette) {
  const { width, height, data } = grid
  mesh.renderOrder = drawOrder(palette, grid)
  let texture = mesh.material.map as THREE.DataTexture | null
  if (texture?.image.width !== width || texture.image.height !== height) {
    texture?.dispose()
    texture = new THREE.DataTexture(new Uint8Array(width * height * 4), width, height)
    texture.colorSpace = THREE.SRGBColorSpace
    texture.magFilter = THREE.NearestFilter
    texture.minFilter = THREE.LinearMipmapLinearFilter
    texture.generateMipmaps = true
    mesh.material.map = texture
    mesh.material.needsUpdate = true
  }
  const pixels = new Uint32Array((texture.image.data as Uint8Array).buffer)
  const cells = new Uint8Array(data.buffer, data.byteOffset, data.length)
  const table = COLOR_TABLES[palette]
  for (let index = 0; index < cells.length; index += 1) pixels[index] = table[cells[index]]
  texture.needsUpdate = true
}

/**
 * 栅格: 按配色换成RGBA贴图画在平面上. 放大看是清楚的格子, 缩小看用多级贴图, 一格厚的墙不会闪没.
 * 不写深度并略往后推, 地面上的线与图形总画在它上面
 */
export function GridLayer3d({ layer }: { layer: SceneGridLayer }) {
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
      paint(mesh, grid, layer.palette)
    },
    [layer],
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
      />
    </mesh>
  )
}
