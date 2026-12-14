// 用法: node --test apps/view/web/test/subscriptions.test.ts (Node 24+ 直接跑 TypeScript)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createSubscriptionLedger, type LedgerChannel } from '../src/subscriptions.ts'

const CAMERA: LedgerChannel = { id: 10, topic: '/camera' }
const ODOM: LedgerChannel = { id: 11, topic: '/odom' }

test('需求里出现的通道才订, 不再出现即退订, 已订的不重复订', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([CAMERA, ODOM])
  const first = ledger.sync(['/camera', '/odom', '/unknown'])
  assert.deepEqual(first.subscribe.map(({ channelId }) => channelId), [10, 11])
  assert.deepEqual(first.unsubscribe, [])
  const second = ledger.sync(['/odom'])
  assert.deepEqual(second.subscribe, [])
  assert.deepEqual(second.unsubscribe, [first.subscribe[0]])
})

test('同名话题换了通道: 退旧订新, 旧订阅号迟到的帧不再交出', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([CAMERA])
  const [old] = ledger.sync(['/camera']).subscribe
  const replaced = { id: 20, topic: '/camera' }
  ledger.advertise([replaced])
  const changes = ledger.sync(['/camera'])
  assert.deepEqual(changes.subscribe.map(({ channelId }) => channelId), [20])
  assert.deepEqual(changes.unsubscribe, [old])
  assert.equal(ledger.route(old.id), undefined)
  assert.equal(ledger.route(changes.subscribe[0].id), replaced)
  assert.equal(ledger.isCurrent(CAMERA), false)
})

test('前端发现解不了的通道: 退订且帧不再交出, 后端标解不了的从不订', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([CAMERA, { id: 12, topic: '/custom', undecodable: '缺定义' }])
  const [subscription] = ledger.sync(['/camera', '/custom']).subscribe
  assert.equal(subscription.channelId, 10)
  assert.equal(ledger.markIssue(10, '格式不认识'), true)
  assert.equal(ledger.markIssue(10, '格式不认识'), false)
  assert.equal(ledger.route(subscription.id), undefined)
  // 后端报的丢帧仍能找回通道
  assert.equal(ledger.subscribed(subscription.id), CAMERA)
  assert.deepEqual(ledger.sync(['/camera', '/custom']), { subscribe: [], unsubscribe: [subscription] })
})

test('撤下的通道连同订阅一并忘掉, 不再发退订', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([CAMERA, ODOM])
  const [camera] = ledger.sync(['/camera', '/odom']).subscribe
  assert.deepEqual(ledger.unadvertise([10, 99]), [CAMERA])
  assert.equal(ledger.subscribed(camera.id), undefined)
  assert.deepEqual(ledger.sync(['/camera', '/odom']), { subscribe: [], unsubscribe: [] })
})

const MAP: LedgerChannel = { id: 30, topic: '/costmap', grid: { role: 'full', updatesTopic: '/costmap_updates' } }
const MAP_UPDATES: LedgerChannel = { id: 31, topic: '/costmap_updates', grid: { role: 'updates', fullTopic: '/costmap' } }

test('订栅格一并订它的增量, 且先订增量; 不看栅格后增量也退', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([MAP, MAP_UPDATES])
  const changes = ledger.sync(['/costmap'])
  assert.deepEqual(changes.subscribe.map(({ channelId }) => channelId), [31, 30])
  assert.deepEqual(ledger.sync([]).unsubscribe.map(({ channelId }) => channelId).sort(), [30, 31])
})

test('增量只在栅格订着时合进栅格; 只在消息树里看增量时不合并', () => {
  const ledger = createSubscriptionLedger()
  ledger.advertise([MAP, MAP_UPDATES])
  ledger.sync(['/costmap_updates'])
  assert.equal(ledger.mergeTarget(MAP_UPDATES), undefined)
  ledger.sync(['/costmap'])
  assert.equal(ledger.mergeTarget(MAP_UPDATES), '/costmap')
  assert.equal(ledger.mergeTarget(MAP), undefined)
})

test('增量话题后端标解不了时不订也不合并', () => {
  const ledger = createSubscriptionLedger()
  const undecodable = { ...MAP_UPDATES, undecodable: '缺定义' }
  ledger.advertise([MAP, undecodable])
  assert.deepEqual(ledger.sync(['/costmap']).subscribe.map(({ channelId }) => channelId), [30])
  assert.equal(ledger.mergeTarget(undecodable), undefined)
})
