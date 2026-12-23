// 重なった輪郭から作る Sdf / Msdf のテスト（§13 Sdf / Msdf の細部）。GPU は要らない

use zeno::{Fill, Format, Mask, PathData as _, Transform};

use super::sdf::generate;
use super::vector::Segment;

const EM: f64 = 48.0;
const RANGE: f64 = 8.0;
// Noto Sans JP の、輪郭が重なる字の輪郭（tests/fonts/README.md）
const GLYPHS: &str = include_str!("../../tests/fonts/overlapping-outlines.txt");
const GLYPH_SCALE: f64 = EM / 1000.0;
// 比べる絵の細かさ（距離の場の 1 画素を、縦横いくつに分けるか）
const FINE: usize = 4;
// 境目から 0.75 画素より離れた点の距離が、これ（画素）より小さければ、切れ目かごみとする（字がぼけて半分透ける）
const SHALLOW: f64 = 0.25;

// 輪郭を文字で書いた物（SVG の path と同じ書き方。フォントの単位、y は上向き）を読む
fn outline(text: &str) -> Vec<Segment> {
    let mut words = text.split_whitespace();
    let mut segments = Vec::new();

    while let Some(command) = words.next() {
        let mut next = || words.next().unwrap().parse::<f32>().unwrap();
        segments.push(match command {
            "M" => Segment::Move(next(), next()),
            "L" => Segment::Line(next(), next()),
            "Q" => Segment::Quad(next(), next(), next(), next()),
            "C" => Segment::Cubic(next(), next(), next(), next(), next(), next()),
            "Z" => Segment::Close,
            other => panic!("知らない命令です：{other}"),
        });
    }

    segments
}

fn svg(segments: &[Segment]) -> String {
    let words: Vec<String> = segments
        .iter()
        .map(|&segment| match segment {
            Segment::Move(x, y) => format!("M {x} {y}"),
            Segment::Line(x, y) => format!("L {x} {y}"),
            Segment::Quad(a, b, x, y) => format!("Q {a} {b} {x} {y}"),
            Segment::Cubic(a, b, c, d, x, y) => format!("C {a} {b} {c} {d} {x} {y}"),
            Segment::Close => "Z".to_string(),
        })
        .collect();
    words.join(" ")
}

// 距離の場を拡大して描いた時に、形と合わない点の数（内側の切れ目, 外側のごみ）
// 境目から 0.75 画素より近い所は、場の細かさのため合わなくてよいとする
fn defects(segments: &[Segment], scale: f64, multi_channel: bool) -> (usize, usize) {
    let field = generate(segments, scale, RANGE, multi_channel);
    let (width, height) = (field.width as usize, field.height as usize);
    if field.is_empty() {
        return (0, 0);
    }
    let channels = field.bytes_per_pixel as usize;

    // zeno で nonzero に塗った、細かい絵（Bitmap と同じ作り方）
    let (fine_width, fine_height) = (width * FINE, height * FINE);
    let mut mask = vec![0u8; fine_width * fine_height];
    let fine = FINE as f32;
    let matrix = Transform::new(scale as f32 * fine, 0.0, 0.0, -scale as f32 * fine, -field.left as f32 * fine, -field.top as f32 * fine);
    let path = svg(segments);
    let commands: Vec<_> = path.as_str().commands().collect();
    Mask::new(&commands)
        .transform(Some(matrix))
        .style(Fill::NonZero)
        .format(Format::Alpha)
        .size(fine_width as u32, fine_height as u32)
        .render_into(&mut mask, None);

    let texel = |x: isize, y: isize, channel: usize| {
        let x = x.clamp(0, width as isize - 1) as usize;
        let y = y.clamp(0, height as isize - 1) as usize;
        field.pixels[(y * width + x) * channels + channel] as f32 / 255.0
    };
    // シェーダーと同じに、線形に補ってから中央値を取る
    let sample = |x: f32, y: f32| {
        let (x, y) = (x - 0.5, y - 0.5);
        let (left, top) = (x.floor(), y.floor());
        let (u, v) = (x - left, y - top);
        let (left, top) = (left as isize, top as isize);
        let at = |channel| {
            (texel(left, top, channel) * (1.0 - u) + texel(left + 1, top, channel) * u) * (1.0 - v)
                + (texel(left, top + 1, channel) * (1.0 - u) + texel(left + 1, top + 1, channel) * u) * v
        };
        if channels == 1 {
            return at(0);
        }
        let (r, g, b) = (at(0), at(1), at(2));
        r.max(g).min(r.min(g).max(b))
    };

    let near = 3usize;
    let (mut seams, mut specks) = (0, 0);
    for y in near..fine_height - near {
        for x in near..fine_width - near {
            let around = (y - near..=y + near).flat_map(|y| (x - near..=x + near).map(move |x| (x, y)));
            let (mut full, mut empty) = (true, true);
            for (x, y) in around {
                full &= mask[y * fine_width + x] == 255;
                empty &= mask[y * fine_width + x] == 0;
                if !full && !empty {
                    break;
                }
            }
            if !full && !empty {
                continue;
            }
            let value = sample((x as f32 + 0.5) / fine, (y as f32 + 0.5) / fine);
            // 境目からの距離（画素、内側が正）。0 に近いと、シェーダーのぼかしで半分透ける
            let distance = (value as f64 - 0.5) * RANGE;
            seams += usize::from(full && distance < SHALLOW);
            specks += usize::from(empty && distance > -SHALLOW);
        }
    }

    (seams, specks)
}

