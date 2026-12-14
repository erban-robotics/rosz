// 用法: node --test apps/view/web/test/paced.test.ts (Node 24+ 直接跑 TypeScript)
import assert from 'node:assert/strict'
import { mock, test } from 'node:test'
import { createPacedQueue } from '../src/paced.ts'

const MILLISECOND_NS = 1_000_000n
const isVisible = () => false

// 推进假时间的轮数, 多于各用例排进去的条数
const DRAIN_ROUNDS = 10

// 定时器用假时间. 队列处理一条后才排下一个定时器, 而一轮只触发已排着的, 所以推进多轮
mock.timers.enable({ apis: ['setTimeout'] })
const drain = () => {
  for (let round = 0; round < DRAIN_ROUNDS; round += 1) mock.timers.runAll()
}

function setup(isHidden = isVisible) {
  const ran: string[] = []
  const dropped: string[] = []
  const queue = createPacedQueue<string>((key) => dropped.push(key), isHidden)
  const push = (key: string, receiveMs: number) =>
    queue.push(key, BigInt(receiveMs) * MILLISECOND_NS, () => ran.push(`${key}@${receiveMs}`))
  return { queue, push, ran, dropped }
}

test('积压超过队列时长丢最旧的并计数, 留下的按序处理', () => {
  const { push, ran, dropped } = setup()
  push('/markers', 0)
  push('/markers', 100)
  push('/markers', 200)
  push('/markers', 500)
  drain()
  assert.deepEqual(dropped, ['/markers'])
  assert.deepEqual(ran, ['/markers@0', '/markers@200', '/markers@500'])
})

test('各路轮流处理: 高频的那路挤不掉只发一次的', () => {
  const { push, ran } = setup()
  push('/busy', 0)
  push('/busy', 10)
  push('/busy', 20)
  push('/once', 20)
  drain()
  assert.ok(ran.indexOf('/once@20') < ran.indexOf('/busy@20'))
})

test('退订丢掉排着的, 不算丢帧', () => {
  const { queue, push, ran, dropped } = setup()
  push('/markers', 0)
  push('/markers', 10)
  queue.clear('/markers')
  drain()
  assert.deepEqual(ran, ['/markers@0'])
  assert.deepEqual(dropped, [])
})

test('页面在后台时收到即处理, 不丢', () => {
  const { push, ran, dropped } = setup(() => true)
  push('/markers', 0)
  push('/markers', 1000)
  assert.deepEqual(ran, ['/markers@0', '/markers@1000'])
  assert.deepEqual(dropped, [])
})
