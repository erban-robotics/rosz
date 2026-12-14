/**
 * 解得慢的消息 (MarkerArray, 数千个 Marker 一条要几十毫秒) 排队处理, 不占满主线程: 处理完一条, 至少让出同样长的时间给界面
 * 再处理下一条. 每路一个队列, 轮流处理; 积压超过 [`QUEUE_SPAN_NS`] 丢最旧的, 但每路最新一条总会处理, 只发一次的不会被
 * 高频的那路挤掉. 页面在后台时浏览器把定时器限到每秒一次, 又没有界面要保, 收到即处理.
 */

// 每路队列留的时长 (纳秒, 按接收时间). 处理不过来时稳态丢的条数与它无关, 只决定画面落后多少, 所以取得短
const QUEUE_SPAN_NS = 300_000_000n

type Item = { receiveTime: bigint; run: () => void }

/** `onDropped` 报某路丢了一条; `isHidden` 报页面是否在后台 */
export function createPacedQueue<Key>(onDropped: (key: Key) => void, isHidden = () => document.hidden) {
  // 键按上次处理的先后排: 处理过的挪到最后
  const queues = new Map<Key, Item[]>()
  let timer: ReturnType<typeof setTimeout> | null = null

  const runNext = () => {
    for (const [key, queue] of queues) {
      const item = queue.shift()
      queues.delete(key)
      if (queue.length > 0) queues.set(key, queue)
      if (item) {
        item.run()
        return
      }
    }
  }
  const pump = () => {
    timer = null
    if (queues.size === 0) return
    const start = performance.now()
    runNext()
    // 处理完也等一段: 期间到的排队, 不会一条接一条占着主线程
    timer = setTimeout(pump, performance.now() - start)
  }

  return {
    push(key: Key, receiveTime: bigint, run: () => void) {
      const queue = queues.get(key) ?? []
      queue.push({ receiveTime, run })
      queues.set(key, queue)
      if (isHidden()) {
        while (queues.size > 0) runNext()
        return
      }
      while (receiveTime - queue[0].receiveTime > QUEUE_SPAN_NS) {
        queue.shift()
        onDropped(key)
      }
      if (timer === null) pump()
    },
    /** 退订: 丢掉该路排着的, 不算丢帧 */
    clear(key: Key) {
      queues.delete(key)
    },
  }
}
