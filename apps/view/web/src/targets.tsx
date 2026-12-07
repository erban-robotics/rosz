/**
 * 话题行尾的视图按钮: 每个 3D 与地图视图一个, 实心的正在画这个话题 (淡色为选了但在后面的标签页里, 没在画也没订阅),
 * 点它只增删那个视图. 点话题行等于点亮边的那个
 * (`defaultTarget`); 虚线框的点了会重新打开该视图. 专注模式中的视图不能改.
 */
import { type ChannelInfo, Hint } from '@erban-robotics/rosz-ui'
import { toggleSceneTopic } from './layout'
import { defaultTarget, type SceneTarget } from './scene'

function describe({ title, isOpen, isVisible, isFocused }: SceneTarget, isDrawn: boolean, isDefault: boolean) {
  if (isFocused) return `${title}在专注模式中, 退出后再改`
  if (isDrawn) return `已在${title}里${isVisible ? '' : ' (在后面的标签页里, 没在画)'}, 点击移出`
  const where = !isOpen ? ' (重新打开它)' : isVisible ? '' : ' (在后面的标签页里)'
  return `加进${title}${where}${isDefault ? ', 点话题行也加到这里' : ''}`
}

export function TargetButtons({
  channel,
  targets,
  catalog,
}: {
  channel: ChannelInfo
  targets: SceneTarget[]
  catalog: ChannelInfo[]
}) {
  const chosen = defaultTarget(channel, targets)
  return targets.map((target) => {
    const isDrawn = target.topics.includes(channel.name)
    const isDefault = target === chosen
    const style = isDrawn
      ? target.isVisible
        ? 'border-primary bg-primary text-primary-foreground'
        : 'border-primary bg-primary-soft text-foreground'
      : isDefault
        ? 'border-primary text-foreground'
        : 'border-line text-foreground-secondary hover:text-foreground'
    return (
      <Hint key={target.id} text={describe(target, isDrawn, isDefault)}>
        {/* 禁用的按钮不发指针事件, 提示挂在外层 */}
        <span className="inline-flex">
          <button
            type="button"
            aria-pressed={isDrawn}
            aria-label={`${target.title}: ${channel.name}`}
            disabled={target.isFocused}
            className={`rounded-sm border px-1 disabled:opacity-40 ${target.isOpen ? '' : 'border-dashed'} ${style}`}
            onClick={() => toggleSceneTopic(target.id, channel, catalog)}
          >
            {target.title}
          </button>
        </span>
      </Hint>
    )
  })
}
