// 縦書き・縦中横のテスト（Aevon の組 C、§13 縦書き）。Object* を使うテストは GPU がない環境では飛ばす
// Noto Sans JP の部分集合は vmtx と vert を持ち、Cantarell は持たない

use super::layout::{MAX_TATE_CHU_YOKO, sideways};
use super::*;
use crate::color::Color;
use crate::config::tests::sample_config;
use crate::config::{Blend, CullMode};
use crate::draw::{Camera2D, DrawManager2D, DrawView};
use crate::gpu::{GpuContext, SurfaceDraw, SurfaceId};
use crate::instance::Instance2D;
use crate::math::{Vector2f, Vector3f};
use crate::memory::MemoryUpdateType;
use crate::object::Object2D;
use crate::resource::{FontId, ResourceConfig, ResourceManager};
use crate::vertex::{Vertex, VertexLayout};
use crate::wgsl::{Dimension, text_shader};

const LATIN: &[u8] = include_bytes!("../../tests/fonts/Cantarell-Regular.ttf");
const JAPANESE: &[u8] = include_bytes!("../../tests/fonts/NotoSansJP-Subset.ttf");

const SIZE: f32 = 10.0;

fn fonts() -> (ResourceManager, FontId, FontId) {
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let latin = resources.register_font(LATIN).unwrap();
    let japanese = resources.register_font(JAPANESE).unwrap();

    (resources, latin, japanese)
}

fn vertical(families: Vec<FontFamily>, max_width: Option<f32>) -> TextStyle {
    TextStyle {
        families,
        size: SIZE,
        line_height: LineHeight::Font(1.0),
        letter_spacing: 0.0,
        max_width,
        align: TextAlign::Left,
        bold_weight: 0.03,
        outline_width: 0.05,
        orientation: Orientation::Vertical,
        features: Vec::new(),
    }
}

fn both(latin: FontId, japanese: FontId) -> Vec<FontFamily> {
    vec![FontFamily::new(latin), FontFamily::new(japanese)]
}

fn parse(text: &str) -> Formatted<'_> {
    Formatted::parse(text).unwrap()
}

fn assert_near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-3, "{actual} と {expected} が一致しません");
}

// ---- 並べ方 ----

#[test]
fn characters_go_down_and_columns_go_right_to_left() {
    let (resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], None), &parse("日本語\n東京"));
    let rows = layout.rows();
    let glyphs = layout.glyphs();

    assert_eq!(layout.orientation(), Orientation::Vertical);
    assert_eq!(rows.len(), 2);
    // 1 列目が右、2 列目が左。原点は全体の左上
    assert_near(rows[0].bottom, layout.size().x);
    assert!(rows[1].bottom < rows[0].top + 1e-3, "2 列目は 1 列目の左: {rows:?}");
    assert_near(rows[1].bottom, rows[0].bottom - rows[0].height);
    assert_near(rows[1].top, 0.0);

    // 列の中では上から下へ。漢字は vmtx の送り（1 em）で並び、寝かせない
    let column: Vec<&PlacedGlyph> = glyphs.iter().filter(|glyph| glyph.row == 0).collect();
    assert_eq!(column.len(), 3);
    for pair in column.windows(2) {
        assert_near(pair[1].position.y - pair[0].position.y, SIZE);
        assert_near(pair[1].position.x, pair[0].position.x);
    }
    assert!(glyphs.iter().all(|glyph| !glyph.rotated));

    // 字の箱は列の中：グリフの原点（左下）は列の中心から半分の送り幅だけ左
    assert_near(column[0].position.x + column[0].advance.max(SIZE) / 2.0, rows[0].baseline);

    // 大きさは (列の並びの幅, 一番長い列の長さ)
    assert_near(layout.size().y, 3.0 * SIZE);
    assert_near(rows[0].width, 3.0 * SIZE);
    assert_near(rows[1].width, 2.0 * SIZE);
}

#[test]
fn vert_substitutes_vertical_forms() {
    let (resources, _, japanese) = fonts();
    let families = vec![FontFamily::new(japanese)];
    let text = "日、ー「";
    let horizontal = resources.layout_text(&TextStyle { orientation: Orientation::Horizontal, ..vertical(families.clone(), None) }, &parse(text));
    let upright = resources.layout_text(&vertical(families, None), &parse(text));

    let ids = |layout: &TextLayout| layout.glyphs().iter().map(|glyph| glyph.glyph_id).collect::<Vec<_>>();
    let (horizontal, upright) = (ids(&horizontal), ids(&upright));

    // 「日」は同じ字形、「、」「ー」「「」は縦の字形に替わる
    assert_eq!(horizontal[0], upright[0], "{horizontal:?} {upright:?}");
    for index in 1..4 {
        assert_ne!(horizontal[index], upright[index], "{} 番目の字が vert で替わっていない", index);
    }
}

