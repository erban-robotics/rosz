/**
 * 曲线: 消息树里的话题各列出数值字段, 点字段即画进该话题的曲线 (uPlot), 横轴为接收时刻 (会话秒数), 显示最近
 * [`WINDOW_SECONDS`] 秒 (实时状态只留这么久). 曲线按 [`REDRAW_MS`] 节奏重画, 每条样本只解一次 (见 fields.ts).
 * rosz-ui 的序列泳道按全程排, 不跟实时窗口, 消息树也没有 "点字段画曲线" 的入口, 先在查看器里画.
 */
import { type ChannelInfo, type DataSource, type DataSourceReader, secondsAt, WHOLE_TIMELINE } from '@erban-robotics/rosz-ui'

type ReadingSource = DataSource<DataSourceReader>
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import uPlot from 'uplot'
import 'uplot/dist/uPlot.min.css'
import { toggleCurveField, toggleCurveGroup, useChosenCurves } from './curves-store'
import { fieldsOf } from './fields'

const WINDOW_SECONDS = 10
const REDRAW_MS = 100
// 字段列表的刷新间隔: 字段随消息内容 (数组长度) 才变, 不必每帧看
const FIELD_REFRESH_MS = 1000
const CHART_HEIGHT = 160
const SERIES_COLORS = 8
// toFixed 的位数上限
const MAX_DECIMALS = 20

/**
 * 纵轴刻度: 小数位取到刻度间隔能精确写出 (如 0.000025 要 6 位), 相邻刻度必不相同. uPlot 默认格式最多 3 位小数,
 * 小幅抖动的值 (真机关节约 -0.0131 上下) 刻度全显示成一样的
 */
function tickLabels(ticks: number[], increment: number) {
  let decimals = 0
  while (decimals < MAX_DECIMALS && increment > 0) {
    const scaled = increment * 10 ** decimals
    if (Math.abs(scaled - Math.round(scaled)) < 1e-6 * scaled) break
    decimals += 1
  }
  return ticks.map((tick) => tick.toFixed(decimals))
}

/** 一路最新样本的数值字段名, 按消息里的次序 */
function useFieldNames({ state }: ReadingSource, channel: ChannelInfo) {
  const [names, setNames] = useState<string[]>([])
  useEffect(() => {
    const refresh = () => {
      const latest = state.latestAtOrBefore(channel.id, state.latestReceiveTime() ?? 0n)
      const fields = latest && channel.type ? fieldsOf(channel.type, latest) : null
      if (!fields) return
      const next = [...fields.keys()]
      setNames((previous) => (previous.join('\n') === next.join('\n') ? previous : next))
    }
    refresh()
    const timer = setInterval(refresh, FIELD_REFRESH_MS)
    return () => clearInterval(timer)
  }, [state, channel.id, channel.type])
  return names
}

function Chart({ dataSource, channel, fields }: { dataSource: ReadingSource; channel: ChannelInfo; fields: string[] }) {
  const containerRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const container = containerRef.current
    const type = channel.type
    if (!container || !type || fields.length === 0) return
    const { state, zero } = dataSource
    const style = getComputedStyle(container)
    const color = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback
    const foreground = color('--foreground-secondary', '#ccc')
    const grid = color('--line', '#444')
    let now = 0
    const axis = { stroke: foreground, grid: { stroke: grid, width: 1 }, ticks: { stroke: grid, width: 1 } }
    const plot = new uPlot(
      {
        width: container.clientWidth,
        height: CHART_HEIGHT,
        scales: { x: { time: false, auto: false, range: () => [now - WINDOW_SECONDS, now] } },
        axes: [{ ...axis, values: (_plot, ticks) => ticks.map((tick) => `${tick.toFixed(1)}s`) }, { ...axis, size: 80, values: (_plot, ticks, _axis, _space, increment) => tickLabels(ticks, increment) }],
        series: [
          { label: '时刻', value: (_plot, value) => (value == null ? '—' : `${value.toFixed(3)}s`) },
          ...fields.map((field, index) => ({
            label: field,
            stroke: color(`--series-${(index % SERIES_COLORS) + 1}`, foreground),
            width: 1.5,
            points: { show: false },
            value: (_plot: uPlot, value: number | null) => (value == null ? '—' : value.toPrecision(4)),
          })),
        ],
      },
      [[], ...fields.map(() => [])],
      container,
    )
    let drawnVersion = -1
    let drawnNow = Number.NaN
    const redraw = () => {
      const latest = state.latestReceiveTime()
      if (latest === null) return
      now = secondsAt(zero, latest)
      const version = state.version(channel.id)
      if (version === drawnVersion && now === drawnNow) return
      drawnVersion = version
      drawnNow = now
      const samples = state.samplesIn(channel.id, WHOLE_TIMELINE)
      const times: number[] = []
      const columns: (number | null)[][] = fields.map(() => [])
      for (const sample of samples) {
        const values = fieldsOf(type, sample)
        if (!values) continue
        times.push(secondsAt(zero, sample.receiveTime))
        fields.forEach((field, index) => columns[index].push(values.get(field) ?? null))
      }
      plot.setData([times, ...columns])
    }
    redraw()
    const timer = setInterval(redraw, REDRAW_MS)
    const observer = new ResizeObserver(([entry]) => {
      if (entry.contentRect.width > 0) plot.setSize({ width: entry.contentRect.width, height: CHART_HEIGHT })
    })
    observer.observe(container)
    return () => {
      clearInterval(timer)
      observer.disconnect()
      plot.destroy()
    }
  }, [dataSource, channel.id, channel.type, fields])
  return <div ref={containerRef} className="rosz-view-chart min-w-0" />
}

