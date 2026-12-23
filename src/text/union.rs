// 重なった輪郭を、nonzero で塗った形の外形に合わせる（§13 Sdf / Msdf の細部）。msdf feature
// 距離の場は一番近い辺までの距離なので、形の内側に残った辺があると、そこで距離が 0 になり切れ目が出る
//
// 1. 辺どうしの交わる所で辺を切る
// 2. 片側だけが形の内側になる辺（外形）を残す
// 3. 端がつながる順に並べ直す（Msdf の色分けは、辺のつながりから角を探す）
//
// 数の誤差で端がつながらなくても、残した辺は開いた輪郭としてそのまま返す。距離は辺の集まりだけで決まる。
// 内と外は、呼ぶ側が元の輪郭で決める

use fdsm::bezier::{Order, Point, Segment, Vect};
use fdsm::shape::{Contour, Shape};
use lyon_tessellation::geom::{CubicBezierSegment, Line, QuadraticBezierSegment, point, vector};

use crate::text::sdf::on_grid;

// 長さの単位は、どれも距離の場の画素
// これより近い点は同じ点とみなす
const SAME: f64 = 1e-4;
// 辺の両側が内側かを調べる点の、辺からの距離
const SIDE: f64 = 1e-3;

pub(super) fn outer_edges(shape: &Shape<Contour>) -> Shape<Contour> {
    let edges: Vec<Segment> = shape.contours.iter().flat_map(|contour| &contour.segments).copied().collect();
    let cuts = cuts(&edges);
    let winding = Winding::new(&edges);

    // 交わりがなく、どの辺も外形なら（重なりのないフォントのほとんど）そのまま使う
    if cuts.iter().all(Vec::is_empty) && edges.iter().all(|edge| winding.inner_side(edge).is_some()) {
        return shape.clone();
    }

    let mut vertices = Vertices::default();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut direction = None;

    for (edge, cuts) in edges.iter().zip(cuts) {
        let mut from = 0.0;

        for to in cuts.into_iter().chain([1.0]) {
            let segment = part(edge, from, to);
            from = to;

            // 両側とも内側・両側とも外側なら、外形ではない
            let Some(side) = winding.inner_side(&segment) else { continue };
            // どの辺も、進む向きの同じ側が内側になるようにそろえる
            let segment = if *direction.get_or_insert(side) == side { segment } else { reversed(&segment) };
            let (start, end) = (vertices.id(segment.start()), vertices.id(segment.end()));
            let middle = segment.get(0.5);

            if start == end && near(middle, segment.start()) {
                continue;
            }
            // 2 つの輪郭が同じ所を通る辺は 1 つにする
            if pieces.iter().any(|piece| piece.start == start && piece.end == end && near(piece.segment.get(0.5), middle)) {
                continue;
            }
            pieces.push(Piece { segment: between(&segment, vertices.0[start], vertices.0[end]), start, end });
        }
    }

    Shape { contours: join(&pieces, vertices.0.len()) }
}

struct Piece {
    segment: Segment,
    start: usize,
    end: usize,
}

// 端の点の番号。近い点は同じ番号にする
#[derive(Default)]
struct Vertices(Vec<Point>);

impl Vertices {
    fn id(&mut self, at: Point) -> usize {
        self.0.iter().position(|&vertex| near(vertex, at)).unwrap_or_else(|| {
            self.0.push(on_grid(at));
            self.0.len() - 1
        })
    }
}

// 端がつながる順に並べて輪郭にする
fn join(pieces: &[Piece], vertices: usize) -> Vec<Contour> {
    let mut leaving = vec![Vec::new(); vertices];
    // 元の順に取り出せるよう、後ろから入れる
    for (index, piece) in pieces.iter().enumerate().rev() {
        leaving[piece.start].push(index);
    }

    let mut used = vec![false; pieces.len()];
    let mut contours = Vec::new();

    for first in 0..pieces.len() {
        if used[first] {
            continue;
        }

        let mut contour = Contour::default();
        let mut next = Some(first);

        while let Some(index) = next {
            used[index] = true;
            let piece = &pieces[index];
            contour.segments.push(piece.segment);
            leaving[piece.start].retain(|&other| other != index);

            next = if piece.end == pieces[first].start { None } else { leaving[piece.end].last().copied() };
        }
        contours.push(contour);
    }

    contours
}

