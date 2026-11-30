//! 坐标变换的缓存, 树与插值: 输入带时刻的变换, 输出查询结果, 不碰订阅与等待 (见 [`crate::tf`]).
//!
//! 逐段对照 tf2 0.36.23 (jazzy) 的 `BufferCore`, `TimeCache` 与 `StaticCache`, 算式与判断次序都相同, 改动时一并对照.
//! 时刻一律为 Unix 纳秒, 0 表示最新 (同 tf2 的 `TimePointZero`).

use std::collections::{HashMap, VecDeque};

use thiserror::Error;

use crate::Value;

/// 动态变换保留到比最新的早这么多, 同 tf2 默认 (10 s)
const CACHE_NS: i64 = 10 * SEC_NS;
/// 链上至多这么多段, 超过即认为有环, 同 tf2 的 `MAX_GRAPH_DEPTH`
const MAX_DEPTH: usize = 1000;
/// 四元数模长平方与 1 之差的上限, 同 tf2 的 `QUATERNION_NORMALIZATION_TOLERANCE`
const QUATERNION_TOLERANCE: f64 = 10e-3;
pub(crate) const SEC_NS: i64 = 1_000_000_000;

const IDENTITY: Transform = Transform { translation: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0] };

/// 查不到变换的原因, 与 tf2 的异常一一对应.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum TransformError {
    /// 从没收到过此坐标系 (tf2 `LookupException`)
    #[error("没有坐标系 {0}")]
    FrameNotFound(String),
    /// 父子关系成环 (tf2 也是 `LookupException`)
    #[error("查 {source_frame} 到 {target_frame} 的变换时发现 TF 树有环")]
    Loop { target_frame: String, source_frame: String },
    /// 两个坐标系都有, 但不连通 (tf2 `ConnectivityException`)
    #[error("{source_frame} 与 {target_frame} 不在同一棵 TF 树里")]
    NotConnected { target_frame: String, source_frame: String },
    /// 链上有一段没有该时刻的变换 (tf2 `ExtrapolationException`)
    #[error(
        "查 {source_frame} 到 {target_frame} 在 {time_ns} 的变换需要外推: {frame} 到其父坐标系的变换只有 \
         {earliest_ns} 到 {latest_ns} 的 (Unix 纳秒)"
    )]
    Extrapolation {
        target_frame: String,
        source_frame: String,
        time_ns: i64,
        /// 缺变换的那一段的子坐标系
        frame: String,
        /// 这一段现有变换的时刻范围 (含两端), 只有一条时两端相等
        earliest_ns: i64,
        latest_ns: i64,
    },
}

/// 平移 (米) 与旋转 (四元数 xyzw). 也可表示位姿.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: [f64; 3],
    pub rotation: [f64; 4],
}

impl Transform {
    /// 把 `child_frame_id` 里的点换到 `frame_id` 里.
    pub fn transform_point(&self, point: [f64; 3]) -> [f64; 3] {
        add(rotate(unit(self.rotation), point), self.translation)
    }

    /// 把 `child_frame_id` 里的位姿换到 `frame_id` 里.
    pub fn transform_pose(&self, pose: &Transform) -> Transform {
        Transform {
            translation: self.transform_point(pose.translation),
            rotation: multiply(unit(self.rotation), unit(pose.rotation)),
        }
    }

    /// 4x4 齐次矩阵.
    pub fn as_matrix(&self) -> [[f64; 4]; 4] {
        let ([x, y, z], [a, b, c]) = (self.translation, rotation_matrix(unit(self.rotation)));
        [[a[0], a[1], a[2], x], [b[0], b[1], b[2], y], [c[0], c[1], c[2], z], [0.0, 0.0, 0.0, 1.0]]
    }

    /// 先 `self` 再 `next`. 旋转须是单位四元数, 以下同.
    fn then(&self, next: &Transform) -> Transform {
        Transform {
            translation: add(rotate(next.rotation, self.translation), next.translation),
            rotation: multiply(next.rotation, self.rotation),
        }
    }

    fn inverse(&self) -> Transform {
        let rotation = conjugate(self.rotation);
        Transform { translation: rotate(rotation, self.translation.map(|v| -v)), rotation }
    }

