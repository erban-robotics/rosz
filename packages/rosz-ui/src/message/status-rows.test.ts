import { describe, expect, it } from 'vitest'
import { DIAGNOSTIC_ARRAY_TYPE, DIAGNOSTIC_STATUS_TYPE, statusRows } from './status-rows'

describe('statusRows', () => {
  it('DiagnosticStatus为一行, 等级按level取, 带上hardware_id与键值', () => {
    const tree = {
      level: 2,
      name: '速度出口',
      message: '停车: 停车区 ShapeStop',
      hardware_id: 'base',
      values: [{ key: 'zone', value: 'rear' }],
    }
    expect(statusRows(DIAGNOSTIC_STATUS_TYPE, tree)).toEqual([
      { level: 'error', name: '速度出口', message: '停车: 停车区 ShapeStop', hardwareId: 'base', values: [{ key: 'zone', value: 'rear' }] },
    ])
  })

  it('DiagnosticArray每个status一行, 不认识的等级按错误', () => {
    const tree = {
      header: {},
      status: [
        { level: 0, name: 'a', message: '' },
        { level: 3, name: 'b', message: 'x' },
        { level: 9, name: 'c', message: 'y' },
      ],
    }
    expect(statusRows(DIAGNOSTIC_ARRAY_TYPE, tree)?.map((row) => row.level)).toEqual(['ok', 'stale', 'error'])
  })

  it('其他类型不认', () => {
    expect(statusRows('std_msgs/msg/String', { data: 'x' })).toBeNull()
  })
})