// 辺ごとの、切る所の t（小さい順。端は含まない）
fn cuts(edges: &[Segment]) -> Vec<Vec<f64>> {
    let boxes: Vec<Bounds> = edges.iter().map(Bounds::new).collect();
    let mut cuts = vec![Vec::new(); edges.len()];

    for i in 0..edges.len() {
        for j in i + 1..edges.len() {
            if !boxes[i].overlaps(&boxes[j]) {
                continue;
            }
            let (a, b) = (&edges[i], &edges[j]);

            match (a.order(), b.order()) {
                (Order::Linear, Order::Linear) => {
                    if let Some((t, u)) = cross_lines(a, b) {
                        cuts[i].push(t);
                        cuts[j].push(u);
                    }
                }
                (Order::Linear, _) => cross_line_curve(a, b, |t, u| {
                    cuts[i].push(t);
                    cuts[j].push(u);
                }),
                (_, Order::Linear) => cross_line_curve(b, a, |t, u| {
                    cuts[j].push(t);
                    cuts[i].push(u);
                }),
                _ => {
                    for (t, u) in cubic(a).cubic_intersections_t(&cubic(b)) {
                        cuts[i].push(t);
                        cuts[j].push(u);
                    }
                }
            }

            // 一直線に重なる線は交わる点を持たないので、相手の端で切る
            for (line, other, index) in [(a, b, i), (b, a, j)] {
                if line.order() == Order::Linear {
                    cuts[index].extend([other.start(), other.end()].into_iter().filter_map(|at| along(line, at)));
                }
            }
        }
    }

    for (edge, cuts) in edges.iter().zip(&mut cuts) {
        cuts.retain(|&t| t > 0.0 && t < 1.0 && !near(edge.get(t), edge.start()) && !near(edge.get(t), edge.end()));
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| near(edge.get(*a), edge.get(*b)));
    }

    cuts
}

fn cross_lines(a: &Segment, b: &Segment) -> Option<(f64, f64)> {
    let (along_a, along_b) = (a.end() - a.start(), b.end() - b.start());
    let cross = along_a.perp(&along_b);

    if cross == 0.0 {
        return None;
    }

    let between = b.start() - a.start();
    let (t, u) = (between.perp(&along_b) / cross, between.perp(&along_a) / cross);

    (on_edge(t, along_a.norm()) && on_edge(u, along_b.norm())).then_some((t, u))
}

fn cross_line_curve(line: &Segment, curve: &Segment, mut found: impl FnMut(f64, f64)) {
    let along = line.end() - line.start();
    let endless = Line { point: point(line.start().x, line.start().y), vector: vector(along.x, along.y) };
    let mut add = |u: f64| {
        let t = (curve.get(u) - line.start()).dot(&along) / along.norm_squared();
        if on_edge(t, along.norm()) {
            found(t, u);
        }
    };

    match curve.order() {
        Order::Quadratic => quadratic(curve).line_intersections_t(&endless).into_iter().for_each(&mut add),
        _ => cubic(curve).line_intersections_t(&endless).into_iter().for_each(&mut add),
    }
}

// 長さ length の線の上か（端は SAME まで外れてよい）
fn on_edge(t: f64, length: f64) -> bool {
    let slack = SAME / length;
    t >= -slack && t <= 1.0 + slack
}

// 点が線の上にあれば、その t
fn along(line: &Segment, at: Point) -> Option<f64> {
    let (along, offset) = (line.end() - line.start(), at - line.start());
    let length = along.norm();

    (along.perp(&offset).abs() <= SAME * length).then(|| offset.dot(&along) / (length * length))
}

// 点のまわりを輪郭が何回まわるか（nonzero）を数えるための、y が増えるか減るかの一方だけの辺
struct Winding(Vec<(Segment, Bounds)>);

impl Winding {
    fn new(edges: &[Segment]) -> Self {
        let mut monotonic = Vec::with_capacity(edges.len() * 2);
        let mut add = |segment: Segment| monotonic.push((segment, Bounds::new(&segment)));

        for edge in edges {
            match edge.order() {
                Order::Linear => add(*edge),
                Order::Quadratic => quadratic(edge).for_each_y_monotonic_range(&mut |range| add(part(edge, range.start, range.end))),
                Order::Cubic => cubic(edge).for_each_y_monotonic_range(&mut |range| add(part(edge, range.start, range.end))),
            }
        }

        Self(monotonic)
    }

    // 点から x の正の向きへ引いた線を、辺が横切る回数（向きつき）
    fn at(&self, at: Point) -> i32 {
        let mut count = 0;

        for (edge, bounds) in &self.0 {
            let (above, below) = (edge.start().y <= at.y, edge.end().y <= at.y);

            if above == below || bounds.max.x <= at.x {
                continue;
            }
            if bounds.min.x > at.x || crossing(edge, at.y) > at.x {
                count += if above { 1 } else { -1 };
            }
        }

        count
    }