fn assert_clean(name: &str, segments: &[Segment], scale: f64) {
    for multi_channel in [false, true] {
        assert_eq!(defects(segments, scale, multi_channel), (0, 0), "{name}（多チャンネル {multi_channel}）の（切れ目, ごみ）");
    }
}

#[test]
fn overlapping_glyphs_have_no_seams() {
    let glyphs: Vec<_> = GLYPHS.lines().filter(|line| !line.starts_with('#')).map(|line| line.split_once('\t').unwrap()).collect();
    assert_eq!(glyphs.len(), 5);

    for (name, text) in glyphs {
        assert_clean(name, &outline(text), GLYPH_SCALE);
    }
}

// 重なり方の種類ごと。1 単位 = 1 画素
#[test]
fn every_kind_of_overlap_becomes_one_outline() {
    // 3 次曲線の円
    let circle = |x: f32, y: f32| {
        let (r, k) = (10.0, 5.523);
        format!(
            "M {} {y} C {} {} {} {} {x} {} C {} {} {} {} {} {y} C {} {} {} {} {x} {} C {} {} {} {} {} {y} Z ",
            x + r, x + r, y + k, x + k, y + r, y + r,
            x - k, y + r, x - r, y + k, x - r,
            x - r, y - k, x - k, y - r, y - r,
            x + k, y - r, x + r, y - k, x + r,
        )
    };
    let square = "M 0 0 L 20 0 L 20 20 L 0 20 Z ";
    let cases = [
        ("3 次曲線どうし", circle(12.0, 12.0) + &circle(22.0, 15.0)),
        ("線と 3 次曲線", square.to_string() + &circle(20.0, 10.0)),
        ("辺の一部を分け合う", square.to_string() + "M 20 5 L 40 5 L 40 15 L 20 15 Z"),
        ("辺の一部が重なる", square.to_string() + "M 10 0 L 30 0 L 30 12 L 10 12 Z"),
        ("同じ形が 2 つ", square.repeat(2)),
        ("同じ向きの形が中に入る", square.to_string() + "M 5 5 L 15 5 L 15 15 L 5 15 Z"),
        ("逆向きの形と交わる", square.to_string() + "M 10 10 L 10 30 L 30 30 L 30 10 Z"),
        ("1 つの輪郭が自分と交わる", "M 0 0 L 30 0 L 30 8 L 8 8 L 8 24 L 16 24 L 16 -10 L 24 -10 L 24 32 L 0 32 Z".to_string()),
    ];

    for (name, text) in cases {
        assert_clean(name, &outline(&text), 1.0);
    }
}

// 穴（逆向きの輪郭）は残る
#[test]
fn holes_stay_open() {
    let ring = outline("M 0 0 L 30 0 L 30 30 L 0 30 Z M 8 8 L 8 22 L 22 22 L 22 8 Z");
    assert_clean("穴", &ring, 1.0);

    let field = generate(&ring, 1.0, RANGE, false);
    let middle = (field.height / 2 * field.width + field.width / 2) as usize;
    assert_eq!(field.pixels[middle], 0);
}

// 角の外側では、角を作る 2 つの辺のうち遠い方の線までの距離になる。端の丸めの誤差で近い方を選ぶと、
// 辺を延ばした先に線のごみが出る
#[test]
fn edges_do_not_extend_past_corners() {
    let (x0, y0, x1, y1) = (50.0, 597.0, 954.0, 670.0);
    let bar = outline(&format!("M {x0} {y1} L {x1} {y1} L {x1} {y0} L {x0} {y0} Z"));

    for step in 0..40 {
        let scale = GLYPH_SCALE * (1.0 + step as f64 * 0.003);
        let field = generate(&bar, scale, RANGE, true);

        for (index, pixel) in field.pixels.chunks_exact(4).enumerate() {
            let x = (index as u32 % field.width) as f64 + 0.5 + field.left as f64;
            let y = -((index as u32 / field.width) as f64 + 0.5 + field.top as f64);
            let beside = (x0 * scale - x).max(x - x1 * scale);
            let above = (y0 * scale - y).max(y - y1 * scale);

            if beside > 0.0 && above > 0.0 {
                let median = pixel[0].max(pixel[1]).min(pixel[0].min(pixel[1]).max(pixel[2]));
                let distance = (median as f64 / 255.0 - 0.5) * RANGE;
                let expected = -beside.max(above);
                assert!(distance <= expected.max(-RANGE / 2.0) + 0.05, "倍率 {scale}・{index} 番目：{distance} が {expected} と合いません");
            }
        }
    }
}
