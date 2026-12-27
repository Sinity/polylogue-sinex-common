//! Write the segment and extent list `hashed_blobs::conformance` keeps.
//!
//! `cargo run -p hashed-blobs --features conformance --example conformance_segment -- DIRECTORY`
//!
//! Only for an intended change of the stored format: the kept bytes are what
//! shows that segments written earlier still read.
use hashed_blobs::{conformance, Error, Preparation, SegmentWriter};
use std::io::Cursor;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::path::PathBuf::from(std::env::args().nth(1).ok_or("give a directory")?);
    let scratch = tempfile::tempdir_in(&directory)?;
    let preparation = Preparation::new(scratch.path())?.with_frame_size(conformance::FRAME)?;
    let key = conformance::key();
    let check = || Ok::<_, Error>(());
    let mut writer = SegmentWriter::open(&directory, "segment.bin", 0, &[], 0o644)?;
    let prepared = conformance::blobs().map(|(bytes, sealed)| {
        if sealed {
            preparation.sealed_checked(Cursor::new(bytes), 3, &key, check)
        } else {
            preparation.plain_checked(&bytes[..], 3, check)
        }
    });
    let group = writer.append_group(prepared, |_| Ok(None))?.wait()?;
    let extents: String = group
        .extents
        .iter()
        .map(|extent| {
            let hex: String = extent.encode().iter().map(|b| format!("{b:02x}")).collect();
            hex + "\n"
        })
        .collect();
    std::fs::write(directory.join("extents.txt"), extents)?;
    writer.acknowledge(&group)?;
    Ok(())
}
