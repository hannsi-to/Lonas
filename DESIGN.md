# Lonas 設計メモ

gueiz の処理が複雑化したため、ユーザー API を先に固めてから実装する方針で新規作成したプロジェクト。
ユーザーが使用する関数のサンプルは `examples/test1.rs` を参照。

---

## 1. ユーザー API 概要

### 主要な型

| 型 | 役割 |
|---|---|
| `Object2D` / `Object3D` | 描画単位。頂点・シェーダー・インスタンスを持つ。2D / 3D で別型（§5） |
| `GpuContext` | device / queue / surface、GPU メモリのヒープ管理（§6）、フレーム境界（§9） |
| `DrawManager2D` / `DrawManager3D` | 描画コマンドの蓄積と DrawCall。`Camera` を保持し、`Object*::end` に渡される。いくつでも作成可能 |
| `Camera2D` / `Camera3D` | `DrawManager*` が所有し、`CameraId` で参照する（§5・§11） |
| `ResourceManager` | シェーダーとテクスチャを登録し、`ShaderId` / `TextureId` を返す（§11） |
| `Instance2D` / `Instance3D` | インスタンスごとの変換・色・表示 / 非表示（§11） |
| `Vertex` | 頂点。位置 / 色 / UV / 法線。`Object*::vertex` に渡す（`#[repr(C)]`, `PartialEq`, `Default`、§1 頂点の入力） |

### 呼び出し区分

**毎フレーム必ず呼ばれる関数群**

```rust
gpu.begin_frame();

object.begin();
object.vertex(Vertex::new_position(x, 100.0, 0.0)); // §1 頂点の入力
object.vertex(Vertex::new_position(x, 100.0, 0.0));
object.vertex(Vertex::new_position(x, 300.0, 0.0));
object.index(0);
object.index(1);
object.index(2);
object.end(&mut draw_manager_2d);

other.keep(&mut draw_manager_2d); // 書き直さない Object* は、前に end した時のまま描く（§2 前のフレームのまま描く）

gpu.end_frame(&mut resource_manager, &[
    SurfaceDraw { surface: main_surface, clear_color: Some(color), views: &[DrawView::new(&draw_manager_3d), DrawView::new(&draw_manager_2d)] },
], &mut [&mut draw_manager_3d, &mut draw_manager_2d])?; // デバイスが失われたら Err（§12 デバイスの喪失）
```

**高頻度ではないが、描画中でも呼ばれる関数群**

```rust
object.camera(camera_id);
object.memory_update_type(MemoryUpdateType::Dynamic);
object.shader(shader_id);
object.texture(texture_id);
object.blend(Blend::Alpha);
object.paint_type(PaintType::Fill);
object.layer(1); // Object2D のみ。任意
object.cull_mode(CullMode::Back);
object.uniform(...); // 高頻度で呼んでよい。同値なら無視（§11）
let instance_id = object.add_instance(Instance2D { ... }); // InstanceId を返す（§11）
```

各メソッドは `&mut Self` を返すため、メソッドチェーンも可能。ただし `add_instance` は `InstanceId` を返す（§11）。

### 頂点の入力

**決定：頂点は `Vertex` 構造体で受け取る。`Object2D` / `Object3D` とも `vertex(Vertex)` の 1 つだけを用意する。**

```rust
impl Object2D { // Object3D も同じ
    pub fn vertex(&mut self, vertex: Vertex) -> &mut Self;
}

object.vertex(Vertex::new_position_color(x, y, 0.0, r, g, b, a));
object.vertex(Vertex { x, y, u, v, a: 1.0, ..Default::default() });
```

- 使わない要素は 0.0 にする。`Vertex` の `Default` はすべて 0.0 で、`new_position` / `new_position_color` / `new_position_color_uv` / `new_position_color_uv_normal` も省いた要素を 0.0 にする
- 2D でも z は渡したとおりに使う（位置は `vec3<f32>` のまま送る、§10 頂点の並び方）
- 受け取った値を内部バッファの該当位置と **その場で比較しながら書き込む** 点は変わらない。収集用バッファと GPU 反映済みバッファを二重に持たなくても変更検出ができる（§4 参照）
- 以前の決定（頂点の要素を関数の引数で受け取る `vertex(x, y, z)` / `vertex_color(...)` / `vertex_color_uv(...)` / `vertex_color_uv_normal(...)`、2D は z のない `vertex(x, y)` など）は置き換えた。理由：
  - 関数が要素の組み合わせと 2D / 3D の分だけ増え、引数が最大 12 個の並びになって読みにくい
  - 「`Vertex` を毎フレーム作るのはコストが高い」としていたが、`Vertex` は 48 バイトの `Copy` な値で、引数を 12 個渡すのと手間は変わらない

---

## 2. begin / end のライフサイクル

`begin` / `end` は毎フレーム呼ぶ設計。ただし内部では毎フレーム全てを作り直さない。

### 初回フレーム

1. `begin` : 書き込み位置を先頭に戻す
2. `vertex*` : 頂点を書き込む
3. `end` : `DrawManager*` 経由で `GpuContext` のヒープに領域を確保し（§6）、描画コマンドを `DrawManager*` に積む

### 2 フレーム目以降

1. `begin` : 書き込み位置を先頭に戻す（`Vec` の容量は再利用）
2. `vertex*` : 前フレームの値と比較しながら書き込み、差分があれば dirty
3. `end` : 変更があった場合のみ GPU への転送を要求し、描画コマンドを `DrawManager*` に積む（下記の更新条件）

### begin / end の対応

**決定：`begin` と `end` は、描画する `Object*` ごとに毎フレーム 1 回ずつ対で呼ぶ。**

| 呼び方 | 扱い |
|---|---|
| そのフレームで `begin` を呼ばずに `end` を呼ぶ | `end` で **panic** |
| 同じ `Object*` を 1 フレームに 2 回以上 `end` する | 2 回目の `end` で **panic**。`Object*` の GPU 上の領域は 1 つのため、2 つの内容を同時には描けない。同じ形を何度も描く場合はインスタンスを使う |
| 同じ `Object*` で 1 フレームに 2 回以上 `begin` する | 2 回目の `begin` で **panic** |
| `begin` したが `end` しない | そのフレームは描かない（`end` されなかった `Object*` と同じ。§6 GC） |

- `begin` / `end` を呼んだフレーム番号（§9）を `Object*` が記録し、それと比べて判定する
- フレームの外（`begin_frame` の前 / `end_frame` の後）での `begin` も `begin` の時点で **panic**

**決定：`Object*` は `Object2D::new(&gpu)` / `Object3D::new(&gpu)` で作り、そのときにフレーム番号を受け取る。**

```rust
impl Object2D { // Object3D も同じ
    pub fn new(gpu: &GpuContext) -> Self;
}

let mut rock = Object3D::new(&gpu);

// 毎フレーム
rock.begin();         // フレームの外や、同じフレームで 2 回目なら panic
rock.vertex(...); ...
rock.end(&mut dm3d);  // そのフレームで begin していなければ panic
```

- `new` で `GpuContext` からフレーム番号の `Arc<AtomicU64>`（§9）の複製を受け取り、`Object*` の識別子（`ObjectId`、下の「Object* の識別子」）を配られる
- `begin` は引数を取らないが、受け取ったフレーム番号で判定できる
- 却下案：`Object2D::new()` を引数なしにし、フラグだけで判定する（「`begin` だけして `end` しなかった」次のフレームの `begin` が 2 回目と区別できず、§2 の表どおりに判定できない）
- 動かない物体でも毎フレーム頂点を書く。書いた値は前フレームの値と比べるだけで、変わらなければ転送しない（§1）

### 前のフレームのまま描く：keep

**決定：`Object2D::keep(&mut DrawManager2D)` / `Object3D::keep(&mut DrawManager3D)` で、頂点・インデックス・形の区切りを書き直さずに、このフレームも前に `end` した時のまま描く。**（Aevon の 04d の D-1。書き直さなかった物を描くため）

```rust
rock.keep(&mut dm3d);   // begin → 前と同じ値を書く → end と同じ
```

- `begin` と `end` を続けて呼び、前に `end` した時と同じ値を書いたのと同じ扱い。値は変わらないため、頂点・インデックスは転送しない。描画コマンドは積む
- **GC には使っていると伝える**（`end` と同じ、§6 解放）。`keep` だけを続けても回収されない。回収された後の `keep` は、`end` と同じく確保し直し、CPU 側の写し（§4）からすべてを転送する
- 設定（`shader`・`texture`・`uniform`・インスタンス・`blend` など）を前の `end` の後に変えていれば、`end` と同じく反映する（§2 end 時の更新条件）。`keep` が書き直さないのは頂点・インデックス・形の区切りだけ
- 中で `end` を呼ぶため、`end` の panic（`memory_update_type` を呼んでいない・初回とは別の `DrawManager*` など）はそのまま起きる
- begin / end の対応の表に足す：

| 呼び方 | 扱い |
|---|---|
| そのフレームで `begin` を呼んだ後（`end` の前でも後でも）に `keep` | **panic**。1 フレームに `begin` / `keep` のどちらか 1 回 |
| 同じ `Object*` を 1 フレームに 2 回 `keep` | 2 回目で **panic**（上と同じ） |
| `begin` だけして `end` しなかったフレームの後に `keep` | **panic**。`vertex*` は写しとその場で比べて書き込むため、書きかけの値が写しに混ざっていて前のまま描けない。`begin` から書き直して `end` する |
| 一度も `end` していない `Object*` を `keep` | 何も書かずに `end` したのと同じ（頂点がないため描かない） |

- 却下案：`begin` の後に何も書かずに `end` したら前のまま描く（頂点を全部消す今の動きと区別できない）
- 却下案：前のフレームの頂点を `Object*` の外に写して書き直す（同じ値を書くのと同じ比較と、CPU の写しの複製が要る）

### Object* の識別子

**決定：`Object*` の識別子 `ObjectId` を公開する。`Object2D::id()` / `Object3D::id()` で読み、`HashMap` のキーや比べる値に使える。外からは作れない。**

```rust
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(u64);            // 中の数は crate の外から見えない

impl ObjectId {
    pub fn get(self) -> u64;         // ログや別の言語（Aevon の C# スクリプト）へ渡すための数。この数から ObjectId には戻せない
}
impl Display for ObjectId { .. }     // "Object#12"

impl Object2D { pub fn id(&self) -> ObjectId; }   // Object3D も同じ
impl<I> InstanceId<I> { pub fn object(&self) -> ObjectId; }   // このインスタンスを持つ Object*（§7）
pub trait TextObject { fn id(&self) -> ObjectId; }            // Object*::id と同じ（§13）
```

- `use lonas::lonas::ObjectId` で使う
- **`new` の時に、プロセス全体で 1 つのアトミックな数（`static`）から配る。**別の `GpuContext` の `Object*` とも重ならない（`GpuContext` / `ResourceManager` の識別子と同じ考え方、§11 ID）。`&GpuContext` には依らない
- 配った番号は **使い回さない**。`drop` した `Object*` の番号を、後から作った `Object*` が持つことはない。`u64` のため、使い切ることは考えない
- `drop` するまで変わらない。`begin` / `end` や設定の変更、GC の回収（§6）では変わらない
- 順序（`Ord`）は配った順。後から作った `Object*` ほど大きい
- 外から作れないため、存在しない番号の `ObjectId` は作れない（`get` の数を比べたり保存したりはできる）
- 却下案：中の `u64` を公開する / 数から作る関数を足す（偽の番号・存在しない番号を作れてしまう）
- 却下案：`GpuContext` ごとの数で配る（以前の形。`GpuContext` を 2 つ作ると同じ番号が配られ、`InstanceId` の `owner` の検査もすり抜ける）

### end 時の更新条件

**決定：`end` は次の変化を判定し、必要な転送・確保だけを要求として `DrawManager*` に積む（§6 DrawManager 経由のアクセス）。**どの変化もなければ、転送も確保もせず、描画コマンドだけを積む。

| 変化 | 判定のしかた | `end` で行うこと |
|---|---|---|
| 初回の `end` | 領域が未確保 | すべての領域を確保し、すべてを転送 |
| GC で回収されていた | `DrawManager*` の回収済みの一覧（§6 回収の通知） | 初回と同じ |
| 頂点の値が変わった（数は同じ） | `vertex*` での比較（§4） | 変わった位置の最小〜最大の範囲だけを転送 |
| 頂点の数が変わった | `end` 時の書き込み位置と前の数を比べる | Static は **panic**、Dynamic は確保し直してすべてを転送（§6） |
| インデックスの値が変わった（数は同じ） | `index` での比較 | 変わった位置の最小〜最大の範囲だけを転送 |
| インデックスの数が変わった | 頂点と同じ | 頂点と同じ |
| 自動で作るインデックスの作り直し | `index()` を呼んでいない形がある `Object*` で、`paint_type` が変わった / 頂点の数が変わった / `Fill` で頂点の位置が変わった / 形・穴の区切りが変わった（§10） | インデックスを作り直し、上の 2 行と同じく扱う。Static で数が変わる場合も **panic**（変えたい場合は先に `memory_update_type(Dynamic)` にする旨をメッセージで伝える） |
| `index()` を使う / 使わないが切り替わった | 形ごとに、そのフレームで `index()` が呼ばれたか | インデックスの値・数の変化として扱う |
| 頂点の位置が変わった | 頂点の比較 | 3D は `bounding_sphere`、2D は `bounding_circle` を指定していなければ計算し直す（2D は `culling_2d` が true のときのみ、§10） |
| `memory_update_type` が変わった | 設定の比較（§3） | 新しい側の領域へ移す（§6 確保後の memory_update_type の変更） |
| `shader` が変わった | 設定の比較 | 古いシェーダーの配列の要素を空きに戻し、新しいシェーダーの配列に要素を割り当てて書き込む（`DrawManager*` がその場で割り当てる、§6 uniform の領域）。全インスタンスの `uniform_index` を書き直す |
| `texture` が変わった | 設定の比較 | 全インスタンスの `texture_slot` を書き直す（§11 TextureAtlas） |
| `blend` / `cull_mode` / `camera` / `layer` / `paint_type`（`index()` 使用時）が変わった | 設定の比較 | 転送なし。積む描画コマンドの内容（パイプラインのキー・カメラ・描画順）が変わるだけ |
| uniform の値が変わった | バイト列の比較（§11 uniform） | その `Object*` の要素だけを転送 |
| インスタンスの追加・更新・削除 | `InstanceSlots` の変更の範囲（§7） | 変わったスロットの最小〜最大の範囲だけを転送。容量を超えたら確保し直してすべてを転送 |
| 使っている `CameraId` が無効 | `DrawManager*` の記録と比べる | **panic**（§11） |
| 使っている `ShaderId` / `TextureId` が無効 | `end` では判定できない（`Object*::end` は `ResourceManager` を受け取らない） | `end_frame` で `ResourceManager` と比べて **panic**（§11 登録解除） |

- 判定はすべて `Object*` の中で完結し、`GpuContext` には問い合わせない。GC の回収だけは `DrawManager*` に問い合わせる
- 描画コマンドは変化の有無に関わらず毎フレーム積む（`end_frame` で実行した後に消えるため、§9）
- 転送はすべて staging バッファ経由（§6 転送）
- 頂点・インデックスの変更の範囲は、`vertex*` / `index` で比較したときに、変わった位置の最小と最大を記録して求める（整数 2 つ。インスタンスと同じ方式、§7）
- TAA を使うサーフェスに描く場合、インスタンスの前のフレームの変換（§11 アンチエイリアス）は、転送の前に GPU 上で現在の値を前のフレーム用の領域へコピーして作る（`end_frame` 内）

---

## 3. 変更の遅延反映と同値検知

### 遅延反映

`shader()` / `add_instance()` は即時に GPU リソースへ反映せず、dirty フラグを立てるのみ。
実際の反映は次の `end` でまとめて行う。これにより描画中に呼ばれても安全に扱える。

### 同値時の扱い

`shader()` が毎フレーム呼ばれた場合、**現在の値と同値なら無視する**。
その際、ロガー（`log` クレート）で **警告** を出す（毎フレーム呼ぶ必要がない呼び出しであることをユーザーに知らせるため）。

`add_instance()` は **同値無視の対象外**（§7 参照）。`shader()` は「置き換え」だが `add_instance()` は「追加」であり、
同値のインスタンスを意図的に複数追加するケースがあるため。

### 同値で呼ばれたときの警告の設定

**決定：同値で呼ばれたときに警告を出すかどうかを、`LonasConfig::redundant_call_warning` で指定する。**同値の判定と無視は設定に関係なく常に行う。

- 設定の現在の値は描画に使うため必ず保持しており（§4）、同値の判定はその値と比べるだけで済む。判定のために余分なメモリは要らない
- 警告は開発中に「毎フレーム呼ぶ必要がない呼び出し」に気付くためのもの。リリース時やログを抑えたい場合に切れるようにする
- 却下案：同値検知用のキャッシュを無効にできる設定（`change_detection_cache`）。無効にしても減るメモリがない

### LonasConfig

**決定：`LonasConfig` のすべての項目に既定値を設けない。ユーザーが必ず全項目を指定する。**
`LonasConfig` / `MemoryConfig` / `MemoryCapacity` はいずれも `Default` を実装せず、既定値を埋めるコンストラクタも用意しない（構造体リテラルで全項目を書く）。
アプリごとに適切な値が大きく異なり、ライブラリ側で妥当な既定値を決められないため。

`GpuContext::new(window, width, height, config)` で受け取る（§9）。

```rust
pub struct LonasConfig {
    /// 設定の関数が同値で呼ばれたときに log で警告するか（§3 参照）
    pub redundant_call_warning: bool,
    /// インスタンス数がこのフレーム数だけ連続で増加したら警告する（§7 参照）
    /// None の場合は警告しない
    pub instance_growth_warning_frames: Option<u32>,
    /// 用途ごとのメモリ空間の割り当て量（§6 参照）
    pub memory: MemoryConfig,
    /// staging バッファのチャンクの大きさの上限（バイト、§6 転送）。チャンクの大きさは、64 KiB からここまでの間で、1 フレームに書く量に合わせる
    pub staging_chunk_size: u64,
    /// Dynamic 領域が不足したときの拡張倍率（§6 参照）
    /// 拡張後の容量 = max(現在の容量 × この値, 現在の容量 + 必要なサイズ)
    pub dynamic_growth_factor: f32,
    /// このフレーム数だけ end されなかった Object の領域を回収する（§6 参照）
    pub gc_unused_frames: u32,
    /// Static 領域の穴の合計が Static 領域に対してこの割合（0.0〜1.0）を超えたらコンパクションする（§6 参照）
    pub static_compaction_threshold: f32,
    /// blend() を一度も呼ばなかった Object が使うブレンド（§10 参照）
    pub blend_when_unset: Blend,
    /// layer() を一度も呼ばなかった Object2D が属する層（§10 参照）
    pub layer_when_unset: i32,
    /// cull_mode() を一度も呼ばなかった Object が使う背面カリング（§11 参照）
    pub cull_mode_when_unset: CullMode,
    /// シェーダーに公開するバインドグループ・バインディング番号（§11 参照）
    pub bindings: BindingConfig,
    /// 2D の原点・3D の座標系（§11 参照）
    pub coordinate_system: CoordinateSystemConfig,
    /// 2D で視界の外を省く処理を行うか（§11 参照）
    pub culling_2d: bool,
    /// 各サーフェスの最初のアンチエイリアスの方式（§11 参照）
    /// GpuContext::new と add_surface で作るすべてのサーフェスがこの値で始まる
    /// 実行中は set_anti_aliasing でサーフェスごとに変更できる
    pub initial_anti_aliasing: AntiAliasing,
    /// 使う GPU の API（§8）
    pub backend: Backend,
    /// 使う GPU の選び方（§8 使う GPU の選び方）
    pub power_preference: PowerPreference,
    /// 各サーフェスの最初の Present mode（§8）
    /// 実行中は set_present_mode でサーフェスごとに変更できる
    pub initial_present_mode: PresentMode,
    /// サーフェスの重ね方（§8 サーフェスの重ね方）。すべてのサーフェスで同じ
    pub alpha_mode: AlphaMode,
    /// TAA の細かい値（§11 参照）
    pub taa: TaaConfig,
    /// TextureAtlas の大きさ・レイヤー数など（§11 参照）
    pub texture_atlas: TextureAtlasConfig,
}

pub struct MemoryConfig {
    pub vertex: MemoryCapacity,
    pub index: MemoryCapacity,
    /// インスタンスは常に Dynamic のため、Dynamic の初期量のみ
    pub instance_dynamic_initial_capacity: u64,
    /// uniform の配列（DrawManager × シェーダーごと）の最初の要素数（§6 uniform の領域）
    pub uniform_initial_elements: u32,
}

pub struct MemoryCapacity {
    /// Static 領域の割り当て量（バイト）。超えると panic
    pub static_capacity: u64,
    /// Dynamic 領域の初期の割り当て量（バイト）。不足時のみ拡張
    pub dynamic_initial_capacity: u64,
}
```

値の検査（`GpuContext::new` で行い、不正なら panic）：
- `static_compaction_threshold` が 0.0〜1.0 の範囲外
- `dynamic_growth_factor` が 1.0 以下（拡張しても容量が増えない）
- `staging_chunk_size` が 0、または 4 の倍数でない（`copy_buffer_to_buffer` の制約）
- `BindingConfig` の 2 つの項目が同じ番号（group と binding の組）
- `texture_atlas` の `initial_layers` が 0、または `max_layers` を超える。`mip_level_count` が 0、またはアトラスの大きさから作れる段数を超える
- `taa` の `history_blend_min` / `history_blend_max` が 0.0〜1.0 の範囲外、または min > max
- アダプターの上限による検査（アトラスの大きさなど）は `LonasError::LimitExceeded` を返す


---

## 4. Object 内部構造

**決定：`Object2D` / `Object3D` は共通部分（`ObjectCore`）を内部に持ち、型ごとの違いはインスタンスの型・`end` に渡せる `DrawManager*` の型・型固有の設定のみ。**

```rust
struct ObjectCore<I> { // I = Instance2D / Instance3D
    id: ObjectId,                             // InstanceId に入れる、この Object* の識別子（§7）
    frame: FrameClock,                        // GpuContext と共有するフレーム番号（§9）。new で受け取る

    // 設定。None は未指定で、end の時点で LonasConfig の *_when_unset に解決する（§3）。DrawManager* が値を写して持つ
    shader: Option<ShaderId>,
    texture: Option<TextureId>,               // None ならテクスチャ未指定の画素（§11 TextureAtlas）
    camera: Option<CameraId>,                 // None なら DrawManager の既定カメラ
    blend: Option<Blend>,
    paint_type: Option<PaintType>,
    cull_mode: Option<CullMode>,
    memory_update_type: Option<MemoryUpdateType>, // None のまま end したら panic（§6）
    manager: Option<ManagerId>,               // 初回 end で紐づいた DrawManager

    // 頂点・インデックス。GPU に載っている内容の CPU 側の写し。vertex* / index で比較しながら上書き（§1）
    vertices: Vec<Vertex>,
    vertex_cursor: usize,                     // begin で 0 に戻す書き込み位置
    vertex_dirty: Option<Range<u32>>,         // そのフレームで変わった頂点の最小〜最大（§2）
    positions_changed: bool,                  // 頂点の位置が変わったか（境界・Fill のインデックスの作り直し、§10）
    elements_written: VertexElements,         // 頂点の要素をどこまで書いたか（§10 VertexLayout の警告）
    indices: Vec<u32>,                        // 形ごとに、index() で書いたものか paint_type から生成したものを並べる（§10）
    index_cursor: usize,
    index_dirty: Option<Range<u32>>,          // インデックスも同じ
    explicit_indices: bool,                   // そのフレームで index() を呼んだか（§2・§10）
    generated_for: Option<(PaintType, usize)>, // 最後に自動で作ったインデックスの元（paint_type と頂点数）

    instances: InstanceSlots<I>,              // §7
    texture_changed: bool,                    // テクスチャが変わったら全インスタンスの texture_slot を書き直す
    uniform: Vec<u8>,                         // 前の値（常に保持、§11 uniform）
    uniform_changed: bool,
    uniform_slot: Option<(ShaderId, u32)>,    // uniform の配列の要素。DrawManager が end で割り当てる。None なら要素 0（§6 uniform の領域）

    allocations: Option<Allocations>,         // 頂点 / インデックス / インスタンスの GpuAllocation と確保した数（§6）
    dropped: Option<(DroppedRegions, [SpaceKind; 3])>, // Drop で領域を知らせる先（§6 解放）。初回 end で受け取る
    auto_bounds: [f32; 4],                    // 頂点から求めた境界（中心 xyz と半径）。頂点の位置が変わったフレームでのみ求め直す（§10）

    warned: HashSet<&'static str>,            // 一度だけ出す警告を出したか（§3・§7・§10）
    previous_live_instances: usize,           // 前フレームのインスタンス数と連続増加の回数（§7）
    growth_streak: u32,
    begun_frame: Option<u64>,                 // 最後に begin / end を呼んだフレーム番号（§2）
    ended_frame: Option<u64>,
}

pub struct Object2D {
    core: ObjectCore<Instance2D>,
    layer: Option<i32>,                       // None なら LonasConfig::layer_when_unset
    bounding_circle: Option<(Vector2f, f32)>, // 中心と半径。None なら頂点から自動で計算（culling_2d が true のとき、§10）
}

pub struct Object3D {
    core: ObjectCore<Instance3D>,
    bounding_sphere: Option<(Vector3f, f32)>, // 中心と半径。None なら頂点から自動で計算（§10）
}
```

- `vertex*` は `vertices[vertex_cursor]` と比較して異なれば上書きし dirty を立てる。`vertex_cursor == vertices.len()` なら push。`index` も同じ
- `end` 時に `vertex_cursor != vertices.len()` なら頂点数が変わったので truncate して dirty。インデックスも同じ
- `allocations` が未確保、または GC で回収済み（§6 解放）なら、初回とみなして領域を確保し、すべてを転送する
- `Object*` は GPU リソースの実体を持たない（§6）
- 設定を `Option` で持つことで、「一度も呼ばれていない」と「既定値と同じ値で呼ばれた」を区別できる

## 5. Camera と 2D / 3D

### Camera の保持

**決定：`Camera` は `DrawManager*` が所有する。**`Object*` はカメラを持たない。

- カメラの変更は `draw_manager.camera_mut(id)` 経由で行う。`Arc` / ロック不要
- `Object*::end(&mut DrawManager*)` の時点で `DrawManager*` からカメラを参照できるため、`Object*` 側で持つ必要がない
- カメラの行列（ビュー・プロジェクション）は `DrawManager*` 側で 1 フレームに 1 回だけ GPU へ反映すればよく、`Object*` ごとの更新判定からカメラ変更を外せる

却下案：
- `Arc<Camera>` を各 `Object` が共有 → 不変なのでカメラを動かせない
- `Arc<RwLock<Camera>>` → 動かせるが、描画中のロックとアクセス経路が複雑化する（gueiz の反省点）

### 2D / 3D の共通化方針

- 2D と 3D で **主要な機能は共通化** する（GPU メモリ管理、インスタンスの仕組みなど）。共通化できる部分は可能な限り共通化する
- **DrawCall だけは 2D と 3D で分ける**

### 2D / 3D の型：別型にする

**決定：`DrawManager2D` / `DrawManager3D`、`Object2D` / `Object3D` をそれぞれ別型にする。**

```rust
impl Object2D {
    pub fn end(&mut self, draw_manager: &mut DrawManager2D) -> &mut Self;
}

impl Object3D {
    pub fn end(&mut self, draw_manager: &mut DrawManager3D) -> &mut Self;
}
```

- `Object2D` を `DrawManager3D` に渡すような 2D / 3D の取り違えは **コンパイルエラー** になる
- 内部は `ObjectCore` / `DrawManagerCore` で共通化し、型ごとの差は `end` の引数と DrawCall のみ
- 却下案：`DrawManager<D>` のジェネリクス、`new_2d` / `new_3d` の実行時モード

### DrawManager は複数作成可能

**決定：`DrawManager2D` / `DrawManager3D` はいくつでも作成できる。**

- 各 `DrawManager*` は生成時に `GpuContext` から一意な `ManagerId` を受け取る
- 同じ型の別インスタンス（例：`DrawManager2D` が 2 つ）への取り違えは型では防げないため、実行時に検査する
  - `Object*` は初回 `end` で渡された `DrawManager*` の `ManagerId` を記録し、以降別の `DrawManager*` に渡されたら **panic**

### カメラの指定：CameraId

**決定：`CameraId` は `DrawManager*` ごとに持つ。1 つの `DrawManager*` が複数のカメラを持ち、`Object*` は `CameraId` で使用するカメラを指定する。**

```rust
impl DrawManager2D { // DrawManager3D も同じ（Camera3D を使う）
    pub fn new(gpu: &mut GpuContext, camera: Camera2D, vertex_layout: VertexLayout) -> Self; // 渡したカメラが既定カメラになる（VertexLayout は §10）
    pub fn default_camera_id(&self) -> CameraId;
    pub fn add_camera(&mut self, camera: Camera2D) -> CameraId;
    pub fn remove_camera(&mut self, id: CameraId);
    pub fn camera(&self, id: CameraId) -> &Camera2D;
    pub fn camera_mut(&mut self, id: CameraId) -> &mut Camera2D;
    pub fn vertex_layout(&self) -> VertexLayout; // new で指定した頂点の並び方
}

impl Object2D { // Object3D も同じ
    pub fn camera(&mut self, id: CameraId) -> &mut Self; // 未指定なら既定カメラ
}
```

- `Object*::camera(id)` は `shader()` と同じく「高頻度ではないが描画中でも呼ばれる」区分。指定は保持され、毎フレーム呼ぶ必要はない
- `CameraId` は発行元の `ManagerId` を内部に持つ。別の `DrawManager*` の `CameraId` が使われたら **panic**

---

## 6. GPU メモリ管理

**決定：GPU リソース（頂点バッファ、インスタンスバッファ等）の実体は `GpuContext` に集約し、アプリケーションのヒープのように管理する。**
**`Object*` から `GpuContext` へのアクセスは `DrawManager*` 経由で行う。**

### ヒープとしての管理

- 大きな GPU バッファをまとめて確保し、その中から各 `Object*` に領域を **部分割り当て** する
- `Object*` が持つのは領域を指すハンドル（`GpuAllocation`）のみ
- 2D / 3D で同じヒープ（`GpuContext` が持つ）を使う。ただしメモリ空間は要素の大きさごとに分かれるため、`Instance2D` と `Instance3D` は別の空間になる（§6 用途ごとのメモリ空間）

### Static / Dynamic の区別

**決定：変更がほとんど起こらないものと、毎フレーム変更が行われるもので管理の仕方を分ける。**
`Object*` ごとに「高頻度ではないが描画中でも呼ばれる」区分の `memory_update_type()` で指定する。

```rust
pub enum MemoryUpdateType {
    Static,
    Dynamic,
}

impl Object2D { // Object3D も同じ
    pub fn memory_update_type(&mut self, memory_update_type: MemoryUpdateType) -> &mut Self;
}
```

- **既定値なし。**`memory_update_type()` を一度も呼ばずに `end` した場合は panic。Static / Dynamic で振る舞い（サイズ変更の可否）が大きく異なるため、ユーザーに必ず選ばせる
- **決定（段階 5）：Static 領域の先頭に積めなくても、穴を詰めれば収まる場合は、panic せずに先に詰め直してから確保する**

| | Static | Dynamic |
|---|---|---|
| 割り当て方式 | **スタック方式**（手前から順に積む） | **Free List Allocator** |
| 容量を超えた場合 | **panic**（`Object` を追加し続けてメモリを圧迫するのを防ぐ） | 必要なサイズが容量を超えた場合 **だけ** バッファを拡張 |
| 確保後の編集 | 確保した領域のサイズが **変わらない** 変更のみ可能。増える場合も減る場合も **不可（panic）** | 領域のサイズが変わることを前提とする |

- wgpu のバッファはサイズを変えられないため、Dynamic の拡張は「より大きなバッファを作成 → `copy_buffer_to_buffer` で既存の内容をコピー → 差し替え」で行う

### メモリ空間の配置

**決定：全体のメモリ空間の手前を Static 用、後ろを Dynamic 用にする。**

```
0                       static_capacity                   static_capacity + dynamic_capacity
|------ Static 領域 ------|----------- Dynamic 領域 -----------|
  スタック方式で手前から積む     Free List Allocator
```

- 初期の割り当て量は `LonasConfig` で Static / Dynamic それぞれ指定する（§3）
- Dynamic 領域を拡張する際は、後ろ側だけが伸びるため **Static 領域のオフセットは変わらない**

### 用途ごとのメモリ空間

**決定：頂点 / インデックス / インスタンスの用途ごとに、上記の「Static + Dynamic」のメモリ空間を持つ。**uniform はこのメモリ空間に置かず、別に持つ（§6 uniform の領域）。

**決定（段階 6）：メモリ空間は要素の数を単位に管理し、要素の大きさが違うものは空間を分ける。**頂点は `VertexLayout` ごと、インデックス、`Instance2D`、`Instance3D` の空間を持つ。
- 描画では、頂点の位置を「何番目の頂点か」（`base_vertex`）で、インスタンスを要素の番号（`instances[instance_order[i]]`）で指定する。そのため領域の先頭は要素の大きさの倍数でなければならず、バイト単位の割り当て（4 バイトに揃えるだけ）では満たせない
- `LonasConfig::memory` の容量はバイトのまま。空間ごとに要素の大きさで割って要素の数にする。頂点の空間は、その `VertexLayout` の `DrawManager*` が初めて使ったときに作り、それぞれが設定の容量を持つ（`VertexLayout` を何種類も使うと、その数だけ容量を使う）

| 用途 | Static 領域 | Dynamic 領域 |
|---|---|---|
| 頂点 | あり | あり |
| インデックス | あり | あり |
| インスタンス | **なし**（常に Dynamic） | あり |

- wgpu の `BufferUsages`（`VERTEX` / `INDEX` / `STORAGE` など）を用途ごとに分けられる
- 割り当て量も用途ごとに `LonasConfig` で指定する（§3）

### インスタンスの領域

**決定：インスタンスの領域は、`Object*` の `memory_update_type` に関係なく常に Dynamic 領域を使う。**

- インスタンスは追加・削除で領域のサイズが変わるため（§7）
- これにより Static の `Object*` でも `add_instance` / `remove_instance` が使える（頂点などは Static、インスタンスだけ Dynamic）

### uniform の領域

**決定：uniform は `DrawManager*` × `ShaderId` ごとに 1 本の storage バッファを持ち、その中に配列として置く。要素の番号は `DrawManager*` が `Object*::end` の時点で割り当てる。**

```
DrawManager A × ShaderId X のバッファ: [0][1][2][3]...
DrawManager A × ShaderId Y のバッファ: [0][1]...
DrawManager B × ShaderId X のバッファ: [0][1][2]...
  └ 要素 0 はすべて 0 の予約済みの要素
```

- バッチング（§10）は 1 つの `DrawManager*` の中の、同じシェーダーの `Object*` の間でしか起きない。そのため、1 回の DrawCall で読む uniform は必ず 1 本のバッファに収まる。バッファはシェーダーごとのバインドグループで指定し、パイプラインを切り替えるときに一緒に切り替える
- **要素の番号は `DrawManager*` が持つ空き番号の一覧から、`Object*::end` の時点で割り当てる。**インスタンスに書き込む `uniform_index`（§11 uniform）を `end` の時点で決められる
  - `GpuContext` が割り当てる形では、`Object*` が `GpuContext` に触れないため `end` の時点で番号が分からない
- GPU 上のバッファの実体はこれまでどおり `GpuContext` が持ち、`end_frame` で作る・大きくする。要素が足りなくなったら、より大きなバッファを新しく作り、`copy_buffer_to_buffer` で既存の内容をコピーして差し替える（別のバッファ同士のためコピーは 1 回。増やす量は `dynamic_growth_factor`、最初の要素数は `MemoryConfig::uniform_initial_elements`）
- `Object*` の要素の番号は、バッファを作り直しても変わらない。値が変わったときは、その要素だけを staging バッファ経由で書き込む（§6 転送）
- **要素 0 は予約し、すべて 0 で埋める。**`uniform()` を一度も呼ばなかった `Object*` は要素 0 を指す
- 要素の間隔は WGSL の配列の間隔（stride）。シェーダーから求める（§11 uniform）
- GC（§6 解放）で回収された `Object*` の要素は、回収の通知を受けた `DrawManager*` が空きに戻す（§6 回収の通知）
- 頂点などのメモリ空間（TLSF）には置かないため、uniform に TLSF・オフセットの制約（`min_storage_buffer_offset_alignment`）は関係しない
- 却下案：uniform のメモリ空間に `ShaderId` ごとの配列を TLSF で並べる（配列を大きくするときに同じバッファ内でのコピーになり、`copy_buffer_to_buffer` が使えない。また番号を `end` の時点で決められない）
- 却下案：`ShaderId` ごとに `DrawManager*` をまたいで 1 本にし、番号を共有の割り当て器で配る（割り当て器の同時アクセスにロックかアトミックな空き管理が必要になる）

### 転送：map 済みの staging バッファ

**決定：GPU への転送は、`DrawManager*` が持つ map 済みの staging バッファに `Object*::end` が直接書き込み、`end_frame` で `copy_buffer_to_buffer` によってヒープへコピーする。**

```
Object*::end
  └ 変更があった分を、VertexLayout に合わせて詰めながら staging バッファ（map 済み）へ直接書き込む
GpuContext::end_frame
  └ staging バッファの map を解除 → copy_buffer_to_buffer でヒープの領域へコピー → 描画 → submit
  └ submit 後、使い終わった staging バッファを map_async で map し直す（次以降のフレームで再利用）
```

