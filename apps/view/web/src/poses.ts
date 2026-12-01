// 点选工具: 默认话题, 以及由点选的位姿拼出要发的内容 (不含 header.stamp, 由后端在发布时填)
import type { PlanarPose } from '@erban-robotics/rosz-ui'

export type PickTool = 'goal' | 'initialPose'

export const PICK_TOOLS: Record<PickTool, { label: string; topic: string; type: string }> = {
  goal: { label: '目标', topic: '/goal_pose', type: 'geometry_msgs/msg/PoseStamped' },
  initialPose: { label: '初始位姿', topic: '/initialpose', type: 'geometry_msgs/msg/PoseWithCovarianceStamped' },
}

// 初始位姿的协方差取 RViz 的默认值: x, y (平方米) 与 yaw (平方弧度). 6x6 按行存, 次序为 x y z roll pitch yaw
const POSITION_COVARIANCE = 0.25
const YAW_COVARIANCE = 0.06853891909122467

export function poseMessage(tool: PickTool, { frame, x, y, yaw }: PlanarPose) {
  const header = { frame_id: frame }
  const pose = { position: { x, y, z: 0 }, orientation: { x: 0, y: 0, z: Math.sin(yaw / 2), w: Math.cos(yaw / 2) } }
  if (tool === 'goal') return { header, pose }
  const covariance = new Array<number>(36).fill(0)
  covariance[0] = covariance[7] = POSITION_COVARIANCE
  covariance[35] = YAW_COVARIANCE
  return { header, pose: { pose, covariance } }
}
