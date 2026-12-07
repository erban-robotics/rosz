/**
 * 查看器适配器: 经 WebSocket (`foxglove.websocket.v1` 子集, 见 apps/view/src/protocol.rs) 接后端, 写 rosz-ui 的实时状态.
 * - 通道目录: 后端 `advertise` / `unadvertise` -> `upsertChannels` / `removeChannels`. `CompressedImage` 与 `Image` 为图像通道,
 *   `TFMessage` `PointCloud2` `LaserScan` `OccupancyGrid` `MarkerArray` 为空间通道 (rosz-ui 的 3D 场景画, `type` 为 ROS 类型, 除 TF 外标
 *   `keepLatest` 只留最新一条), 其余为结构化消息 (其中路径, 多边形, 位姿 3D 场景也能画). 图像的角色 (相机 / 深度) 等首帧按 format 定
 * - 订阅: 跟着状态的需求窗口走, 窗口里出现的通道才订阅, 不再出现即退订; 解不了的不订阅
 * - 样本: 接收时刻取数据帧里后端 PC 时钟的接收时间 (不用浏览器时钟), 采样时刻由 rosz-wasm 解 Header; 图像换成面板吃的
 *   `format` + 压缩字节 (见 images.ts). 面板显示不了的图像 (不认识的格式, 空数据) 整路标为解不了并退订, 原因显示在话题树与面板上.
 *   空间话题与结构化消息一样写原始 CDR, 由 rosz-ui 的 3D 场景渲染时解
 * - 例外是栅格与 MarkerArray: 后一条接着前一条改, 不能只画最新一条, 所以收到即解, 合并后写进通道 (页面在后台不画时也不漏).
 *   订了栅格就一并订它的增量话题 (`<栅格话题>_updates`), 增量合进栅格通道. 重新订阅时从头累积.
 *   MarkerArray 解得慢, 排队限着速解 (见 paced.ts), 处理不过来丢的条数计入丢帧提示
 * - 写操作 (见 operations.ts) 走同一连接, 回应交给它
 */
import {
  type ChannelInfo,
  createDataSourceState,
  createGridMerger,
  createMarkerStore,
  type DataSource,
  GRID_UPDATES_SUFFIX,
  type GridMerger,
  loadRosz,
  MARKER_ARRAY,
  MARKER_OMITTED_FIELDS,
  type MarkerStore,
  OCCUPANCY_GRID,
  OCCUPANCY_GRID_UPDATE,
  rosSpatialKind,
  type Rosz,
  type Sample,
  secondsAt,
} from '@erban-robotics/rosz-ui'
import { createDropTally, type DropTally } from './drops'
import { createOperations, type Operations } from './operations'
import { createPacedQueue } from './paced'
import { COMPRESSED_IMAGE, type Converted, fromCompressed, fromRaw, isImageType, roleOf } from './images'

const SUBPROTOCOL = 'foxglove.websocket.v1'
const MESSAGE_DATA_OPCODE = 0x01
// 数据帧头: opcode (1) + 订阅号 (4) + 接收时间纳秒 (8)
const MESSAGE_DATA_HEADER = 13
// 合并后写进通道的类型 (栅格的增量也合进栅格)
const ACCUMULATED_TYPES = [OCCUPANCY_GRID, MARKER_ARRAY]
// ros2msg schema 里分隔各定义的行
const SCHEMA_SEPARATOR = /^={10,}$/m

type AdvertisedChannel = {
  id: number
  topic: string
  schemaName: string
  schema: string
  typeHash?: string
  undecodable?: string | null
  transientLocal?: boolean
}

type Decoded = { tree: Record<string, unknown> }

export type ConnectionStatus = 'connecting' | 'open' | 'closed'

/** `layout` 为后端 `--layout` 文件的内容, 没给为 null */
export type Viewer = { dataSource: DataSource; drops: DropTally; operations: Operations; layout: unknown }

/**
 * 通道目录的一项: id 用话题名 (同名话题换类型时后端给新通道号, 目录里覆盖同一项). `role` 为首帧定的图像角色,
 * `issue` 为前端发现的解不了的原因 (图像格式), 与后端给的同样变灰
 */