- `queue.write_buffer` は、呼び出しのたびに wgpu の内部で一時領域を確保する。staging バッファを使い回せば、この確保がなくなり、複数の書き込みを同じチャンクにまとめられる
  - **段階 5 で分かったこと：**wgpu 30 では map したメモリを `&mut [u8]` として直接書けない（書き込み専用の型 `WriteOnly` を経由し、`copy_from_slice` で写す）。`VertexLayout` に合わせて詰める作業用のバイト列（`DrawManager*` が使い回す）から 1 回写すため、CPU でのコピーの回数は `write_buffer` と同じ。速くなるのは一時領域の確保がなくなる分
- `copy_buffer_to_buffer` は queue に積んだ順に実行されるため、前のフレームの描画が読んでいる領域へ書いても競合しない。そのため、書き込み先の領域をフレームごとに切り替えるリングバッファは持たない
- staging バッファは一定の大きさ（`LonasConfig::staging_chunk_size`）の塊（チャンク）に分けて持つ
  - 空いた map 済みのチャンクがなければ、`mapped_at_creation: true` で新しく作る（作った時点で map 済みのため待ちが起きない）
  - `map_async` で map し直したチャンクは、次以降の `end_frame` で完了を確認（`device.poll` で待たずに確認）してから空きに戻す。GPU がまだ読んでいるチャンクに書き込むことはない
  - 1 回の書き込みがチャンクより大きい場合は、その大きさの専用のチャンクを作る
- `DrawManager*` は `DrawManager*::new(&mut gpu, ...)` で device の複製を受け取り、チャンクを自分で作る（wgpu の `Device` は内部で参照を数えているため、複製は安い）
- 却下案：`Object*` ごとのリングバッファ（`MemoryUpdateType::Dynamic { ring_count }`）。転送をコピーで行う限り、前のフレームの描画とは競合しないため効果がない。効果が出るのはヒープのバッファ自体を map して書き込む場合だが、wgpu では頂点などのバッファを map するのに `MAPPABLE_PRIMARY_BUFFERS` が必要で、単体の GPU では GPU から読む速度が落ちる
- 却下案：`DrawManager*` の `Vec<u8>` に書き写し、`end_frame` で `queue.write_buffer` する（呼び出しのたびに wgpu の内部で一時領域を確保する）
- map し直しが終わったチャンクは、`end_frame` の最初と、新しいチャンクを作る前に空きに戻す。GPU が使っている間は別のチャンクに書くため、画面に出す場合は 2〜3 つに落ち着く（段階 5 で確認）
- **決定：チャンクの大きさは、その `DrawManager*` が 1 フレームに書く量に合わせる（64 KiB 〜 `staging_chunk_size`。`staging_chunk_size` が 64 KiB より小さければ、いつもその大きさ）。**少ししか書かない `DrawManager*` が、`staging_chunk_size`（Aevon では 1 MiB）のチャンクを 2〜3 つ持ち続けないようにするため。`staging_chunk_size` は「チャンクの大きさ」から「チャンクの大きさの上限」になった（値の検査は同じ）
  - 1 フレームに書く量の見込みを持つ：前のフレームに書いた量。書く量が減った時は、1 フレームに 1/16 ずつゆっくり減らす（1 フレームだけ少なくても、小さいチャンクに替えない）
  - 新しいチャンクが要る時は、見込み（そのフレームにもう見込みより多く書いていれば、ここまでに書いた量の 2 倍）を 2 のべき乗に切り上げた大きさを求め、空きのうち、それが入る中で最も小さいものを使う。なければその大きさで作る。たくさん書く `DrawManager*` は、今までどおり `staging_chunk_size` のチャンクを使う
  - 大きさの合わないチャンク（一度だけ要った大きいもの・書く量が増える前の小さいもの）は使われなくなり、下の決まりで手放される
- **決定：使わないチャンクを手放す。**
  - `end_frame` の後片付け（§9 の 8）で、`gc_unused_frames`（§3）のフレーム数だけ書き込みに使わなかった空きのチャンクを捨てる。描く量が減った `DrawManager*`・書き直さない（`keep` だけの）`DrawManager*` が、多かった時のチャンクを持ち続けない
  - `end_frame` に渡さない `DrawManager*`（止めた層など）は後片付けが走らないため、`DrawManager*::release_staging_buffers()` で手放す。書き込み中でないチャンク（空き・map し直している途中）をすべて捨てる。いつ呼んでもよく、そのフレームに `end` した `Object*` の書き込み（`end_frame` で使う）は残る。次に書く時は `mapped_at_creation` で作り直すため、待ちは起きない
  - 却下案：`end_frame` に渡されなかった `DrawManager*` のチャンクも自動で捨てる（`GpuContext` は渡されなかった `DrawManager*` に触れられない。`DrawManager*` は使う側が持つ）

### Dynamic の割り当て：TLSF

**決定：Dynamic 領域の Free List Allocator は TLSF（Two-Level Segregated Fit）の考え方で設計する。構造は下記のとおり。**
Blender の Vulkan バックエンドが使う VMA（Vulkan Memory Allocator）の既定アルゴリズムと同じ方式。

#### 選んだ理由

- 確保・解放とも **O(1)**（空き領域の探索がリストの長さに依存しない）。毎フレーム確保・解放が起きる Dynamic 領域に向く
- 近いサイズの空き領域を選ぶ（good-fit）ため断片化しにくい
- 解放時に隣接する空き領域と結合する

#### メタデータは CPU 側に持つ

**段階 6 から、大きさ・位置はすべて要素の数で数える（§6 用途ごとのメモリ空間）。**以下の定数もバイトではなく要素の数として使う。

GPU バッファの中にはブロックのヘッダを書き込めないため、VMA の仮想割り当てと同様に、**ブロック情報はすべて CPU 側に持つ**。
GPU バッファは「オフセットとサイズで区切られた領域」としてのみ扱う。

```rust
struct TlsfAllocator {
    blocks: Vec<Block>,             // ブロックの実体。インデックスで参照する
    unused_block_slots: Vec<u32>,   // 再利用できる blocks のインデックス
    first_level_bitmap: u32,        // 空きブロックがある第 1 レベルのビット
    second_level_bitmaps: [u32; FIRST_LEVEL_COUNT], // 第 1 レベルごとの第 2 レベルのビット
    free_heads: [[Option<u32>; SECOND_LEVEL_COUNT]; FIRST_LEVEL_COUNT], // サイズクラスごとの空きリストの先頭
    last_physical_block: Option<u32>, // 領域の末尾のブロック（拡張時に使う）。容量 0 なら None
    alignment: u64,                 // アラインメント（段階 6 から 1 要素）
}

struct Block {
    offset: u64,
    size: u64,
    is_free: bool,
    prev_physical: Option<u32>,     // メモリ上で手前に隣接するブロック（結合用）
    next_physical: Option<u32>,     // メモリ上で後ろに隣接するブロック（結合用）
    prev_free: Option<u32>,         // 同じサイズクラスの空きリスト（双方向）
    next_free: Option<u32>,
}
```

#### サイズクラス（2 段階の分類）

- 第 1 レベル `fl` = `floor(log2(size)) - 7`（`SMALL_SIZE` 以上の場合）。2 の累乗ごとの大きな区分。`SMALL_SIZE` 未満を `fl = 0` に使うため 7 ずらす
- 第 2 レベル `sl` = 第 1 レベルの範囲を `SECOND_LEVEL_COUNT` 等分した区分。`sl = (size >> (fl - SLI)) - SECOND_LEVEL_COUNT`
- 小さいサイズ（`SMALL_SIZE` 未満）は `fl = 0` にまとめ、線形に等分する（VMA と同様）
- 各サイズクラスに空きブロックの双方向リストを持ち、空きがあるかをビットマップで管理する

| 定数 | 値 | 意味 |
|---|---|---|
| `SLI` | 5（`SECOND_LEVEL_COUNT` = 32） | VMA と同じ。サイズクラス内の無駄は最大約 1/32（約 3%） |
| `SMALL_SIZE` | 256 | これ未満は線形に分類 |
| `FIRST_LEVEL_COUNT` | 32 | 2^39 要素未満のブロックを扱える |
| `MIN_BLOCK_SIZE` | 16 | 分割した残りがこれ未満なら分割せず、確保したブロックに含める |

#### 確保

1. サイズをアラインメント（1 要素）の倍数に切り上げる。バイトに直したときの 4 バイトの制約は、頂点・インデックス・インスタンスの要素の大きさがどれも 4 の倍数であることで満たす
2. サイズを **次のサイズクラスの境界まで切り上げて** `fl` / `sl` を求める。これにより、見つかったクラスのブロックは必ず要求サイズ以上になる（リストを探索しない）
3. `second_level_bitmaps[fl]` の `sl` 以上のビットから最下位ビットを探す（`trailing_zeros`）。なければ `first_level_bitmap` の `fl + 1` 以上から探す
4. 見つかったブロックを空きリストから外す
5. 残りが最小ブロックサイズ以上なら分割し、残りを空きリストへ入れる
6. どのクラスにも空きがなければ **Dynamic 領域を拡張**（下記）してから再試行

#### 解放

1. ブロックを空きにする
2. `prev_physical` / `next_physical` が空きなら、それらを空きリストから外して結合する
3. 結合後のブロックを該当するサイズクラスの空きリストへ入れ、ビットマップを更新する

#### Dynamic 領域の拡張

- Dynamic 領域はメモリ空間の **末尾** にあるため（§6 メモリ空間の配置）、拡張は末尾に空きブロックを足すだけで済む
  - `last_physical_block` が空きなら、そのブロックを伸ばす
  - そうでなければ、追加分を新しい空きブロックとして末尾につなぐ
- 拡張後の容量は `max(現在の容量 × LonasConfig::dynamic_growth_factor, 現在の容量 + 必要なサイズ)`（§3）。拡張の回数を減らすため倍率で伸ばし、1 回の要求が大きい場合でも必ず足りるようにする
- GPU バッファの作り直しとコピーは前述のとおり（Static 領域のオフセットは変わらない）

#### サイズ変更

- サイズが変わった場合は「新しいブロックを確保 → 新しいデータを staging バッファから書き込む（§6 転送）→ 古いブロックを解放」の順で行う
  - サイズ変更は新しいデータの書き込みを伴うため、古いブロックから GPU 上でコピーする必要はない（`Object*` が CPU 側に頂点を持っている、§4）
  - 古いブロックを同じフレームで別の `Object*` に再利用しても、コピーは queue に積んだ順に実行されるため、前のフレームの描画とは競合しない

### 確保後の memory_update_type の変更

**決定：初期化後（初回 `end` で領域を確保した後）に `memory_update_type()` が呼ばれた場合、新しい側の領域へ内容をコピーする。**

- Static → Dynamic：Dynamic 領域に確保して書き込み、Static 側の領域は不要になる
- Dynamic → Static：Static 領域のスタックに積んで書き込み、Dynamic 側の領域をフリーリストへ返す
- **決定：書き込みは `Object*` が CPU 側に持っているデータ（§4）から行う。**Static と Dynamic は同じバッファ内にあり GPU 上で直接コピーできないが、CPU 側のデータを staging バッファ経由で書き込めば（§6 転送）、ヒープ内でのコピーも一時バッファも不要。Dynamic のサイズ変更時と同じ処理になる
- インスタンスは常に Dynamic のため（§6 インスタンスの領域）、この移動の対象外

### Static 領域のコンパクション

**決定：Static 領域の途中が不要になった場合（GC での回収、Static → Dynamic への変更）、Static 領域を詰め直す。**

- 不要になった領域がスタックの一番上なら、スタックの先頭を下げるだけでよい（コンパクション不要）
- 途中に穴ができた場合は、それより上の領域を手前へ詰める
- **タイミングはしきい値方式**：穴の合計が Static 領域に対して `LonasConfig::static_compaction_threshold`（割合）を超えたときだけ行う（§3）。それまでは穴を残したまま使う
- 各領域の実際のオフセットは `GpuContext` 側の対応表で持つため、詰め直しても `Object*` のハンドル（`GpuAllocation`）は変わらない
- 詰め直しは `end_frame` 内で描画コマンドの実行より前に行う。GPU のコマンドは queue に積んだ順に実行されるため、前のフレームの描画と競合しない
- **決定：コピーは一時バッファを経由し、移す部分だけをコピーする。**wgpu の `copy_buffer_to_buffer` は同じバッファ内でのコピーができないため
  1. 穴より上の移す部分を一時バッファへコピー
  2. 一時バッファから元のバッファの穴の位置へコピー
  - 一時バッファは使い回し、移す量が一時バッファの容量を超えた場合だけ作り直す
  - Dynamic 領域はコピーしない
  - 却下案：新しいバッファへ全体をコピーして差し替える（Dynamic 部分まで毎回コピーし、作業中にメモリが一時的に 2 倍必要になる）

### 解放：Drop の知らせと GC 方式

**決定（通しレビュー）：`Object*` を捨てたときは、`Drop` で `DrawManager*` に知らせ、次の `end_frame` で解放する。**

- `Object*` は `GpuContext` への参照を持たないため、`Drop` で直接は解放できない。そこで初回の `end` で `DrawManager*` から「捨てた領域を入れる箱」（`Arc<Mutex<Vec<(SpaceKind, GpuAllocation)>>>`）を受け取り、`Drop` で自分の頂点 / インデックス / インスタンスの領域を入れる
- `end_frame` の後片付け（§9 の 8）で、渡された `DrawManager*` の箱から取り出し、ヒープの領域と uniform の要素を解放する。そのフレームの描画の後のため、同じフレームで `end` してから捨てても問題ない
- GC で回収済みの領域なら、回収済みの一覧から消すだけにする（二重に解放しない）。これにより回収済みの一覧が増え続けない
- ロックに触れるのは `Drop` と `end_frame` だけで、毎フレームの `end` はロックしない
- 一度も `end` していない `Object*` は領域を持たないため、何もしない

**決定：一定フレーム `end` されなかった `Object*` の領域を回収する。**

- 捨てずに使わなくなった `Object*`（`end` を呼ばなくなっただけ）の領域を取り戻すため。`keep`（§2 前のフレームのまま描く）も `end` と同じく使っているに数える。`GpuContext` が各領域の最終 `end` フレームを記録し、`end_frame` で期限切れの領域を回収する
- 回収までのフレーム数は `LonasConfig` で指定する（§3）
- 回収された `Object*` が再び `end` された場合は、初回と同じく領域を確保し直す
- 回収は `Object*` 単位で行い、その `Object*` の頂点 / インデックス / インスタンスの領域と uniform の要素をまとめて回収する
- 回収するのは、そのフレームの `end_frame` に渡された `DrawManager*` の領域だけにする。渡されていない `DrawManager*`（一時的に描かないレイヤーなど）には回収を知らせられず、戻ってきたフレームで `Object*` が回収済みのハンドルのまま `end` して描こうとするため。Drop の知らせ（上）も渡されたときにだけ処理するのと揃う

#### 回収の通知

**決定：回収したことは、`DrawManager*` を経由して `Object*` に知らせる。**

`Object*` は頂点が変わらなければ転送しないため、回収されたことを知らないと、中身のない領域を描いてしまう。

- ハンドル（`GpuAllocation`）には発行元の `ManagerId` が入っている。`GpuContext` は回収したハンドルを `ManagerId` ごとに溜めておき、その `DrawManager*` が `end_frame` に渡されたときに渡す
- `Object*::end` は、自分のハンドルが回収済みかを `DrawManager*` に問い合わせる。回収済みなら初回と同じく確保し直し、CPU 側の写し（§4）からすべてを転送する
- `DrawManager*` は、回収済みのハンドルが再び `end` されるか、その `Object*` が捨てられる（`Drop` の知らせ）まで、回収済みの一覧を持つ
- 却下案：ハンドルに世代を持たせ、`Arc` で共有する表で判定する（同時アクセスのためにロックかアトミックの配列が必要になる）

### DrawManager 経由のアクセス

`gpu.end_frame(..., &mut [&mut dm])` で `GpuContext` を可変借用するため、`DrawManager*` が `&mut GpuContext` を保持し続けることはできない。
そこで `Object*::end` は確保・転送・解放を **要求として `DrawManager*` に積み**、`GpuContext::end_frame` でまとめて実行する。

```
Object*::end
  └ DrawManager* に「領域確保 / 転送 / 描画」の要求を積む
GpuContext::end_frame
  └ 各 DrawManager* の要求を処理：ヒープから確保 → staging バッファからコピー（§6 転送）→ DrawCall
```

- ハンドル（`GpuAllocation`）は `DrawManager*` が `ManagerId` + 連番で即座に発行し、実際のヒープ上の位置との対応は `GpuContext` が持つ
- 転送が `end_frame` にまとまるため、複数 `Object*` の転送を 1 回の書き込みにまとめやすい
- `Arc` / ロックを使わずに済む

**決定：要求は列挙型で積み、転送するデータは `DrawManager*` が持つ map 済みの staging バッファに直接書き込む（§6 転送）。**

```rust
enum HeapRequest {
    Allocate   { handle: GpuAllocation, space: SpaceKind, count: u64, update: MemoryUpdateType }, // count は要素の数
    // 大きさや memory_update_type が変わった。中身は Write で書き直す（段階 5 で追加）
    Reallocate { handle: GpuAllocation, space: SpaceKind, count: u64, update: MemoryUpdateType },
    Write      { handle: GpuAllocation, space: SpaceKind, offset: u64, chunk: u32, range: Range<u64> }, // staging バッファのチャンクと範囲
    WriteUniform { shader: ShaderId, slot: u32, chunk: u32, range: Range<u64> }, // uniform の要素（§6 uniform の領域）
}

struct DrawManagerCore {
    staging: StagingBelt,            // map 済みのチャンクの集まり（§6 転送）
    heap_requests: Vec<HeapRequest>,
    draw_commands: Vec<DrawCommand>,
    reclaimed: HashSet<GpuAllocation>, // GC で回収されたハンドル（§6 回収の通知）
    dropped: DroppedRegions,         // 捨てられた Object* の領域（§6 解放：Drop の知らせ）
    touched: Vec<(SpaceKind, GpuAllocation)>, // そのフレームで end された Object* の領域。描かないフレームでも GC に回収されないように知らせる（段階 5 で追加）
    uniform_slots: HashMap<ShaderId, UniformSlots>, // シェーダーごとの uniform の要素の空き番号（§6 uniform の領域）
    uniform_owners: HashMap<GpuAllocation, (ShaderId, u32)>, // 回収・Drop のときに uniform の要素を空きに戻すため、インスタンスの領域のハンドルから引く
}
```

- `MemorySpace` は頂点 / インデックス / インスタンス（§6 用途ごとのメモリ空間）。uniform は `WriteUniform` で書き、`end_frame` で必要な要素数までバッファを作る・大きくする
- `Object*::end` は変更があったときだけ、`VertexLayout`（§10）に合わせて詰めながら staging バッファへ書き込み、その範囲を `Write` に入れる。変更がなければ何も書かない
- **決定（通しレビュー）：`Write` は 1 つずつ `copy_buffer_to_buffer` にし、まとめない。**staging バッファへの書き込み位置は map の制約で 8 バイト境界に揃えるため、コピー元が連続することが少なく、まとめてもほとんど効かない
- 却下案：要求に `Object*` のデータへの参照を持たせる（`end_frame` まで `Object*` を借用し続けることになり、`begin` で `Object*` を書き換える使い方と両立しない）

---

## 7. インスタンス API

インスタンスの追加・更新・削除は **毎フレーム呼ばれるとは限らないが、高頻度の更新に対応できる** ようにする。

```rust
// 決定（§11）
impl Object2D { // Object3D も同じ（Instance3D を受け取る）
    pub fn add_instance(&mut self, instance: Instance2D) -> InstanceId<Instance2D>;
    pub fn update_instance(&mut self, id: InstanceId<Instance2D>, instance: Instance2D);
    pub fn remove_instance(&mut self, id: InstanceId<Instance2D>);
}
```

### add_instance の同値の扱い

**決定：`add_instance()` は同値でも無視せず、常に追加して新しい `InstanceId` を返す。**

同値のインスタンスを意図的に複数追加するケースがあるため：
- 同じ位置から同一フレームに複数生成し、その後 `update_instance` で個別に動かす（弾、パーティクル）
- `Instance::default()` で先に確保し、後から値を設定する（プール、レベル読み込み）
- 加算合成で意図的に重ねる
- 将来 `Instance` に項目が増えても「同値で追加 → 後から変更」の流れは残る

### 誤用（毎フレーム add_instance）の検知

描画ループ内で毎フレーム `add_instance()` を呼び続ける誤用は、値の比較ではなく
**インスタンス数が増え続けていること** で検知し、`log` で警告する。

- `end` 時にインスタンス数を前フレームと比較し、連続して増加したフレーム数を数える
- `LonasConfig::instance_growth_warning_frames`で指定したフレーム数だけ連続で増加したら **一度だけ** 警告する。`None` で警告を無効化（§3 参照）
- 必要な状態は「前フレームのインスタンス数」と「連続増加カウンタ」のみで、`redundant_call_warning` の設定に依存しない

### 高頻度更新への対応

**決定：インスタンスはスロットの配列で持ち、削除したスロットは非表示にして再利用する。インスタンスは移動しない。**

```rust
pub struct InstanceId<I> {         // I = Instance2D / Instance3D
    slot: u32,
    generation: u32,
    owner: ObjectId,                  // 発行元の Object* の識別子。別の Object* の InstanceId を検知する（§11）。object() で読める（§2 Object* の識別子）
    _marker: PhantomData<fn() -> I>,  // I の性質によらず Copy / Send にするため fn() -> I
}

struct InstanceSlots<I> {
    slots: Vec<I>,                  // GPU に送るインスタンスの CPU 側の写し
    generations: Vec<u32>,          // スロットごとの世代。削除のたびに増やす
    free_slots: Vec<u32>,           // 空いているスロット
    dirty_range: Option<Range<u32>>, // そのフレームで変わったスロットの最小〜最大
}
```

- `add_instance` は空いているスロットがあれば再利用し、なければ末尾に追加する
- `remove_instance` はそのスロットに `Visibility::Hidden` を書き込み、空きに戻す。穴は Compute Shader が非表示として省く（§10）ため、描画には影響しない
- スロットの位置が変わらないため、`InstanceId` から位置への対応表は不要。TAA の前のフレームの変換（§11）もずれない
- 末尾のスロットが空いた場合は切り詰める。途中の穴を詰め直すことはしない（`InstanceId` の位置が変わってしまうため）
- 世代が合わない `InstanceId`（削除済み）を `update_instance` / `remove_instance` に渡した場合は panic（§11）
- 転送は、そのフレームで変わったスロットの最小〜最大の範囲を 1 回で行う
- インスタンスの領域は §6 の Dynamic 領域に、容量に余裕を持たせて確保し、超過時のみ再確保する
- 却下案：`swap_remove` で常に詰める（GPU が読む量は最小になるが、`InstanceId` から位置への対応表が必要で、移動のたびに TAA の前のフレームの変換も動かす必要がある）

---

## 8. 描画バックエンド

**決定：gueiz と同じ方式をとる。**

- `wgpu` を使用（gueiz は wgpu 30）
- 頂点データの変換は `bytemuck`、ログは `log`
- バックエンド選択は gueiz の `renderer.rs` と同様に `Auto / Vulkan / DirectX12 / Metal / OpenGl` から指定可能にする
- Present mode も gueiz の `SurfacePresentMode` と同様に指定可能にする
- **決定：バックエンドは `LonasConfig::backend` で指定する。Present mode はサーフェスごとの値とし、最初の値を `LonasConfig::initial_present_mode`、以降は `set_present_mode` で変更する。**

```rust
pub enum Backend {
    Auto, // wgpu が環境に合わせて選ぶ
    Vulkan,
    DirectX12,
    Metal,
    OpenGl,
}

pub enum PresentMode {
    AutoVsync,   // 垂直同期あり。使えるものを Lonas が選ぶ（FifoRelaxed → Fifo）
    AutoNoVsync, // 垂直同期なし。使えるものを Lonas が選ぶ（Immediate → Mailbox → Fifo）
    Fifo,
    FifoRelaxed,
    Mailbox,
    Immediate,
}

impl GpuContext {
    pub fn set_present_mode(&mut self, surface: SurfaceId, mode: PresentMode) -> Result<(), LonasError>;
}
```

  - バックエンドは `GpuContext` 全体で 1 つのため設定に置く。Present mode はサーフェスごとに作るため、アンチエイリアス（§11）と同じ形にする。設定画面で垂直同期を切り替えるような使い方に対応できる
  - 指定したバックエンドのアダプターがなければ `Err(AdapterNotFound)`。`Fifo` 以外の Present mode にサーフェスが対応していなければ `Err(UnsupportedPresentMode)`（`Auto*` は必ず何かを選べるため `Err` にならない）
  - `set_present_mode` の反映は次の `begin_frame`（サーフェスの設定し直し）
  - 却下案：Present mode も設定に固定する（垂直同期を切り替えるのに `GpuContext` の作り直しが必要になる）
- **決定：WebGPU 環境は対象としない。**Compute Shader の有無などの環境の分岐は、ネイティブのバックエンド（Vulkan / DirectX12 / Metal / OpenGL）の間でのみ考える
- **決定：頂点シェーダーで storage バッファを読めない環境（OpenGL ES 3.0、OpenGL 4.3 未満など）は対象としない。**
  - インスタンス（§11 Instance）・インスタンス番号のリスト（§10）・uniform（§11 uniform）をすべて storage バッファで渡し、ユーザーのシェーダーを環境によらず 1 つにするため
  - wgpu の `DownlevelFlags::VERTEX_STORAGE` が使えることを条件とし、使えないアダプターでは `GpuContext::new` が `Err(UnsupportedAdapter)` を返す（環境に起因、§11 エラーの方針）
  - 対象となるのは Vulkan / DirectX12 / Metal / OpenGL 4.3 以上
- **決定：Compute Shader も必須とする。**
  - 頂点シェーダーで storage バッファを読める環境は、実際にはすべて Compute Shader も使える。Compute Shader がない場合の道（CPU による並べ替え）は通る環境がないため持たない
  - wgpu の `DownlevelFlags::COMPUTE_SHADERS` / `INDIRECT_EXECUTION` と `Features::INDIRECT_FIRST_INSTANCE`（間接描画で 0 以外の `first_instance` を使う、§10 DrawCall の単位）が使えることを条件とし、使えないアダプターでは `GpuContext::new` が `Err(UnsupportedAdapter)` を返す
  - 視界の外を省く処理と奥行きの並べ替えは常に GPU で行う（§10 描画順）。CPU が決めるのは、パイプラインをまたぐ半透明の順番だけ
- **決定：使う wgpu のバージョンで `MULTI_DRAW_INDIRECT` が使えない環境は対象としない。**
  - バッチング（§10）は常に `multi_draw_indexed_indirect` で行い、`Object*` ごとに描画を呼ぶ道は持たない
  - **wgpu 30 では `MULTI_DRAW_INDIRECT` という機能はない。**`multi_draw_indexed_indirect` は `DownlevelFlags::INDIRECT_EXECUTION` があれば使え、使えない環境では wgpu が内部で代わりに処理する。そのため判定は `INDIRECT_EXECUTION` に含まれる（段階 4 で確認）
  - 却下案：インスタンスを頂点バッファ（インスタンス単位）で渡す道を別に用意する（環境ごとにユーザーのシェーダーを書き分ける必要があり、§10 の「シェーダーを 1 つにする」決定と衝突する）

### サーフェスの重ね方

**決定：サーフェスの色を OS の合成器がどう重ねるかを `LonasConfig::alpha_mode` で指定する。透明に塗ったところを透かすには `Opaque` 以外を選ぶ。**

```rust
pub enum AlphaMode {
    Opaque,         // 透かさない。すべての環境で使える
    Transparent,    // 透かす。使えるものを Lonas が選ぶ（PreMultiplied → PostMultiplied）
    PreMultiplied,  // 色はアルファを掛けた値として重ねる
    PostMultiplied, // 合成器がアルファを掛けて重ねる
}
```

- 透かせる重ね方は環境ごとに違う。DirectX 12 / Vulkan（Windows）は `PreMultiplied`、Metal は `PostMultiplied` しか名乗らない。環境ごとに書き分けずに済むよう `Transparent` を置く
- サーフェスが対応していなければ `Err(UnsupportedAlphaMode)`（`Opaque` は必ず使えるため `Err` にならない）
- **DirectX 12 は HWND から作った描画先だと `Opaque` しか使えない。**`Opaque` 以外のときは、wgpu の `Dx12SwapchainKind::DxgiFromVisual`（DirectComposition の Visual から描画先を作る）を使う。RenderDoc で見られなくなるため、`Opaque` のときは使わない
- Visual を使うかはインスタンスを作るときに決まり、サーフェスごとには変えられない。そのため Present mode と違ってサーフェスごとの値にせず、設定に固定する
- `Blend::Alpha` で透明にクリアした上に描くと、描画先の色はアルファを掛けた値になる。`PreMultiplied` ならそのまま正しく透ける
- 却下案：サーフェスごとに `set_alpha_mode` で変える（DirectX 12 の Visual の切り替えはインスタンスの作り直しになり、サーフェスごとにはできない）

### 使う GPU の選び方

**決定：GPU が何枚かある環境（ノート PC の内蔵と外付けなど）で、どれを使うかを `LonasConfig::power_preference` で指定する。**wgpu の型は出さず、Lonas の型にする。

```rust
pub enum PowerPreference {
    Auto,            // 電力を考えずに選ぶ（wgpu の PowerPreference::None）
    LowPower,        // 電力の少ない物（多くは内蔵の GPU）を先に選ぶ
    HighPerformance, // 速い物（多くは外付けの GPU）を先に選ぶ
}

impl GpuContext {
    pub fn adapter_name(&self) -> String; // 使っている GPU の名前（ドライバーが名乗るもの）
    pub fn backend(&self) -> Backend;     // 実際に選ばれた API（Auto は返さない）
}
```

- **`Auto` は wgpu の `None` にする。**電力で並べ替えず、wgpu が見つけた順の最初の物を使う。多くの環境で、OS やドライバーが既定にしている物（DirectX 12 では DXGI の並びの最初。多くは画面のつながった GPU）になる
  - 却下案：`Auto` を今までと同じ `HighPerformance` にする（「自動」と「高性能」が同じになり、使う側が 3 つを並べる意味がなくなる）
- `GpuContext::new` の時に決まる。実行中には変えられない（変えるには `GpuContext` を作り直す）。アダプターを選び直すと、デバイス・ヒープ・パイプラインなどすべてを作り直すことになるため
- 選び方に合う物が `compatible_surface`（最初のサーフェス）を描けなければ、次の候補を使う（wgpu の動き）。そのため指定は「先に選ぶ」であって、必ずその種類になるとは限らない。実際に選ばれた物は `adapter_name()` / `backend()` で読む（設定の画面に「今使っている物」を出す用途）
- この項目を足す前の Lonas は `HighPerformance` に決め打ちしていた。同じ動きにするには `HighPerformance` を渡す

### ウィンドウとイベントループ

**決定：ウィンドウとイベントループは Lonas が持たない。`winit` などの外部ライブラリ（ユーザー側）が所有する。**

- Lonas は描画先として `raw-window-handle` の `HasWindowHandle + HasDisplayHandle` を受け取り、wgpu の Surface を作る
- 特定のウィンドウライブラリに依存しないため、`winit` 以外（SDL など）でも使える
- イベントループはユーザーが回し、その中で `begin_frame` / `end_frame`（§9）を呼ぶ
- リサイズはユーザーがイベントを受けて `GpuContext::resize(surface, width, height)` で通知する（§9）

---

## 9. フレーム境界

### 必要性

`Object*::end` は描画コマンドを **積むだけ** のため、それを GPU で実行して画面に出す処理を 1 フレームに 1 回どこかで行う必要がある。

- 描画先の取得（`surface.get_current_texture()`）
- 全 `Object*` の `end` 後に描画順を決める（`DrawManager*` の順、シェーダー単位のまとめ）
- カメラ行列の転送など、フレームに 1 回だけ行う処理
- `queue.submit()` と `present()`
- リサイズや最小化で描画先が取得できない場合のフレームスキップ

### 決定：ユーザーが明示的に呼ぶ

- 却下案：ライブラリが `draw_loop` の前後で暗黙に管理 / クロージャ形式（`frame(|dm| { ... })`）

### 決定：フレーム境界は GpuContext が持つ

描画先の取得と `present` は 1 フレームに 1 回しかできないため、各 `DrawManager*` にフレーム境界を持たせることはできない。
共有の **`GpuContext`** がフレーム境界を持つ。

```rust
impl GpuContext {
    // 最初のサーフェスと設定を受け取り、そのサーフェスの SurfaceId も返す（§11 複数ウィンドウ）
    // 環境に起因するエラーは Result、config の値が不正なら panic（§3）
    // window は GpuContext が持ち続けるため、所有権ごと渡す（winit なら Arc<Window>）
    pub fn new(
        window: impl HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        width: u32,
        height: u32,
        config: LonasConfig,
    ) -> Result<(Self, SurfaceId), LonasError>;
    pub fn add_surface(
        &mut self,
        window: impl HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        width: u32,
        height: u32,
    ) -> Result<SurfaceId, LonasError>;
    pub fn remove_surface(&mut self, surface: SurfaceId); // §11 複数ウィンドウ
    pub fn resize(&mut self, surface: SurfaceId, width: u32, height: u32);
    pub fn surface_size(&self, surface: SurfaceId) -> Vector2f; // resize で通知された大きさ（ピクセル）。描く解像度の倍率によらない
    pub fn set_render_scale(&mut self, surface: SurfaceId, scale: f32); // §11 描く解像度
    pub fn render_scale(&self, surface: SurfaceId) -> f32;
    pub fn adapter_name(&self) -> String; // §8 使う GPU の選び方
    pub fn backend(&self) -> Backend;
    pub fn begin_frame(&mut self);
    // デバイスが失われたら Err(DeviceLost)（§12 デバイスの喪失）
    // draw_managers には、そのフレームで使う DrawManager* を 1 回ずつ渡す。surfaces はそれを DrawView で指す（§11 複数ウィンドウ）
    pub fn end_frame(
        &mut self,
        resource_manager: &mut ResourceManager,
        surfaces: &[SurfaceDraw<'_>],
        draw_managers: &mut [&mut dyn DrawManager],
    ) -> Result<(), LonasError>;
}

pub struct SurfaceDraw<'a> {
    pub surface: SurfaceId,
    pub clear_color: Option<Color>, // None ならクリアしない（§10）
    pub views: &'a [DrawView],      // 渡した順に描画する（§11 同じ DrawManager* を複数のサーフェスに描く）
}
```

```rust
gpu.begin_frame();

object_3d.end(&mut draw_manager_3d);
object_ui.end(&mut draw_manager_2d);

// サーフェスごとに、views を渡した順に描画する（3D → 2D）
gpu.end_frame(&mut resource_manager, &[
    SurfaceDraw { surface: main_surface, clear_color: Some(color), views: &[DrawView::new(&draw_manager_3d), DrawView::new(&draw_manager_2d)] },
], &mut [&mut draw_manager_3d, &mut draw_manager_2d])?; // デバイスが失われたら Err（§12 デバイスの喪失）
```

- **決定：`new` / `add_surface` は、ウィンドウの最初の大きさ（ピクセル）を受け取る。**`raw-window-handle` からは大きさが分からず、サーフェスの設定に必要なため。以降の変化は `resize` で知らせる（段階 4 で決定）
- **決定：ウィンドウは `Send + Sync + 'static` の値として所有権ごと受け取る。**wgpu のサーフェスはウィンドウより長く生きてはならないため、`GpuContext` が持ち続ける（winit なら `Arc<Window>` を複製して渡す）（段階 4 で決定）
  - OpenGL のバックエンドで、表示（ディスプレイ）の情報が要る環境には未対応。必要になったら `new` で表示の情報も受け取る
- `DrawManager` は `DrawManager2D` / `DrawManager3D` が実装するトレイト。`end_frame` に 2D / 3D を混ぜて渡すために使う
- **決定：`DrawManager*` は `draw_managers` に 1 回ずつ渡し、`SurfaceDraw` は借用を持たない `DrawView` でそれを指す。**同じ `DrawManager*` を複数のサーフェスに描けるようにするため（§11 同じ DrawManager* を複数のサーフェスに描く）
  - `surfaces` を `draw_managers` より前の引数にする。`DrawView` は値なので、引数の中で `dm.view()` を呼んでから、次の引数で `&mut dm` を作れる
  - 却下案（以前の形）：`SurfaceDraw { draw_managers: &mut [&mut dyn DrawManager] }`（同じ `DrawManager*` を 2 つのサーフェスに渡すと `&mut` が 2 つになり、コンパイルエラーになる）

| 関数 | 処理 |
|---|---|
| `GpuContext::begin_frame` | フレームの開始（フレーム番号を進める）。描画先の取得は行わない |
| `GpuContext::end_frame` | 下記の順で処理する |

`end_frame` の処理の順：

1. **前のフレームの後片付け**：map し直しが完了した staging バッファのチャンクを、各 `DrawManager*` の空きに戻す（§6 転送）
2. **リソースの反映**：`ResourceManager` の未反映の登録・解除を GPU に反映する（シェーダーの作成、アトラスへの配置・転送・ミップマップ、解除したものとそのパイプラインの破棄、§11）。ミップマップなどの GPU の命令は、このフレームの encoder に記録し、7 の `submit` で一緒に送る（§11 ミップマップ）
3. **ヒープの処理**（渡された全 `DrawManager*` をまとめて 1 回）：
   1. 各 `DrawManager*` の staging バッファの map を解除する
   2. `HeapRequest` を処理する：確保・確保し直し（必要なら Dynamic 領域の拡張）→ Static 領域のコンパクション（しきい値を超えた場合、§6）。解放は要求ではなく、8 の後片付けで行う
   3. TAA のサーフェスがあれば、インスタンスのメモリ空間の現在の値を、まるごと前のフレーム用のバッファへコピーする（§2）。TAA のサーフェスがなければ前のフレーム用のバッファを捨てる
   4. staging バッファからヒープへコピーする（`copy_buffer_to_buffer`、§6 転送）
