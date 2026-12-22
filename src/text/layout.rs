// 整形・折り返し・揃え（§13 整形と書き込みの分け方・整形・折り返し・位置と揃え・整形の結果）
// 文字列か書式が変わった時だけ呼ぶ。毎フレームの書き込み（write_text）は、ここで作った TextLayout を写すだけ

use std::cell::Cell;
use std::ops::Range;

use harfrust::{Buffer, BufferFlags, Direction, ShapeOptions, ShaperFont};
use unicode_linebreak::{BreakOpportunity, linebreaks};

use crate::color::Color;
use crate::math::{Rect, Vector2f};
use crate::resource::{FontId, ResourceManager};
use crate::text::font::{Face, FontFamily, FontFeature, FontMetrics, is_default_ignorable};
use crate::text::format::{Formatted, LineDecoration, ResetTarget, Shadow, TextFormat, Token};

// 整形の設定。書き込みの設定（色・位置など）は TextWrite に置く
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    // 先頭から字を探す（§13 フォントの組とフォールバック）。空なら layout_text で panic
    pub families: Vec<FontFamily>,
    // 1 em の大きさ。頂点と同じ単位（2D ならピクセル）
    pub size: f32,
    pub line_height: LineHeight,
    // 字間に足す量。TextFormat::SpaceX で置き換えられる
    pub letter_spacing: f32,
    // None なら改行文字と TextFormat::NewLine でだけ改行する
    pub max_width: Option<f32>,
    pub align: TextAlign,
    // TextFormat::Bold で太らせる量（em に対する割合）。太字の書体がない場合に使う
    pub bold_weight: f32,
    // TextFormat::Outline の太さ（em に対する割合）
    pub outline_width: f32,
    // 横書きか縦書きか（§13 縦書き）。縦書きでは max_width は 1 行（列）の長さ、align は上・中・下、
    // line_height は列の送り、letter_spacing は字の縦の間になる
    pub orientation: Orientation,
    // 整形に渡す OpenType の機能（§13 OpenType の機能）。全部の字に効く。同じ機能は後の方が勝つ
    pub features: Vec<FontFeature>,
}

