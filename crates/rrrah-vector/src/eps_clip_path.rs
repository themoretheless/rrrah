//! Budgeted vector intersection by horizontal arrangement cells. Cell interiors
//! are disjoint; their nonzero union represents the intersection, not its box.
use crate::{EpsGraphicsError as Error, EpsGraphicsLimit, EpsPathSegment as Segment, EpsPoint};
use rrrah_core::{MemoryBudget, MutableBuffer, SharedBuffer};

#[derive(Clone, Copy, Debug)]
pub struct EpsClipPathLimits {
    pub max_edges: usize,
    pub max_events: usize,
    pub max_segments: usize,
    pub max_work: usize,
    pub flatten: crate::EpsFlattenLimits,
}
impl Default for EpsClipPathLimits {
    fn default() -> Self {
        Self {
            max_edges: 65536,
            max_events: 131072,
            max_segments: 65536,
            max_work: 4_000_000,
            flatten: crate::EpsFlattenLimits::default(),
        }
    }
}
fn limit() -> Error {
    Error::Limit(EpsGraphicsLimit::ClipWork)
}
#[derive(Clone, Copy)]
struct Edge {
    a: EpsPoint,
    b: EpsPoint,
    group: usize,
    winding: i64,
}
impl Edge {
    fn x(self, y: f64) -> Result<f64, Error> {
        let delta = self.b[1] - self.a[1];
        if !delta.is_finite() || delta <= 0. {
            return Err(Error::Range);
        }
        let t = (y - self.a[1]) / delta;
        let x = self.a[0] * (1. - t) + self.b[0] * t;
        if x.is_finite() { Ok(x) } else { Err(Error::Range) }
    }
}
#[derive(Clone, Copy)]
struct Event {
    y: f64,
    x: f64,
    first: usize,
    second: usize,
}
#[derive(Clone, Copy)]
struct Crossing {
    x: f64,
    edge: usize,
}
pub(crate) struct ClipBuilder {
    edges: MutableBuffer<Edge>,
    used: usize,
    even_odd: MutableBuffer<bool>,
    limits: EpsClipPathLimits,
    budget: MemoryBudget,
}
impl ClipBuilder {
    pub(crate) fn new(
        groups: usize,
        limits: EpsClipPathLimits,
        budget: &MemoryBudget,
    ) -> Result<Self, Error> {
        Ok(Self {
            edges: budget.try_buffer(
                limits.max_edges.min(16),
                Edge {
                    a: [0.; 2],
                    b: [0.; 2],
                    group: 0,
                    winding: 0,
                },
            )?,
            used: 0,
            even_odd: budget.try_buffer(groups, false)?,
            limits,
            budget: budget.clone(),
        })
    }
    pub(crate) fn add_path<T: FnMut() -> Result<(), Error>>(
        &mut self,
        path: &[Segment],
        group: usize,
        even_odd: bool,
        tick: &mut T,
    ) -> Result<(), Error> {
        self.even_odd[group] = even_odd;
        let mut origin = None;
        let mut current = None;
        let mut line = |a: EpsPoint, b: EpsPoint| -> Result<(), Error> {
            tick()?;
            if !a.into_iter().chain(b).all(f64::is_finite) {
                return Err(Error::Range);
            }
            if a[1] == b[1] {
                return Ok(());
            }
            if self.used == self.edges.len() {
                if self.used == self.limits.max_edges {
                    return Err(limit());
                }
                let capacity = self
                    .used
                    .max(1)
                    .checked_mul(2)
                    .ok_or_else(limit)?
                    .min(self.limits.max_edges);
                let mut grown = self.budget.try_buffer(
                    capacity,
                    Edge {
                        a: [0.; 2],
                        b: [0.; 2],
                        group: 0,
                        winding: 0,
                    },
                )?;
                for (out, edge) in grown.iter_mut().zip(self.edges.iter()) {
                    tick()?;
                    *out = *edge;
                }
                self.edges = grown;
            }
            let (a, b, winding) = if a[1] < b[1] { (a, b, 1) } else { (b, a, -1) };
            self.edges[self.used] = Edge { a, b, group, winding };
            self.used += 1;
            Ok(())
        };
        for &segment in path {
            match segment {
                Segment::Move(p) => {
                    line(p, p)?;
                    if let (Some(a), Some(b)) = (current, origin) {
                        line(a, b)?;
                    }
                    origin = Some(p);
                    current = Some(p);
                }
                Segment::Line { start, end } => {
                    if current != Some(start) {
                        return Err(Error::Range);
                    }
                    line(start, end)?;
                    current = Some(end);
                }
                Segment::Close { start, end } => {
                    if current != Some(start) || origin != Some(end) {
                        return Err(Error::Range);
                    }
                    line(start, end)?;
                    current = Some(end);
                }
                Segment::Curve { .. } => return Err(Error::Range),
            }
        }
        if let (Some(a), Some(b)) = (current, origin) {
            line(a, b)?;
        }
        Ok(())
    }
    // All endpoint and proper edge-crossing ordinates split the arrangement.
    // Coincident edges need no event: their winding changes are grouped together.
    fn events<T: FnMut() -> Result<(), Error>, E: FnMut(Event)>(
        &self,
        tick: &mut T,
        mut emit: E,
    ) -> Result<usize, Error> {
        let mut count = 0usize;
        let mut add = |event: Event| -> Result<(), Error> {
            if !event.y.is_finite() || !event.x.is_finite() {
                return Err(Error::Range);
            }
            count = count.checked_add(1).ok_or_else(limit)?;
            if count > self.limits.max_events {
                return Err(limit());
            }
            emit(event);
            Ok(())
        };
        for (i, a) in self.edges[..self.used].iter().copied().enumerate() {
            tick()?;
            add(Event {
                y: a.a[1],
                x: a.a[0],
                first: i,
                second: i,
            })?;
            add(Event {
                y: a.b[1],
                x: a.b[0],
                first: i,
                second: i,
            })?;
            for (j, b) in self.edges[..i].iter().copied().enumerate() {
                tick()?;
                let lo = a.a[1].max(b.a[1]);
                let hi = a.b[1].min(b.b[1]);
                if lo >= hi {
                    continue;
                }
                let d0 = a.x(lo)? - b.x(lo)?;
                let d1 = a.x(hi)? - b.x(hi)?;
                if !d0.is_finite() || !d1.is_finite() {
                    return Err(Error::Range);
                }
                if (d0 < 0. && d1 > 0.) || (d0 > 0. && d1 < 0.) {
                    let denominator = d0 - d1;
                    if !denominator.is_finite() {
                        return Err(Error::Range);
                    }
                    let t = d0 / denominator;
                    let y = lo * (1. - t) + hi * t;
                    if y <= lo || y >= hi {
                        return Err(Error::Range);
                    }
                    add(Event {
                        y,
                        x: a.x(y)? * 0.5 + b.x(y)? * 0.5,
                        first: i,
                        second: j,
                    })?;
                }
            }
        }
        Ok(count)
    }
    fn sweep<T: FnMut() -> Result<(), Error>, E: FnMut([EpsPoint; 4]) -> Result<(), Error>>(
        &self,
        ys: &[Event],
        crossings: &mut [Crossing],
        windings: &mut [i64],
        tick: &mut T,
        mut emit: E,
    ) -> Result<usize, Error> {
        let mut count = 0usize;
        for band in ys.windows(2) {
            tick()?;
            let [lo, hi] = [band[0].y, band[1].y];
            if lo == hi {
                continue;
            }
            let mid = lo * 0.5 + hi * 0.5;
            if mid <= lo || mid >= hi {
                return Err(Error::Range);
            }
            let mut n = 0;
            for (index, edge) in self.edges[..self.used].iter().copied().enumerate() {
                tick()?;
                if edge.a[1] < mid && mid < edge.b[1] {
                    crossings[n] = Crossing {
                        x: edge.x(mid)?,
                        edge: index,
                    };
                    n += 1;
                }
            }
            sort(&mut crossings[..n], |a, b| a.x.total_cmp(&b.x), tick)?;
            for w in windings.iter_mut() {
                tick()?;
                *w = 0;
            }
            let mut missing = windings.len();
            let mut i = 0;
            let mut left = None;
            while i < n {
                tick()?;
                let x = crossings[i].x;
                let boundary = crossings[i].edge;
                let was_inside = missing == 0;
                while i < n && crossings[i].x == x {
                    tick()?;
                    let edge = self.edges[crossings[i].edge];
                    let w = &mut windings[edge.group];
                    let before = if self.even_odd[edge.group] {
                        *w % 2 != 0
                    } else {
                        *w != 0
                    };
                    *w = w.checked_add(edge.winding).ok_or(Error::Range)?;
                    let after = if self.even_odd[edge.group] {
                        *w % 2 != 0
                    } else {
                        *w != 0
                    };
                    if before && !after {
                        missing += 1;
                    }
                    if !before && after {
                        missing -= 1;
                    }
                    i += 1;
                }
                let inside = missing == 0;
                if !was_inside && inside {
                    left = Some(boundary);
                }
                if was_inside && !inside {
                    let left = left.take().ok_or(Error::Range)?;
                    // A crossing has one shared vertex, avoiding independent
                    // interpolation roundoff that reverses two boundary ends.
                    let mut endpoint = |edge: usize, y: f64| -> Result<f64, Error> {
                        for event in ys {
                            tick()?;
                            if event.y == y && (event.first == edge || event.second == edge) {
                                return Ok(event.x);
                            }
                        }
                        self.edges[edge].x(y)
                    };
                    let points = [
                        [endpoint(left, lo)?, lo],
                        [endpoint(boundary, lo)?, lo],
                        [endpoint(boundary, hi)?, hi],
                        [endpoint(left, hi)?, hi],
                    ];
                    // Crossings at band endpoints may coincide but cannot reverse.
                    if points[0][0] > points[1][0] || points[3][0] > points[2][0] {
                        return Err(Error::Range);
                    }
                    count = count.checked_add(5).ok_or_else(limit)?;
                    if count > self.limits.max_segments {
                        return Err(limit());
                    }
                    emit(points)?;
                }
            }
            if missing != windings.len() || left.is_some() {
                return Err(Error::Range);
            }
        }
        Ok(count)
    }
    pub(crate) fn finish<T: FnMut() -> Result<(), Error>>(
        &self,
        budget: &MemoryBudget,
        tick: &mut T,
    ) -> Result<SharedBuffer<Segment>, Error> {
        let count = self.events(tick, |_| {})?;
        let mut ys = budget.try_buffer(
            count,
            Event {
                y: 0.,
                x: 0.,
                first: 0,
                second: 0,
            },
        )?;
        let mut at = 0;
        self.events(tick, |y| {
            ys[at] = y;
            at += 1;
        })?;
        sort(&mut ys, |a, b| a.y.total_cmp(&b.y), tick)?;
        let mut crossings = budget.try_buffer(self.used, Crossing { x: 0., edge: 0 })?;
        let mut windings = budget.try_buffer(self.even_odd.len(), 0i64)?;
        let count = self.sweep(&ys, &mut crossings, &mut windings, tick, |_| Ok(()))?;
        let mut out = budget.try_buffer(count, Segment::Move([0.; 2]))?;
        at = 0;
        self.sweep(&ys, &mut crossings, &mut windings, tick, |p| {
            out[at] = Segment::Move(p[0]);
            for i in 0..3 {
                out[at + 1 + i] = Segment::Line {
                    start: p[i],
                    end: p[i + 1],
                };
            }
            out[at + 4] = Segment::Close {
                start: p[3],
                end: p[0],
            };
            at += 5;
            Ok(())
        })?;
        tick()?;
        Ok(out.freeze())
    }
}
// In-place heapsort charges every comparison/swap to the caller and can stop
// during sorting. No allocator or uninterruptible library sorting pass is used.
fn sort<T, F, C>(values: &mut [T], mut compare: C, tick: &mut F) -> Result<(), Error>
where
    F: FnMut() -> Result<(), Error>,
    C: FnMut(&T, &T) -> std::cmp::Ordering,
{
    fn sift<T, F, C>(
        values: &mut [T],
        mut root: usize,
        end: usize,
        compare: &mut C,
        tick: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut() -> Result<(), Error>,
        C: FnMut(&T, &T) -> std::cmp::Ordering,
    {
        while root < end / 2 {
            tick()?;
            let mut child = root * 2 + 1;
            if child + 1 < end {
                tick()?;
                if compare(&values[child], &values[child + 1]).is_lt() {
                    child += 1;
                }
            }
            tick()?;
            if !compare(&values[root], &values[child]).is_lt() {
                break;
            }
            values.swap(root, child);
            root = child;
        }
        Ok(())
    }
    let n = values.len();
    for root in (0..n / 2).rev() {
        sift(values, root, n, &mut compare, tick)?;
    }
    for end in (1..n).rev() {
        tick()?;
        values.swap(0, end);
        sift(values, 0, end, &mut compare, tick)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn polygon(p: &[[f64; 2]]) -> Vec<Segment> {
        let mut out = vec![Segment::Move(p[0])];
        for pair in p.windows(2) {
            out.push(Segment::Line {
                start: pair[0],
                end: pair[1],
            });
        }
        out.push(Segment::Close {
            start: *p.last().unwrap(),
            end: p[0],
        });
        out
    }
    #[test]
    fn arrangement_membership_matches_independent_ray_cast_at_dense_samples() {
        let outer = polygon(&[[0., 0.], [16., 0.], [16., 16.], [0., 16.]]);
        let shapes = [
            polygon(&[[1., 1.], [15., 14.], [2., 13.], [14., 2.]]),
            polygon(&[[0., 3.], [9., 0.], [16., 11.], [7., 16.]]),
            polygon(&[[2., 2.], [14., 2.], [14., 14.], [8., 7.], [2., 14.]]),
        ];
        let ray = |p: [f64; 2], path: &[Segment], even: bool| {
            let mut winding = 0i64;
            for &s in path {
                let (a, b) = match s {
                    Segment::Line { start, end } | Segment::Close { start, end } => (start, end),
                    _ => continue,
                };
                if (a[1] <= p[1] && p[1] < b[1]) || (b[1] <= p[1] && p[1] < a[1]) {
                    // Deliberately use the cross-product predicate, not the
                    // arrangement's x interpolation or rasterizer scanline.
                    let cross = (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]);
                    if b[1] > a[1] && cross > 0. {
                        winding += 1;
                    }
                    if b[1] < a[1] && cross < 0. {
                        winding -= 1;
                    }
                }
            }
            if even { winding % 2 != 0 } else { winding != 0 }
        };
        for even in [false, true] {
            let root = MemoryBudget::new(1_000_000);
            {
                let mut builder = ClipBuilder::new(
                    4,
                    EpsClipPathLimits {
                        max_edges: 64,
                        ..Default::default()
                    },
                    &root,
                )
                .unwrap();
                let mut tick = || Ok(());
                builder.add_path(&outer, 0, false, &mut tick).unwrap();
                for (i, p) in shapes.iter().enumerate() {
                    builder.add_path(p, i + 1, even, &mut tick).unwrap();
                }
                let out = builder.finish(&root, &mut tick).unwrap();
                for y in 0..163 {
                    for x in 0..157 {
                        let p = [(x as f64 + 0.381) * 16. / 157., (y as f64 + 0.297) * 16. / 163.];
                        let expected = shapes.iter().all(|s| ray(p, s, even));
                        assert_eq!(ray(p, &out, false), expected, "{p:?}, even={even}");
                    }
                }
            }
            assert_eq!(root.used(), 0);
        }
    }
}