4. **uniform**（`DrawManager*` ごとに 1 回）：uniform のバッファを作る・大きくして値を書き込む（§6 uniform の領域）
5. **カメラと Compute**（`DrawView` ごと。つまりサーフェス × `DrawManager*` ごと）：`DrawView` で差し替えたカメラと切り取り（§11）、そのサーフェスの大きさから行列を計算して転送する（TAA のジッターを含む、§11 Camera）。視界の外・非表示のインスタンスを省き、並べ替え、インスタンス番号のリストと描画の引数を書き込む（§10）
6. **描画**（渡されたサーフェスごと）：描画先の取得（取得できなければ飛ばす、§9 リサイズとフレームスキップ）→ 大きさ・方式が変わっていれば（手放していれば、§11 描かないサーフェスの絵を手放す）深度バッファなどの描画先を作り直す → `DrawView` ごとに RenderPass で実行（MSAA の resolve は最後のパスだけ、§11 段階 8 の実装で決めた細部）→ アンチエイリアスの後処理（FXAA / TAA、§11）
7. **送信**：`submit` を 1 回行い、各サーフェスを `present` する
8. **後片付け**：各 `DrawManager*` のコマンドと要求をクリアする。使った staging バッファのチャンクを `map_async` で map し直し、しばらく使わなかった空きのチャンクを捨てる（§6 転送）。GC で期限切れの領域（渡された `DrawManager*` の分だけ）を回収し、回収したハンドルを `DrawManager*` ごとに溜める（§6 回収の通知）。渡された `DrawManager*` に溜まった回収済みのハンドルを渡し、捨てられた `Object*` の領域を解放する（§6 解放：Drop の知らせ）。使われなくなったパイプラインを捨てる（§10）

責務の分担：

| 型 | 持つもの |
|---|---|
| `GpuContext` | device / queue / surface、GPU メモリのヒープ（2D / 3D 共通）、シェーダー・テクスチャアトラスの GPU 上の実体（§11）、パイプラインのキャッシュ（§10）、フレーム境界、`ManagerId` の発行、`LonasConfig` |
| `ResourceManager` | `ShaderId` / `TextureId` の発行、WGSL の検査、画像の読み込み。GPU にはアクセスしない（§11） |
| `DrawManager2D` / `DrawManager3D` | 2D / 3D 固有の DrawCall、カメラ（`CameraId`）、そのフレームに積まれた描画コマンドとヒープへの要求 |

- `DrawManager*` 間の描画順は、各サーフェスの `views` の順で決まる（`draw_managers` の順は描画に関係しない）。ライブラリ側で 3D / 2D の順を固定しないため、2D の背景 → 3D → 2D の UI のような構成もできる
- コマンドのクリアは `end_frame` で実行した直後に行う。`begin_frame` は `DrawManager*` を受け取らない

### 決定：リサイズとフレームスキップ

- ウィンドウのリサイズはユーザーがイベントを受けて `GpuContext::resize(surface, width, height)` で通知する
- 幅か高さが 0（最小化など）の場合や、描画先（`get_current_texture`）を取得できなかった場合、`GpuContext` の内部でそのフレームの **そのサーフェスの描画だけを飛ばす**（他のサーフェスは描く）
  - その間も `Object*::end` と `end_frame` はそのまま呼べる。`end_frame` は描画と `present` を行わず、ヒープの確保・転送とコマンドのクリアだけを行う
  - ユーザー側で「描画できるか」の分岐を書かなくて済む
- 却下案：`begin_frame` が描画するかどうかを返し、ユーザーが判断する

### 決定：誤用時は panic

| 誤用 | 検知 |
|---|---|
| `begin_frame` の二重呼び出し | `begin_frame` で panic |
| `end_frame` の呼び忘れ | 次の `begin_frame` が二重呼び出しとなり panic |
| `begin_frame` 前の `end_frame` | `end_frame` で panic |
| フレーム外（`begin_frame` 前 / `end_frame` 後）の `Object*::begin` / `Object*::end` | `Object*::begin` / `Object*::end` で panic（§2） |
| `Object*` を別の `DrawManager*` に渡す | `Object*::end` で panic（§5） |
| 別の `DrawManager*` の `CameraId` を使う | `Object*::end` で panic（§5） |
| `memory_update_type()` を呼ばずに `end` | `Object*::end` で panic（§6） |
| そのフレームで `begin` を呼ばずに `end` / 1 フレームに 2 回 `end` / 1 フレームに 2 回 `begin` | `Object*::end` / `Object*::begin` で panic（§2） |
| Static の `Object*` で頂点・インデックスの数が変わる（`paint_type` による自動のインデックス・`Stroke` が作る頂点を含む） | `Object*::end` で panic（§2・§6） |
| 削除済みの `CameraId` を使う | panic（§11） |
| 存在しない / 別の `Object*` の `InstanceId` を `update_instance` / `remove_instance` に渡す | panic（§11） |
| 登録解除済みの `ShaderId` / `TextureId` を使う | `end_frame` で panic（§11 登録解除） |
| `uniform()` に渡した型の大きさがシェーダーの uniform の要素と違う、またはシェーダーに uniform の配列がない | `end_frame` で panic（§11 uniform） |
| 別の `ResourceManager` の `ShaderId` / `TextureId` を使う、または `Object*` の ID と別の `ResourceManager` を `end_frame` に渡す | `end_frame` で panic（§11） |
| 同じサーフェスを `end_frame` の `SurfaceDraw` に 2 回以上渡す | `end_frame` で panic（§11 複数ウィンドウ） |
| 同じ `DrawManager*` を `draw_managers` に 2 回以上渡す | `&mut` が 2 つになるため **コンパイルエラー**。念のため `end_frame` でも確かめて panic（§11 同じ DrawManager* を複数のサーフェスに描く） |
| 1 つのサーフェスの `views` に、同じ `DrawManager*` の `DrawView` が 2 つ以上ある | `end_frame` で panic（同上） |
| `DrawView` が指す `DrawManager*` が `draw_managers` にない | `end_frame` で panic（同上） |
| `DrawView` で差し替えた `CameraId` が削除済み | `end_frame` で panic（同上） |
| `DrawView` に、別の `DrawManager*` の `CameraId` を渡す / 同じ `CameraId` を 2 回差し替える | `DrawViewBuilder::camera` で panic（同上） |
| 別の `GpuContext` の、または取り除いた `SurfaceId` を渡す | その関数（`end_frame` を含む）で panic（§11 複数ウィンドウ） |
| 存在しない `SurfaceId` を `resize` / `set_present_mode` / `set_anti_aliasing` / `end_frame` などに渡す | その関数で panic |
| `index()` も `paint_type()` も呼ばずに `end` | `Object*::end` で panic（§10） |
| `DrawManager*` に積んだのに `end_frame` の `draw_managers` に渡さなかった | 次のフレームでその `DrawManager*` に `Object*::end` が呼ばれた時点で panic（前のフレームのコマンドが残っている） |

- フレームの状態は `GpuContext` と各 `DrawManager*`・各 `Object*` で共有する **フレーム番号**（`Arc<AtomicU64>`）で判定する。フレーム中かどうかも同じ値に入れる（例：最下位ビット）。フレーム中かどうかに加え、`DrawManager*` に残っているコマンドがどのフレームのものかも分かる。`DrawManager*` が `GpuContext` を借用し続けずに済む
- 表示したくない `DrawManager*` は、その `Object*` の `end` を呼ばなければよい（コマンドが積まれないので panic しない）。`draw_managers` に渡して、どの `views` にも入れなくてもよい（転送と後片付けだけを行い、描かない）

---

## 10. DrawCall

2D / 3D の `DrawManager*` で異なるのはこの章の内容のみ（§5）。

### 描画の設定（Object 側）

「高頻度ではないが描画中でも呼ばれる」区分に、描画の設定を追加する。

```rust
impl Object2D { // Object3D も同じ（layer は 2D のみ）
    pub fn blend(&mut self, blend: Blend) -> &mut Self;
    pub fn layer(&mut self, layer: i32) -> &mut Self; // Object2D のみ。任意
}

pub enum Blend {
    Opaque,
    Alpha,
    Additive,
}
```

- **プリミティブは三角形のみ**（wgpu の `PrimitiveTopology::TriangleList`）。点は扱わない。多角形は `paint_type()` の `Fill` で三角形に分け、線は `Stroke` で三角形にする（下記）
- `Alpha` / `Additive` を半透明として扱う（3D の描画順で使う）

### インデックス

**決定：`index(i)` を追加する。**`begin`〜`end` の間で呼ぶ。番号は `Object*` 全体の頂点の通し番号（`begin_shape()` で区切っても、形ごとに 0 からは数えない）。

```rust
object.begin();
object.vertex(Vertex::new_position(0.0, 0.0, 0.0));
object.vertex(Vertex::new_position(1.0, 0.0, 0.0));
object.vertex(Vertex::new_position(0.0, 1.0, 0.0));
object.index(0);
object.index(1);
object.index(2);
object.end(&mut draw_manager);
```

- インデックスは用途別メモリ空間のインデックス領域に置く（§6）
- **決定：`index()` を呼ばなかった形（`begin_shape()` で区切った形ごと、§10 形の区切り）は、`paint_type()` で指定した塗り方に従って Lonas がインデックスを自動で生成する。**
  - これにより、すべての `Object*` をインデックス付きの描画として扱え、バッチングの引数が `indexed` に統一される
  - `index()` を呼んだ形はそちらを使い、その形には `paint_type()` を使わない。1 つの `Object*` の中で、`index()` で指定する形と自動で作る形を混ぜられる

```rust
object.begin();
for p in square_a { object.vertex(p); }
object.index(0).index(1).index(2).index(2).index(3).index(0); // 形 1：index() で指定
object.begin_shape();
for p in square_b { object.vertex(p); }                      // 形 2：index() なし → paint_type（Fill）で自動
object.end(&mut draw_manager);
```

  - **前フレームとの比較：**`index()` で書いた値はそのフレームの一覧に溜め、`end` で形ごとに（`index()` の値か、自動で作った値を）並べてから、前フレームのインデックスと比べ、変わった位置の最小〜最大だけを送る。以前は書きながらその場で比べていたが、形ごとに混ぜると並べる前の位置が決まらないため、この方式にした
  - 自動で作ったインデックスは形ごとに持ち、頂点の位置・頂点数・区切り・`index()` で指定する形のどれかが変わった時だけ作り直す。`index()` で指定した形は三角形化しない（自分と交差する形などでもよい）
  - `begin_shape()` を使わずに `index()` を呼ぶ場合は、形が 1 つだけという扱いになり、以前と同じく `index()` のインデックスだけを使う
  - **頂点が 1 つもない形は、`index()` を呼ばなくても `paint_type()` を要しない**（作る三角形がないため）。`begin` の直後に `begin_shape()` を呼んだ時の空の最初の形や、何も書かなかった `Object*` で panic しない（`write_text` はグリフごとに `begin_shape()` を呼ぶため、§13）

### 塗り方：PaintType

GPU に送るプリミティブは常に三角形のまま、**頂点をどう塗るか** を `paint_type()` で選ぶ。`Fill` はインデックスだけを作り、`Stroke` は頂点も作る（下記の「線：Stroke」）。
「高頻度ではないが描画中でも呼ばれる」区分。

```rust
pub enum PaintType {
    Fill, // 頂点を外周とする多角形を塗る。へこみ・穴（begin_hole）があってもよい
    Stroke { line_width: f32, joint_type: JointType, strip: bool, dash: Option<Dash> }, // 太さのある線
}

impl Object2D { // Object3D も同じ
    pub fn paint_type(&mut self, paint_type: PaintType) -> &mut Self;
}
```

| 指定 | 生成するもの | 作り直す時 |
|---|---|---|
| `Fill` | 単調多角形分割で分けたインデックス（O(n log n)、下記）。穴も空けられる（下記の「穴のある多角形」） | 頂点の位置か頂点数か、形・穴の区切りが変わった時 |
| `Stroke` | 頂点を線の中心として、線の頂点とインデックスを作る（下記） | 頂点（位置以外の要素を含む）・設定・頂点数・形と穴の区切りのどれかが変わった時 |

- **決定：塗り方は `Fill` と `Stroke` の 2 つにする。**以前の `Topology`（`TriangleList` / `TriangleFan` / `TriangleStrip` / `Polygon` / `Stroke`）を `PaintType` に改め、`Polygon` を `Fill` にした
  - 却下（削除）：`TriangleList` / `TriangleFan` / `TriangleStrip`。三角形・凸多角形・へこみのある多角形はどれも `Fill` で描ける。複数の形は `begin_shape()` で区切れる。三角形を自由に並べたい場合は `index()` で指定する
  - 名前は「頂点をどう塗るか」を表すものにした（GPU の topology の用語ではなく、塗りつぶしと線の選択として扱う）
- パイプラインもバッチングも変わらない（GPU 側は常に三角形）
- `Stroke` の値を持つため、`PaintType` は `Eq` / `Hash` を実装しない（`PartialEq` のみ）
- `Fill` は頂点の位置が変わるたびに計算し直す必要がある（計算量 O(n log n)、下記）。形が頻繁に変わり、頂点数が多いものでは負担になる
- `Fill` は 2D の多角形（3D では 1 つの平面上にある多角形）を対象とする
- 扱わないもの：自分と交差する多角形、点。線は `Stroke` で描く。穴は `begin_hole()` で空ける（下記）
- **決定：外周の頂点が 3 個未満の形は描かず、`log` で警告する。**警告は、そうなった時に 1 回だけ出す（毎フレーム出さない）
- **決定：`index()` を呼ばなかった形があるのに、`paint_type()` を一度も呼ばずに `end` した場合は panic。**すべての形で `index()` を呼んでいる場合は `paint_type()` を使わないため、呼ばなくてよい
- **決定：`Fill` の頂点の向き（時計回り / 反時計回り）は自動で判定する。**符号付き面積で向きを求め、分割はその向きに合わせて行う。生成する三角形の向きは一定に揃える
  - **決定（段階 5）：2D は入力の向きによらず xy 平面で反時計回りに揃える。3D は入力の頂点の並びと同じ向きにする。**3D は多角形の平面がどちらを向くかで表裏が決まり、表にする側はユーザーが頂点の順で選ぶため

#### Fill の分割方法

**決定：`Fill` の三角形化は CPU で行い、単調多角形分割（monotone polygon decomposition）を使う。計算量は O(n log n)。**

- **段階 5 の実装：**走査線に交わる辺の一覧は配列で持ち、頂点の左の辺を線形に探す。計算量は並べ替えの O(n log n) と、走査線に同時に交わる辺の数 k に比例する O(n·k)。k は多くの形で小さいため、木構造（O(log n) で探せる）にするのは、遅さが問題になってから
- 3D の多角形は、Newell の方法で求めた外周の法線の最も大きい軸を落として 2D にしてから分割する（穴も同じ軸を落とす）
- **丸めの誤差：**辺の曲がる向き・符号付き面積・面をたどる順は、f32 の座標を f64 にして外積の符号で決める。角度（`atan2`）では比べない。ほぼ同じ高さの頂点が離れて並ぶと、同じ頂点から出る 2 本の対角線が f32 では同じ角度になり、頂点が 1 個の面ができて panic していた
- **壊れた入力：**自分と交差する多角形などを正しく塗ることは保証しないが、panic はしない。面にならない切れ端だけを描かない。頂点に NaN・無限大がある輪は、面積のない輪と同じく使わない。続けて同じ位置にある頂点は 1 つとして扱う

1. 頂点を y 座標（3D では多角形の平面上の座標）で並べ替える
2. 上から順に走査し（sweep line）、へこみの原因になる頂点（split / merge 頂点）に対角線を引いて、多角形を y 方向に単調な多角形に分ける
3. 単調な多角形はそれぞれ O(n) で三角形に分ける

- 却下案：耳切り法（O(n²)。頂点が多いと遅い）
- 却下案：Compute Shader での三角形化。1 つの多角形の中では処理を並列にできず、効果がない
- 却下案：三角形に分けずに塗る方法（ステンシルで塗る技法）。2 回の描画とステンシルバッファが必要で、パイプラインとバッチングの方式に合わない

#### 形の区切り

**決定：`begin_shape()` で、以降の頂点を新しい形にする。**`begin`〜`end` の間で呼ぶ。`Fill` でも `Stroke` でも、形ごとに別々に三角形を作る。1 つの `Object*` のままなので、DrawCall は増えない。

```rust
impl Object2D { // Object3D も同じ
    pub fn begin_shape(&mut self) -> &mut Self;
}

object.begin();
for p in triangle_a { object.vertex(p); }
object.begin_shape();                     // ここから 2 つ目の形
for p in triangle_b { object.vertex(p); }
object.end(&mut manager);
```

| 塗り方 | 形ごとの作り方 |
|---|---|
| `Fill` | 形ごとに別々に分割する（その形の穴を含む） |
| `Stroke` | 形ごとに別の線にする。閉じた輪郭なら、それぞれを閉じる |
| `index()` を呼んだ形 | その形は `index()` のインデックスを使う（番号は `Object*` 全体の通し番号）。呼ばなかった形は上のとおり自動で作る |

- 名前は `begin_hole()` と対にした。`begin_shape()` は新しい形（外周）を、`begin_hole()` は今の形の中の穴を始める
- 頂点の並びと頂点バッファは変えず、インデックスを作る時だけ区切る。そのため、その場で比較しながら書き込む方式（§1・§4）はそのまま使える
- `begin_shape()` と `begin_hole()` の区切りは、呼んだ順に 1 つの一覧として持つ。区切りの位置が前のフレームと違えば、頂点が同じでもインデックスを作り直す
- 外周の頂点が 3 個未満の形は描かない（そうなった時に一度だけ `log` で警告する）。続けて呼んだ空の形も描かない
- 却下案：`next_shape()`（`begin_hole()` と名前の形が揃わない）、`restart()` / `break_strip()`（GPU の primitive restart に近い名前だが、`Fill` や `Stroke` になじまない）、`new_shape()`（新しいオブジェクトを作るように読める）

#### 穴のある多角形

**決定：`begin_hole()` で、以降の頂点を穴の輪郭にする。**`begin`〜`end` の間で呼び、次の `begin_hole()` か `begin_shape()` か `end` までに書いた頂点が、その時点の形（上記の「形の区切り」）の 1 つの穴になる。

```rust
impl Object2D { // Object3D も同じ
    pub fn begin_hole(&mut self) -> &mut Self;
}

object.begin();
for p in outline { object.vertex(p); }   // 外周
object.begin_hole();                      // ここから 1 つ目の穴
for p in hole_a { object.vertex(p); }
object.begin_hole();                      // ここから 2 つ目の穴
for p in hole_b { object.vertex(p); }
object.end(&mut manager);
```

- 頂点は今までどおり `vertex(Vertex)` で書き、区切りだけを足す。外周の後に穴の頂点が続けて並ぶため、その場で比較しながら書き込む方式（§1・§4）はそのまま使える
- 却下案：`add_hole_vertex(Vertex)` のような穴専用の頂点の関数。複数の穴を区切るには結局区切りの関数が要り、頂点を書く関数も 2 つになる。また `add_` は `add_instance` のようにフレームをまたいで残るものに使っており、毎フレーム書く頂点には合わない
- 区切りの位置（`begin_hole()` を呼んだ時点の頂点数）が前のフレームと違えば、頂点が同じでもインデックスを作り直す
- 形を `begin_shape()` で区切った場合は、形ごとに別々に分割する。穴は、その穴を始めた時点の形にだけ空く

| 塗り方 | 穴の扱い |
|---|---|
| `Fill` | 穴を空けて塗る |
| `Stroke`（閉じた輪郭） | 外周と、それぞれの穴の輪郭を閉じて描く。破線も輪ごとにかかる |
| `Stroke`（開いた折れ線） | 輪ごとに、別々の開いた折れ線として描く |
| `index()` を呼んだ形 | 穴の区切りは使わない。穴の頂点も頂点バッファに入るため、その形の `index()` から参照できる |

- **決定：穴の向き（時計回り / 反時計回り）も自動で判定する。**外周と同じく符号付き面積で求める。生成する三角形の向きは外周で決まる（2D は反時計回り、3D は外周の入力の向き）
- **分割の方法：**単調多角形分割は、外周を反時計回り、穴を時計回りに揃えれば（どの辺でも多角形の内部が左になる）、手順を変えずに穴を扱える。各頂点の前後の頂点を、その頂点が属する輪の中で取るようにした。頂点数 n・穴の数 h のとき、三角形は n + 2h - 2 個になる
- 頂点が 3 個未満の穴、面積のない穴、空の穴（`begin_hole()` を続けて呼んだもの）は使わない
- 穴が外周の内側にあるか、穴どうし・穴と外周が重ならないかは確かめない（自分と交差する多角形と同じく扱わない）

#### 線：Stroke

**決定：`PaintType::Stroke` で、頂点を線の中心として太さのある線を作る。**三角形化は CPU で行う（`object/stroke.rs`）。

```rust
Stroke {
    line_width: f32,         // 線の太さ。頂点と同じ単位（ピクセル座標なら px）
    joint_type: JointType,   // 角のつなぎ方
    strip: bool,             // true なら開いた折れ線、false なら閉じた輪郭
    dash: Option<Dash>,      // Some なら破線
}

pub enum JointType { None, Miter /* 既定 */, Bevel, Round, RoundStart, RoundEnd, RoundStartEnd }

pub struct Dash {
    pub length: f32, // 線を描く部分の長さ
    pub gap: f32,    // 描かない部分の長さ
    pub offset: f32, // 模様をずらす量（始点では模様の先頭から offset だけ進んだ位置から始まる）
}
```

| `JointType` | 角 | 端（開いた折れ線のみ） |
|---|---|---|
| `None` | 何も足さない（外側に隙間が空く） | 平ら（頂点で切る） |
| `Miter` | 外側の辺を延長して尖らせる。尖りの長さが線の太さの半分の 4 倍（SVG の `stroke-miterlimit` の既定値と同じ）を超えたら `Bevel` | 平ら |
| `Bevel` | 外側の角を三角形 1 枚で塞ぐ | 平ら |
| `Round` | 外側の角を扇形で丸める | 平ら |
| `RoundStart` / `RoundEnd` / `RoundStartEnd` | `Round` と同じ | 始点 / 終点 / 両端を半円で丸める |

- **決定：`Stroke` だけは GPU に送る頂点を作る。**`Fill` はユーザーの頂点をそのまま送り、インデックスだけを作るが、線は太さの分だけ外側に頂点が要るため
  - ユーザーが書いた頂点（線の中心の点）は、`Fill` と同じくその場で比較しながら写しに書く（§1・§4）
  - 作った頂点は前のフレームに作ったものと比べ、変わった位置の最小〜最大だけを送る。点・設定・点の数が変わらなければ作り直さない
  - `Stroke` をやめたフレームでは、元の頂点をすべて送り直す
  - 境界（§10 視界の判定に使う大きさ）は、線の太さを含めて作った頂点から求める
  - Static の `Object*` では、作った頂点の数が変わると panic する（§6）。角の丸めの分割数・Miter から Bevel への切り替え・破線の本数は点の位置で変わるため、点を動かす線は Dynamic にする
- **決定：線は頂点の xy 平面で広げ、z は頂点ごとの値を保つ。2D・3D とも同じ。**3D の線をどの平面で広げるかは、カメラか平面を決めないと定まらないため。3D で別の向きにしたい場合はインスタンスの変換で回す
- **決定：作る三角形は xy 平面で反時計回りに揃える**（2D の `Fill` と同じ）
- 色・UV・法線は元の頂点の値を写す。破線の切れ目にできる頂点は、辺の両端の値を線形に補間する
- 角の内側では、2 本の辺の四角形が重なる。半透明の線では重なった部分が濃くなる
- **注意：奇数の太さ（1px など）の線を画素に揃えるには、頂点を画素の中心（整数 + 0.5）に置く。**
  - 線は頂点を中心に太さの半分ずつ広げるため、太さ 1 の線を整数の座標に置くと、線の縁がちょうど画素の中心を通る。縁の上の画素を描くかは GPU の規則（左上の規則）で決まり、4 つの角で対称にならない
  - そのため、たとえば `Bevel` の半画素の切り欠きが、閉じた輪郭の始点の角にだけ見える（ジョイントは作られている。`Miter` なら埋まる）。頂点を `200.5` のように画素の中心に置けば、4 つの角が同じに描かれる
  - 偶数の太さの線は、整数の座標に置けば画素に揃う
- 位置が同じ点が続く場合は 1 つにまとめる。閉じた輪郭で最後の点が始点と同じなら、最後の点を捨てる。点が 2 個未満なら何も描かない。点が 2 個の閉じた輪郭は 1 本の線分として描く
- 丸い角・端の扇形は、1 つの三角形が受け持つ角度を π/16 以下にする（半円で 16 個）
- 破線：
  - 破線の 1 本 1 本を短い開いた折れ線として扱う。破線の中の角は `joint_type` でつなぎ、端の丸め（`RoundStart` など）は各破線の端に付く（SVG の `stroke-linecap` と同じ考え方）
  - 閉じた輪郭では、始点をまたぐ破線を 1 本につなぐ（始点の角も `joint_type` でつながる）
  - 模様の位置は線に沿った長さで決まり、`offset` を変えると模様が線に沿って動く
- **決定：`line_width` と `Dash` の値は `paint_type()` を呼んだ時に検査し、不正なら panic**（§3 設定の値の検査）。`line_width`・`length`・`gap` は 0 より大きい有限の値、`offset` は有限の値（負の値も使える）
- `begin_shape()` で区切った形は、それぞれ別の線として描く。`begin_hole()` で区切った穴も、外周とは別の線として描く。閉じた輪郭（`strip: false`）なら外周と穴の輪郭をそれぞれ閉じて描き、開いた折れ線なら輪ごとに別の折れ線にする（下記の「穴のある多角形」）
- **決定：`Stroke` の `Object*` でも、`index()` を呼んだ形はそのインデックスで描き、呼ばなかった形は線で描く。**
  - `index()` は元の頂点を指し、線は作った頂点を使う。そこで `index()` を呼んだ形がある場合は、**元の頂点の後ろに線の頂点を続けて** 送る。`index()` の値は元の頂点の番号のまま使え、線のインデックスは元の頂点の数だけずらす
  - `index()` を呼んだ形がなければ、以前と同じく線の頂点だけを送る（元の頂点は送らない）
  - `index()` で指定した形は線にしない（`Fill` が三角形化しないのと同じ）
  - 以前の決定（`Stroke` と `index()` は混ぜられず、`index()` を呼んだフレームでは `index()` を呼ばなかった形を描かない）は置き換えた。1 つの `Object*` で、塗った形と線の形を一緒に描けるようにするため
- 却下案：頂点シェーダーで線を広げる方法。描画の頂点の並びとシェーダーとの約束事（§11）が線のためだけに変わり、ユーザーのシェーダーに線の処理を書かせることになるため

### インスタンスが 0 個の Object

**決定：インスタンスが 0 個の `Object*` は何も描かない。**
インスタンスを使わない `Object*` でも、描くには少なくとも 1 つ `add_instance` する必要がある。

### DrawCall の単位：バッチング

**決定：同じ設定の複数の `Object*` を 1 回の DrawCall にまとめる。**

- 「同じ設定」＝ パイプラインのキー（下記）と、使用するカメラ（`CameraId`）が同じ
- 頂点・インデックス・インスタンスはすべて共有のヒープ上にあるため、`Object*` ごとの違いは読み出し位置だけ。間接描画の引数で表せる
  - `first_index` / `base_vertex`：インデックス・頂点の位置
  - `first_instance`：インスタンスの位置
- **決定：間接描画の引数を GPU バッファに並べ、`multi_draw_indexed_indirect` で 1 回にまとめて描く。**
  - `MULTI_DRAW_INDIRECT` が使えない環境は対象としない（§8）。環境による分岐は持たない
- **決定：引数の単位は次のとおり。**

| 描くもの | 引数の単位 | `instance_count` | 引数を書くもの |
|---|---|---|---|
| 2D | `Object*` ごと | Compute Shader が書く（非表示・視界外を省いた数） | 位置は CPU、`instance_count` は GPU（§10 2D の Compute のパス） |
| 3D の不透明 | `Object*` ごと | Compute Shader が書く（視界内の数） | 位置（`first_index` など）は CPU、`instance_count` は GPU |
| 3D の半透明 | **インスタンスごと** | 1（非表示・視界外は 0） | すべて GPU（奥から手前へ並べた順に書く） |

  - 3D の半透明は、違う `Object*` のインスタンスどうしを奥から手前へ交互に描く必要があるため、インスタンスごとの引数にする。半透明だけインスタンシングが効かなくなるが、`Object*` 同士が前後に重なっても正しく重なる
  - 3D の半透明の引数の数は、そのパイプラインの半透明のインスタンスの総数で CPU にも分かる。そのため `MULTI_DRAW_INDIRECT_COUNT` は不要（§10 視界内の数が GPU で決まる場合の描き方）
  - 却下案：3D の半透明も `Object*` ごとの引数にし、並べ替えは `Object*` の中だけにする（`Object*` 同士が前後に重なると重なり方が間違う）
- **決定：`first_instance` は「インスタンス番号のリスト」の読み出し位置に使う。**頂点シェーダーは `instances[instance_order[instance_index]]` で読む（`instance_index` は `first_instance` から始まる）
  - 不透明・2D：その `Object*` のリストの先頭
  - 3D の半透明：並べた順のリストの、そのインスタンスの位置
  - 間接描画で 0 以外の `first_instance` を使うには wgpu の `INDIRECT_FIRST_INSTANCE` が必要。必須とする（§8）
- まとめられるのは、描画順（下記）で **連続している** 同じ設定の `Object*` のみ。描画順は崩さない

### 描画順

**2D：`end` を呼んだ順を基本とし、`layer` で任意に順番を指定できる。**
- `layer` が小さいものから描く。同じ `layer` の中では `end` を呼んだ順
- `layer` を一度も呼ばない `Object2D` は `LonasConfig::layer_when_unset` の層に属する（§3）
- `blend` を一度も呼ばない `Object*` は `LonasConfig::blend_when_unset` を使う（§3）

**3D：不透明と半透明で分ける。**
1. 不透明（`Opaque`）：パイプラインごとにまとめ、手前から奥へ描く（深度テストで奥のピクセルを早く捨てられる）
2. 半透明（`Alpha` / `Additive`）：奥から手前へ描く（正しく重ねるため）。深度テストは行うが深度の書き込みはしない

**3D の奥行きはインスタンスごとに測る。**
`Object*` は位置を持たず、位置はインスタンスの変換にあるため、インスタンスの位置をカメラ空間に変換した奥行きで並べる。
並べ替えは Compute Shader で行う（Compute Shader は必須、§8）。

| | 並べ替え |
|---|---|
| 不透明 | Compute Shader で **視界の外を省く処理（フラスタムカリング）と、奥行きの大まかな並べ替え** を `Object*` の中で行う。`Object*` 間はパイプラインごとにまとめる |
| 半透明 | **同じパイプラインの中** のすべてのインスタンスを、`Object*` をまたいで Compute Shader で奥から手前へ並べ替え、その順に引数を書く。**パイプラインをまたぐ順番は `end` の順**（下記） |

**決定：パイプラインをまたぐ半透明の順番は、`end` の順で決める。**
- 各パイプラインの半透明の `Object*` のうち、最初に `end` されたものの順にパイプラインを描く
- CPU は奥行きを計算しない。パイプラインの異なる半透明が前後に重なる場合は、ユーザーが `end` の順で調整する（2D の `layer` と同じ考え方）
- 却下案：CPU がインスタンスの写しからパイプラインごとの代表の奥行きを計算する（半透明のインスタンスの数だけ CPU の計算が増え、代表の値では交差する場合に正しくならない）

#### Compute Shader による並べ替え

インスタンスのデータは GPU 上の Dynamic 領域にある（§6）ため、CPU に読み戻さずに GPU 上で完結する。

```
end_frame
  1. Compute：各インスタンスの位置をカメラ空間に変換し、奥行きを計算。視界の外のインスタンスを省く
  2. Compute：奥行きでインスタンス番号を並べ替え、「描く順のインスタンス番号のリスト」と間接描画の引数を書き込む
     - 不透明：Object* ごとの引数の instance_count = 視界内の数
     - 半透明：パイプラインごとに、並べた順にインスタンスごとの引数（instance_count = 1）
  3. 描画：頂点シェーダーはリストを経由してインスタンスを読む
     instance = instances[instance_order[instance_index]]
```

- 並べ替えの結果は「インスタンス番号のリスト」として持つため、不透明は `Object*` ごとの引数が 1 つのまま。インスタンシングとバッチングを崩さない
- 不透明の並べ替えは速度のため（深度テストで奥のピクセルを早く捨てる）であり、正確さは不要。奥行きを段階に分けて振り分ける **大まかな並べ替え（バケットソート）** で行う
- 半透明は正しく重ねるために正確な並べ替えが必要。同じパイプラインの中で、`Object*` をまたいで GPU で並べ替える。パイプラインの切り替えは描画中にしかできないため、パイプラインをまたぐ順番は `end` の順（上記）
- CPU は奥行きの計算も並べ替えもしない

#### 2D の Compute のパス

**決定：2D も 3D と同じ Compute のパスを通す。並べ替えはせず、スロットの順のまま詰める。**

```
end_frame（2D の DrawManager）
  1. Compute：各インスタンスについて、Hidden（削除したスロットを含む、§7）なら省く。
     culling_2d が true なら、境界円（下記）が視界の外のものも省く
  2. Compute：残ったインスタンスを、累積和でスロットの順のまま詰めて「インスタンス番号のリスト」に書き、
     Object* ごとの引数の instance_count を書く
```

- 2D は深度を使わず描いた順に上書きする（§10 深度バッファとクリア）ため、同じ `Object*` の中でもスロットの順を保つ。累積和で詰めれば順番は変わらない
- `culling_2d` が false でも、Hidden を省くためにこのパスは通す
- ユーザーのシェーダーは 3D と同じく `instances[instance_order[instance_index]]` で読む
- 却下案：Compute を使わず CPU がリストを作る（視界の外を省く場合、カメラが動くたびに CPU で全インスタンスを判定することになる）。ただし、色の絵に描く少ない物だけは CPU が作る（§10 色の絵）

#### 段階 6 で決めた描画の細部

- **`DrawManager*` ごとに描画のパスを分ける。**3D の `DrawManager3D` は自分のパスの最初に深度をクリアする（§10 深度バッファとクリア）。画面の色のクリアは、そのサーフェスの最初のパスだけ
  - 同じ `DrawManager*` を複数のサーフェスに描く場合も、サーフェスごとに 1 つのパス（`DrawView` ごと、§11 同じ DrawManager* を複数のサーフェスに描く）
- **ユーザーのシェーダーは、頂点とフラグメントのエントリーポイントを 1 つずつ持つ。**パイプラインはエントリーポイントの名前を指定せずに作る（wgpu が 1 つだけあるものを使う）
- **`shader()` を呼んでいない `Object*` は描かない。**`Object*` ごとに 1 回だけ `log` で警告する
- インスタンスの視界の判定は、カメラの行列から求めた 6 つの平面と境界の球で行う。2D も同じ処理（z は 0）
- 3D の不透明の大まかな並べ替えは、近い〜遠いを 16 段に分けて振り分ける（`near` / `far` で正規化）
- 3D の半透明の並べ替えは、パイプラインとカメラのまとまりごとにバイトニックソートで行う（要素数を 2 の累乗に切り上げる）

#### シェーダーでのインスタンスの読み方

**決定：頂点シェーダーが「インスタンス番号のリスト」を経由してインスタンスを読む部分は、ユーザーが書く。**Lonas はシェーダーを書き換えない。

- Lonas は、インスタンスのデータと「インスタンス番号のリスト」をどのバインドグループ・バインディング番号に置くかを **決まりとして公開** する
- 対象とする環境はすべて Compute Shader が使えるため（§8）、「インスタンス番号のリスト」は常に Compute Shader が書き込む。ユーザーのシェーダーは環境によらず 1 つ

#### 視界の判定に使う大きさ

**決定：`Object*` の頂点から自動で計算する方法と、ユーザーが指定する方法の両方を使えるようにする。3D は境界球、2D は境界円。**

```rust
impl Object3D {
    pub fn bounding_sphere(&mut self, center: Vector3f, radius: f32) -> &mut Self; // 任意
}

impl Object2D {
    pub fn bounding_circle(&mut self, center: Vector2f, radius: f32) -> &mut Self; // 任意。culling_2d が true のときに使う
}
```

- 指定した場合はその値を使う。指定しない場合は、頂点から自動で計算する（頂点が変わったフレームでのみ計算し直す）
- 境界球・境界円は `Object*` のローカル空間の値。各インスタンスの変換（位置と最大の拡大率）を掛けて判定する。円・球のため、インスタンスの回転を考えなくてよい
- 2D と 3D で判定の形が同じため、Compute Shader の処理を共通にできる
- 2D で `culling_2d` が false の場合は、境界円を計算しない
- 却下案：2D は矩形（AABB）にする（スプライトや UI にはぴったり合うが、インスタンスの回転で矩形が傾くため、判定で 4 隅を変換する必要がある）
- 自動計算は手軽だが、頂点が多いと計算に時間がかかる。また、シェーダーで頂点を動かす場合は実際の範囲と合わないため、その場合はユーザーが指定する

#### 視界内の数が GPU で決まる場合の描き方

視界に入るインスタンス数は Compute Shader が決めるため、CPU は描く数を知らない。

- **決定：**不透明の `Object*` ごとの描画の引数は、視界に入るかどうかに関わらず **常に 1 つずつ用意** し、Compute Shader が `instance_count` だけを書き込む。視界に 1 つも入らない `Object*` は `instance_count = 0` になり、描画は実質的に何もしない
- 半透明のインスタンスごとの引数も、非表示・視界外を含めて **インスタンスの数だけ用意** し、省いたものは `instance_count = 0` にする（並べた順の後ろに寄せる）
- これにより、引数の数は CPU 側で分かっているため、`MULTI_DRAW_INDIRECT_COUNT` 機能（描く数そのものを GPU から読む機能）は **不要**
  - `multi_draw_indexed_indirect` で 1 回にまとめて描く（§10 DrawCall の単位）
