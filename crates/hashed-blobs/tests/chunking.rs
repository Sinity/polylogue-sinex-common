use hashed_blobs::{
    ChunkSizes, Chunker, Extent, Hash, Preparation, Prepared, Reader, SegmentWriter,
};
use std::{collections::HashMap, io::Read, path::Path};

fn noise(len: usize, mut state: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}
fn chunks(chunker: &Chunker, bytes: &[u8]) -> Vec<Vec<u8>> {
    chunker.chunks(bytes).map(Result::unwrap).collect()
}
fn small() -> ChunkSizes {
    ChunkSizes::new(64, 256, 1024).unwrap()
}

/// A product stand-in: one segment, a committed hash index, commit per group.
struct Store {
    preparation: Preparation,
    writer: SegmentWriter,
    index: HashMap<Hash, Extent>,
    appended_bytes: u64,
}
impl Store {
    fn new(root: &Path) -> Self {
        Self {
            preparation: Preparation::new(root.join("scratch")).unwrap(),
            writer: SegmentWriter::open(root, "segment.zst", 0, &[], 0o600).unwrap(),
            index: HashMap::new(),
            appended_bytes: 0,
        }
    }
    fn commit(&mut self, prepared: Vec<Prepared>) {
        let group = self
            .writer
            .append_group(prepared.into_iter().map(Ok), |hash| {
                Ok(self.index.get(hash).cloned())
            })
            .unwrap()
            .wait()
            .unwrap();
        self.writer.acknowledge(&group).unwrap();
        self.appended_bytes += group.metrics.appended_bytes;
        for extent in &group.extents {
            self.index.insert(extent.hash, extent.clone());
        }
    }
    /// Prepares only the chunks the index does not hold.
    fn store(&mut self, bytes: &[u8], sizes: ChunkSizes) -> Vec<Extent> {
        let mut names = Vec::new();
        let mut prepared = Vec::new();
        for chunk in chunks(&Chunker::plain(sizes), bytes) {
            let name = Hash::of(&chunk);
            names.push(name);
            if !self.index.contains_key(&name) {
                prepared.push(
                    self.preparation
                        .plain_checked(&chunk[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                        .unwrap(),
                );
            }
        }
        self.commit(prepared);
        names.iter().map(|name| self.index[name].clone()).collect()
    }
}

/// A synthetic conversation: a JSON document whose messages array grows.
fn message(number: usize, len: usize) -> String {
    let words = [
        "the", "segment", "reads", "chunk", "writer", "commits", "a", "group", "of", "frames",
        "and", "returns", "extents", "in", "order", "while", "readers",
    ];
    let mut text = String::new();
    let mut state = (number as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    while text.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        text.push_str(words[(state % words.len() as u64) as usize]);
        text.push(' ');
        if state.is_multiple_of(11) {
            text.push_str(&format!("{} ", state % 100_000));
        }
    }
    text.truncate(len);
    format!("{{\"id\":{number},\"role\":\"assistant\",\"text\":\"{text}\"}}")
}
fn document(messages: &[String]) -> Vec<u8> {
    format!("{{\"messages\":[{}]}}", messages.join(",")).into_bytes()
}

#[test]
fn rewrite_costs_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::new(dir.path());
    let sizes = ChunkSizes::default();
    let mut messages: Vec<String> = (0..512).map(|n| message(n, 2048)).collect();
    let mut revisions = Vec::new();
    for revision in 0..300 {
        messages.push(message(512 + revision, 2048));
        let bytes = document(&messages);
        let extents = store.store(&bytes, sizes);
        revisions.push((bytes, extents));
    }
    let final_size = revisions.last().unwrap().0.len() as u64;
    assert!(final_size > 1 << 20);
    let bound = final_size * 12 / 10 + 300 * sizes.max() as u64;
    assert!(
        store.appended_bytes <= bound,
        "{} new blob bytes exceed {bound}",
        store.appended_bytes
    );
    let reader = Reader::new(dir.path());
    for (bytes, extents) in &revisions {
        assert_eq!(&reader.read(extents, None).unwrap(), bytes);
    }
}

#[test]
fn chunks_cover_the_stream_within_bounds() {
    let sizes = small();
    let chunker = Chunker::plain(sizes);
    let lengths = [
        0,
        1,
        63,
        64,
        65,
        255,
        256,
        1023,
        1024,
        1025,
        3 * 1024 + 7,
        50_000,
    ];
    for (seed, &len) in lengths.iter().enumerate() {
        let bytes = noise(len, seed as u64 + 1);
        let pieces = chunks(&chunker, &bytes);
        assert_eq!(pieces.concat(), bytes);
        if len == 0 {
            assert_eq!(pieces, vec![Vec::<u8>::new()]);
            continue;
        }
        let (last, body) = pieces.split_last().unwrap();
        assert!(!last.is_empty() && last.len() <= sizes.max());
        for piece in body {
            assert!((sizes.min()..=sizes.max()).contains(&piece.len()));
        }
    }
    // A run of one byte value cuts identically every time, so it is stored once.
    let zeros = vec![0u8; 10 * 1024 + 5];
    let pieces = chunks(&chunker, &zeros);
    assert_eq!(pieces.concat(), zeros);
    let (_, body) = pieces.split_last().unwrap();
    assert!(body.len() >= 10 && body.iter().all(|piece| piece == &body[0]));
}

/// Hands out one to `step` bytes per read, cycling.
struct Trickle<'a> {
    bytes: &'a [u8],
    step: usize,
    next: usize,
}
impl Read for Trickle<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.next = self.next % self.step + 1;
        let n = self.next.min(out.len()).min(self.bytes.len());
        out[..n].copy_from_slice(&self.bytes[..n]);
        self.bytes = &self.bytes[n..];
        Ok(n)
    }
}

