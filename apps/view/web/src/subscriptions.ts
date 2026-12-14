/**
 * 查看器的订阅账本: 通道目录, 话题 / 通道号 / 订阅号的双向映射, 按需求算订阅增减, 数据帧按订阅号找通道, 栅格增量找要合进的栅格.
 * 纯状态, 不碰 WebSocket 与解码 (见 adapter.ts): 输入后端的通道目录变化, 需求里的话题, 收到帧的订阅号; 输出订阅指令与该写到哪个通道.
 * 不认 ROS 类型, 栅格与增量的配对由调用方在通道上标出 (`grid`).
 */

export type LedgerChannel = {
  id: number
  topic: string
  // 后端标的解不了的原因
  undecodable?: string | null
  // 栅格全量: 它的增量话题名; 增量: 它合进的全量话题名
  grid?: { role: 'full'; updatesTopic: string } | { role: 'updates'; fullTopic: string }
}

/** 一次同步要发的指令: 新订阅 (订阅号 -> 通道号) 与要退的订阅 */
export type SubscriptionChanges = {
  subscribe: { id: number; channelId: number }[]
  unsubscribe: { id: number; channelId: number }[]
}

export function createSubscriptionLedger<Channel extends LedgerChannel = LedgerChannel>() {
  const channels = new Map<number, Channel>()
  const channelByTopic = new Map<string, number>()
  // 订阅号 -> 通道号; 通道号 -> 订阅号
  const subscriptionChannel = new Map<number, number>()
  const channelSubscription = new Map<number, number>()
  // 通道号 -> 前端发现的解不了的原因 (图像格式), 与后端标的一样不订
  const issues = new Map<number, string>()
  let nextSubscription = 1

  const isSubscribable = (id: number) => !channels.get(id)?.undecodable && !issues.has(id)

  // 全量通道配着的可订的增量通道号; 不是全量或没有增量话题为 undefined
  const updatesOf = (id: number) => {
    const grid = channels.get(id)?.grid
    if (grid?.role !== 'full') return undefined
    const updatesId = channelByTopic.get(grid.updatesTopic)
    const updates = updatesId === undefined ? undefined : channels.get(updatesId)
    return updates?.grid?.role === 'updates' && !updates.undecodable ? updatesId : undefined
  }

  return {
    /** 后端新登通道; 同名话题换了类型 (新通道号) 时旧通道作废 */
    advertise(added: Channel[]) {
      for (const channel of added) {
        const previous = channelByTopic.get(channel.topic)
        if (previous !== undefined) channels.delete(previous)
        channels.set(channel.id, channel)
        channelByTopic.set(channel.topic, channel.id)
      }
    },

    /** 后端撤下通道 (订着的一并忘掉, 不必退订); 返回确实撤下的 */
    unadvertise(ids: number[]) {
      const removed: Channel[] = []
      for (const id of ids) {
        const channel = channels.get(id)
        if (!channel) continue
        channels.delete(id)
        channelByTopic.delete(channel.topic)
        issues.delete(id)
        const subscription = channelSubscription.get(id)
        if (subscription !== undefined) {
          channelSubscription.delete(id)
          subscriptionChannel.delete(subscription)
        }
        removed.push(channel)
      }
      return removed
    },

    /** 标为解不了 (此后不订, 收到的帧也不再交出); 已标过返回 false */
    markIssue(id: number, issue: string) {
      if (issues.has(id)) return false
      issues.set(id, issue)
      return true
    },
    issueOf: (id: number) => issues.get(id) ?? null,

    channel: (id: number) => channels.get(id),
    channels: () => channels.values(),

    /**
     * 需求里的话题 (栅格连同它的增量) = 要订阅的通道, 与已订的比出增减. 新订的通道从头累积 (调用方据此重置合并状态)
     */
    sync(topics: Iterable<string>): SubscriptionChanges {
      const wanted = new Set<number>()
      for (const topic of topics) {
        const id = channelByTopic.get(topic)
        if (id === undefined || !isSubscribable(id)) continue
        const updatesId = updatesOf(id)
        // 先订增量再订全量: 全量之后的增量不漏 (比全量早的会按时间戳丢掉)
        if (updatesId !== undefined) wanted.add(updatesId)
        wanted.add(id)
      }
      const subscribe = [...wanted].filter((channelId) => !channelSubscription.has(channelId)).map((channelId) => {
        const id = nextSubscription++
        subscriptionChannel.set(id, channelId)
        channelSubscription.set(channelId, id)
        return { id, channelId }
      })
      const unsubscribe = [...channelSubscription].filter(([channelId]) => !wanted.has(channelId)).map(([channelId, id]) => {
        channelSubscription.delete(channelId)
        subscriptionChannel.delete(id)
        return { id, channelId }
      })
      return { subscribe, unsubscribe }
    },

    /** 订阅号对应的通道 (含已标解不了的, 丢帧计数用); 已退订或通道已撤下为 undefined */
    subscribed(subscriptionId: number) {
      const channelId = subscriptionChannel.get(subscriptionId)
      return channelId === undefined ? undefined : channels.get(channelId)
    },

    /** 数据帧该交给的通道: 订着, 通道仍在且没标解不了 */
    route(subscriptionId: number) {
      const channelId = subscriptionChannel.get(subscriptionId)
      const channel = channelId === undefined ? undefined : channels.get(channelId)
      return channel && !issues.has(channel.id) ? channel : undefined
    },

    /** 通道仍是目录里的这一个 (没被同名新通道顶替, 没撤下): 迟到的异步结果据此丢掉 */
    isCurrent: (channel: Channel) => channels.get(channel.id) === channel,

    /** 增量要合进的全量话题: 只在全量订着且配的就是这路增量时合并, 否则 undefined (只在消息树里看增量) */
    mergeTarget(channel: Channel) {
      if (channel.grid?.role !== 'updates') return undefined
      const { fullTopic } = channel.grid
      const fullId = channelByTopic.get(fullTopic)
      if (fullId === undefined || !channelSubscription.has(fullId) || updatesOf(fullId) !== channel.id) return undefined
      return fullTopic
    },
  }
}