- `MULTI_DRAW_INDIRECT_COUNT` が必要になるのは、空の引数（`instance_count = 0`）も詰めて数を減らしたい場合のみ。`Object*` の数が非常に多く、その大半が視界外になる場合に効果があるが、現時点では使わない

### 深度バッファとクリア

| | 2D | 3D |
|---|---|---|
| 深度バッファ | **使わない**（描いた順に上書き） | 使う |
| 深度のクリア | なし | **各 `DrawManager3D` の描画の最初にクリア** |

- `DrawManager3D` が複数ある場合、それぞれの深度は独立する（例：ワールドの 3D の上に、別の 3D の UI を重ねられる）
- **画面の色のクリアは毎フレーム、サーフェスごとに指定する**：`end_frame` に渡す `SurfaceDraw::clear_color: Option<Color>`（§11 複数ウィンドウ）。そのサーフェスの最初の `DrawManager*` の描画の前にクリアする。`None` ならクリアしない（前のフレームの内容に重ねて描く）

### パイプラインのキャッシュ

**決定：次の組み合わせごとにパイプラインを作り、使い回す。**

| キー | 内容 |
|---|---|
| シェーダー | `ShaderId`（§11） |
| プリミティブの種類 | 三角形のみのため現状は固定 |
| ブレンド | `Blend` |
| 背面カリング | `CullMode`（§11） |
| 深度 | 2D / 3D、不透明 / 半透明で決まる |
| 頂点の並び方 | `DrawManager*` ごとの `VertexLayout`（下記） |
| 描画先の構成 | サーフェスのフォーマット・MSAA のサンプル数・TAA の動きのベクトルを出力するか（§11） |

**決定：キャッシュは `GpuContext` が 1 つ持つ。**

- 描画先の構成はサーフェスごとの値で、同じ `DrawManager*` でもフレームによって渡されるサーフェスが変わり得る。そのため、`DrawManager*` ではなく描画先の構成まで含めたキーで、全体で共有する
- シェーダーの実体と登録解除（§11 ResourceManager）も `GpuContext` にあるため、登録解除されたシェーダーのパイプラインを 1 か所で捨てられる
- 同じ `VertexLayout` の `DrawManager*` の間でパイプラインを共有できる
- `gc_unused_frames`（§3）のフレーム数だけ使われなかったパイプラインは捨てる。アンチエイリアスを切り替えて使われなくなったパイプラインもこれで消える
- 却下案：`DrawManager*` ごとに持つ（登録解除やアンチエイリアスの切り替えのたびにすべての `DrawManager*` のキャッシュを捨てる必要があり、`end_frame` に渡されなかった `DrawManager*` には届かない）

### 頂点の並び方

**決定：`DrawManager*` ごとに、必要な頂点の要素を選べるようにする。**

```rust
pub enum VertexLayout {
    Position,              // 12 バイト
    PositionColor,         // 28 バイト
    PositionColorUv,       // 36 バイト
    PositionColorUvNormal, // 48 バイト
}

impl DrawManager2D { // DrawManager3D も同じ（Camera3D を受け取る）
    pub fn new(gpu: &mut GpuContext, camera: Camera2D, vertex_layout: VertexLayout) -> Self;
}
```

- GPU へ転送する際に、`VertexLayout` に含まれる要素だけを詰めて書き込む。2D で位置と色だけ使う場合などに GPU メモリを節約できる
- **決定：`VertexLayout` に含まれない要素に 0 以外の値がある `Vertex` を渡した場合（例：`Position` の `DrawManager*` に、色を入れた `Vertex` を渡した `Object*`）、余分な要素を捨てて `log` で警告する。**
  - 要素を使ったかは値で判断する。その要素のどれかが 0 以外なら使ったとみなす（`VertexLayout` は前から順に要素を足す形のため、後ろの要素に値があれば前の要素も使ったとみなす）
  - 警告は `Object*` ごとに 1 回だけ出す（毎フレーム出さない）
  - 逆に `VertexLayout` の要素が足りない場合は、§1 の頂点の入力と同じく 0.0 で埋める
- `Object*` の CPU 側は従来どおり `Vertex`（全要素）で持つ

### 切り取り

（Aevon の 04d の D-2）`Object2D` ごとに、描く範囲を四角・角の丸い四角・マスクで切り取れる。座標はカメラの座標（物の位置と同じ座標）。

```rust
impl Object2D {
    pub fn clip_rect(&mut self, rect: Option<Rect>) -> &mut Self;
    pub fn clip_rounded(&mut self, rects: &[RoundedRect]) -> &mut Self; // 最大 MAX_CLIP_ROUNDED (= 4) 個。全部の重なり
    pub fn mask(&mut self, mask: Option<(MaskTargetId, bool)>) -> &mut Self; // bool は反転
    pub fn release(&mut self) -> &mut Self;
    pub fn get_clip_rect(&self) -> Option<Rect>;
    pub fn get_clip_rounded(&self) -> &[RoundedRect];
    pub fn get_mask(&self) -> Option<(MaskTargetId, bool)>;
}
```

- どれも `begin` と `end` の間で変え、次の `end` から効く。消すときは `None` / 空の配列

#### clip_rect：四角

**決定：`clip_rect` は GPU の scissor で切る。同じ四角の物だけを 1 つのバッチにまとめる。**

- バッチの検査に四角を加える。四角が違えば別のバッチ（別の draw）になる
- scissor はカメラの座標の四角を画面の画素に直したもの。カメラが回っているときは、回した四角を囲む四角になる（その分は切りすぎない）
- 範囲が画面から外れて空になったバッチは描かない
- カリングが有効なら、GPU のカリングで、外接円が四角の外にある物も捨てる

#### clip_rounded：角の丸い四角

**決定：`clip_rounded` は物ごとの切り取りの表に入れ、シェーダーの中で切る。**シェーダーは `lonas_clip_coverage` を呼んで、出す色に掛ける（下記）。

- 角の丸い四角の距離（SDF）を画素の単位にし、端を 1 画素でなめらかにする（`clamp(0.5 - d, 0, 1)`）
- 5 個以上渡すと、先の 4 個だけを使い、`Object2D` ごとに 1 回だけ `log` で警告する
- `lonas_clip_coverage` を呼ばないシェーダーで描くと、切られない（`ResourceManager::shader_uses_clip` で確かめられる）

#### マスク

**決定：マスクは `MaskTargetId` で表す。`GpuContext::create_mask_target(surface)` で作り、`remove_mask_target` で消す。**

```rust
impl GpuContext {
    pub fn create_mask_target(&mut self, surface: SurfaceId) -> MaskTargetId;
    pub fn remove_mask_target(&mut self, mask: MaskTargetId);
    pub fn is_mask_target_valid(&self, mask: MaskTargetId) -> bool;
}

pub struct MaskDraw<'a> {
    pub target: MaskTargetId,
    pub views: &'a [DrawView<'a>],
}

pub struct SurfaceDraw<'a> {
    // ...
    pub masks: &'a [MaskDraw<'a>], // このフレームで描くマスク。使わなければ &[]
}
```

- マスクは、サーフェスと同じ大きさの 1 枚の画像（そのサーフェスのテクスチャ配列の 1 レイヤー）。**決定：フォーマットは `R8Unorm`（赤だけ）。**1 画素 1 バイト
  - マスクの濃さは、マスクへ描く物のシェーダーが返すアルファ（色は使わない）。`R8Unorm` は赤しか持たず、Max のブレンドは係数を変えられない（WebGPU の決まりで `One` だけ）ため、Lonas がマスクへ描くパイプラインのためにだけ、フラグメントシェーダーの `@location(0)` の `vec4<f32>` を `(a, a, a, a)` に替えたモジュールを naga で作り、その赤を書く（wgpu の `naga-ir` feature）
  - 却下案：`Rgba8Unorm` でアルファだけを使う（1 画素 4 バイト。MSAA 4 倍の描く途中の画像を含めると、4K でおよそ 166 MB になる）
  - 却下案：シェーダーの赤をそのまま濃さにする（アルファでふちをなめらかにするシェーダー、例えば文字は、マスクに描けなくなる）
- `SurfaceDraw::masks` の `views` を、普通の描画より先にマスクへ描く。毎フレーム 0 で消してから描く。重なった所は濃さの大きい方（Max）
- MSAA のサーフェスでは、マスクも同じ数のサンプルで描いて解決する
- マスクへ描く物の `mask()` は使わない（マスクの中でマスクは使えない）
- 物の `mask(Some((id, invert)))` は、そのマスクの濃さ（画像の赤）を `lonas_clip_coverage` で掛ける。`invert` が `true` なら `1 - 濃さ`
- サーフェスを取り除くと、そのサーフェスのマスクも消える
- 誤用（panic、`end_frame` の始めに確かめる）：別の `GpuContext` の・消した `MaskTargetId` を `MaskDraw` に渡す、別のサーフェスのマスクを `MaskDraw` に渡す、同じマスクを 2 回渡す、1 つのサーフェスの中（`views` とマスクの `views`）で同じ `DrawManager*` を 2 回使う
- 消したマスクや別のサーフェスのマスクを物の `mask()` に渡していたときは、マスクなしで描き、物ごとに 1 回だけ `log` で警告する

#### シェーダーから使う

**決定：`lonas::wgsl::clip(&bindings)` が、切り取りの struct・宣言・関数の WGSL を作る。**自分の WGSL の先頭につなげる。

```wgsl
fn lonas_clip_index(instance_index: u32) -> u32            // 頂点シェーダーで読み、@interpolate(flat) で渡す
fn lonas_clip_coverage(position: vec4<f32>, clip: u32) -> f32 // position は @builtin(position)。0〜1
```

- 番号 0 は「切り取りなし」で、`lonas_clip_coverage` は 1 を返す
- `ResourceManager::shader_uses_clip(id) -> bool`：フラグメントの入口から（関数を通して）`lonas_clip_coverage` を呼んでいれば `true`
- `lonas::wgsl::text_shader` は `clip` を使い、字の濃さに掛ける

#### 別の DrawManager へ移す

**決定：`Object2D::release()` で、その物を今の `DrawManager*` から外す。**次の `begin` で別の `DrawManager*` を渡せる。

- `release` はそのフレームで描かず、GPU の領域を GC に回す（drop と同じ）。物の値（頂点・切り取りなど）はそのまま持つ
- 外さずに別の `DrawManager*` を `begin` に渡すのは、前と同じく panic

### 色の絵（画面の外に描く）

（Aevon の 04d の 16〜19。Wallpaper Engine の効果のパス）画面の外の色の絵に描き、同じフレームの後のパスでテクスチャとして読む。1 つの描く物に 0〜7 番のテクスチャを結べる。

```rust
impl GpuContext {
    pub fn create_color_target(&mut self, width: u32, height: u32) -> ColorTargetId; // 1〜4096（MAX_COLOR_TARGET_SIZE）。外れたら panic
    pub fn remove_color_target(&mut self, target: ColorTargetId);
    pub fn is_color_target_valid(&self, target: ColorTargetId) -> bool;
    pub fn color_target_size(&self, target: ColorTargetId) -> (u32, u32);
    // end_frame と同じ。サーフェスより先に、color_targets を渡した順に描く
    pub fn end_frame_with_color_targets(
        &mut self,
        resource_manager: &mut ResourceManager,
        color_targets: &[ColorTargetDraw<'_>],
        surfaces: &[SurfaceDraw<'_>],
        draw_managers: &mut [&mut dyn DrawManager],
    ) -> Result<(), LonasError>;
}

pub struct ColorTargetDraw<'a> {
    pub target: ColorTargetId,
    pub clear_color: Option<Color>, // None なら前の中身を残す
    pub views: &'a [DrawView],
}

impl Object2D {
    pub fn target(&mut self, target: Option<ColorTargetId>) -> &mut Self;             // 描き先。None（既定）はサーフェス
    pub fn bind_texture(&mut self, slot: usize, binding: Option<TextureBinding>) -> &mut Self; // 0〜7 番
    pub fn backdrop(&mut self, slot: Option<usize>) -> &mut Self;                     // 描く直前の描き先の写しを結ぶ
}

pub struct TextureBinding { pub source: TextureSource, pub address_u: AddressMode, pub address_v: AddressMode, pub filter: FilterMode }
pub enum TextureSource { Atlas(TextureId), ColorTarget(ColorTargetId) }
pub enum AddressMode { ClampToEdge, Repeat, MirrorRepeat }
```

- **決定：`end_frame` はそのまま残し、色の絵を描く時は `end_frame_with_color_targets` を呼ぶ。**`SurfaceDraw` に項目を足すと、使う側の書き方がすべて変わるため。色の絵はサーフェスに属さない
- **描く順：**`color_targets` を渡した順（パス 1 → パス 2 → …）、その後に `surfaces`。前に描いた色の絵は、後の色の絵・サーフェスで読める。描かない色の絵は前の中身を残す（作った時は透明な黒）
- **描く物の選び方：**`ColorTargetDraw::views` の `DrawManager*` の物のうち、`target(Some(その色の絵))` の物だけを描く。サーフェス・マスクの `views` は `target(None)` の物だけを描く。1 つの `DrawManager2D` の物を、パスごとに描き分けられる
  - 描く物の順は §10 描画順（`layer`、同じ `layer` は `end` の順）。カメラの大きさは色の絵の大きさ
  - 色の絵は深度なし、マスクなし（`mask()` は使わず警告）。形式は `Rgba8UnormSrgb`（サーフェス・アトラスと同じく線形の値を書き、読むと線形に戻る）
  - **アンチエイリアス（後で足した。Aevon の頼み）：** `create_color_target` は 1 サンプル（アンチエイリアスなし）。`create_color_target_with_samples(width, height, samples)` で MSAA の数を指定して作り、`set_color_target_samples` で替え、`color_target_samples` で読む。使えない数は `UnsupportedSampleCount`（サーフェスの `set_anti_aliasing` と同じ。色の絵の形式で調べる）
    - 中身は、描く所の MSAA の絵と、読む所の 1 枚の絵の 2 つ。その色の絵を描き終えた時（最後のパス）に読む所へまとめる（resolve）。`bind_texture`・写し（backdrop）・`read` が使うのは、まとめた方。写しの前でパスを区切る所でも、まとめてから写す
    - まとめるのは、まとめた絵が要る所だけ（最後のパスと、写しの直前のパス）。`DrawView` を並べた時に、パスごとに絵の全体をまとめ直さない。MSAA の絵はパスをまたいで残るため、読む所の絵は同じになる
    - 数を替えると MSAA の絵を作り直すので、描く所の前の中身は残らない（`clear_color` が `None` でも、次に描く時は透明な黒から）。読む所の絵は、次に描くまで前の中身のまま
    - なぜ：後ろを読む効果のために場面を色の絵に描くと（§10 ここまで描いた物の写し）、その場面の物の縁にサーフェスの MSAA が効かなくなるため（Aevon の後ろのぼかしの層）
  - 誤用（panic、`end_frame_with_color_targets` の始め）：別の `GpuContext` の・消した `ColorTargetId`、同じ色の絵を 2 回、1 つの色の絵の `views` に同じ `DrawManager*` を 2 回
  - 却下案：1 つのフレームで同じ色の絵を何度も描く（物の `target` で描き分けるため、2 回目にも同じ物が描かれる）。使い回したい時は、別の色の絵を作る
  - **使い回し（後で足した。Aevon の頼み）：** `share_color_target(target, with)` で、大きさの同じ 2 枚の色の絵を 1 枚のテクスチャに置く。ID は別のままなので、物の `target` で描き分けられ、同じフレームで両方に描ける。`unshare_color_target` でやめる。`color_targets_share` で確かめる
    - 描くと、同じテクスチャのほかの色の絵の中身も消える。前の中身が要らなくなってから描くように並べるのは、使う側（Lonas は物の結び方から順番を決めない）
    - 描いている色の絵と同じテクスチャの絵を結んだ所は、自分を結んだ時と同じく透明な黒を読む
    - なぜ：効果のパスごとに 1 枚ずつ持つと、画面より大きい絵が何枚も残るため（Aevon の scene の壁紙で 100 MB 以上）
- **何枚かのテクスチャ：**`bind_texture` で 0〜7 番に結ぶ。`texture()`（1 枚・`texture_rects`）はそのまま使え、別の物
  - **決定：アトラスの絵は、そのレイヤーだけの `texture_2d` として結び、端の扱い（伸ばす・繰り返す・折り返す）はシェーダー（`lonas_sample`）で行う。**範囲の外へ出ないよう、端の画素の中心で止める。そのため UV を大きくずらしても隣の絵は見えない（余白が 0 でも）。微分は元の UV から取るため、繰り返しの継ぎ目でミップマップの段がずれない
    - 線形の補間で繰り返す時、継ぎ目の半画素は端の色（反対側の端と混ざらない）
  - 色の絵は、そのままの `texture_2d` として結び、端の扱いはサンプラーで行う
  - 結び方が同じ物どうしだけを 1 回の DrawCall にまとめる。結び方ごとにバインドグループを作る
  - 描いている色の絵・消した色の絵を結んだ所は透明な黒を読む（物ごとに 1 回警告）。解除した `TextureId` は `texture()` と同じく panic
- **ここまで描いた物の写し：**`backdrop(Some(i))` の物は、描く直前の描き先の中身を写した絵を i 番で読む（`bind_texture` の i 番より先）。Lonas はその物の前で描画のパスを区切り、`copy_texture_to_texture` で写す。写す物ごとに 1 回の DrawCall になる
  - **決定：写せるのは色の絵だけ。**サーフェスの描き先は MSAA・FXAA・TAA で形が違い、画面の絵はコピーの元にできないことがあるため。サーフェスでは透明な黒を読み、警告する。後ろを読む効果は、場面を色の絵に描いてからサーフェスへ写す
  - 写しの絵は色の絵ごとに 1 枚（初めて要る時に作る）
- **決定：インスタンスの少ない物だけを描く色の絵は、Compute も間接描画も使わない。**効果のパスは「四角 1 つ」がほとんどで、1 フレームに何十枚も描く。1 枚ごとに Compute のパスと間接描画を記録すると、CPU の時間のほとんどがそれになる（wgpu は間接描画の引数を確かめる Compute のパスも足す。DirectX 12 では `instance_index` を正しくするのに要るため、切れない）
  - その色の絵に描く物が、すべてインスタンス 64 個（`MAX_DIRECT_INSTANCES`）まで、の時に使う。1 つでも多い物があれば、その色の絵は今までどおり Compute を通す
  - CPU が、見えているスロットの番号を「インスタンス番号のリスト」と切り取りの番号に書き、`draw_indexed` で物ごとに描く。シェーダーから見える約束は変わらない
  - `culling_2d` が true でも、視界の外は省かない（絵は同じ。ラスタライザーが捨てる）
- **毎フレームの用意は、変わった所だけ行う。**（サーフェスも同じ）描き先ごとのバッファは前に書いた中身と比べ、違う時だけ転送する。バインドグループは、つなぐ資源がすべて前のフレームと同じなら使い回し、使わなかった物はそのフレームで捨てる
- バインディング：`BindingConfig::textures` から続けて 17 個（+0〜7：`texture_2d<f32>`、+8〜15：`sampler`、+16：`var<uniform>` の `array<LonasTextureInfo, 8>`、256 バイト）。宣言と関数は `lonas::wgsl::textures(&bindings)` が作る

```wgsl
fn lonas_sample(i: u32, uv: vec2<f32>) -> vec4<f32>                           // textureSample と同じく一様な流れで
fn lonas_sample_level(i: u32, uv: vec2<f32>, level: f32) -> vec4<f32>
fn lonas_sample_grad(i: u32, uv: vec2<f32>, ddx: vec2<f32>, ddy: vec2<f32>) -> vec4<f32>
fn lonas_texture_size(i: u32) -> vec2<f32>                                    // 画素。結んでいなければ 0
```

- 試し：`src/render/effect_tests.rs`。横と縦の 2 パスのぼかしを色の絵 2 枚で描き、同じフレームのサーフェスで読む。余白 0 のアトラスで UV を −7〜10 にずらしても、隣の絵が見えない（3 つの読み方 × 線形・最近傍）。写しを続けて 2 回取る。MSAA の色の絵は、斜めの縁に中間の色が出て、写しを取った後も残り、1 に戻すと出ない。使えない数は `UnsupportedSampleCount`

---

## 11. 型・リソース・環境の詳細

### Camera

**決定：2D と 3D で別の型にする。**`DrawManager2D` は `Camera2D`、`DrawManager3D` は `Camera3D` を持つ。

```rust
pub struct Camera2D {
    pub position: Vector2f,
    pub rotation: f32,
    pub zoom: f32,
}

pub struct Camera3D {
    pub position: Vector3f,
    pub rotation: Quaternion,
    pub projection_mode: ProjectionMode, // 透視投影 / 正射影
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
}

pub enum ProjectionMode {
    Perspective,
    // 写す範囲の高さ（ワールドの単位）。幅は描くサーフェスの縦横比から求める（段階 5 で決定）
    Orthographic { height: f32 },
}

// 手系・2D の原点（LonasConfig）が必要なため、DrawManager* のメソッドにする（段階 6 で決定）
impl DrawManager2D { // DrawManager3D も同じ
    pub fn view_projection(&self, id: CameraId, viewport_size: Vector2f) -> Matrix4f; // 現在の値と描く大きさから計算して返す
}

impl DrawManager3D {
    pub fn look_at(&mut self, id: CameraId, target: Vector3f, up: Vector3f); // rotation を計算して設定する
}
```

- **決定（段階 6）：`look_at` と `view_projection` は `DrawManager*` のメソッドにする。**計算に手系・2D の原点が必要で、`DrawManager*` は作るときに `LonasConfig` からその値を写して持つ。カメラは値だけの構造体のまま（構造体リテラルで作れる）
  - 却下案：カメラのメソッドで、設定を引数で受け取る（呼ぶたびに座標系を渡す必要があり、`LonasConfig` と違う値を渡すと描画と食い違う）
  - 却下案：カメラが座標系を持つ（非公開の項目が増え、構造体リテラルで作れなくなる）
- **決定（段階 6）：2D のカメラは、`position` のワールド座標を画面の原点（`Origin2D`）に置き、拡大（`zoom`）と回転（`rotation`）は画面の原点を中心に行う。**2D は深度を使わないため、near / far は -1 / 1（z = 0 が深度の範囲の中に入る）

- **決定：`Camera3D` の向きは `rotation` だけで表す。**注視点で指定したい場合は `look_at(target, up)` が `rotation` を計算して設定する
  - 向きを表す値が 1 つだけなので、どちらを優先するかという問題が起きない
  - `look_at` は呼んだ時点の `position` から計算する。後から `position` を動かしても `target` を向き続けるわけではないため、追いかけるカメラは毎フレーム `look_at` を呼ぶ
  - 却下案：`target` / `up` も項目として持つ（片方を変えたとき、もう片方が古い値のまま残る）
  - 却下案：`Orientation::Rotation` / `Orientation::LookAt` の列挙型で切り替える（向きを読むたびに分岐が必要）
- **決定：ビュー・プロジェクション行列は項目として持たず、Lonas が計算する。**
  - `end_frame` で各 `DrawManager*` のカメラごとに 1 フレーム 1 回計算して GPU に送る（§9）。TAA のずらし（ジッター）もここで加える
  - ユーザーが行列を必要とする場合（マウス位置からの逆変換など）は `view_projection()` で取得する。ジッターは含まない
  - 項目と行列が食い違う状態が起きない
- **決定：カメラは描く大きさ（`viewport_size`）と縦横比（`aspect_ratio`）を持たない。`end_frame` で、そのカメラを描くサーフェスの大きさから求める。**`DrawView::crop` で切り取る場合は、切り取る前の全体の大きさから求める（§11 同じ DrawManager* を複数のサーフェスに描く）
  - 同じ `DrawManager*` でもフレームによって描くサーフェスが変わり得るため、大きさはカメラではなくサーフェスの値として扱う
  - ユーザーはリサイズのときに `gpu.resize` だけを呼べばよい
  - `view_projection()` は描く大きさを引数に取る。`gpu.surface_size(surface)` で取得した値を渡す
  - シェーダーに渡す `Camera::viewport_size`（§11 シェーダーとの約束事）は、描く絵の画素の数。描く解像度の倍率が 1 ならサーフェスの大きさ、そうでなければそれに倍率を掛けた大きさ（§11 描く解像度）
  - 却下案：`viewport_size: Option<Vector2f>` にし、`None` ならサーフェスに合わせる（画面の一部に描く用途に使えそうだが、大きさだけでは描く位置を指定できず、その機能は別に必要になる）
- カメラの削除：**`remove_camera(id)` を用意する。**削除済みの `CameraId` を使った場合は **panic**

### Instance

**決定：2D 用に小さい型を分ける。2D / 3D とも色（`Color`）と表示 / 非表示（`Visibility`）を持つ。**

```rust
pub struct Instance2D {
    pub position: Vector2f,
    pub rotation: f32,
    pub scale: Vector2f,
    pub color: Color,
    pub visibility: Visibility,
}

pub struct Instance3D {
    pub transform: Matrix4f,
    pub color: Color,
    pub visibility: Visibility,
}
```

- `Object2D` は `Instance2D`、`Object3D` は `Instance3D` を受け取る
- **決定：`Visibility` は列挙型にする。**構造体リテラルで意味が読み取れるため。GPU 上では `u32`（`Visible = 1` / `Hidden = 0`）として書き込む

```rust
pub enum Visibility {
    Visible,
    Hidden,
}
```

- 非表示のインスタンスは、視界の外を省く処理（§10）と同じ段階で描画対象から外す
- **決定：インスタンスの `Color` は頂点の色と掛け算で合成する**（`最終の色 = 頂点の色 × インスタンスの色`）

### インスタンス API

**決定：`add_instance` は `InstanceId` を返す（§7 の案を確定）。**`add_instance` だけはメソッドチェーンにならない。

- 存在しない / 別の `Object*` の `InstanceId` を `update_instance` / `remove_instance` に渡した場合は **panic**
- **決定：`InstanceId` はインスタンスの型を型引数に持つ（`InstanceId<Instance2D>` / `InstanceId<Instance3D>`）。**`Object2D` の ID を `Object3D` に渡すと **コンパイルエラー** になる
  - 同じ型の別の `Object*` の ID（例：`Object2D` 同士）は型では区別できないため、これまでどおり `owner` で実行時に検査して panic する
- `InstanceId::object()` で、そのインスタンスを持つ `Object*` の `ObjectId` を読める（§2 Object* の識別子）
  - 却下案：寿命で `Object*` ごとに印を付ける（GhostCell と同じ手法。`Object*` をクロージャの外に出せなくなり、構造体に持たせられない）
  - 却下案：ユーザーが印の型を付ける（`Object2D<Player>`）。同じ印の `Object*` 同士は区別できず実行時の検査が残るうえ、型の表記が長くなる。既定値付きの型引数（`Object2D<M = ()>`）で後から足せるため、今は入れない

### 数学型

**決定：`Matrix4f` / `Vector2f` などの数学型は自前で作る。**外部の数学クレートに依存しない。

**決定：作り方は次のとおり。**名前は一般的な数学クレート（glam など）に合わせ、使い慣れた書き方で書けるようにする。

```rust
Vector2f::new(x, y)        Vector2f::ZERO   Vector2f::ONE   Vector2f::from([x, y])
Vector3f::new(x, y, z)     Vector3f::ZERO   Vector3f::ONE   Vector3f::from([x, y, z])
Quaternion::IDENTITY       Quaternion::from_axis_angle(axis: Vector3f, radians: f32)
Matrix4f::IDENTITY
Matrix4f::from_translation(v: Vector3f)
Matrix4f::from_rotation(q: Quaternion)
Matrix4f::from_scale(v: Vector3f)
Matrix4f::from_trs(translation: Vector3f, rotation: Quaternion, scale: Vector3f)
```

- 演算子（`+` / `-` / `*` など）や他の関数は実装時に必要なものを足す
- 角度はすべてラジアン
- 四角は `Rect { x, y, width, height }`（左上と大きさ）。`Rect::new` / `right` / `bottom` / `intersect`。角の丸い四角は `RoundedRect { rect, radii: [左上, 右上, 右下, 左下] }`（`RoundedRect::new` / `uniform`）。§10 切り取りと §13 カーソルで使う

### ResourceManager（シェーダー・テクスチャ）

**決定：シェーダーとテクスチャは `ResourceManager` に登録し、`Object*` からは登録時に返る ID で参照する。**

```rust
// 決定：ResourceManager は GpuContext とは別の型としてユーザーが持つ。GPU にはアクセスしない
let mut resource_manager = ResourceManager::new(ResourceConfig {
    bindings: config.bindings,             // LonasConfig::bindings と同じ値（下の「つなぐ場所の番号」）
    text: TextConfig { /* §13 CPU 側の設定 */ },
});
let shader_id: ShaderId = resource_manager.register_shader(wgsl_source)?;          // naga で検査し、約束事（§11 シェーダーとの約束事）も調べる。合わなければ Err
let texture_id: TextureId = resource_manager.register_texture(encoded_bytes)?;     // PNG / JPEG など
let texture_id: TextureId = resource_manager.register_texture_rgba(width, height, &rgba_bytes)?; // RGBA の生データ
let texture_id: TextureId = resource_manager.register_texture_bgra(width, height, &bgra_bytes)?; // BGRA の生データ（並びは GPU で直す）
resource_manager.update_texture_rgba(texture_id, &rgba_bytes)?;  // 同じ大きさで中身だけ替える。大きさが合わなければ Err（§11 画像の形式）
resource_manager.update_texture_bgra(texture_id, &bgra_bytes)?;
let frame: ExternalFrame = gpu.import_external_image(ExternalImage::IoSurface(surface))?; // OS が GPU に持つ絵を包む（§11 外の GPU の絵）
let texture_id: TextureId = resource_manager.register_external_texture(frame)?;
resource_manager.update_external_texture(texture_id, next_frame)?;
resource_manager.unregister_shader(shader_id);
resource_manager.unregister_texture(texture_id);
resource_manager.is_shader_valid(shader_id);  // 登録解除済み・別の ResourceManager の ID なら false
resource_manager.is_texture_valid(texture_id);
let (width, height) = resource_manager.texture_size(texture_id); // 登録したテクスチャの大きさ（ピクセル）
resource_manager.shader_uniform_size(shader_id);  // Option<u32>。uniform の配列の要素の大きさ。配列がなければ None（§11 uniform の型の検査）
resource_manager.shader_fits(shader_id, Dimension::D2, VertexLayout::PositionColorUv)?; // 2D / 3D・頂点の形に合うか（§11 シェーダーとの約束事）

object.shader(shader_id);

gpu.end_frame(&mut resource_manager, &mut [ /* SurfaceDraw ... */ ])?;
```

#### GPU との分担

**決定：`ResourceManager` は CPU 側の処理だけを行い、GPU 上の実体（シェーダー・アトラスのテクスチャ）は `GpuContext` が持つ。登録・解除は `end_frame` で GPU に反映する。**

| | `ResourceManager`（CPU のみ） | `GpuContext`（`end_frame` 内） |
|---|---|---|
| シェーダー | ID の発行、WGSL の保持、**naga で WGSL と約束事を検査**して `Result` を返す | 未作成のものから `create_shader_module` で作る |
| テクスチャ | ID の発行、画像の読み込み（RGBA への変換） | アトラス上の配置を決め、ピクセルを `write_texture` で転送し、ミップマップを作る。転送後、`ResourceManager` 側の画像のデータは捨てる |
| 中身の差し替え | 大きさを確かめ、新しい画像を持って書き直しの要求を積む | 同じ配置に転送し直し、ミップマップを作り直す。配置と `texture_rects` の表は変えない |
| BGRA・外の GPU の絵 | 大きさを確かめ、BGRA の画像か `ExternalFrame` を持って登録・書き直しの要求を積む。`ExternalFrame` を作るのは `GpuContext::import_external_image` | 写し元のテクスチャから、描画で並びを直してアトラスの配置へ写す（§11 外の GPU の絵） |
| 解除 | ID を無効にし、解除の要求を積む | GPU 上の実体を破棄し、その ID を使うパイプラインのキャッシュを捨てる |

- `ResourceManager` は登録・解除の要求を溜めておき、`end_frame(&mut resource_manager, ...)` で `GpuContext` が取り出して反映する。そのため引数は `&mut`
- §6 の「GPU リソースの実体は `GpuContext` に集約」と同じ形になる
- アトラス上の配置は `GpuContext` が決める。アトラスの設定（`LonasConfig::texture_atlas`）を `ResourceManager` が知らなくて済む
- `ResourceManager` が GPU に依存しないため、`GpuContext` の作成前に登録したり、別のスレッドで読み込んだりできる（`Send`）
- WGSL のエラーは、wgpu が内部で使う naga で CPU 側から検査できるため、登録の時点で `Result` を返せる（`LonasError` に WGSL のエラーを含める）
- 却下案：`ResourceManager::new(&gpu)` で device / queue の複製を持ち、登録時に GPU 上の実体を作る（`ResourceManager` が GPU に依存し、§6 の集約の方針から外れる）
- 却下案：登録時に `&mut GpuContext` を渡す（呼び出しのたびに `gpu` を借用する必要がある）
- 却下案：`DrawManager*` が `Arc<RwLock<ResourceManager>>` を共有する（§5 で却下したパターン）

#### ID

- `ShaderId` / `TextureId` は **発行元の `ResourceManager` の識別子・番号・世代** を持つ。番号を再利用しても、世代が違えば古い ID と区別できる
- 別の `ResourceManager` の ID が使われた場合は `end_frame` で **panic**（`CameraId` と同じ方式、§5）

#### つなぐ場所の番号

**決定：`ResourceConfig` に `bindings: BindingConfig` を持たせ、`LonasConfig::bindings` と同じ値を渡す。違えば `end_frame` で panic（誤用）。**

- `register_shader` で約束事（つなぐ場所、下の「シェーダーとの約束事」）を調べることと、`shader_uniform_size` に要る。`ResourceManager` は `GpuContext` を知らない（上の「GPU との分担」）ため、番号を自分で持つ
- 却下案：`register_shader(src, &bindings)` のように毎回渡す（呼ぶ側の手間が増え、違う値を渡しても気づけない）
- 却下案：`ResourceManager::new(&gpu)` で受け取る（`GpuContext` より先に作れなくなる。上の却下案と同じ）

#### 登録解除

**決定：`unregister_*` を呼んだ時点で ID を無効にする。無効な ID を持つ `Object*` を描こうとしたら、`end_frame` で panic。**

- `Object*::end` は `ResourceManager` を受け取らないため、`end` の時点では判定できない。`end_frame` が積まれた描画コマンドの ID を `ResourceManager` と比べる

- 削除済みの `CameraId` と同じ扱い（§11 Camera）
- GPU 上の実体は次の `end_frame` で破棄する。wgpu は送信済みのコマンドが使っているリソースを実行が終わるまで生かしておくため、すぐに破棄しても前のフレームの描画とは競合しない
- 却下案：使われなくなるまで解除を遅らせる（`Object*` が `GpuContext` を知らないため、参照の数を正確に数えられない）
- 却下案：`unregister_*` の時点で使用中なら panic（どの `Object*` が使っているかを `ResourceManager` が知る必要がある）

#### 画像の形式

**決定：符号化済みの画像（PNG / JPEG など）と RGBA の生データの両方から登録できる。**

- `register_texture(bytes)`：`image` クレートで読み込む。`image` クレートは Cargo の feature で外せるようにする（外した場合は `register_texture_rgba` のみ）
- `register_texture_rgba(width, height, bytes)`：RGBA 各 8 ビット。`bytes.len() != width * height * 4` なら panic（誤用）
- 読み込みに失敗した場合は `Err`

**決定：`update_texture_rgba(id, bytes)` で、登録した大きさのまま中身だけを替える。**（Aevon の 04d の D-4。`UpdateTexture` のため）

- `bytes.len()` が登録した大きさ（幅 × 高さ × 4）と違えば `Err(TextureSizeMismatch)` で、何も変えない。`register_texture_rgba` と違い `Err` にするのは、大きさが使う側の入力（スクリプトなど）から来るため
- `TextureId` もアトラス上の配置も変わらない。`texture()` で指している `Object*` は書き直さずに、次の `end_frame` から新しい中身で描く
- 反映は次の `end_frame`（登録と同じ）。GPU に置く前に替えた場合は、登録の時に新しい中身を置く。同じフレームに何度替えても書き直しは 1 回で、最後に渡した中身を使う
- 解除済みの ID・別の `ResourceManager` の ID は panic（`texture_size` と同じ）。替えた後、反映の前に解除したら、書き直しも取り消す
- 却下案：大きさを変えられるようにする（アトラスの配置をし直すことになり、解除して登録し直すのと同じ）

**決定：B, G, R, A の並びの生データも受け取る。`register_texture_bgra(width, height, bytes)`・`update_texture_bgra(id, bytes)`。**（Aevon の 04d の 15 の 2。OS の動画の絵は BGRA のため）

- 長さの扱い（登録は panic、差し替えは `Err(TextureSizeMismatch)`）・反映の時期は RGBA と同じ。色も sRGB の値として扱う
- 並びは GPU で直す。`end_frame` で、そのテクスチャ専用の `Bgra8Unorm` のテクスチャ（写し元）へ `write_texture` で転送し、描画でアトラスの配置へ写す（下の「外の GPU の絵」と同じ写し方）。CPU で並べ替える分と、余白を付ける分（RGBA の道は CPU で余白を足す）がなくなる。転送する量は RGBA と同じ
- 写し元は同じ大きさのまま使い回す。RGBA で替えたら手放す。写し元の分（幅 × 高さ × 4 バイト）だけ GPU のメモリを多く使う
- どの `register_*` で登録した `TextureId` でも、どの `update_*` でも替えられる（RGBA で登録して BGRA や外の絵で替えてよい）
- 却下案：アトラスとは別の `Bgra8Unorm` のテクスチャとして持つ（シェーダーが 1 つのアトラスから読む約束（§11 TextureAtlas）が崩れ、`Object*` に貼る所を変える必要がある）