    // 辺の片側だけが形の内側なら、進む向きの左が内側か。両側とも同じなら None
    fn inner_side(&self, edge: &Segment) -> Option<bool> {
        let middle = edge.get(0.5);
        let mut direction = edge.direction_at(0.5);

        if direction.norm_squared() == 0.0 {
            direction = edge.end() - edge.start();
        }
        let normal = Vect::new(-direction.y, direction.x) * (SIDE / direction.norm());
        let (left, right) = (self.at(middle + normal) != 0, self.at(middle - normal) != 0);

        (left != right).then_some(left)
    }
}

// y が一方だけに進む辺の、高さ y の所の x
fn crossing(edge: &Segment, y: f64) -> f64 {
    let (start, end) = (edge.start(), edge.end());

    if edge.order() == Order::Linear {
        return start.x + (end.x - start.x) * (y - start.y) / (end.y - start.y);
    }

    let (mut low, mut high) = (0.0, 1.0);
    // 2 で割り続けて t を求める（40 回で 1e-12）
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        if (edge.get(middle).y <= y) == (start.y <= y) {
            low = middle;
        } else {
            high = middle;
        }
    }

    edge.get(low).x
}

// 制御点を含む外接矩形
struct Bounds {
    min: Point,
    max: Point,
}

impl Bounds {
    fn new(edge: &Segment) -> Self {
        let mut bounds = Self { min: edge.start(), max: edge.start() };

        for index in 1..=last_point(edge) {
            let at = edge.control_point(index);
            bounds.min = Point::new(bounds.min.x.min(at.x), bounds.min.y.min(at.y));
            bounds.max = Point::new(bounds.max.x.max(at.x), bounds.max.y.max(at.y));
        }

        bounds
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.min.x <= other.max.x + SAME
            && other.min.x <= self.max.x + SAME
            && self.min.y <= other.max.y + SAME
            && other.min.y <= self.max.y + SAME
    }
}

fn near(a: Point, b: Point) -> bool {
    (a - b).norm_squared() <= SAME * SAME
}

fn last_point(edge: &Segment) -> usize {
    match edge.order() {
        Order::Linear => 1,
        Order::Quadratic => 2,
        Order::Cubic => 3,
    }
}

fn quadratic(edge: &Segment) -> QuadraticBezierSegment<f64> {
    let at = |index| point(edge.control_point(index).x, edge.control_point(index).y);
    QuadraticBezierSegment { from: at(0), ctrl: at(1), to: at(2) }
}

fn cubic(edge: &Segment) -> CubicBezierSegment<f64> {
    let at = |index| point(edge.control_point(index).x, edge.control_point(index).y);

    match edge.order() {
        Order::Cubic => CubicBezierSegment { from: at(0), ctrl1: at(1), ctrl2: at(2), to: at(3) },
        _ => quadratic(edge).to_cubic(),
    }
}

// 辺の from〜to の部分
fn part(edge: &Segment, from: f64, to: f64) -> Segment {
    if from == 0.0 && to == 1.0 {
        return *edge;
    }
    let at = |point: lyon_tessellation::geom::Point<f64>| Point::new(point.x, point.y);

    match edge.order() {
        Order::Linear => Segment::line(edge.get(from), edge.get(to)),
        Order::Quadratic => {
            let part = quadratic(edge).split_range(from..to);
            Segment::quad(at(part.from), at(part.ctrl), at(part.to))
        }
        Order::Cubic => {
            let part = cubic(edge).split_range(from..to);
            Segment::cubic(at(part.from), at(part.ctrl1), at(part.ctrl2), at(part.to))
        }
    }
}

// 端を start と end に合わせた辺。つながる辺どうしの端を、ぴったり同じ点にする
fn between(edge: &Segment, start: Point, end: Point) -> Segment {
    let at = |index| on_grid(edge.control_point(index));

    match edge.order() {
        Order::Linear => Segment::line(start, end),
        Order::Quadratic => Segment::quad(start, at(1), end),
        Order::Cubic => Segment::cubic(start, at(1), at(2), end),
    }
}

fn reversed(edge: &Segment) -> Segment {
    let at = |index| edge.control_point(index);

    match edge.order() {
        Order::Linear => Segment::line(at(1), at(0)),
        Order::Quadratic => Segment::quad(at(2), at(1), at(0)),
        Order::Cubic => Segment::cubic(at(3), at(2), at(1), at(0)),
    }
}