    /// 平移线性, 旋转 slerp.
    fn interpolate(&self, next: &Transform, ratio: f64) -> Transform {
        let [x, y, z] = self.translation;
        let [next_x, next_y, next_z] = next.translation;
        let linear = |a: f64, b: f64| (1.0 - ratio) * a + ratio * b;
        Transform {
            translation: [linear(x, next_x), linear(y, next_y), linear(z, next_z)],
            rotation: slerp(self.rotation, next.rotation, ratio),
        }
    }
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn dot(a: [f64; 4], b: [f64; 4]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

fn conjugate([x, y, z, w]: [f64; 4]) -> [f64; 4] {
    [-x, -y, -z, w]
}

fn multiply([ax, ay, az, aw]: [f64; 4], [bx, by, bz, bw]: [f64; 4]) -> [f64; 4] {
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by + ay * bw + az * bx - ax * bz,
        aw * bz + az * bw + ax * by - ay * bx,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn rotate(q: [f64; 4], [x, y, z]: [f64; 3]) -> [f64; 3] {
    let [x, y, z, _] = multiply(multiply(q, [x, y, z, 0.0]), conjugate(q));
    [x, y, z]
}

/// 取短弧.
fn slerp(a: [f64; 4], b: [f64; 4], ratio: f64) -> [f64; 4] {
    let cos = dot(a, b);
    let b = if cos < 0.0 { b.map(|v| -v) } else { b };
    let theta = (cos.abs() / (dot(a, a) * dot(b, b)).sqrt()).min(1.0).acos();
    if theta == 0.0 {
        return a;
    }
    let (from, to) = (((1.0 - ratio) * theta).sin() / theta.sin(), (ratio * theta).sin() / theta.sin());
    [a[0] * from + b[0] * to, a[1] * from + b[1] * to, a[2] * from + b[2] * to, a[3] * from + b[3] * to]
}

/// 不要求归一化; 全零得 NaN.
fn rotation_matrix(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    let s = 2.0 / dot(q, q);
    let (xs, ys, zs) = (x * s, y * s, z * s);
    let (wx, wy, wz) = (w * xs, w * ys, w * zs);
    let (xx, xy, xz) = (x * xs, x * ys, x * zs);
    let (yy, yz, zz) = (y * ys, y * zs, z * zs);
    [[1.0 - (yy + zz), xy - wz, xz + wy], [xy + wz, 1.0 - (xx + zz), yz - wx], [xz - wy, yz + wx, 1.0 - (xx + yy)]]
}

/// 归一化并定正负号. tf2 把每个变换存成 `tf2::Transform` (旋转为矩阵), 收到时与给出结果时都经此一转,
/// 所以没归一化的四元数照收, 全零的成了 NaN.
fn normalize(q: [f64; 4]) -> [f64; 4] {
    let m = rotation_matrix(q);
    let trace = m[0][0] + m[1][1] + m[2][2];
    let mut out = [0.0; 4];
    if trace > 0.0 {
        let s = (trace + 1.0).sqrt();
        out[3] = s * 0.5;
        let s = 0.5 / s;
        out[0] = (m[2][1] - m[1][2]) * s;
        out[1] = (m[0][2] - m[2][0]) * s;
        out[2] = (m[1][0] - m[0][1]) * s;
    } else {
        let i = match m[0][0] < m[1][1] {
            true if m[1][1] < m[2][2] => 2,
            true => 1,
            false if m[0][0] < m[2][2] => 2,
            false => 0,
        };
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let s = (m[i][i] - m[j][j] - m[k][k] + 1.0).sqrt();
        out[i] = s * 0.5;
        let s = 0.5 / s;
        out[3] = (m[k][j] - m[j][k]) * s;
        out[j] = (m[j][i] + m[i][j]) * s;
        out[k] = (m[k][i] + m[i][k]) * s;
    }
    out
}

/// 变换辅助用: 归一化, 全零 (如没填的位姿) 当作不旋转, 同 tf2_geometry_msgs.
fn unit(q: [f64; 4]) -> [f64; 4] {
    if dot(q, q) < f64::EPSILON { IDENTITY.rotation } else { normalize(q) }
}

/// 带时刻的变换, 同 `geometry_msgs/msg/TransformStamped`: 把 `child_frame_id` 里的坐标换到 `frame_id` 里.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformStamped {
    pub stamp_ns: i64,
    pub frame_id: String,
    pub child_frame_id: String,
    pub transform: Transform,
}

impl TransformStamped {
    /// 值树的字段对不上为 None.
    pub fn from_value(value: &Value) -> Option<Self> {
        let header = value.get("header")?;
        let stamp = header.get("stamp")?;
        let transform = value.get("transform")?;
        let number = |part: &str, axis: &str| transform.get(part)?.get(axis)?.as_f64();
        let (translation, rotation) = (|axis| number("translation", axis), |axis| number("rotation", axis));
        Some(TransformStamped {
            stamp_ns: stamp.get("sec")?.as_i64()? * SEC_NS + stamp.get("nanosec")?.as_i64()?,
            frame_id: header.get("frame_id")?.as_str()?.into(),
            child_frame_id: value.get("child_frame_id")?.as_str()?.into(),
            transform: Transform {
                translation: [translation("x")?, translation("y")?, translation("z")?],
                rotation: [rotation("x")?, rotation("y")?, rotation("z")?, rotation("w")?],
            },
        })
    }

    /// 值树, 形状同解码结果. 时刻的秒数须在 int32 内.
    pub fn to_value(&self) -> Value<'static> {
        let message = |fields: Vec<(&str, Value<'static>)>| {
            Value::Message(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
        };
        let numbers = |names: [&'static str; 4], values: &[f64]| {
            message(names.into_iter().zip(values.iter().map(|v| Value::F64(*v))).collect())
        };
        let axes = ["x", "y", "z", "w"];
        let stamp = message(vec![
            ("sec", Value::I32(self.stamp_ns.div_euclid(SEC_NS) as i32)),
            ("nanosec", Value::U32(self.stamp_ns.rem_euclid(SEC_NS) as u32)),
        ]);
        message(vec![
            ("header", message(vec![("stamp", stamp), ("frame_id", Value::String(self.frame_id.clone()))])),
            ("child_frame_id", Value::String(self.child_frame_id.clone())),
            (
                "transform",
                message(vec![
                    ("translation", numbers(axes, &self.transform.translation)),
                    ("rotation", numbers(axes, &self.transform.rotation)),
                ]),
            ),
        ])
    }
}

/// 变换没被收下的原因, 与 tf2 的日志对应.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Error)]
pub(crate) enum Rejected {
    #[error("父子坐标系相同")]
    SelfTransform,
    #[error("没有 child_frame_id")]
    NoChild,
    #[error("没有 frame_id")]
    NoParent,
    #[error("变换含 NaN, 或四元数全零")]
    NotANumber,
    #[error("比已有的最新一条早 10 s 以上 (系统时钟往回跳, 或有发布端的时钟不准); 追上之前的都不收")]
    TooOld,
}

/// 坐标系在 [`FrameTree`] 里的下标.
type FrameId = usize;

/// 一个子坐标系在某一时刻到父坐标系的变换.
#[derive(Clone, Copy, PartialEq)]
struct Sample {
    stamp_ns: i64,
    parent: FrameId,
    transform: Transform,
}

/// 一个子坐标系的变换.
enum Cache {
    /// 只有一条, 任何时刻都有效, 不过期
    Static(Sample),
    /// 非空, 按时刻从早到晚; 时刻相同的按到达次序
    Dynamic(VecDeque<Sample>),
}

impl Cache {
    /// 太旧而不收为 false.
    fn insert(&mut self, sample: Sample) -> bool {
        let samples = match self {
            Cache::Static(current) => {
                *current = sample;
                return true;
            }
            Cache::Dynamic(samples) => samples,
        };
        if let Some(latest_ns) = samples.back().map(|latest| latest.stamp_ns) {
            // 先按原来的最新时刻清理再放: 新来的一条到下次才算数
            while samples.front().is_some_and(|oldest| oldest.stamp_ns + CACHE_NS < latest_ns) {
                samples.pop_front();
            }
            if sample.stamp_ns < latest_ns - CACHE_NS {
                return false;
            }
        }
        let end = samples.partition_point(|s| s.stamp_ns <= sample.stamp_ns);
        let mut same_time = samples.range(..end).rev().take_while(|s| s.stamp_ns == sample.stamp_ns);
        if !same_time.any(|s| *s == sample) {
            samples.insert(end, sample);
        }
        true
    }

    /// 某一时刻的变换; 超出范围为现有的最早与最晚时刻.
    fn get(&self, time_ns: i64) -> Result<Sample, (i64, i64)> {
        let samples = match self {
            Cache::Static(sample) => return Ok(*sample),
            Cache::Dynamic(samples) => samples,
        };
        let (Some(oldest), Some(latest)) = (samples.front(), samples.back()) else { return Err((0, 0)) };
        if time_ns == 0 || time_ns == latest.stamp_ns {
            return Ok(*latest);
        }
        if time_ns == oldest.stamp_ns {
            return Ok(*oldest);
        }
        if time_ns < oldest.stamp_ns || time_ns > latest.stamp_ns {
            return Err((oldest.stamp_ns, latest.stamp_ns));
        }
        // 最早的 < time_ns < 最晚的, 两侧都有
        let next = samples.partition_point(|s| s.stamp_ns <= time_ns);
        let (before, after) = (samples[next - 1], samples[next]);
        if before.parent != after.parent {
            return Ok(before);
        }
        let ratio = (time_ns - before.stamp_ns) as f64 / (after.stamp_ns - before.stamp_ns) as f64;
        Ok(Sample { transform: before.transform.interpolate(&after.transform, ratio), ..before })
    }

    /// 最新一条的时刻 (静态为 0) 与父坐标系.
    fn latest(&self) -> (i64, FrameId) {
        match self {
            Cache::Static(sample) => (0, sample.parent),
            Cache::Dynamic(samples) => samples.back().map_or((0, 0), |s| (s.stamp_ns, s.parent)),
        }
    }
}

/// 全部坐标系与其变换.
#[derive(Default)]
pub(crate) struct FrameTree {
    ids: HashMap<String, FrameId>,
    names: Vec<String>,
    /// 子坐标系的变换; 没有父坐标系的为 None
    caches: Vec<Option<Cache>>,
}

/// 查询走到某一段时该段没有所需时刻的变换.
struct Missing {
    frame: FrameId,
    earliest_ns: i64,
    latest_ns: i64,
}

/// [`FrameTree::walk`] 的失败, 还没带上坐标系名.
enum WalkError {
    Loop,
    NotConnected,
    Missing(Missing),
}

impl FrameTree {
    pub fn insert(&mut self, new: &TransformStamped, is_static: bool) -> Result<(), Rejected> {
        let (parent, child) = (strip_slash(&new.frame_id), strip_slash(&new.child_frame_id));
        let transform = Transform { rotation: normalize(new.transform.rotation), ..new.transform };
        if child == parent {
            return Err(Rejected::SelfTransform);
        }
        if child.is_empty() {
            return Err(Rejected::NoChild);
        }
        if parent.is_empty() {
            return Err(Rejected::NoParent);
        }
        let norm_error = (dot(transform.rotation, transform.rotation) - 1.0).abs();
        // NaN 不小于任何数
        let is_rotation = norm_error < QUATERNION_TOLERANCE;
        if !is_rotation || transform.translation.iter().any(|v| v.is_nan()) {
            return Err(Rejected::NotANumber);
        }
        let (child, parent) = (self.id_or_insert(child), self.id_or_insert(parent));
        let sample = Sample { stamp_ns: new.stamp_ns, parent, transform };
        match (&mut self.caches[child], is_static) {
            (Some(cache @ Cache::Static(_)), true) | (Some(cache @ Cache::Dynamic(_)), false) => {
                if cache.insert(sample) { Ok(()) } else { Err(Rejected::TooOld) }
            }
            // 首次收到, 或换了动静态: 丢掉原来的
            (cache, true) => {
                *cache = Some(Cache::Static(sample));
                Ok(())
            }
            (cache, false) => {
                *cache = Some(Cache::Dynamic(VecDeque::from([sample])));
                Ok(())
            }
        }
    }

    fn id_or_insert(&mut self, name: &str) -> FrameId {
        if let Some(id) = self.ids.get(name) {
            return *id;
        }
        self.names.push(name.into());
        self.caches.push(None);
        self.ids.insert(name.into(), self.names.len() - 1);
        self.names.len() - 1
    }

    /// 把 `source` 里的坐标换到 `target` 里的变换, `time_ns` 为 0 取链上各动态段最新时刻里最早的 (全是静态的为 0).
    /// 两者同名时不看有没有此坐标系.
    pub fn lookup(&self, target: &str, source: &str, time_ns: i64) -> Result<TransformStamped, TransformError> {
        let found = |stamp_ns, transform| TransformStamped {
            stamp_ns,
            frame_id: target.into(),
            child_frame_id: source.into(),
            transform,
        };
        let latest_ns = |id: &FrameId| self.caches[*id].as_ref().map_or(0, |cache| cache.latest().0);
        if target == source {
            let stamp_ns = if time_ns == 0 { self.ids.get(target).map_or(0, latest_ns) } else { time_ns };
            return Ok(found(stamp_ns, IDENTITY));
        }
        let id = |name: &str| self.ids.get(name).ok_or_else(|| TransformError::FrameNotFound(name.into()));
        let (target_id, source_id) = (*id(target)?, *id(source)?);
        let mut time_ns = time_ns;
        let walked = if time_ns == 0 { self.latest_common_time(target_id, source_id) } else { Ok(time_ns) };
        let walked = walked.and_then(|common_ns| {
            time_ns = common_ns;
            self.walk(target_id, source_id, common_ns)
        });
        let (target_frame, source_frame) = (target.to_owned(), source.to_owned());
        match walked {
            // tf2 的结果也经 tf2::Transform 给出
            Ok(t) => Ok(found(time_ns, Transform { rotation: normalize(t.rotation), ..t })),
            Err(WalkError::Loop) => Err(TransformError::Loop { target_frame, source_frame }),
            Err(WalkError::NotConnected) => Err(TransformError::NotConnected { target_frame, source_frame }),
            Err(WalkError::Missing(Missing { frame, earliest_ns, latest_ns })) => Err(TransformError::Extrapolation {
                target_frame,
                source_frame,
                time_ns,
                frame: self.names[frame].clone(),
                earliest_ns,
                latest_ns,
            }),
        }
    }

    /// 从 `source` 走到树根或缺变换处, 再从 `target` 往上走到同一处 (tf2 的 `walkToTopParent` 与 `TransformAccum`).
    fn walk(&self, target: FrameId, source: FrameId, time_ns: i64) -> Result<Transform, WalkError> {
        let missing = |frame, (earliest_ns, latest_ns)| Missing { frame, earliest_ns, latest_ns };

        let mut source_to_top = IDENTITY;
        let mut source_missing = None;
        let mut top = source;
        let mut depth = 0;
        while let Some(cache) = &self.caches[top] {
            let sample = match cache.get(time_ns) {
                Ok(sample) => sample,
                Err(range) => {
                    // 从 target 往上也可能走到这里, 先不报错
                    source_missing = Some(missing(top, range));
                    break;
                }
            };
            if top == target {
                return Ok(source_to_top);
            }
            source_to_top = source_to_top.then(&sample.transform);
            top = sample.parent;
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(WalkError::Loop);
            }
        }

        let mut target_to_top = IDENTITY;
        let mut frame = target;
        depth = 0;
        while frame != top
            && let Some(cache) = &self.caches[frame]
        {
            let sample = cache.get(time_ns).map_err(|range| {
                let target_missing = missing(frame, range);
                // 两边都缺时报最新时刻较晚的那段
                let source_missing = source_missing.take().filter(|m| m.latest_ns >= target_missing.latest_ns);
                WalkError::Missing(source_missing.unwrap_or(target_missing))
            })?;
            if frame == source {
                return Ok(target_to_top.inverse());
            }
            target_to_top = target_to_top.then(&sample.transform);
            frame = sample.parent;
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(WalkError::Loop);
            }
        }
        if frame != top {
            return Err(source_missing.map_or(WalkError::NotConnected, WalkError::Missing));
        }
        Ok(source_to_top.then(&target_to_top.inverse()))
    }