// 書く向き（§13 縦書き）
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Orientation {
    // 左から右へ字を並べ、行を上から下へ送る
    #[default]
    Horizontal,
    // 上から下へ字を並べ、行（列）を右から左へ送る（日本語の普通の縦書き）
    Vertical,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LineHeight {
    // 先頭の FontFamily の regular の推奨の行送り × 倍率 × その行で一番大きい FontSize
    Font(f32),
    // FontSize によらず、この値
    Fixed(f32),
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

// 書き込みで使う書式（§13 書式の作り方の表のうち、書き込み・キャッシュの層のもの）
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GlyphStyle {
    // None なら TextWrite::color
    pub color: Option<Color>,
    // 透ける割合。不透明度に 1 − ghost を掛ける
    pub ghost: f32,
    // 太字の書体がなく、合成で太らせる
    pub synthetic_bold: bool,
    // 斜体の書体がなく、傾ける量。0 なら傾けない
    pub synthetic_italic: f32,
    pub obfuscated: bool,
    pub hide_box: bool,
    pub shadow: Option<Shadow>,
    pub outline: Option<Color>,
}

// 置いたグリフ。座標は y が下向きで、横書きは 1 行目の上端の左端、縦書きは並べた物全体の左上が原点（§13 整形の結果）
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PlacedGlyph {
    // 実際に使った書体（フォールバック・太字・斜体の書体を選んだ後）
    pub font: FontId,
    // フォントの中のグリフの番号。0 は .notdef
    pub glyph_id: u32,
    // グリフの原点（ベースライン上）。揃えを反映した位置
    pub position: Vector2f,
    // 1 em の大きさ（FontSize を反映）
    pub size: f32,
    // 送り幅（SpaceX を含まない）
    pub advance: f32,
    // 書式を除いた文字列（Formatted::plain_text）の中のバイト位置
    pub cluster: usize,
    pub row: usize,
    pub style: GlyphStyle,
    // 縦書きで、原点のまわりに右へ 90 度寝かせて書く（英字・数字など。§13 縦書き）
    pub rotated: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum LineKind {
    Underline,
    Strikethrough,
    Overline,
}

// 下線・打消し線・上線。同じ線が続く字をまとめて 1 本にしたもの
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PlacedLine {
    pub kind: LineKind,
    // 線の中心の左端。縦書きでは線の中心の上端で、length は下へ向かう長さ
    pub start: Vector2f,
    pub length: f32,
    // LineDecoration::line_width × FontSize
    pub thickness: f32,
    pub decoration: LineDecoration,
    pub color: Option<Color>,
    pub ghost: f32,
    pub row: usize,
}

// 1 行分の位置と大きさ。空の行も 1 行
// 縦書きでは 1 列分で、軸を入れ替えて読む：top・baseline・bottom は列の左端・中心の線・右端の x、
// height は列の送り、x は揃えを反映した列の上端の y、width は列の長さ（§13 縦書き）
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TextRow {
    pub top: f32,
    pub baseline: f32,
    // ベースライン − descender × その行で一番大きい FontSize
    pub bottom: f32,
    // 行送り（LineHeight の値。SpaceY を含まない）
    pub height: f32,
    // 揃えを反映した行の左端
    pub x: f32,
    // 行の幅（行末の空白を除く）
    pub width: f32,
}

// 整形の結果（§13 整形の結果：TextLayout）。FontId を持つだけで、フォントのデータを借りない
#[derive(Clone, Debug, PartialEq)]
pub struct TextLayout {
    glyphs: Vec<PlacedGlyph>,
    lines: Vec<PlacedLine>,
    rows: Vec<TextRow>,
    size: Vector2f,
    bold_weight: f32,
    outline_width: f32,
    orientation: Orientation,
    // 行ごとのカーソルを置ける場所（caret_rect・hit_test）
    carets: Vec<RowCarets>,
}

// 1 行のカーソルを置ける場所。stops はクラスターの始まりと行の終わりの (バイト位置, 字を並べる向きの位置)。
// 横書きは x で左から右、縦書きは y で上から下の順
#[derive(Clone, Debug, PartialEq)]
struct RowCarets {
    start: usize,
    end: usize,
    stops: Vec<(usize, f32)>,
}

impl TextLayout {
    // byte_index の字の前に置くカーソルの四角（§13 カーソルと押した所）。座標は glyphs と同じ（y が下向き）
    // 横書きは幅 0、高さは行の上端から下端（TextRow::top〜bottom）。縦書きは横の棒で、高さ 0、幅は列の左端から右端
    // byte_index は書式を除いた文字列（Formatted::plain_text）のバイト位置
    // クラスターの途中（合字・絵文字・縦中横の途中など）はそのクラスターの前に、文字列の長さを超える値は文字列の終わりに置く
    // 折り返した所は次の行の頭に置く
    pub fn caret_rect(&self, byte_index: usize) -> Rect {
        let (row, position) = self.caret_position(byte_index);
        let row = &self.rows[row];

        match self.orientation {
            Orientation::Horizontal => Rect::new(position, row.top, 0.0, row.bottom - row.top),
            Orientation::Vertical => Rect::new(row.top, position, row.bottom - row.top, 0.0),
        }
    }

    // point に一番近い字の間のバイト位置（§13 カーソルと押した所）。座標は glyphs と同じ
    // 横書きは y で行を選び（行の上端から次の行の上端まで。1 行目より上は 1 行目、最後の行より下は最後の行）、その行の字の間で x が一番近い所を返す
    // 縦書きは x で列を選び（列の右端から次の列の右端まで。1 列目より右は 1 列目、最後の列より左は最後の列）、その列の字の間で y が一番近い所を返す
    pub fn hit_test(&self, point: Vector2f) -> usize {
        let last = self.rows.len() - 1;
        let (row, along) = match self.orientation {
            Orientation::Horizontal => (self.rows.iter().skip(1).position(|row| point.y < row.top).unwrap_or(last), point.x),
            Orientation::Vertical => (self.rows.iter().skip(1).position(|row| point.x > row.bottom).unwrap_or(last), point.y),
        };
        let stops = &self.carets[row].stops;

        stops
            .iter()
            .min_by(|a, b| (a.1 - along).abs().total_cmp(&(b.1 - along).abs()))
            .map_or(self.carets[row].start, |&(byte, _)| byte)
    }

    // 縦書きで、クラスターの字の所（列の中の上端と下端の y）。HideBox の箱に使う
    pub(crate) fn cluster_span(&self, row: usize, cluster: usize) -> (f32, f32) {
        let stops = &self.carets[row].stops;
        let index = stops.iter().position(|&(byte, _)| byte == cluster).unwrap_or(0);
        let start = stops[index].1;

        (start, stops.get(index + 1).map_or(start, |&(_, end)| end))
    }

    // byte_index を置く行と、字を並べる向きの位置（横書きは x、縦書きは y）
    fn caret_position(&self, byte_index: usize) -> (usize, f32) {
        let carets = &self.carets;
        // 行の中（折り返した所は次の行）、行の終わり（段落の終わり・空の行）、改行の文字の中（前の行の終わり）の順に探す
        let row = carets
            .iter()
            .position(|row| row.start <= byte_index && byte_index < row.end)
            .or_else(|| carets.iter().position(|row| row.end == byte_index))
            .or_else(|| carets.iter().rposition(|row| row.end < byte_index))
            .unwrap_or(0);
        let x = carets[row]
            .stops
            .iter()
            .take_while(|&&(byte, _)| byte <= byte_index)
            .last()
            .map_or(self.rows[row].x, |&(_, x)| x);

        (row, x)
    }

    // (幅, 高さ)。横書きは幅が一番長い行の幅、高さが最後の行の下端まで（§13 位置と揃え）
    // 縦書きは幅が 1 列目の右端から最後の列の左端まで、高さが一番長い列の長さ（§13 縦書き）
    pub fn size(&self) -> Vector2f {
        self.size
    }

    pub fn orientation(&self) -> Orientation {
        self.orientation
    }

    // 書く順（行の順、行の中は字の順）
    pub fn glyphs(&self) -> &[PlacedGlyph] {
        &self.glyphs
    }

    pub fn lines(&self) -> &[PlacedLine] {
        &self.lines
    }

    pub fn rows(&self) -> &[TextRow] {
        &self.rows
    }

    pub fn bold_weight(&self) -> f32 {
        self.bold_weight
    }

    pub fn outline_width(&self) -> f32 {
        self.outline_width
    }
}

// ---- 書式の積み上げ ----

// 積み上がった書式。どれも「指定されていない」が既定（gueiz の FormatState と同じ）
#[derive(Copy, Clone, Debug, Default, PartialEq)]
struct FormatState {
    color: Option<Color>,
    size: Option<f32>,
    ghost: f32,
    italic: f32,
    bold: bool,
    obfuscated: bool,
    hidden: bool,
    shadow: Option<Shadow>,
    outline: Option<Color>,
    underline: Option<LineDecoration>,
    strikethrough: Option<LineDecoration>,
    overline: Option<LineDecoration>,
    space_x: Option<f32>,
    space_y: Option<f32>,
    tate_chu_yoko: bool,
}

impl FormatState {
    // 状態だけで決まる書式を積む。行やスタックに関わるもの（NewLine・SkipPush・SkipPop）はそのまま返す
    fn apply(&mut self, format: TextFormat) -> Option<TextFormat> {
        match format {
            TextFormat::Color(color) => self.color = Some(color),
            TextFormat::DefaultColor => self.color = None,
            TextFormat::Obfuscated => self.obfuscated = true,
            TextFormat::Bold => self.bold = true,
            TextFormat::FontSize(size) => self.size = Some(size),
            TextFormat::Strikethrough(line) => self.strikethrough = Some(line),
            TextFormat::Underline(line) => self.underline = Some(line),
            TextFormat::Overline(line) => self.overline = Some(line),
            TextFormat::Italic(value) => self.italic = value,
            TextFormat::Ghost(value) => self.ghost = value.clamp(0.0, 1.0),
            TextFormat::HideBox => self.hidden = true,
            TextFormat::Shadow(shadow) => self.shadow = Some(shadow),
            TextFormat::Outline(color) => self.outline = Some(color),
            TextFormat::SpaceX(value) => self.space_x = Some(value),
            TextFormat::SpaceY(value) => self.space_y = Some(value),
            TextFormat::TateChuYoko => self.tate_chu_yoko = true,
            TextFormat::Reset(target) => self.reset(target),

            other => return Some(other),
        }

        None
    }

    fn reset(&mut self, target: ResetTarget) {
        match target {
            ResetTarget::All => *self = Self::default(),
            ResetTarget::Color => self.color = None,
            ResetTarget::Obfuscated => self.obfuscated = false,
            ResetTarget::Bold => self.bold = false,
            ResetTarget::FontSize => self.size = None,
            ResetTarget::Strikethrough => self.strikethrough = None,
            ResetTarget::Underline => self.underline = None,
            ResetTarget::Overline => self.overline = None,
            ResetTarget::Italic => self.italic = 0.0,
            ResetTarget::Ghost => self.ghost = 0.0,
            ResetTarget::HideBox => self.hidden = false,
            ResetTarget::Shadow => self.shadow = None,
            ResetTarget::Outline => self.outline = None,
            ResetTarget::SpaceX => self.space_x = None,
            ResetTarget::SpaceY => self.space_y = None,
            ResetTarget::TateChuYoko => self.tate_chu_yoko = false,
        }
    }

    fn italic(&self) -> bool {
        self.italic != 0.0
    }
}

// 積み上げた書式と、SkipPush で退避した分
#[derive(Clone, Debug, Default)]
struct FormatStack {
    state: FormatState,
    skipped: Vec<FormatState>,
}

impl FormatStack {
    // 書式を 1 つ積む。改行なら true
    fn apply(&mut self, format: TextFormat) -> bool {
        let Some(rest) = self.state.apply(format) else {
            return false;
        };

        match rest {
            TextFormat::NewLine => return true,
            TextFormat::SkipPush => {
                self.skipped.push(self.state);
                self.state = FormatState::default();
            }
            // 退避がなければ何もしない
            TextFormat::SkipPop => {
                if let Some(previous) = self.skipped.pop() {
                    self.state = previous;
                }
            }
            unexpected => unreachable!("{unexpected:?} は FormatState が引き受けるはず"),
        }

        false
    }
}

// 書式を除いた文字列と、バイト位置ごとの書式。NewLine は '\n' にする
struct FlatText {
    text: String,
    // (始まりのバイト位置, 書式)。次の要素の始まりまで続く
    spans: Vec<(usize, FormatState)>,
    // 最後の書式。文字列の末尾の空の行に使う
    end_state: FormatState,
}

impl FlatText {
    fn new(formatted: &Formatted) -> Self {
        let mut stack = FormatStack::default();
        let mut flat = Self { text: String::new(), spans: Vec::new(), end_state: FormatState::default() };

        for token in formatted.tokens() {
            match *token {
                Token::Text(text) => flat.push(text, stack.state),
                Token::Format(format) => {
                    if stack.apply(format) {
                        flat.push("\n", stack.state);
                    }
                }
            }
        }

        flat.end_state = stack.state;

        flat
    }

    fn push(&mut self, text: &str, state: FormatState) {
        if self.spans.last().is_none_or(|&(_, last)| last != state) {
            self.spans.push((self.text.len(), state));
        }

        self.text.push_str(text);
    }

    fn state_at(&self, position: usize) -> &FormatState {
        if position >= self.text.len() {
            return &self.end_state;
        }

        let index = self.spans.partition_point(|&(start, _)| start <= position) - 1;

        &self.spans[index].1
    }
}

// ---- 整形 ----

// 整形したグリフ
// 横書き：x_offset・y_offset は送りの位置からのずれ（y は上向き、フォントの座標の向き）。送りはグリフごとに advance ずつ進む
// 縦書き：x_offset は列の中心の線からの x、y_offset はクラスターの上端からの y（下向き）。クラスターの中の送りを済ませた値
#[derive(Copy, Clone, Debug)]
struct ShapedGlyph {
    // TextStyle::families の番号
    family: usize,
    face: Face,
    glyph_id: u32,
    x_offset: f32,
    y_offset: f32,
    advance: f32,
    // 縦書きで、右へ 90 度寝かせる
    rotated: bool,
    // 字の大きさに掛ける値。縦中横で 1 字の所に収める時だけ 1 より小さい
    scale: f32,
}

// クラスター（HarfRust の cluster）。折り返しの最小の単位。縦中横は並び全体で 1 つ
#[derive(Clone, Debug)]
struct Cluster {
    range: Range<usize>,
    glyphs: Vec<ShapedGlyph>,
    // 字を並べる向きの送り（横書きはグリフの送り幅の和。縦中横は 1 em）
    advance: f32,
    // 後ろに足す字間（SpaceX / letter_spacing）
    spacing: f32,
    size: f32,
    whitespace: bool,
}

impl Cluster {
    fn width(&self) -> f32 {
        self.advance + self.spacing
    }
}

// HarfRust に渡す並びの種類（§13 縦書き）
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RunKind {
    Horizontal,
    // 縦書きで立てる字。上から下へ整形し、vert を使う
    Upright,
    // 縦書きで寝かせる字。横に整形し、右へ 90 度寝かせる
    Rotated,
    // 縦中横。横に整形し、1 em の所に横に並べる
    Combined,
}

// 縦中横で 1 字の所に入れる字の数の上限。超えたらふつうの縦書きで並べ、警告する
pub(crate) const MAX_TATE_CHU_YOKO: usize = 4;

struct Layouter<'a> {
    resources: &'a ResourceManager,
    style: &'a TextStyle,
    flat: FlatText,
    // 行送り・線の位置に使う（先頭の FontFamily の regular、§13 フォントの組とフォールバック）
    metrics: FontMetrics,
    // 4 字を超える縦中横があった。layout_text 1 回につき 1 度だけ警告する
    long_tate_chu_yoko: Cell<bool>,
}

impl ResourceManager {
    // 文字列を整形し、グリフの位置と書式を求める（§13 整形と書き込みの分け方）
    // TextStyle の値が不正なら panic（§13 CPU 側の設定）
    pub fn layout_text(&self, style: &TextStyle, formatted: &Formatted) -> TextLayout {
        validate_style(self, style);

        let layouter = Layouter {
            resources: self,
            style,
            flat: FlatText::new(formatted),
            metrics: self.font(style.families[0].regular).metrics,
            long_tate_chu_yoko: Cell::new(false),
        };

        layouter.layout()
    }
}

fn validate_style(resources: &ResourceManager, style: &TextStyle) {
    assert!(!style.families.is_empty(), "TextStyle::families が空です");
    assert!(style.size.is_finite() && style.size > 0.0, "TextStyle::size は 0 より大きい有限の値にしてください（{}）", style.size);

    if let Some(width) = style.max_width {
        assert!(width.is_finite() && width > 0.0, "TextStyle::max_width は 0 より大きい有限の値にしてください（{width}）");
    }

    let (LineHeight::Font(value) | LineHeight::Fixed(value)) = style.line_height;
    assert!(value.is_finite() && value > 0.0, "TextStyle::line_height は 0 より大きい有限の値にしてください（{value}）");

    for (name, value) in [
        ("letter_spacing", style.letter_spacing),
        ("bold_weight", style.bold_weight),
        ("outline_width", style.outline_width),
    ] {
        assert!(value.is_finite(), "TextStyle::{name} は有限の値にしてください（{value}）");
    }

    // 登録解除済み・別の ResourceManager の FontId なら panic
    for font in style.families.iter().flat_map(FontFamily::fonts) {
        resources.font(font);
    }
}

// UAX #14 で必ず改行する文字（§13 整形・折り返し）
fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

// 線 1 本分の見た目。ここが変わったら線を切る
#[derive(Copy, Clone, PartialEq)]
struct LineRun {
    decoration: LineDecoration,
    color: Option<Color>,
    ghost: f32,
    size: f32,
}

const LINE_KINDS: [LineKind; 3] = [LineKind::Underline, LineKind::Strikethrough, LineKind::Overline];

// 並べる前の行
struct PendingRow {
    // 行のバイト範囲。空の行は段落の始まりの位置で、長さ 0
    start: usize,
    end: usize,
    clusters: Vec<Cluster>,
    // 行末の空白を除いたクラスターの数
    visible: usize,
    width: f32,
    size: f32,
    space_y: f32,
}

impl Layouter<'_> {
    fn layout(self) -> TextLayout {
        let mut rows = Vec::new();

        for paragraph in self.paragraphs() {
            let clusters = self.shape_paragraph(paragraph.clone());
            self.break_lines(paragraph, clusters, &mut rows);
        }

        if self.long_tate_chu_yoko.get() {
            log::warn!("縦中横は {MAX_TATE_CHU_YOKO} 字までです。超えた所はふつうの縦書きで並べました（§13 縦書き）");
        }

        self.place(rows)
    }

    // 改行で分けた段落。改行の文字は含めない。末尾が改行なら、その後ろに空の段落を足す
    fn paragraphs(&self) -> Vec<Range<usize>> {
        let text = &self.flat.text;
        let mut paragraphs = Vec::new();
        let mut start = 0;

        for (position, opportunity) in linebreaks(text) {
            if opportunity != BreakOpportunity::Mandatory {
                continue;
            }

            let end = text[start..position].trim_end_matches(is_line_terminator).len() + start;
            paragraphs.push(start..end);
            start = position;
        }

        if text.is_empty() || text.ends_with(is_line_terminator) {
            paragraphs.push(text.len()..text.len());
        }

        paragraphs
    }

    // 書体の大きさと選ぶ書体が変わる位置で区間に分け、区間ごとに整形する（§13 整形・折り返しの 1・2）
    fn shape_paragraph(&self, paragraph: Range<usize>) -> Vec<Cluster> {
        let mut clusters = Vec::new();

        for segment in self.segments(paragraph.clone()) {
            self.shape_segment(&paragraph, segment, &mut clusters);
        }

        clusters
    }

    // 段落を区間に分ける。フォールバックで分ける前の区間
    fn segments(&self, paragraph: Range<usize>) -> Vec<Range<usize>> {
        let mut segments = Vec::new();
        let mut segment_start = paragraph.start;
        let mut segment_key = None;

        for (offset, _) in self.flat.text[paragraph.clone()].char_indices() {
            let position = paragraph.start + offset;
            let key = self.segment_key(self.flat.state_at(position));

            if segment_key.as_ref().is_some_and(|current| *current != key) {
                segments.push(segment_start..position);
                segment_start = position;
            }

            segment_key = Some(key);
        }

        if segment_start < paragraph.end {
            segments.push(segment_start..paragraph.end);
        }

        segments
    }

    // 区間を分ける値：字の大きさと、FontFamily ごとに選ぶ書体。合成するだけなら書体は変わらない
    fn segment_key(&self, state: &FormatState) -> (u32, Vec<FontId>) {
        let size = state.size.unwrap_or(self.style.size);
        let fonts = self.style.families.iter().map(|family| family.select(state.bold, state.italic()).font).collect();

        (size.to_bits(), fonts)
    }

    // 区間を整形してクラスターにする。縦書きでは、立てる字・寝かせる字・縦中横の並びに分けてから整形する（§13 縦書き）
    fn shape_segment(&self, paragraph: &Range<usize>, segment: Range<usize>, clusters: &mut Vec<Cluster>) {
        if self.style.orientation == Orientation::Horizontal {
            self.shape_run(paragraph, segment, RunKind::Horizontal, clusters);
            return;
        }

        for (range, kind) in self.vertical_runs(segment, true) {
            if kind != RunKind::Combined {
                self.shape_run(paragraph, range, kind, clusters);
                continue;
            }

            let count = self.flat.text[range.clone()].chars().filter(|&character| !is_default_ignorable(character)).count();
            if count <= MAX_TATE_CHU_YOKO {
                self.shape_combined(paragraph, range, clusters);
                continue;
            }

            // 長すぎる縦中横は、ふつうの縦書きで並べる
            self.long_tate_chu_yoko.set(true);
            for (range, kind) in self.vertical_runs(range, false) {
                self.shape_run(paragraph, range, kind, clusters);
            }
        }
    }

    // 縦書きの区間を、立てる字・寝かせる字・縦中横（combine の時だけ）の並びに分ける。結合文字・異体字セレクターなどは前の字に従う
    fn vertical_runs(&self, segment: Range<usize>, combine: bool) -> Vec<(Range<usize>, RunKind)> {
        let mut runs: Vec<(Range<usize>, RunKind)> = Vec::new();
        let mut previous = RunKind::Upright;

        for (offset, character) in self.flat.text[segment.clone()].char_indices() {
            let position = segment.start + offset;
            let end = position + character.len_utf8();
            let orientation = match sideways(character) {
                Some(true) => RunKind::Rotated,
                Some(false) => RunKind::Upright,
                None => previous,
            };
            previous = orientation;
            let kind = if combine && self.flat.state_at(position).tate_chu_yoko { RunKind::Combined } else { orientation };

            match runs.last_mut() {
                Some((range, last)) if *last == kind => range.end = end,
                _ => runs.push((position..end, kind)),
            }
        }

        runs
    }

    // 並びを先頭の FontFamily で整形してクラスターを求め、クラスターごとに FontFamily を選び、
    // 同じ FontFamily が続く範囲ごとに整形し直す（§13 フォントの組とフォールバック）
    fn shape_run(&self, paragraph: &Range<usize>, run: Range<usize>, kind: RunKind, clusters: &mut Vec<Cluster>) {
        let direction = if kind == RunKind::Upright { Direction::TopToBottom } else { Direction::LeftToRight };
        let state = *self.flat.state_at(run.start);
        let families = &self.style.families;
        let first = self.shape(paragraph, run.clone(), 0, &state, direction);

        let mut choices: Vec<(Range<usize>, usize)> = Vec::new();
        for range in cluster_ranges(&first, run.end) {
            let family = self.family_for(&self.flat.text[range.clone()], &state);

            match choices.last_mut() {
                Some((last, last_family)) if *last_family == family => last.end = range.end,
                _ => choices.push((range, family)),
            }
        }

        let glyphs = if families.len() == 1 || matches!(choices.as_slice(), [(_, 0)]) {
            first
        } else {
            choices.into_iter().flat_map(|(range, family)| self.shape(paragraph, range, family, &state, direction)).collect()
        };

        let size = state.size.unwrap_or(self.style.size);
        let ranges = cluster_ranges(&glyphs, run.end);
        let mut glyphs = glyphs.into_iter().peekable();

        for range in ranges {
            let cluster_state = self.flat.state_at(range.start);
            let mut cluster_glyphs = Vec::new();
            while let Some((_, mut glyph)) = glyphs.next_if(|(cluster, _)| *cluster < range.end) {
                // 区間の中で太字・斜体が変わっても書体は同じ（segment_key）。合成の印だけをクラスターの書式で決め直す
                glyph.face = families[glyph.family].select(cluster_state.bold, cluster_state.italic());
                cluster_glyphs.push(glyph);
            }

            let advance = match kind {
                RunKind::Horizontal => cluster_glyphs.iter().map(|glyph| glyph.advance).sum(),
                RunKind::Upright => upright_glyphs(&mut cluster_glyphs),
                RunKind::Rotated => self.rotated_glyphs(&mut cluster_glyphs, size),
                RunKind::Combined => unreachable!("縦中横は shape_combined で整形する"),
            };
            let text = &self.flat.text[range.clone()];

            clusters.push(Cluster {
                advance,
                spacing: cluster_state.space_x.unwrap_or(self.style.letter_spacing),
                glyphs: cluster_glyphs,
                size,
                whitespace: text.chars().all(char::is_whitespace),
                range,
            });
        }
    }

    // 寝かせる字：横に整形したグリフを、em の箱の上下の中央が列の中心に来るように置き、送りを y に移す
    fn rotated_glyphs(&self, glyphs: &mut [ShapedGlyph], size: f32) -> f32 {
        let mut pen = 0.0;

        for glyph in glyphs {
            let metrics = self.resources.font(glyph.face.font).metrics;
            // 右へ寝かせると、フォントの上（y）は右（x）を向く
            let x = -(metrics.ascender + metrics.descender) / 2.0 * size + glyph.y_offset;

            glyph.y_offset = pen + glyph.x_offset;
            glyph.x_offset = x;
            glyph.rotated = true;
            pen += glyph.advance;
        }

        pen
    }

    // 縦中横：並びを横に整形し、1 em の所に横に並べる。幅が 1 em を超えれば、収まるように字を縮める（§13 縦書き）
    fn shape_combined(&self, paragraph: &Range<usize>, run: Range<usize>, clusters: &mut Vec<Cluster>) {
        let families = &self.style.families;
        let state = *self.flat.state_at(run.start);
        let size = state.size.unwrap_or(self.style.size);
        let family = self.family_for(&self.flat.text[run.clone()], &state);
        let shaped = self.shape(paragraph, run.clone(), family, &state, Direction::LeftToRight);
        let width: f32 = shaped.iter().map(|(_, glyph)| glyph.advance).sum();
        let scale = if width > size { size / width } else { 1.0 };
        let metrics = self.resources.font(families[family].regular).metrics;
        // 縮めた字の em の箱の上下の中央を、1 em の所の中央に置く
        let baseline = size / 2.0 + (metrics.ascender + metrics.descender) / 2.0 * size * scale;
        let mut pen = -width * scale / 2.0;
        let mut glyphs = Vec::with_capacity(shaped.len());

        for (cluster, mut glyph) in shaped {
            let cluster_state = self.flat.state_at(cluster);
            glyph.face = families[glyph.family].select(cluster_state.bold, cluster_state.italic());
            glyph.x_offset = pen + glyph.x_offset * scale;
            glyph.y_offset = baseline - glyph.y_offset * scale;
            glyph.advance *= scale;
            glyph.scale = scale;
            pen += glyph.advance;
            glyphs.push(glyph);
        }

        clusters.push(Cluster {
            spacing: state.space_x.unwrap_or(self.style.letter_spacing),
            advance: size,
            glyphs,
            size,
            whitespace: false,
            range: run,
        });
    }

    // クラスターのすべての文字を持つ最初の FontFamily。どれにもなければ先頭（.notdef を描く）
    fn family_for(&self, text: &str, state: &FormatState) -> usize {
        self.style
            .families
            .iter()
            .position(|family| {
                let font = self.resources.font(family.select(state.bold, state.italic()).font);
                text.chars().all(|character| font.has_char(character))
            })
            .unwrap_or(0)
    }

    // HarfRust で整形する。返すのは (クラスターの始まりのバイト位置, グリフ)
    // TopToBottom では HarfRust が vert を使う。送りは vmtx の値で、フォントに vmtx がなければ 1 em（§13 縦書き）
    fn shape(
        &self,
        paragraph: &Range<usize>,
        range: Range<usize>,
        family: usize,
        state: &FormatState,
        direction: Direction,
    ) -> Vec<(usize, ShapedGlyph)> {
        let text = &self.flat.text;
        let face = self.style.families[family].select(state.bold, state.italic());
        let font = self.resources.font(face.font);
        let size = state.size.unwrap_or(self.style.size);
        let scale = size / font.units_per_em;

        let mut buffer = Buffer::new();
        for (offset, character) in text[range.clone()].char_indices() {
            buffer.push(character as u32, (range.start + offset) as u32);
        }
        // 区間の前後の文字は文脈として渡す。段落の端なら BOT / EOT
        buffer.set_pre_context(&text[paragraph.start..range.start]);
        buffer.set_post_context(&text[range.end..paragraph.end]);
        let mut flags = BufferFlags::empty();
        flags.set(BufferFlags::BEGINNING_OF_TEXT, range.start == paragraph.start);
        flags.set(BufferFlags::END_OF_TEXT, range.end == paragraph.end);
        buffer.set_flags(flags);
        buffer.guess_segment_properties();
        // 横書きと寝かせる字は左から右、縦書きの立てる字は上から下（§13 整形・折り返し・縦書き）
        buffer.set_direction(direction);

        let shaper = ShaperFont::new(&font.font);
        let features: Vec<harfrust::Feature> = self
            .style
            .features
            .iter()
            .map(|feature| harfrust::Feature::new(harfrust::Tag::new(&feature.tag), feature.value, ..))
            .collect();
        harfrust::shape(&shaper, &mut buffer, ShapeOptions::new().features(&features)).expect("HarfRust の整形に失敗しました");

        buffer
            .glyph_infos()
            .iter()
            .zip(buffer.glyph_positions())
            .map(|(info, position)| {
                let advance = if direction == Direction::TopToBottom {
                    match position.y_advance {
                        0 => 0.0,
                        // HarfRust の縦の送りは上向きの座標で負
                        advance if font.has_vmtx => -advance as f32 * scale,
                        _ => size,
                    }
                } else {
                    position.x_advance as f32 * scale
                };
                let glyph = ShapedGlyph {
                    family,
                    face,
                    glyph_id: info.glyph_id,
                    x_offset: position.x_offset as f32 * scale,
                    y_offset: position.y_offset as f32 * scale,
                    advance,
                    rotated: false,
                    scale: 1.0,
                };

                (info.cluster as usize, glyph)
            })
            .collect()
    }

    // UAX #14 の折り返せる場所のうち、幅に収まる最後の場所で改行する。なければクラスターの境目で切る
    fn break_lines(&self, paragraph: Range<usize>, clusters: Vec<Cluster>, rows: &mut Vec<PendingRow>) {
        let allowed: Vec<usize> = linebreaks(&self.flat.text[paragraph.clone()])
            .filter(|&(_, opportunity)| opportunity == BreakOpportunity::Allowed)
            .map(|(position, _)| paragraph.start + position)
            .collect();
        let mut breaks = Vec::new();

        if let Some(max_width) = self.style.max_width {
            let mut line_start = 0;
            let mut last_break = None;
            let mut width = 0.0;
            let mut index = 0;

            while index < clusters.len() {
                let cluster = &clusters[index];

                if index > line_start {
                    if allowed.binary_search(&cluster.range.start).is_ok() {
                        last_break = Some(index);
                    }

                    // 空白は行末に残してよい（幅に数えない）
                    if !cluster.whitespace && width + cluster.advance > max_width {
                        let at = last_break.unwrap_or(index);
                        breaks.push(at);
                        line_start = at;
                        last_break = None;
                        width = 0.0;
                        index = at;
                        continue;
                    }
                }

                width += cluster.width();
                index += 1;
            }
        }

        let paragraph_state = *self.flat.state_at(paragraph.start);
        let mut clusters = clusters.into_iter();
        let mut previous = 0;

        for end in breaks.into_iter().chain([usize::MAX]) {
            let line: Vec<Cluster> = clusters.by_ref().take(end.saturating_sub(previous)).collect();
            previous = end;

            let visible = line.iter().rposition(|cluster| !cluster.whitespace).map_or(0, |index| index + 1);
            let state = line.last().map_or(paragraph_state, |cluster| *self.flat.state_at(cluster.range.start));

            let start = line.first().map_or(paragraph.start, |cluster| cluster.range.start);

            rows.push(PendingRow {
                start,
                end: line.last().map_or(start, |cluster| cluster.range.end),
                width: line[..visible].iter().map(Cluster::width).sum(),
                size: line
                    .iter()
                    .map(|cluster| cluster.size)
                    .reduce(f32::max)
                    .unwrap_or(state.size.unwrap_or(self.style.size)),
                space_y: state.space_y.unwrap_or(0.0),
                visible,
                clusters: line,
            });
        }
    }

    // 行送り（LineHeight の値）。縦書きでは列の送り
    fn row_height(&self, size: f32) -> f32 {
        let metrics = self.metrics;

        match self.style.line_height {
            LineHeight::Font(scale) => (metrics.ascender - metrics.descender + metrics.line_gap) * scale * size,
            LineHeight::Fixed(height) => height,
        }
    }

    // 行の高さ・揃えを決め、グリフと線を置く（§13 位置と揃え・縦書き）
    fn place(&self, pending: Vec<PendingRow>) -> TextLayout {
        let metrics = self.metrics;
        let vertical = self.style.orientation == Orientation::Vertical;
        // 一番長い行の長さ（横書きは幅、縦書きは高さ）
        let length = pending.iter().map(|row| row.width).fold(0.0, f32::max);
        let mut layout = TextLayout {
            glyphs: Vec::new(),
            lines: Vec::new(),
            rows: Vec::new(),
            size: Vector2f::ZERO,
            bold_weight: self.style.bold_weight,
            outline_width: self.style.outline_width,
            orientation: self.style.orientation,
            carets: Vec::new(),
        };

        // 行を送る向きの、行の始まりの位置と行送り。横書きは上から下へ、縦書きは 1 列目の右端から左へ測る
        let mut block = 0.0;
        let mut blocks = Vec::with_capacity(pending.len());
        for row in &pending {
            let height = self.row_height(row.size);
            blocks.push((block, height));
            block += height + row.space_y;
        }

        // 縦書き：全体の幅。1 列目の右端の x で、最後の列の左端が 0 になる
        let width = match (pending.last(), blocks.last()) {
            (Some(row), Some(&(start, _))) => start + (metrics.ascender - metrics.descender) * row.size,
            _ => 0.0,
        };

        for (row_index, (row, &(block, height))) in pending.iter().zip(&blocks).enumerate() {
            let thickness = (metrics.ascender - metrics.descender) * row.size;
            let start = match self.style.align {
                TextAlign::Left => 0.0,
                TextAlign::Center => (length - row.width) / 2.0,
                TextAlign::Right => length - row.width,
            };
            let text_row = if vertical {
                let right = width - block;
                TextRow { top: right - thickness, baseline: right - thickness / 2.0, bottom: right, height, x: start, width: row.width }
            } else {
                let baseline = block + metrics.ascender * row.size;
                TextRow { top: block, baseline, bottom: baseline - metrics.descender * row.size, height, x: start, width: row.width }
            };
            // 横書きはベースラインの y、縦書きは列の中心の線の x
            let cross = text_row.baseline;
            layout.rows.push(text_row);

            let mut pen = start;
            let mut open: [Option<(LineRun, f32)>; 3] = [None; 3];
            let mut stops = Vec::with_capacity(row.clusters.len() + 1);

            for (cluster_index, cluster) in row.clusters.iter().enumerate() {
                let state = self.flat.state_at(cluster.range.start);
                stops.push((cluster.range.start, pen));

                // 線は行末の空白の下には引かない
                if cluster_index < row.visible {
                    let desired = [state.underline, state.strikethrough, state.overline].map(|decoration| {
                        decoration.map(|decoration| LineRun {
                            decoration,
                            color: state.color,
                            ghost: state.ghost,
                            size: cluster.size,
                        })
                    });

                    for kind in 0..LINE_KINDS.len() {
                        if open[kind].map(|(run, _)| run) != desired[kind] {
                            self.close_line(&mut layout, kind, open[kind].take(), pen, cross, row_index);
                            open[kind] = desired[kind].map(|run| (run, pen));
                        }
                    }
                }

                let mut glyph_pen = pen;
                for glyph in &cluster.glyphs {
                    let position = if vertical {
                        Vector2f::new(cross + glyph.x_offset, pen + glyph.y_offset)
                    } else {
                        Vector2f::new(glyph_pen + glyph.x_offset, cross - glyph.y_offset)
                    };

                    layout.glyphs.push(PlacedGlyph {
                        font: glyph.face.font,
                        glyph_id: glyph.glyph_id,
                        position,
                        size: cluster.size * glyph.scale,
                        advance: glyph.advance,
                        cluster: cluster.range.start,
                        row: row_index,
                        style: GlyphStyle {
                            color: state.color,
                            ghost: state.ghost,
                            synthetic_bold: glyph.face.synthetic_bold,
                            synthetic_italic: if glyph.face.synthetic_italic { state.italic } else { 0.0 },
                            obfuscated: state.obfuscated,
                            hide_box: state.hidden,
                            shadow: state.shadow,
                            outline: state.outline,
                        },
                        rotated: glyph.rotated,
                    });
                    glyph_pen += glyph.advance;
                }

                pen += cluster.width();

                if cluster_index + 1 == row.visible {
                    for (kind, run) in open.iter_mut().enumerate() {
                        self.close_line(&mut layout, kind, run.take(), pen, cross, row_index);
                    }
                }
            }

            stops.push((row.end, pen));
            layout.carets.push(RowCarets { start: row.start, end: row.end, stops });
        }

        let last = layout.rows.last().expect("行は常に 1 つ以上ある");
        layout.size = if vertical { Vector2f::new(width, length) } else { Vector2f::new(length, last.bottom) };

        layout
    }

    // cross は横書きならベースラインの y、縦書きなら列の中心の線の x。start・end は字を並べる向きの位置
    fn close_line(&self, layout: &mut TextLayout, kind: usize, open: Option<(LineRun, f32)>, end: f32, cross: f32, row: usize) {
        let Some((run, start)) = open else {
            return;
        };

        let metrics = &self.metrics;
        let kind = LINE_KINDS[kind];
        // フォントの座標は y が上向き。TextLayout は下向き
        let position = match kind {
            LineKind::Underline => metrics.underline_position,
            LineKind::Strikethrough => metrics.strikeout_position,
            LineKind::Overline => metrics.ascender,
        };
        let origin = match self.style.orientation {
            Orientation::Horizontal => Vector2f::new(start, cross - position * run.size),
            // 寝かせた字と同じく、フォントの上は右を向く。下線は列の左、上線は列の右に付く
            Orientation::Vertical => {
                Vector2f::new(cross + (position - (metrics.ascender + metrics.descender) / 2.0) * run.size, start)
            }
        };

        layout.lines.push(PlacedLine {
            kind,
            start: origin,
            length: end - start,
            thickness: run.decoration.line_width * run.size,
            decoration: run.decoration,
            color: run.color,
            ghost: run.ghost,
            row,
        });
    }
}

// テストで区間の分け方を確かめる
#[cfg(test)]
pub(crate) fn segments_for_tests(resources: &ResourceManager, style: &TextStyle, formatted: &Formatted) -> Vec<Range<usize>> {
    validate_style(resources, style);

    let layouter = Layouter {
        resources,
        style,
        flat: FlatText::new(formatted),
        metrics: resources.font(style.families[0].regular).metrics,
        long_tate_chu_yoko: Cell::new(false),
    };

    layouter.paragraphs().into_iter().flat_map(|paragraph| layouter.segments(paragraph)).collect()
}

// グリフの並び（クラスターの順）から、クラスターごとのバイト範囲を求める
fn cluster_ranges(glyphs: &[(usize, ShapedGlyph)], end: usize) -> Vec<Range<usize>> {
    let mut starts: Vec<usize> = glyphs.iter().map(|&(cluster, _)| cluster).collect();
    starts.dedup();

    starts.iter().enumerate().map(|(index, &start)| start..starts.get(index + 1).copied().unwrap_or(end)).collect()
}

// 縦書きで立てる字：上から下へ整形したグリフの位置を、クラスターの上端からの y に直す
fn upright_glyphs(glyphs: &mut [ShapedGlyph]) -> f32 {
    let mut pen = 0.0;

    for glyph in glyphs {
        // HarfRust の縦のずれは上向き。縦の原点（字の上の中央）からのずれが入っている
        glyph.y_offset = pen - glyph.y_offset;
        pen += glyph.advance;
    }

    pen
}

// 縦書きで右へ 90 度寝かせる字か（UAX #50 の Vertical_Orientation が R の字。§13 縦書き）。
// None は結合文字・異体字セレクターなど、前の字に従う字。U・Tu・Tr の字は立てる（Tu・Tr は vert で縦の形になる）
// UAX #50 の表をそのまま持たず、主な範囲で分ける
pub(crate) fn sideways(character: char) -> Option<bool> {
    let code = character as u32;

    if is_default_ignorable(character)
        || matches!(
            code,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x20D0..=0x20FF
                | 0x3099..=0x309A
                | 0xFE20..=0xFE2F
                | 0x1F3FB..=0x1F3FF
        )
    {
        return None;
    }

    let upright = matches!(
        code,
        0x00A7 | 0x00A9 | 0x00AE | 0x00B1 | 0x00BC..=0x00BE | 0x00D7 | 0x00F7
            | 0x02EA..=0x02EB
            | 0x1100..=0x11FF
            | 0x1401..=0x167F
            | 0x18B0..=0x18FF
            | 0x2016 | 0x2020..=0x2021 | 0x2030..=0x2031 | 0x203B..=0x203C | 0x2042 | 0x2047..=0x2049 | 0x2051
            | 0x2100..=0x2101 | 0x2103..=0x2109 | 0x210F | 0x2113..=0x2114 | 0x2116..=0x2117 | 0x211E..=0x2123
            | 0x2125 | 0x2127 | 0x2129 | 0x212E | 0x2135..=0x213F | 0x2145..=0x214A | 0x214C..=0x214D
            | 0x214F..=0x2189 | 0x218C..=0x218F
            | 0x221E | 0x2234..=0x2235
            | 0x2300..=0x2307 | 0x230C..=0x231F | 0x2322..=0x2323 | 0x2329..=0x232A | 0x237D..=0x239A
            | 0x23BE..=0x23CD | 0x23CF | 0x23D1..=0x23DB | 0x23E2..=0x23FF
            | 0x2400..=0x24FF | 0x25A0..=0x2619 | 0x2620..=0x2767 | 0x2776..=0x2793
            | 0x2B12..=0x2B2F | 0x2B50..=0x2B59 | 0x2BB8..=0x2BFF
            // CJK の記号・かな・漢字・注音・ハングルなど
            | 0x2E80..=0xA4CF | 0xA960..=0xA97F | 0xAC00..=0xD7FF
            // 私用領域・CJK 互換漢字
            | 0xE000..=0xFAFF
            | 0xFE10..=0xFE1F | 0xFE30..=0xFE6F
            // 全角の英数字・記号
            | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE7 | 0xFFF0..=0xFFFD
            // 絵文字・記号など
            | 0x1F000..=0x1FBFF
            // CJK の拡張漢字
            | 0x20000..=0x3FFFD
            | 0xF0000..=0x10FFFD
    );

    Some(!upright)
}