#### 外の GPU の絵

**決定：OS が GPU の上に持つ絵（動画を解いた絵など）を、CPU を通さずにテクスチャの中身にできる。**（Aevon の 04d の 15。4K・60 コマの動画で、CPU の並べ替えと転送が重いため）

```rust
// OS ごとの絵の札。持ち主は使う側。形は B, G, R, A 各 8 ビット・1 枚、色は sRGB の値
#[non_exhaustive]
pub enum ExternalImage {
    IoSurface(NonNull<c_void>),        // macOS：IOSurfaceRef（CVPixelBufferGetIOSurface）。'BGRA'・平面 1 枚
    D3D11SharedHandle(*mut c_void),    // Windows：D3D11 のテクスチャの共有の NT ハンドル。DXGI_FORMAT_B8G8R8A8_UNORM・1 枚・MSAA なし
}

let frame: ExternalFrame = gpu.import_external_image(ExternalImage::IoSurface(surface))?; // 使えなければ Err(UnsupportedExternalImage)
let (width, height) = frame.size();
let texture = resource_manager.register_external_texture(frame)?;   // 収まらない・満ちている時は register_texture と同じ Err
resource_manager.update_external_texture(texture, next_frame)?;     // 大きさが違えば Err(ExternalTextureSizeMismatch)
object.texture(texture);                                            // 貼る所は今のまま
```

- **2 段に分ける。**絵を wgpu のテクスチャに包む所（`GpuContext::import_external_image`）は GPU のデバイスが要り、バックエンドによって使えるかが決まる。`ResourceManager` は GPU を知らない（§11 GPU との分担）ため、包んだ物（`ExternalFrame`）を受け取る。包むのは呼んだ時にすぐ行い、使えなければその場で `Err` を返す
- **包み方：**
  - macOS（Metal）：IOSurface から `newTextureWithDescriptor:iosurface:plane:` で `MTLTexture`（`BGRA8Unorm`）を作り、wgpu-hal の `texture_from_raw` と `Device::create_texture_from_hal` で wgpu のテクスチャにする。`MTLTexture` が IOSurface を参照し続ける。写しは作らない
  - Windows（DirectX 12）：`ID3D12Device::OpenSharedHandle` で NT ハンドルを `ID3D12Resource` として開き、同じく wgpu のテクスチャにする。開いた後もハンドルは使う側の物（閉じるのは使う側）
  - **決定：Windows は DirectX 12 で開く。Vulkan では取り込まない。**D3D11 の共有テクスチャは D3D12 で開くのが一番短い道で、追加のクレートが要らない（`windows` クレートは wgpu-hal と同じ版）。Vulkan で取り込むには `VK_KHR_external_memory_win32` と専用のメモリの割り当てを Lonas が持つ必要があり、wgpu に口がない。`Backend::Auto` の Windows で Vulkan が選ばれた場合は `Err` になるため、外の絵を使うなら `Backend::DirectX12` を指定する
  - それ以外（Metal 以外での IOSurface、DirectX 12 以外での共有ハンドル、Linux など）、形が違う（'BGRA' 以外・平面が 2 枚以上・配列・MSAA）、開けない → `Err(UnsupportedExternalImage { reason })`。使う側は CPU の道（`update_texture_bgra` など）に戻る
- **アトラスへは GPU の描画で写す。**`end_frame` で、外の絵を写し元にして、アトラスの配置（余白を含む）へ全画面の三角形を 1 つ描く。`textureLoad` で読むため値は補間されず、範囲の外は端の画素になる（§11 にじみ対策）。`Bgra8Unorm` で読んだ sRGB の値を線形に直して返し、sRGB のアトラスに書く時に戻るため、値は変わらない（テストで 0〜255 のすべてが同じ値に戻ることを確かめた）。この後、ミップマップを作る（§11 ミップマップ）
  - CPU は絵の画素に触れない。GPU の上で 1 回写す（4K で 33 MB を読んで書く）。写さずに外の絵をそのままシェーダーに渡すと、シェーダーが読むアトラスが 1 つという約束（§11 TextureAtlas）と、バッチング（§10）が崩れるため
  - 4K の絵を置くには、アトラスの `size` が余白を含めて 3840 より大きい必要がある（例：4096）。収まらなければ登録が `Err(TextureTooLarge)`
- **絵を持つ期間：**Lonas は渡された絵を、次にそのテクスチャの中身を替えるか解除するまで持つ（`ExternalFrame` の中の wgpu のテクスチャが元の絵を参照する）。写しは作らない
  - 使う側は、絵を `update_external_texture` に渡した後、**その後の `end_frame` が返るまで、絵の中身を書き換えない**。Lonas が絵を読むのは `end_frame` の中で送る GPU の命令の中のため。動画なら、前のフレームの絵（CVPixelBuffer など）を 1 フレーム多く持っておけばよい
  - Windows では、D3D11 側の書き込み（Media Foundation のデコード・コピー）が GPU で終わってから `update_external_texture` を呼ぶ（キー付きミューテックスなどの同期は Lonas は行わない）
- **同じ絵の使い回し：**`ExternalFrame` は `Clone`。使う側が同じ共有テクスチャ（IOSurface）の中身だけを書き換えて使い回すなら、初めに包んだ物を持っておき、毎回 clone を渡せる。DirectX 12 では `OpenSharedHandle` を毎フレーム呼ぶと、Windows が数えるプロセスの GPU メモリが増え続ける（実際のメモリは増えない）
  - Lonas は写した後、絵を `COMMON` の状態に戻す（D3D11 と共有する資源を相手に渡す時の状態。wgpu では `TextureUses::PRESENT`）
  - 包んだ物は、包んだ `GpuContext` でだけ使える
- 同じフレームに何度替えても写すのは 1 回で、最後に渡した絵を使う（`update_texture_rgba` と同じ）。前に渡した `ExternalFrame` は手放す
- `ExternalFrame` は `Send`。`ExternalImage` は生のポインターを持つため `Send` ではない（包むのは `GpuContext` のあるスレッドで行う）
- 使う側の型（objc2・windows クレート）を公開の型に出さない。生のポインターで受けるため、使う側はどの版の objc2・windows を使っていてもよい
- 試し：`examples/external_texture.rs`（macOS）。3840×2160 の BGRA の IOSurface 3 枚を毎フレーム差し替えて描く。手元（2026-12-19、Apple シリコンの Mac、release）で、外の絵の道はプロセスの CPU 7%（1 フレーム 1.1 ms）、BGRA の道は 32%（5.4 ms）、CPU で RGBA に並べ替える道は 87%（14.4 ms）。どれも 60 fps
- 却下案：`register_external_texture(&gpu, image)` のように `ResourceManager` の関数に `GpuContext` を渡す（§11 GPU との分担の却下案と同じ。`ResourceManager` が GPU に依存する）
- 却下案：使えるかを問い合わせる関数を別に置く（`import_external_image` の `Err` で分かる。最初の 1 回で `Err` なら CPU の道に切り替えればよい）

### TextureAtlas

**決定：登録したテクスチャは `TextureAtlas` のレイヤーに詰め込んで格納する。**

- **構成**：1 枚の画像（アトラス）に複数のテクスチャを詰め込み、さらにそのアトラスを z 方向に重ねたテクスチャ配列（`texture_2d_array`）の各レイヤーとして持つ。x・y でアトラス内の位置、z でレイヤーを表す
- アトラスにまとめることでテクスチャの切り替えが不要になり、レイヤーで枚数を増やせるため、大量のテクスチャを 1 つのバインディングで効率よく扱える（バッチング（§10）を崩さない）
- **アトラスの大きさ・レイヤー数などはすべて `LonasConfig` で指定する**（下記 `TextureAtlasConfig`）
- アトラス・サンプラーは `GpuContext` が 1 つ持ち、サーフェス・`DrawManager*` 間で共有する

#### Object* への指定

**決定：`Object*` に指定できるテクスチャは 1 つのみ。**複数必要な場合は `Object*` を分ける。

```rust
impl Object2D { // Object3D も同じ
    pub fn texture(&mut self, id: TextureId) -> &mut Self; // 「高頻度ではないが描画中でも呼ばれる」区分
}
```

- 同値の扱いは `shader()` などと同じ（§11 同値の設定の扱い）
- 複数が要る時は `Object2D::bind_texture` で 0〜7 番に結ぶ（§10 色の絵）

#### UV の変換

**決定：Lonas は GPU に書き込むインスタンスのデータに、その `Object*` のテクスチャの番号（`texture_slot`）を自動で付ける。番号からアトラス上の範囲とレイヤーを引く表（`texture_rects`）を `GpuContext` が持ち、UV の変換はユーザーのシェーダーで行う。**

```wgsl
// GPU 上のインスタンスのデータに Lonas が付け足す項目
texture_slot: u32,    // テクスチャの番号。0 は未指定（下記）
uniform_index: u32,   // uniform の配列の番号（§11 uniform）

// Lonas が用意する表（番号は BindingConfig::texture_rects）
struct TextureRect {
    rect: vec4<f32>,  // アトラス上の範囲（xy = 左上の UV、zw = 大きさの UV）。余白は含まない
    layer: u32,       // レイヤー番号
}
@group(G) @binding(B)
var<storage, read> texture_rects: array<TextureRect>;

// ユーザーのシェーダー
let t = texture_rects[inst.texture_slot];
let uv = t.rect.xy + in.uv * t.rect.zw;
let color = textureSample(atlas, atlas_sampler, uv, t.layer);
```

- `texture_slot` は `TextureId` の番号（§11 ResourceManager の ID）。`ResourceManager` が登録の時点で発行するため、`Object*::end` の時点で分かる
- アトラス上の配置は `end_frame` で決まる（§11 GPU との分担）。`GpuContext` は配置を決めたときに `texture_rects` の該当する番号を書き込む。そのため、インスタンスにアトラス上の範囲を直接入れることはできない
- `texture_rects` は番号の最大値まで大きくする（大きくするときは新しいバッファにコピー）。登録を解除した番号は、再利用されるまで古い値を残す（無効な `TextureId` を使う `Object*` は `end_frame` で panic するため、読まれない、§11 登録解除）
- バッチング（§10）で別々のテクスチャの `Object*` が 1 回の DrawCall にまとまっても、インスタンスごとに区別できる
- 頂点には手を加えないため、テクスチャを変えても頂点（Static を含む）を書き直さなくてよい。書き直すのはインスタンス（常に Dynamic、§6）の `texture_slot` のみ
- インスタンス 1 つあたり 8 バイト増える（`texture_slot` と `uniform_index`）
- アトラス・サンプラー・`texture_rects` のバインディング番号は `BindingConfig` で公開する（§11 バインドグループ・バインディング番号）
- 却下案：インスタンスに範囲（`tex_rect` / `tex_layer`）を直接入れる（シェーダーでの参照は一段少ないが、配置が `end_frame` で決まるため、`end` の時点では範囲が分からない）
- 却下案：頂点の転送時に Lonas が UV を書き換える（レイヤー番号を頂点に追加する必要があり、テクスチャを変えると Static の頂点まで書き直すことになる）

#### texture() を呼ばなかった Object*

**決定：アトラスの先頭に「テクスチャ未指定」を表すピンク紫（`#FF00FF`）の 1 画素を予約する。`texture_rects` の番号 0 をその画素の範囲とし、`texture()` を呼ばなかった `Object*` のインスタンスは `texture_slot = 0` にする。**

- `TextureId` の番号は 1 から発行する

- テクスチャを使うシェーダーで `texture()` を指定し忘れた場合に、画面上ですぐ気付ける
- テクスチャを使わない `Object*` は、テクスチャをサンプルしないシェーダーを使う
- 予約した画素の周りにも通常のテクスチャと同じ余白を付ける（下記）

#### 詰め込み方

**決定：棚（shelf）方式で詰め込む。**

- アトラスを高さごとの棚に分け、各棚に左から順にテクスチャを置く。登録するテクスチャの高さに合う棚がなければ、新しい棚を下に作る
- 登録解除で空いた場所は同じ棚の中で再利用する。一番下の棚が空になったら棚ごと解放する（途中の棚は空になっても残し、高さが収まる別のテクスチャに使う）
- アトラスの詰め直しは行わない（配置済みのテクスチャの位置は変わらない）
- 配置は `end_frame` で `GpuContext` が決める（§11 GPU との分担）
- 却下案：ギロチン方式（大きさがばらばらなときに詰め込み効率はよいが、解除時の結合が複雑）

#### にじみ対策：余白

**決定：各テクスチャの周りに `TextureAtlasConfig::padding` 画素の余白を付け、余白には端の画素を複製して埋める。**

- 線形補間で隣のテクスチャの色がにじむのを防ぐ（端で `ClampToEdge` と同じ見た目になる）
- `texture_rects` の範囲は余白を含まない

#### ミップマップ

**決定：ミップマップに対応し、段数は `TextureAtlasConfig::mip_level_count` で指定する。**`1` ならミップマップなし。

- 縮小したときに隣のテクスチャとにじまないよう、配置位置と余白を `2^(mip_level_count - 1)` 画素の倍数に切り上げる
- ミップマップは `end_frame` で、登録したテクスチャの範囲（余白を含む）だけ GPU で作る
  - **段階 7 の実装：**1 つ上の段を線形補間で読む描画のパスで作る。作る段の画素の中心は 1 つ上の段の 2×2 の画素の境目に当たるため、線形補間でちょうど 4 つの平均になる。sRGB のフォーマットのため、平均は線形の値で取られる
  - **決定（段階 7 の決め方を変えた）：ミップマップの作成と、BGRA・外の絵の写しの命令は、`end_frame` のそのフレームの encoder に記録し、テクスチャごとには `submit` しない。**動画などで毎フレーム中身を替えるテクスチャがあっても、`submit` はフレームに 1 回のまま（§9 の 7）。段数が 1 で RGBA だけなら、命令は何も記録しない（`queue.write_texture` だけ）
    - `queue.write_texture` で書いた画素は、次の `submit` の命令より先に GPU に届く。そのため「書く → その範囲のミップマップを作る・写す」の順は、1 つの encoder にまとめても守られる
    - 逆の順が要るのは、同じフレームの登録でレイヤーを増やす時だけ：古い絵から新しい絵へのコピー（命令）の後に、新しい絵へ書く（`write_texture`）。この時だけ、コピーまでを記録した encoder をその場で送り、新しい encoder に替えて続ける。送らずに続けると、コピーが新しい中身を古い中身で上書きする
    - 以前の決め方：テクスチャごとに自分の encoder ですぐに送る（同じフレームの後の登録でレイヤーを増やしたときに、作り終えた内容をコピーできるようにするため）。順は守られるが、中身を替えたテクスチャの数だけ `submit` が増える
- 段数が多いほど余白が増え、アトラスに詰め込める量が減る

#### 容量を超えた場合

**決定：レイヤーが足りなくなったら `max_layers` まで増やし、それを超えたら `register_texture*` が `Err(TextureAtlasFull)` を返す。**（Aevon の 04d の D-5。前は panic）

- 最初は `initial_layers` 枚で作る。足りなくなったら、より多いレイヤーのテクスチャ配列を作り直し、既存の内容を GPU 上でコピーして差し替える（§6 の Dynamic の拡張と同じ考え方）。増やす量は `LonasConfig::dynamic_growth_factor` と同じく倍率で決める
- **決定：置き場所は登録のとき（`ResourceManager` の中）に決める。**`end_frame` まで待たずに、満杯をその場の `Err` で知らせるため。そのため `ResourceConfig::texture_atlas` に `LonasConfig::texture_atlas` と同じ値を渡す。2 つが違えば `end_frame` で panic
- `max_layers` を超える場合は `Err(LonasError::TextureAtlasFull { width, height })`。そのテクスチャは登録されない。解除したテクスチャの場所は次の登録で使い直す
- 1 つのテクスチャが余白を含めて 1 レイヤーに収まらない場合は `Err(LonasError::TextureTooLarge { width, height, max })`
- GPU のレイヤーは、置き場所が新しいレイヤーに入ったときに `end_frame` で増やす

#### 1 枚ずつ置くテクスチャ

**決定：`TextureAtlasConfig::separate` を渡すと、大きいテクスチャはレイヤーに詰めず、そのテクスチャだけの画像に置く。**（Aevon の壁紙のメモリ。4K の絵は 4096 のレイヤーを 1 枚ずつ使い、半分近くが余っていた）

- 使う側は変わらない。`TextureId`・`texture()`・`bind_texture`・`update_texture_*`・外の GPU の絵のどれもそのまま使え、シェーダーも書き直さない
- 画像はレイヤー 1 枚の `texture_2d_array`。形式・余白・ミップマップ・端の扱いはレイヤーに詰める時と同じで、`texture_rects` の範囲だけがその画像の中のもの（レイヤーは 0）になる
- `texture()` で指した `Object*` を描く時は、アトラスの場所にその画像を結ぶ。結び方が違うので、別の大きい絵を指す `Object*` とは 1 回の DrawCall にまとまらない。小さい絵はこれまで通りまとまる
- 解除したら、その画像はすぐに手放す（アトラスのレイヤーは増えたら減らない）
- 却下案：詰め方を変える・レイヤーを増やす倍率を下げる（4K の絵は、どう詰めても 4096 のレイヤーに 1 枚しか入らない）

#### ミップマップを作らないテクスチャ

**決定：`register_texture_rgba_with`・`register_texture_bgra_with`・`register_external_texture_with` に `TextureOptions { mipmaps: false }` を渡すと、そのテクスチャだけミップマップを作らない。**（Aevon の最適化の案 その 4 の G2。動画の絵は 1 秒に 60 枚替わり、そのたびに下の 3 段を 1 段ずつ別のパスで作り直していた。wgpu はパスごとに GPU への命令の束を 2 個出すので、動画 1 枚につき束が 6 個増えていた）

```rust
let options = TextureOptions { mipmaps: false };
let texture_id: TextureId = resource_manager.register_texture_bgra_with(width, height, &bgra_bytes, options)?;
```

- **そのテクスチャは、大きさによらず 1 枚ずつ置く**（§11 1 枚ずつ置くテクスチャ）。画像は 1 段だけで作る。アトラスのレイヤーは、段数を絵ごとに変えられないため
- 中身を替えた時（`update_texture_*`・`update_external_texture`）も、ミップマップを作り直さない。BGRA・外の絵の写し（1 パス）は、これまで通り
- 使う側は変わらない。`TextureId`・`texture()`・`bind_texture` はそのまま使え、シェーダーも書き直さない。サンプラーはアトラスと同じ（1 段しか無い画像なので、いつも元の段を読む）
- **見た目：元の大きさより小さく描くと、ミップマップがある時より粗く（ちらついて）見える事がある。**元の大きさ以上で描く時は、画素は変わらない。毎フレーム中身を替え、ほぼ元の大きさで描く絵（動画）のための口
- メモリは、ミップマップの分（約 3 分の 1）だけ少ない
- **1 枚ずつ置けない時は、選び方によらず、いつもの置き方（ミップマップあり）になる：**`TextureAtlasConfig::separate` が `None` の時。1 枚ずつ置ける大きさ（`max_size`）を超える時は、いつもと同じ `Err(TextureTooLarge)`
- `mipmaps: true` は、`register_texture_*`・`register_external_texture` と同じ
- `TextureOptions` に既定値は設けない（§3）
- 却下案：登録した後で切り替える口（`set_texture_mipmaps`）。画像を作り直すか、画像の見え方（ビュー）を差し替える事になり、それを結んだ束の作り直しが要る。登録の時に決めれば、どちらも要らない
- 却下案：`TextureAtlasConfig::mip_level_count` を 1 にする。全部のテクスチャのミップマップが無くなる
- 却下案：3 段を 1 回のパスで作る。パスは 3 回から 1 回になるが、0 にはならず、シェーダーの書き直しが要る

#### 圧縮したままのテクスチャ

**決定：`register_texture_compressed` で、ブロック圧縮（BC1・BC2・BC3・BC7）の絵を、解かずに GPU に置けるようにする。**（Aevon の scene の壁紙のメモリ。絵の多くは DXT で入っていて、RGBA に解いて置くと 4〜8 倍になっていた）

```rust
if gpu.supports_compressed_textures() {
    let texture_id = resource_manager.register_texture_compressed(CompressedImage {
        format: CompressedFormat::Bc3,
        width, height,                // 見せる大きさ
        sheet_width, sheet_height,    // 箱の並びの大きさ（4 の倍数）。絵はこの左上
        levels: &[&level0, &level1],  // 大きい順のミップマップ
    })?;
}
```

- 使えるかは GPU による（`TEXTURE_COMPRESSION_BC`。あれば頼む機能で、必須にしない）。使えない GPU では、使う側が解いて `register_texture_rgba` を呼ぶ。確かめずに登録すると `end_frame`・`flush_resources` で panic（誤用）
- 使う側は変わらない。`TextureId`・`texture()`・`bind_texture` はそのまま使え、シェーダーも書き直さない。色は RGBA と同じく sRGB の値
- **大きさによらず 1 枚ずつ置く**（§11 1 枚ずつ置くテクスチャ）。アトラスのレイヤーとは形式が違うため。`TextureAtlasConfig::separate` が `None` でも使える（大きさの上限は `max_size`、`None` なら `size`）
- **ミップマップは、渡した段だけを使う。**圧縮の形式は描画で書けず、Lonas は作れない。段が 1 つなら、小さく描くと粗く見える事がある
- **余白は付けない。**`sheet` の、見せる大きさの外にある画素は、`lonas_sample` の仲間では読まれない（端の画素の中心より外を読まない）。`texture()` の絵を自分で読むシェーダーでは、右と下の端で、隣の画素が半分まで混ざる。下の段では、端の画素に外の画素が混ざっている事がある。気になる時は、外を端の画素と同じにしておく
- 中身は替えられない（`update_*` は `Err(CompressedTextureUpdate)`）。登録し直す
- 大きさ・段の数・バイト列の長さが合わなければ panic（`register_texture_rgba` と同じ、誤用）
- 却下案：GPU で圧縮し直してミップマップを作る。圧縮のシェーダーが要り、画質も落ちる

#### TextureAtlasConfig

```rust
pub struct TextureAtlasConfig {
    /// 1 レイヤーの幅・高さ（画素、正方形）
    pub size: u32,
    /// 最初に作るレイヤー数
    pub initial_layers: u32,
    /// レイヤー数の上限。超えたら register_texture* が Err(TextureAtlasFull)
    pub max_layers: u32,
    /// 各テクスチャの周りの余白（画素）。mip_level_count に合わせて切り上げる
    pub padding: u32,
    /// ミップマップの段数。1 ならミップマップなし
    pub mip_level_count: u32,
    /// 拡大・縮小時の補間
    pub filter: FilterMode, // Nearest / Linear
    /// 大きいテクスチャを、レイヤーに詰めずに 1 枚ずつ置く。None ならすべてレイヤーに詰める
    pub separate: Option<SeparateTextureConfig>,
}

pub struct SeparateTextureConfig {
    /// 画素の数（幅 × 高さ）がこれ以上なら 1 枚ずつ置く。1 レイヤーに収まらないものも 1 枚ずつ置く
    pub min_pixels: u32,
    /// 余白を含めた幅・高さの上限（画素）
    pub max_size: u32,
}
```

- フォーマットは `Rgba8UnormSrgb` で固定（`register_texture_rgba` も sRGB の値として受け取る。§11 色）
- 値の検査（`GpuContext::new`）：
  - `size` / `max_layers` がアダプターの上限（`max_texture_dimension_2d` / `max_texture_array_layers`）を超える → `Err`（環境に起因、§11 エラーの方針）
  - `separate` の `max_size` が `max_texture_dimension_2d` を超える → `Err`
  - `initial_layers` が 0、または `max_layers` より大きい → panic
  - `mip_level_count` が 0、または `size` から作れる段数（`floor(log2(size)) + 1`）より多い → panic

### uniform

**決定：uniform を渡す関数を用意する。**高頻度で呼ばれる可能性があるため、前の値を保持して比較し、**同値の場合は無視する**。

- 同値の場合に警告は出さない（高頻度で呼ぶことを想定した関数のため）
- uniform は用途別のメモリ空間とは別に、`DrawManager*` × `ShaderId` ごとの配列として置く（§6 uniform の領域）
- **決定：uniform は `Object*` ごとに渡す。渡せる型は `bytemuck` の `Pod` を満たす型。**

```rust
impl Object2D { // Object3D も同じ
    pub fn uniform<T: bytemuck::Pod>(&mut self, value: &T) -> &mut Self;
}
```

- 前の値とはバイト列として比較する（`Pod` のため可能）

#### バッチングとの両立

**決定：uniform は storage バッファの配列としてシェーダーに渡し、Lonas がインスタンスのデータに配列の番号（`uniform_index`）を付け足す。**

`Object*` ごとに uniform のオフセットを切り替える方式では、1 回の DrawCall（`multi_draw_indexed_indirect`）にまとめた `Object*` の間で uniform を切り替えられず、バッチング（§10）が崩れる。
そこで、テクスチャの `texture_slot`（§11 TextureAtlas）と同じく、インスタンスのデータに番号を付けて区別する。

```wgsl
// ユーザーのシェーダー（番号は BindingConfig::uniform）
struct MyUniform { ... }
@group(G) @binding(B)
var<storage, read> uniforms: array<MyUniform>;

let u = uniforms[inst.uniform_index];
```

- `uniform_index` は `Object*` に割り当てた配列の要素の番号で、`DrawManager*` が `end` の時点で割り当てる（§6 uniform の領域）。uniform の値が変わっても番号は変わらないため、インスタンスを書き直さなくてよい
- 却下案：uniform を持つ `Object*` はまとめない（`var<uniform>` のまま書けて、どの環境でも動くが、uniform を使う `Object*` の数だけ DrawCall が増える）
- 却下案：uniform を `ShaderId` ごとに 1 つだけ共有する（`Object*` ごとの値を持てない）
- 頂点シェーダーで storage バッファを読めない環境（OpenGL ES 3.0 など）は対象外（§8）

#### 型の検査

- 要素の間隔と大きさは、シェーダーを naga で解析して求める（§11 ResourceManager）。`BindingConfig::uniform` の位置にある変数の配列の要素の型を見る
- `T` の大きさ（`size_of::<T>()`）が WGSL の要素の型の大きさと違う場合は **panic**。Lonas は要素の間隔に合わせて詰め物を入れて書き込む
  - **段階 7 の実装：**判定は `end_frame` で行う（`Object*::end` はシェーダーの解析結果を持たないため）。コピーの制約のため、どちらの大きさも 4 バイトの倍数に切り上げて比べる
  - uniform を使わないシェーダーの uniform のバインディングには、すべて 0 の小さなバッファを置く
- シェーダーの `BindingConfig::uniform` の位置に変数がない、または `var<storage, read>` の配列でないのに `uniform()` を呼んだ場合は `end_frame` で **panic**（段階 7 の実装）
- シェーダーを変えた場合（`shader()`）、uniform の要素を新しいシェーダーの配列に割り当て直す（§2 end 時の更新条件）。大きさが違えば上記と同じく panic

**決定：`ResourceManager::shader_uniform_size(ShaderId) -> Option<u32>` で、uniform の配列の要素の大きさ（バイト）を読める。配列がなければ `None`。**（Aevon の 05-review の 5-3）

- 上の panic を、使う側が `uniform()` / `shader()` の前に避けられるようにする。`end_frame` と同じく 4 バイトの倍数に切り上げて比べればよい
- 値は naga で求めた要素の型の大きさ（`vec3` の境界の詰め物を含む）。間隔（stride）ではない
- 解除済みの ID・別の `ResourceManager` の ID は panic

### バインドグループ・バインディング番号

**決定：シェーダーに公開するバインドグループ・バインディング番号（カメラ / インスタンス / インスタンス番号のリスト / テクスチャ / uniform）は `LonasConfig` で指定する。**ユーザーが書くシェーダー（§10）と番号を合わせるため。

**決定：公開するものごとに、グループと番号の組（`BindingSlot`）で指定する。**

```rust
pub struct BindingSlot {
    pub group: u32,
    pub binding: u32,
}

pub struct BindingConfig {
    pub camera: BindingSlot,             // var<uniform> の Camera（§11 シェーダーとの約束事）
    pub instances: BindingSlot,
    pub instance_order: BindingSlot,     // インスタンス番号のリスト（§10）
    pub atlas_texture: BindingSlot,      // §11 TextureAtlas
    pub atlas_sampler: BindingSlot,
    pub texture_rects: BindingSlot,      // テクスチャの番号 → アトラス上の範囲の表（§11 TextureAtlas）
    pub glyph_atlas_r8: BindingSlot,     // グリフのアトラス（§13 グリフのアトラス）。Bitmap / Sdf
    pub glyph_atlas_rgba: BindingSlot,   // Msdf
    pub glyph_sampler: BindingSlot,      // 線形補間
    pub glyph_rects: BindingSlot,        // グリフの番号 → アトラス上の範囲の表
    pub uniform: BindingSlot,            // var<storage, read> の配列（§11 uniform）
    pub previous_camera: BindingSlot,    // TAA（§11 アンチエイリアス）。前のフレームの Camera
    pub previous_instances: BindingSlot, // TAA
    pub clips: BindingSlot,              // 切り取りの表（§10 切り取り）
    pub instance_clips: BindingSlot,     // インスタンスごとの切り取りの番号（instance_order と同じ並び）
    pub masks: BindingSlot,              // マスクのテクスチャ配列（texture_2d_array<f32>）
    pub textures: BindingSlot,           // bind_texture の 8 枚から続けて 17 個（§10 色の絵）
}
```

- 切り取りの 3 つは、`lonas::wgsl::clip(&bindings)` が宣言する。使わないシェーダーでも番号は合わせて指定する

- 更新の頻度ごとにグループを分ける（例：カメラはフレームごと、uniform は `DrawManager*` × シェーダーごと）といった最適化をユーザーが選べる
- 値の検査（`GpuContext::new`）：
  - 同じ `BindingSlot` が 2 つ以上ある → panic
  - `group` がアダプターの上限（`max_bind_groups`）以上 → `Err(LimitExceeded)`
- TAA 用の 2 つは、TAA を使わない場合もシェーダーと番号を合わせるために指定する（TAA 以外のサーフェスでは前のフレームと同じ値を置く）
- 却下案：グループは Lonas が 1 つに固定し、番号だけを指定する（更新の頻度ごとにグループを分けられない）

### シェーダーとの約束事

ユーザーが書くシェーダー（§10）と Lonas の間で、次の並び方を固定する。

#### WGSL の struct の提供

**決定：Lonas は下記の struct の WGSL の定義を文字列 `lonas::wgsl::STRUCTS` として公開する。ユーザーは自分の WGSL の先頭につなげて登録する。**

```rust
let src = format!("{}{}", lonas::wgsl::STRUCTS, MY_WGSL);
let shader = resource_manager.register_shader(&src)?;
```

- バインディングの宣言（`@group` / `@binding`）は番号が `BindingConfig` 次第のため、ユーザーが書く
- **決定：`end_frame` でシェーダーを作るとき、naga で各バインディングの型の大きさを検査し、下記と合わなければ panic する。**`BindingConfig` の位置にある変数の型（`instances` の配列の要素、`camera` の struct など）の大きさを見る。書き間違いを、表示が崩れる前に見つけられる
- 却下案：DESIGN.md に並び方を書くだけにする（ユーザーが struct を書き間違えても表示が崩れるだけで、原因が分かりにくい）
- 却下案：`register_shader` が自動で先頭につなげる（ユーザーの WGSL だけを読んでも定義の場所が分からず、naga のエラーの行番号もずれる。ユーザーが同じ名前を使うと衝突する）

**決定：約束事のうち、2D / 3D・`VertexLayout` に依らない所は `register_shader` でも調べ、合わなければ `Err(InvalidShader)` にする。**（Aevon の 04d の D-4。合わないシェーダーが描く時に止まらないように）

| 調べること | 合わない時に `end_frame` で起きること |
|---|---|
| `@vertex` と `@fragment` の入口の関数が 1 つずつ（`@compute` はあってもよい） | パイプラインを入口の名前を指定せずに作るため、作れずに止まる |
| 頂点シェーダーの入力の `@location` が 0〜3 で、型が `f32` のスカラーかベクトル（下の「頂点」） | 同上 |
| フラグメントシェーダーが `@location(0)` を `f32` のベクトルで書く | 同上 |
| フラグメントシェーダーの `@location` の入力が、頂点シェーダーの同じ `@location` の出力と型・補間の指定まで同じ | 同上 |
| `BindingConfig` の位置にある変数の種類と大きさ（`camera` は 224 バイトの `var<uniform>`、`instances` は要素が 48 か 96 バイトの `var<storage, read>` の配列、`uniform` は `var<storage, read>` の配列、テクスチャは `texture_2d_array<f32>`、サンプラーは比較しない `sampler` など） | 上の大きさの検査の panic か、パイプラインを作れずに止まる |
| `BindingConfig` のどこでもない場所の変数を、入口の関数が使っていない（使わない宣言はよい） | パイプラインのレイアウトにないため、作れずに止まる |

- `end_frame` の大きさの検査（上）はそのまま残す。`ResourceConfig::bindings` と `LonasConfig::bindings` が同じ（§11 つなぐ場所の番号）なら、`register_shader` に通ったシェーダーはここで止まらない
- `lonas::wgsl::text_shader` の作るシェーダーは、どの描き方・次元でも通る

**決定：2D / 3D・`VertexLayout` に依る所は、`ResourceManager::shader_fits(ShaderId, Dimension, VertexLayout) -> Result<(), LonasError>` で調べる。合わなければ `Err(IncompatibleShader)`。**

- 登録の時には、そのシェーダーをどの `DrawManager*` の `Object*` に使うかが分からないため、使う側が `shader()` の前に呼ぶ
- 調べること：`instances` / `previous_instances` の要素の大きさが `Dimension` に合う（2D は 48、3D は 96 バイト）・頂点シェーダーが読む `@location` が `VertexLayout` にある
- `register_shader` と `shader_fits` の両方に通れば、シェーダーの約束事による `end_frame` の panic は起きない（uniform の大きさは `shader_uniform_size` で別に確かめる）
- `Dimension` は `lonas::wgsl::Dimension`（`text_shader` と同じ型）
- 却下案：`register_shader_2d` のように次元ごとに登録する（`VertexLayout` まで分けると組が多い。1 つのシェーダーを 2D と 3D で使えなくなる）

#### インスタンス

**決定：GPU 上のインスタンスの並び方は次のとおり。**WGSL の storage バッファの決まり（`vec4` / `mat4x4` は 16 バイト、`vec2` は 8 バイトの境界）に合わせ、大きいものから並べて詰め物を最小にする。

```wgsl
struct Instance2D {          // 48 バイト
    color: vec4<f32>,        //  0 線形の色（§11 色）
    position: vec2<f32>,     // 16
    scale: vec2<f32>,        // 24
    rotation: f32,           // 32 ラジアン
    visibility: u32,         // 36 1 = Visible、0 = Hidden
    texture_slot: u32,       // 40 Lonas が付け足す（§11 UV の変換）
    uniform_index: u32,      // 44 Lonas が付け足す（§11 uniform）
}

struct Instance3D {          // 96 バイト
    transform: mat4x4<f32>,  //  0
    color: vec4<f32>,        // 64 線形の色
    visibility: u32,         // 80
    texture_slot: u32,       // 84
    uniform_index: u32,      // 88
    _pad: u32,               // 92
}

struct TextureRect {         // 32 バイト（§11 UV の変換）
    rect: vec4<f32>,         //  0 xy = 左上の UV、zw = 大きさの UV
    layer: u32,              // 16
}
```

- Rust 側の `Instance2D` / `Instance3D`（§11 Instance）とは別の並び方。Lonas が転送するときに詰め直す（色の線形への変換も同時に行う）
- 前のフレームのインスタンス（`previous_instances`、TAA）も同じ並び方
- インスタンス番号のリスト（`instance_order`）は `array<u32>`

#### カメラ

**決定：カメラは 2D / 3D 共通の struct とし、`var<uniform>` で渡す。**

```wgsl
struct Camera {                              // 224 バイト
    view_projection: mat4x4<f32>,            //   0 ジッター込み。画面上の位置に使う
    view_projection_no_jitter: mat4x4<f32>,  //  64 動きのベクトル用（TAA）
    view: mat4x4<f32>,                       // 128 光の計算など
    position: vec4<f32>,                     // 192 xyz。w = 0
    viewport_size: vec2<f32>,                // 208 描く絵のピクセル（§11 描く解像度）
    jitter: vec2<f32>,                       // 216 ピクセル。TAA 以外は 0
}
```

- カメラは 1 回の DrawCall の中で変わらない（バッチングのキーに `CameraId` を含む、§10）ため、uniform で足りる
- `DrawManager*` のすべてのカメラを 1 本の uniform バッファに並べ、動的オフセットで切り替える。1 つあたりの間隔は `min_uniform_buffer_offset_alignment`（多くの環境で 256 バイト）に切り上げる
- 2D では `view` は 2D のカメラの変換、`position` は `(x, y, 0, 0)`
- 前のフレームのカメラ（`previous_camera`、TAA）も同じ struct。動きのベクトルは、現在と前のフレームの `view_projection_no_jitter` で求める
- 却下案：`view_projection` だけにする（光の計算にカメラの位置が要る場合や、TAA の動きのベクトルを正確に出す場合に、ユーザーが uniform で別に渡すことになる）

#### 頂点

**決定：頂点の要素の `@location` は要素ごとに固定する。**`VertexLayout`（§10）は要素を前から順に足していく形のため、どの `VertexLayout` でも連番になる。