    /// 按各坐标系最新的父坐标系连成的链, 取各动态段最新时刻里最早的; 全是静态的为 0 (tf2 的 `getLatestCommonTime`).
    fn latest_common_time(&self, target: FrameId, source: FrameId) -> Result<i64, WalkError> {
        // 静态段的时刻为 0, 不参与
        let earlier = |common_ns: i64, stamp_ns| if stamp_ns == 0 { common_ns } else { common_ns.min(stamp_ns) };
        let or_static = |common_ns| if common_ns == i64::MAX { 0 } else { common_ns };

        let mut source_chain = Vec::new();
        let mut common_ns = i64::MAX;
        let mut frame = source;
        while let Some(cache) = &self.caches[frame] {
            let (stamp_ns, parent) = cache.latest();
            common_ns = earlier(common_ns, stamp_ns);
            source_chain.push((stamp_ns, parent));
            if parent == target {
                return Ok(or_static(common_ns));
            }
            frame = parent;
            if source_chain.len() > MAX_DEPTH {
                return Err(WalkError::Loop);
            }
        }

        common_ns = i64::MAX;
        frame = target;
        let mut depth = 0;
        let ancestor = loop {
            let Some(cache) = &self.caches[frame] else { return Err(WalkError::NotConnected) };
            let (stamp_ns, parent) = cache.latest();
            common_ns = earlier(common_ns, stamp_ns);
            if source_chain.iter().any(|(_, passed)| *passed == parent) {
                break parent;
            }
            if parent == source {
                return Ok(or_static(common_ns));
            }
            frame = parent;
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(WalkError::Loop);
            }
        };
        for (stamp_ns, parent) in source_chain {
            common_ns = earlier(common_ns, stamp_ns);
            if parent == ancestor {
                break;
            }
        }
        Ok(or_static(common_ns))
    }
}

/// tf2 收变换时去掉名字开头的一个 `/`.
fn strip_slash(name: &str) -> &str {
    name.strip_prefix('/').unwrap_or(name)
}
