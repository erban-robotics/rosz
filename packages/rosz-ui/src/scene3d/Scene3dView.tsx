import { lazy, Suspense, useEffect, useId, useMemo, useState } from 'react'
import { useAxis, useCatalog, useChannels, useDataSourceReader, useDiscontinuity } from '../data-source/react'
import { WHOLE_TIMELINE } from '../data-source/time-axis'
import type { DataSourceReader } from '../data-source/state'
import type { ChannelInfo } from '../data-source/types'
import { loadedRosz, loadRosz, type Rosz } from '../message/rosz'
import type { PlaybackClock } from '../playback/use-playback'
import { isEndEffectorTrack, tcpTracks } from '../timeline/end-effector'
import { useTracks } from '../timeline/use-tracks'
import { Hint } from '../ui/Hint'
import { OptionSelect } from '../ui/OptionSelect'
import { OnAxisOrEmpty } from '../views/OnAxisOrEmpty'
import { MAX_GRID_SIDE } from './grid-merge'
import type { GridEditing } from './GridEditor'
import type { PosePicking } from './PosePicker'
import { drawingKindOf } from './ros-shapes'
import { rosSpatialKind } from './ros-spatial'
import {
  buildSceneLayer,
  layerFrames,
  type SceneLayer,
  sceneKindOf,
  type SceneTransformLayer,
  spatialKindOf,
} from './scene-layers'
import { frameGraph, transformIndex } from './tf-graph'

// three.js与r3f体积大, 3D场景单独分块按需加载
const Scene3d = lazy(() => import('./Scene3d').then((module) => ({ default: module.Scene3d })))

// 转正角度的范围与步长 (度). 滑块范围小才好微调: 墙两两垂直, 45度以内就能转正
const MAXIMUM_ROTATION = 180
const MAXIMUM_SLIDER_ROTATION = 45
const ROTATION_STEP = 0.05

/** 俯视地图的转正: 滑块粗调, 数字框细调. 只转显示 */
function RotationInput({ rotation, onChange }: { rotation: number; onChange: (rotation: number) => void }) {
  // 数字框里正在输入的内容, 失焦后为null. 没写完的 (如刚打了负号) 不能换回当前角度, 否则打不出负数也清不空
  const [draft, setDraft] = useState<string | null>(null)
  const change = (value: number) => {
    if (Number.isFinite(value)) onChange(Math.min(Math.max(value, -MAXIMUM_ROTATION), MAXIMUM_ROTATION))
  }
  return (
    <div className="flex items-center gap-1 text-foreground-secondary">
      转正
      <input
        min={-MAXIMUM_SLIDER_ROTATION}
        max={MAXIMUM_SLIDER_ROTATION}
        step={ROTATION_STEP}
        type="range"
        aria-label="转正角度 (滑块)"
        className="w-40 accent-primary"
        value={rotation}
        onChange={(event) => change(event.target.valueAsNumber)}
        onDoubleClick={() => onChange(0)}
      />
      <input
        min={-MAXIMUM_ROTATION}
        max={MAXIMUM_ROTATION}
        step={ROTATION_STEP}
        type="number"
        aria-label="转正角度"
        className="h-6 w-20 rounded-sm border bg-transparent px-1 font-mono text-foreground"
        value={draft ?? rotation}
        onChange={(event) => {
          setDraft(event.target.value)
          change(event.target.valueAsNumber)
        }}
        onBlur={() => setDraft(null)}
      />
      °
    </div>
  )
}

type Build = ReturnType<typeof buildSceneLayer>
// 按数据源, 通道缓存换算结果
const buildCache = new WeakMap<DataSourceReader, Map<string, { stamp: string; info: ChannelInfo; build: Build }>>()

function buildsOf(state: DataSourceReader) {
  let builds = buildCache.get(state)
  if (!builds) {
    builds = new Map()
    buildCache.set(state, builds)
  }
  return builds
}

// ROS类型的空间通道 (CDR) 要用解码模块: 用到时加载, 加载完重渲
function useRoszWhen(isNeeded: boolean): Rosz | null {
  const [rosz, setRosz] = useState(loadedRosz)
  useEffect(() => {
    if (!isNeeded || rosz) return
    let isDisposed = false
    void loadRosz().then(
      (loaded) => {
        if (!isDisposed) setRosz(loaded)
      },
      (reason: Error) => console.warn('解码模块加载失败', reason),
    )
    return () => {
      isDisposed = true
    }
  }, [isNeeded, rosz])
  return rosz
}

