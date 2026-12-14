// rosz-ui 的对外接口. 纯TS部分 (状态, 时钟, 时刻换算) 不依赖React; React侧为Provider, 钩子与面板

// 数据源: 领域类型, 状态, 时钟与时刻换算
export type {
  ChannelFrames,
  ChannelInfo,
  ChannelKind,
  ChannelStats,
  DemandWindow,
  ImagePayload,
  MessagePayload,
  Sample,
  SourceMode,
  TimeAxis,
  TimeRange,
} from './data-source/types'
export {
  createDataSourceState,
  type DataSourceOptions,
  type DataSourceReader,
  type DataSourceState,
  type DataSourceWriter,
} from './data-source/state'
export { nanosecondsAt, type PlaybackClock, secondsAt } from './data-source/clock'
export { compareTimes, type FrameTimes, frameTimesOn, onAxis, WHOLE_TIMELINE } from './data-source/time-axis'
export {
  type DataSource,
  DataSourceContext,
  useAxis,
  useCatalog,
  useChannelPayloads,
  useChannels,
  useChannelStats,
  useDataSource,
  useDiscontinuity,
} from './data-source/react'

// 播放: 时钟的驱动 (回放与实时), 控件, 快捷键, 界面状态
export { type Playback, useClockListener, useClockSelector, useLivePlayback, usePlayback } from './playback/use-playback'
export { PlaybackControls } from './playback/PlaybackControls'
export { usePlaybackShortcuts } from './playback/use-playback-shortcuts'
export {
  type LayoutState,
  type LocalLayout,
  type PlaybackState,
  type SceneCamera,
  useLayoutStore,
  usePlaybackStore,
} from './playback/store'

// 视图组装与布局描述
export { ViewComposition } from './views/ViewComposition'
export { ViewPanel } from './views/ViewPanel'
export { ViewCompositionContext, type ViewCompositionContextValue, type ViewFocus, type ViewGridEditing, type ViewPosePicking, useViewComposition } from './views/view-context'
export {
  type LayerBinding,
  type LayoutDescription,
  type LayoutNode,
  type LayoutParseResult,
  layoutJsonSchema,
  parseLayoutDescription,
  referencedViews,
  type ViewSpec,
  type ViewType,
  VIEW_LAYER_KINDS,
  VIEW_TYPE_LABELS,
} from './views/catalog'
export {
  autoLayout,
  bindingKindOf,
  describeBinding,
  matchesBinding,
  resolveBindings,
  toggleChannel,
  viewTitle,
  visibleChannels,
} from './views/layout-model'
export { axisTimeline } from './views/axis-timeline'

// 面板与其数据形状
export { ImageView } from './image/ImageView'
export { decodeImage, type DecodedFrame, isDepthFormat } from './image/decode'
export { isVideoFormat } from './image/video-keyframes'
export {
  type ImageOverlay,
  isOverlayKind,
  type KeypointsFrame,
  OVERLAY_LAYER_KINDS,
  type OverlayKind,
  parseOverlayContent,
  type SegmentationFrame,
} from './image/image-overlay'
export {
  type DrawableSpatialLayer,
  isSpatialKind,
  type Keypoints3dSample,
  parseSpatialContent,
  type PackedPointCloudSample,
  type PointCloudSample,
  type PoseSample,
  SPATIAL_LAYER_KINDS,
  type SpatialKind,
  type SpatialLayer,
  type TransformEdge,
  type TransformsSample,
} from './scene3d/spatial-layers'
export { LASER_SCAN, POINT_CLOUD2, rosSpatialKind, TF_MESSAGE } from './scene3d/ros-spatial'
export {
  MARKER_ARRAY,
  OCCUPANCY_GRID,
  OCCUPANCY_GRID_UPDATE,
  PATH,
  POLYGON_STAMPED,
  POSE_STAMPED,
  POSE_WITH_COVARIANCE_STAMPED,
} from './scene3d/ros-shapes'
export { createGridMerger, GRID_UPDATES_SUFFIX, type GridMerger, type GridSample } from './scene3d/grid-merge'
export { createMarkerStore, MARKER_OMITTED_FIELDS, type MarkerStore } from './scene3d/markers'
export type { Rgb, Shape, ShapesSample } from './scene3d/shapes'
export { isMapChannel, sceneKindOf, spatialKindOf } from './scene3d/scene-layers'
export type { PlanarPose } from './scene3d/ground'
export type { PosePicking } from './scene3d/PosePicker'
export type { GridEditing } from './scene3d/GridEditor'
export {
  applyGridEdits,
  type GridArea,
  type GridChanges,
  gridChanges,
  type GridEdit,
  type GridOperation,
  type GridPoint,
} from './scene3d/grid-edit'
export { Scene3dView } from './scene3d/Scene3dView'
export { TimelinePanel } from './timeline/TimelinePanel'
export {
  type EventCategoryDefinition,
  type EventKind,
  eventKindOf,
  type QualityCheckEvent,
  type TaskEvent,
} from './timeline/events'
export { columnsOf, type SeriesTrack } from './timeline/series'
export { formatSeconds, latestIndexAtOrBefore } from './timeline/timeline'
export { MessageView } from './message/MessageView'
export { ChannelList, NamespaceTree } from './channels/ChannelList'
export { type DecodedMessage, loadedRosz, loadRosz, type Rosz } from './message/rosz'

// 悬停提示的Provider: 应用骨架挂一个 (面板里的提示须在其内)
export { Hint, HintProvider } from './ui/Hint'