| 要素 | `@location` | 形式 | 含まれる `VertexLayout` |
|---|---|---|---|
| 位置 | 0 | `Float32x3`（`vec3<f32>`） | すべて |
| 色 | 1 | `Float32x4`（`vec4<f32>`）。線形の色（§11 色） | `PositionColor` 以降 |
| UV | 2 | `Float32x2`（`vec2<f32>`） | `PositionColorUv` 以降 |
| 法線 | 3 | `Float32x3`（`vec3<f32>`） | `PositionColorUvNormal` |

- 2D の頂点も位置は `vec3<f32>` で、z は `Vertex` に渡した値（§1 頂点の入力）
- 色は精度のため `f32` のまま送る（8 ビットに詰めると、線形の値では暗い色の階調が失われる）

### 2D の頂点の入力

`Object2D` も `Object3D` と同じ `vertex(Vertex)` で受け取る（§1 頂点の入力）。z も渡したとおりに使う。

- 以前の決定（`Object2D` に z のない `vertex(x, y)` / `vertex_color(...)` / `vertex_color_uv(...)` を用意する）は、§1 の `Vertex` で受け取る決定で置き換えた

### Object の状態の取得

**決定：`Object2D` / `Object3D` に、設定やインスタンスなどを読む `get_` の関数を用意する。**

```rust
impl Object2D { // Object3D も同じ（get_layer / get_bounding_circle は 2D、get_bounding_sphere は 3D のみ）
    pub fn get_shader(&self) -> Option<ShaderId>;
    pub fn get_texture(&self) -> Option<TextureId>;
    pub fn get_camera(&self) -> Option<CameraId>;
    pub fn get_blend(&self) -> Option<Blend>;
    pub fn get_paint_type(&self) -> Option<PaintType>;
    pub fn get_cull_mode(&self) -> Option<CullMode>;
    pub fn get_memory_update_type(&self) -> Option<MemoryUpdateType>;
    pub fn get_uniform<T: bytemuck::Pod>(&self) -> Option<T>;
    pub fn get_instance(&self, id: InstanceId<Instance2D>) -> Instance2D;
    pub fn get_instance_count(&self) -> usize;
    pub fn get_vertices(&self) -> &[Vertex];
    pub fn get_indices(&self) -> &[u32];
    pub fn get_written_vertex_count(&self) -> usize;
    pub fn get_written_index_count(&self) -> usize;
    pub fn get_layer(&self) -> Option<i32>;
    pub fn get_bounding_circle(&self) -> Option<(Vector2f, f32)>;
}
```

- **名前に `get_` を付ける。**Rust の API の慣習では付けないが、設定の関数（`paint_type(value)` など）と名前が重なるため
- **設定は、設定の関数で指定した値をそのまま返す。**一度も指定していなければ `None`。`end` の時点で `LonasConfig` の `*_when_unset`（`get_camera` は `DrawManager*` の既定のカメラ、`get_bounding_*` は頂点から求めた境界）を使うが、その解決した値は返さない（`DrawManager*` ごとに既定が違いうるため）
- `get_uniform::<T>()`：`uniform()` で渡した値。`T` の大きさが渡した値と違えば panic（誤用、§9）
- `get_instance(id)`：別の `Object*` の `InstanceId`・削除済みの `InstanceId` は、`update_instance` と同じく panic。`get_instance_count()` は削除していないインスタンスの数
- `get_vertices()` / `get_indices()`：最後の `end` の時点の値。`begin`〜`end` の間は書きかけの値になる
  - `get_vertices()` は `vertex()` で書いた頂点。`Stroke` では線の中心の点で、線として作った頂点ではない
  - `get_indices()` は GPU に送るインデックス。`index()` で書いた形はそのまま、書かなかった形は `paint_type` で作ったもの（§10 インデックス）。`Stroke` の形は線として作った頂点を指す（`index()` の形がある場合、線の頂点は元の頂点の後ろに並ぶ）
- `get_written_vertex_count()` / `get_written_index_count()`：このフレームの `begin` から `vertex()` で書いた頂点・`index()` で積んだ数。`begin`〜`end` の途中でも使える。`begin` で 0 に戻り、`end` の後も次の `begin` までは同じ値
  - `index()` の番号は `Object*` 全体の通し番号（§10 インデックス）のため、`begin_shape()` の後の形の番号の起点に `get_written_vertex_count()` を使える
  - 名前に `written` を入れ、最後の `end` の時点の値を返す `get_vertices()` / `get_indices()` と区別する

### 同値の設定の扱いと redundant_call_warning

**決定：`shader()` 以外の設定（`texture` / `blend` / `paint_type` / `camera` / `layer` / `memory_update_type`）も、毎フレーム同じ値で呼ばれた場合は `shader()` と同じく無視して警告する。**

| 対象 | 同値の判定と無視 | 警告 |
|---|---|---|
| `shader` / `texture` / `blend` / `paint_type` / `camera` / `layer` / `memory_update_type` | 常に行う | `redundant_call_warning = true` のときのみ。毎フレームのログを避けるため、`Object*` ごと・設定の関数ごとに 1 回だけ（段階 5 で決定） |
| 頂点・インデックスのその場比較（§4） | 常に行う | 出さない（毎フレーム呼ぶ関数のため） |
| uniform | 常に行う | 出さない（高頻度で呼ぶことを想定した関数のため） |

### エラーの方針

**決定：環境に起因するエラーは `Result` で返す。**

- 例：アダプター / デバイスが取得できない、サーフェスが作れない、デバイスが失われた
- ユーザーのコードの誤用（§9 の表）は従来どおり panic
- **決定：エラーの型は列挙型 `LonasError` とする。**環境に起因するエラーと、登録時の入力（WGSL・画像）のエラーを返す関数はすべて `Result<T, LonasError>` を返す

```rust
#[non_exhaustive]
pub enum LonasError {
    // 環境
    AdapterNotFound(wgpu::RequestAdapterError),
    UnsupportedAdapter { missing: &'static str }, // 必須の機能がない（§8。VERTEX_STORAGE / COMPUTE_SHADERS / INDIRECT_EXECUTION / INDIRECT_FIRST_INSTANCE）
    RequestDevice(wgpu::RequestDeviceError),
    CreateSurface(wgpu::CreateSurfaceError),
    DeviceLost { reason: String }, // end_frame が返す（§12 デバイスの喪失）
    UnsupportedSurfaceFormat,          // sRGB のフォーマットに対応していない（§11 サーフェスのフォーマット）
    UnsupportedSampleCount { requested: u32, supported: Vec<u32> },
    UnsupportedPresentMode(PresentMode),  // §8
    LimitExceeded { limit: &'static str, requested: u64, max: u64 }, // アトラスの大きさ・レイヤー数など
    // 登録時の入力（§11 ResourceManager）
    InvalidShader { message: String },  // naga の検査結果と、約束事の検査（§11 シェーダーとの約束事）
    IncompatibleShader { message: String },  // shader_fits：2D / 3D・VertexLayout に合わない
    UnsupportedExternalImage { reason: String }, // import_external_image：このバックエンド・この絵の形では使えない（§11 外の GPU の絵）
    TextureSizeMismatch { width: u32, height: u32, len: usize }, // update_texture_rgba / bgra の長さが登録した大きさと違う
    ExternalTextureSizeMismatch { width: u32, height: u32, frame_width: u32, frame_height: u32 }, // update_external_texture の絵の大きさが違う
    ImageDecode(image::ImageError),     // image の feature が有効な場合のみ
    InvalidFont,                        // フォントとして読めない（§13 フォントの登録。text の feature が有効な場合のみ）
}
```

- `std::error::Error` と `Display` を実装する
- `#[non_exhaustive]` にし、後から種類を足してもユーザーのコードが壊れないようにする
- **`GpuContext::new` の非同期処理（wgpu の `request_adapter` / `request_device`）は内部で待つ**（gueiz と同じく `pollster`）。`GpuContext::new` 自体は同期関数

### 座標系

**決定：2D の原点と 3D の座標系は `LonasConfig` で指定する。**

```rust
pub struct CoordinateSystemConfig {
    pub origin_2d: Origin2D,       // 2D の原点
    pub handedness_3d: Handedness, // 3D の手系
}

pub enum Origin2D {
    TopLeft,    // 左上が原点、y は下向き
    BottomLeft, // 左下が原点、y は上向き
    Center,     // 中央が原点、y は上向き
}

pub enum Handedness {
    RightHanded,
    LeftHanded,
}

```

- **決定：2D の単位はピクセル。**`Camera2D::zoom = 1.0` のとき、1 単位がサーフェスの 1 ピクセルになる
- 3D の手系は `Camera3D` のビュー・プロジェクション行列と `look_at` の計算に使う（§11 Camera）。深度は手系によらず Reversed-Z（§11 深度バッファ）
- 背面カリングの表裏（どちら回りを表とするか）は手系に合わせて Lonas が決める（§11 背面カリング）
- **決定：3D の上方向（`UpAxis`）の設定は持たない。**カメラの向きは `rotation` と、`look_at` に渡す `up` で完全に決まるため、上方向を設定しても描画に影響しない（段階 6 で分かり、削除した）。Z が上の世界でも、`look_at` に `Vector3f::Z` を渡せばよい
  - 却下案：`look_at` の `up` を省いたときの既定値にする（`LonasConfig` は既定値を設けない方針で、ユーザーが毎回書く項目が 1 つ増える割に、`look_at` の引数を 1 つ省けるだけ）
- 却下案：2D を正規化座標（-1〜1）にする（UI をピクセルで置きたい場合にユーザーが変換する必要がある）

### 2D の視界外の省略

**決定：2D で視界の外を省く処理を行うかどうかは `LonasConfig` で指定する。**

- 判定には `Object2D` の境界円を使う（§10 視界の判定に使う大きさ）。処理は Compute Shader で行う（§10 2D の Compute のパス）

### 背面カリング

**決定：`Object*` ごとに設定できるようにする。呼ばなかった場合の値は `LonasConfig` で指定する。**

```rust
pub enum CullMode {
    None,
    Back,
    Front,
}

impl Object2D { // Object3D も同じ
    pub fn cull_mode(&mut self, cull_mode: CullMode) -> &mut Self;
}
```

- `cull_mode` はパイプラインのキー（§10）に含める
- **決定（段階 6）：画面上で反時計回りに見える面を表にする。**3D の右手系・2D の原点が `BottomLeft` / `Center` では反時計回り、3D の左手系・2D の原点が `TopLeft`（y が下向き）では時計回りの頂点の順を表にする（2D の `Fill` は xy 平面で反時計回りに作るため、`TopLeft` では表になる）

### 色

**決定：`Color` は sRGB の値として受け取る。色の計算・ブレンドは常に線形で行う。**

```rust
Color::new(r, g, b, a)            // sRGB の 0.0〜1.0
Color::rgb(r, g, b)               // a = 1.0
Color::from_rgba8(255, 128, 0, 255)
Color::WHITE   Color::BLACK   Color::TRANSPARENT
```

- 頂点の色（`Vertex` の r / g / b / a）・インスタンスの `Color`・`clear_color` は、転送するときに線形に変換する
- テクスチャはアトラスが `Rgba8UnormSrgb` のため、サンプルした時点で線形になる（§11 TextureAtlas）
- サーフェスは常に sRGB のフォーマットのため（§11 サーフェスのフォーマット）、書き込むときに GPU が sRGB に戻す
- これにより、頂点の色・インスタンスの色・テクスチャの色の扱いがすべて揃う

### インデックスの型

**決定：インデックスは `u32` で固定する。**

### サーフェスのフォーマット

**決定：サーフェスは常に sRGB のフォーマット（`Bgra8UnormSrgb` / `Rgba8UnormSrgb` など）にする。設定の項目は持たない。**具体的なフォーマットは、サーフェスの対応フォーマットのうち sRGB のものから Lonas が選ぶ。

- 色の計算を常に線形で行い、テクスチャ（`Rgba8UnormSrgb`）・頂点の色・インスタンスの色の扱いを揃えるため（§11 色）
- sRGB のフォーマットに対応していなければ `GpuContext::new` / `add_surface` が `Err(UnsupportedSurfaceFormat)` を返す
- プラットフォームごとの差（Bgra / Rgba）をユーザーが意識しなくて済む。wgpu の型が公開 API に出ない
- HDR（`Rgba16Float` など）が必要になったら、そのときに `LonasConfig` に設定の項目を追加する
- 却下案：`SurfaceFormat::Srgb` / `Linear` を選べるようにする（`Linear` ではアトラスの `Rgba8UnormSrgb` と色の扱いが揃わない。揃えるには `Linear` のときだけアトラスのフォーマットを変え、ガンマ空間で描くことになり、ブレンドや光の計算が物理的に正しくなくなる）
- 却下案：`wgpu::TextureFormat` をそのまま受け取る（環境ごとに対応しているフォーマットが違い、ユーザーが環境を意識する必要がある）

### 環境の判定

**決定：必須の機能が使えるかどうかを、`GpuContext::new` でアダプターから判定する。**機能の有無で描き方を切り替えることはしない。

- 頂点シェーダーでの storage バッファ（`VERTEX_STORAGE`）・Compute Shader（`COMPUTE_SHADERS`）・間接描画（`INDIRECT_EXECUTION`）・`INDIRECT_FIRST_INSTANCE` は必須（`MULTI_DRAW_INDIRECT` は wgpu 30 では `INDIRECT_EXECUTION` に含まれる、§8）。使えなければ `GpuContext::new` が `Err(UnsupportedAdapter)`（§8）

### 複数ウィンドウ

**決定：`GpuContext` 1 つで複数のサーフェス（ウィンドウ）に対応する。**

**決定：フレームは全体で 1 つとし、`begin_frame` は全体で 1 回、`end_frame` にサーフェスごとの描画をまとめて渡す。**

```rust
let (mut gpu, main_surface) = GpuContext::new(window, width, height, config)?;
let sub_surface: SurfaceId = gpu.add_surface(other_window, width, height)?;

gpu.begin_frame();
// 各 Object* の end ...
gpu.end_frame(&mut resource_manager, &[
    SurfaceDraw { surface: main_surface, clear_color: Some(color), views: &[DrawView::new(&dm_3d), DrawView::new(&dm_2d)] },
    SurfaceDraw { surface: sub_surface,  clear_color: None,        views: &[DrawView::new(&dm_ui)] },
], &mut [&mut dm_3d, &mut dm_2d, &mut dm_ui])?;

gpu.resize(main_surface, width, height);
gpu.set_anti_aliasing(main_surface, AntiAliasing::Msaa { sample_count: 4 })?;
```

- データの転送・GC のフレームの数え方・`queue.submit` は **1 フレームに 1 回**。ウィンドウの数が増えても変わらない
- 描画先の取得（`get_current_texture`）と `present` は、`end_frame` に渡されたサーフェスについてのみ行う。そのフレームで描かないサーフェスは触らない
- 画面の色のクリアは `SurfaceDraw::clear_color` でサーフェスごとに指定する（`None` ならクリアしない）
- 却下案：サーフェスごとに `begin_frame` / `end_frame` を呼ぶ形（ウィンドウの数だけ転送・GC の数え方・`submit` が増える）

- **決定：同じサーフェスを `end_frame` に 2 回以上渡した場合は panic。**1 つのサーフェスに複数の `DrawManager*` を描く場合は、1 つの `SurfaceDraw` の `views` に並べる
- 同じ `DrawManager*` を複数のサーフェスに描ける（下記）
- ヒープ（§6）・`ResourceManager`・パイプラインはサーフェス間で共有する
- 描画先の取得・`present`・深度バッファはサーフェスごと

**決定：`remove_surface(surface)` でサーフェスを取り除く。**ウィンドウを閉じるときに呼ぶ。`new` / `add_surface` で渡したウィンドウ（winit なら `Arc<Window>`）は、ここで手放す

- `SurfaceId` は発行元の `GpuContext`・番号・世代を持つ。取り除いた番号は次の `add_surface` で再利用するが、世代を進めるため古い `SurfaceId` とは区別できる（§11 ID と同じ考え方。`ShaderId` / `TextureId` と同じ表を使う）
- 別の `GpuContext` の、または取り除いた `SurfaceId` を `resize` などの関数や `end_frame` に渡したら panic（§9 誤用時は panic）。2 つは別の文言で知らせる。`end_frame` は、GPU の処理を始める前にすべての `SurfaceId` を確かめる
- フレーム中に呼んでもよい。そのフレームの `end_frame` に、取り除いた `SurfaceId` を渡さなければよい
- 最初のサーフェスを取り除いても、`GpuContext` はそのまま使える。ただしアダプターは最初のサーフェスに合わせて選んでいるため、後から足すサーフェスが別の GPU につながったウィンドウだと `add_surface` が `Err` になることがある
- テスト用のウィンドウなしの描画先も同じ表に入れ、本番と同じ検査を通す（テストのときだけ存在しない `SurfaceId` を飛ばす、という分岐は持たない）

### 同じ DrawManager* を複数のサーフェスに描く

**決定：1 つの `DrawManager*` を、1 フレームで複数のサーフェスに描ける。図形を作る処理（`Object*` の `begin` 〜 `end`）とヒープへの転送は 1 回だけ行い、サーフェスごとにカメラ（と切り取り）だけを差し替えて描く。**

例：モニタごとに窓（サーフェス）があり、全モニタ共通の座標で置いた同じ図形を、モニタごとの視点と倍率で映す。

```rust
pub struct DrawView { /* 非公開。借用を持たない値（Clone） */ }

impl DrawView {
    // カメラを差し替えない
    pub fn new(manager: &(impl DrawManager + ?Sized)) -> Self;
}

impl DrawManager2D { // DrawManager3D も同じ（DrawViewBuilder<Camera3D> を返す）
    pub fn view(&self) -> DrawViewBuilder<Camera2D>;
    // DrawView を通したときの行列（差し替えと切り取りを含む。ジッターは含まない）。マウス位置の逆変換など
    pub fn view_projection_in(&self, view: &DrawView, id: CameraId, viewport_size: Vector2f) -> Matrix4f;
}

impl<C> DrawViewBuilder<C> { // C は Camera2D か Camera3D。2D と 3D の取り違えはコンパイルエラー
    // そのサーフェスでは、id のカメラの代わりに camera を使う
    pub fn camera(self, id: CameraId, camera: C) -> Self;
    // 大きさ full_size の全体のうち、offset から size の範囲だけをこのサーフェスに映す
    pub fn crop(self, full_size: Vector2f, offset: Vector2f, size: Vector2f) -> Self;
}

impl<C> From<DrawViewBuilder<C>> for DrawView;
```

```rust
gpu.end_frame(&mut resource_manager, &[
    SurfaceDraw { surface: monitor_0, clear_color: None, views: &[scene.view().camera(id, camera_0).into()] },
    SurfaceDraw { surface: monitor_1, clear_color: None, views: &[scene.view().camera(id, camera_1).into()] },
], &mut [&mut scene])?;
```

- **カメラの差し替え**：`DrawView` で差し替えた `CameraId` は、そのサーフェスでは渡した値のカメラで描く。**差し替えなかった `CameraId` は、`DrawManager*` が持つカメラをそのまま使う**
  - カメラの値は `DrawView` が持つ。`DrawManager*` のカメラは変わらない
  - 別の `DrawManager*` の `CameraId` を渡す、同じ `CameraId` を 2 回差し替える → `camera` で panic。削除済みの `CameraId` → `end_frame` で panic
  - 却下案：`DrawManager*` にサーフェスの数だけカメラを足し、`DrawView` で `CameraId` を付け替える（サーフェスが増減するたびに `add_camera` / `remove_camera` を合わせる必要がある）
  - 却下案：`SurfaceDraw` が `&dyn DrawManager`（共有参照）を持ち、`DrawManager*` の中を RefCell で変える（`&` で受け取ったものを書き換えることになり、同じ `DrawManager*` を 1 回にまとめる処理も要る）
- **切り取り（`crop`）**：大きさ `full_size` の仮想の画面を考え、その中の `offset` 〜 `offset + size` の範囲（左上が原点。単位は `full_size` と同じ）をサーフェス全体に広げて映す
  - 投影行列は `full_size` の縦横比で作り、その後で拡大と平行移動を掛けて範囲を切り出す（中心をずらした視錐台と同じ）。2D / 3D、透視投影 / 正射影のどれにも同じ形で効く
  - 視界の判定（§10）も切り取った後の行列で行うため、範囲の外のインスタンスは省かれる
  - TAA のジッターは、切り取った後にサーフェスのピクセル単位で加える
  - 2D の `full_size` はピクセル（`zoom = 1.0` で 1 単位が 1 ピクセル、§11 座標系）。範囲の大きさ `size` とサーフェスの大きさが違えば、その比で拡大・縮小して映る
  - 指定しなければ切り取らない（`full_size` = サーフェスの大きさ、範囲 = 全体）
- **1 回だけ行うもの**（`DrawManager*` ごと）：`Object*` の `end`、ヒープの処理と転送、uniform の転送、後片付け（§9 の 1〜4・8）
- **`DrawView` ごとに行うもの**：カメラの行列の計算と転送、視界の判定・並べ替え・インスタンス番号のリスト・描画の引数（§10）、描画のパス
  - そのためのバッファ（カメラ・引数・インスタンス番号のリストなど）は `DrawManager*` が **サーフェスごとに** 持つ。`gc_unused_frames`（§3）のフレーム数だけそのサーフェスに描かなければ捨てる（サーフェスを取り除いた場合もこれで消える）
- **決定：1 つのサーフェスの `views` に、同じ `DrawManager*` の `DrawView` を 2 つ以上入れたら `end_frame` で panic。**同じサーフェスに 2 つの視点で重ねたい場合は、別の `DrawManager*` を使う
- `DrawView` が指す `DrawManager*` が `draw_managers` にない → `end_frame` で panic（GPU の処理を始める前に確かめる）。`draw_managers` に同じ `DrawManager*` を 2 回渡すのは、`&mut` が 2 つになるためコンパイルエラー
- TAA：
  - ジッターはフレームの番号だけで決まるため、どのサーフェスでも同じ
  - 前のフレームのカメラ（§11 シェーダーとの約束事の `previous_camera`）は、`DrawManager*` × サーフェスごとに残す。サーフェスごとに前のフレームと比べるため
  - 前のフレームのインスタンスはヒープ全体のコピー（§2）なので、1 回で済む
- 深度バッファはサーフェスごと（§11 深度バッファ）で、`DrawManager3D` のパスごとにクリアするため、影響はない
- 描画順：サーフェスの中では `views` の順。`DrawManager*` の中の順（§10 描画順）はどのサーフェスでも同じ。パイプラインはサーフェスの構成（MSAA など）でキーが変わるため、描く順の計画はサーフェスごとに作る
- `DrawManager*` の `view_projection(id, viewport_size)` は差し替えと切り取りを含まない。含めた行列は `view_projection_in(&view, id, viewport_size)` で求める

### スレッド

**決定：`Object*` / `DrawManager*` を別スレッドで扱えるようにする（`Send`）。**

- `Object*::end` は `&mut DrawManager*` を取るため、別々の `DrawManager*` であれば複数のスレッドから同時に `end` できる
- フレーム番号は `Arc<AtomicU64>` で共有しており（§9）、スレッドをまたいでも判定できる

### アンチエイリアス

**決定：None / MSAA / FXAA / TAA のすべてを選べるようにする。**各サーフェスの最初の値は `LonasConfig::initial_anti_aliasing`、以降は `set_anti_aliasing` でサーフェスごとに変更する。

```rust
pub enum AntiAliasing {
    None,
    Msaa { sample_count: u32 },
    Fxaa,
    Taa,
}
```

| 方式 | 仕組み | Lonas 側で必要になるもの |
|---|---|---|
| `None` | なし | なし |
| `Msaa` | GPU の機能で 1 ピクセルを複数の点で塗る | パイプライン・深度バッファ・描画先のサンプル数を揃える。描き終えた後に 1 サンプルへまとめる（resolve） |
| `Fxaa` | 描き終えた画像の輪郭をぼかす後処理 | 後処理のパスを 1 つ追加 |
| `Taa` | 毎フレームカメラを少しずらし、前のフレームの結果と混ぜる | 前のフレームの画像（履歴）・動きのベクトル・カメラのずらし（下記） |

- `sample_count` はアダプターが対応していない値なら、`GpuContext::new` が `Result` のエラーを返す（環境に起因するため、§11 エラーの方針）。wgpu で必ず使えるのは 1 と 4。ほかの数（2・8・16）は `TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES` を頼めたデバイスだけで使える。アダプターにあれば頼み、無ければ 1 と 4 だけを通す（この機能は必須にしない）
- 2D / 3D の `DrawManager*` で共通の設定（サーフェス単位で効く）

#### TAA で必要になるもの

- **カメラのずらし（ジッター）**：`Camera3D` / `Camera2D` の投影行列にフレームごとに 1 ピクセル未満のずれを加える
- **履歴の画像**：サーフェスごとに前のフレームの結果を 1 枚保持する
- **動きのベクトル**：各ピクセルが前のフレームでどこにあったかを描画時に出力する
  - そのため、インスタンスの **前のフレームの変換** も保持する（インスタンスの領域が TAA 使用時のみ約 2 倍になる）
  - シェーダーはユーザーが書く（§10）ため、動きのベクトルの出力もユーザーのシェーダーで行う。必要な値（前のフレームの変換・カメラ）はバインディング番号で公開する
  - **決定（段階 8）：動きのベクトルは、フラグメントシェーダーの `@location(1)` に「現在の UV − 前のフレームの UV」を書く。**現在と前のフレームの位置は、ジッターなしの行列（`view_projection_no_jitter`）で求める。`examples/antialiasing.rs` が書き方の例
    - `@location(1)` を書かないシェーダーの部分は 0（動いていない）として扱う。Lonas はシェーダーの出力を naga で調べ、書かないシェーダーのパイプラインでは動きのベクトルの描画先に書き込まない
- 動きの速いものに残像のようなぼやけが出やすいため、履歴をどの程度使うかの調整が必要
- **決定：TAA の細かい値は `LonasConfig` で指定する。**

```rust
pub struct TaaConfig {
    /// 履歴を混ぜる割合の範囲（信頼度が最低のとき〜最高のとき）
    pub history_blend_min: f32,
    pub history_blend_max: f32,
    /// この深度差を超えたら履歴の信頼度を下げる
    pub depth_rejection_threshold: f32,
    /// 分散クリップの範囲の広さ（周囲の色の標準偏差の倍率。下記）
    pub color_rejection_threshold: f32,
    /// 動きのベクトルを書き込む画像のフォーマット
    pub motion_vector_format: MotionVectorFormat,
}

pub enum MotionVectorFormat {
    Rg16Float, // 半精度。多くの場合これで足りる
    Rg32Float, // 単精度。大きな画面で精度が足りない場合
}
```

- **決定：動きのベクトルのフォーマットは Lonas の列挙型 `MotionVectorFormat` で指定する。**wgpu の型を公開 API に出さない（§11 サーフェスのフォーマット）
- **決定：カメラのカットは `gpu.invalidate_history(surface_id)` で知らせる。**そのサーフェスの TAA の履歴を無効化する

```rust
impl GpuContext {
    pub fn invalidate_history(&mut self, surface: SurfaceId);
}
```

  - 履歴はサーフェスごとに持ち、1 つのサーフェスには複数の `DrawManager*` やカメラが描かれるため、履歴を持つ単位で無効化する
  - 次の `end_frame` で反映する。TAA 以外の方式のサーフェスでは何もしない
  - 却下案：カメラ側の `camera.cut()`（そのカメラが描いたサーフェスをたどる必要があり、同じサーフェスの他のカメラの履歴まで消える）

#### TAA の処理の流れ

**決定：次の流れで行う。**

1. **取得**：現在のフレームの色・深度・動きのベクトル（モーションベクトル）を取得する
2. **再投影**：動きのベクトルを使い、前のフレームの履歴画像から、各ピクセルが前のフレームで対応する位置の色を読み出す
3. **信頼度の評価**：次の判定から、読み出した履歴をどれだけ信頼できるかを求める
   - 画面外判定：再投影した位置が前のフレームの画面の外なら信頼しない
   - 深度差：前のフレームの深度と現在の深度が大きく違えば、別の物が見えていたとみなし信頼度を下げる
   - 色の不一致：履歴の色が現在のピクセルの周囲の色から大きく外れていれば信頼度を下げる
     - **決定：YCoCg の色空間での分散クリップで判定する。**周囲 3×3 ピクセルの色を YCoCg（輝度と色差）に変換し、平均 `μ` と標準偏差 `σ` から範囲 `μ ± color_rejection_threshold × σ` を作る。履歴の色が範囲の外なら、平均に向かう線分上で範囲の境界まで切り詰め、切り詰めた量に応じて信頼度を下げる
     - 却下案：周囲の色の最小・最大の範囲に収める（外れ値 1 つで範囲が広がり、残像が出やすい）
4. **合成**：信頼度に応じて履歴のブレンド率を調整し、現在の画像と合成する（信頼度が高いほど履歴を多く使い、低いほど現在の画像を多く使う）
5. **保存**：合成結果を次のフレーム用の履歴画像として保存する。深度差の判定のため、現在の深度も次のフレーム用に保存する
6. **無効化**：カメラのカット（場面の切り替え）や解像度の変更などでは履歴を無効化し、現在の画像から履歴を作り直す

- 解像度の変更（`resize`）では自動で無効化する
- 履歴の画像・前のフレームの深度はサーフェスごとに持つ

#### 段階 8 の実装で決めた細部

| 方式 | DrawManager* が描く先 | 後処理 |
|---|---|---|
| None | サーフェス | なし |
| MSAA | サンプル数の多い描画先（最後のパスでサーフェスへ resolve） | なし |
| FXAA | 中間の画像 | FXAA（FXAA 3.11 の簡易版）で中間の画像からサーフェスへ |
| TAA | 中間の画像と動きのベクトル | TAA の合成でサーフェスと次の履歴へ |

- **決定：MSAA の resolve は、そのサーフェスの最後の描画のパスだけで行う。**`DrawView` ごとのパスでまとめると、画面いっぱいの resolve を `DrawView` の数だけ繰り返す（途中の結果は、次のパスの resolve が上書きするだけで誰も読まない）。MSAA の絵はパスをまたいで残る（`StoreOp::Store`）ため、最後に 1 回まとめれば同じ絵になる。パスの間だけ持つ時（§11 MSAA の絵をパスの間だけ持つ）は、パスそのものが 1 つになる。マスク（§10 切り取り）のレイヤーも同じく、そのレイヤーの最後のパスだけでまとめる。色の絵は §10 色の絵のアンチエイリアス
- 描画先（深度バッファを含む）はサーフェスごとに持ち、大きさ・方式・フォーマットが変わったときに作り直す。作り直した直後は TAA の履歴を使わない
- TAA のずらしは Halton 列（2, 3）の 8 個を繰り返す（-0.5〜0.5 ピクセル）。`view_projection` だけに加え、2D のカメラにも加える
- 履歴は `Rgba16Float` で 2 枚を交互に使う。深度は合成の後に、次のフレーム用へコピーする
- 前のフレームのカメラは、前のフレームに送った値を CPU 側に残しておき、そのまま送る（`DrawManager*` × サーフェスごと、§11 同じ DrawManager* を複数のサーフェスに描く）
- 前のフレームのインスタンスは、TAA を使うサーフェスがあるフレームだけ、転送の前にインスタンスのヒープ全体を GPU 上でコピーして作る。そのフレームで確保し直したインスタンスは位置が変わるため、そのフレームだけ前の値が合わない
- 深度差による信頼度の低下は ×0.25

#### 実行中の切り替え

**決定：アンチエイリアスの方式を実行中に変更できるようにする。**

```rust
// 決定：サーフェスごとに 1 つ設定する
gpu.set_anti_aliasing(surface_id, AntiAliasing::Taa)?;
```

- 変更は次の `begin_frame` で反映する（フレームの途中では切り替えない）
- 反映時に作り直すもの：描画先（MSAA 用の描画先・後処理用の画像・TAA の履歴）、深度バッファ（サンプル数が変わるため）、パイプライン（MSAA のサンプル数はパイプラインのキーに含まれるため、新しい構成のパイプラインを作る。古いものは使われなくなれば捨てられる、§10 パイプラインのキャッシュ）
- 対応していない `sample_count` を指定した場合は `Result` のエラー（`GpuContext::new` と同じ）
- TAA に切り替えた直後は履歴がないため、無効化した状態から始める

### 描く解像度

**決定：サーフェスごとに、描く解像度の倍率を `set_render_scale(surface, scale)` で決められるようにする。**倍率が 1 でないサーフェスは、縦横に倍率を掛けた大きさ（四捨五入。0 でない辺は 1 画素以上）の絵に描き、出す時にサーフェスいっぱいに線形で引き伸ばす。重い画面で描く画素を減らすため（Aevon の「パフォーマンス」の設定の、描く解像度 100・75・50%）

```rust
gpu.set_render_scale(surface, 0.5); // 反映は次の begin_frame
gpu.set_render_scale(surface, 1.0); // 今までどおり、サーフェスに直に描く
```

- **描く側から見た物は倍率 1 の時と同じにする。**座標・カメラ・2D の原点・`surface_size`・切り取りの四角・角の丸い四角・マスクの形は、倍率によらず同じ値で同じ所に出る。使う側は倍率を変えても何も変えずに済む
  - 投影はサーフェスの大きさで作り、描く絵の大きさは描画先（ビューポート）にだけ効かせる。正規化した座標は同じため、絵が小さくなっても同じ所に出る
  - 画素で数える物は、描く絵の画素で数える：シェーダーの `Camera::viewport_size`、TAA のずらし、切り取りの scissor、`lonas_clip_coverage` の画素 → カメラの座標の変換。`@builtin(position)` が描く絵の画素のため、これに揃える
- 描く絵の大きさで作る物：MSAA の描画先・FXAA / TAA の中間の絵・TAA の履歴と動きのベクトル・深度バッファ・マスク。`DrawManager*` の描画と後処理は、サーフェスの代わりに小さい絵に描き、最後に引き伸ばしのパスを 1 回足す
- 倍率が 1 の時は、今までと同じ道で描き、小さい絵も引き伸ばしのパスも作らない。1 に戻すと小さい絵を捨てる
- 引き伸ばしはアルファも写す（ブレンドしない）。透かすサーフェス（`AlphaMode`）でも、アルファを掛けた色のまま補間される
- `clear_color` が `None` のサーフェスは、小さい絵の前のフレームの中身を残す（倍率 1 でサーフェスに描く時と同じ考え方）
- 倍率を変えると描く絵の大きさが変わるため、TAA の履歴を捨てる（解像度の変更と同じ）
- 倍率は 0 より大きく 1 以下。それ以外（NaN を含む）は誤用として panic。環境によって失敗することはないため、`Result` は返さない
- 画面の外の色の絵（§10 色の絵）は倍率の対象にしない（大きさは作った時の値のまま）
- **どの API（DirectX 12・Vulkan・Metal）でも同じ作りにする。**小さい絵 → サーフェスへの描画のパスで引き伸ばす
  - 却下案：スワップチェーン（サーフェス）を小さく作り、OS に引き伸ばさせる（DirectX 12 の `DXGI_SCALING_STRETCH` など。Vulkan のスワップチェーンはウィンドウの大きさと同じでなければならず、使えない）
  - 却下案：倍率を 1 より大きくもできるようにする（描く画素が増えるだけで、今の用途にない。テクスチャの大きさの上限で失敗し得るようになる）

### 登録した絵をすぐ GPU へ送る

**決定：`GpuContext::flush_resources(&mut resources)` で、溜まっているシェーダー・テクスチャの登録・更新・解除を、`end_frame` を待たずに GPU へ送れるようにする。**`register_texture_*` は画像のバイト列を写して持ち、次の `end_frame` で送って捨てる。大きい絵をたくさん続けて登録すると（壁紙の読み込みなど）、その間は全部の写しを持つ事になる。1 枚ごとに `flush_resources` を呼べば、持つのは 1 枚分で済む

```rust
let id = resources.register_texture_rgba(width, height, &pixels)?;
gpu.flush_resources(&mut resources); // 今送る。resources の持つ写しは、ここで捨てる
```

- **いつ呼んでもよい。**`begin_frame` の前でも後でも、何度でも（溜まっていなければ何もしない）。描かれる物は変わらない
- 1 回呼ぶごとに 1 回 `submit` する（ミップマップなどの命令を、自分の encoder で送る）。毎フレーム呼ぶ物ではない
- グリフは送らない（フレームの区切りで置く、§13）

### MSAA の絵をパスの間だけ持つ

**決定：`GpuContext::set_transient_msaa(surface, true)` で、サーフェスの MSAA の絵（マスクの物も）を、描画のパスの間だけ持つようにできる。最初は `false`。**MSAA の絵は、サーフェスへまとめた（resolve）後は誰も読まない。それでも画面の大きさ × サンプル数のメモリを持ち続けるため（2940×1912・MSAA 4x で約 87 MB）

```rust
gpu.set_transient_msaa(surface, true); // 次の end_frame から
```

- 絵を `TextureUsages::TRANSIENT_ATTACHMENT` で作る。Metal（Apple シリコン）は `Memoryless`、Vulkan は対応する GPU で後から割り当てるメモリになり、GPU の中の小さいメモリだけで済む。DirectX 12 では普通の絵と同じで、減らない（`AdapterInfo::transient_saves_memory`）
- wgpu の決まりで、このような絵は「消してから始め、捨てて終わる」パス（`LoadOp::Clear` と `StoreOp::Discard`）でしか使えない。そこで、**そのサーフェスの全部の `DrawView` を 1 つのパスで描く。**順は `views` の順のまま。`draw_batches` は、頂点・インデックス・四角・パイプライン・バインドグループを毎回結び直すため、前の `DrawView` の状態は残らない。マスクは、レイヤーごとに 1 つのパスにする
- **1 つのパスで描き切れないフレームは、今まで通りメモリに持つ。**Lonas がフレームごとに判断し、持ち方が変わった時は MSAA の絵だけを作り直す
  - `clear_color` が `None`：前の中身の上に描くため
  - 3D を含んで `DrawView` が 2 つ以上：深度を `DrawView` ごとに消すため（パスの途中では消せない）