/**
 * 3D场景视图: 把末端位置序列与空间通道画进3D场景, 顶上一行基座标系选择, 同步视角开关 (给了`onSyncCameraChange`才有) 与提示.
 * 读`DataSourceContext`的数据源, 视图组装里的3D场景与查看器的3D面板都用它.
 *
 * - TF树由目录里全部坐标变换通道合成 (不必在`channels`里, 只画`channels`里的); 位姿, 点云, 3D关键点, 栅格, 图形与轨迹按其坐标系经
 *   TF树换算到基座标系, 不在同一棵树上的不画并标出
 * - 基座标系: 给了`frame`即用它, 否则为人在下拉里选的 (仍在树里时), 再否则为`defaultFrame` (已出现时), 最后取坐标系最多的那棵树的根
 * - 实时数据源下为这些通道 (含全部坐标变换通道) 设需求窗口, 适配器据此订阅; 面板藏起时清掉. 离线由适配器照常写入
 * - 数据更新只重算变了的通道, 视角不复位; 换了图层或基座标系才重新取景
 * - `projection`为`top`时是俯视地图 (见`Scene3d`): 顶上换成转正角度, 没有同步视角; 角度给了`onRotationChange`由外面存, 否则自己记.
 *   光标坐标取首个地图配色的栅格的坐标系, 没有则为基座标系
 * - 给了`posePicking`即可在俯视地图上点选位姿 (透视视角不理会), 坐标系与光标坐标的相同. 没画出地图时用没画出的地图的,
 *   以便说明换算不了
 * - 给了`gridEditing`即可在俯视地图上框选与画笔, 它的`grid`代替那个通道的栅格显示, 画出来了才能编辑
 * - `isFocused`为true (专注模式, 临时换了图层) 时俯视地图不因图层变了重新取景
 * - 实时数据源下一帧至多重算一次 (TF可达几百Hz), 坐标变换只留各子坐标系最新的一条 (播放头总在最新处, 旧的画不到)
 */
