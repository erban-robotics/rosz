// 用法: node --test apps/view/web/test/map-saving.test.ts (Node 24+ 直接跑 TypeScript)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { readSaveReply, saveAction, summarize } from '../src/map-saving.ts'
import { createOperations } from '../src/operations.ts'

const SERVICE = { name: '/save_map', type: 'my_msgs/srv/SaveMap' }
const TEMPLATE = '{"info": {}, "cells": [], "before": [], "after": []}'
const BASE = {
  frame: 'map',
  resolution: 0.05,
  width: 3,
  height: 2,
  origin: { position: [-1, 2, 0] as [number, number, number], orientation: [0, 0, 0, 1] as [number, number, number, number] },
  data: new Int8Array(6),
}
const CHANGES = { cells: [1, 4, 5], before: [100, -1, 100], after: [0, 100, 0] }

test('保存请求只含改了的格与地图的几何; 字段不符, 没有改动时不发', () => {
  const action = saveAction(SERVICE, TEMPLATE, BASE, CHANGES)
  assert.ok(typeof action !== 'string')
  assert.deepEqual(JSON.parse(action.json), {
    info: {
      resolution: 0.05,
      width: 3,
      height: 2,
      origin: { position: { x: -1, y: 2, z: 0 }, orientation: { x: 0, y: 0, z: 0, w: 1 } },
    },
    ...CHANGES,
  })
  assert.deepEqual(summarize(CHANGES), ['未知 -> 障碍: 1 格', '障碍 -> 空闲: 2 格'])
  assert.match(saveAction(SERVICE, '{"map_id": ""}', BASE, CHANGES) as string, /不是保存地图的服务/)
  assert.equal(saveAction(SERVICE, TEMPLATE, BASE, { cells: [], before: [], after: [] }), '没有改动')
})

test('应答里 success 不是 true 就是没保存, 记录标成有问题; 连点确认只发一次', () => {
  for (const [json, isSaved] of [
    ['{"success": true, "message": ""}', true],
    ['{"success": false, "message": "有导航动作"}', false],
    ['{}', false],
  ] as const) {
    const sent: { op: string; id?: number }[] = []
    const operations = createOperations((message) => sent.push(message))
    operations.selectTool('editMap')
    const action = saveAction(SERVICE, TEMPLATE, BASE, CHANGES)
    assert.ok(typeof action !== 'string')
    operations.prepareCall(action, [], (reply) => ({ isProblem: !readSaveReply(reply).isSaved, status: '' }))
    const draft = operations.getState().draft!
    operations.confirm(draft)
    operations.confirm(draft)
    assert.equal(sent.length, 1)
    operations.receive({ op: 'reply', id: sent[0].id, json })
    assert.equal(operations.getState().activities[0].isProblem, !isSaved)
  }
  assert.equal(readSaveReply('{"success": false, "message": "有导航动作"}').message, '有导航动作')
})