#[test]
fn latin_letters_and_digits_are_rotated_and_advance_by_their_width() {
    let (resources, latin, japanese) = fonts();
    let style = vertical(both(latin, japanese), None);
    let layout = resources.layout_text(&style, &parse("あAb1い"));
    let horizontal = resources.layout_text(&TextStyle { orientation: Orientation::Horizontal, ..style.clone() }, &parse("Ab1"));
    let glyphs = layout.glyphs();

    assert_eq!(glyphs.iter().map(|glyph| glyph.rotated).collect::<Vec<_>>(), [false, true, true, true, false]);

    // 寝かせた字は横の送り幅で下へ進む（「あ」は 3 バイト、「い」は 6 バイト目から）
    let widths: f32 = horizontal.glyphs().iter().map(|glyph| glyph.advance).sum();
    assert_near(layout.caret_rect(3).y, SIZE);
    assert_near(layout.caret_rect(6).y - layout.caret_rect(3).y, widths);
    for (rotated, flat) in glyphs[1..4].iter().zip(horizontal.glyphs()) {
        assert_eq!(rotated.glyph_id, flat.glyph_id);
        assert_near(rotated.advance, flat.advance);
    }

    // 寝かせた字のベースラインは、em の箱の上下の中央が列の中心に来る所（フォントの上が右を向くため、ベースラインは中心より左）
    let row = &layout.rows()[0];
    assert!(glyphs[1].position.x < row.baseline && glyphs[1].position.x > row.top, "{:?} {row:?}", glyphs[1]);
}

#[test]
fn upright_glyphs_of_a_font_without_vmtx_advance_one_em() {
    let (resources, latin, _) = fonts();
    // × は立てる字。Cantarell は vmtx を持たない
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(latin)], None), &parse("××"));
    let glyphs = layout.glyphs();

    assert!(glyphs.iter().all(|glyph| !glyph.rotated));
    assert_near(glyphs[1].position.y - glyphs[0].position.y, SIZE);
    assert_near(layout.size().y, 2.0 * SIZE);
}

#[test]
fn sideways_follows_the_main_ranges_of_uax_50() {
    for character in ['A', 'z', '1', ' ', '-', 'é', 'Ω'] {
        assert_eq!(sideways(character), Some(true), "{character:?}");
    }
    for character in ['あ', 'ア', '漢', '、', 'ー', '「', '１', 'Ａ', '😀', '❤', '×', '©'] {
        assert_eq!(sideways(character), Some(false), "{character:?}");
    }
    for character in ['\u{FE0F}', '\u{200D}', '\u{0301}', '\u{3099}'] {
        assert_eq!(sideways(character), None, "{character:?}");
    }
}

#[test]
fn max_width_is_the_column_length_and_wraps_like_horizontal_text() {
    let (resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], Some(2.5 * SIZE)), &parse("日本語文章"));

    assert_eq!(layout.rows().len(), 3);
    assert!(layout.rows().iter().all(|row| row.width <= 2.5 * SIZE));
    assert_near(layout.size().y, 2.0 * SIZE);

    // 行頭に来ない「。」は前の列に残る（UAX #14）
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], Some(2.5 * SIZE)), &parse("日本。語"));
    let first: Vec<usize> = layout.glyphs().iter().filter(|glyph| glyph.row == 0).map(|glyph| glyph.cluster).collect();
    assert_eq!(first.len(), 1, "日 だけが 1 列目に残り、本。が次の列へ: {first:?}");
}

#[test]
fn align_is_top_middle_bottom() {
    let (resources, _, japanese) = fonts();
    let text = parse("日本語\n東");

    for (align, expected) in [(TextAlign::Left, 0.0), (TextAlign::Center, SIZE), (TextAlign::Right, 2.0 * SIZE)] {
        let layout = resources.layout_text(&TextStyle { align, ..vertical(vec![FontFamily::new(japanese)], None) }, &text);
        let row = layout.rows()[1];

        assert_near(row.x, expected);
        assert_near(layout.caret_rect(layout.glyphs()[3].cluster).y, expected);
    }
}