export function Scene3dView({
  channels,
  clock,
  isActive = true,
  frame,
  defaultFrame,
  onFrameChange,
  syncCamera = false,
  onSyncCameraChange,
  projection = 'perspective',
  rotation,
  onRotationChange,
  isFocused = false,
  posePicking,
  gridEditing,
}: {
  // 要画的通道: 末端位置序列, 空间通道与能画的结构化消息 (路径, 多边形, 位姿), 其余忽略
  channels: ChannelInfo[]
  clock: PlaybackClock
  isActive?: boolean
  frame?: string
  // 人没选过时优先用的基座标系; 还没出现在TF树或要画的图层里时不用它, 免得什么都画不出
  defaultFrame?: string
  onFrameChange?: (frame: string) => void
  syncCamera?: boolean
  onSyncCameraChange?: (syncCamera: boolean) => void
  projection?: 'perspective' | 'top'
  // 俯视地图的画面逆时针转过的角度 (度)
  rotation?: number
  onRotationChange?: (rotation: number) => void
  isFocused?: boolean
  posePicking?: PosePicking
  gridEditing?: GridEditing
}) {
  const isTopView = projection === 'top'
  const [ownRotation, setOwnRotation] = useState(0)
  const shownRotation = rotation ?? ownRotation
  const { state, zero } = useDataSourceReader()
  const axis = useAxis(state)
  const discontinuity = useDiscontinuity(state)
  const catalog = useCatalog(state)
  const isLive = state.mode() === 'live'
  const tracks = useTracks(channels)
  const sceneTracks = useMemo(() => tcpTracks(tracks.filter(isEndEffectorTrack)), [tracks])

  const spatialChannels = useMemo(
    () => channels.filter((channel) => channel.kind === 'spatial' || sceneKindOf(channel) !== null),
    [channels],
  )
  const transformChannels = useMemo(
    () => catalog.filter((channel) => spatialKindOf(channel) === 'transform' && !channel.undecodable),
    [catalog],
  )
  const usedChannels = useMemo(() => {
    const byId = new Map([...spatialChannels, ...transformChannels].map((channel) => [channel.id, channel]))
    return [...byId.values()].filter((channel) => !channel.undecodable)
  }, [spatialChannels, transformChannels])
  const ids = useMemo(() => usedChannels.map((channel) => channel.id), [usedChannels])

  // 实时: 要这些通道 (适配器订阅); 面板藏起时不要
  const panelId = useId()
  const demandKey = isLive && isActive ? ids.join('\n') : ''
  useEffect(() => {
    if (!isLive) return
    state.setDemand(panelId, demandKey ? { channels: demandKey.split('\n'), range: WHOLE_TIMELINE } : null)
  }, [state, panelId, demandKey, isLive])
  useEffect(() => () => state.setDemand(panelId, null), [state, panelId])

  const rosz = useRoszWhen(usedChannels.some((channel) => rosSpatialKind(channel.type) !== null || drawingKindOf(channel) !== null))
  // 实时TF可达几百Hz, 每条都重渲 (每次重算都扫一遍保留的样本) 主线程跟不上: 一帧至多重算一次
  useChannels(state, ids, { perFrame: isLive })
  const versions = ids.map((id) => state.version(id)).join(',')
  // 按通道缓存换算结果: 只有数据 (版本号), 目录项, 时间轴或解码模块变了的通道重算
  const builds = useMemo(() => {
    const cache = buildsOf(state)
    return new Map(
        usedChannels.map((channel) => {
          const stamp = `${state.version(channel.id)}\n${axis}\n${rosz !== null}`
          const cached = cache.get(channel.id)
          if (cached && cached.stamp === stamp && cached.info === channel) return [channel.id, cached.build]
          const samples = state.samplesIn(channel.id, WHOLE_TIMELINE)
          const build = buildSceneLayer(channel, samples, { axis, zero, rosz, latestOnly: isLive })
          cache.set(channel.id, { stamp, info: channel, build })
          return [channel.id, build]
        }),
    )
    // versions变即通道数据变了, 须重取
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [usedChannels, state, zero, axis, rosz, isLive, versions])

  const editedChannel = isTopView ? gridEditing?.channel : undefined
  const editedGrid = gridEditing?.grid
  const layers = useMemo(
    () =>
      spatialChannels.flatMap((channel): SceneLayer[] => {
        const layer = builds.get(channel.id)?.layer
        if (!layer) return []
        if (layer.kind !== 'grid' || channel.id !== editedChannel || !editedGrid) return [layer]
        return [{ ...layer, samples: [{ ...layer.samples.at(-1)!, grid: editedGrid }] }]
      }),
    [spatialChannels, builds, editedChannel, editedGrid],
  )
  const transforms = useMemo(
    () =>
      transformChannels.flatMap((channel) => {
        const layer = builds.get(channel.id)?.layer
        return layer?.kind === 'transform' ? [layer] : []
      }),
    [transformChannels, builds],
  )
  const declared = useMemo(
    () => [
      ...(frame ? [frame] : []),
      ...sceneTracks.flatMap((track) => (track.frame ? [track.frame] : [])),
      ...layers.flatMap(layerFrames),
    ],
    [frame, sceneTracks, layers],
  )
  const graph = useMemo(() => frameGraph(transforms, declared), [transforms, declared])
  const [chosenFrame, setChosenFrame] = useState<string | null>(null)
  const baseFrame =
    frame ?? [chosenFrame, defaultFrame].find((name) => name != null && graph.frames.includes(name)) ?? graph.defaultFrame()
  const isDrawn = (layerFrameNames: string[]) =>
    layerFrameNames.length === 0 ||
    baseFrame === null ||
    layerFrameNames.some((layerFrameName) => graph.isConnected(layerFrameName, baseFrame))

  const drawnTracks = useMemo(
    () => sceneTracks.filter((track) => track.frame === null || baseFrame === null || graph.isConnected(track.frame, baseFrame)),
    [sceneTracks, baseFrame, graph],
  )
  const drawnLayers = useMemo(
    () =>
      layers.filter((layer) => {
        if (layer.kind !== 'transform') return isDrawn(layerFrames(layer))
        if (baseFrame === null) return true
        return [...transformIndex(layer)].some(([child]) => graph.isConnected(child, baseFrame))
      }),
    // isDrawn只依赖baseFrame与graph
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [layers, baseFrame, graph],
  )

  const notes: string[] = []
  // 还没收到消息的: 多是只在某些时候才发的 (如导航时才有的路径), 不算出错, 只合成一条短提示
  const waiting: string[] = []
  const skipped = [
    ...sceneTracks.filter((track) => !drawnTracks.includes(track)).map((track) => `${track.label}在坐标系${track.frame}`),
    ...layers
      .filter((layer) => !drawnLayers.includes(layer))
      .map((layer) => (layer.kind === 'transform' ? layer.name : `${layer.name}在坐标系${layerFrames(layer).join(' ')}`)),
  ]
  if (skipped.length > 0) notes.push(`${skipped.join(', ')}, 与基座标系不连通, 未画`)
  const invalid: string[] = []
  for (const channel of spatialChannels) {
    const build = builds.get(channel.id)
    const error = state.errorOf(channel.id)
    if (channel.undecodable) notes.push(`${channel.name}解不了: ${channel.undecodable}`)
    else if (error) notes.push(`${channel.name}出错: ${error.message}`)
    else if (channel.issue || (build && !build.layer && build.issue)) invalid.push(channel.name)
    else if (build?.isWaitingDecoder && !build.layer) notes.push(`${channel.name}等待解码模块`)
    else if (isLive && !build?.layer) waiting.push(channel.name)
  }
  if (invalid.length > 0) notes.push(`${invalid.join(', ')}的内容无法识别, 未画`)
  for (const layer of drawnLayers)
    if (layer.kind === 'point_cloud') {
      const { positions, total } = layer.samples.at(-1)!.points
      if (positions.length / 3 < total) notes.push(`${layer.name}抽取${positions.length / 3}/${total}点`)
    } else if (layer.kind === 'grid') {
      const { width, height } = layer.samples.at(-1)!.grid
      if (Math.max(width, height) > MAX_GRID_SIDE) notes.push(`${layer.name}有${width}x${height}格, 边长超过${MAX_GRID_SIDE}, 未画`)
    } else if (layer.kind === 'shapes') {
      const unsupported = Object.entries(layer.samples.at(-1)!.shapes.unsupported ?? {})
      if (unsupported.length > 0)
        notes.push(`${layer.name}中${unsupported.map(([type, count]) => `${count}个${type}`).join(', ')}不支持, 未画`)
    }

  const mapGrid = (candidates: SceneLayer[]) => {
    const mapLayer = candidates.find((layer) => layer.kind === 'grid' && layer.palette === 'map')
    return mapLayer?.kind === 'grid' ? mapLayer.samples.at(-1)!.grid : null
  }
  const drawnMap = mapGrid(drawnLayers)
  const cursorFrame = drawnMap?.frame ?? null
  const isEditedDrawn = drawnLayers.some((layer) => layer.channel === editedChannel)
  const options = [...new Set([...(frame ? [frame] : []), ...graph.frames])].sort()
  const chooseFrame = (next: string) => (onFrameChange ? onFrameChange(next) : setChosenFrame(next))
  return (
    <OnAxisOrEmpty hasData={sceneTracks.length > 0 || drawnLayers.length > 0}>
      <div className="flex h-full min-h-0 flex-col gap-1">
        <div className="flex shrink-0 flex-wrap items-center gap-2 px-1 text-xs">
          {options.length > 0 && (
            <div className="flex items-center gap-1 text-foreground-secondary">
              基座标系
              <OptionSelect
                aria-label="基座标系"
                size="sm"
                className="h-6! px-1.5 font-mono text-xs text-foreground"
                value={baseFrame ?? ''}
                onChange={chooseFrame}
                options={options.map((option) => ({ value: option, label: option }))}
              />
            </div>
          )}
          {isTopView && <RotationInput rotation={shownRotation} onChange={onRotationChange ?? setOwnRotation} />}
          {onSyncCameraChange && !isTopView && (
            <Hint text="与其他开了同步的3D场景共用视角">
              <button
                type="button"
                aria-pressed={syncCamera}
                className={`press rounded-sm border px-1.5 py-0.5 ${syncCamera ? 'border-line-strong text-foreground' : 'border-transparent text-foreground-tertiary'}`}
                onClick={() => onSyncCameraChange(!syncCamera)}
              >
                同步视角
              </button>
            </Hint>
          )}
          {notes.length > 0 && (
            <p role="status" className="text-foreground-tertiary">
              {notes.join('; ')}
            </p>
          )}
          {waiting.length > 0 && (
            <Hint text={`还没收到消息 (没有发布者, 或只在某些时候才发): ${waiting.join(', ')}`}>
              <span className="text-foreground-tertiary">{waiting.length}个话题还没有消息</span>
            </Hint>
          )}
        </div>
        <div className="min-h-0 flex-1">
          <Suspense fallback={<p className="text-sm text-muted-foreground">3D视图加载中</p>}>
            <Scene3d
              tracks={drawnTracks}
              layers={drawnLayers as SceneLayer[]}
              transforms={transforms as SceneTransformLayer[]}
              baseFrame={baseFrame}
              clock={clock}
              discontinuity={discontinuity}
              isActive={isActive}
              syncCamera={syncCamera && !isTopView}
              isTopView={isTopView}
              rotation={shownRotation}
              isFocused={isFocused}
              cursorFrame={cursorFrame}
              pickFrame={cursorFrame ?? mapGrid(layers)?.frame ?? null}
              posePicking={posePicking}
              gridEditing={isEditedDrawn ? gridEditing : undefined}
              straightenedGrid={drawnMap}
              onRotationChange={onRotationChange ?? setOwnRotation}
            />
          </Suspense>
        </div>
      </div>
    </OnAxisOrEmpty>
  )
}