#[test]
fn cut_points_depend_only_on_content() {
    let chunker = Chunker::plain(small());
    let bytes = noise(40_000, 7);
    let whole = chunks(&chunker, &bytes);
    for step in [1, 3, 100, 4096] {
        let trickled: Vec<_> = chunker
            .chunks(Trickle {
                bytes: &bytes,
                step,
                next: 0,
            })
            .map(Result::unwrap)
            .collect();
        assert_eq!(trickled, whole);
    }
    // Appending to a stream keeps every chunk of the prefix but its last.
    let prefix = chunks(&chunker, &bytes[..25_000]);
    assert_eq!(whole[..prefix.len() - 1], prefix[..prefix.len() - 1]);
}

#[test]
fn an_edit_changes_only_nearby_chunks() {
    let chunker = Chunker::plain(ChunkSizes::default());
    let bytes = noise(4 << 20, 11);
    let before: std::collections::HashSet<_> = chunks(&chunker, &bytes).into_iter().collect();
    let middle = bytes.len() / 2;
    let inserted = [&bytes[..middle], &noise(100, 12)[..], &bytes[middle..]].concat();
    let removed = [&bytes[..middle], &bytes[middle + 100..]].concat();
    let overwritten = [
        &bytes[..middle],
        &noise(100, 13)[..],
        &bytes[middle + 100..],
    ]
    .concat();
    for edited in [inserted, removed, overwritten] {
        let after = chunks(&chunker, &edited);
        let new = after
            .iter()
            .filter(|chunk| !before.contains(*chunk))
            .count();
        assert!((1..=3).contains(&new), "{new} chunks changed");
    }
}

#[test]
fn chunk_sizes_are_checked() {
    assert!(ChunkSizes::new(0, 256, 1024).is_err());
    assert!(ChunkSizes::new(300, 256, 1024).is_err());
    assert!(ChunkSizes::new(64, 300, 1024).is_err());
    assert!(ChunkSizes::new(64, 256, 128).is_err());
    assert!(ChunkSizes::new(1, 4, 8).is_err());
    let sizes = ChunkSizes::default();
    assert_eq!(
        (sizes.min(), sizes.target(), sizes.max()),
        (16 << 10, 64 << 10, 256 << 10)
    );
}