function channelInfo(channel: AdvertisedChannel, role: string | null, issue: string | null): ChannelInfo {
  const type = channel.schemaName
  const spatial = rosSpatialKind(type)
  const isAccumulated = ACCUMULATED_TYPES.includes(type)
  return {
    id: channel.topic,
    kind: isImageType(type) ? 'image' : spatial || isAccumulated ? 'spatial' : 'message',
    name: channel.topic,
    // 空间通道也写 ROS 类型 (话题树显示, 按类型搜索; 3D 场景按它解 CDR)
    type,
    role,
    isStatic: channel.transientLocal ?? false,
    // 一条可达数 MB 的 (点云, 栅格及其增量, MarkerArray) 状态里只留最新一条
    keepLatest: spatial === 'point_cloud' || isAccumulated || type === OCCUPANCY_GRID_UPDATE,
    undecodable: channel.undecodable ?? issue,
  }
}

/** 后端给的 schema 里有内置之外的定义 (`--msg-dir` 追加的) 时补进解码器 */
function addSchema(rosz: Rosz, channel: AdvertisedChannel) {
  if (!channel.schema || !rosz.decoder.undecodableReason(channel.schemaName, channel.typeHash)) return
  const [root, ...nested] = channel.schema.split(SCHEMA_SEPARATOR)
  try {
    for (const block of nested) {
      const match = /^\s*MSG: (\S+)\n([\s\S]*)$/.exec(block)
      if (match) rosz.decoder.addDefinition(match[1], match[2])
    }
    rosz.decoder.addDefinition(channel.schemaName, root)
  } catch (reason) {
    console.warn(`追加 ${channel.schemaName} 的定义失败`, reason)
  }
}

/**
 * 连后端, 收到 serverInfo 后给出数据源 (会话零点取后端的 `startTime`). `onStatus` 报连接状态; 断开后不重连 (关窗即退出,
 * 刷新页面即重连).
 */
