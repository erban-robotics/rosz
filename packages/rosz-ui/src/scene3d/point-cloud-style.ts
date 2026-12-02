/**
 * 点云的显示样式 (仿RViz PointCloud2的Decay Time与AxisColor, Foxglove的turbo色表): 叠最近一段时间的帧, 没带颜色的按点在基座标系的
 * 高度用turbo上色, 色表范围取当前所叠点的高度分位数 (不写死, 避开零星离群点). 纯TS, 不依赖three.
 */

// 叠最近这么久 (秒) 的帧: 单帧稀疏的雷达 (如MID-360非重复扫描) 叠几帧才看得出形状, 也不显得抖
export const POINT_CLOUD_DECAY_SECONDS = 1.5
// 色表两端取高度的这两个分位
const LOW_QUANTILE = 0.02
const HIGH_QUANTILE = 0.98

// sRGB (0到1) -> 线性 (three的顶点色按线性算)
function srgbToLinear(c: number) {
  return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
}

/** turbo色表 (Google的多项式近似), `t`为0到1, 出sRGB的r g b (0到1) */
export function turbo(t: number): [number, number, number] {
  const x = Math.min(1, Math.max(0, t))
  const r = 0.13572138 + x * (4.6153926 + x * (-42.66032258 + x * (132.13108234 + x * (-152.94239396 + x * 59.28637943))))
  const g = 0.09140261 + x * (2.19418839 + x * (4.84296658 + x * (-14.18503333 + x * (4.27729857 + x * 2.82956604))))
  const b = 0.1066733 + x * (12.64194608 + x * (-60.58204836 + x * (110.36276771 + x * (-89.90310912 + x * 27.34824973))))
  return [r, g, b].map((c) => Math.min(1, Math.max(0, c))) as [number, number, number]
}

// turbo最低的一小段近黑, 在深色背景上看不见, 从这里起用
const TURBO_START = 0.1
// 预算好的线性色, 上色时按下标取
const TURBO_LINEAR = Array.from({ length: 256 }, (_, index) =>
  turbo(TURBO_START + ((1 - TURBO_START) * index) / 255).map(srgbToLinear),
)

/** 色表的高度范围: 各帧点 (x y z交错) 的z合起来的2%到98%分位; 没有点为null */
export function heightRange(clouds: Float32Array[]): [number, number] | null {
  const count = clouds.reduce((sum, positions) => sum + positions.length / 3, 0)
  if (count === 0) return null
  const heights = new Float32Array(count)
  let at = 0
  for (const positions of clouds) for (let index = 2; index < positions.length; index += 3) heights[at++] = positions[index]
  heights.sort()
  const quantile = (q: number) => heights[Math.round(q * (count - 1))]
  return [quantile(LOW_QUANTILE), quantile(HIGH_QUANTILE)]
}

/** 按高度上色: 范围两端为turbo的两端 (蓝到红), 超出的取端点色; 范围为0 (平地) 时都取中间色. 出线性RGB, 与`positions`同长 */
export function colorByHeight(positions: Float32Array, [low, high]: [number, number]) {
  const colors = new Float32Array(positions.length)
  const span = high - low
  for (let index = 2; index < positions.length; index += 3) {
    const t = span > 0 ? (positions[index] - low) / span : 0.5
    const color = TURBO_LINEAR[Math.round(Math.min(1, Math.max(0, t)) * 255)]
    colors[index - 2] = color[0]
    colors[index - 1] = color[1]
    colors[index] = color[2]
  }
  return colors
}
