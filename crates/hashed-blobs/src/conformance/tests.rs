use super::*;
use crate::{Error, Hash, Reader};

fn placed() -> (tempfile::TempDir, Placed) {
    let root = tempfile::tempdir().unwrap();
    let placed = place(root.path(), "segments/one.seg").unwrap();
    (root, placed)
}

#[test]
fn the_kept_segment_reads_back_exactly() {
    let (root, placed) = placed();
    let reader = Reader::new(root.path());
    for stored in [&placed.first, &placed.edited, &placed.empty] {
        assert_eq!(reader.read(&stored.extents, None).unwrap(), stored.bytes);
        assert!(reader.scan(&stored.extents).is_empty());
    }
    assert_eq!(
        reader
            .read_range(&placed.edited.extents, 900, 1000, None)
            .unwrap(),
        placed.edited.bytes[900..1900]
    );
    let sealed = &placed.sealed;
    assert_eq!(
        reader.read(&sealed.extents, Some(&key())).unwrap(),
        sealed.bytes
    );
    assert!(matches!(
        reader.read(&sealed.extents, None),
        Err(Error::Locked(_))
    ));
}

/// The kept bytes agree with the documented format without this crate's reader:
/// names are BLAKE3 of the content and plain frames are standard zstd.
#[test]
fn the_kept_segment_is_the_documented_format() {
    let segment = include_bytes!("segment.bin");
    let (_root, placed) = placed();
    let mut at = 0;
    for extent in placed.first.extents.iter().chain(&placed.edited.extents) {
        let stored = &segment[extent.offset as usize..extent.end() as usize];
        let decoded = zstd::stream::decode_all(stored).unwrap();
        assert_eq!(decoded.len() as u64, extent.decoded_len);
        assert_eq!(extent.hash, Hash(*blake3::hash(&decoded).as_bytes()));
        at = at.max(extent.end());
    }
    assert_eq!(at, placed.end);
}

#[test]
fn damage_refuses_the_edited_revision_only() {
    for damage in [Placed::change_chunk, Placed::cut_frame] {
        let (root, placed) = placed();
        damage(&placed).unwrap();
        let reader = Reader::new(root.path());
        assert!(reader.read(&placed.edited.extents, None).is_err());
        let found = reader.scan(&placed.edited.extents);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].extent, placed.edited.extents[1]);
        assert_eq!(
            reader.read(&placed.first.extents, None).unwrap(),
            placed.first.bytes
        );
    }
}