#[test]
fn line_height_is_the_column_pitch_and_letter_spacing_is_the_vertical_gap() {
    let (resources, _, japanese) = fonts();
    let style = TextStyle { line_height: LineHeight::Fixed(30.0), letter_spacing: 2.0, ..vertical(vec![FontFamily::new(japanese)], None) };
    let layout = resources.layout_text(&style, &parse("日本\n東"));
    let rows = layout.rows();
    let glyphs = layout.glyphs();

    assert_near(rows[0].bottom - rows[1].bottom, 30.0);
    assert_near(glyphs[1].position.y - glyphs[0].position.y, SIZE + 2.0);
    assert_near(rows[0].width, 2.0 * (SIZE + 2.0) - 2.0 + 2.0);

    // SpaceY は列の左に足す（その列の最後の字の時点の値）
    let spaced = resources.layout_text(&style, &parse("§[sy 5]日\n東"));
    assert_near(spaced.rows()[0].bottom - spaced.rows()[1].bottom, 35.0);
}

#[test]
fn lines_run_down_the_column() {
    let (resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], None), &parse("§[u]日本§[/]§[o]語"));
    let row = layout.rows()[0];
    let lines = layout.lines();

    assert_eq!(lines.len(), 2);
    let (underline, overline) = (&lines[0], &lines[1]);
    assert_eq!(underline.kind, LineKind::Underline);
    assert_near(underline.start.y, 0.0);
    assert_near(underline.length, 2.0 * SIZE);
    // 下線は列の左、上線は列の右
    assert!(underline.start.x < row.baseline);
    assert_near(overline.start.x, row.bottom);
    assert_near(overline.start.y, 2.0 * SIZE);
}

// ---- 縦中横 ----

#[test]
fn tate_chu_yoko_puts_up_to_four_characters_side_by_side_in_one_em() {
    let (resources, latin, japanese) = fonts();
    let style = vertical(both(latin, japanese), None);
    let layout = resources.layout_text(&style, &parse("日§[tcy]12§[/tcy]月"));
    let glyphs = layout.glyphs();
    let row = layout.rows()[0];

    assert_eq!(glyphs.len(), 4);
    let (one, two) = (&glyphs[1], &glyphs[2]);
    // 寝かせず、同じベースラインに横に並ぶ
    assert!(!one.rotated && !two.rotated);
    assert_near(one.position.y, two.position.y);
    assert!(one.position.x < two.position.x);
    // 並びの中央が列の中心
    assert_near((one.position.x + two.position.x + two.advance) / 2.0, row.baseline);
    // 1 字分（1 em）だけ下へ進む（「日」は 3 バイト、「月」は 5 バイト目から）
    assert_near(layout.caret_rect(5).y, 2.0 * SIZE);
    // 縦中横は 1 つのまとまり。中にカーソルを置かない（4 バイト目は 3 バイト目の縦中横の頭へ寄せる）
    assert_near(layout.caret_rect(3).y, SIZE);
    assert_near(layout.caret_rect(4).y, SIZE);

    // 4 字なら 1 em に収まるように縮める
    let four = resources.layout_text(&style, &parse("§[tcy]2024§[/]年"));
    let combined: Vec<&PlacedGlyph> = four.glyphs().iter().take(MAX_TATE_CHU_YOKO).collect();
    assert!(combined.iter().all(|glyph| glyph.size < SIZE && !glyph.rotated));
    let left = combined[0].position.x;
    let right = combined[3].position.x + combined[3].advance;
    assert!(right - left <= SIZE + 1e-3, "{left} {right}");
    assert_near(four.caret_rect(4).y, SIZE);
}

#[test]
fn tate_chu_yoko_over_four_characters_stays_vertical() {
    let (resources, latin, japanese) = fonts();
    let layout = resources.layout_text(&vertical(both(latin, japanese), None), &parse("§[tcy]12345§[/]"));

    // 縦中横にせず、英数字として寝かせて並べる
    assert!(layout.glyphs().iter().all(|glyph| glyph.rotated && glyph.size == SIZE));
    assert!(layout.size().y > SIZE * 1.5);
}

