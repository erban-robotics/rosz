// 用法: node --test apps/view/web/test/operations.test.ts (Node 24+ 直接跑 TypeScript)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { type Action, createOperations, type Draft } from '../src/operations.ts'
import { poseMessage } from '../src/poses.ts'

const ACTION: Action = { op: 'call', name: '/enable', type: 'std_srvs/srv/SetBool', json: '{}', timeoutSec: 60 }
const FILLED = '{"data": false}'

function setup() {
  const sent: { op: string; id?: number; json?: unknown }[] = []
  const operations = createOperations((message) => sent.push(message))
  operations.selectTool('call')
  // 后端补全好最近一次请求
  const reply = async () => {
    operations.receive({ op: 'reply', id: sent.at(-1)!.id, json: FILLED })
    await new Promise(setImmediate)
  }
  return { operations, reply, calls: () => sent.filter(({ op }) => op === 'call') }
}

test('确认前不发; 确认后发的是补全后的内容, 连点只发一次', async () => {
  const { operations, reply, calls } = setup()
  void operations.prepare(ACTION)
  operations.confirm(operations.getState().draft!)
  assert.equal(calls().length, 0)
  await reply()
  const draft = operations.getState().draft!
  assert.equal(calls().length, 0)
  operations.confirm(draft)
  operations.confirm(draft)
  assert.deepEqual(calls().map(({ json }) => json), [FILLED])
})

const invalidations: [string, (operations: ReturnType<typeof createOperations>) => void][] = [
  ['改内容', (operations) => operations.discard()],
  ['换工具', (operations) => operations.selectTool('goal')],
  ['退出工具', (operations) => operations.selectTool('call')],
  ['断线', (operations) => operations.disconnect()],
]
for (const [name, invalidate] of invalidations)
  test(`${name}: 没确认的作废, 迟到的补全结果也不再要`, async () => {
    const { operations, reply, calls } = setup()
    void operations.prepare(ACTION)
    await reply()
    const draft: Draft = operations.getState().draft!
    invalidate(operations)
    operations.confirm(draft)

    const late = setup()
    void late.operations.prepare(ACTION)
    invalidate(late.operations)
    await late.reply()
    assert.deepEqual([calls().length, operations.getState().draft, late.operations.getState().draft], [0, null, null])
  })

test('又准备了新的内容: 旧的不能再确认', async () => {
  const { operations, reply, calls } = setup()
  void operations.prepare(ACTION)
  await reply()
  const old = operations.getState().draft!
  void operations.prepare({ ...ACTION, name: '/other' })
  await reply()
  operations.confirm(old)
  assert.equal(calls().length, 0)
})

test('点选的位姿: 朝向为绕 z 轴的四元数, 初始位姿的协方差在 x, y, yaw 的对角线上', () => {
  const pose = { frame: 'map', x: 1.5, y: -2, yaw: -Math.PI / 2 }
  const { header, pose: goal } = poseMessage('goal', pose) as { header: object; pose: { orientation: { z: number; w: number } } }
  assert.deepEqual(header, { frame_id: 'map' })
  assert.ok(Math.abs(goal.orientation.z + Math.SQRT1_2) < 1e-12 && Math.abs(goal.orientation.w - Math.SQRT1_2) < 1e-12)
  const { covariance } = poseMessage('initialPose', pose).pose as { covariance: number[] }
  assert.equal(covariance.length, 36)
  assert.deepEqual(Object.entries(covariance).filter(([, value]) => value !== 0), [['0', 0.25], ['7', 0.25], ['35', 0.06853891909122467]])
})
