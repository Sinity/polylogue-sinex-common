use hashed_blobs::{DataKey, Extent, Hash, Preparation, Reader, SegmentWriter};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{symlink, FileExt, MetadataExt, PermissionsExt},
    process::Command,
};
fn open(root: &std::path::Path, end: u64) -> SegmentWriter {
    SegmentWriter::open(root, "segment.zst", end, &[], 0o600).unwrap()
}
fn prep(root: &std::path::Path) -> Preparation {
    Preparation::new(root.join("scratch"))
        .unwrap()
        .with_frame_size(32)
        .unwrap()
}
fn put(writer: &mut SegmentWriter, p: &Preparation, bytes: &[u8]) -> Extent {
    let group = writer
        .append_group(
            (vec![p
                .plain_checked(bytes, 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    let e = group.extents[0].clone();
    writer.acknowledge(&group).unwrap();
    e
}

#[test]
fn group_readback_under_restrictive_umask() {
    const CHILD: &str = "HASHED_BLOBS_GROUP_READBACK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new("sh")
            .args(["-c", "umask 077; exec \"$@\"", "sh"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "segments::group_readback_under_restrictive_umask",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o2770)).unwrap();
    let preparation = prep(root);
    let segment = "segments/current.hb";
    let mut writer = SegmentWriter::open(&shared, segment, 0, &[], 0o640).unwrap();
    let extent = put(&mut writer, &preparation, b"group-readable payload");
    drop(writer);

    let directory = fs::metadata(shared.join("segments")).unwrap();
    let file = fs::metadata(shared.join(segment)).unwrap();
    assert_eq!(
        (directory.mode() & 0o7777, file.mode() & 0o7777),
        (0o2750, 0o640)
    );
    let group = fs::metadata(&shared).unwrap().gid();
    assert_eq!((directory.gid(), file.gid()), (group, group));
    assert_eq!(
        Reader::new(&shared).read(&[extent], None).unwrap(),
        b"group-readable payload"
    );

    // Reopening an existing segment and creating another in that directory
    // must both leave the existing modes alone.
    fs::set_permissions(shared.join("segments"), fs::Permissions::from_mode(0o2700)).unwrap();
    fs::set_permissions(shared.join(segment), fs::Permissions::from_mode(0o600)).unwrap();
    drop(SegmentWriter::open(&shared, segment, file.len(), &[], 0o640).unwrap());
    drop(SegmentWriter::open(&shared, "segments/next.hb", 0, &[], 0o640).unwrap());
    assert_eq!(
        fs::metadata(shared.join("segments")).unwrap().mode() & 0o7777,
        0o2700
    );
    assert_eq!(
        fs::metadata(shared.join(segment)).unwrap().mode() & 0o7777,
        0o600
    );
    assert_eq!(
        fs::metadata(shared.join("segments/next.hb"))
            .unwrap()
            .mode()
            & 0o7777,
        0o640
    );

    drop(SegmentWriter::open(&shared, "private/current.hb", 0, &[], 0o600).unwrap());
    assert_eq!(
        fs::metadata(shared.join("private")).unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(shared.join("private/current.hb"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );

    let private = root.join("private");
    drop(SegmentWriter::open(&private, segment, 0, &[], 0o640).unwrap());
    assert_eq!(
        fs::metadata(private.join("segments")).unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(private.join(segment)).unwrap().mode() & 0o777,
        0o600
    );

    symlink(&private, shared.join("outside")).unwrap();
    assert!(SegmentWriter::open(&shared, "outside/escaped.hb", 0, &[], 0o640).is_err());
    assert!(!private.join("escaped.hb").exists());
}

#[test]
fn open_truncates_uncommitted_tail_and_committed_extents_never_move() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let first = put(&mut writer, &p, b"committed bytes");
    let original = std::fs::read(dir.path().join("segment.zst")).unwrap();
    let tail = writer
        .append_group(
            (vec![p
                .plain_checked(&b"uncommitted"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    assert!(tail.end > first.end());
    drop(writer);
    let mut writer = open(dir.path(), first.end());
    assert_eq!(
        std::fs::read(dir.path().join("segment.zst")).unwrap(),
        original
    );
    let next = put(&mut writer, &p, b"replacement");
    assert_eq!(next.offset, first.end());
    assert_eq!(
        Reader::new(dir.path()).read(&[first], None).unwrap(),
        b"committed bytes"
    );
}
#[test]
fn one_sync_per_group_and_dedup_across_uncommitted_groups() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let first = writer
        .append_group(
            (vec![
                p.plain_checked(&b"same"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                    .unwrap(),
                p.plain_checked(&b"same"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                    .unwrap(),
            ])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap();
    let second = writer
        .append_group(
            (vec![p
                .plain_checked(&b"same"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    let first = first.wait().unwrap();
    assert_eq!(first.extents[0], first.extents[1]);
    // Synced but not acknowledged: still found among the uncommitted.
    let name = Hash::of(b"same");
    assert_eq!(writer.uncommitted(&name).as_ref(), Some(&first.extents[0]));
    assert_eq!(writer.uncommitted(&Hash::of(b"other")), None);
    assert_eq!(second.extents[0], first.extents[0]);
    assert_eq!(first.metrics.syncs, 1);
    assert_eq!(first.metrics.appended_materials, 1);
    assert_eq!(first.metrics.deduplicated_materials, 1);
    assert_eq!(second.metrics.appended_bytes, 0);
    assert_eq!(second.metrics.syncs, 1);
    assert!(writer.acknowledge(&second).is_err());
    writer.acknowledge(&first).unwrap();
    writer.acknowledge(&second).unwrap();
    assert_eq!(writer.uncommitted(&name), None);
    let committed = first.extents[0].clone();
    let third = writer
        .append_group(
            (vec![p
                .plain_checked(&b"same"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |hash| {
                assert_eq!(*hash, Hash::of(b"same"));
                Ok(Some(committed.clone()))
            },
        )
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(third.metrics.appended_bytes, 0);
}
#[test]
fn read_seek_range_and_plain_stock_zstd_identity() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let body: Vec<u8> = (0..997).map(|i| (i * 31) as u8).collect();
    let extent = put(&mut writer, &p, &body);
    let tail = put(&mut writer, &p, b"tail");
    let reader = Reader::new(dir.path());
    let mut opened = reader.open(&[extent.clone(), tail], None).unwrap();
    opened.seek(SeekFrom::Start(29)).unwrap();
    let mut bytes = [0; 11];
    opened.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, &body[29..40]);
    assert_eq!(opened.stats().frames, 2);
    opened.seek(SeekFrom::End(-4)).unwrap();
    let mut last = Vec::new();
    opened.read_to_end(&mut last).unwrap();
    assert_eq!(last, b"tail");
    assert_eq!(
        reader
            .read_range(std::slice::from_ref(&extent), 31, 35, None)
            .unwrap(),
        body[31..66]
    );
    assert!(reader
        .read_range(std::slice::from_ref(&extent), 997, 1, None)
        .is_err());
    let file = std::fs::File::open(dir.path().join("segment.zst")).unwrap();
    let mut stored = vec![0; extent.len as usize];
    file.read_exact_at(&mut stored, extent.offset).unwrap();
    assert_eq!(zstd::stream::decode_all(&stored[..]).unwrap(), body);
    assert_eq!(Extent::decode(&extent.encode()).unwrap(), extent);
}
#[test]
fn read_checks_every_frame_and_errors_name_segment_extent() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let extent = put(&mut writer, &p, &[b'a'; 97]);
    let file = OpenOptions::new()
        .write(true)
        .open(dir.path().join("segment.zst"))
        .unwrap();
    file.write_all_at(&[0], extent.offset + 5).unwrap();
    let reader = Reader::new(dir.path());
    // Untouched frames remain seekable; the damaged first frame is never returned.
    assert_eq!(
        reader
            .read_range(std::slice::from_ref(&extent), 64, 10, None)
            .unwrap(),
        [b'a'; 10]
    );
    let error = reader
        .read_range(std::slice::from_ref(&extent), 0, 1, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("segment.zst"));
    assert!(error.contains(&format!("{}+{}", extent.offset, extent.len)));
    let mut open = reader.open(&[extent], None).unwrap();
    assert!(open.read(&mut [0]).is_err());
    assert!(open.seek(SeekFrom::Start(64)).is_err());
}
#[test]
fn sealed_no_plaintext_on_disk_sealed_tamper_fails_sealed_check_without_key() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let key = DataKey {
        key_ref: "fixture-key".into(),
        key: [7; 32],
    };
    let body = b"private synthetic content marker private synthetic content marker";
    let prepared = p
        .sealed_checked(std::io::Cursor::new(body), 3, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    assert_eq!(prepared.hash(), crate::sealed_name(&key, body));
    assert_eq!(
        std::fs::read_dir(dir.path().join("scratch"))
            .unwrap()
            .count(),
        0
    );
    let mut writer = open(dir.path(), 0);
    let group = writer
        .append_group((vec![prepared]).into_iter().map(Ok), |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&group).unwrap();
    let extent = &group.extents[0];
    let reader = Reader::new(dir.path());
    assert_eq!(reader.read(&group.extents, Some(&key)).unwrap(), body);
    assert!(reader.scan(&group.extents).is_empty());
    assert!(reader.open(&group.extents, None).is_err());
    let disk = std::fs::read(dir.path().join("segment.zst")).unwrap();
    assert!(!disk.windows(20).any(|w| w == &body[..20]));
    let file = OpenOptions::new()
        .write(true)
        .open(dir.path().join("segment.zst"))
        .unwrap();
    file.write_all_at(&[disk[0] ^ 1], extent.offset).unwrap();
    let before = std::fs::read(dir.path().join("segment.zst")).unwrap();
    assert!(reader.read(&group.extents, Some(&key)).is_err());
    let mismatches = reader.scan(&group.extents);
    assert_eq!(mismatches.len(), 1);
    assert_eq!(mismatches[0].extent, *extent);
    assert_eq!(
        std::fs::read(dir.path().join("segment.zst")).unwrap(),
        before
    );
}
#[test]
fn punch_removes_only_named_extents_and_recorded_punch_finishes_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let first = put(&mut writer, &p, b"keep before");
    let removed = put(&mut writer, &p, &vec![42; 20000]);
    let last = put(&mut writer, &p, b"keep after");
    let end = last.end();
    drop(writer);
    let mut writer = SegmentWriter::open(
        dir.path(),
        "segment.zst",
        end,
        std::slice::from_ref(&removed),
        0o600,
    )
    .unwrap();
    writer.punch(std::slice::from_ref(&removed)).unwrap();
    let reader = Reader::new(dir.path());
    assert_eq!(reader.read(&[first], None).unwrap(), b"keep before");
    assert_eq!(reader.read(&[last], None).unwrap(), b"keep after");
    assert!(reader.read(&[removed], None).is_err());
}
#[test]
fn frame_serialization_round_trips_independent_inputs_and_empty_extents() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = open(dir.path(), 0);
    let reader = Reader::new(dir.path());
    let key = DataKey {
        key_ref: "test".into(),
        key: [42; 32],
    };
    for size in [1, 7, 64, 257] {
        let p = Preparation::new(dir.path().join("scratch"))
            .unwrap()
            .with_frame_size(size)
            .unwrap();
        for len in [0, 1, size - 1, size, size + 1, size * 3] {
            let bytes: Vec<u8> = (0..len)
                .map(|i| ((i * 113 + len * 7) % 251) as u8)
                .collect();
            let plain = p
                .plain_checked(&bytes[..], 1, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap();
            let sealed = p
                .sealed_checked(std::io::Cursor::new(&bytes), 1, &key, || {
                    Ok::<_, hashed_blobs::Error>(())
                })
                .unwrap();
            let group = writer
                .append_group((vec![plain, sealed]).into_iter().map(Ok), |_| Ok(None))
                .unwrap()
                .wait()
                .unwrap();
            writer.acknowledge(&group).unwrap();
            assert_eq!(reader.read(&group.extents[..1], None).unwrap(), bytes);
            assert_eq!(reader.read(&group.extents[1..], Some(&key)).unwrap(), bytes);
            assert_eq!(
                reader
                    .read_range(&group.extents[..1], 0, len as u64, None)
                    .unwrap(),
                bytes
            );
        }
    }
}
#[test]
fn cancellation_and_single_writer_lock_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    assert!(SegmentWriter::open(dir.path(), "segment.zst", 0, &[], 0o600).is_err());
    let e = put(&mut writer, &p, b"content");
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = calls.clone();
    let mut reader = Reader::new(dir.path())
        .open_checked(&[e], None, move || {
            if c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2 {
                Err(hashed_blobs::Error::Refused("cancelled".into()))
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert!(reader.read(&mut [0; 4]).is_err());
    assert_eq!(reader.stats().frames, 1);
}
#[test]
fn lookup_failure_poison_requires_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    assert!(writer
        .append_group(
            (vec![p
                .plain_checked(&b"input"[..], 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Err(hashed_blobs::Error::Refused("index unavailable".into()))
        )
        .is_err());
    assert!(writer
        .append_group(
            Vec::<hashed_blobs::Prepared>::new().into_iter().map(Ok),
            |_| Ok(None)
        )
        .is_err());
    drop(writer);
    assert!(SegmentWriter::open(dir.path(), "segment.zst", 0, &[], 0o600).is_ok());
}
#[test]
fn scan_reports_and_repairs_nothing_all_mismatches() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let a = put(&mut writer, &p, b"one");
    let b = put(&mut writer, &p, b"two");
    let path = dir.path().join("segment.zst");
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all_at(&[0], a.offset).unwrap();
    file.write_all_at(&[0], b.offset).unwrap();
    let before = std::fs::read(&path).unwrap();
    assert_eq!(Reader::new(dir.path()).scan(&[a, b]).len(), 2);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
#[test]
fn caller_budgets_refuse_index_and_frame_before_content_allocation() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let extent = put(&mut writer, &p, &[9; 97]);
    let reader = Reader::new(dir.path());
    for limits in [
        hashed_blobs::ReadLimits {
            frame_bytes: 31,
            index_bytes: usize::MAX,
        },
        hashed_blobs::ReadLimits {
            frame_bytes: usize::MAX,
            index_bytes: 1,
        },
    ] {
        let result =
            reader.open_checked_with_limits(std::slice::from_ref(&extent), None, limits, || Ok(()));
        assert!(matches!(result, Err(hashed_blobs::Error::Refused(_))));
    }
    let mut descriptor = extent.clone();
    descriptor.hash = Hash::of(b"different name");
    assert!(reader.open(&[descriptor], None).is_err());
    let file = OpenOptions::new()
        .write(true)
        .open(dir.path().join("segment.zst"))
        .unwrap();
    file.write_all_at(&u32::MAX.to_le_bytes(), extent.end() - 9)
        .unwrap();
    assert!(reader
        .open_checked_with_limits(
            &[extent],
            None,
            hashed_blobs::ReadLimits {
                frame_bytes: 64,
                index_bytes: 1000
            },
            || Ok(())
        )
        .is_err());
}

#[test]
fn readers_keep_extents_open_while_writer_appends() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut writer = open(dir.path(), 0);
    let first = put(&mut writer, &p, &[13; 97]);
    let mut held = Reader::new(dir.path())
        .open(std::slice::from_ref(&first), None)
        .unwrap();
    let mut head = [0; 7];
    held.read_exact(&mut head).unwrap();
    let _later: Extent = put(&mut writer, &p, b"append concurrently held extent");
    held.seek(SeekFrom::Start(0)).unwrap();
    let mut bytes = Vec::new();
    held.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [13; 97]);
}
#[test]
fn scan_cancellation_is_an_error_and_leaves_bytes_unchanged() {
    const FRAME_SIZE: usize = 3 * 64 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let p = Preparation::new(dir.path().join("scratch"))
        .unwrap()
        .with_frame_size(FRAME_SIZE)
        .unwrap();
    let mut writer = open(dir.path(), 0);
    let mut body = vec![0; FRAME_SIZE];
    blake3::Hasher::new().finalize_xof().fill(&mut body);
    let extent = put(&mut writer, &p, &body);
    let path = dir.path().join("segment.zst");
    let before = std::fs::read(&path).unwrap();
    let reader = Reader::new(dir.path());
    let extents = std::slice::from_ref(&extent);
    let mut decoded = reader.open(extents, None).unwrap();
    let mut read_back = Vec::new();
    decoded.read_to_end(&mut read_back).unwrap();
    assert_eq!(read_back, body);
    assert!(decoded.stats().compressed_bytes > 2 * 64 * 1024);
    assert!(reader.scan(extents).is_empty());

    let mut calls = 0;
    let result = reader.scan_checked(extents, || {
        calls += 1;
        if calls == 3 {
            Err(hashed_blobs::Error::Refused("cancel scan".into()))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(result, Err(hashed_blobs::Error::Refused(message)) if message == "cancel scan")
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let position = extent.offset + 64 * 1024;
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all_at(&[before[position as usize] ^ 1], position)
        .unwrap();
    let mismatches = reader.scan(extents);
    assert_eq!(mismatches.len(), 1);
    assert_eq!(mismatches[0].extent, extent);
    assert_eq!(
        mismatches[0].error,
        format!(
            "segment {} extent {}+{}: encoded bytes differ from committed digest",
            extent.segment, extent.offset, extent.len
        )
    );
}
#[test]
fn punch_releases_allocated_blocks() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let p = Preparation::new(dir.path().join("scratch"))
        .unwrap()
        .with_frame_size(65536)
        .unwrap();
    let mut writer = open(dir.path(), 0);
    let mut bytes = vec![0; 1 << 20];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    let extent = put(&mut writer, &p, &bytes);
    let path = dir.path().join("segment.zst");
    let before = std::fs::metadata(&path).unwrap();
    writer.punch(&[extent]).unwrap();
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(before.len(), after.len());
    assert!(
        after.blocks() < before.blocks(),
        "allocated blocks before={} after={}",
        before.blocks(),
        after.blocks()
    );
}
#[test]
fn locked_sealed_reader_cancels_even_with_a_cached_frame() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let key = DataKey {
        key_ref: "fixture".into(),
        key: [9; 32],
    };
    let mut writer = open(dir.path(), 0);
    let group = writer
        .append_group(
            (vec![p
                .sealed_checked(std::io::Cursor::new([42; 97]), 3, &key, || {
                    Ok::<_, hashed_blobs::Error>(())
                })
                .unwrap()])
            .into_iter()
            .map(Ok),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&group).unwrap();
    let locked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = locked.clone();
    let mut reader = Reader::new(dir.path())
        .open_checked(&group.extents, Some(&key), move || {
            if state.load(std::sync::atomic::Ordering::SeqCst) {
                Err(hashed_blobs::Error::Refused("key locked".into()))
            } else {
                Ok(())
            }
        })
        .unwrap();
    reader.read_exact(&mut [0; 1]).unwrap();
    assert_eq!(reader.stats().frames, 1);
    locked.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(reader.read(&mut [0; 1]).is_err());
    assert!(reader.seek(SeekFrom::Start(0)).is_err());
}

/// Incompressible bytes whose encoding is long enough to be cloned.
fn large(seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..(3 << 20) / 8)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .collect()
}

fn reflinks(dir: &std::path::Path) -> bool {
    use std::{io::Write, os::fd::AsRawFd};
    let mut source = tempfile::tempfile_in(dir).unwrap();
    source.write_all(&[7; 8192]).unwrap();
    let target = tempfile::tempfile_in(dir).unwrap();
    unsafe { libc::ioctl(target.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) == 0 }
}

#[test]
fn large_encodings_are_placed_by_reference_where_the_file_system_shares_extents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Preparation::new(root.join("scratch")).unwrap();
    let mut writer = open(root, 0);
    let small = put(&mut writer, &p, b"a short blob before");
    let big = large(11);
    let cloned = put(&mut writer, &p, &big);
    let after = put(&mut writer, &p, b"a short blob after");
    let block = fs::metadata(root.join("segment.zst")).unwrap().blksize();
    if reflinks(root) {
        // The encoding's own blocks are the segment's: it starts on a block
        // boundary after a hole no extent cites.
        assert_eq!(cloned.offset % block, 0);
        assert!(cloned.offset > small.end());
        assert!(cloned.offset - small.end() < block);
    } else {
        assert_eq!(cloned.offset, small.end());
    }
    assert_eq!(after.offset, cloned.end());
    drop(writer);

    // Reopening at the committed end keeps every extent readable.
    let _writer: SegmentWriter = open(root, after.end());
    let reader = Reader::new(root);
    assert_eq!(
        reader.read(std::slice::from_ref(&small), None).unwrap(),
        b"a short blob before"
    );
    assert_eq!(
        reader.read(std::slice::from_ref(&cloned), None).unwrap(),
        big
    );
    assert_eq!(
        reader.read(std::slice::from_ref(&after), None).unwrap(),
        b"a short blob after"
    );
    let live = [small, cloned.clone(), after];
    assert!(reader.scan(&live).is_empty());

    // A changed byte inside the placed encoding is reported, and only there.
    let segment = OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("segment.zst"))
        .unwrap();
    let at = cloned.offset + cloned.len / 2;
    let mut byte = [0];
    segment.read_exact_at(&mut byte, at).unwrap();
    segment.write_all_at(&[byte[0] ^ 0xff], at).unwrap();
    let mismatches = reader.scan(&live);
    assert_eq!(mismatches.len(), 1);
    assert_eq!(mismatches[0].extent, cloned);
}

#[test]
fn a_large_encoding_changed_after_preparation_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Preparation::new(root.join("scratch")).unwrap();
    let first = {
        let mut writer = open(root, 0);
        put(&mut writer, &p, b"committed before")
    };
    let prepared = p
        .plain_checked(large(23).as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let descriptor = prepared.descriptor();
    let file = prepared.into_file();
    let mut byte = [0];
    file.read_exact_at(&mut byte, descriptor.stored_len / 2)
        .unwrap();
    file.write_all_at(&[byte[0] ^ 0xff], descriptor.stored_len / 2)
        .unwrap();
    let changed = hashed_blobs::Prepared::from_own_encoding(file, descriptor).unwrap();
    let mut writer = open(root, first.end());
    assert!(writer
        .append_group(std::iter::once(Ok(changed)), |_| Ok(None))
        .is_err());
    drop(writer);
    let _writer: SegmentWriter = open(root, first.end());
    assert_eq!(
        fs::metadata(root.join("segment.zst")).unwrap().len(),
        first.end()
    );
    assert_eq!(
        Reader::new(root).read(&[first], None).unwrap(),
        b"committed before"
    );
}

#[test]
fn relocate_checks_only_the_selected_ranges_and_preserves_locked_encodings() {
    let dir = tempfile::tempdir().unwrap();
    let p = prep(dir.path());
    let mut old = open(dir.path(), 0);
    let key = DataKey {
        key_ref: "move".into(),
        key: [33; 32],
    };
    let before = put(&mut old, &p, b"not selected");
    let sealed = p
        .sealed_checked(std::io::Cursor::new(b"private"), 1, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let group = old
        .append_group([Ok(sealed)], |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    old.acknowledge(&group).unwrap();
    let plain = put(&mut old, &p, &vec![7; 75_000]);
    let after = put(&mut old, &p, b"not selected either");
    assert!(before.offset < plain.offset && plain.offset < after.offset);
    drop(old);
    let entries = [plain, group.extents[0].clone()];
    let source = fs::File::open(dir.path().join("segment.zst")).unwrap();
    let mut target = SegmentWriter::open(dir.path(), "next.hb", 0, &[], 0o600).unwrap();
    let mut duplicate = SegmentWriter::open(dir.path(), "dup.hb", 0, &[], 0o600).unwrap();
    let twice = [entries[0].clone(), entries[0].clone()];
    assert!(duplicate.relocate(&source, &twice).is_err());
    let moved = target.relocate(&source, &entries).unwrap().wait().unwrap();
    target.acknowledge(&moved).unwrap();
    assert_eq!(moved.end, entries[0].len + entries[1].len);
    let reader = Reader::new(dir.path());
    assert_eq!(
        reader.read(&moved.extents[..1], None).unwrap(),
        vec![7; 75_000]
    );
    assert!(reader.read(&moved.extents[1..], None).is_err());
    assert_eq!(
        reader.read(&moved.extents[1..], Some(&key)).unwrap(),
        b"private"
    );
    let mut damaged = entries[0].clone();
    damaged.offset += 1;
    assert!(target.relocate(&source, &[damaged]).is_err());
    drop(target);
    let reopened = SegmentWriter::open(dir.path(), "next.hb", moved.end, &[], 0o600).unwrap();
    assert_eq!(reopened.committed_end(), moved.end);
    assert_eq!(
        fs::metadata(dir.path().join("next.hb")).unwrap().len(),
        moved.end
    );
}
