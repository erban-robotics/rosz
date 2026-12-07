/**
 * 帮助页: 顶栏右端的 "?" 点开. 界面上不铺说明文字, 操作说明与快捷键都收在这里.
 */
import { CircleHelp, X } from 'lucide-react'
import { type ReactNode, useEffect, useState } from 'react'

const KEYS: [string, string][] = [
  ['Ctrl+K', '搜索话题与服务'],
  ['Enter / Esc', '确认 / 放弃等确认的内容'],
  ['Esc', '退出点选或编辑, 关抽屉'],
  ['R P A', '编辑地图: 矩形, 多边形, 画笔'],
  ['F W U', '编辑地图: 设成空闲, 占用, 未知'],
  ['B (按住)', '编辑地图: 看原图'],
  ['[ ]', '编辑地图: 调画笔半径'],
  ['Ctrl+Z', '编辑地图: 删最后一条'],
]

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-1">
      <h3 className="text-sm font-medium text-foreground">{title}</h3>
      <ul className="flex list-disc flex-col gap-0.5 pl-4 text-foreground-secondary">{children}</ul>
    </section>
  )
}

function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="rounded-sm border border-line-strong bg-surface-2 px-1 font-mono text-foreground">{children}</kbd>
}

export function HelpButton() {
  const [isOpen, setOpen] = useState(false)
  useEffect(() => {
    if (!isOpen) return
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [isOpen])
  return (
    <>
      <button
        type="button"
        aria-label="帮助"
        aria-expanded={isOpen}
        className="press rounded-sm p-1 text-foreground-secondary hover:bg-surface-hover hover:text-foreground"
        onClick={() => setOpen(true)}
      >
        <CircleHelp aria-hidden className="size-4" />
      </button>
      {isOpen && (
        <div className="fixed inset-0 z-50 flex items-start justify-center bg-black/40 pt-[8vh]" onMouseDown={() => setOpen(false)}>
          <div
            role="dialog"
            aria-label="帮助"
            className="flex max-h-[84vh] w-[40rem] max-w-[calc(100vw-2rem)] flex-col overflow-hidden rounded-md border border-line-strong bg-surface-1 text-xs shadow-[var(--floating-shadow)]"
            onMouseDown={(event) => event.stopPropagation()}
          >
            <header className="flex items-center border-b border-line px-4 py-2">
              <h2 className="flex-1 text-sm font-medium text-foreground">帮助</h2>
              <button
                type="button"
                aria-label="关闭"
                className="press rounded-sm p-0.5 text-foreground-tertiary hover:bg-surface-hover hover:text-foreground"
                onClick={() => setOpen(false)}
              >
                <X aria-hidden className="size-4" />
              </button>
            </header>
            <div className="flex flex-col gap-4 overflow-auto px-4 py-3 leading-relaxed">
              <Section title="话题">
                <li>点话题行加进面板, 再点移出. 图像进图像面板, 3D 能画的进 3D 或地图, 其余进消息树</li>
                <li>
                  行尾按钮是各视图: 实心为正在画它; 淡色为选了但视图在后面的标签页里 (没在画, 也不订阅); 蓝边的是点话题行时加去的那个;
                  虚线框的视图已关, 点了会重新打开
                </li>
                <li>"消息树" 把路径, 多边形, 位姿这类也加进消息树, 看数值和画曲线</li>
                <li>"静态" 为 transient_local 话题: 后来的订阅者也收得到最后一条</li>
                <li>没人看的话题不订阅: 面板里没有它, 或面板在后面的标签页里</li>
              </Section>
              <Section title="视图">
                <li>拖标签页换位置或拼到别处, 拖分界线调大小. 排布在本机记住, "恢复默认布局" 回到启动时的</li>
                <li>视图顶上一排是它画的话题, 点一下暂时藏起; 划掉的是还没出现的话题</li>
                <li>3D: 左键转动, 右键平移, 滚轮缩放. 地图: 拖动平移 (点选或编辑时用中键或右键), 滚轮缩放. "重新取景" 把所有东西放回视野</li>
                <li>点云按高度上色, 带颜色的用自己的颜色; 叠画最近 1.5 s</li>
                <li>状态视图: 每条诊断一行, 点开看 hardware_id 与键值; "原始" 看整条消息</li>
                <li>曲线: 消息树里的话题列出数值字段, 点字段画进曲线, 点组名 (如 position) 整组加或去. 横轴为收到的时刻</li>
              </Section>
              <Section title="操作">
                <li>
                  <span className="text-status-warning">发出导航目标后真车会动</span>, 确认前看清周围
                </li>
                <li>目标, 初始位姿: 在地图上按下定位置, 拖向要朝的方向, 松开后在地图上方的卡片里确认. 地图要打开并在前面</li>
                <li>服务与动作: 左栏切到 "服务与动作", 点一项在右侧填内容, 预览后确认. 参数服务默认藏起</li>
                <li>没结束的 goal 在顶栏, 随时能取消. 发过的都在顶栏的记录里</li>
                <li>编辑地图: 矩形按住左键拖出, 多边形左键逐个点顶点 (双击, 点回起点或 Enter 闭合), 画笔按住左键涂; 再选设成什么</li>
                <li>编辑只改栅格, 保存前不影响别处; 保存调布局里给的服务</li>
              </Section>
              <section className="flex flex-col gap-1">
                <h3 className="text-sm font-medium text-foreground">快捷键</h3>
                <table className="text-foreground-secondary">
                  <tbody>
                    {KEYS.map(([keys, action]) => (
                      <tr key={keys}>
                        <td className="py-0.5 pr-4 whitespace-nowrap">
                          <Kbd>{keys}</Kbd>
                        </td>
                        <td>{action}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </section>
            </div>
          </div>
        </div>
      )}
    </>
  )
}