// 字段的组: 路径第一段 (`position[joint0]` 归 `position`, `pose.position.x` 归 `pose`)
function groupOf(field: string) {
  return field.split(/[.[]/, 1)[0]
}

function groupFields(names: string[]) {
  const groups = new Map<string, string[]>()
  for (const name of names) groups.set(groupOf(name), [...(groups.get(groupOf(name)) ?? []), name])
  return [...groups]
}

function FieldButton({ label, isChosen, onClick }: { label: string; isChosen: boolean; onClick: () => void }) {
  return (
    <button
      type="button"
      aria-pressed={isChosen}
      className={`press rounded-sm border px-1.5 font-mono ${isChosen ? 'border-line-strong text-foreground' : 'border-transparent text-foreground-tertiary hover:text-foreground-secondary'}`}
      onClick={onClick}
    >
      {label}
    </button>
  )
}

function TopicCurves({
  dataSource,
  channel,
  chosen,
}: {
  dataSource: ReadingSource
  channel: ChannelInfo
  chosen: string[]
}) {
  const names = useFieldNames(dataSource, channel)
  // 记下的字段这次的消息里没有 (如数组变短) 时先不画, 记忆保留
  const shown = useMemo(() => chosen.filter((field) => names.includes(field)), [chosen, names])
  const groups = useMemo(() => groupFields(names), [names])
  return (
    <section aria-label={`${channel.name} 的曲线`} className="flex flex-col gap-1 rounded-md bg-surface-2 p-2">
      <span className="font-mono text-foreground">{channel.name}</span>
      {names.length === 0 ? (
        <span className="text-foreground-tertiary">没有数值字段</span>
      ) : (
        <ul aria-label="数值字段" className="flex max-h-24 flex-col gap-0.5 overflow-auto">
          {groups.map(([group, fields]) => (
            <li key={group} className="flex flex-wrap items-baseline gap-1">
              {fields.length > 1 ? (
                <>
                  {/* 组名点一下整组加或去 */}
                  <FieldButton
                    label={group}
                    isChosen={fields.every((field) => chosen.includes(field))}
                    onClick={() => toggleCurveGroup(channel.id, fields)}
                  />
                  {fields.map((field) => (
                    <FieldButton
                      key={field}
                      label={field.slice(group.length)}
                      isChosen={chosen.includes(field)}
                      onClick={() => toggleCurveField(channel.id, field)}
                    />
                  ))}
                </>
              ) : (
                <FieldButton label={fields[0]} isChosen={chosen.includes(fields[0])} onClick={() => toggleCurveField(channel.id, fields[0])} />
              )}
            </li>
          ))}
        </ul>
      )}
      {shown.length > 0 && <Chart dataSource={dataSource} channel={channel} fields={shown} />}
    </section>
  )
}

/**
 * 消息树面板里各话题 (能解的) 的曲线区. 所选字段本机记住 (见 curves-store.ts). 自设需求窗口: 消息树面板关掉时曲线照样有数据.
 */
export function Curves({ dataSource, channels }: { dataSource: ReadingSource; channels: ChannelInfo[] }) {
  const chosen = useChosenCurves()
  const panelId = useId()
  const { state } = dataSource
  const key = channels.map((channel) => channel.id).join('\n')
  useEffect(() => {
    state.setDemand(panelId, key ? { channels: key.split('\n'), range: { start: 0n, end: 0n } } : null)
  }, [state, panelId, key])
  useEffect(() => () => state.setDemand(panelId, null), [state, panelId])

  return (
    <div className="flex flex-col gap-2 text-xs">
      {channels.map((channel) => (
        <TopicCurves
          key={channel.id}
          dataSource={dataSource}
          channel={channel}
          chosen={chosen[channel.id] ?? []}
        />
      ))}
    </div>
  )
}