#[test]
fn tate_chu_yoko_does_nothing_in_horizontal_text() {
    let (resources, latin, japanese) = fonts();
    let style = TextStyle { orientation: Orientation::Horizontal, ..vertical(both(latin, japanese), None) };

    assert_eq!(resources.layout_text(&style, &parse("a§[tcy]12§[/]b")), resources.layout_text(&style, &parse("a12b")));
}

// ---- カーソルと押した所 ----

#[test]
fn caret_is_a_horizontal_bar_across_the_column() {
    let (resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], None), &parse("日本\n東京"));
    let rows = layout.rows();

    let caret = layout.caret_rect(3);
    assert_near(caret.height, 0.0);
    assert_near(caret.x, rows[0].top);
    assert_near(caret.width, rows[0].bottom - rows[0].top);
    assert_near(caret.y, SIZE);

    // 2 列目の頭（改行の後）
    let caret = layout.caret_rect(7);
    assert_near(caret.x, rows[1].top);
    assert_near(caret.y, 0.0);
    assert_near(layout.caret_rect(100).y, 2.0 * SIZE);
}

#[test]
fn hit_test_picks_the_column_by_x_and_the_gap_by_y() {
    let (resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], None), &parse("日本\n東京"));
    let rows = layout.rows();
    let first = rows[0].baseline;
    let second = rows[1].baseline;

    assert_eq!(layout.hit_test(Vector2f::new(first, 0.4 * SIZE)), 0);
    assert_eq!(layout.hit_test(Vector2f::new(first, 0.6 * SIZE)), 3);
    assert_eq!(layout.hit_test(Vector2f::new(first, 100.0)), 6);
    assert_eq!(layout.hit_test(Vector2f::new(second, 1.4 * SIZE)), 10);
    // 1 列目より右は 1 列目、最後の列より左は最後の列
    assert_eq!(layout.hit_test(Vector2f::new(1000.0, -5.0)), 0);
    assert_eq!(layout.hit_test(Vector2f::new(-1000.0, 1000.0)), 13);

    for byte in [0, 3, 6, 7, 10, 13] {
        let caret = layout.caret_rect(byte);
        assert_eq!(layout.hit_test(Vector2f::new(caret.x + caret.width / 2.0, caret.y)), byte);
    }
}

// ---- 書き込み ----

fn bounds(vertices: &[Vertex]) -> (f32, f32, f32, f32) {
    vertices.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |(left, top, right, bottom), vertex| {
        (left.min(vertex.x), top.min(vertex.y), right.max(vertex.x), bottom.max(vertex.y))
    })
}

struct Scene {
    gpu: GpuContext,
    surface: SurfaceId,
    // Vector は PositionColor、Bitmap・Sdf・Msdf は PositionColorUvNormal（§13 頂点からの参照）
    plain: DrawManager2D,
    textured: DrawManager2D,
}

fn scene() -> Option<Scene> {
    let mut gpu = match GpuContext::new_headless(sample_config()) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("GPU を使うテストを飛ばします: {error}");
            return None;
        }
    };
    let surface = gpu.add_offscreen(4, 4);
    let camera = Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 };
    let plain = DrawManager2D::new(&mut gpu, camera, VertexLayout::PositionColor);
    let textured = DrawManager2D::new(&mut gpu, camera, VertexLayout::PositionColorUvNormal);

    Some(Scene { gpu, surface, plain, textured })
}

// layouts をそれぞれ 1 つの Object2D に書き、書いた頂点を返す
fn write_all(scene: &mut Scene, resources: &mut ResourceManager, layouts: &[&TextLayout], write: &TextWrite) -> Vec<Vec<Vertex>> {
    let shader = match write.method {
        GlyphMethod::Vector => None,
        method => Some(resources.register_shader(&text_shader(&sample_config().bindings, method, Dimension::D2)).unwrap()),
    };
    let mut objects = Vec::new();

    scene.gpu.begin_frame();
    for layout in layouts {
        let mut object = Object2D::new(&scene.gpu);
        object.memory_update_type(MemoryUpdateType::Dynamic).cull_mode(CullMode::None).blend(Blend::Alpha);
        if let Some(shader) = shader {
            object.shader(shader);
        }
        object.add_instance(Instance2D::default());
        object.begin();
        write_text(&mut object, resources, layout, write);
        object.end(if shader.is_some() { &mut scene.textured } else { &mut scene.plain });
        objects.push(object);
    }

    let views = [DrawView::new(&scene.plain), DrawView::new(&scene.textured)];
    scene
        .gpu
        .end_frame(resources, &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &views, masks: &[] }], &mut [
            &mut scene.plain,
            &mut scene.textured,
        ])
        .unwrap();

    objects.iter().map(|object| object.get_vertices().to_vec()).collect()
}

