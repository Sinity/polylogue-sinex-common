use hashed_blobs::{
    Error, Extent, Preparation, ReadLimits, ReadPart, Reader, SegmentWriter, DEFAULT_FRAME,
};
use std::io::{Read, Seek, SeekFrom};

fn open_descriptors() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}
fn none() -> Result<(), Error> {
    Ok(())
}
/// Store each body as its own blob and return the extents in input order.
fn store(root: &std::path::Path, bodies: &[Vec<u8>]) -> Vec<Extent> {
    let preparation = Preparation::new(root.join("scratch"))
        .unwrap()
        .with_frame_size(64)
        .unwrap();
    let mut writer = SegmentWriter::open(root, "segment", 0, &[], 0o600).unwrap();
    let group = writer
        .append_group(
            bodies
                .iter()
                .map(|body| preparation.plain_checked(body.as_slice(), 3, none)),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&group).unwrap();
    group.extents
}

#[test]
fn a_stream_over_many_extents_holds_one_segment_descriptor_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let bodies: Vec<Vec<u8>> = (0..400u32)
        .map(|n| {
            format!("chunk {n} of a long synthetic stream\n")
                .repeat(5)
                .into_bytes()
        })
        .collect();
    let extents = store(dir.path(), &bodies);
    let expected = bodies.concat();
    let baseline = open_descriptors();
    let mut reader = Reader::new(dir.path()).open(&extents, None).unwrap();
    assert!(open_descriptors() <= baseline + 1);
    let mut out = Vec::new();
    let mut buffer = [0; 97];
    let mut most = 0;
    loop {
        let n = reader.read(&mut buffer).unwrap();
        most = most.max(open_descriptors());
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buffer[..n]);
    }
    assert_eq!(out, expected);
    assert!(most <= baseline + 1, "{most} descriptors over {baseline}");
    // Seeking back across extents reopens the earlier segment range.
    reader.seek(SeekFrom::Start(3)).unwrap();
    let mut again = vec![0; 40];
    reader.read_exact(&mut again).unwrap();
    assert_eq!(again, expected[3..43]);
    assert_eq!(
        Reader::new(dir.path()).read(&extents, None).unwrap(),
        expected
    );
}

#[test]
fn a_range_read_of_ten_thousand_extents_reads_only_the_extents_it_touches() {
    let dir = tempfile::tempdir().unwrap();
    let bodies: Vec<Vec<u8>> = (0..10_000u32)
        .map(|n| {
            format!("extent {n:05} of a synthetic chunked stream\n")
                .repeat(12)
                .into_bytes()
        })
        .collect();
    let extents = store(dir.path(), &bodies);
    let expected = bodies.concat();
    let reader = Reader::new(dir.path());

    let baseline = open_descriptors();
    let mut stream = reader
        .open_range_parts_checked_with_limits(
            extents.iter().map(ReadPart::Stored),
            None,
            Default::default(),
            none,
        )
        .unwrap();
    assert_eq!(
        stream.stats().metadata_bytes,
        0,
        "open read extent metadata"
    );
    let middle = expected.len() as u64 / 2;
    stream.seek(SeekFrom::Start(middle)).unwrap();
    let mut window = vec![0; 4096];
    stream.read_exact(&mut window).unwrap();
    assert_eq!(window, expected[middle as usize..middle as usize + 4096]);
    assert!(open_descriptors() <= baseline + 1);
    let touched = stream.stats().metadata_bytes;

    let mut whole = reader.open(&extents, None).unwrap();
    std::io::copy(&mut whole, &mut std::io::sink()).unwrap();
    let all = whole.stats().metadata_bytes;
    // 4 KiB spans at most 4096 / 600 + 2 of these ~600-byte extents.
    assert!(
        touched > 0 && touched * 500 < all,
        "{touched} of {all} metadata bytes"
    );
    assert_eq!(
        reader.read_range(&extents, middle, 4096, None).unwrap(),
        window
    );
}

#[test]
fn a_segment_replaced_after_opening_is_refused_rather_than_read() {
    let dir = tempfile::tempdir().unwrap();
    let bodies = vec![b"first extent".to_vec(), b"second extent".to_vec()];
    let extents = store(dir.path(), &bodies);
    let mut reader = Reader::new(dir.path()).open(&extents, None).unwrap();
    let copy = dir.path().join("copy");
    std::fs::copy(dir.path().join("segment"), &copy).unwrap();
    std::fs::rename(&copy, dir.path().join("segment")).unwrap();
    let mut out = Vec::new();
    assert!(reader.read_to_end(&mut out).is_err());
}

#[test]
fn default_limits_read_default_frames_and_refuse_larger_ones() {
    let dir = tempfile::tempdir().unwrap();
    let body = vec![7u8; DEFAULT_FRAME * 2 + 5];
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let ordinary = Preparation::new(dir.path().join("scratch")).unwrap();
    let wide = ordinary.clone().with_frame_size(DEFAULT_FRAME * 2).unwrap();
    let group = writer
        .append_group(
            [
                ordinary.plain_checked(body.as_slice(), 3, none),
                wide.plain_checked(&body[1..], 3, none),
            ],
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&group).unwrap();
    let reader = Reader::new(dir.path());
    let defaults = ReadLimits::default();
    assert!(defaults.frame_bytes < usize::MAX && defaults.index_bytes < usize::MAX);
    assert_eq!(reader.read(&group.extents[..1], None).unwrap(), body);
    assert!(matches!(
        reader.open(&group.extents[1..], None),
        Err(Error::Refused(_))
    ));
    let explicit = ReadLimits {
        frame_bytes: DEFAULT_FRAME * 2,
        ..defaults
    };
    let mut out = Vec::new();
    reader
        .open_checked_with_limits(&group.extents[1..], None, explicit, none)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, body[1..]);
}

#[derive(Debug)]
enum Stop {
    Cancelled,
    Blob,
}
impl From<Error> for Stop {
    fn from(_: Error) -> Self {
        Self::Blob
    }
}

#[test]
fn checked_preparation_returns_the_callers_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(16)
        .unwrap();
    let key = hashed_blobs::DataKey {
        key_ref: "fixture".into(),
        key: [3; 32],
    };
    let body = vec![1u8; 4096];
    let after = |mut remaining: usize| {
        move || {
            if remaining == 0 {
                return Err(Stop::Cancelled);
            }
            remaining -= 1;
            Ok(())
        }
    };
    let plain = preparation.plain_checked(body.as_slice(), 3, after(3));
    assert!(matches!(plain, Err(Stop::Cancelled)));
    let sealed = preparation.sealed_checked(std::io::Cursor::new(&body), 3, &key, after(3));
    assert!(matches!(sealed, Err(Stop::Cancelled)));
    let file = tempfile::tempfile_in(dir.path()).unwrap();
    let into = preparation.plain_into_checked(file, body.as_slice(), 3, after(3));
    assert!(matches!(into, Err(Stop::Cancelled)));
    let file = tempfile::tempfile_in(dir.path()).unwrap();
    let sealed_into =
        preparation.sealed_into_checked(file, std::io::Cursor::new(&body), 3, &key, after(3));
    assert!(matches!(sealed_into, Err(Stop::Cancelled)));
    let chunked = preparation.chunked_checked(
        body.as_slice(),
        3,
        hashed_blobs::ChunkSizes::default(),
        None,
        |_| Ok(None),
        after(0),
    );
    assert!(matches!(chunked, Err(Stop::Cancelled)));
    let done = preparation
        .plain_checked(body.as_slice(), 3, after(usize::MAX))
        .unwrap();
    assert_eq!(done.decoded_len(), body.len() as u64);
}
