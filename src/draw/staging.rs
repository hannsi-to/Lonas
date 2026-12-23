// map 済みの staging バッファ（§6 転送）
// Object*::end が書き込み、end_frame で copy_buffer_to_buffer によってヒープへコピーする
// チャンクの大きさは、1 フレームに書く量に合わせる（64 KiB 〜 staging_chunk_size）
// しばらく使わなかった空きのチャンクは捨てる（§6 転送：使わないチャンクを手放す）

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// チャンクの大きさの下限（バイト）。staging_chunk_size の方が小さければそちら
const MIN_CHUNK_SIZE: u64 = 64 << 10;

struct Chunk {
    buffer: wgpu::Buffer,
    size: u64,
    used: u64,
    // 最後に書き込んだフレーム（recall で記録する）
    last_used: u64,
}

// 使い終わったチャンクを map し直している間、完了を待つ
struct InFlight {
    chunk: Chunk,
    ready: Arc<AtomicBool>,
}

pub(crate) struct StagingBelt {
    device: wgpu::Device,
    // チャンクの大きさの上限（LonasConfig::staging_chunk_size）
    chunk_size: u64,
    // このフレームに書いた量（バイト）
    written: u64,
    // 1 フレームに書く量の見込み（バイト）。前のフレームまでに書いた量から決め、書かないフレームが続くとゆっくり減らす
    demand: u64,
    // そのフレームで書き込み中のチャンク。Write の chunk はこの番号
    active: Vec<Chunk>,
    // map 済みで空いているチャンク
    free: Vec<Chunk>,
    in_flight: Vec<InFlight>,
}

impl StagingBelt {
    pub(crate) fn new(device: wgpu::Device, chunk_size: u64) -> Self {
        Self { device, chunk_size, written: 0, demand: 0, active: Vec::new(), free: Vec::new(), in_flight: Vec::new() }
    }

    // bytes を書き込み、そのチャンクの番号と範囲を返す
    pub(crate) fn write(&mut self, bytes: &[u8]) -> (u32, Range<u64>) {
        let size = bytes.len() as u64;
        assert!(size > 0 && size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT), "転送の大きさは 4 の倍数であること");

        let index = self.chunk_with_space(size);
        self.written += size;
        let chunk = &mut self.active[index];
        let start = chunk.used;
        let range = start..start + size;

        // 次の書き込み位置は map の境界（8 バイト）に揃える
        chunk.used = align_up(range.end, wgpu::MAP_ALIGNMENT);
        chunk
            .buffer
            .slice(range.clone())
            .get_mapped_range_mut()
            .expect("staging バッファが map されていません")
            .slice(..)
            .copy_from_slice(bytes);

        (index as u32, range)
    }

    pub(crate) fn buffer(&self, chunk: u32) -> &wgpu::Buffer {
        &self.active[chunk as usize].buffer
    }

    // GPU のコピーの前に map を解除する（end_frame）
    pub(crate) fn unmap_all(&mut self) {
        for chunk in &self.active {
            chunk.buffer.unmap();
        }
    }

    // submit の後、使ったチャンクを map し直す。完了は次以降の end_frame で確かめる
    pub(crate) fn recall(&mut self, frame: u64) {
        // 書く量が 1 フレームだけ減っても小さいチャンクに替えないよう、見込みは少しずつ減らす
        self.demand = self.written.max(self.demand - self.demand / 16);
        self.written = 0;

        for mut chunk in self.active.drain(..) {
            chunk.last_used = frame;

            let ready = Arc::new(AtomicBool::new(false));
            let signal = ready.clone();

            chunk.buffer.map_async(wgpu::MapMode::Write, .., move |result| {
                if result.is_ok() {
                    signal.store(true, Ordering::Release);
                }
            });

            self.in_flight.push(InFlight { chunk, ready });
        }
    }

    // map し直しが終わったチャンクを空きに戻す（device.poll の後に呼ぶ）
    pub(crate) fn reclaim(&mut self) {
        let (ready, waiting): (Vec<InFlight>, Vec<InFlight>) =
            self.in_flight.drain(..).partition(|flight| flight.ready.load(Ordering::Acquire));

        self.in_flight = waiting;
        self.free.extend(ready.into_iter().map(|flight| Chunk { used: 0, ..flight.chunk }));
    }

    // unused_frames のフレーム数だけ書き込みに使わなかった空きのチャンクを捨てる（end_frame の後片付け）
    // 描く量が減った DrawManager* や、書き直さない（keep だけの）DrawManager* が、多い時のチャンクを持ち続けないように
    pub(crate) fn trim(&mut self, frame: u64, unused_frames: u32) {
        self.free.retain(|chunk| frame.saturating_sub(chunk.last_used) <= unused_frames as u64);
    }

    // 書き込み中でないチャンクをすべて捨てる（DrawManager*::release_staging_buffers）
    // map し直している途中のチャンクも捨ててよい（GPU が読み終えるまでは wgpu が持つ）。次に書く時に作り直す
    pub(crate) fn release_idle(&mut self) {
        self.free.clear();
        self.in_flight.clear();
    }

    // 次に使うチャンクの大きさ。1 フレームに書く量が 1 つのチャンクに収まるようにする（上限は staging_chunk_size）
    // 見込みより多く書いているフレームでは、ここまでに書いた量の 2 倍を見込む
    fn wanted_size(&self) -> u64 {
        self.demand.max(self.written * 2).next_power_of_two().clamp(self.chunk_size.min(MIN_CHUNK_SIZE), self.chunk_size)
    }

    // テストで、持っているチャンクの大きさの合計（バイト）を確かめる
    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> u64 {
        self.active.iter().chain(&self.free).chain(self.in_flight.iter().map(|flight| &flight.chunk)).map(|chunk| chunk.size).sum()
    }

    // テストで、書き込んだチャンクの数を確かめる
    #[cfg(test)]
    pub(crate) fn chunk_counts(&self) -> (usize, usize, usize) {
        (self.active.len(), self.free.len(), self.in_flight.len())
    }

    fn chunk_with_space(&mut self, size: u64) -> usize {
        if let Some(index) = self.active.iter().position(|chunk| chunk.size - chunk.used >= size) {
            return index;
        }

        // map し直しが終わっていれば、新しく作る前に空きに戻す
        self.reclaim();

        // 空きのうち、見込みの量が入る中で最も小さいものを使う。なければ、その大きさで作る
        // 大きさの合わないチャンク（一度だけ要った大きいもの・書く量が増える前の小さいもの）は使われなくなり、trim で捨てられる
        let wanted = size.max(self.wanted_size());
        let fitting = self.free.iter().enumerate().filter(|(_, chunk)| chunk.size >= wanted).min_by_key(|(_, chunk)| chunk.size).map(|(index, _)| index);
        let chunk = match fitting {
            Some(index) => self.free.swap_remove(index),
            None => self.create_chunk(wanted),
        };

        self.active.push(chunk);
        self.active.len() - 1
    }

    // 空いた map 済みのチャンクがなければ新しく作る。作った時点で map 済みのため待ちが起きない
    // 1 回の書き込みが staging_chunk_size より大きい場合は、その大きさの専用のチャンクを作る
    fn create_chunk(&self, size: u64) -> Chunk {
        let size = align_up(size, wgpu::MAP_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Lonas staging"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });

        Chunk { buffer, size, used: 0, last_used: 0 }
    }
}

fn align_up(value: u64, alignment: u64) -> u64 {
    value.div_ceil(alignment) * alignment
}