export function connect(onReady: (viewer: Viewer) => void, onStatus: (status: ConnectionStatus) => void): () => void {
  const protocol = location.protocol === 'https:' ? 'wss' : 'ws'
  const socket = new WebSocket(`${protocol}://${location.host}/ws`, SUBPROTOCOL)
  socket.binaryType = 'arraybuffer'
  onStatus('connecting')

  const state = createDataSourceState({ mode: 'live' })
  const drops = createDropTally()
  const channels = new Map<number, AdvertisedChannel>()
  const channelByTopic = new Map<string, number>()
  // 订阅号 -> 通道号; 通道号 -> 订阅号
  const subscriptionChannel = new Map<number, number>()
  const channelSubscription = new Map<number, number>()
  let nextSubscription = 1
  // 通道号 -> 首帧定的图像角色 / 前端发现的解不了的原因 / 正在编码的帧 (原始彩色每路同时只编一帧)
  const roles = new Map<number, string>()
  const issues = new Map<number, string>()
  const encoding = new Set<number>()
  // 累积中的栅格 (按栅格话题名) 与 MarkerArray (按通道号)
  const grids = new Map<string, GridMerger>()
  const markers = new Map<number, MarkerStore>()
  // MarkerArray 按通道号排队解
  const slowMessages = createPacedQueue<number>((channelId) => {
    const channel = channels.get(channelId)
    if (!channel) return
    state.markDiscontinuity()
    drops.add(channel.topic, 1)
  })
  let zero = 0n
  const infoOf = (channel: AdvertisedChannel) => channelInfo(channel, roles.get(channel.id) ?? null, issues.get(channel.id) ?? null)
  let rosz: Rosz | null = null
  void loadRosz().then((loaded) => {
    rosz = loaded
    for (const channel of channels.values()) addSchema(loaded, channel)
    syncSubscriptions()
  })

  const send = (message: unknown) => {
    if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message))
  }

  const operations = createOperations(send)

  // 栅格通道的增量通道号; 不是栅格或没有增量话题为 undefined
  const updatesOf = (id: number) => {
    const channel = channels.get(id)
    if (channel?.schemaName !== OCCUPANCY_GRID) return undefined
    const updatesId = channelByTopic.get(channel.topic + GRID_UPDATES_SUFFIX)
    const updates = updatesId === undefined ? undefined : channels.get(updatesId)
    return updates?.schemaName === OCCUPANCY_GRID_UPDATE && !updates.undecodable ? updatesId : undefined
  }

  // 需求窗口里的通道 (栅格连同它的增量) = 要订阅的通道
  // 解码模块加载完才订: 之前收到的帧解不了, 而只发一次的 (/map, /tf_static) 丢了就没有下一帧
  const syncSubscriptions = () => {
    if (!rosz) return
    const wanted = new Set<number>()
    for (const window of state.demandWindows())
      for (const topic of window.channels) {
        const id = channelByTopic.get(topic)
        if (id === undefined || channels.get(id)?.undecodable || issues.has(id)) continue
        const updatesId = updatesOf(id)
        // 先订增量再订全量: 全量之后的增量不漏 (比全量早的会按时间戳丢掉)
        if (updatesId !== undefined) wanted.add(updatesId)
        wanted.add(id)
      }
    const subscribe = [...wanted].filter((id) => !channelSubscription.has(id)).map((channelId) => {
      const id = nextSubscription++
      subscriptionChannel.set(id, channelId)
      channelSubscription.set(channelId, id)
      grids.delete(channels.get(channelId)!.topic)
      markers.delete(channelId)
      return { id, channelId }
    })
    const unsubscribe = [...channelSubscription].filter(([channelId]) => !wanted.has(channelId)).map(([channelId, id]) => {
      channelSubscription.delete(channelId)
      subscriptionChannel.delete(id)
      slowMessages.clear(channelId)
      return id
    })
    if (subscribe.length > 0) send({ op: 'subscribe', subscriptions: subscribe })
    if (unsubscribe.length > 0) send({ op: 'unsubscribe', subscriptionIds: unsubscribe })
  }
  const stopDemand = state.onDemandChange(syncSubscriptions)

  const onControl = (message: { op: string; [key: string]: unknown }) => {
    switch (message.op) {
      case 'serverInfo': {
        const metadata = (message.metadata ?? {}) as { startTime?: string }
        zero = BigInt(metadata.startTime ?? '0')
        onReady({ dataSource: { state, zero }, drops, operations, layout: message.layout ?? null })
        break
      }
      case 'advertise': {
        const added = message.channels as AdvertisedChannel[]
        for (const channel of added) {
          // 同名话题换了类型: 旧通道作废
          const previous = channelByTopic.get(channel.topic)
          if (previous !== undefined) channels.delete(previous)
          channels.set(channel.id, channel)
          channelByTopic.set(channel.topic, channel.id)
          if (rosz) addSchema(rosz, channel)
        }
        state.upsertChannels(added.map(infoOf))
        syncSubscriptions()
        break
      }
      case 'unadvertise': {
        const removed: string[] = []
        for (const id of message.channelIds as number[]) {
          const channel = channels.get(id)
          if (!channel) continue
          channels.delete(id)
          channelByTopic.delete(channel.topic)
          roles.delete(id)
          issues.delete(id)
          slowMessages.clear(id)
          const subscription = channelSubscription.get(id)
          if (subscription !== undefined) {
            channelSubscription.delete(id)
            subscriptionChannel.delete(subscription)
          }
          removed.push(channel.topic)
        }
        state.removeChannels(removed)
        break
      }
      case 'status': {
        // 后端发送队列丢了某路的帧: 记不连续 (按时间累积的结果从播放头重建) 并累计条数
        const channelId = subscriptionChannel.get(message.subscriptionId as number)
        const channel = channelId === undefined ? undefined : channels.get(channelId)
        if (typeof message.dropped === 'number' && channel) {
          state.markDiscontinuity()
          drops.add(channel.topic, message.dropped)
        } else console.warn(`后端: ${message.message as string}`)
        break
      }
      default:
        operations.receive(message)
    }
  }

  // 面板显示不了这一路: 标为解不了 (话题树变灰, 面板显示原因) 并退订
  const markIssue = (channel: AdvertisedChannel, issue: string) => {
    if (issues.has(channel.id)) return
    issues.set(channel.id, issue)
    state.upsertChannels([infoOf(channel)])
    state.reportError(channel.topic, new Error(issue))
    syncSubscriptions()
  }

  const appendImage = (channel: AdvertisedChannel, sample: Sample<{ format: string }>) => {
    // 后端已换了同名话题的新通道 (或下线) 时丢掉迟到的帧
    if (channels.get(channel.id) !== channel) return
    const role = roleOf(sample.payload.format)
    if (roles.get(channel.id) !== role) {
      roles.set(channel.id, role)
      state.upsertChannels([infoOf(channel)])
    }
    state.append(channel.topic, [sample])
  }

  const onImage = (channel: AdvertisedChannel, receiveTime: bigint, sampleTime: bigint | undefined, converted: Converted) => {
    if ('issue' in converted) return markIssue(channel, converted.issue)
    const { payload } = converted
    if (!(payload instanceof Promise)) return appendImage(channel, { receiveTime, sampleTime, payload })
    if (encoding.has(channel.id)) return
    encoding.add(channel.id)
    payload.then(
      (encoded) => appendImage(channel, { receiveTime, sampleTime, payload: encoded }),
      (reason: Error) => state.reportError(channel.topic, reason),
    ).finally(() => encoding.delete(channel.id))
  }

  const gridOf = (topic: string) => {
    let grid = grids.get(topic)
    if (!grid) {
      grid = createGridMerger()
      grids.set(topic, grid)
    }
    return grid
  }

  // 栅格与增量: 合并后写进栅格的通道
  const accumulateGrid = (channel: AdvertisedChannel, receiveTime: bigint, tree: Record<string, unknown>) => {
    if (channel.schemaName === OCCUPANCY_GRID) {
      state.append(channel.topic, [{ receiveTime, payload: gridOf(channel.topic).applyFull(tree) }])
      return
    }
    const topic = channel.topic.slice(0, -GRID_UPDATES_SUFFIX.length)
    const gridId = channelByTopic.get(topic)
    // 只在消息树里看增量, 没看栅格时不合并
    if (gridId === undefined || !channelSubscription.has(gridId) || updatesOf(gridId) !== channel.id) return
    const grid = gridOf(topic).applyUpdate(tree)
    if (grid) state.append(topic, [{ receiveTime, payload: grid }])
  }

  const accumulateMarkers = (channel: AdvertisedChannel, receiveTime: bigint, tree: Record<string, unknown>) => {
    let store = markers.get(channel.id)
    if (!store) {
      store = createMarkerStore()
      markers.set(channel.id, store)
    }
    state.append(channel.topic, [{ receiveTime, payload: store.apply(tree, secondsAt(zero, receiveTime)) }])
  }

  const reportFailure = (channel: AdvertisedChannel, reason: unknown) =>
    state.reportError(channel.topic, reason instanceof Error ? reason : new Error(String(reason)))

  const onData = (buffer: ArrayBuffer) => {
    const view = new DataView(buffer)
    if (buffer.byteLength < MESSAGE_DATA_HEADER || view.getUint8(0) !== MESSAGE_DATA_OPCODE || !rosz) return
    const channelId = subscriptionChannel.get(view.getUint32(1, true))
    const channel = channelId === undefined ? undefined : channels.get(channelId)
    if (!channel || issues.has(channel.id)) return
    const receiveTime = view.getBigUint64(5, true)
    const data = new Uint8Array(buffer, MESSAGE_DATA_HEADER)
    const isDecodable = !channel.undecodable
    try {
      const sampleTime = isDecodable ? rosz.decoder.sampleTime(channel.schemaName, data) : undefined
      if (isImageType(channel.schemaName) && isDecodable) {
        const { tree } = rosz.decoder.decode(channel.schemaName, data) as { tree: Record<string, unknown> }
        const converted =
          channel.schemaName === COMPRESSED_IMAGE
            ? fromCompressed(tree.format as string, tree.data as Uint8Array)
            : fromRaw(tree as Parameters<typeof fromRaw>[0])
        onImage(channel, receiveTime, sampleTime, converted)
        return
      }
      const type = channel.schemaName
      if (isDecodable && type === MARKER_ARRAY) {
        const { decoder } = rosz
        slowMessages.push(channel.id, receiveTime, () => {
          try {
            accumulateMarkers(channel, receiveTime, (decoder.decode(type, data, MARKER_OMITTED_FIELDS) as Decoded).tree)
          } catch (reason) {
            reportFailure(channel, reason)
          }
        })
        return
      }
      if (isDecodable && (type === OCCUPANCY_GRID || type === OCCUPANCY_GRID_UPDATE))
        accumulateGrid(channel, receiveTime, (rosz.decoder.decode(type, data) as Decoded).tree)
      // 增量除了合进栅格, 自身也可在消息树里看
      if (type !== OCCUPANCY_GRID) state.append(channel.topic, [{ receiveTime, sampleTime, payload: { encoding: 'cdr', data } }])
    } catch (reason) {
      reportFailure(channel, reason)
    }
  }

  socket.onopen = () => onStatus('open')
  socket.onclose = () => {
    operations.disconnect()
    onStatus('closed')
  }
  socket.onmessage = (event) => {
    if (typeof event.data === 'string') onControl(JSON.parse(event.data))
    else onData(event.data as ArrayBuffer)
  }
  return () => {
    stopDemand()
    socket.close()
  }
}
