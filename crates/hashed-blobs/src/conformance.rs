//! One segment written once and kept as bytes, for tests that read the stored
//! format as each product's own store does.
//!
//! Tests that write what they read would also pass after a change that made
//! existing segments unreadable. This segment stays as it was written, so it
//! stands for the bytes both products already hold. It is written again only
//! when the stored format changes on purpose (`examples/conformance_segment.rs`).
use crate::{DataKey, Extent};
use std::{
    fs::OpenOptions,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

/// The frame size the segment was written with, small enough that every
/// nonempty blob but the shortest has several frames.
pub const FRAME: usize = 256;

/// The content of each blob in the order the segment holds them, and whether
/// it is sealed with [`key`].
pub fn blobs() -> [(Vec<u8>, bool); 6] {
    [
        (content(3, 1000), false),
        (content(5, 700), false),
        (content(11, 500), false),
        (content(7, 600), true),
        (Vec::new(), false),
        (content(13, 720), false),
    ]
}
fn content(step: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * i * step + i / 7) % 251) as u8)
        .collect()
}
/// The synthetic key of the sealed blob.
pub fn key() -> DataKey {
    DataKey {
        key_ref: "conformance".into(),
        key: [7; 32],
    }
}

/// Stored extents and the exact bytes they hold, in order.
pub struct Stored {
    pub extents: Vec<Extent>,
    pub bytes: Vec<u8>,
}

/// The segment in a product's store directory.
pub struct Placed {
    /// A stream of three chunks.
    pub first: Stored,
    /// The stream after an edit: its second chunk is a new blob, the last one
    /// in the segment. The other two are the first revision's.
    pub edited: Stored,
    pub empty: Stored,
    /// One blob sealed with [`key`].
    pub sealed: Stored,
    /// The segment's length, which the product records as committed.
    pub end: u64,
    path: PathBuf,
}

/// Write the segment as `segment` under `root`, the way the product names its
/// own segment file.
pub fn place(root: &Path, segment: &str) -> io::Result<Placed> {
    let bytes = include_bytes!("conformance/segment.bin");
    let path = root.join(segment);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::write(&path, bytes)?;
    let extents: Vec<Extent> = include_str!("conformance/extents.txt")
        .lines()
        .map(|line| Extent {
            segment: segment.into(),
            ..Extent::decode(&unhex(line)).expect("a recorded extent descriptor")
        })
        .collect();
    let blobs = blobs();
    let stored = |parts: &[usize]| Stored {
        extents: parts.iter().map(|part| extents[*part].clone()).collect(),
        bytes: parts
            .iter()
            .flat_map(|part| blobs[*part].0.clone())
            .collect(),
    };
    Ok(Placed {
        first: stored(&[0, 1, 2]),
        edited: stored(&[0, 5, 2]),
        sealed: stored(&[3]),
        empty: stored(&[4]),
        end: bytes.len() as u64,
        path,
    })
}
fn unhex(line: &str) -> Vec<u8> {
    (0..line.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&line[at..at + 2], 16).expect("hex digits"))
        .collect()
}

impl Placed {
    /// Change one stored byte of the edited revision's own chunk.
    pub fn change_chunk(&self) -> io::Result<()> {
        let at = self.edited.extents[1].offset + 20;
        let file = OpenOptions::new().read(true).write(true).open(&self.path)?;
        let mut byte = [0];
        file.read_exact_at(&mut byte, at)?;
        file.write_all_at(&[byte[0] ^ 1], at)
    }
    /// End the file inside the first frame of the edited revision's own chunk.
    pub fn cut_frame(&self) -> io::Result<()> {
        let end = self.edited.extents[1].offset + 20;
        OpenOptions::new()
            .write(true)
            .open(&self.path)?
            .set_len(end)
    }
}

#[cfg(test)]
mod tests;
