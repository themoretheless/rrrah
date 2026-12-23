//! Native, budgeted EPS vector state. Paths use immutable persistent nodes;
//! clipping retains persistent paths; rendering, text and image objects live separately.
use rrrah_core::{BufferError, MemoryBudget, MutableBuffer, SharedBuffer};
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT_CONTEXT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn flatness_limits(mut limits: crate::EpsFlattenLimits, flatness: f64) -> crate::EpsFlattenLimits {
    if limits.tolerance.is_finite() && limits.tolerance > 0. {
        limits.tolerance = limits.tolerance.min(flatness);
    }
    limits
}
pub type EpsMatrix = [f64; 6];
pub type EpsPoint = [f64; 2];
const IDENTITY: EpsMatrix = [1., 0., 0., 1., 0., 0.];
/// Immutable output-device coordinates for an EPS import. The path arena stays
/// in canonical EPS coordinates; device queries must include this mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EpsDeviceContext {
    viewport: EpsMatrix,
    initial_clip: [EpsPoint; 4],
    extent: [u32; 2],
}
impl EpsDeviceContext {
    /// The finite output rectangle is `[0,width]` x `[0,height]`, including the
    /// fractional last pixel created by rounding an EPS page up to whole pixels.
    pub fn new(viewport: EpsMatrix, width: u32, height: u32) -> Result<Self, EpsGraphicsError> {
        finite(viewport)?;
        if width == 0 || height == 0 {
            return Err(EpsGraphicsError::Range);
        }
        let back = inverse(viewport)?;
        let w = f64::from(width);
        let h = f64::from(height);
        Ok(Self {
            viewport,
            extent: [width, height],
            initial_clip: [
                point(back, [0., 0.])?,
                point(back, [w, 0.])?,
                point(back, [w, h])?,
                point(back, [0., h])?,
            ],
        })
    }
    pub fn pixel_extent(self) -> [u32; 2] {
        self.extent
    }
    pub fn viewport(self) -> EpsMatrix {
        self.viewport
    }
    /// Initial device clip expressed in canonical EPS coordinates. This is a
    /// polygon, not an axis-aligned bounding box, for rotated/sheared devices.
    pub fn initial_clip(self) -> [EpsPoint; 4] {
        self.initial_clip
    }
    /// Compose the source CTM with the actual device mapping (column vectors).
    pub fn device_matrix(self, source: EpsMatrix) -> Result<EpsMatrix, EpsGraphicsError> {
        let n = finite(source)?;
        let m = self.viewport;
        finite([
            m[0] * n[0] + m[2] * n[1],
            m[1] * n[0] + m[3] * n[1],
            m[0] * n[2] + m[2] * n[3],
            m[1] * n[2] + m[3] * n[3],
            m[0] * n[4] + m[2] * n[5] + m[4],
            m[1] * n[4] + m[3] * n[5] + m[5],
        ])
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EpsDeviceColor {
    Gray(f64),
    Rgb([f64; 3]),
    Cmyk([f64; 4]),
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EpsStrokeStyle {
    pub color: EpsDeviceColor,
    pub width: f64,
    pub cap: u8,
    pub join: u8,
    pub miter_limit: f64,
    /// Maximum device-space curve approximation error requested by PostScript.
    pub flatness: f64,
    pub dash: crate::EpsDashPattern,
}
impl Default for EpsStrokeStyle {
    fn default() -> Self {
        Self {
            color: EpsDeviceColor::Gray(0.),
            width: 1.,
            cap: 0,
            join: 0,
            miter_limit: 10.,
            flatness: 1.,
            dash: crate::EpsDashPattern::default(),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EpsPathSegment {
    Move(EpsPoint),
    Line {
        start: EpsPoint,
        end: EpsPoint,
    },
    Curve {
        start: EpsPoint,
        control1: EpsPoint,
        control2: EpsPoint,
        end: EpsPoint,
    },
    Close {
        start: EpsPoint,
        end: EpsPoint,
    },
}
#[derive(Debug, Clone, Copy)]
struct Node {
    segment: EpsPathSegment,
    previous: Option<usize>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpsPaintKind {
    Stroke,
    FillNonZero,
    RectFill,
    FillEvenOdd,
    ClipNonZero,
    ClipEvenOdd,
}
#[derive(Debug, Clone, Copy)]
pub struct EpsPaint {
    pub kind: EpsPaintKind,
    /// Final CTM must be retained to define the pen under nonuniform transforms.
    pub matrix: EpsMatrix,
    pub style: EpsStrokeStyle,
    pub node_count: usize,
    head: Option<usize>,
    pub(crate) clip: Option<usize>,
}
#[derive(Debug, Clone, Copy)]
pub struct EpsGraphicsLimits {
    /// Total immutable arena nodes, including saved/discarded path branches.
    pub max_nodes: usize,
    pub max_paints: usize,
    pub max_saved_states: usize,
}
impl Default for EpsGraphicsLimits {
    fn default() -> Self {
        Self {
            max_nodes: 65536,
            max_paints: 4096,
            max_saved_states: 256,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpsGraphicsLimit {
    Nodes,
    Paints,
    SavedStates,
    ClipWork,
}
#[derive(Debug, thiserror::Error)]
pub enum EpsGraphicsError {
    #[error("PostScript graphics has no current point/path")]
    NoCurrentPoint,
    #[error("PostScript graphics matrix cannot be inverted")]
    InvalidMatrix,
    #[error("PostScript graphics value is outside the supported range")]
    Range,
    #[error("PostScript graphics limit: {0:?}")]
    Limit(EpsGraphicsLimit),
    #[error("incompatible PostScript graphics checkpoint context")]
    CheckpointContext,
    #[error("PostScript graphics query cancelled")]
    Cancelled,
    #[error("PostScript path destination is too short")]
    OutputSize,
    #[error(transparent)]
    Memory(#[from] BufferError),
}
#[derive(Debug, Clone, Copy, PartialEq)]
struct State {
    clip: Option<usize>,
    matrix: EpsMatrix,
    style: EpsStrokeStyle,
    head: Option<usize>,
    length: usize,
    point: Option<EpsPoint>,
    subpath: Option<EpsPoint>,
    closed: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            clip: None,
            matrix: IDENTITY,
            style: EpsStrokeStyle::default(),
            head: None,
            length: 0,
            point: None,
            subpath: None,
            closed: false,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
struct SavedState {
    state: State,
    vm_boundary: bool,
}
#[derive(Debug)]
pub struct EpsGraphics {
    context: u64,
    import_boundary: bool,
    device_context: Option<EpsDeviceContext>,
    nodes: MutableBuffer<Node>,
    used_nodes: usize,
    paints: MutableBuffer<EpsPaint>,
    used_paints: usize,
    saved: MutableBuffer<SavedState>,
    depth: usize,
    state: State,
}
/// An immutable, admitted state/stack snapshot for the same live graphics owner.
/// Persistent paths and clips remain in that owner's node arena; this handle
/// does not own/serialize geometry and is not itself a PostScript VM save object.
#[derive(Debug, Clone)]
pub struct EpsGraphicsCheckpoint {
    context: u64,
    state: State,
    saved: SharedBuffer<SavedState>,
    nodes_required: usize,
    paints_required: usize,
}
#[derive(Debug, Clone)]
pub struct EpsVectorScene {
    nodes: SharedBuffer<Node>,
    paints: SharedBuffer<EpsPaint>,
    length: usize,
}
fn finite<const N: usize>(values: [f64; N]) -> Result<[f64; N], EpsGraphicsError> {
    if values.iter().all(|n| n.is_finite()) {
        Ok(values)
    } else {
        Err(EpsGraphicsError::Range)
    }
}
fn point(m: EpsMatrix, p: EpsPoint) -> Result<EpsPoint, EpsGraphicsError> {
    finite([m[0] * p[0] + m[2] * p[1] + m[4], m[1] * p[0] + m[3] * p[1] + m[5]])
}
fn map_segment(segment: EpsPathSegment, matrix: EpsMatrix) -> Result<EpsPathSegment, EpsGraphicsError> {
    Ok(match segment {
        EpsPathSegment::Move(p) => EpsPathSegment::Move(point(matrix, p)?),
        EpsPathSegment::Line { start, end } => EpsPathSegment::Line {
            start: point(matrix, start)?,
            end: point(matrix, end)?,
        },
        EpsPathSegment::Close { start, end } => EpsPathSegment::Close {
            start: point(matrix, start)?,
            end: point(matrix, end)?,
        },
        EpsPathSegment::Curve {
            start,
            control1,
            control2,
            end,
        } => EpsPathSegment::Curve {
            start: point(matrix, start)?,
            control1: point(matrix, control1)?,
            control2: point(matrix, control2)?,
            end: point(matrix, end)?,
        },
    })
}
pub(crate) fn inverse(m: EpsMatrix) -> Result<EpsMatrix, EpsGraphicsError> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0. || !det.is_finite() {
        return Err(EpsGraphicsError::InvalidMatrix);
    }
    finite([
        m[3] / det,
        -m[1] / det,
        -m[2] / det,
        m[0] / det,
        (m[2] * m[5] - m[3] * m[4]) / det,
        (m[1] * m[4] - m[0] * m[5]) / det,
    ])
    .map_err(|_| EpsGraphicsError::InvalidMatrix)
}
impl EpsGraphics {
    /// All arena, paint and save capacities are admitted to the shared budget
    /// before use. Source/code memory belongs to the caller. Initial matrix is
    /// canonical EPS user space, independent of eventual output page/device DPI.
    pub fn new<F: FnMut() -> bool>(
        limits: EpsGraphicsLimits,
        budget: &MemoryBudget,
        mut cancelled: F,
    ) -> Result<Self, EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let nodes = budget.try_buffer(
            limits.max_nodes,
            Node {
                segment: EpsPathSegment::Move([0., 0.]),
                previous: None,
            },
        )?;
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let state = State::default();
        let paints = budget.try_buffer(
            limits.max_paints,
            EpsPaint {
                kind: EpsPaintKind::Stroke,
                matrix: IDENTITY,
                style: state.style,
                node_count: 0,
                head: None,
                clip: None,
            },
        )?;
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let saved = budget.try_buffer(
            limits.max_saved_states,
            SavedState {
                state,
                vm_boundary: false,
            },
        )?;
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let context = {
            let mut current = NEXT_CONTEXT.load(Ordering::Relaxed);
            loop {
                let next = current
                    .checked_add(1)
                    .ok_or(EpsGraphicsError::CheckpointContext)?;
                match NEXT_CONTEXT.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
                {
                    Ok(_) => break current,
                    Err(observed) => current = observed,
                }
            }
        };
        Ok(Self {
            context,
            import_boundary: false,
            device_context: None,
            nodes,
            used_nodes: 0,
            paints,
            used_paints: 0,
            saved,
            depth: 0,
            state,
        })
    }
    /// An importer owns an implicit initial job boundary; it cannot be popped
    /// by source grestore. Standalone graphics retain their unencapsulated model.
    pub(crate) fn enable_import_boundary(&mut self) {
        self.import_boundary = true;
    }
    /// Device ownership is outside source gsave/save state and survives resets.
    pub fn device_context(&self) -> Option<EpsDeviceContext> {
        self.device_context
    }
    pub(crate) fn set_import_device(&mut self, context: EpsDeviceContext) {
        self.device_context = Some(context);
        self.enable_import_boundary();
    }
    /// Capture supported graphics state and the entire current save stack.
    /// Only stack metadata is copied; immutable path/clip nodes and paint records
    /// remain owned by this live context. Cancellation/refusal leaves it unchanged.
    pub fn checkpoint<F: FnMut() -> bool>(
        &self,
        budget: &MemoryBudget,
        mut cancelled: F,
    ) -> Result<EpsGraphicsCheckpoint, EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let mut saved = budget.try_buffer(
            self.depth,
            SavedState {
                state: self.state,
                vm_boundary: false,
            },
        )?;
        for (index, value) in saved.iter_mut().enumerate() {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            *value = self.saved[index];
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        Ok(EpsGraphicsCheckpoint {
            context: self.context,
            state: self.state,
            saved: saved.freeze(),
            nodes_required: self.used_nodes,
            paints_required: self.used_paints,
        })
    }
    /// Restore state/stack atomically after all validation and cancellation checks.
    /// Paints already emitted and persistent node storage are deliberately retained.
    /// VM object rollback, save tokens and graphics save anchors are separate work.
    pub fn restore_checkpoint<F: FnMut() -> bool>(
        &mut self,
        snapshot: &EpsGraphicsCheckpoint,
        mut cancelled: F,
    ) -> Result<(), EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        if snapshot.context != self.context
            || snapshot.nodes_required > self.used_nodes
            || snapshot.paints_required > self.used_paints
            || snapshot.saved.len() > self.saved.len()
        {
            return Err(EpsGraphicsError::CheckpointContext);
        }
        // A bounded validation pass charges caller checkpoints before publication.
        for _ in snapshot.saved.iter() {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        self.saved[..snapshot.saved.len()].copy_from_slice(&snapshot.saved);
        self.depth = snapshot.saved.len();
        self.state = snapshot.state;
        Ok(())
    }
    pub fn matrix(&self) -> EpsMatrix {
        self.state.matrix
    }
    pub fn style(&self) -> EpsStrokeStyle {
        self.state.style
    }
    pub fn node_count(&self) -> usize {
        self.state.length
    }
    pub fn arena_nodes_used(&self) -> usize {
        self.used_nodes
    }
    pub fn current_point(&self) -> Result<EpsPoint, EpsGraphicsError> {
        let p = self.state.point.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        point(inverse(self.state.matrix)?, p)
    }
    /// Restore default EPS user coordinates. Device mapping (bounds, density,
    /// and row direction) is applied separately by the document rasterizer.
    /// Existing device-space paths, clipping, style and saved states survive.
    pub fn init_matrix(&mut self) {
        self.state.matrix = IDENTITY;
    }
    /// Reset initgraphics-owned parameters, preserving flatness, the save stack
    /// and immutable nodes/paint records owned by saved states or the scene.
    pub fn init_graphics(&mut self) {
        let flatness = self.state.style.flatness;
        self.state = State::default();
        self.state.style.flatness = flatness;
    }
    pub fn concat(&mut self, n: EpsMatrix) -> Result<(), EpsGraphicsError> {
        let n = finite(n)?;
        let m = self.state.matrix;
        self.state.matrix = finite([
            m[0] * n[0] + m[2] * n[1],
            m[1] * n[0] + m[3] * n[1],
            m[0] * n[2] + m[2] * n[3],
            m[1] * n[2] + m[3] * n[3],
            m[0] * n[4] + m[2] * n[5] + m[4],
            m[1] * n[4] + m[3] * n[5] + m[5],
        ])?;
        Ok(())
    }
    pub fn translate(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        self.concat([1., 0., 0., 1., x, y])
    }
    pub fn scale(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        self.concat([x, 0., 0., y, 0., 0.])
    }
    pub fn rotate(&mut self, degrees: f64) -> Result<(), EpsGraphicsError> {
        finite([degrees])?;
        let (s, c) = degrees.to_radians().sin_cos();
        self.concat([c, s, -s, c, 0., 0.])
    }
    pub fn gsave(&mut self) -> Result<(), EpsGraphicsError> {
        self.push_saved(false)
    }
    /// Graphics part of a future VM save: grestore/grestoreall cannot pop this
    /// boundary. This does not create a VM save object or snapshot VM objects.
    /// The VM must capture a checkpoint before pushing it and use that checkpoint
    /// only after validating and committing its corresponding VM restore.
    pub fn push_vm_save_boundary(&mut self) -> Result<(), EpsGraphicsError> {
        self.push_saved(true)
    }
    fn push_saved(&mut self, vm_boundary: bool) -> Result<(), EpsGraphicsError> {
        if self.depth == self.saved.len() {
            return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::SavedStates));
        }
        self.saved[self.depth] = SavedState {
            state: self.state,
            vm_boundary,
        };
        self.depth += 1;
        Ok(())
    }
    pub fn grestore(&mut self) -> Result<(), EpsGraphicsError> {
        let Some(depth) = self.depth.checked_sub(1) else {
            if self.import_boundary {
                self.state = State::default();
            }
            return Ok(());
        };
        let saved = self.saved[depth];
        self.state = saved.state;
        if !saved.vm_boundary {
            self.depth = depth;
        }
        Ok(())
    }
    /// Restore to the nearest VM boundary, retaining it, or the bottom ordinary
    /// saved state when there is no boundary. The importer has a permanent initial
    /// boundary; an empty standalone stack has no effect.
    /// Validation/cancellation finishes before any state is published.
    pub fn grestore_all<F: FnMut() -> bool>(&mut self, mut cancelled: F) -> Result<(), EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let mut target = None;
        for index in (0..self.depth).rev() {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            target = Some(index);
            if self.saved[index].vm_boundary {
                break;
            }
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        if let Some(index) = target {
            let saved = self.saved[index];
            self.state = if self.import_boundary && !saved.vm_boundary {
                State::default()
            } else {
                saved.state
            };
            self.depth = if saved.vm_boundary { index + 1 } else { 0 };
        } else if self.import_boundary {
            self.state = State::default();
        }
        Ok(())
    }
    pub fn new_path(&mut self) {
        self.state.head = None;
        self.state.length = 0;
        self.state.point = None;
        self.state.subpath = None;
        self.state.closed = false;
    }
    fn admit_nodes(&self, n: usize) -> Result<(), EpsGraphicsError> {
        if self
            .used_nodes
            .checked_add(n)
            .is_none_or(|end| end > self.nodes.len())
        {
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Nodes))
        } else {
            Ok(())
        }
    }
    fn append(&mut self, segment: EpsPathSegment) {
        self.nodes[self.used_nodes] = Node {
            segment,
            previous: self.state.head,
        };
        self.state.head = Some(self.used_nodes);
        self.used_nodes += 1;
        self.state.length += 1;
    }
    fn move_device(&mut self, p: EpsPoint) -> Result<(), EpsGraphicsError> {
        self.admit_nodes(1)?;
        // Replace a trailing moveto while preserving its immutable saved branch.
        if let Some(head) = self.state.head {
            if matches!(self.nodes[head].segment, EpsPathSegment::Move(_)) {
                self.state.head = self.nodes[head].previous;
                self.state.length -= 1;
            }
        }
        self.append(EpsPathSegment::Move(p));
        self.state.point = Some(p);
        self.state.subpath = Some(p);
        self.state.closed = false;
        Ok(())
    }
    pub fn move_to(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        let p = point(self.state.matrix, finite([x, y])?)?;
        self.move_device(p)
    }
    fn relative(&self, delta: EpsPoint) -> Result<EpsPoint, EpsGraphicsError> {
        let p = self.state.point.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        let d = finite(delta)?;
        let m = self.state.matrix;
        finite([p[0] + m[0] * d[0] + m[2] * d[1], p[1] + m[1] * d[0] + m[3] * d[1]])
    }
    pub fn relative_move_to(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        let p = self.relative([x, y])?;
        self.move_device(p)
    }
    fn resume(&mut self, p: EpsPoint) {
        if self.state.closed {
            self.append(EpsPathSegment::Move(p));
            self.state.subpath = Some(p);
            self.state.closed = false;
        }
    }
    fn line_device(&mut self, end: EpsPoint) -> Result<(), EpsGraphicsError> {
        let start = self.state.point.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        self.admit_nodes(1 + usize::from(self.state.closed))?;
        self.resume(start);
        self.append(EpsPathSegment::Line { start, end });
        self.state.point = Some(end);
        Ok(())
    }
    pub fn line_to(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        let p = point(self.state.matrix, finite([x, y])?)?;
        self.line_device(p)
    }
    pub fn relative_line_to(&mut self, x: f64, y: f64) -> Result<(), EpsGraphicsError> {
        let p = self.relative([x, y])?;
        self.line_device(p)
    }
    fn curve_device(
        &mut self,
        control1: EpsPoint,
        control2: EpsPoint,
        end: EpsPoint,
    ) -> Result<(), EpsGraphicsError> {
        let start = self.state.point.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        self.admit_nodes(1 + usize::from(self.state.closed))?;
        self.resume(start);
        self.append(EpsPathSegment::Curve {
            start,
            control1,
            control2,
            end,
        });
        self.state.point = Some(end);
        Ok(())
    }
    pub fn curve_to(&mut self, coords: [f64; 6]) -> Result<(), EpsGraphicsError> {
        let p = finite(coords)?;
        let m = self.state.matrix;
        self.curve_device(
            point(m, [p[0], p[1]])?,
            point(m, [p[2], p[3]])?,
            point(m, [p[4], p[5]])?,
        )
    }
    /// Circular user-space arc represented by cubic pieces of at most 90 degrees.
    /// Signed radius is retained. Multi-turn sweeps are bounded by the node arena.
    /// A failed or cancelled operation restores the entire previous active path.
    pub fn arc<F: FnMut() -> bool>(
        &mut self,
        coords: [f64; 5],
        clockwise: bool,
        mut cancelled: F,
    ) -> Result<(), EpsGraphicsError> {
        let [x, y, radius, angle1, angle2] = finite(coords)?;
        let direction = if clockwise { -1. } else { 1. };
        let mut sweep = (angle2 - angle1) * direction;
        finite([sweep])?;
        if sweep < 0. {
            sweep = sweep.rem_euclid(360.);
        }
        let pieces = (sweep / 90.).ceil();
        // Check before float-to-integer conversion or any path mutation.
        if pieces > self.nodes.len() as f64 {
            return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Nodes));
        }
        let pieces = pieces as usize;
        let initial_nodes = 1 + usize::from(self.state.point.is_some() && self.state.closed);
        self.admit_nodes(
            pieces
                .checked_add(initial_nodes)
                .ok_or(EpsGraphicsError::Limit(EpsGraphicsLimit::Nodes))?,
        )?;
        let previous = self.state;
        let previous_used = self.used_nodes;
        let result = (|| {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            let start = angle1.rem_euclid(360.).to_radians();
            let trig = |angle: f64| {
                // Preserve exact axis endpoints instead of tiny sin(pi) residuals.
                let degrees = angle.to_degrees().rem_euclid(360.);
                if degrees == 0. {
                    (0., 1.)
                } else if degrees == 90. {
                    (1., 0.)
                } else if degrees == 180. {
                    (0., -1.)
                } else if degrees == 270. {
                    (-1., 0.)
                } else {
                    angle.sin_cos()
                }
            };
            let (s, c) = trig(start);
            let first = finite([x + radius * c, y + radius * s])?;
            if self.state.point.is_some() {
                self.line_to(first[0], first[1])?;
            } else {
                self.move_to(first[0], first[1])?;
            }
            for index in 0..pieces {
                if cancelled() {
                    return Err(EpsGraphicsError::Cancelled);
                }
                let a = start + direction * (index as f64 * 90.).to_radians();
                let b = start + direction * sweep.min((index + 1) as f64 * 90.).to_radians();
                let (sa, ca) = trig(a);
                let (sb, cb) = trig(b);
                let k = (4. / 3.) * ((b - a) / 4.).tan();
                self.curve_to([
                    x + radius * (ca - k * sa),
                    y + radius * (sa + k * ca),
                    x + radius * (cb + k * sb),
                    y + radius * (sb - k * cb),
                    x + radius * cb,
                    y + radius * sb,
                ])?;
            }
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            Ok(())
        })();
        if result.is_err() {
            self.state = previous;
            self.used_nodes = previous_used;
        }
        result
    }
    pub fn relative_curve_to(&mut self, coords: [f64; 6]) -> Result<(), EpsGraphicsError> {
        let p = finite(coords)?;
        self.curve_device(
            self.relative([p[0], p[1]])?,
            self.relative([p[2], p[3]])?,
            self.relative([p[4], p[5]])?,
        )
    }
    pub fn close_path(&mut self) -> Result<(), EpsGraphicsError> {
        if self.state.closed || self.state.point.is_none() {
            return Ok(());
        }
        let start = self.state.point.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        let end = self.state.subpath.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        self.admit_nodes(1)?;
        self.append(EpsPathSegment::Close { start, end });
        self.state.point = Some(end);
        self.state.closed = true;
        Ok(())
    }
    pub fn set_color(&mut self, color: EpsDeviceColor) -> Result<(), EpsGraphicsError> {
        self.state.style.color = match color {
            EpsDeviceColor::Gray(n) => EpsDeviceColor::Gray(finite([n])?[0].clamp(0., 1.)),
            EpsDeviceColor::Rgb(v) => EpsDeviceColor::Rgb(finite(v)?.map(|n| n.clamp(0., 1.))),
            EpsDeviceColor::Cmyk(v) => EpsDeviceColor::Cmyk(finite(v)?.map(|n| n.clamp(0., 1.))),
        };
        Ok(())
    }
    pub fn set_dash(&mut self, pattern: crate::EpsDashPattern) {
        self.state.style.dash = pattern;
    }
    pub fn set_flatness(&mut self, value: f64) -> Result<(), EpsGraphicsError> {
        if !value.is_finite() {
            return Err(EpsGraphicsError::Range);
        }
        self.state.style.flatness = value.clamp(0.2, 100.);
        Ok(())
    }
    pub fn set_line_width(&mut self, width: f64) -> Result<(), EpsGraphicsError> {
        if !width.is_finite() || width < 0. {
            return Err(EpsGraphicsError::Range);
        }
        self.state.style.width = width;
        Ok(())
    }
    pub fn set_line_cap(&mut self, cap: u8) -> Result<(), EpsGraphicsError> {
        if cap > 2 {
            return Err(EpsGraphicsError::Range);
        }
        self.state.style.cap = cap;
        Ok(())
    }
    pub fn set_line_join(&mut self, join: u8) -> Result<(), EpsGraphicsError> {
        if join > 2 {
            return Err(EpsGraphicsError::Range);
        }
        self.state.style.join = join;
        Ok(())
    }
    pub fn set_miter_limit(&mut self, limit: f64) -> Result<(), EpsGraphicsError> {
        if !limit.is_finite() || limit < 1. {
            return Err(EpsGraphicsError::Range);
        }
        self.state.style.miter_limit = limit;
        Ok(())
    }
    /// Records path and pen metadata without rasterizing or substituting previews.
    /// Stroke/fill consume the active path, while saved persistent branches remain.
    /// Numeric rectangle form; preserves the caller's current path and state.
    /// Temporary path nodes remain budgeted in the persistent scene arena.
    pub fn paint_rectangle(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        kind: EpsPaintKind,
    ) -> Result<(), EpsGraphicsError> {
        finite([x, y, width, height, x + width, y + height])?;
        let saved = self.state;
        let used_nodes = self.used_nodes;
        let used_paints = self.used_paints;
        let result = (|| {
            self.new_path();
            self.move_to(x, y)?;
            self.line_to(x + width, y)?;
            self.line_to(x + width, y + height)?;
            self.line_to(x, y + height)?;
            self.close_path()?;
            self.paint(if kind == EpsPaintKind::FillNonZero {
                EpsPaintKind::RectFill
            } else {
                kind
            })
        })();
        self.state = saved;
        if result.is_err() {
            // No new path or paint escaped: reclaim only this operation's
            // unpublished arena suffix so a smaller retry can still fit.
            self.used_nodes = used_nodes;
            self.used_paints = used_paints;
        }
        result
    }
    /// Numeric rectclip clears the current path on success. Failure restores it.
    pub fn clip_rectangle(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Result<(), EpsGraphicsError> {
        finite([x, y, width, height, x + width, y + height])?;
        self.admit_nodes(5)?;
        if self.used_paints == self.paints.len() {
            return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Paints));
        }
        let saved = self.state;
        let used = self.used_nodes;
        let result = (|| {
            self.new_path();
            self.move_to(x, y)?;
            self.line_to(x + width, y)?;
            self.line_to(x + width, y + height)?;
            self.line_to(x, y + height)?;
            self.close_path()?;
            self.clip(false)?;
            self.new_path();
            Ok(())
        })();
        if result.is_err() {
            self.state = saved;
            self.used_nodes = used;
        }
        result
    }
    /// Intersect clipping with the immutable current path without consuming it.
    /// Clip records share the admitted paint arena and refer only to earlier clips.
    pub fn clip(&mut self, even_odd: bool) -> Result<(), EpsGraphicsError> {
        if self.used_paints == self.paints.len() {
            return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Paints));
        }
        self.paints[self.used_paints] = EpsPaint {
            kind: if even_odd {
                EpsPaintKind::ClipEvenOdd
            } else {
                EpsPaintKind::ClipNonZero
            },
            matrix: self.state.matrix,
            style: self.state.style,
            node_count: self.state.length,
            head: self.state.head,
            clip: self.state.clip,
        };
        self.state.clip = Some(self.used_paints);
        self.used_paints += 1;
        Ok(())
    }
    /// Replace the current path with a vector representation of the complete
    /// clip intersection. Source clipping, style and CTM are preserved. All
    /// temporary storage is charged to the supplied root; publication is atomic.
    pub fn clip_path<F: FnMut() -> bool>(
        &mut self,
        limits: crate::EpsClipPathLimits,
        budget: &MemoryBudget,
        mut cancelled: F,
    ) -> Result<(), EpsGraphicsError> {
        let context = self.device_context.ok_or(EpsGraphicsError::CheckpointContext)?;
        if !limits.flatten.tolerance.is_finite()
            || limits.flatten.tolerance <= 0.
            || limits.flatten.max_depth > 32
        {
            return Err(EpsGraphicsError::Range);
        }
        let mut remaining = limits.max_work;
        let mut tick = || {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            remaining = remaining
                .checked_sub(1)
                .ok_or(EpsGraphicsError::Limit(EpsGraphicsLimit::ClipWork))?;
            Ok(())
        };
        tick()?;
        let initial = context.initial_clip();
        let rectangle = |p: [EpsPoint; 4]| {
            [
                EpsPathSegment::Move(p[0]),
                EpsPathSegment::Line {
                    start: p[0],
                    end: p[1],
                },
                EpsPathSegment::Line {
                    start: p[1],
                    end: p[2],
                },
                EpsPathSegment::Line {
                    start: p[2],
                    end: p[3],
                },
                EpsPathSegment::Close {
                    start: p[3],
                    end: p[0],
                },
            ]
        };
        let mut output = None;
        if let Some(mut clip) = self.state.clip {
            let mut groups = 1usize;
            loop {
                tick()?;
                groups = groups.checked_add(1).ok_or(EpsGraphicsError::Range)?;
                if let Some(parent) = self.paints[clip].clip {
                    clip = parent;
                } else {
                    break;
                }
            }
            let mut builder = crate::eps_clip_path::ClipBuilder::new(groups, limits, budget)?;
            let [w, h] = context.pixel_extent().map(f64::from);
            let device = [[0., 0.], [w, 0.], [w, h], [0., h]];
            builder.add_path(&rectangle(device), 0, false, &mut tick)?;
            let mut clip = self.state.clip;
            let mut group = 1;
            while let Some(index) = clip {
                tick()?;
                let paint = self.paints[index];
                let mut raw = budget.try_buffer(paint.node_count, EpsPathSegment::Move([0.; 2]))?;
                let mut head = paint.head;
                let mut at = raw.len();
                while let Some(index) = head {
                    tick()?;
                    at = at.checked_sub(1).ok_or(EpsGraphicsError::Range)?;
                    let node = self.nodes[index];
                    raw[at] = map_segment(node.segment, context.viewport())?;
                    head = node.previous;
                }
                if at != 0 {
                    return Err(EpsGraphicsError::Range);
                }
                let mut failure = None;
                let flat = crate::flatten_eps_path(
                    &raw,
                    flatness_limits(limits.flatten, paint.style.flatness),
                    budget,
                    || match tick() {
                        Ok(()) => false,
                        Err(e) => {
                            failure = Some(e);
                            true
                        }
                    },
                );
                if let Some(e) = failure {
                    return Err(e);
                }
                let flat = flat.map_err(|e| match e {
                    crate::EpsFlattenError::Range => EpsGraphicsError::Range,
                    crate::EpsFlattenError::Limit => EpsGraphicsError::Limit(EpsGraphicsLimit::ClipWork),
                    crate::EpsFlattenError::Cancelled => EpsGraphicsError::Cancelled,
                    crate::EpsFlattenError::Memory(e) => EpsGraphicsError::Memory(e),
                })?;
                builder.add_path(&flat, group, paint.kind == EpsPaintKind::ClipEvenOdd, &mut tick)?;
                clip = paint.clip;
                group += 1;
            }
            let device = builder.finish(budget, &mut tick)?;
            let back = inverse(context.viewport())?;
            let mut world = budget.try_buffer(device.len(), EpsPathSegment::Move([0.; 2]))?;
            for (out, segment) in world.iter_mut().zip(device.iter()) {
                tick()?;
                *out = map_segment(*segment, back)?;
            }
            output = Some(world.freeze());
        }
        let base = rectangle(initial);
        let path = output.as_deref().unwrap_or(&base);
        // Empty clip still has a nonempty, zero-area path as required by PLRM.
        let empty = [EpsPathSegment::Move(initial[0])];
        let path = if path.is_empty() { &empty[..] } else { path };
        if path.len() > limits.max_segments {
            return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::ClipWork));
        }
        self.admit_nodes(path.len())?;
        for _ in path {
            tick()?;
        }
        tick()?;
        self.new_path();
        for &segment in path {
            self.append(segment);
            match segment {
                EpsPathSegment::Move(p) => {
                    self.state.point = Some(p);
                    self.state.subpath = Some(p);
                    self.state.closed = false;
                }
                EpsPathSegment::Line { end, .. } | EpsPathSegment::Curve { end, .. } => {
                    self.state.point = Some(end);
                    self.state.closed = false;
                }
                EpsPathSegment::Close { end, .. } => {
                    self.state.point = Some(end);
                    self.state.closed = true;
                }
            }
        }
        Ok(())
    }
    pub fn init_clip(&mut self) {
        self.state.clip = None;
    }
    pub fn paint(&mut self, kind: EpsPaintKind) -> Result<(), EpsGraphicsError> {
        if self.state.length != 0 {
            if self.used_paints == self.paints.len() {
                return Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Paints));
            }
            self.paints[self.used_paints] = EpsPaint {
                kind,
                matrix: self.state.matrix,
                style: self.state.style,
                node_count: self.state.length,
                head: self.state.head,
                clip: self.state.clip,
            };
            self.used_paints += 1;
        }
        self.new_path();
        Ok(())
    }
    /// PostScript pathbbox: first bound device-space control points, then inverse
    /// transform all four rectangle corners. A trailing moveto is excluded except
    /// when it is the only element (LanguageLevel 2/3). This is not a tight curve box.
    pub fn path_bbox<F: FnMut() -> bool>(&self, mut cancelled: F) -> Result<[f64; 4], EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut head = self.state.head.ok_or(EpsGraphicsError::NoCurrentPoint)?;
        let mut first = true;
        loop {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            let node = self.nodes[head];
            let mut add = |p: EpsPoint| {
                bounds[0] = bounds[0].min(p[0]);
                bounds[1] = bounds[1].min(p[1]);
                bounds[2] = bounds[2].max(p[0]);
                bounds[3] = bounds[3].max(p[1]);
            };
            match node.segment {
                EpsPathSegment::Move(p) => {
                    if !first || self.state.length == 1 {
                        add(p);
                    }
                }
                EpsPathSegment::Line { start, end } | EpsPathSegment::Close { start, end } => {
                    add(start);
                    add(end);
                }
                EpsPathSegment::Curve {
                    start,
                    control1,
                    control2,
                    end,
                } => {
                    add(start);
                    add(control1);
                    add(control2);
                    add(end);
                }
            }
            first = false;
            let Some(previous) = node.previous else { break };
            head = previous;
        }
        let inv = inverse(self.state.matrix)?;
        let mut output = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for p in [
            [bounds[0], bounds[1]],
            [bounds[0], bounds[3]],
            [bounds[2], bounds[1]],
            [bounds[2], bounds[3]],
        ] {
            let p = point(inv, p)?;
            output[0] = output[0].min(p[0]);
            output[1] = output[1].min(p[1]);
            output[2] = output[2].max(p[0]);
            output[3] = output[3].max(p[1]);
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        finite(output)
    }
    pub fn finish(self) -> EpsVectorScene {
        EpsVectorScene {
            nodes: self.nodes.freeze(),
            paints: self.paints.freeze(),
            length: self.used_paints,
        }
    }
}
impl EpsVectorScene {
    /// Materializes exactly one path under the caller's memory root. `transform`
    /// maps canonical world points into the renderer's coordinate space. For
    /// affine strokes, use the inverse paint CTM and apply the pen CTM while
    /// rasterizing; a viewport alone is sufficient for filled paths.
    /// Errors discard the private output, leaving the scene reusable.
    pub fn prepare_path<F: FnMut() -> bool>(
        &self,
        paint: usize,
        transform: EpsMatrix,
        budget: &MemoryBudget,
        mut cancelled: F,
    ) -> Result<SharedBuffer<EpsPathSegment>, EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        finite(transform)?;
        let count = self
            .paints()
            .get(paint)
            .ok_or(EpsGraphicsError::Range)?
            .node_count;
        let mut output = budget.try_buffer(count, EpsPathSegment::Move([0., 0.]))?;
        self.copy_path(paint, &mut output, &mut cancelled)?;
        for segment in output.iter_mut() {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            *segment = match *segment {
                EpsPathSegment::Move(p) => EpsPathSegment::Move(point(transform, p)?),
                EpsPathSegment::Line { start, end } => EpsPathSegment::Line {
                    start: point(transform, start)?,
                    end: point(transform, end)?,
                },
                EpsPathSegment::Close { start, end } => EpsPathSegment::Close {
                    start: point(transform, start)?,
                    end: point(transform, end)?,
                },
                EpsPathSegment::Curve {
                    start,
                    control1,
                    control2,
                    end,
                } => EpsPathSegment::Curve {
                    start: point(transform, start)?,
                    control1: point(transform, control1)?,
                    control2: point(transform, control2)?,
                    end: point(transform, end)?,
                },
            };
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        Ok(output.freeze())
    }
    /// Ordered paint and clip records; clip records establish state and do not paint.
    pub fn paints(&self) -> &[EpsPaint] {
        &self.paints[..self.length]
    }
    /// Exact device-space path equality for a bounded one-mask renderer cache.
    pub(crate) fn same_clip_path<F: FnMut() -> bool>(
        &self,
        first: usize,
        second: usize,
        caller_tolerance: f64,
        mut cancelled: F,
    ) -> Result<bool, EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        if !caller_tolerance.is_finite() || caller_tolerance <= 0. {
            return Err(EpsGraphicsError::Range);
        }
        let a = self.paints().get(first).ok_or(EpsGraphicsError::Range)?;
        let b = self.paints().get(second).ok_or(EpsGraphicsError::Range)?;
        if a.kind != b.kind
            || a.node_count != b.node_count
            || caller_tolerance.min(a.style.flatness) != caller_tolerance.min(b.style.flatness)
        {
            return Ok(false);
        }
        let (mut left, mut right) = (a.head, b.head);
        while let (Some(x), Some(y)) = (left, right) {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            if self.nodes[x].segment != self.nodes[y].segment {
                return Ok(false);
            }
            left = self.nodes[x].previous;
            right = self.nodes[y].previous;
        }
        Ok(left.is_none() && right.is_none())
    }
    /// Copies a painted path in source order into caller-owned scratch. A size
    /// error writes nothing; cancellation may leave a partial destination, which
    /// the caller must discard. The scene is immutable and remains reusable.
    pub fn copy_path<F: FnMut() -> bool>(
        &self,
        paint: usize,
        output: &mut [EpsPathSegment],
        mut cancelled: F,
    ) -> Result<usize, EpsGraphicsError> {
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        let paint = self.paints().get(paint).ok_or(EpsGraphicsError::Range)?;
        if output.len() < paint.node_count {
            return Err(EpsGraphicsError::OutputSize);
        }
        let mut index = paint.node_count;
        let mut head = paint.head;
        while let Some(at) = head {
            if cancelled() {
                return Err(EpsGraphicsError::Cancelled);
            }
            let node = self.nodes[at];
            index -= 1;
            output[index] = node.segment;
            head = node.previous;
        }
        if cancelled() {
            return Err(EpsGraphicsError::Cancelled);
        }
        Ok(paint.node_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clippath_all_cancellations_budgets_and_limits_preserve_source_state() {
        let root = MemoryBudget::new(1_000_000);
        {
            let mut g = EpsGraphics::new(
                EpsGraphicsLimits {
                    max_nodes: 128,
                    max_paints: 4,
                    max_saved_states: 2,
                },
                &root,
                || false,
            )
            .unwrap();
            g.set_import_device(EpsDeviceContext::new([1., 0., 0., -1., 0., 8.], 8, 8).unwrap());
            g.clip_rectangle(1., 1., 6., 6.).unwrap();
            g.move_to(30., 40.).unwrap();
            g.set_line_width(3.).unwrap();
            g.gsave().unwrap();
            let limits = crate::EpsClipPathLimits {
                max_edges: 16,
                max_events: 128,
                max_segments: 64,
                ..Default::default()
            };
            let state = g.state;
            let used = g.used_nodes;
            let paints = g.used_paints;
            let resident = root.used();
            let mut total = 0;
            g.clip_path(limits, &root, || {
                total += 1;
                false
            })
            .unwrap();
            assert!(total > 20);
            let child_peak = root.peak() - resident;
            g.state = state;
            g.used_nodes = used;
            for stop in 1..=total {
                let mut calls = 0;
                assert!(
                    matches!(
                        g.clip_path(limits, &root, || {
                            calls += 1;
                            calls == stop
                        }),
                        Err(EpsGraphicsError::Cancelled)
                    ),
                    "stop={stop}/{total}"
                );
                assert_eq!(g.state, state);
                assert_eq!(g.used_nodes, used);
                assert_eq!(g.used_paints, paints);
                assert_eq!(root.used(), resident);
            }
            let mut refused = 0;
            for cap in 0..=child_peak {
                let child = root.child(cap);
                match g.clip_path(limits, &child, || false) {
                    Ok(()) => {
                        g.state = state;
                        g.used_nodes = used;
                    }
                    Err(EpsGraphicsError::Memory(_)) => {
                        refused += 1;
                        assert_eq!(g.state, state);
                        assert_eq!(g.used_nodes, used);
                    }
                    result => panic!("cap={cap}: {result:?}"),
                }
                assert_eq!(child.used(), 0);
                assert_eq!(root.used(), resident);
            }
            assert!(refused > 0);
            for bad in [
                crate::EpsClipPathLimits {
                    max_edges: 0,
                    ..limits
                },
                crate::EpsClipPathLimits {
                    max_events: 0,
                    ..limits
                },
                crate::EpsClipPathLimits {
                    max_segments: 0,
                    ..limits
                },
                crate::EpsClipPathLimits {
                    max_work: 0,
                    ..limits
                },
                crate::EpsClipPathLimits {
                    flatten: crate::EpsFlattenLimits {
                        max_segments: 0,
                        ..limits.flatten
                    },
                    ..limits
                },
            ] {
                assert!(g.clip_path(bad, &root, || false).is_err());
                assert_eq!(g.state, state);
                assert_eq!(g.used_nodes, used);
                assert_eq!(root.used(), resident);
            }
            g.clip_path(limits, &root, || false).unwrap();
            assert_eq!(g.state.clip, state.clip);
            assert_eq!(g.state.style, state.style);
            assert_eq!(g.state.matrix, state.matrix);
            assert_eq!(g.depth, 1);
            g.grestore().unwrap();
            assert_eq!(g.state, state);
            eprintln!(
                "clippath atomicity: {total} cancellation points, {} byte budgets, {refused} memory refusals; exact retry",
                child_peak + 1
            );
        }
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn import_device_mapping_roundtrip_and_lifetime() {
        // Fractional 3.25 x 2.25 point page at 2 pixels/point, rounded to 7x5.
        let context = EpsDeviceContext::new([2., 0., 0., -2., 4., 8.], 7, 5).unwrap();
        assert_eq!(
            context.initial_clip(),
            [[-2., 4.], [1.5, 4.], [1.5, 1.5], [-2., 1.5]]
        );
        let source = [0., 3., -4., 0., 5., -6.];
        let device = context.device_matrix(source).unwrap();
        assert_eq!(device, [0., -6., -8., 0., 14., 20.]);
        assert_eq!(point(device, [2., 3.]).unwrap(), [-10., 8.]);
        let root = MemoryBudget::new(100_000);
        {
            let mut g = EpsGraphics::new(
                EpsGraphicsLimits {
                    max_nodes: 8,
                    max_paints: 2,
                    max_saved_states: 2,
                },
                &root,
                || false,
            )
            .unwrap();
            let resident = root.used();
            assert_eq!(g.device_context(), None);
            g.set_import_device(context);
            g.gsave().unwrap();
            g.concat(source).unwrap();
            g.init_matrix();
            g.init_graphics();
            g.grestore().unwrap();
            g.grestore_all(|| false).unwrap();
            assert_eq!(g.device_context(), Some(context));
            assert_eq!(root.used(), resident);
        }
        assert_eq!(root.used(), 0);
        // Sheared mapping retains the exact polygon instead of its bounding box.
        let shear = EpsDeviceContext::new([1., 0., 1., 1., 0., 0.], 4, 3).unwrap();
        assert_eq!(shear.initial_clip(), [[0., 0.], [4., 0.], [1., 3.], [-3., 3.]]);
        for (i, p) in shear.initial_clip().into_iter().enumerate() {
            assert_eq!(
                point(shear.viewport(), p).unwrap(),
                [[0., 0.], [4., 0.], [4., 3.], [0., 3.]][i]
            );
        }
        assert!(EpsDeviceContext::new(IDENTITY, 0, 1).is_err());
        assert!(EpsDeviceContext::new([0.; 6], 1, 1).is_err());
        assert!(EpsDeviceContext::new([f64::NAN; 6], 1, 1).is_err());
        assert!(context.device_matrix([f64::INFINITY; 6]).is_err());
        assert!(EpsDeviceContext::new([f64::MIN_POSITIVE, 0., 0., 1., 0., 0.], u32::MAX, 1).is_err());
    }
    #[test]
    fn flatness_import_boundary_cancel_is_atomic_and_needs_no_saved_slot() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(
            EpsGraphicsLimits {
                max_nodes: 4,
                max_paints: 1,
                max_saved_states: 0,
            },
            &root,
            || false,
        )
        .unwrap();
        g.enable_import_boundary();
        g.set_flatness(7.).unwrap();
        let resident = root.used();
        for stop in 1..=2 {
            let mut at = 0;
            assert!(matches!(
                g.grestore_all(|| {
                    at += 1;
                    at == stop
                }),
                Err(EpsGraphicsError::Cancelled)
            ));
            assert_eq!(g.style().flatness, 7.);
            assert_eq!(root.used(), resident);
        }
        g.grestore_all(|| false).unwrap();
        assert_eq!(g.style().flatness, 1.);
        g.set_flatness(7.).unwrap();
        g.init_graphics();
        assert_eq!(g.style().flatness, 7.);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(g.set_flatness(bad), Err(EpsGraphicsError::Range)));
            assert_eq!(g.style().flatness, 7.);
        }
        g.grestore().unwrap();
        assert_eq!(g.style().flatness, 1.);
        drop(g);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn vm_boundaries_survive_grestore_and_grestoreall_and_checkpoint() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
        g.set_line_width(2.).unwrap();
        g.gsave().unwrap();
        let before = g.checkpoint(&root, || false).unwrap();
        g.set_line_width(3.).unwrap();
        g.push_vm_save_boundary().unwrap();
        let outer = g.checkpoint(&root, || false).unwrap();
        g.set_line_width(4.).unwrap();
        g.grestore().unwrap();
        assert_eq!((g.style().width, g.depth), (3., 2));
        g.set_line_width(5.).unwrap();
        g.gsave().unwrap();
        g.set_line_width(6.).unwrap();
        g.push_vm_save_boundary().unwrap();
        g.set_line_width(7.).unwrap();
        g.gsave().unwrap();
        g.set_line_width(8.).unwrap();
        g.grestore_all(|| false).unwrap();
        assert_eq!((g.style().width, g.depth), (6., 4));
        g.set_line_width(9.).unwrap();
        g.grestore().unwrap();
        assert_eq!((g.style().width, g.depth), (6., 4));
        // Restoring a pre-inner snapshot removes the inner boundary and its stack.
        g.restore_checkpoint(&outer, || false).unwrap();
        g.set_line_width(10.).unwrap();
        g.grestore_all(|| false).unwrap();
        assert_eq!((g.style().width, g.depth), (3., 2));
        g.restore_checkpoint(&before, || false).unwrap();
        g.set_line_width(11.).unwrap();
        g.grestore_all(|| false).unwrap();
        assert_eq!((g.style().width, g.depth), (2., 0));
        g.set_line_width(12.).unwrap();
        g.grestore_all(|| false).unwrap();
        g.grestore().unwrap();
        assert_eq!((g.style().width, g.depth), (12., 0));
        drop((g, before, outer));
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn grestoreall_cancellation_and_boundary_limit_are_atomic() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
        g.push_vm_save_boundary().unwrap();
        for i in 1..16 {
            g.set_line_width(i as f64).unwrap();
            g.gsave().unwrap();
        }
        g.set_line_width(99.).unwrap();
        let state = g.state;
        let stack = g.saved[..g.depth].to_vec();
        let charged = root.used();
        assert!(matches!(
            g.push_vm_save_boundary(),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::SavedStates))
        ));
        for stop in 1..=18 {
            let mut calls = 0;
            assert!(matches!(
                g.grestore_all(|| {
                    calls += 1;
                    calls == stop
                }),
                Err(EpsGraphicsError::Cancelled)
            ));
            assert_eq!(g.state, state);
            assert_eq!(&g.saved[..g.depth], &stack);
            assert_eq!(root.used(), charged);
        }
        g.grestore_all(|| false).unwrap();
        assert_eq!((g.style().width, g.depth), (1., 1));
        assert_eq!(root.used(), charged);
        drop(g);
        assert_eq!(root.used(), 0);
    }
    fn checkpoint_scene(g: &mut EpsGraphics) {
        g.clip_rectangle(0., 0., 3., 8.).unwrap();
        g.set_color(EpsDeviceColor::Rgb([0., 1., 0.])).unwrap();
        g.move_to(1., 1.).unwrap();
        g.line_to(4., 1.).unwrap();
        g.line_to(4., 4.).unwrap();
        g.line_to(1., 4.).unwrap();
        g.close_path().unwrap();
        g.gsave().unwrap();
        g.set_line_width(2.).unwrap();
        g.gsave().unwrap();
    }
    #[test]
    fn checkpoint_restores_clip_path_and_stack_without_erasing_later_paints() {
        let root = MemoryBudget::new(1_000_000);
        let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
        checkpoint_scene(&mut g);
        let old = g.state;
        let stack = g.saved[..g.depth].to_vec();
        let before = root.used();
        let snapshot = g.checkpoint(&root, || false).unwrap();
        assert_eq!(root.used() - before, snapshot.saved.capacity_bytes());
        let clone = snapshot.clone();
        assert!(clone.saved.ptr_eq(&snapshot.saved));
        assert_eq!(root.used() - before, snapshot.saved.capacity_bytes());
        g.init_graphics();
        g.set_color(EpsDeviceColor::Rgb([1., 0., 0.])).unwrap();
        g.paint_rectangle(5., 5., 2., 2., EpsPaintKind::RectFill).unwrap();
        let nodes = g.used_nodes;
        let paints = g.used_paints;
        g.restore_checkpoint(&snapshot, || false).unwrap();
        assert_eq!(g.state, old);
        assert_eq!(g.state.matrix.map(f64::to_bits), old.matrix.map(f64::to_bits));
        assert_eq!(&g.saved[..g.depth], &stack);
        assert_eq!((g.used_nodes, g.used_paints), (nodes, paints));
        g.paint(EpsPaintKind::FillNonZero).unwrap();
        let scene = g.finish();
        assert_eq!(scene.paints().len(), 3);
        let pixels = crate::rasterize_eps_scene(
            &scene,
            8,
            8,
            [1., 0., 0., -1., 0., 8.],
            crate::EpsRasterColorPolicy::DeviceGrayRgbAsSrgb,
            crate::EpsRasterLimits::default(),
            &root,
            || false,
        )
        .unwrap();
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let (x, y) = (i % 8, i / 8);
            let expected = if (1..3).contains(&x) && (4..7).contains(&y) {
                [0, 255, 0, 255]
            } else if (5..7).contains(&x) && (1..3).contains(&y) {
                [255, 0, 0, 255]
            } else {
                [0; 4]
            };
            assert_eq!(pixel, expected, "pixel {x},{y}");
        }
        drop((pixels, scene));
        assert_eq!(root.used(), snapshot.saved.capacity_bytes());
        drop((snapshot, clone));
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn checkpoint_admission_cancel_and_foreign_context_preserve_published_state() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
        checkpoint_scene(&mut g);
        let state = g.state;
        let stack = g.saved[..g.depth].to_vec();
        let bytes = (g.depth * std::mem::size_of::<SavedState>()) as u64;
        let short = MemoryBudget::new(bytes - 1);
        assert!(matches!(
            g.checkpoint(&short, || false),
            Err(EpsGraphicsError::Memory(_))
        ));
        assert_eq!(short.used(), 0);
        let metadata = MemoryBudget::new(bytes);
        for stop in 1..=g.depth + 2 {
            let mut at = 0;
            assert!(matches!(
                g.checkpoint(&metadata, || {
                    at += 1;
                    at == stop
                }),
                Err(EpsGraphicsError::Cancelled)
            ));
            assert_eq!(metadata.used(), 0);
            assert_eq!(g.state, state);
            assert_eq!(&g.saved[..g.depth], &stack);
        }
        let snapshot = g.checkpoint(&metadata, || false).unwrap();
        assert_eq!(metadata.used(), bytes);
        g.init_graphics();
        g.translate(9., 11.).unwrap();
        g.gsave().unwrap();
        let changed = g.state;
        let saved = g.saved[..g.depth].to_vec();
        let depth = g.depth;
        for stop in 1..=snapshot.saved.len() + 2 {
            let mut at = 0;
            assert!(matches!(
                g.restore_checkpoint(&snapshot, || {
                    at += 1;
                    at == stop
                }),
                Err(EpsGraphicsError::Cancelled)
            ));
            assert_eq!(g.state, changed);
            assert_eq!(&g.saved[..g.depth], &saved);
            assert_eq!(g.depth, depth);
        }
        let mut other = EpsGraphics::new(limits(), &root, || false).unwrap();
        checkpoint_scene(&mut other);
        let old = other.state;
        assert!(matches!(
            other.restore_checkpoint(&snapshot, || false),
            Err(EpsGraphicsError::CheckpointContext)
        ));
        assert_eq!(other.state, old);
        g.restore_checkpoint(&snapshot, || false).unwrap();
        assert_eq!(g.state, state);
        drop(g);
        assert!(matches!(
            other.restore_checkpoint(&snapshot, || false),
            Err(EpsGraphicsError::CheckpointContext)
        ));
        drop(other);
        assert_eq!(root.used(), 0);
        drop(snapshot);
        assert_eq!(metadata.used(), 0);
    }

    #[test]
    fn numeric_rectclip_clears_success_and_preserves_failed_path_and_arena() {
        let root = MemoryBudget::new(100_000);
        for max_nodes in [6, 12] {
            let mut g = EpsGraphics::new(
                EpsGraphicsLimits {
                    max_nodes,
                    max_paints: 2,
                    max_saved_states: 1,
                },
                &root,
                || false,
            )
            .unwrap();
            g.move_to(1., 2.).unwrap();
            g.line_to(3., 4.).unwrap();
            let used = g.arena_nodes_used();
            if max_nodes == 6 {
                assert!(g.clip_rectangle(0., 0., 1., 1.).is_err());
                assert_eq!(g.current_point().unwrap(), [3., 4.]);
                assert_eq!(g.arena_nodes_used(), used);
            } else {
                g.scale(2., 1.).unwrap();
                let current = g.current_point().unwrap();
                assert!(g.clip_rectangle(f64::MAX / 4., 0., f64::MAX / 2., 1.).is_err());
                assert_eq!(g.current_point().unwrap(), current);
                assert_eq!(g.arena_nodes_used(), used);
                assert_eq!(g.used_paints, 0);
                g.gsave().unwrap();
                g.clip_rectangle(7., 7., -6., -6.).unwrap();
                assert_eq!(g.node_count(), 0);
                assert!(matches!(g.current_point(), Err(EpsGraphicsError::NoCurrentPoint)));
                assert_eq!(g.state.clip, Some(0));
                g.grestore().unwrap();
                assert_eq!(g.current_point().unwrap(), current);
                assert_eq!(g.state.clip, None);
            }
            drop(g);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn clipping_keeps_path_and_restores_saved_branches_with_bounded_records() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(
            EpsGraphicsLimits {
                max_nodes: 8,
                max_paints: 3,
                max_saved_states: 1,
            },
            &root,
            || false,
        )
        .unwrap();
        g.move_to(1., 2.).unwrap();
        g.line_to(3., 4.).unwrap();
        g.clip(false).unwrap();
        assert_eq!(g.node_count(), 2);
        assert_eq!(g.current_point().unwrap(), [3., 4.]);
        g.gsave().unwrap();
        g.new_path();
        g.clip(true).unwrap();
        g.init_clip();
        g.grestore().unwrap();
        g.paint(EpsPaintKind::Stroke).unwrap();
        assert_eq!(g.paints[2].clip, Some(0));
        assert!(matches!(
            g.clip(false),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Paints))
        ));
        assert_eq!(g.state.clip, Some(0));
        drop(g);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn arcs_preserve_turns_transform_and_roll_back_failed_paths() {
        let root = MemoryBudget::new(100_000);
        {
            let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
            g.scale(2., 3.).unwrap();
            g.arc([1., 2., 4., 0., 720.], false, || false).unwrap();
            assert_eq!(g.node_count(), 9);
            assert_eq!(g.current_point().unwrap(), [5., 2.]);
            let used = g.arena_nodes_used();
            let current = g.current_point().unwrap();
            let mut ticks = 0;
            assert!(matches!(
                g.arc([0., 0., 2., 360., 0.], true, || {
                    ticks += 1;
                    ticks == 3
                }),
                Err(EpsGraphicsError::Cancelled)
            ));
            assert_eq!(g.arena_nodes_used(), used);
            assert_eq!(g.current_point().unwrap(), current);
            for args in [
                [0., 0., 1., 0., 1e30],
                [f64::MAX, 0., f64::MAX, 0., 90.],
                [0., 0., 1., f64::NAN, 90.],
            ] {
                assert!(g.arc(args, false, || false).is_err());
                assert_eq!(g.arena_nodes_used(), used);
                assert_eq!(g.current_point().unwrap(), current);
            }
            g.new_path();
            g.arc([0., 0., -2., 0., 90.], false, || false).unwrap();
            assert_eq!(g.current_point().unwrap(), [0., -2.]);
            g.new_path();
            g.arc([0., 0., 2., 90., 0.], false, || false).unwrap();
            assert_eq!(g.node_count(), 4);
            assert_eq!(g.current_point().unwrap(), [2., 0.]);
        }
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn prepared_path_admits_exact_storage_transforms_and_releases_failed_output() {
        let source_root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(limits(), &source_root, || false).unwrap();
        g.scale(2., 3.).unwrap();
        g.move_to(1., 2.).unwrap();
        g.curve_to([2., 3., 4., 5., 6., 7.]).unwrap();
        g.close_path().unwrap();
        g.paint(EpsPaintKind::Stroke).unwrap();
        let scene = g.finish();
        let bytes = (3 * std::mem::size_of::<EpsPathSegment>()) as u64;
        let refused = MemoryBudget::new(bytes - 1);
        assert!(matches!(
            scene.prepare_path(0, IDENTITY, &refused, || false),
            Err(EpsGraphicsError::Memory(_))
        ));
        assert_eq!((refused.used(), refused.peak()), (0, 0));
        let root = MemoryBudget::new(bytes);
        let path = scene
            .prepare_path(0, inverse(scene.paints()[0].matrix).unwrap(), &root, || false)
            .unwrap();
        assert_eq!(path[0], EpsPathSegment::Move([1., 2.]));
        assert_eq!(
            path[1],
            EpsPathSegment::Curve {
                start: [1., 2.],
                control1: [2., 3.],
                control2: [4., 5.],
                end: [6., 7.]
            }
        );
        assert_eq!(
            path[2],
            EpsPathSegment::Close {
                start: [6., 7.],
                end: [1., 2.]
            }
        );
        let last = path.clone();
        drop(path);
        assert_eq!(root.used(), bytes);
        drop(last);
        assert_eq!(root.used(), 0);
        let mut polls = 0;
        assert!(matches!(
            scene.prepare_path(0, IDENTITY, &root, || {
                polls += 1;
                polls == 7
            }),
            Err(EpsGraphicsError::Cancelled)
        ));
        assert_eq!(root.used(), 0);
        assert!(matches!(
            scene.prepare_path(0, [f64::MAX, 0., 0., 1., 0., 0.], &root, || false),
            Err(EpsGraphicsError::Range)
        ));
        assert_eq!(root.used(), 0);
        assert!(scene.prepare_path(0, IDENTITY, &root, || false).is_ok());
        assert_eq!(root.used(), 0);
    }
    fn limits() -> EpsGraphicsLimits {
        EpsGraphicsLimits {
            max_nodes: 128,
            max_paints: 8,
            max_saved_states: 16,
        }
    }
    #[test]
    fn independent_graphics_queries_match_ghostscript_state_and_path_rules() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/eps/graphics-ghostscript-reference.json"
        ))
        .unwrap();
        let cases = reference["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 17);
        let mut max_error = 0f64;
        for case in cases {
            let root = MemoryBudget::new(100_000);
            let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
            let mut values = Vec::new();
            for action in case["actions"].as_array().unwrap() {
                let a = action.as_array().unwrap();
                let op = a[0].as_str().unwrap();
                let n = |i: usize| a[i].as_f64().unwrap();
                match op {
                    "moveto" => g.move_to(n(1), n(2)).unwrap(),
                    "lineto" => g.line_to(n(1), n(2)).unwrap(),
                    "rmoveto" => g.relative_move_to(n(1), n(2)).unwrap(),
                    "rlineto" => g.relative_line_to(n(1), n(2)).unwrap(),
                    "curveto" => g.curve_to([n(1), n(2), n(3), n(4), n(5), n(6)]).unwrap(),
                    "rcurveto" => g.relative_curve_to([n(1), n(2), n(3), n(4), n(5), n(6)]).unwrap(),
                    "translate" => g.translate(n(1), n(2)).unwrap(),
                    "scale" => g.scale(n(1), n(2)).unwrap(),
                    "rotate" => g.rotate(n(1)).unwrap(),
                    "closepath" => g.close_path().unwrap(),
                    "newpath" => g.new_path(),
                    "gsave" => g.gsave().unwrap(),
                    "grestore" => g.grestore().unwrap(),
                    "stroke" => g.paint(EpsPaintKind::Stroke).unwrap(),
                    "fill" => g.paint(EpsPaintKind::FillNonZero).unwrap(),
                    "currentpoint" => values.extend(g.current_point().unwrap()),
                    "pathbbox" => values.extend(g.path_bbox(|| false).unwrap()),
                    "setrgbcolor" => g.set_color(EpsDeviceColor::Rgb([n(1), n(2), n(3)])).unwrap(),
                    "setcmykcolor" => g
                        .set_color(EpsDeviceColor::Cmyk([n(1), n(2), n(3), n(4)]))
                        .unwrap(),
                    "currentrgbcolor" => {
                        let EpsDeviceColor::Rgb(v) = g.style().color else {
                            panic!()
                        };
                        values.extend(v);
                    }
                    "currentcmykcolor" => {
                        let EpsDeviceColor::Cmyk(v) = g.style().color else {
                            panic!()
                        };
                        values.extend(v);
                    }
                    "setlinewidth" => g.set_line_width(n(1)).unwrap(),
                    "currentlinewidth" => values.push(g.style().width),
                    _ => panic!("unknown reference action {op}"),
                }
            }
            let expected = case["values"].as_array().unwrap();
            assert_eq!(values.len(), expected.len());
            for (actual, expected) in values.iter().zip(expected) {
                let error = (actual - expected.as_f64().unwrap()).abs();
                max_error = max_error.max(error);
                assert!(
                    error <= 0.001,
                    "{case}: actual={actual}, expected={expected}, error={error}"
                );
            }
            drop(g);
            assert_eq!(root.used(), 0);
        }
        eprintln!("17 graphics reference cases; max numeric difference={max_error}");
    }
    #[test]
    fn persistent_fill_stroke_scene_reuses_geometry_preserves_pen_and_last_owner() {
        let root = MemoryBudget::new(100_000);
        let caps = EpsGraphicsLimits {
            max_nodes: 8,
            max_paints: 3,
            max_saved_states: 2,
        };
        let mut g = EpsGraphics::new(caps, &root, || false).unwrap();
        g.move_to(0., 0.).unwrap();
        g.line_to(10., 0.).unwrap();
        g.line_to(10., 10.).unwrap();
        g.close_path().unwrap();
        g.set_color(EpsDeviceColor::Rgb([0.1, 0.2, 0.3])).unwrap();
        g.gsave().unwrap();
        g.paint(EpsPaintKind::FillNonZero).unwrap();
        assert!(matches!(g.current_point(), Err(EpsGraphicsError::NoCurrentPoint)));
        g.grestore().unwrap();
        assert_eq!(g.current_point().unwrap(), [0., 0.]);
        g.set_line_width(2.).unwrap();
        g.scale(2., 3.).unwrap();
        g.paint(EpsPaintKind::Stroke).unwrap();
        assert_eq!(g.arena_nodes_used(), 4);
        let scene = g.finish();
        assert_eq!(scene.paints().len(), 2);
        assert_eq!(scene.paints()[0].head, scene.paints()[1].head);
        assert_eq!(scene.paints()[1].matrix, [2., 0., 0., 3., 0., 0.]);
        assert_eq!(scene.paints()[1].style.width, 2.);
        let mut fill = [EpsPathSegment::Move([0., 0.]); 4];
        let mut stroke = fill;
        scene.copy_path(0, &mut fill, || false).unwrap();
        scene.copy_path(1, &mut stroke, || false).unwrap();
        assert_eq!(fill, stroke);
        assert_eq!(fill[0], EpsPathSegment::Move([0., 0.]));
        assert_eq!(
            fill[3],
            EpsPathSegment::Close {
                start: [10., 10.],
                end: [0., 0.]
            }
        );
        let admitted = (caps.max_nodes * std::mem::size_of::<Node>()
            + caps.max_paints * std::mem::size_of::<EpsPaint>()) as u64;
        assert_eq!(root.used(), admitted);
        let held = scene.clone();
        drop(scene);
        assert_eq!(root.used(), admitted);
        drop(held);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn initgraphics_clears_current_path_and_clip_without_reclaiming_saved_nodes() {
        let root = MemoryBudget::new(100_000);
        let mut g = EpsGraphics::new(limits(), &root, || false).unwrap();
        g.clip_rectangle(0., 0., 4., 4.).unwrap();
        g.move_to(6., 7.).unwrap();
        g.gsave().unwrap();
        let clip = g.state.clip;
        let nodes = g.arena_nodes_used();
        let used = root.used();
        g.init_graphics();
        assert_eq!(g.node_count(), 0);
        assert!(matches!(g.current_point(), Err(EpsGraphicsError::NoCurrentPoint)));
        assert!(g.state.clip.is_none());
        assert_eq!(g.arena_nodes_used(), nodes);
        assert_eq!(root.used(), used);
        g.grestore().unwrap();
        assert_eq!(g.current_point().unwrap(), [6., 7.]);
        assert_eq!(g.state.clip, clip);
        assert!(clip.is_some());
        drop(g);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn failed_rectangle_restores_arena_frontier_for_later_operations() {
        let root = MemoryBudget::new(100_000);
        for max_nodes in 1..=5 {
            let mut g = EpsGraphics::new(
                EpsGraphicsLimits {
                    max_nodes,
                    max_paints: 1,
                    max_saved_states: 0,
                },
                &root,
                || false,
            )
            .unwrap();
            g.move_to(7., 9.).unwrap();
            let baseline = root.used();
            assert!(
                g.paint_rectangle(0., 0., 2., 2., EpsPaintKind::FillNonZero)
                    .is_err()
            );
            assert_eq!(g.arena_nodes_used(), 1, "node cap {max_nodes}");
            assert_eq!(g.current_point().unwrap(), [7., 9.]);
            assert_eq!(g.node_count(), 1);
            assert_eq!(root.used(), baseline);
            if max_nodes >= 2 {
                g.line_to(8., 10.).unwrap();
            }
            drop(g);
            assert_eq!(root.used(), 0);
        }
        let mut g = EpsGraphics::new(
            EpsGraphicsLimits {
                max_nodes: 8,
                max_paints: 0,
                max_saved_states: 0,
            },
            &root,
            || false,
        )
        .unwrap();
        g.move_to(7., 9.).unwrap();
        assert!(
            g.paint_rectangle(0., 0., 2., 2., EpsPaintKind::FillNonZero)
                .is_err()
        );
        assert_eq!(g.arena_nodes_used(), 1);
        g.line_to(8., 10.).unwrap();
        drop(g);
        let mut g = EpsGraphics::new(
            EpsGraphicsLimits {
                max_nodes: 8,
                max_paints: 1,
                max_saved_states: 0,
            },
            &root,
            || false,
        )
        .unwrap();
        g.move_to(0., 0.).unwrap();
        g.scale(f64::MAX / 4., 1.).unwrap();
        assert!(
            g.paint_rectangle(1., 0., 8., 1., EpsPaintKind::FillNonZero)
                .is_err()
        );
        assert_eq!(g.arena_nodes_used(), 1);
        g.init_matrix();
        g.line_to(2., 3.).unwrap();
        g.paint(EpsPaintKind::Stroke).unwrap();
        let scene = g.finish();
        let mut path = [EpsPathSegment::Move([0., 0.]); 2];
        assert_eq!(scene.copy_path(0, &mut path, || false).unwrap(), 2);
        assert_eq!(
            path[1],
            EpsPathSegment::Line {
                start: [0., 0.],
                end: [2., 3.]
            }
        );
        drop(scene);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn limits_restore_forks_and_failed_operations_preserve_the_active_path() {
        let root = MemoryBudget::new(100_000);
        let caps = EpsGraphicsLimits {
            max_nodes: 4,
            max_paints: 1,
            max_saved_states: 1,
        };
        let mut g = EpsGraphics::new(caps, &root, || false).unwrap();
        g.move_to(0., 0.).unwrap();
        g.line_to(3., 0.).unwrap();
        g.gsave().unwrap();
        g.line_to(8., 0.).unwrap();
        assert!(matches!(
            g.gsave(),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::SavedStates))
        ));
        g.grestore().unwrap();
        g.line_to(4., 0.).unwrap();
        assert_eq!(g.node_count(), 3);
        assert_eq!(g.arena_nodes_used(), 4);
        assert!(matches!(
            g.relative_move_to(1., 0.),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Nodes))
        ));
        assert_eq!(g.current_point().unwrap(), [4., 0.]);
        g.grestore().unwrap();
        assert_eq!(g.current_point().unwrap(), [4., 0.]);
        g.paint(EpsPaintKind::FillEvenOdd).unwrap();
        let scene = g.finish();
        let mut path = [EpsPathSegment::Move([0., 0.]); 3];
        scene.copy_path(0, &mut path, || false).unwrap();
        assert_eq!(
            path[2],
            EpsPathSegment::Line {
                start: [3., 0.],
                end: [4., 0.]
            }
        );
        drop(scene);
        assert_eq!(root.used(), 0);
        let mut g = EpsGraphics::new(caps, &root, || false).unwrap();
        g.move_to(0., 0.).unwrap();
        g.line_to(1., 0.).unwrap();
        g.close_path().unwrap();
        assert!(matches!(
            g.line_to(2., 0.),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Nodes))
        ));
        assert_eq!(g.arena_nodes_used(), 3);
        assert_eq!(g.current_point().unwrap(), [0., 0.]);
        let matrix = g.matrix();
        assert!(g.concat([f64::INFINITY, 0., 0., 1., 0., 0.]).is_err());
        assert_eq!(g.matrix(), matrix);
        let style = g.style();
        assert!(g.set_color(EpsDeviceColor::Gray(f64::NAN)).is_err());
        assert_eq!(g.style(), style);
        assert!(g.set_line_width(-1.).is_err());
        assert!(g.set_line_cap(3).is_err());
        assert!(g.set_line_join(3).is_err());
        assert!(g.set_miter_limit(0.5).is_err());
        g.scale(0., 1.).unwrap();
        assert!(matches!(g.current_point(), Err(EpsGraphicsError::InvalidMatrix)));
        drop(g);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn root_admission_query_cancellation_and_destination_size_never_corrupt_scene() {
        let caps = EpsGraphicsLimits {
            max_nodes: 4,
            max_paints: 1,
            max_saved_states: 1,
        };
        let root = MemoryBudget::new(100_000);
        let mut polls = 0;
        assert!(matches!(
            EpsGraphics::new(caps, &root, || {
                polls += 1;
                polls == 2
            }),
            Err(EpsGraphicsError::Cancelled)
        ));
        assert_eq!(root.used(), 0);
        assert!(matches!(
            EpsGraphics::new(caps, &root.child(1), || false),
            Err(EpsGraphicsError::Memory(_))
        ));
        assert_eq!(root.used(), 0);
        let mut g = EpsGraphics::new(caps, &root, || false).unwrap();
        g.close_path().unwrap();
        assert_eq!(g.arena_nodes_used(), 0);
        assert!(matches!(g.line_to(1., 2.), Err(EpsGraphicsError::NoCurrentPoint)));
        assert!(matches!(
            g.path_bbox(|| false),
            Err(EpsGraphicsError::NoCurrentPoint)
        ));
        g.move_to(1., 2.).unwrap();
        g.line_to(3., 4.).unwrap();
        let mut polls = 0;
        assert!(matches!(
            g.path_bbox(|| {
                polls += 1;
                polls == 3
            }),
            Err(EpsGraphicsError::Cancelled)
        ));
        assert_eq!(polls, 3);
        assert_eq!(g.current_point().unwrap(), [3., 4.]);
        g.gsave().unwrap();
        g.paint(EpsPaintKind::Stroke).unwrap();
        g.grestore().unwrap();
        assert!(matches!(
            g.paint(EpsPaintKind::Stroke),
            Err(EpsGraphicsError::Limit(EpsGraphicsLimit::Paints))
        ));
        assert_eq!(g.current_point().unwrap(), [3., 4.]);
        let scene = g.finish();
        let sentinel = EpsPathSegment::Move([99., 99.]);
        let mut short = [sentinel];
        assert!(matches!(
            scene.copy_path(0, &mut short, || false),
            Err(EpsGraphicsError::OutputSize)
        ));
        assert_eq!(short, [sentinel]);
        let mut output = [sentinel; 2];
        let mut polls = 0;
        assert!(matches!(
            scene.copy_path(0, &mut output, || {
                polls += 1;
                polls == 3
            }),
            Err(EpsGraphicsError::Cancelled)
        ));
        scene.copy_path(0, &mut output, || false).unwrap();
        assert_eq!(output[0], EpsPathSegment::Move([1., 2.]));
        assert_eq!(
            output[1],
            EpsPathSegment::Line {
                start: [1., 2.],
                end: [3., 4.]
            }
        );
        drop(scene);
        assert_eq!(root.used(), 0);
    }
}
