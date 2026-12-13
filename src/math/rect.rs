// 四角と角の丸い四角（§11 数学型）。切り取り（§10 切り取り）とカーソルの四角（§13 カーソルと押した所）に使う

// 軸に沿った四角。(x, y) は x・y が小さい方の角（2D の左上の原点なら左上）。大きさは 0 以上
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    // 重なった所。重ならなければ None
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let (left, top) = (self.x.max(other.x), self.y.max(other.y));
        let (right, bottom) = (self.right().min(other.right()), self.bottom().min(other.bottom()));

        (right > left && bottom > top).then(|| Rect::new(left, top, right - left, bottom - top))
    }
}

// 角の丸い四角。radii は角ごとの半径で、(x, y) の角から rect の辺を回る順（2D の左上の原点なら 左上・右上・右下・左下）
// 半径が辺の半分より大きい時は、辺の半分に詰める
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct RoundedRect {
    pub rect: Rect,
    pub radii: [f32; 4],
}

impl RoundedRect {
    pub const fn new(rect: Rect, radii: [f32; 4]) -> Self {
        Self { rect, radii }
    }

    // すべての角が同じ半径
    pub const fn uniform(rect: Rect, radius: f32) -> Self {
        Self { rect, radii: [radius; 4] }
    }
}
