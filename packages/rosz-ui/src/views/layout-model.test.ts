import { expect, test } from 'vitest'
import type { ChannelInfo } from '../data-source/types'
import type { ViewSpec } from './catalog'
import { toggleChannel, visibleChannels } from './layout-model'

const GRID: ChannelInfo = { id: '/map', kind: 'spatial', name: '/map', type: 'nav_msgs/msg/OccupancyGrid' }
const PLAN: ChannelInfo = { id: '/plan', kind: 'message', name: '/plan', type: 'nav_msgs/msg/Path' }
const TF: ChannelInfo = { id: '/tf', kind: 'spatial', name: '/tf', type: 'tf2_msgs/msg/TFMessage' }
const CLOUD: ChannelInfo = { id: '/cloud', kind: 'spatial', name: '/cloud', type: 'sensor_msgs/msg/PointCloud2' }
const MARKERS: ChannelInfo = { id: '/markers', kind: 'spatial', name: '/markers', type: 'visualization_msgs/msg/MarkerArray' }
const CATALOG = [GRID, PLAN, TF, CLOUD, MARKERS]
const MAP: ViewSpec = { type: 'scene3d', projection: 'top', layers: [{ kind: 'map' }] }

const names = (view: ViewSpec) => visibleChannels(view, CATALOG).map((channel) => channel.name)

test('地图图层按数据类型选: 有栅格与路径, 没有坐标变换, 点云与Marker', () => {
  expect(names(MAP)).toEqual(['/map', '/plan'])
})

test('从按类型选中的话题里去掉一个, 其余仍在; 可再加回, 也可另加别的类型', () => {
  const withoutMap = toggleChannel(MAP, GRID, CATALOG)
  expect(names(withoutMap)).toEqual(['/plan'])
  expect(names(toggleChannel(withoutMap, GRID, CATALOG))).toEqual(['/plan', '/map'])
  expect(names(toggleChannel(MAP, CLOUD, CATALOG))).toEqual(['/map', '/plan', '/cloud'])
})

test('去掉最后一个话题后仍有绑定 (没有绑定的视图不合schema, 整份布局会作废)', () => {
  const view = toggleChannel({ type: 'scene3d', layers: [{ kind: 'drawable', name: '/map' }] }, GRID, CATALOG)
  expect(names(view)).toEqual([])
  expect(view.layers.length).toBeGreaterThan(0)
})
