// 用法: node --test apps/view/web/test/layout.test.ts (Node 24+ 直接跑 TypeScript)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { enterFocus, focusSnapshot } from '../src/focus.ts'
import { migrateLayout } from '../src/migration.ts'

// v0.5.0 的默认布局与存储写法
const OLD_LAYOUT = {
  type: 'split',
  direction: 'row',
  children: [
    { type: 'tabs', views: ['image'], size: 3 },
    { type: 'tabs', views: ['message'], size: 2 },
  ],
} as const
const IMAGE = { type: 'image', title: '图像', layers: [{ kind: 'image_stream', visible: false }] } as const
const MESSAGE = { type: 'message', title: '消息树', layers: [{ kind: 'message', visible: false }] } as const
const OLD_BASE = JSON.stringify({ version: 1, views: { image: IMAGE, message: MESSAGE }, layout: OLD_LAYOUT })
const BASE = {
  version: 1,
  views: {
    image: IMAGE,
    message: MESSAGE,
    scene3d: { type: 'scene3d', layers: [{ kind: 'transform' }] },
    map: { type: 'scene3d', projection: 'top', layers: [{ kind: 'map' }] },
  },
  layout: { type: 'tabs', views: ['image', 'message', 'scene3d', 'map'] },
} as never

const migrate = (stored: object | undefined, topics: string[] | null, panel = {}) =>
  migrateLayout(stored as never, { topics, ...panel }, BASE, OLD_LAYOUT as never)

const layersOf = (local: ReturnType<typeof migrate>, id: string) => local!.views[id].layers
const named = (...names: string[]) => names.map((name) => ({ kind: 'drawable', name }))

test('没存过的不迁移, 用新的默认布局', () => {
  assert.equal(migrate(undefined, null), null)
})

test('旧布局: 面板里的话题与拖过的排布都在, 3D 话题, 坐标系与宽度移进右侧的 3D 视图', () => {
  const image = { ...IMAGE, layers: [...IMAGE.layers, { kind: 'image_stream', name: '/color' }] }
  const layout = { type: 'tabs', views: ['message', 'image'] }
  const local = migrate({ base: OLD_BASE, views: { image, message: MESSAGE }, layout }, ['/tf', '/map'], { frame: 'map', share: 0.8 })
  assert.equal(local!.base, JSON.stringify(BASE))
  assert.deepEqual(layersOf(local, 'image'), image.layers)
  assert.deepEqual(layersOf(local, 'scene3d').slice(1), named('/tf', '/map'))
  assert.equal((local!.views.scene3d as { frame?: string }).frame, 'map')
  assert.deepEqual(local!.layout, {
    type: 'split',
    direction: 'row',
    children: [
      { ...layout, size: 20 },
      { type: 'tabs', views: ['scene3d', 'map'], size: 80 },
    ],
  })
})

test('没动过排布的旧布局取它自己的默认排布; 没选过 3D 话题的仍是全部 TF', () => {
  const local = migrate({ base: OLD_BASE, views: { image: IMAGE, message: MESSAGE }, layout: null }, null)
  assert.deepEqual((local!.layout as { children: object[] }).children[0], { ...OLD_LAYOUT, size: 60 })
  assert.deepEqual(layersOf(local, 'scene3d'), [{ kind: 'transform' }])
})

test('只存过 3D 话题: 话题仍在; 全部移出过的不再开 3D', () => {
  assert.deepEqual(layersOf(migrate(undefined, ['/map']), 'scene3d').slice(1), named('/map'))
  const empty = migrate(undefined, [])
  assert.deepEqual(empty!.layout, OLD_LAYOUT)
  assert.equal(layersOf(empty, 'scene3d')[0].visible, false)
})

test('旧布局里已有占用了 scene3d 与 map 这两个 id 的视图 (早期 --layout 给的): 照旧留着, 3D 话题放进另取 id 的视图', () => {
  const own = { scene3d: { type: 'scene3d', layers: named('/points') }, map: { type: 'message', layers: [{ kind: 'message' }] } }
  const layout = { type: 'tabs', views: ['scene3d', 'map'] }
  const local = migrate({ base: OLD_BASE, views: own, layout }, ['/plan'])
  assert.deepEqual([local!.views.scene3d, local!.views.map], [own.scene3d, own.map])
  const [, column] = (local!.layout as { children: { views: string[] }[] }).children
  assert.equal(column.views.length, 1)
  assert.deepEqual(layersOf(local, column.views[0]).slice(1), named('/plan'))
})

test('已迁移过的布局不因旧的 3D 话题还在存储里而被盖掉', () => {
  const scene3d = { type: 'scene3d', layers: named('/plan') }
  const current = { base: JSON.stringify(BASE), views: { scene3d }, layout: null }
  assert.equal(migrate(current, ['/tf']), null)
  // 以后默认布局再变: 也保留人选过的
  const layout = { type: 'tabs', views: ['scene3d'] }
  const earlier = JSON.stringify({ ...(BASE as object), layout })
  const local = migrate({ base: earlier, views: { scene3d }, layout }, ['/tf'])
  assert.deepEqual(layersOf(local, 'scene3d'), named('/plan'))
  assert.deepEqual(local!.layout, layout)
})

test('专注模式: 退出即撤掉; 后进入的顶替先进入的, 先进入的再退出不影响它', () => {
  const exitPick = enterFocus('map', [{ kind: 'drawable', name: '/map' }])
  const exitErase = enterFocus('map', [{ kind: 'map' }])
  exitPick()
  assert.deepEqual(focusSnapshot(), { map: [{ kind: 'map' }] })
  exitErase()
  assert.deepEqual(focusSnapshot(), {})
})
