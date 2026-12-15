//! Real SIGKILL probes. The durable descriptor file stands in for a product
//! transaction: each test reopens exclusively from the committed descriptor.
use crate::{Extent, Preparation, Reader, SegmentWriter};
use devkit::process::{is_held_worker, stop_here, Held};
use std::{
    fs::File,
    io::{Read, Write},
};
fn commit(root: &std::path::Path, extent: &Extent) {
    let path = root.join("committed.new");
    let mut file = File::create(&path).unwrap();
    file.write_all(&extent.encode()).unwrap();
    file.sync_all().unwrap();
    std::fs::rename(path, root.join("committed")).unwrap();
    File::open(root).unwrap().sync_all().unwrap();
}
#[test]
fn crash_worker() {
    if !is_held_worker() {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("HASHED_BLOBS_CRASH_ROOT").unwrap());
    let boundary = std::env::var("HASHED_BLOBS_CRASH_BOUNDARY").unwrap();
    let committed = Extent::decode(&std::fs::read(root.join("committed")).unwrap()).unwrap();
    let mut writer =
        SegmentWriter::open(&root, "segment.zst", committed.end(), &[], 0o600).unwrap();
    let p = Preparation::new(root.join("scratch")).unwrap();
    let group = writer
        .append_group(
            (vec![p
                .plain_checked(large().as_slice(), 3, || Ok::<_, crate::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap();

    let group = group.wait().unwrap();

    commit(&root, &group.extents[0]);
    if boundary == "commit" {
        stop_here();
    }
    writer.acknowledge(&group).unwrap();
    let tail = writer
        .append_group(
            (vec![p
                .plain_checked(&b"third uncommitted payload"[..], 3, || {
                    Ok::<_, crate::Error>(())
                })
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    assert!(tail.end > group.end);
    drop(writer);
    let _writer = SegmentWriter::open(&root, "segment.zst", group.end, &[], 0o600).unwrap();

    panic!("crash boundary was not reached: {boundary}");
}
/// Incompressible bytes whose encoding is long enough to be cloned.
pub(super) fn large() -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..(3 << 20) / 8)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .collect()
}
/// Whether the file system under `dir` shares extents between files.
pub(super) fn reflinks(dir: &std::path::Path) -> bool {
    use std::os::fd::AsRawFd;
    let mut source = tempfile::tempfile_in(dir).unwrap();
    source.write_all(&[7; 8192]).unwrap();
    let target = tempfile::tempfile_in(dir).unwrap();
    unsafe { libc::ioctl(target.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) == 0 }
}
#[test]
fn crash_leaves_only_a_tail_at_append_clone_sync_commit_and_truncate() {
    for boundary in ["append", "clone", "sync", "commit", "truncate"] {
        let dir = tempfile::tempdir().unwrap();
        if boundary == "clone" && !reflinks(dir.path()) {
            continue;
        }
        let p = Preparation::new(dir.path().join("scratch")).unwrap();
        let mut writer = SegmentWriter::open(dir.path(), "segment.zst", 0, &[], 0o600).unwrap();
        let first = writer
            .append_group(
                (vec![p
                    .plain_checked(&b"first committed payload"[..], 3, || {
                        Ok::<_, crate::Error>(())
                    })
                    .unwrap()])
                .into_iter()
                .map(Ok),
                |_| Ok(None),
            )
            .unwrap()
            .wait()
            .unwrap();
        commit(dir.path(), &first.extents[0]);
        writer.acknowledge(&first).unwrap();
        drop(writer);
        let worker = Held::start("writer::tests::crash_worker", |worker| {
            worker
                .env("HASHED_BLOBS_CRASH_ROOT", dir.path())
                .env("HASHED_BLOBS_CRASH_BOUNDARY", boundary);
        });
        assert!(!worker.kill().success());
        let committed =
            Extent::decode(&std::fs::read(dir.path().join("committed")).unwrap()).unwrap();
        let _writer =
            SegmentWriter::open(dir.path(), "segment.zst", committed.end(), &[], 0o600).unwrap();
        assert_eq!(
            std::fs::metadata(dir.path().join("segment.zst"))
                .unwrap()
                .len(),
            committed.end(),
            "ordinary open did not remove uncommitted tail"
        );
        let reader = Reader::new(dir.path());
        assert_eq!(
            reader.read(&first.extents, None).unwrap(),
            b"first committed payload"
        );
        let expected = if matches!(boundary, "commit" | "truncate") {
            large()
        } else {
            b"first committed payload".to_vec()
        };
        assert_eq!(reader.read(&[committed], None).unwrap(), expected);
    }
}
#[test]
fn missing_and_truncated_committed_segments_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    assert!(SegmentWriter::open(dir.path(), "absent", 10, &[], 0o600).is_err());
    let mut file = File::create(dir.path().join("short")).unwrap();
    file.write_all(b"short").unwrap();
    drop(file);
    assert!(SegmentWriter::open(dir.path(), "short", 10, &[], 0o600).is_err());
    let mut bytes = Vec::new();
    File::open(dir.path().join("short"))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"short");
}