- `true` の間に消したフレームの MSAA の絵は残らない。その後に `clear_color` を `None` にしても、前に描いた物には重ならない（`release_surface_targets` の後と同じ）。最初を `false` にしたのはこのため
- 描かれる物は変わらない（テスト `transient_msaa_draws_the_same` が画素を全部比べる）。三角形がとても多い時も同じ：2940×1912・4x で 600 万個まで確かめた（Apple シリコンの Mac。`transient_msaa_with_many_triangles`。重いため、いつもは動かさない）
- 深度バッファと、画面の外の色の絵（§10 色の絵）の MSAA の絵は対象にしない。色の絵は、描かないフレームも中身を残す約束で、`backdrop` でパスを区切るため

### 描かないサーフェスの絵を手放す

**決定：`GpuContext::release_surface_targets(surface)` で、サーフェスに描くための絵を手放せるようにする。次にそのサーフェスを `end_frame` に渡した時に、要る分だけ作り直す。**止めた層など、しばらく描かないサーフェスが、画面の大きさ × サンプル数の絵を持ち続けないようにするため（1920×1080・MSAA 4x の色だけで約 32 MB）

```rust
gpu.release_surface_targets(surface); // 層を止めた時。次に描く時に作り直される
```

- 手放す物：MSAA の描画先・深度バッファ・FXAA / TAA の中間の絵・TAA の履歴と動きのベクトル・描く解像度の小さい絵（§11 描く解像度）・マスクの絵（§10 切り取り）。サーフェスそのもの（スワップチェーン）と、設定（アンチエイリアス・倍率・マスクの割り当て）は変えない
- **いつ呼んでもよい。**`begin_frame` の前でも後でも、何度でも（持っていなければ何もしない）。絵は `end_frame` の中で、描く直前に用意するため、フレームの途中で手放しても、その `end_frame` が作り直す。別の `GpuContext` の・削除済みの `SurfaceId` は、ほかの関数と同じく panic
- 作り直した絵に前の中身はない（大きさを変えた時と同じ）
  - 毎フレーム消す（`clear_color` が `Some`）サーフェスでは、描かれる物は変わらない。マスクは毎フレーム描き直すため、いつも変わらない
  - TAA は履歴なしから始まる（作り直した直後は履歴を使わない、§11 段階 8 の実装で決めた細部）
  - アンチエイリアスか倍率を使っていて `clear_color` が `None` のサーフェスは、前のフレームまでに描いた物が残らない（前の中身は、手放した絵の中にあったため）
- **自動では手放さない。**`end_frame` に渡されなかったフレームを数えて手放す形にすると、`clear_color` が `None` のサーフェスの中身を、使う側の知らない時に消す。また、どのサーフェスも描かない間は `end_frame` が呼ばれず、数えられない。層を止めた事は使う側（Aevon）が知っているため、その時に呼ぶ
- `DrawManager*` がサーフェスごとに持つ描画のバッファは、`gc_unused_frames` で捨てる（§11 同じ DrawManager* を複数のサーフェスに描く）。staging バッファは `release_staging_buffers`（§6 転送）
- 画面の外の色の絵（§10 色の絵）の MSAA の絵は対象にしない。色の絵は描かないフレームも中身を残す約束で、`clear_color` が `None` で重ねる使い方では MSAA の絵が前の中身を持つ。手放したい時は `set_color_target_samples(target, 1)` で数を 1 にする

### ウィンドウのないサーフェス（描いた絵を読む）

（Aevon の「層の中身だけの絵」。ウィンドウに描く物とは別の組み合わせ（例：編集画面の印を除いた物だけ）を、同じ描き方でもう 1 度描いて、CPU で読む）

- `GpuContext::add_offscreen(width, height) -> SurfaceId`：ウィンドウのないサーフェスを足す。大きさは物理ピクセル。0 と、GPU が作れる大きさ（`max_texture_dimension_2d`）を超える値は panic
- 普通のサーフェスと同じに使える：`SurfaceDraw` の `surface` に渡して描く、`set_sample_count`（MSAA）、`resize`、`remove_surface`。**次の `begin_frame` から描ける**（ウィンドウのサーフェスと同じ）
- 形式は `Rgba8UnormSrgb`。画面には出さない
- `GpuContext::read_pixels(surface) -> Vec<[u8; 4]>`：最後に描いた絵を読む。左上から右へ、上から下へ。1 ピクセルは `[r, g, b, a]`
  - 値は描き先の絵のまま：**光の量にアルファを掛けた色を sRGB にした値**（透明な窓と同じ）。掛けていない色が要る時は、呼ぶ側が光の量に直してから割る
  - MSAA の時は、まとめた後の絵
  - GPU の処理が終わるまで待つ。毎フレーム呼ぶ物ではない（絵を 1 枚取る時だけ）
  - ウィンドウのサーフェスの id は panic（画面に出した絵は読めない）
- マスクの描き先（§10）はサーフェスごとなので、ウィンドウのサーフェスのマスクは使えない（要る時は、このサーフェスにも `create_mask_target` で作る）
- 色の絵（§10）とは別の物：色の絵は「その絵を選んだ物だけ」を描き、後のパスでテクスチャとして読む。こちらは「ウィンドウと同じ描き方で、別の描き先へ」

### 深度バッファ

**決定：次のとおりとする。**

| 項目 | 決定 | 理由 |
|---|---|---|
| フォーマット | `Depth32Float` | どの環境でも使え、精度が最も高い。ステンシルは使わない（§10 でステンシルの技法は却下）ため不要 |
| 深度の向き | **Reversed-Z**（手前を 1.0、奥を 0.0） | 浮動小数点の精度が奥で落ちる問題を打ち消し、遠くのちらつき（Z ファイティング）を大幅に減らせる。`Camera3D` の投影行列と比較関数（`Greater`）を合わせるだけで、追加の負担はない |
| 持ち方 | サーフェスごとに 1 つ。同じサーフェスの `DrawManager3D` 間で共有し、各 `DrawManager3D` の最初にクリア（§10） | `DrawManager3D` ごとに持つよりメモリが少ない |
| リサイズ時 | `resize()` では大きさを記録するだけにし、次のフレームで大きさが変わっていれば作り直す（サーフェスは `begin_frame`、深度バッファは `end_frame` で描く前） | 1 フレームにリサイズのイベントが何度来ても、作り直しは 1 回で済む |
| 2D | 持たない（§10）。3D を描かず TAA も使わないサーフェスには作らない（初めて 3D を描く時に作る） | 2D だけの窓で、画面の大きさ × サンプル数の絵が無駄になるため |

---

## 12. 未決事項

新たに出た未決事項はここに追加する。

### デバイスの喪失（通しレビューで追加・決定済み）

ドライバーのリセットなどで GPU のデバイスが失われたときの扱い。

**決定：`end_frame` を `Result<(), LonasError>` にし、デバイスが失われていたら `Err(LonasError::DeviceLost { reason })` を返す。**

- 環境に起因するエラーは `Result` で返す方針（§11 エラーの方針）に合わせる。毎フレーム必ず呼ぶ関数なので、知らせる場所としても自然で、`Result` は使わないとコンパイラが警告するため見落としにくい
- 喪失したら、`end_frame` は GPU の処理（転送・Compute・描画・`submit`・`present`）を一切せずに `Err` を返す。**一度だけでなく、以降のフレームも毎回返す**（あるフレームで処理しそこねても見落とさない）
- 確かめるのは `end_frame` の最初と、`submit` の前。フレームの途中で失われた場合は、そのフレームで記録した命令を送らずに捨てる
- `Err` を返すフレームでも、`DrawManager*` の描画コマンドの片付けとフレーム番号の終了は行う。次の `begin_frame`・`Object*` の `end` はそのまま呼べる（どちらも CPU 側の処理だけで、戻り値は変えない）
- **復旧は Lonas の中ではしない。**`GpuContext` は `Object*` を知らず、GPU 上のリソースを作り直せないため。使う側が `GpuContext`・`DrawManager*`・`ResourceManager`・`Object*` をすべて作り直す。ウィンドウのサーフェスを手放すため、新しい `GpuContext` を作る前に古いものを drop する（例：`examples/test1.rs`）

**喪失の検知**

- `GpuContext` を作るときに `Device::set_device_lost_callback` を登録し、理由を共有の値（`Arc<Mutex<Option<String>>>`）に記録する。コールバックは wgpu の内部から別のスレッドで呼ばれることがあるため、中では記録だけを行う
- 理由が `DeviceLostReason::Destroyed` のものは記録しない。`GpuContext` を drop したときのもので、Lonas 以外は `device.destroy` を呼べないため
- 最初の理由を残す。理由の文字列が空なら「原因は分かりません」とする
- `end_frame` で呼んでいる `device.poll` の失敗（wgpu 30 では `Timeout` / `WrongSubmissionIndex`）は待つ場合のもので、喪失は返さない。失敗したらログに出すだけにする
- wgpu には喪失を起こす公開の手段がないため、テストでは記録する値に直接書き込んで確かめる

却下案：

| 案 | 却下の理由 |
|---|---|
| 失われたかを問い合わせる関数を足す | 呼び忘れると気付けず、呼ばないまま次の `end_frame` が来たときの扱いを別に決める必要がある |
| 設定でコールバックを受け取る | wgpu のスレッドで呼ばれるため中で作り直しはできず、結局フラグを立てて問い合わせる形になる |
| panic にする | 誤用ではなく環境に起因するため、§11 エラーの方針に反する。アプリが作り直して続けられない |

---

## 13. テキスト

文字を描く仕組み。描き方を複数用意する（ベクター・SDF / MSDF・ビットマップ）。

### 全体の構成

**決定：テキストの処理を 4 つの層に分ける。1・2 は描き方によらず共通にする。**

| 層 | 中身 | 描き方ごとの違い |
|---|---|---|
| 1. フォント | フォントのデータを `ResourceManager` に登録し、`FontId` で参照する（下記） | 共通 |
| 2. 整形・配置 | HarfRust でグリフの番号と位置を求め、行送り・折り返しを行う | 共通 |
| 3. グリフのキャッシュ | ベクター：三角形化した形 / SDF・MSDF・ビットマップ：アトラス上の画素 | 描き方ごと |
| 4. `Object*` への書き込み | `util_2d` と同じく、`Object*` に頂点（とインデックス）を書く補助関数 | 描き方ごと |

- **決定：整形は HarfRust で行う。**合字・カーニング・複雑な文字体系を自前で扱わない
- **決定：グリフは使った文字だけをその場で作り、キャッシュする。**日本語のように文字の数が多いと、前もってすべてを作れないため
- SDF / MSDF は fdsm（msdfgen を Rust で書き直したもの）で作る（Cargo の feature は下記。段階 12 で msdfgen から変更）

### フォントの登録

**決定：フォントは `ResourceManager` に登録する。グリフのキャッシュも `ResourceManager` が持つ。**

```rust
let font_id: FontId = resource_manager.register_font(font_bytes)?; // 読めなければ Err
resource_manager.unregister_font(font_id);
```

- シェーダー・テクスチャと同じ形にそろえる（§11 ResourceManager）。`FontId` も発行元・番号・世代を持つ
- 登録を解除したフォントのグリフはキャッシュから捨てる。解除したフォントを使う `TextLayout` を `write_text` に渡したら panic（無効な ID の扱い、§11 登録解除と同じ）
- 書き込みの補助関数は `&mut ResourceManager` を受け取る（キャッシュに足すため）。`Object*::end` と `end_frame` の間で借用がぶつからない
- SDF / MSDF・ビットマップのアトラスを GPU に送るときに、テクスチャと同じ `end_frame` の経路（§11 GPU との分担）を使える
- `register_font` は `impl Into<Vec<u8>>`（`&[u8]`・`Vec<u8>`・`include_bytes!` の値）を受け取り、`ResourceManager` が持つ。TrueType / OpenType のファイル 1 つ分。コレクション（ttc）は先頭のフォントだけを使う。読めない、または 1 em の大きさが 0 なら `Err(InvalidFont)`
- **決定：バイト列を写さずに登録する口を足す。**`register_font` は `&[u8]`・`include_bytes!` の値を `Vec<u8>` に写すため、プログラムに埋め込んだフォント（Aevon では 11.6 MB）がメモリに 2 つ載る
  - `register_font_static(bytes: &'static [u8])`：埋め込んだバイト列をそのまま使う
  - `register_font_shared(bytes: Arc<dyn AsRef<[u8]> + Send + Sync>)`：使う側と分け合うバイト列（`Arc<Vec<u8>>`・メモリに写したファイルなど）をそのまま使う。`Arc<[u8]>` は `Arc::new` で包んで渡す。そのフォントと、`register_font_variant` で作った書体をすべて登録解除すると、`Arc` を手放す
  - どれも結果（`FontId`・`Err(InvalidFont)`）は `register_font` と同じ。`register_font` の形は変えない（`Vec<u8>` を渡した時は、今までどおり写さずに持つ）
  - 中では、どの口も `Arc<dyn AsRef<[u8]> + Send + Sync>` で持つ（HarfRust の `Font` が受け取る形と同じ）
  - 却下案：`register_font` の引数を `impl Into<Arc<[u8]>>` に変える（`Vec<u8>` → `Arc<[u8]>` は写しが起き、`&'static [u8]` も写しなしには変えられない）
- 行送りの値は、`OS/2` の `USE_TYPO_METRICS` が立っていれば `typo` の値、なければ `hhea` の値（0 なら `typo`、それもなければ `win`）を使う。登録の時点で読んでおく
- 却下案：テキスト専用の型（`FontSystem` など）をユーザーが持つ。`ResourceManager` は増えないが、GPU に送るものができたときに `end_frame` までの経路を別に作る必要がある

### 可変フォントの軸

**決定（後で足した。2026-12-22。Aevon の頼み）：軸の位置ごとに、別の `FontId` として登録する。**

```rust
let axes: Vec<FontAxis> = resource_manager.font_axes(font_id);           // 可変でなければ空。値は使う人の空間
let bold: FontId = resource_manager.register_font_variant(font_id, &[FontVariation { tag: *b"wght", value: 700.0 }]);
```

- バイト列は元と分け合う（`Arc`）。輪郭（skrifa）と整形（HarfRust）は、その `FontId` の軸の位置で読む。行送りの値も、その位置で読み直す
- グリフのキャッシュは `FontId` ごとなので、そのまま使える。太字・斜体の書体の組（`FontFamily`）にも、ほかのフォントと同じく入れられる
- 知らない軸は無視し、範囲の外の値は軸の端に寄せる（read-fonts の `InstanceBuilder` のまま）。軸の無いフォントでは、元と同じ形の別の `FontId` になる
- 元を登録解除しても、分けた書体は使える（バイト列を分け合っているため）
- 位置を変えるたびに新しい `FontId` とグリフの絵ができる。同じ位置を何度も作らないのは使う側の仕事（Lonas は貯めない）
- 却下案：`TextStyle` に軸の位置を持たせる。整形のたびに書体を作り直すか、`ResourceManager` の中に位置ごとの貯め置きが要り、`layout_text(&self)` を変えることになる

### OpenType の機能

**決定（後で足した。2026-12-22）：`TextStyle::features`（`Vec<FontFeature>`）を、そのまま HarfRust に渡す。** `FontFeature { tag: *b"tnum", value: 1 }`。0 で切り、1 以上で入れる（代わりの字の番号）。全部の字に効く（字ごとに変える書式は無い）。

### CPU 側の設定：TextConfig

**決定：グリフを作る側の設定は `TextConfig` にまとめ、`ResourceManager::new` で受け取る。**

```rust
let mut resource_manager = ResourceManager::new(ResourceConfig {
    bindings: config.bindings,                // §11 つなぐ場所の番号
    text: TextConfig {
        sdf_em_size: 48,                      // Sdf / Msdf を作るときの 1 em の大きさ（画素）
        sdf_range: 8.0,                       // Sdf / Msdf の距離の幅（画素）。太字・縁取りで太らせられる量の上限になる
        max_new_glyphs_per_frame: Some(64),   // write_text が 1 フレームに作るグリフの上限。None なら上限なし（下記）
        vector_cache_max_bytes: 64 << 20,     // ベクターのキャッシュの上限（バイト、下記）
    },
});
```

- グリフの画素・三角形化は `ResourceManager` が CPU で行う（上記）。`LonasConfig` は `GpuContext::new` にしか渡らないため、`ResourceManager` が要る値はこちらで受け取る。最初の `end_frame` より前（読み込みの間の `prepare_glyphs` など）でも使える
- GPU 側の設定（アトラスの大きさ・レイヤー・余白）は `LonasConfig::glyph_atlas` に残す。`ResourceManager` はアトラスの設定を知らない（§11 GPU との分担）
- `LonasConfig` と同じく既定値を設けない（§3）。`text` feature を外した場合、`ResourceConfig` に `text` の項目はない（`bindings` だけになる）
- 値の検査（`ResourceManager::new`、不正なら panic）：`sdf_em_size` が 0、`sdf_range` が 0 以下か有限でない、`max_new_glyphs_per_frame` が `Some(0)`
- `TextStyle` の値の検査（`layout_text`、不正なら panic）：`families` が空、`size` が 0 以下か有限でない、`max_width` が `Some` で 0 以下か有限でない、`LineHeight` の値が 0 以下か有限でない、`letter_spacing`・`bold_weight`・`outline_width` が有限でない、登録解除済み・別の `ResourceManager` の `FontId`
- 却下案：`set_text_config` を足し、`new()` は変えない。呼び忘れが実行時まで分からない
- 却下案：`ResourceManager::new(&LonasConfig)`。設定は 1 つにまとまるが、`ResourceManager` が GPU 側の設定まで受け取ることになる

### ベクター：輪郭の三角形化

**決定：グリフの輪郭は skrifa で取り出し、三角形化は lyon（`lyon_tessellation` の `FillTessellator`）で行う。§10 の `Fill` は使わない。**

- 輪郭は HarfRust と同じ fontations（read-fonts / skrifa）から取る。フォントの解析を別に持たない
- フォントの輪郭は nonzero の規則で塗る。合成グリフや可変フォントでは輪郭どうしが重なることが多く、穴を `begin_hole()` で明示し、重なりを扱わない `Fill` では描けない。lyon は `FillRule::NonZero` で重なりをそのまま扱える
- 却下案：`Fill` を nonzero に対応させる。重なった輪郭の交点を求める処理が要り、単調多角形分割の手順が大きく変わる

**決定：三角形化したグリフはキャッシュし、`vertex()` と `index()` で `Object*` に書き込む。毎フレームの三角形化はしない。**

- 1 つの `Object*` の中で `index()` で指定する形と自動で作る形を混ぜられるため（§10 インデックス）、グリフごとに `begin_shape()` で区切って `index()` で書く。番号は `Object*` 全体の通し番号なので、その時点の頂点数だけずらす
- 同じ文字列を毎フレーム書けば、頂点もインデックスも前のフレームと同じになり、転送は起きない（§1・§4）
- 文字列が変わると頂点の数が変わるため、テキストの `Object*` は Dynamic にする（Static では panic、§6）

**決定：曲線を折れ線にする細かさは、画面上の許容誤差 0.25px（`util_2d` の円と同じ）で決める。文字の大きさは 2 倍ごとの段階に切り上げて三角形化する。**

- キャッシュは em を 1 とした単位で持ち、書き込むときに文字の大きさで拡大する。許容誤差は em 単位で `0.25 / 段階の大きさ(px)` になる
- キャッシュのキーは `(FontId, グリフの番号, 大きさの段階)`。可変フォントの軸の値は、扱うときにキーへ足す
- 1 つのグリフの形は大きさの段階の数（数種類）で済む。切り上げるため、誤差は常に 0.25px 以下になる
- 却下案：許容誤差を 1 つの値に固定する。大きい文字で角が見え、小さい文字で頂点が無駄になる
- 大きさの段階は `2^ceil(log2(size × pixel_scale))` の画素（1〜2^16 に収める）。キーには指数を入れる
- **合成の太字・縁取りの量もキーに入れる。**キーは `(FontId, グリフの番号, 大きさの段階, 太らせる量, 縁取りの太さ)`。量は `TextStyle` ごとに違えられるため、有無だけでは別の量の形を取り違える（量は f32 のビット列で持ち、0 なら合成しない）
- 縁取りの形は、字の形（合成の太字を含む）を 8 方向へ `outline_width` ずらした複製と元の形を、nonzero で 1 つにしたもの。字の形とは別のキャッシュに置き、字の後ろに書く
- 合成の太字は、元の形と上下左右に `bold_weight` ずらした 4 つの複製を nonzero で 1 つにする
- キャッシュの大きさは、頂点（8 バイト）とインデックス（4 バイト）の数と、形ごとの管理の分で数える

**決定：ベクターのキャッシュは `TextConfig::vector_cache_max_bytes` を上限とし、超えたら最後に使ったフレームが古い形から捨てる。**

- 日本語と大きさの段階ごとの形で、長く動かすほど増え続けるため（アトラスの追い出しと同じ考え方、下記の「満杯の時」）
- 使ったフレームは `write_text` で記録し、捨てるのは `end_frame` で行う。そのフレームに使った形は捨てない
- そのフレームに使う形だけで上限を超えた場合は、panic せず超えたままにする（CPU のメモリで、アトラスのような置き場所の限りがないため）
- 捨てた形は、次に使う時に三角形化し直す。`Object*` に書いた頂点は `Object*` 側にあるため、捨てても描画には影響しない
- 却下案：決まったフレーム数使わなかった形を捨てる。メモリの量が決まらず、しばらく隠した画面の字を作り直すことになる

**決定：作る三角形は xy 平面で反時計回りに揃える**（2D の `Fill`・`Stroke` と同じ、§10）

- キャッシュはフォントの座標（y が上向き）のまま、反時計回りで持つ。lyon の出力の向きには頼らず、キャッシュを作るときに三角形ごとの符号付き面積で揃える（1 回だけの処理）
- 書き込むときに `YAxis::Down`（下記）なら y を反転し、反転で向きが逆になるため、三角形ごとにインデックスの順を入れ替える
- 3D でも同じ形を xy 平面に置く。別の向きにしたい場合はインスタンスの変換で回す（§10 線：Stroke と同じ）

### 整形と書き込みの分け方

**決定：整形（`layout_text`）と書き込み（`write_text`）を分ける。**

```rust
// 文字列か書式が変わった時だけ
let layout: TextLayout = resource_manager.layout_text(&TextStyle {
    families: vec![FontFamily::new(font_id)], // 先頭から字を探す（下記の「フォントの組とフォールバック」）
    size: 24.0,                        // 1 em の大きさ。頂点と同じ単位（2D ならピクセル）
    line_height: LineHeight::Font(1.0), // フォントの推奨の行送り × 1.0。LineHeight::Fixed(px) も選べる
    letter_spacing: 0.0,               // 字間に足す量
    max_width: Some(300.0),            // None なら改行文字でだけ改行する
    align: TextAlign::Left,            // Left / Center / Right
    bold_weight: 0.03,                 // TextFormat::Bold で太らせる量（em に対する割合）
    outline_width: 0.05,               // TextFormat::Outline の太さ（em に対する割合）
    orientation: Orientation::Horizontal, // Horizontal / Vertical（下記の「縦書き」）
}, &Formatted::parse("§[red]赤い字§[/]ふつうの字")?);
let size = layout.size();              // 描く前に幅・高さが分かる（UI の配置に使う）

// 毎フレーム
object.begin();
write_text(&mut object, &mut resource_manager, &layout, &TextWrite {
    position: Vector3f::new(10.0, 10.0, 0.0), // 1 行目の左上。縦書きは並べた物全体の左上（下記の「位置と揃え」「縦書き」）
    color: Color::WHITE,                       // 書式で色を上書きしていない字の色
    y_axis: YAxis::Down,                       // 2D の TopLeft なら Down、それ以外（3D を含む）は Up
    pixel_scale: 1.0,                          // 1 単位が画面の何ピクセルか。曲線の細かさに使う（下記）
    obfuscation_seed: 0,                       // TextFormat::Obfuscated で選ぶ字の種
    method: GlyphMethod::Vector,               // 描き方（下記の「描き方の選択」）
});
object.end(&mut draw_manager);
```

- 文字列が変わらなければ HarfRust を毎フレーム呼ばずに済む。書き込みはキャッシュした形を写すだけ
- 色・位置・種は `TextWrite` に置き、変えても整形し直さない
- **決定：`write_text` は `Object2D` と `Object3D` の両方に使える。**両方に実装した crate の外から実装できないトレイトで受け取る（`Object*` の関数はマクロで型ごとに作っているため、共通のトレイトがない）
- `write_text` は `begin`〜`end` の間で呼ぶ。同じ `Object*` に何度呼んでもよい（他の頂点と混ぜてもよい）。グリフごとに `begin_shape()` で区切り、`index()` で書く（上記）
- テキストの `Object*` には `paint_type()` を呼ばなくてよい（すべての形で `index()` を呼ぶため、§10 塗り方）
- **決定：y の向きは `TextWrite::y_axis` で受け取る。**`Object*` も `ResourceManager` も `Origin2D`（§11 座標系）を知らないため。`TextLayout` は向きによらず共通にできる
  - 却下案：`Object2D` が初回の `end` で `DrawManager2D` から向きを受け取る。初回の `end` より前のフレームでは分からず、3D では意味を持たない
- **決定：曲線の細かさの段階は `size × pixel_scale`（画面上の大きさ）から選ぶ。**2D で `Camera2D::zoom` が 1 なら `1.0`。3D は画面上の大きさが距離で変わるため、使う側が見込みの値を渡す

### 書式：TextFormat

**決定：文字列の途中で書式を切り替える `TextFormat` を用意する。**gueiz の `TextFormat`・`Formatted` を元にする。

```rust
pub enum TextFormat {
    Color(Color),                 // これ以降の字の色を上書きする
    DefaultColor,                 // 色の上書きをやめ、TextWrite::color に戻す
    Obfuscated,                   // これ以降の字を出鱈目な字に置き換える。送り幅は元のまま
    Bold,                         // これ以降の字を太くする
    FontSize(f32),                // これ以降の字の大きさ
    Strikethrough(LineDecoration),// 打消し線
    Underline(LineDecoration),    // 下線
    Overline(LineDecoration),     // 上線
    Italic(f32),                  // これ以降の字を傾ける。値は傾きの量
    Ghost(f32),                   // これ以降の字を透かす。値は透ける割合で、1 なら消える
    HideBox,                      // これ以降の字を、字の大きさに合った箱で隠す
    Shadow(Shadow),               // これ以降の字に影を落とす
    Outline(Color),               // これ以降の字に縁取りを付ける
    NewLine,                      // 改行する
    SpaceX(f32),                  // これ以降の字間
    SpaceY(f32),                  // これ以降の行間に足す量
    SkipPush,                     // 積み上げた書式を退避して、素の状態に戻す
    SkipPop,                      // SkipPush で退避した書式に戻す
    Reset(ResetTarget),           // 書式を元に戻す（All か、項目ごと）
    TateChuYoko,                  // これ以降の字を縦中横にする（縦書きの時だけ。下記の「縦書き」）
}

pub struct LineDecoration { pub line_width: f32, pub joint_type: JointType, pub lines: u32 } // 太さは em に対する割合。lines が 2 なら二重線
pub struct Shadow { pub distance: f32, pub angle: f32, pub color: Option<Color> } // distance は em に対する割合、angle は度（右が 0、画面上で時計回り）。color は下記
```

- 色は gueiz の `[f32; 4]` ではなく `Color`（sRGB、§11 色）で受け取る。頂点の色と扱いを揃えるため
- **決定：書式は文字列に埋め込んで書く（`§[red]` など、gueiz と同じ書き方）。`Formatted::parse` を通したときだけ解釈する。**
  - `Formatted::plain(text)` は書式を解釈しない。利用者の入力など、外から来た文字列に書式を差し込まれないようにするため
  - `Formatted::new()` と `text()` / `format()` で、コードから組み立てることもできる
  - 名前の付いた色（`TextFormat::RED` など）・目印の変更（`parse_with`）も gueiz と同じ

**作り方（ベクター）：**

| 書式 | 作り方 | 影響する層 |
|---|---|---|
| `Color` / `DefaultColor` / `Ghost` | 頂点の色に入れる。`Ghost` は不透明度に `1 - 値` を掛ける | 書き込み |
| `Italic`（斜体の書体がない場合） | 書き込むときに頂点を `x += 値 × y`（フォントの座標）でずらす。キャッシュの形は変えない | 書き込み |
| `Bold`（太字の書体がない場合） | 輪郭を上下左右に `bold_weight` だけずらした複製を **1 つのパスに入れ、nonzero で三角形化** する。重なりが 1 つの面になるため、半透明でも重なった部分が濃くならない。送り幅は変えない | キャッシュ |
| `Outline` | 輪郭を輪のように 8 方向へ `outline_width` ずらした複製を nonzero で 1 つにし、字の **後ろ** に書く | キャッシュ |
| `Shadow` | 字（と縁取り）と同じ形を、ずらして一番後ろに書く | 書き込み |
| `Obfuscated` | 書き込むときに、同じ送り幅の場所へ候補の字（gueiz の `OBFUSCATION_POOL`）から種で選んだ字を書く。候補の字は、その場所の字と同じフォントから取る（ない字は候補から外す） | 書き込み |
| `HideBox` | 字の代わりに、送り幅 × 行の高さの四角形を書く | 書き込み |
| 下線・打消し線・上線 | 位置はフォントの値（`post` / `OS/2` テーブル）、太さは `LineDecoration::line_width` を使う（下記の「整形の結果」）。同じ線が続く字をまとめて 1 本にし、`Stroke` と同じ処理（`object/stroke.rs`）で端を `joint_type` に合わせる | 整形で位置、書き込みで形 |
| `FontSize` / `SpaceX` / `SpaceY` / `NewLine` | 並べ方に使う | 整形 |
| `TateChuYoko` | 縦書きで、続く字（4 字まで）を横に並べて 1 字の所に入れる（下記の「縦書き」） | 整形 |

- 合成した太字と `Outline` の形はキャッシュのキーに含める（`(FontId, グリフ, 大きさの段階, 合成の太字, 縁取り)`）。`Italic` はキーに含めない
- 1 つのグリフの中では、影 → 縁取り → 字 の順にインデックスを書く。2D は深度バッファを持たないため、同じ DrawCall の中では書いた順に重なる（§10 深度バッファとクリア）
- `Bold`・`Italic` は、`FontFamily` に太字・斜体の書体があればそちらを使い、上の合成はしない（下記）。斜体の書体を使う場合、`Italic` の値（傾きの量）は使わない

### 整形・折り返し

**決定：折り返しは UAX #14（`unicode-linebreak`）に従う。**

- 日本語の字の間でも折り返し、行頭に来てはいけない句読点などの規則も含まれる
- 折り返せる場所がなく幅に収まらない場合は、クラスター（HarfRust の cluster）の境目で切る
- `max_width: None` なら、改行文字と `TextFormat::NewLine` でだけ改行する
- 整形の手順：
  1. `Formatted` を、HarfRust に渡す区間（run）に分ける。分けるのは **字の形と送り幅が変わるところ**（`FontSize`、使う書体が変わる位置：フォールバックと、太字・斜体の書体への切り替え）と改行の位置だけ。色などが変わってもカーニングが途切れない
     - 太字・斜体を切り替えても、選ぶ書体が変わらない（合成する）なら分けない。合成の太字は送り幅を変えないため
     - 改行は `
`・`

`・`
` と、UAX #14 で必ず改行する文字（U+2028 など）・`TextFormat::NewLine`。改行の文字そのものはグリフにしない
  2. 区間ごとに HarfRust で整形し、クラスターごとの送り幅を求める（`SpaceX` はここで足す）
  3. 折り返せる場所を UAX #14 で求め、幅に収まる最後の場所で改行する。改行した場所で整形し直さない（行をまたぐ合字はまれなため）
- 書く向きは、左から右の横書きと、上から下の縦書き（行を右から左へ送る。下記の「縦書き」）。右から左（アラビア語など）の混在（双方向）は扱わない。文字体系と言語は区間ごとに HarfRust の推定に任せる
  - 縦書きは Aevon の組 C（04d の 7・8）で足した。前は「縦書きは扱わない」と決めていた
- どの `FontFamily` にもない字は、先頭のフォントの `.notdef`（多くのフォントで四角）を描く

### 位置と揃え

- `TextWrite::position` は **1 行目の上端（ascender）の左端**（縦書きは並べた物全体の左上。下記の「縦書き」）。`TextAlign` の基準も、この点から `layout.size()` の幅の中で揃える
  - `Left`：行の左端を揃える。`Center` / `Right`：レイアウト全体の幅の中で、行ごとに中央 / 右に寄せる
- 縦の揃え（箱の中で中央に置くなど）は持たない。`layout.size()` から使う側が位置を決める
- 行の高さは、その行で一番大きい `FontSize` の行送りにする。`SpaceY` はその行の下に足す
  - `LineHeight::Font(倍率)`：先頭の `FontFamily` の `regular` の行送り（ascender − descender + line gap）× 倍率 × その行で一番大きい `FontSize`
  - `LineHeight::Fixed(値)`：`FontSize` によらずその値。大きい字が上下の行と重なってもよい（使う側が固定を選んだため）
  - `SpaceY` は **その行の最後の字の時点** の値を使う（空の行は改行の時点の値）。行の途中で `SpaceY` を変えても、その行の最後の字より前なら効かない
  - 行の上端から ascender × その行で一番大きい `FontSize` の位置をベースラインにする。行送りが ascender − descender より大きい分（line gap と倍率の分）は行の下に付く
- 行末の空白（UAX #14 で行末に残る空白）は、幅に収まるかの判定と行の幅・揃えに含めない。グリフとしては残す
- `layout.size()` は `(幅, 高さ)`。幅は一番長い行の幅（行末の空白を除く）。高さは最後の行の下端（ベースライン − descender × その行で一番大きい `FontSize`）までで、最後の行の行送りの余り・`SpaceY` は含めない
- 縦書きの位置と揃えは、下記の「縦書き」

### 縦書き

（Aevon の組 C：04d の 7・8、Aevon の behavior.md「決定：縦書き」）

**決定：`TextStyle::orientation`（`Orientation::Horizontal`・`Vertical`。既定は `Horizontal`）で書く向きを選ぶ。`Vertical` は字を上から下へ並べ、行（列）を右から左へ送る（日本語の普通の縦書き）。**行を左から右へ送る縦書き（モンゴル文字など）は扱わない

- **決定：`TextStyle` の値の名前は変えず、縦書きでは読み方を変える。**`max_width` は 1 列の長さ（高さ）の上限、`TextAlign` の `Left`・`Center`・`Right` は上・中・下、`line_height` は列の送り（横の幅）、`letter_spacing`・`SpaceX` は字と字の縦の間、`SpaceY` は列の左に足す量
- 折り返しは横書きと同じ（UAX #14・行末の空白・クラスターの境目で切る）。`max_width` を列の長さに当てるだけ
- **字の形：**区間（上記の「整形・折り返し」の 1）を、さらに 立てる字・寝かせる字・縦中横 の並びに分けて HarfRust に渡す
  - 立てる字は HarfRust に `Direction::TopToBottom` を渡す。HarfRust は縦の向きで `vert` を使う（「、」「。」「ー」「「」」などが縦の形になる。Noto Sans JP のように、かなも替えるフォントもある）。字の送りはフォントの `vmtx` の値。**フォントに `vmtx` がなければ 1 em**。字の横の位置と縦の原点は HarfRust の値（列の中心に字の横幅の中央を置く）
  - **寝かせる字（Unicode の Vertical_Orientation が R の字：英字・数字・ラテン文字の記号など）は、横に整形して右に 90 度寝かせる。**送りは横の送り幅。フォントの上が右を向き、em の箱（ascender〜descender）の上下の中央が列の中心に来る
  - 絵文字・かな・漢字・全角の英数字（Vertical_Orientation が U・Tu・Tr の字）は立てる。結合文字・異体字セレクター・ZWJ などは前の字に従う
  - Vertical_Orientation（UAX #50）の表はそのまま持たず、主な範囲で分ける（`layout.rs` の `sideways`）。外れる字は、立てるか寝かせるかが UAX #50 と違うことがある
  - 却下案：寝かせる字も `TopToBottom` で整形する。HarfRust は横書きの字を回さないため、英字が 1 字ずつ立って並ぶ
- **位置：**原点（`TextWrite::position`）は **並べた物全体の左上**。1 列目は右の端に置く（横書きの「1 行目の上端の左端」と、行が 1 つなら x だけ違う）
  - 列の太さは ascender − descender × その列で一番大きい `FontSize`（横書きの行の上端〜下端と同じ）。列の中心の線に字を置く
  - `layout.size()` は `(幅, 高さ)`。幅は 1 列目の右端から最後の列の左端まで（最後の列の送りの余り・`SpaceY` は含めない）、高さは一番長い列の長さ（行末の空白を除く）
  - `TextRow` は 1 列分で、軸を入れ替えて読む：`top`・`baseline`・`bottom` は列の左端・中心の線・右端の x、`height` は列の送り、`x` は揃えを反映した列の上端の y、`width` は列の長さ
  - `PlacedGlyph::rotated` が `true` の字は、`position`（グリフの原点）のまわりに右へ 90 度回して書く。`advance` は字を並べる向き（縦）の送り。縦中横の字は横の送り
  - 下線・打消し線・上線は縦に引く。位置は寝かせた字と同じくフォントの値を右へ回した所（下線は列の左、上線は列の右の端）。`PlacedLine::start` は線の中心の上端、`length` は下へ向かう長さ
