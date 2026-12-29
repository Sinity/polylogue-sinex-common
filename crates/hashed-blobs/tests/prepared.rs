use hashed_blobs::{
    DataKey, EncodedBlob, Hash, Preparation, Prepared, ReadLimits, Reader, SegmentWriter,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt},
};

#[test]
fn a_durable_prepared_inode_is_adopted_and_appended_without_a_plaintext_copy() {
    let dir = tempfile::tempdir().unwrap();
    let input = b"{\"records\":[{\"body\":\"synthetic retained input\"}]}\n".repeat(40_000);
    let path = dir.path().join("prepared");
    let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let inode = temporary.as_file().metadata().unwrap().ino();
    let preparation = Preparation::new(dir.path()).unwrap();
    let prepared = preparation
        .plain_into_checked(temporary.reopen().unwrap(), input.as_slice(), 3, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let descriptor = prepared.descriptor();
    assert_eq!(descriptor.hash, Hash::of(&input));
    assert_eq!(descriptor.decoded_len, input.len() as u64);
    assert!(descriptor.stored_len < input.len() as u64 / 20);
    assert_eq!(prepared.into_file().metadata().unwrap().ino(), inode);
    temporary.as_file().sync_all().unwrap();
    temporary.persist(&path).unwrap();
    assert_eq!(
        EncodedBlob::decode(&descriptor.encode()).unwrap(),
        descriptor
    );
    let owned = File::open(&path).unwrap();
    let adopted =
        Prepared::from_encoded(owned, descriptor.clone(), None, ReadLimits::default()).unwrap();
    assert_eq!(adopted.into_file().metadata().unwrap().ino(), inode);
    let adopted = Prepared::from_encoded(
        File::open(&path).unwrap(),
        descriptor.clone(),
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let group = writer
        .append_group((vec![adopted]).into_iter().map(Ok), |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(group.metrics.appended_bytes, descriptor.stored_len);
    assert_eq!(
        std::fs::metadata(dir.path().join("segment")).unwrap().len(),
        descriptor.stored_len
    );
    writer.acknowledge(&group).unwrap();
    assert_eq!(
        Reader::new(dir.path()).read(&group.extents, None).unwrap(),
        input
    );
    let retry = Prepared::from_encoded(
        File::open(&path).unwrap(),
        descriptor,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let duplicate = writer
        .append_group((vec![retry]).into_iter().map(Ok), |_| {
            Ok(Some(group.extents[0].clone()))
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(duplicate.metrics.appended_bytes, 0);
    writer.acknowledge(&duplicate).unwrap();
}

#[test]
fn independent_owned_encoded_transfers_reject_tampering_and_allow_a_seekable_reader() {
    let dir = tempfile::tempdir().unwrap();
    let input = b"synthetic body repeated for framed storage\n".repeat(1000);
    let p = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(256)
        .unwrap();
    let prepared = p
        .plain_checked(input.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let descriptor = prepared.descriptor();
    let mut file = prepared.into_file();
    let mut encoded = Vec::new();
    file.read_to_end(&mut encoded).unwrap();
    let copy = || {
        let mut file = tempfile::tempfile_in(dir.path()).unwrap();
        std::io::Write::write_all(&mut file, &encoded).unwrap();
        file
    };
    let transferred =
        Prepared::from_encoded(copy(), descriptor.clone(), None, ReadLimits::default()).unwrap();
    let mut reader = transferred.reader(None, ReadLimits::default()).unwrap();
    reader.seek(SeekFrom::Start(100)).unwrap();
    let mut slice = [0; 99];
    reader.read_exact(&mut slice).unwrap();
    assert_eq!(&slice, &input[100..199]);
    for changed in 0..4 {
        let mut wrong = descriptor.clone();
        match changed {
            0 => wrong.hash = Hash::of(b"forged plain identity"),
            1 => wrong.decoded_len += 1,
            2 => wrong.index_hash = Hash::of(b"other index"),
            _ => wrong.encoded_hash = Hash::of(b"other encoding"),
        };
        assert!(Prepared::from_encoded(copy(), wrong, None, ReadLimits::default()).is_err());
    }
    let corrupted = copy();
    corrupted.write_all_at(&[encoded[0] ^ 1], 0).unwrap();
    assert!(
        Prepared::from_encoded(corrupted, descriptor.clone(), None, ReadLimits::default()).is_err()
    );
    let truncated = copy();
    truncated.set_len(descriptor.stored_len - 1).unwrap();
    assert!(Prepared::from_encoded(truncated, descriptor, None, ReadLimits::default()).is_err());
}

#[test]
fn owner_sealing_reads_encoded_bytes_without_writing_decoded_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let input = b"synthetic owner sealed input\n".repeat(20_000);
    let p = Preparation::new(dir.path()).unwrap();
    let staged = p
        .plain_checked(input.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let key = DataKey {
        key_ref: "synthetic-owner-key".into(),
        key: [7; 32],
    };
    let reader = staged.reader(None, ReadLimits::default()).unwrap();
    let target = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let inode = target.as_file().metadata().unwrap().ino();
    let sealed = p
        .sealed_into_checked(target.reopen().unwrap(), reader, 3, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let descriptor = sealed.descriptor();
    assert_eq!(sealed.into_file().metadata().unwrap().ino(), inode);
    assert_eq!(descriptor.hash, crate::sealed_name(&key, &input));
    assert!(Prepared::from_encoded(
        target.reopen().unwrap(),
        descriptor.clone(),
        None,
        ReadLimits::default()
    )
    .is_err());
    let adopted = Prepared::from_encoded(
        target.reopen().unwrap(),
        descriptor,
        Some(&key),
        ReadLimits::default(),
    )
    .unwrap();
    let mut decoded = Vec::new();
    adopted
        .reader(Some(&key), ReadLimits::default())
        .unwrap()
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, input);
    let disk = std::fs::read(target.path()).unwrap();
    assert!(!disk.windows(4096).any(|bytes| bytes == &input[..4096]));
}

#[test]
fn mutation_after_adoption_leaves_only_an_uncommitted_tail_and_retry_uses_the_same_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let p = Preparation::new(dir.path()).unwrap();
    let staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let prepared = p
        .plain_into_checked(
            staged.reopen().unwrap(),
            &b"durable synthetic body"[..],
            3,
            || Ok::<_, hashed_blobs::Error>(()),
        )
        .unwrap();
    let descriptor = prepared.descriptor();
    let mut original = Vec::new();
    prepared.into_file().read_to_end(&mut original).unwrap();
    let adopted = Prepared::from_encoded(
        staged.reopen().unwrap(),
        descriptor.clone(),
        None,
        ReadLimits::default(),
    )
    .unwrap();
    staged
        .as_file()
        .write_all_at(&[original[0] ^ 1], 0)
        .unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    assert!(writer
        .append_group((vec![adopted]).into_iter().map(Ok), |_| Ok(None))
        .is_err());
    let failed_end = std::fs::metadata(dir.path().join("segment")).unwrap().len();
    let next = p
        .plain_checked(&b"a later valid group"[..], 3, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let error = writer
        .append_group((vec![next]).into_iter().map(Ok), |_| Ok(None))
        .err()
        .expect("a failed writer cannot publish a later group");
    assert!(error.to_string().contains("writer failed"));
    assert_eq!(
        std::fs::metadata(dir.path().join("segment")).unwrap().len(),
        failed_end
    );
    drop(writer);
    staged.as_file().write_all_at(&original, 0).unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    assert_eq!(
        std::fs::metadata(dir.path().join("segment")).unwrap().len(),
        0
    );
    let adopted = Prepared::from_encoded(
        staged.reopen().unwrap(),
        descriptor.clone(),
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let uncommitted = writer
        .append_group((vec![adopted]).into_iter().map(Ok), |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    drop(writer);
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    assert_eq!(
        std::fs::metadata(dir.path().join("segment")).unwrap().len(),
        0
    );
    assert!(writer.acknowledge(&uncommitted).is_err());
    let adopted = Prepared::from_encoded(
        staged.reopen().unwrap(),
        descriptor,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let committed = writer
        .append_group((vec![adopted]).into_iter().map(Ok), |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&committed).unwrap();
    assert_eq!(
        Reader::new(dir.path())
            .read(&committed.extents, None)
            .unwrap(),
        b"durable synthetic body"
    );
}

#[test]
fn serializers_write_directly_to_bounded_encoded_storage() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let p = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(1024)
        .unwrap();
    let mut writer = p.plain_writer(target.reopen().unwrap(), 3).unwrap();
    let mut oracle = Vec::new();
    for value in 0..10_000 {
        writeln!(
            writer,
            "{{\"value\":{value},\"body\":\"synthetic repeated field\"}}"
        )
        .unwrap();
        writeln!(
            oracle,
            "{{\"value\":{value},\"body\":\"synthetic repeated field\"}}"
        )
        .unwrap();
    }
    let prepared = writer.finish().unwrap();
    assert_eq!(prepared.hash(), Hash::of(&oracle));
    assert_eq!(prepared.decoded_len(), oracle.len() as u64);
    assert!(prepared.stored_len() < prepared.decoded_len());
    let mut actual = Vec::new();
    prepared
        .reader(None, ReadLimits::default())
        .unwrap()
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, oracle);
    let encoded = std::fs::read(target.path()).unwrap();
    assert!(!encoded.windows(4096).any(|bytes| bytes == &oracle[..4096]));
}

#[test]
fn a_single_encoded_journal_reopens_without_a_second_metadata_commit() {
    let dir = tempfile::tempdir().unwrap();
    let p = Preparation::new(dir.path()).unwrap();
    let data = b"{\"cursor\":42,\"facts\":[\"synthetic\"]}";
    let prepared = p
        .plain_checked(data.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let descriptor = prepared.descriptor();
    let inspected = Prepared::inspect(prepared.into_file(), None, ReadLimits::default()).unwrap();
    assert_eq!(inspected.descriptor(), descriptor);
    let mut actual = Vec::new();
    inspected
        .reader(None, ReadLimits::default())
        .unwrap()
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, data);
    let key = DataKey {
        key_ref: "synthetic-journal-key".into(),
        key: [4; 32],
    };
    let sealed = p
        .sealed_checked(std::io::Cursor::new(data), 3, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let descriptor = sealed.descriptor();
    let inspected =
        Prepared::inspect(sealed.into_file(), Some(&key), ReadLimits::default()).unwrap();
    assert_eq!(inspected.descriptor(), descriptor);
    let broken = p
        .plain_checked(data.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap()
        .into_file();
    broken.write_all_at(&[0; 8], 0).unwrap();
    assert!(Prepared::inspect(broken, None, ReadLimits::default()).is_err());
}

#[test]
fn a_mid_group_preparation_failure_cannot_make_partial_writes_committable() {
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path()).unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let previous = writer
        .append_group(
            std::iter::once(
                preparation.plain_checked(&b"previous synced group"[..], 3, || {
                    Ok::<_, hashed_blobs::Error>(())
                }),
            ),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    let visited = std::cell::Cell::new(0usize);
    let items = (0..3).map(|index| {
        visited.set(visited.get() + 1);
        if index == 1 {
            Err(hashed_blobs::Error::Refused(
                "synthetic member unavailable".into(),
            ))
        } else {
            preparation.plain_checked(&b"uncommitted encoded member"[..], 3, || {
                Ok::<_, hashed_blobs::Error>(())
            })
        }
    });
    let error = writer
        .append_group(items, |_| Ok(None))
        .err()
        .expect("fallible preparation fails the whole group");
    assert!(error.to_string().contains("synthetic member unavailable"));
    assert_eq!(visited.get(), 2);
    // An earlier successful group may commit; the failed suffix never can.
    writer.acknowledge(&previous).unwrap();
    let end = writer.committed_end();
    assert_eq!(end, previous.end);
    assert!(writer
        .append_group(
            std::iter::once(preparation.plain_checked(
                &b"cannot follow the failed gap"[..],
                3,
                || Ok::<_, hashed_blobs::Error>(())
            )),
            |_| Ok(None)
        )
        .is_err());
    drop(writer);
    let mut writer = SegmentWriter::open(dir.path(), "segment", end, &[], 0o600).unwrap();
    assert_eq!(
        std::fs::metadata(dir.path().join("segment")).unwrap().len(),
        end
    );
    assert_eq!(
        Reader::new(dir.path())
            .read(&previous.extents, None)
            .unwrap(),
        b"previous synced group"
    );
    let group = writer
        .append_group(
            [b"same".as_slice(), b"same".as_slice(), b"other".as_slice()]
                .into_iter()
                .map(|bytes| {
                    preparation.plain_checked(bytes, 3, || Ok::<_, hashed_blobs::Error>(()))
                }),
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(group.metrics.materials, 3);
    assert_eq!(group.metrics.appended_materials, 2);
    assert_eq!(group.metrics.deduplicated_materials, 1);
    assert_eq!(group.metrics.syncs, 1);
    assert_eq!(group.extents[0], group.extents[1]);
    writer.acknowledge(&group).unwrap();
    assert!(Reader::new(dir.path()).scan(&group.extents).is_empty());
}

#[test]
fn lazy_preparations_keep_the_open_file_count_bounded_for_one_synced_group() {
    fn fds() -> usize {
        std::fs::read_dir("/proc/self/fd").unwrap().count()
    }
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(32)
        .unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let baseline = fds();
    let maximum = std::cell::Cell::new(baseline);
    let items = (0u64..1000).map(|number| {
        let prepared = preparation.plain_checked(number.to_le_bytes().as_slice(), 3, || {
            Ok::<_, hashed_blobs::Error>(())
        });
        maximum.set(maximum.get().max(fds()));
        prepared
    });
    let group = writer
        .append_group(items, |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        maximum.get() <= baseline + 2,
        "prepared members do not retain one descriptor each"
    );
    assert_eq!(group.metrics.materials, 1000);
    assert_eq!(group.metrics.syncs, 1);
    writer.acknowledge(&group).unwrap();
}

#[test]
fn an_own_encoding_is_appended_after_reopening_and_a_changed_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let input = b"synthetic own preparation\n".repeat(5_000);
    let path = dir.path().join("prepared");
    let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let descriptor = Preparation::new(dir.path())
        .unwrap()
        .plain_into_checked(temporary.reopen().unwrap(), input.as_slice(), 3, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap()
        .descriptor();
    temporary.persist(&path).unwrap();
    // Reopened by name, its descriptor kept: appended as prepared.
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let own = Prepared::from_own_encoding(File::open(&path).unwrap(), descriptor.clone()).unwrap();
    let group = writer
        .append_group(std::iter::once(Ok(own)), |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&group).unwrap();
    assert_eq!(
        Reader::new(dir.path()).read(&group.extents, None).unwrap(),
        input
    );
    // A changed length is refused when adopted.
    let longer = dir.path().join("longer");
    std::fs::copy(&path, &longer).unwrap();
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(&longer)
        .unwrap();
    std::io::Write::write_all(&mut &file, b"x").unwrap();
    assert!(Prepared::from_own_encoding(File::open(&longer).unwrap(), descriptor.clone()).is_err());
    // An equal-length change passes adoption and is refused by the append's
    // encoded digest, with no group returned.
    let flipped = dir.path().join("flipped");
    std::fs::copy(&path, &flipped).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&flipped)
        .unwrap();
    let first = std::fs::read(&path).unwrap()[0];
    file.write_all_at(&[first ^ 1], 0).unwrap();
    let changed = Prepared::from_own_encoding(File::open(&flipped).unwrap(), descriptor).unwrap();
    let mut writer = SegmentWriter::open(dir.path(), "other", 0, &[], 0o600).unwrap();
    assert!(writer
        .append_group(std::iter::once(Ok(changed)), |_| Ok(None))
        .is_err());
}

#[test]
fn selected_prepared_and_stored_parts_keep_exact_bytes_across_admission() {
    use hashed_blobs::ReadPart;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(32)
        .unwrap();
    let first = b"stored first part
"
    .repeat(100);
    let second = b"prepared second part
"
    .repeat(100);
    let mut writer = SegmentWriter::open(dir.path(), "segment", 0, &[], 0o600).unwrap();
    let stored = writer
        .append_group(
            [Ok(preparation
                .plain_checked(first.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
                .unwrap())],
            |_| Ok(None),
        )
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&stored).unwrap();
    let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let pending = preparation
        .plain_into_checked(temporary.reopen().unwrap(), second.as_slice(), 3, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let retained = pending.try_clone().unwrap();
    assert_eq!(
        pending
            .try_clone()
            .unwrap()
            .into_file()
            .metadata()
            .unwrap()
            .ino(),
        retained
            .try_clone()
            .unwrap()
            .into_file()
            .metadata()
            .unwrap()
            .ino(),
        "a retained preparation shares its encoded inode",
    );
    let cancelled = Arc::new(AtomicBool::new(false));
    let check = cancelled.clone();
    let mut reader = Reader::new(dir.path())
        .open_parts_checked_with_limits(
            [
                ReadPart::Stored(&stored.extents[0]),
                ReadPart::Prepared(&retained),
            ],
            None,
            ReadLimits::default(),
            move || {
                if check.load(Ordering::Relaxed) {
                    Err(hashed_blobs::Error::Refused("cancelled".into()))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
    assert_eq!(
        Reader::new(dir.path())
            .read_parts(
                [
                    ReadPart::Stored(&stored.extents[0]),
                    ReadPart::Prepared(&retained)
                ],
                None,
            )
            .unwrap(),
        [first.as_slice(), second.as_slice()].concat(),
    );
    assert!(Reader::new(dir.path())
        .scan_parts_checked(
            [
                ReadPart::Stored(&stored.extents[0]),
                ReadPart::Prepared(&retained)
            ],
            || Ok(()),
        )
        .unwrap()
        .is_empty());
    let mut sibling = retained.reader(None, ReadLimits::default()).unwrap();
    sibling.seek(SeekFrom::End(-7)).unwrap();
    let mut suffix = [0; 7];
    sibling.read_exact(&mut suffix).unwrap();
    assert_eq!(suffix, second[second.len() - 7..]);
    temporary.close().unwrap(); // every open handle survives unlinking the source path
    let committed = writer
        .append_group([Ok(pending)], |_| Ok(None))
        .unwrap()
        .wait()
        .unwrap();
    writer.acknowledge(&committed).unwrap();
    drop(retained);
    let expected = [first.as_slice(), second.as_slice()].concat();
    let mut actual = Vec::new();
    reader.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, expected);
    sibling.rewind().unwrap();
    let mut prefix = [0; 9];
    sibling.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, second[..9]);
    reader
        .seek(SeekFrom::Start(first.len() as u64 - 5))
        .unwrap();
    let mut crossing = [0; 21];
    reader.read_exact(&mut crossing).unwrap();
    assert_eq!(crossing, expected[first.len() - 5..first.len() + 16]);
    cancelled.store(true, Ordering::Relaxed);
    assert!(reader.seek(SeekFrom::Start(0)).is_err());
    assert!(reader.read(&mut crossing).is_err());
}

#[test]
fn prepared_parts_preserve_sealing_and_operation_memory_limits() {
    use hashed_blobs::ReadPart;
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(32)
        .unwrap();
    let key = DataKey {
        key_ref: "synthetic-key".into(),
        key: [7; 32],
    };
    let bytes = b"sealed input retains its identity
"
    .repeat(20);
    let prepared = preparation
        .sealed_checked(std::io::Cursor::new(&bytes), 3, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let reader = Reader::new(dir.path());
    assert!(reader
        .open_parts_checked_with_limits(
            [ReadPart::Prepared(&prepared)],
            None,
            ReadLimits::default(),
            || Ok(()),
        )
        .is_err());
    let mut opened = reader
        .open_parts_checked_with_limits(
            [ReadPart::Prepared(&prepared)],
            Some(&key),
            ReadLimits::default(),
            || Ok(()),
        )
        .unwrap();
    let mut actual = Vec::new();
    opened.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
    assert!(reader
        .open_parts_checked_with_limits(
            [ReadPart::Prepared(&prepared)],
            Some(&key),
            ReadLimits {
                frame_bytes: 8,
                index_bytes: usize::MAX
            },
            || Ok(()),
        )
        .is_err());
    assert!(reader
        .scan_parts_checked([ReadPart::Prepared(&prepared)], || Ok(()))
        .unwrap()
        .is_empty());
    let file = prepared.try_clone().unwrap().into_file();
    let mut byte = [0];
    file.read_exact_at(&mut byte, 0).unwrap();
    byte[0] ^= 0x80;
    file.write_all_at(&byte, 0).unwrap();
    let mismatches = reader
        .scan_parts_checked([ReadPart::Prepared(&prepared)], || Ok(()))
        .unwrap();
    assert_eq!(
        mismatches.len(),
        1,
        "a changed encoded byte must be diagnosed"
    );
}

#[test]
fn cancellation_during_finalization_preserves_the_callers_error_and_exact_retry() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let preparation = Preparation::new(dir.path())
        .unwrap()
        .with_frame_size(256)
        .unwrap();
    let body = b"synthetic cancellation and retry".repeat(500);
    let expected = preparation
        .plain_checked(body.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let mut expected_bytes = Vec::new();
    expected
        .into_file()
        .read_to_end(&mut expected_bytes)
        .unwrap();
    let mut writer = preparation
        .plain_writer(tempfile::tempfile().unwrap(), 3)
        .unwrap();
    writer.write_all(&body).unwrap();
    let mut calls = 0;
    let result = writer.finish_checked(|| {
        calls += 1;
        if calls == 4 {
            Err(hashed_blobs::Error::Refused(
                "cancelled at seek table".into(),
            ))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(result, Err(hashed_blobs::Error::Refused(message)) if message == "cancelled at seek table")
    );
    let retry = preparation
        .plain_checked(body.as_slice(), 3, || Ok::<_, hashed_blobs::Error>(()))
        .unwrap();
    let mut retry_bytes = Vec::new();
    retry.into_file().read_to_end(&mut retry_bytes).unwrap();
    assert_eq!(retry_bytes, expected_bytes);

    let key = DataKey {
        key_ref: "synthetic".into(),
        key: [9; 32],
    };
    let mut total_calls = 0;
    preparation
        .sealed_checked(std::io::Cursor::new(&body), 3, &key, || {
            total_calls += 1;
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let mut calls = 0;
    let result = preparation.sealed_checked(std::io::Cursor::new(&body), 3, &key, || {
        calls += 1;
        if calls == total_calls {
            Err(hashed_blobs::Error::Refused(
                "cancelled after footer".into(),
            ))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(result, Err(hashed_blobs::Error::Refused(message)) if message == "cancelled after footer")
    );
    let retry = preparation
        .sealed_checked(std::io::Cursor::new(&body), 3, &key, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    assert_eq!(retry.hash(), crate::sealed_name(&key, &body));
    let mut decoded = Vec::new();
    retry
        .reader(Some(&key), ReadLimits::default())
        .unwrap()
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, body);
}

#[test]
fn concurrent_appends_leave_the_shared_preparation_cursor_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let prepared = Preparation::new(dir.path())
        .unwrap()
        .plain_checked(&b"small enough to copy"[..], 3, || {
            Ok::<_, hashed_blobs::Error>(())
        })
        .unwrap();
    let mut cursor = prepared.try_clone().unwrap().into_file();
    cursor.seek(SeekFrom::Start(1)).unwrap();
    std::thread::scope(|scope| {
        for segment in ["left", "right"] {
            let item = prepared.try_clone().unwrap();
            let root = dir.path();
            scope.spawn(move || {
                let mut writer = SegmentWriter::open(root, segment, 0, &[], 0o600).unwrap();
                let synced = writer
                    .append_group([Ok(item)], |_| Ok(None))
                    .unwrap()
                    .wait()
                    .unwrap();
                writer.acknowledge(&synced).unwrap();
            });
        }
    });
    assert_eq!(cursor.stream_position().unwrap(), 1);
}