fn write_setting(method: GlyphMethod, y_axis: YAxis) -> TextWrite {
    TextWrite { position: Vector3f::new(100.0, 100.0, 0.0), color: Color::WHITE, y_axis, pixel_scale: 1.0, obfuscation_seed: 0, method }
}

// 「l」を縦書きで書く。寝かせるので、書いた形は縦より横に長い。4 つの描き方で確かめる
#[test]
fn rotated_glyphs_are_written_on_their_side_with_every_method() {
    let Some(mut scene) = scene() else { return };
    let (mut resources, latin, japanese) = fonts();
    let style = TextStyle { size: 40.0, ..vertical(both(latin, japanese), None) };
    let rotated = resources.layout_text(&style, &parse("l"));
    let upright = resources.layout_text(&TextStyle { orientation: Orientation::Horizontal, ..style.clone() }, &parse("l"));
    assert!(rotated.glyphs()[0].rotated);

    let mut methods = vec![GlyphMethod::Vector, GlyphMethod::Bitmap { hinting: Hinting::None }];
    if cfg!(feature = "msdf") {
        methods.extend([GlyphMethod::Sdf, GlyphMethod::Msdf]);
    }

    for method in methods {
        for y_axis in [YAxis::Down, YAxis::Up] {
            let written = write_all(&mut scene, &mut resources, &[&rotated, &upright], &write_setting(method, y_axis));
            let (left, top, right, bottom) = bounds(&written[0]);
            let (flat_left, flat_top, flat_right, flat_bottom) = bounds(&written[1]);

            assert!(!written[0].is_empty(), "{method:?}");
            assert!(right - left > bottom - top, "{method:?} {y_axis:?}: 寝かせた l は横に長いはず");
            assert!(flat_bottom - flat_top > flat_right - flat_left, "{method:?} {y_axis:?}: 横書きの l は縦に長いはず");
            // 寝かせても大きさは同じ（縦と横が入れ替わるだけ）
            assert!(((right - left) - (flat_bottom - flat_top)).abs() < 1.5, "{method:?}");
            assert!(((bottom - top) - (flat_right - flat_left)).abs() < 1.5, "{method:?}");

            // 字は全体の左上から並べた物の大きさの中にある（YAxis::Down の時）。Sdf・Msdf の四角は距離の幅だけ外に広い
            if y_axis == YAxis::Down {
                let size = rotated.size();
                let margin = if matches!(method, GlyphMethod::Sdf | GlyphMethod::Msdf) { 4.0 } else { 1.0 };
                assert!(left >= 100.0 - margin && top >= 100.0 - margin, "{method:?}: {left} {top}");
                assert!(right <= 100.0 + margin + size.x && bottom <= 100.0 + margin + size.y, "{method:?}: {right} {bottom} {size:?}");
            }
        }
    }
}

// 縦書きの HideBox は列の送り × 字の所、線は縦に引く
#[test]
fn vertical_hide_boxes_and_lines_are_written_down_the_column() {
    let Some(mut scene) = scene() else { return };
    let (mut resources, _, japanese) = fonts();
    let layout = resources.layout_text(&vertical(vec![FontFamily::new(japanese)], None), &parse("§[hidebox]§[u 0.1 round 2]日本"));
    let written = write_all(&mut scene, &mut resources, &[&layout], &write_setting(GlyphMethod::Vector, YAxis::Down));
    let vertices = &written[0];
    let row = layout.rows()[0];
    let position = 100.0;

    // 初めの 8 つは 2 つの箱
    for (index, rect) in vertices[..8].chunks(4).enumerate() {
        let (left, top, right, bottom) = bounds(rect);
        assert_near(left - position, row.bottom - row.height);
        assert_near(right - position, row.bottom);
        assert_near(top - position, index as f32 * SIZE);
        assert_near(bottom - position, (index + 1) as f32 * SIZE);
    }

    // 残りは二重下線。縦に長く、列の中心より左
    let (left, top, right, bottom) = bounds(&vertices[8..]);
    assert!(bottom - top > right - left, "線は縦に引く: {left} {top} {right} {bottom}");
    assert!(right - position < row.baseline);
}