- **決定：縦中横は書式 `§[tcy]`〜`§[/tcy]`（`TextFormat::TateChuYoko`・`ResetTarget::TateChuYoko`。`§[tatechuyoko]` とも書ける）で示す。自動ではしない**
  - 続けて縦中横の字（異体字セレクターなどを除いて 4 字まで）を横に整形し、1 em の所に横に並べる（左右の中央を列の中心、em の箱の上下の中央を 1 em の所の中央に置く）。並びの幅が 1 em を超えたら、収まるように字の大きさを縮める（縦も同じ割合で縮む。`PlacedGlyph::size` に入る）
  - 縦中横の並びは 1 つのクラスターとして扱う。中で折り返さず、カーソルは中に置かない（中のバイトは頭に寄せる）
  - **4 字を超えたら縦中横にせず、ふつうの縦書きで並べ、`layout_text` 1 回につき 1 度 `log` で警告する**
  - 書体はその並び全体を持つ `FontFamily` を 1 つ選ぶ（並びの中でフォールバックしない）。`FontSize` が並びの途中で変わると、区間の境目で別の縦中横に分かれる
  - 横書きでは何もしない（書式は受け取って捨てる）
- **書き込み：**4 つの描き方（`Vector`・`Bitmap`・`Sdf`・`Msdf`）のどれでも、寝かせる字は形（三角形）か四角形の頂点を原点のまわりに回して書く。キャッシュの形・アトラスの画素は横書きと同じ物を使う
  - `Bitmap` で寝かせた字は、ラスタライズした画素を回して貼るため画素の格子に揃わず、少しぼけることがある（受け入れる。Aevon の「決定：縦書き」の 7）
  - 影のずれ（`Shadow::offset`）は回さない（画面の向きのまま）
  - `HideBox` は、列の送り（`TextRow::height`、列の右端から）× そのクラスターの字の所（字間を含む）の四角形
- 今は作らない物：ルビ・圏点・割注・縦書きのカーソルの動き（上下の矢印など。使う側が `caret_rect`・`hit_test` で作る）

### 整形の結果：TextLayout

**決定：`TextLayout` は、y が下向きで、1 行目の上端の左端（縦書きは並べた物全体の左上。どちらも `TextWrite::position`）を原点とする座標で持つ。**`write_text` が `y_axis` に合わせて y の符号を変える（`YAxis::Up` なら反転）。単位は頂点と同じ（`TextStyle::size` と同じ単位）

```rust
pub struct TextLayout { /* 外から作らない */ }
impl TextLayout {
    pub fn size(&self) -> Vector2f;          // (幅, 高さ)（上記の「位置と揃え」）
    pub fn glyphs(&self) -> &[PlacedGlyph];  // 書く順（行の順、行の中は左から右）
    pub fn lines(&self) -> &[PlacedLine];    // 下線・打消し線・上線
    pub fn rows(&self) -> &[TextRow];        // 行ごとの位置と大きさ（空の行も 1 行。縦書きは列。上記の「縦書き」）
    pub fn orientation(&self) -> Orientation; // TextStyle から写した書く向き
    pub fn bold_weight(&self) -> f32;        // TextStyle から写した値（書き込みで使う）
    pub fn outline_width(&self) -> f32;
}

pub struct TextRow {
    pub top: f32,       // 行の上端
    pub baseline: f32,
    pub bottom: f32,    // ベースライン − descender × その行で一番大きい FontSize
    pub height: f32,    // 行送り（LineHeight の値。SpaceY を含まない）。HideBox の箱の高さに使う
    pub x: f32,         // 揃えを反映した行の左端
    pub width: f32,     // 行の幅（行末の空白を除く）
}

pub struct PlacedGlyph {
    pub font: FontId,         // 実際に使った書体（フォールバック・太字・斜体の書体を選んだ後）
    pub glyph_id: u32,        // フォントの中のグリフの番号。0 は .notdef
    pub position: Vector2f,   // グリフの原点（ベースライン上）。揃え（TextAlign）を反映した位置
    pub size: f32,            // 1 em の大きさ（FontSize を反映）
    pub advance: f32,         // 送り幅（SpaceX を含まない）。HideBox の幅・Obfuscated の候補選びに使う
    pub cluster: usize,       // 書式を除いた文字列（Formatted::plain_text）の中のバイト位置
    pub row: usize,
    pub style: GlyphStyle,    // 書き込みで使う書式（下記）
    pub rotated: bool,        // 縦書きで、原点のまわりに右へ 90 度寝かせて書く（上記の「縦書き」）
}

pub struct GlyphStyle {
    pub color: Option<Color>,     // None なら TextWrite::color
    pub ghost: f32,
    pub synthetic_bold: bool,     // 太字の書体がなく、合成で太らせる
    pub synthetic_italic: f32,    // 斜体の書体がなく、傾ける量（0 なら傾けない）
    pub obfuscated: bool,
    pub hide_box: bool,
    pub shadow: Option<Shadow>,
    pub outline: Option<Color>,
}

pub struct PlacedLine {
    pub kind: LineKind,           // Underline / Strikethrough / Overline
    pub start: Vector2f,          // 線の中心の左端
    pub length: f32,
    pub thickness: f32,           // LineDecoration::line_width × FontSize
    pub decoration: LineDecoration,
    pub color: Option<Color>,
    pub ghost: f32,
    pub row: usize,
}
```

- `GlyphStyle` の合成の印は、クラスターごとの太字・斜体の状態と、そのクラスターの `FontFamily` から決める（区間を分けなくても、合成の印はクラスターごとに変わる）
- **決定：下線などの線の太さは `LineDecoration::line_width`、位置はフォントの値を使う。**位置は先頭の `FontFamily` の `regular` の値（上記）
  - 下線は `post` の underline の位置、打消し線は `OS/2` の strikeout の位置。値がなければ、下線は −0.1 em、打消し線は 0.3 em
  - 上線は ascender の位置（フォントに値がないため）
  - 線の太さをフォントの値にしないのは、`LineDecoration::line_width` で指定できる値を無視しないため（§13 書式の表の「位置と太さはフォントの値」から変更）
- **決定：線は、同じ行で `LineDecoration`・色・`Ghost`・`FontSize` が同じ字が続く間を 1 本にする。**色などが変わる位置で切る（線の色は字の色と同じ）。行の端で切る。範囲は字の送り幅（`SpaceX` を含む）の左端から右端まで
- `TextLayout` は `FontId` を持つだけで、フォントのデータを借りない（`ResourceManager` を `&mut` で借りたまま持てる）

#### カーソルと押した所

（Aevon の 04d の 9・10）横書きと縦書き。

```rust
impl TextLayout {
    pub fn caret_rect(&self, byte_index: usize) -> Rect; // 横書きは幅 0・高さは行の上から下。縦書きは横の棒で高さ 0・幅は列の左から右
    pub fn hit_test(&self, point: Vector2f) -> usize;    // 一番近いカーソルの位置（バイト）
}
```

- カーソルを置ける所は、クラスターの境目と行の端。クラスターの中のバイトは、そのクラスターの先頭に寄せる。文字列の長さより後ろは末尾
- 折り返しの境目のバイトは、次の行の先頭に置く
- `hit_test` は、点の y から行を選び（次の行の上端より上なら前の行）、その行で x が一番近い所を返す。範囲の外は一番近い行・端
- 縦書きでは、点の x から列を選び（次の列の右端より右なら前の列）、その列で y が一番近い所を返す。座標の原点は並べた物全体の左上（`glyphs` と同じ）

### 書き込み：write_text の細部

**決定：`write_text` は、グリフごとに 影 → 縁取り → 字 の順に書き、すべてのグリフの後に下線などの線を書く。**

- 頂点は `Vertex` の位置と色だけを書く（`uv`・`normal` は 0）。色は sRGB のまま入れる（§11 色）
- 字の色は `GlyphStyle::color`（なければ `TextWrite::color`）。不透明度に `1 − ghost` を掛ける
- **決定：影の色は `Shadow::color` で指定できる。**`None` なら字の色の rgb を 0.25 倍したもの（不透明度は字と同じ。gueiz と同じ）。`Some` ならその色で、不透明度に `1 − ghost` を掛ける（縁取りの色と同じ扱い）。影は字と縁取りの形を、`Shadow::offset() × size` だけずらして書く（y は `TextLayout` の座標で下向き）
  - 書き方：`§[shadow 距離 角度 色]`。数は前から距離・角度の順で、省いたものは既定値。色は数の後ろに 1 つだけ、`#rrggbb` などの 16 進か名前の付いた色で書く（`§[shadow #000]`・`§[shadow 0.1 #f00]` も書ける）。`r g b` の数の並びは距離・角度と見分けられないため、影では使えない
  - 却下案：影の色を `TextWrite` に置く。文の中の場所ごとに変えられない
  - 却下案：影の色を別の書式（`ShadowColor`）にする。影と色を別々に戻せてしまい、書式の数も増える
- 縁取りの色は `TextFormat::Outline` の色。不透明度に `1 − ghost` を掛ける
- **注意：`Ghost` と、不透明度が 1 未満の色は、`Blend::Alpha` で描く `Object*` でだけ透ける。**`Opaque` は不透明度を捨てる（§10 描画順）。`write_text` は、`Ghost` のあるテキストを `blend()` で `Opaque` を指定した `Object*` に書いた時に、`Object*` ごとに一度だけ `log` で警告する（`blend()` を呼んでいない場合は分からないため警告しない。§13 3D の影・縁取りと同じ）
- **注意：既定の影の色は字より暗いため、暗い背景の上ではほとんど見えない。**その場合は `Shadow::color` を指定する。また `Shadow` の既定の距離（0.06 em）は、24px の字で 1.4px ほど。目立たせたい場合は距離を大きくする
- `Italic`（合成）は、フォントの座標の y（ベースラインからの高さ）に比例して x をずらす。影・縁取りも同じく傾ける
- `HideBox` は、字・影・縁取りの代わりに、送り幅 × `TextRow::height` の四角形（行の上端から）を字の色で書く（縦書きは上記の「縦書き」）
- `Obfuscated` は、候補の字（gueiz の `OBFUSCATION_POOL`、英数字と記号）のうち、そのグリフのフォントにある字から、`(obfuscation_seed, TextLayout の中のグリフの番号)` の hash で選ぶ。フォントに候補がなければ元の字を書く
- 線は `LineDecoration::lines` 本を、まとまりの中心が `PlacedLine` の位置に来るように、太さの 2 倍の間隔で並べる（gueiz と同じ）。端は `joint_type` に合わせ、`object/stroke.rs` で作る。線には影を付けない
- 線と `HideBox` の三角形は、書き込む座標で反時計回りに揃える
- **決定：`write_text` が三角形化するのは、キャッシュにない形だけ。**1 つのグリフに字と縁取りの 2 つの形が要る場合は、どちらも作れた時だけ書く（上限で片方しか作れないフレームは、影も含めてそのグリフを書かない）
- `TextWrite::pixel_scale` が 0 以下か有限でなければ panic
- `GlyphMethod` の `Bitmap` / `Sdf` / `Msdf` は、段階 11・12 で足す

**決定：`ResourceManager` は、自分のフレームの番号を持ち、`end_frame` で進める。**

- `write_text`・`prepare_glyphs` は、使った形にこの番号を記録する。`GpuContext` のフレーム番号は使わない（`ResourceManager` は `GpuContext` を知らない）
- `end_frame` は、ベクターのキャッシュの追い出し・1 フレームに作った数の 0 への戻し・番号を進める、の順に行う
- `unregister_font` は、そのフォントの形をキャッシュから捨てる

### フォントの組とフォールバック

**決定：太字・斜体の書体をまとめた `FontFamily` を、優先する順に `TextStyle::families` に並べる。字がない場合は次の `FontFamily` で描く。**

```rust
let jp = FontFamily::new(noto_jp).bold(noto_jp_bold); // 斜体の書体なし → 傾けて作る
let emoji = FontFamily::new(noto_emoji);

TextStyle {
    families: vec![latin, jp, emoji], // 先頭から探す
    ..
}

pub struct FontFamily {
    pub regular: FontId,
    pub bold: Option<FontId>,
    pub italic: Option<FontId>,
    pub bold_italic: Option<FontId>,
}
```

- 書体の選び方：太字・斜体の状態に合う書体を選ぶ。`bold_italic` がなければ `bold` に傾きを合成し、それもなければ `italic` に太さを合成し、それもなければ `regular` に両方を合成する
- フォールバックはクラスターごとに判定する。クラスターのすべての文字を持つ（cmap にある）最初の `FontFamily` を使う。`FontFamily` が変わる位置で HarfRust の区間を分ける
  - クラスターの区切りは、区間をまず先頭の `FontFamily` で整形して求める。クラスターごとに使う `FontFamily` を決め、同じ `FontFamily` が続く範囲ごとに整形し直す（前後の文字は HarfRust の文脈として渡す）
  - 文字を持つかの判定では、異体字セレクター・ZWJ などの書式の文字（Unicode の Default_Ignorable）を見ない。多くのフォントは cmap に持たないため
- グリフのキャッシュのキーの `FontId` は、実際に使った書体のもの
- 行送り・下線などの位置は、先頭の `FontFamily` の `regular` の値を使う。フォールバックの字が上下にはみ出しても行の高さは変えない（行によって行送りが揺れないようにするため）
- `families` が空なら `layout_text` で panic（誤用）
- 色の付いたフォント（絵文字の COLR など）の色は使わず、輪郭だけを 1 色で描く
- 却下案：フォールバックの `Vec<FontId>` だけを持ち、太字・斜体は常に合成する。合成の太字は本物の書体より形が崩れやすい

### 3D の影・縁取り

**決定：3D で影・縁取りを付けたテキストは `Blend::Alpha` で描く。**

- 不透明は深度を書き、`Greater` で比べる（§11 深度バッファ）ため、同じ深さで後から書いた字が消える
- 3D の半透明は深度を書かない（§10 描画順）。`Object*` の中ではインデックスの順に重なるため、影 → 縁取り → 字 の順に正しく描ける
- `write_text` は、影・縁取りのある `TextLayout` を、`blend()` で `Opaque` を指定した `Object3D` に書いた時に、`Object3D` ごとに一度だけ `log` で警告する（`blend()` を呼んでいない場合は `LonasConfig` の値が使われ、`Object*` からは分からないため警告しない）
- 却下案：影・縁取りを z 方向にずらす。どちらが「後ろ」かは見る向きで変わり、裏から見ると影が手前に来る。ずらす量も距離で変わる

### 小さい文字

**注意：ベクターの文字は、輪郭のぎざぎざを MSAA / TAA（§11 アンチエイリアス）に頼る。**FXAA だけ・アンチエイリアスなしでは、小さい文字は粗くなりやすい。小さい UI の文字には、ビットマップか SDF の方式を使う（描き方を複数用意する理由の 1 つ）。

- 却下案：輪郭の外側に、不透明度が 0 になる 1px の帯の三角形を足す。帯の幅は `pixel_scale` で変わるため書き込みごとに作り直す必要があり、半透明の描画も必要になる

### Cargo の feature

**決定：テキストの依存は `text` feature にまとめ、既定で有効にする。SDF / MSDF を作る fdsm は別の `msdf` feature にし、既定で無効にする。**

| feature | 依存 | 既定 |
|---|---|---|
| `text` | harfrust・skrifa・lyon_tessellation・unicode-linebreak・zeno | 有効（`image` と同じ） |
| `msdf` | fdsm（`text` を含む。fdsm は nalgebra・image に依存する） | 無効 |

**決定（段階 12）：SDF / MSDF は fdsm で作る。msdfgen（C++）は使わない。**

- fdsm は Rust だけで書かれ（MIT）、SDF・MSDF・MTSDF、誤りの補正、塗りの規則（nonzero）による符号の補正を持つ。C++ のコンパイラが要らず、Windows / Linux の CI でそのままビルドできる
- `msdf` feature を既定で無効にしたままにするのは、nalgebra などの依存とコンパイルの時間を、使う人だけが負うため
- fdsm の輪郭の読み込み（`fdsm-skrifa`）は古い skrifa に依存するため使わない。skrifa から取り出した輪郭（ベクター・Bitmap と同じもの）を fdsm の形に組み立てる
- 却下案：msdfgen の既存のバインディング（`msdfgen-sys` 0.2.1）。Windows 用の生成済みのバインディングがなく、bindgen（libclang）と C++ のビルドが要る
- 却下案：msdfgen への自前の FFI。C++ のソースと C のラッパーを持つ必要があり、手間とビルドの要件が増える

### 描き方の選択

**決定：描き方は `TextWrite::method` で選ぶ。**整形の結果（`TextLayout`）は描き方によらず共通。

```rust
pub enum GlyphMethod {
    Vector, // 輪郭を三角形化（上記）
    Bitmap { hinting: Hinting }, // 画面上の大きさでラスタライズした画素（ヒンティングは下記）
    Sdf,    // 符号付き距離（msdf feature）
    Msdf,   // 多チャンネルの符号付き距離（msdf feature）
}
```

- 描き方ごとに使うシェーダーが違う（下記）。描き方を変えたら `Object*` のシェーダーも変える
- `Sdf` / `Msdf` を `msdf` feature なしで使うと panic（誤用）。列挙子は feature によらず残し、`TextWrite` の形を変えない（`write_text`・`prepare_glyphs`・`text_shader` のどれでも panic）

### グリフのアトラス

**決定：`Bitmap` / `Sdf` / `Msdf` のグリフは、テクスチャの `TextureAtlas`（§11）とは別の、グリフ専用のアトラスに置く。**

- 今のアトラスは `Rgba8UnormSrgb` で、距離の値を sRGB として読むと歪む。また 1 画素 4 バイトで、1 チャンネルで済むグリフには無駄が多い
- **フォーマット：**`Bitmap`（覆い率）と `Sdf` は `R8Unorm`、`Msdf` は `Rgba8Unorm`（MTSDF：rgb が多チャンネルの距離、a が通常の距離）。どちらも線形のまま読む。フォーマットごとに `texture_2d_array` を 1 つずつ持つ
- 棚方式の詰め込み・余白・レイヤーを増やす仕組みは `TextureAtlas` と同じ（§11 詰め込み方・容量を超えた場合）。配置は `end_frame` で `GpuContext` が決める（§11 GPU との分担）
- **ミップマップは作らない。**`Bitmap` は画面上の大きさで作るため要らず、`Sdf` / `Msdf` は縮小しても距離から境目を求められる（ミップマップで距離を平均すると形が崩れる）
- サンプラーは線形補間のものを別に持つ（テクスチャのアトラスのサンプラーは `Nearest` にできるため）

```rust
pub struct GlyphAtlasConfig {
    pub size: u32,           // 1 レイヤーの幅・高さ（画素、正方形）
    pub initial_layers: u32, // フォーマットごとに最初に作るレイヤー数
    pub max_layers: u32,     // フォーマットごとのレイヤー数の上限
    pub padding: u32,        // 各グリフの周りの余白（画素）
}
// LonasConfig::glyph_atlas に置く。値の検査は TextureAtlasConfig と同じ
```

- `GlyphAtlasConfig` は GPU 側（アトラスの置き場所）の設定だけを持つ。グリフの画素を作る側の設定は `TextConfig`（下記の「CPU 側の設定」）に置く

#### 頂点からの参照：グリフの番号と表

**決定：アトラス上のグリフは番号（グリフのスロット）で指し、番号から範囲とレイヤーを引く表（`glyph_rects`）を `GpuContext` が持つ。`texture_rects`（§11 UV の変換）と同じ形。**

```wgsl
struct GlyphRect {
    rect: vec4<f32>, // アトラス上の範囲（xy = 左上の UV、zw = 大きさの UV）。余白は含まない
    layer: u32,
    // 距離の幅を UV に直す値など、Sdf / Msdf の計算に要るもの（細部は実装で決める）
}

// write_text が書く頂点（Bitmap / Sdf / Msdf）
uv       = グリフの四角形の中の 0〜1
normal.x = グリフのスロット番号（f32 で表す整数）
normal.y = 太らせる量（Sdf / Msdf の太字・縁取り。em に対する割合）
normal.z = 0
```

- `texture_slot` はインスタンスごとに 1 つのため、1 つの `Object*` で多くのグリフを指すのに使えない。番号を頂点に持たせる
- 配置は `end_frame` で決まるため、`write_text` の時点でアトラス上の位置は分からない。番号なら書き込みの時点で分かり、追い出して置き直しても頂点を書き直さなくてよい
- **アトラスを使う描き方のテキストの頂点では、`normal` を法線として使えない。**テキストは平らなため、法線が要るシェーダーは定数（0, 0, 1）を使う
- `normal` を送るため、アトラスを使う描き方の `Object*` は `VertexLayout::PositionColorUvNormal` の `DrawManager*` で描く（他の `VertexLayout` では番号が捨てられ、§10 頂点の並び方の警告が出る）
- **番号 0 は塗りつぶしの領域にする**（覆い率 1、距離は内側）。`HideBox`・下線などの線は、番号 0 を指す形で書く。テキストの `Object*` の中を 1 つのシェーダーで描ける（テクスチャの番号 0 の予約、§11 texture() を呼ばなかった Object* と同じ考え方）
- アトラスには番号を持たない**空の領域**（1 画素、余白も 0）も置く。追い出したグリフ・置けなかったグリフの表の要素はここを向く（幅 0 で 1 画素の中心を読み、距離の幅と 1 em の大きさも 0 のため、どの描き方でも覆い率 0）。古い位置に入ったほかのグリフを読まないため（下記の「満杯の時」）
- 表は番号の最大値まで大きくする
- 却下案：`uv` にアトラス上の座標を直接入れる。レイヤーを `uv` の整数部などに詰める必要があり、配置を `ResourceManager` が決めるために、アトラスの設定を `ResourceManager` が知ることになる

#### グリフの作り方

| 描き方 | 作る場所 | キャッシュのキー | 太字・縁取り |
|---|---|---|---|
| `Bitmap` | zeno で、画面上の大きさ（`size × pixel_scale` を整数の画素に丸めた値）でラスタライズする | `(FontId, グリフ, 画素の大きさ, ヒンティング, 合成の太字, 縁取り)` | ベクターと同じく、ずらした複製を 1 つのパスにまとめ、nonzero で塗る |
| `Sdf` / `Msdf` | fdsm で `sdf_em_size` の大きさで作る | `(FontId, グリフ)` | シェーダーで境目を `normal.y` だけ外にずらす。縁取りは、同じ四角形を `normal.y` を縁取りの分だけ大きくして字の後ろに書き、縁取りの色を頂点の色に入れる |

- **決定：グリフの画素は、キャッシュにないものを `write_text` の中で（CPU で）作る。**転送は `end_frame` でテクスチャと同じ経路を使う
  - 初めて出てくる字が多いフレーム（日本語の長い文章など）は、そのフレームの `write_text` が重くなる
- **決定：ラスタライズには zeno を使う。**nonzero の塗りに対応し、覆い率を正確に求める。重なった輪郭や合成の太字をそのまま扱える
  - 却下案：ab_glyph_rasterizer（塗りの規則を持たず覆い率を足し合わせるため、重なった部分の濃さがおかしくなる）
  - 却下案：lyon で三角形化した形を GPU で MSAA を使って描く（覆い率がサンプル数の段階しかなく、小さい文字の質が落ちる）
- `Bitmap` は字の左上を画素の格子にそろえる（`pixel_scale` で画素の大きさを求める）。ぼやけないようにするため。画素より細かい位置に応じた作り分けはしない
- `Bitmap` は画面上の大きさで作るため、拡大・縮小・3D の斜めからの表示には向かない。その用途には `Sdf` / `Msdf` か `Vector` を使う
- `Sdf` / `Msdf` で太らせる量（`bold_weight`・`outline_width`）が `sdf_range` で表せる量を超えたら、表せる量に切り詰め、一度だけ `log` で警告する

#### Sdf / Msdf の細部（段階 12 で決めたこと）

- **距離の幅：**画素の値 0〜1 が距離 `−sdf_range / 2`〜`+sdf_range / 2`（画素、内側が正）を表す（fdsm・msdfgen と同じ）。そのため太らせられる量（太字 + 縁取り）の上限は `sdf_range / 2 / sdf_em_size`（em）
- **大きさ：**グリフの輪郭の外接矩形を `sdf_em_size` 倍し、上下左右に `ceil(sdf_range / 2)` 画素の余白を足した大きさで作る。太らせた境目もこの範囲に収まるため、縁取りも字と同じ四角形で書く
- `Sdf` は `R8Unorm`（1 チャンネルの距離）、`Msdf` は `Rgba8Unorm` の MTSDF（rgb が多チャンネル、a が通常の距離）。`Msdf` は fdsm の誤りの補正（`correct_error_mtsdf`）をかける。どちらも nonzero で符号を補正する（重なった輪郭のため）
- **決定：重なった輪郭は、距離を作る前に外形に合わせる（`src/text/union.rs`）。**辺を交わる所で切り、片側だけが nonzero の内側になる辺だけを残して、つなぎ直す。符号の補正は元の輪郭でする
  - 理由：距離は一番近い辺までなので、形の内側に残った辺の上で 0 に近くなる。符号を直しても値は境目のすぐ上のままで、細い切れ目が出る。可変フォント（Noto Sans JP など）は、ほとんどの字で輪郭が重なる
  - 重なりのない字は、元の輪郭をそのまま使う。1 つの 3 次曲線が自分と交わる形（輪）は切らない（フォントにほとんどない）
  - 交わる点は lyon_geom（`lyon_tessellation` に含まれる）で求める。新しい依存は増やさない
  - 時間：1 字を作る時間の増加は 5〜9 %（Noto Sans JP・`sdf_em_size` 48）。ほとんどは fdsm の距離の計算
  - 却下案：輪郭ごとに距離を作って合わせる（msdfgen の overlap support）。fdsm になく、1 つの輪郭が自分と重なる字は直らない
- **決定：輪郭の座標は 2^-20 画素の格子にそろえてから fdsm に渡す。**fdsm は、角までの距離がぴったり等しい 2 つの辺から、点に対してより直角な方を選ぶ。端の計算に丸めの誤差が出ると近くの角で違う辺を選び、`Msdf` に、辺を角の先へ延ばした細い線のごみが出る
- **グリフの番号は `Bitmap` と同じ表・同じ番号の発行元を使う。**番号ごとに、どちらのフォーマットのアトラスに置いたかが決まる。番号 0（塗りつぶしの領域）は、`R8Unorm` と `Rgba8Unorm` の両方の同じ位置に置き、どちらから読んでも内側（距離が最大）になる
- `GlyphRect` の予約のうち 2 つを使う：`distance_range: f32`（`sdf_range`）・`em_size: f32`（`sdf_em_size`）。シェーダーは距離を画素に直し、`normal.y × em_size` を足してから、`fwidth` でぼかす
- 四角形は画素の格子にそろえない（拡大・縮小する前提のため）。`uv`・`normal.x`・`Italic`・`Shadow`・`HideBox`・線の扱いは `Bitmap` と同じ
- `Msdf` は多チャンネルの中央値（median）で角を保つ。太らせる量が大きいと角が丸くなりにくいことがある（msdfgen と同じ性質）
- `Italic`・`Shadow`・`Obfuscated` はベクターと同じく、書き込む時に四角形をずらす・傾ける・差し替える

#### 満杯の時：追い出し

**決定：レイヤーを `max_layers` まで増やした後は、最後に使ったフレームが古いグリフから追い出す。**

- `write_text` でグリフを書いた時に、`ResourceManager` がそのグリフの最後に使ったフレームを記録する（`Object*` は毎フレーム `begin`〜`end` で書き直すため、描いているグリフは毎フレーム記録される）
- `end_frame` で置き場所が足りない時は、そのフレームに使わなかったグリフを古い順に追い出し、棚の空きを再利用する
- **決定：そのフレームに使うグリフだけで溢れた場合は、入らないグリフをそのフレームは描かない。**止まらないようにする
  - 入らないグリフはアトラスに置かず、表（`glyph_rects`）の要素を空の領域に向ける。その字だけが描かれず、ほかの字はいつも通り描かれる
  - 置けなかったグリフはアトラスにないものとして扱い、次にそのグリフを使ったフレームでまた置こうとする。空きができていれば、そのフレームから描かれる（頂点は書き直さない、下記の「グリフの番号と、追い出した後」）
  - `log` で警告する。何度も溢れてもログが埋まらないよう、`GpuContext` ごとに 1 回だけ
  - 大きな字の日本語が多く並ぶ時などに起こる。描けない字があるなら `glyph_atlas` の `size` か `max_layers` を増やす
- 却下案：そのフレームに使うグリフだけで溢れたら panic（前の決め方）。`end_frame` で起きるため使う側が `Err` のように受け止められず、字の数・大きさも前もって抑えにくいため、止まると困る
- 却下案：テクスチャと同じく `max_layers` を超えたら panic。長く動かすと使った字が増え続け、いつか止まる

#### グリフの番号と、追い出した後（段階 11 で決めたこと）

**決定：グリフの番号は、`ResourceManager` がグリフの画素を作った時に発行する。追い出しても番号と画素を持ち続け、次に使った時に同じ番号のまま置き直す。**

- 頂点の `normal.x` に書いた番号が変わらないため、置き直しても頂点を書き直さない（上記の「頂点からの参照」）
- グリフの画素（覆い率、1 画素 1 バイト）は、GPU に送った後も `ResourceManager` に残す。置き直す時に作り直さず、`max_new_glyphs_per_frame` の数にも入れない
- 番号を捨てるのは、そのフォントの `unregister_font` の時だけ。番号は 1 から発行し、捨てた番号は再利用する
- **決定：残す画素の合計には上限（16 MiB）を設け、超えたら、そのフレームに使わなかったグリフの画素だけを、最後に使ったフレームが古い順に捨てる。**番号・大きさ・位置・アトラス上の配置は残す
  - `Bitmap` は画素の大きさごとに別のグリフになるため、大きさを少しずつ変える字や、長く動かして多くの字を使った時に、画素が増え続ける（200px の数字 1 つで 40 KB ほど）。上限がないと、アトラス（GPU）は `max_layers` で止まるのに、CPU の写しだけが増える
  - 捨てた画素が要るのは、**アトラスから追い出された後に、その字をまた使った時だけ**。その時（`write_text`・`prepare_glyphs`）に同じキーから作り直し、同じ番号のまま置き直す。同じフォント・同じキーからは同じ画素ができるため、頂点に書いた大きさ・位置とも合う。アトラスにある間は、画素がなくても何も作り直さない
  - 作り直しは `max_new_glyphs_per_frame` の数に入れない。入れると、一度描いた字が一瞬消える（下の却下案）
  - 捨てるのは `end_frame` の最後（そのフレームの分をアトラスへ送った後）。超えるたびに並べ替えないよう、上限の 3/4 まで減らす。そのフレームに使ったグリフ・これから送るグリフの画素は捨てない
  - 上限の中に収まっている間は、今までと何も変わらない（作り直しは起きない）
- **番号は捨てない（上限を設けない）。**`keep`（§2）で書き直さない `Object*` の頂点が番号を持ち続けるため、使われていない番号かどうかを `ResourceManager` は知れない。番号を再利用すると、`keep` している字が別の字になる。番号ごとに残るのは、キー・大きさ・表の要素（合わせて 100 バイトほど）だけ
- 却下案：追い出した時に番号と画素を捨てる。次に使う時に別の番号になり、頂点を書き直すことになる
- 却下案：追い出した時に画素だけ捨て、次に使う時に作り直す**（その数を上限に入れる）**。その字を作る負担が、上限（`max_new_glyphs_per_frame`）で後回しになり、一度描いた字が一瞬消える
- 却下案：使わなかったフレームの数で、番号ごと捨てる（上の「番号は捨てない」の理由）

**決定：GPU への転送と追い出しは `end_frame` の「2. リソースの反映」で行う。**

- `ResourceManager` は、そのフレームに新しく作ったグリフと、追い出されていたのに使ったグリフの番号を溜める。`GpuContext` はそれを取り出して置き、置き場所がなければ追い出す（追い出したことを `ResourceManager` に知らせる）
- 追い出す候補は、そのフレームに使わなかった（最後に使ったフレームが今のフレームより前の）グリフ。最後に使ったフレームが古い順に、置けるまで追い出す
- グリフの番号の表（`glyph_rects`）の要素は `TextureRect` と同じ 32 バイト（`rect: vec4<f32>`・`layer: u32`・予約 3 つ）。予約のうち 2 つは段階 12 で `distance_range`・`em_size` にした（下記の「Sdf / Msdf の細部」）
- 余白は 0（覆い率 0・内側から遠い）で埋める。番号 0 の塗りつぶしの領域だけは、余白も 1 で埋める（どこを読んでも 1 になる）
- **注意：棚方式のため、追い出しても置けないことがある。**追い出したグリフの場所は、その棚の高さ・空いた幅に収まるグリフにしか使えない（§11 詰め込み方）。そのフレームに使わないグリフをすべて追い出しても置けなければ、そのグリフはそのフレームは描かない（上記の「満杯の時」）。大きさの違う字を多く使う場合は、`glyph_atlas` の `size` か `max_layers` に余裕を持たせる

**決定：`LonasConfig::glyph_atlas` とグリフの 4 つのバインディングは、`text` feature によらず持つ。**設定の形を feature で変えないため。`text` を外した場合も小さなアトラスは作られる

#### Bitmap の書き込み（段階 11 で決めたこと）

- 画素の大きさは `size × pixel_scale` を整数に丸めた値（1 以上）
- 四角形は、グリフの原点（ベースライン上）を書き込む座標で `1 / pixel_scale` の格子に丸め、そこから画素の位置（zeno の配置）だけずらす。2D で `Camera2D` の位置が整数・`zoom` が 1 なら、画素の格子にそろう
- `uv` は四角形の左上が (0, 0)、右下が (1, 1)。グリフの画素の行の順（上から下）と同じ
- `Italic`（合成）は四角形の頂点を、ベースラインからの高さに比例してずらす。`Shadow` は四角形をずらす
- `HideBox`・下線などの線は、ベクターと同じ形を、番号 0（塗りつぶしの領域）を指す頂点で書く
- 覆い率を不透明度に掛けるため、`Bitmap` のテキストは `Blend::Alpha` で描く（`Opaque` では字の四角形がそのまま塗られる）
- `lonas::wgsl::GLYPH` の関数は、アトラス・サンプラー・`GlyphRect`・`uv` を引数で受け取る（`fn lonas_glyph_bitmap(atlas: texture_2d_array<f32>, atlas_sampler: sampler, rect: GlyphRect, uv: vec2<f32>) -> f32`）。WGSL ではストレージの配列を関数に渡しにくいため、表の要素を渡す

#### シェーダー

**決定：グリフの覆い率を求める WGSL の関数と、それを使ったテキスト用のシェーダーの両方を用意する。**

```rust
// 関数：自分のシェーダーに組み込む（STRUCTS と同じく先頭につなげる）
lonas::wgsl::GLYPH // GlyphRect と、lonas_glyph_bitmap / lonas_glyph_sdf / lonas_glyph_msdf（median・fwidth でのぼかし）

// 完成品：バインディング番号が BindingConfig 次第のため、設定から WGSL を作る
let src = lonas::wgsl::text_shader(&config.bindings, GlyphMethod::Msdf, Dimension::D2);
let shader = resource_manager.register_shader(&src)?;
```

- 完成品は頂点の色 × 覆い率を出す。`Vector` 用は頂点の色をそのまま出す
- `BindingConfig` に `glyph_atlas_r8`・`glyph_atlas_rgba`・`glyph_sampler`・`glyph_rects` を足す（§11 バインドグループ・バインディング番号）

#### ヒンティング

**決定：`Bitmap` だけ、`GlyphMethod::Bitmap { hinting }` でヒンティングを選べる。**

```rust
pub enum Hinting {
    None,  // 輪郭をそのまま使う
    Light, // skrifa の自動ヒンティングを縦方向だけに使う
}
```

- `Light` は横線の上下の位置を画素の格子に合わせ、小さい文字のぼやけを減らす。横方向は変えないため、送り幅も変わらず、`TextLayout`（整形の結果）は描き方によらず共通のまま
- `Bitmap` は画素の大きさごとに作るため、キャッシュのキーにヒンティングの有無を足すだけで済む
- 合成の太字・縁取りは、ヒンティングした輪郭をずらして作る
- `Vector` / `Sdf` / `Msdf` は拡大・縮小する前提のため、ヒンティングしない
- 却下案：横方向も合わせる `Full`（フォントの TrueType の命令を使う）。送り幅が画素の大きさごとに変わり、整形の結果が描き方と大きさに依存する

#### グリフを作る負担を分ける

**決定：グリフを前もって作る `prepare_glyphs` と、`write_text` が 1 フレームに作るグリフの上限（`TextConfig::max_new_glyphs_per_frame`）の両方を用意する。**

```rust
// 読み込み画面などで、書き込まずにグリフだけ作る
resource_manager.prepare_glyphs(&layout, GlyphMethod::Msdf, pixel_scale);
```

- `prepare_glyphs` は `TextLayout` に出てくるグリフを、指定した描き方で作ってキャッシュに入れる（`Vector` なら三角形化、他はアトラスの画素）。上限は受けない
  - 作ったグリフはそのフレームに使ったものとして記録する。ただしアトラスが満杯なら、使う前に追い出されることがある（上記の「満杯の時」）
  - `ResourceManager` は毎フレームの `end_frame` に要るため、別のスレッドで呼ぶには一時的に渡す必要がある。主な使い方は読み込みの間に呼ぶこと
- `write_text` は、上限を超えた分のグリフをそのフレームには作らず、**描かない**。次のフレーム以降に作られて現れる（`Object*` の頂点の数が変わるため、テキストの `Object*` は Dynamic、上記）
  - 書いた順に作るため、文章の先頭から現れる
  - 上限は全部の描き方に効く（`Vector` の三角形化も含む）。`None` なら上限なし
  - 1 フレームに作った数は `end_frame` で 0 に戻す（`ResourceManager` は `end_frame` でフレームの区切りを知る）
- 却下案：上限を超えた字を、仮に別の描き方（`Vector` など）で描く。仮の形を作る負担がかかり、見た目も途中で変わる
