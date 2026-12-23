//! Content-defined chunking: FastCDC normalised cut points over a stream, so
//! that a rewritten stream is stored as chunk blobs and every chunk the
//! product already holds is reused.
use crate::{Error, Result};
use std::io::Read;

/// Chunk length bounds. Every chunk but a stream's last lies in `min..=max`;
/// cut points are about `target` apart. Changing them moves every boundary, so
/// a product keeps one setting for all revisions of an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkSizes {
    min: usize,
    target: usize,
    max: usize,
}
impl Default for ChunkSizes {
    /// 16 KiB minimum, 64 KiB target, 256 KiB maximum.
    fn default() -> Self {
        Self {
            min: 16 << 10,
            target: 64 << 10,
            max: 256 << 10,
        }
    }
}
impl ChunkSizes {
    /// `target` is a power of two of at least 8; `0 < min <= target <= max`.
    pub fn new(min: usize, target: usize, max: usize) -> Result<Self> {
        if min == 0 || min > target || target > max || target < 8 || !target.is_power_of_two() {
            return Err(Error::Refused(
                "chunk sizes need 0 < min <= target <= max, target a power of two of at least 8"
                    .into(),
            ));
        }
        Ok(Self { min, target, max })
    }
    pub fn min(&self) -> usize {
        self.min
    }
    pub fn target(&self) -> usize {
        self.target
    }
    pub fn max(&self) -> usize {
        self.max
    }
}

/// Finds cut points with a gear rolling hash. The gear table is public
/// and fixed.
#[derive(Clone)]
pub struct Chunker {
    gear: Box<[u64; 256]>,
    sizes: ChunkSizes,
    /// Mask before `target`: two more bits than the target's, so cuts are rarer.
    strict: u64,
    /// Mask after `target`: two fewer bits, so cuts come sooner.
    loose: u64,
}
impl Chunker {
    pub fn plain(sizes: ChunkSizes) -> Self {
        let seed = blake3::derive_key("hashed-blobs chunk gear v1", b"");
        let mut bytes = [0u8; 256 * 8];
        blake3::Hasher::new_keyed(&seed)
            .finalize_xof()
            .fill(&mut bytes);
        let mut gear = Box::new([0u64; 256]);
        for (value, word) in gear.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *value = u64::from_le_bytes(*word);
        }
        let bits = sizes.target.trailing_zeros();
        // The top bits of a left-shifting gear hash depend on the last 64
        // bytes; the low bits only on the last few.
        let top = |n: u32| if n == 0 { 0 } else { !0u64 << (64 - n.min(64)) };
        Self {
            gear,
            sizes,
            strict: top(bits + 2),
            loose: top(bits.saturating_sub(2)),
        }
    }
    pub fn sizes(&self) -> ChunkSizes {
        self.sizes
    }
    /// The length of the first chunk of `bytes`. Unless `bytes` is the rest of
    /// the stream, it must hold at least `max` bytes, since a cut depends on
    /// bytes up to the cut itself.
    pub fn cut(&self, bytes: &[u8]) -> usize {
        let ChunkSizes { min, target, max } = self.sizes;
        if bytes.len() <= min {
            return bytes.len();
        }
        let end = bytes.len().min(max);
        let normal = end.min(target);
        let mut hash = 0u64;
        for (position, &byte) in bytes.iter().enumerate().take(normal).skip(min) {
            hash = (hash << 1).wrapping_add(self.gear[byte as usize]);
            if hash & self.strict == 0 {
                return position + 1;
            }
        }
        for (position, &byte) in bytes.iter().enumerate().take(end).skip(normal) {
            hash = (hash << 1).wrapping_add(self.gear[byte as usize]);
            if hash & self.loose == 0 {
                return position + 1;
            }
        }
        end
    }
    /// The chunks of a stream, in order, holding at most `2 × max` bytes at a
    /// time. An empty stream is one empty chunk, so every stream has a chunk.
    pub fn chunks<R: Read>(&self, reader: R) -> Chunks<'_, R> {
        Chunks {
            chunker: self,
            reader,
            buffer: Vec::with_capacity(self.sizes.max * 2),
            start: 0,
            ended: false,
            emitted: false,
            failed: false,
        }
    }
}

pub struct Chunks<'a, R> {
    chunker: &'a Chunker,
    reader: R,
    buffer: Vec<u8>,
    start: usize,
    ended: bool,
    emitted: bool,
    failed: bool,
}
impl<R: Read> Chunks<'_, R> {
    fn fill(&mut self) -> std::io::Result<()> {
        let max = self.chunker.sizes.max;
        if self.start > 0 && self.buffer.len() - self.start < max {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        while !self.ended && self.buffer.len() - self.start < max {
            let have = self.buffer.len();
            self.buffer.resize(self.start + max * 2, 0);
            let read = loop {
                match self.reader.read(&mut self.buffer[have..]) {
                    Ok(n) => break Ok(n),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => break Err(error),
                }
            };
            match read {
                Ok(n) => {
                    self.buffer.truncate(have + n);
                    self.ended = n == 0;
                }
                Err(error) => {
                    self.buffer.truncate(have);
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}
impl<R: Read> Iterator for Chunks<'_, R> {
    type Item = Result<Vec<u8>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        if let Err(error) = self.fill() {
            self.failed = true;
            return Some(Err(error.into()));
        }
        let rest = &self.buffer[self.start..];
        if rest.is_empty() && (self.emitted || !self.ended) {
            return None;
        }
        let n = self.chunker.cut(rest);
        let chunk = rest[..n].to_vec();
        self.start += n;
        self.emitted = true;
        Some(Ok(chunk))
    }
}

#[cfg(test)]
mod tests;
