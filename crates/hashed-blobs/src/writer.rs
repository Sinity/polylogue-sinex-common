//! The single append owner and its dedicated durability thread.
use crate::{codec, Error, Extent, Hash, Prepared, Result};
use rustix::fs::{Mode, OFlags};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString, OsStr},
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupMetrics {
    pub materials: u64,
    pub appended_materials: u64,
    pub deduplicated_materials: u64,
    pub appended_bytes: u64,
    pub syncs: u64,
}

enum Input<'a> {
    Prepared(Prepared),
    Stored(&'a File, &'a Extent),
}

struct SyncRequest {
    reply: mpsc::Sender<std::io::Result<()>>,
}
struct GroupRecord {
    id: u64,
    end: u64,
    hashes: Vec<Hash>,
}
pub struct SegmentWriter {
    file: File,
    segment: String,
    end: u64,
    committed_end: u64,
    next: u64,
    pending: HashMap<Hash, Extent>,
    groups: VecDeque<GroupRecord>,
    sync: Option<mpsc::Sender<SyncRequest>>,
    worker: Option<thread::JoinHandle<()>>,
    failed: Arc<AtomicBool>,
    identity: u64,
}
pub struct PendingGroup {
    group: SyncedGroup,
    reply: mpsc::Receiver<std::io::Result<()>>,
}
#[derive(Debug)]
pub struct SyncedGroup {
    pub id: u64,
    pub extents: Vec<Extent>,
    pub end: u64,
    pub metrics: GroupMetrics,
    identity: u64,
}
impl PendingGroup {
    /// Wait for the group's single data sync, executed on the writer's worker.
    pub fn wait(self) -> Result<SyncedGroup> {
        self.reply
            .recv()
            .map_err(|error| Error::Refused(format!("segment sync worker stopped: {error}")))??;
        Ok(self.group)
    }
}
impl SegmentWriter {
    /// The product's committed end and recorded punches are authoritative.
    /// A missing segment with committed bytes is an integrity failure.
    /// Mode `0o640` under a protected `0o2770` root gives new segments group
    /// read access and new segment directories group read and traversal access.
    pub fn open(
        root: impl AsRef<Path>,
        segment: impl Into<String>,
        committed_end: u64,
        punches: &[Extent],
        mode: u32,
    ) -> Result<Self> {
        let segment = segment.into();
        codec::segment_name(&segment)?;
        let root = root.as_ref();
        let path = root.join(&segment);
        let parent = path.parent().expect("segment parent");
        let shared = if mode == 0o640 {
            let subdirectory = Path::new(&segment)
                .parent()
                .expect("relative segment parent");
            shared_directory(root, subdirectory)?
        } else {
            None
        };
        let missing = || Error::Corrupt {
            segment: segment.clone(),
            offset: 0,
            len: committed_end,
            what: "committed segment is missing".into(),
        };
        let (file, created) = if let Some((directory, group)) = &shared {
            let name = entry_name(path.file_name().expect("segment filename"))?;
            let (file, created) = open_shared_segment(directory, &name, committed_end == 0)
                .map_err(|error| {
                    if committed_end != 0 && error.kind() == io::ErrorKind::NotFound {
                        missing()
                    } else {
                        error.into()
                    }
                })?;
            if created {
                share_entry(&file, *group, mode)?;
            }
            (file, created)
        } else {
            create_directories(parent)?;
            let existed = path.exists();
            if !existed && committed_end != 0 {
                return Err(missing());
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(mode)
                .open(&path)?;
            (file, !existed)
        };
        // An advisory exclusive lock names the actual file, and is inherited
        // by the durability worker's duplicate descriptor.
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .map_err(io::Error::from)?;
        let length = file.metadata()?.len();
        if length < committed_end {
            return Err(Error::Corrupt {
                segment,
                offset: length,
                len: committed_end - length,
                what: "segment is shorter than its committed end".into(),
            });
        }
        if length != committed_end {
            file.set_len(committed_end)?;
            #[cfg(test)]
            boundary("truncate");
            file.sync_data()?;
        }
        if created {
            if let Some((directory, _)) = &shared {
                directory.sync_all()?;
            } else {
                File::open(parent)?.sync_all()?;
            }
        }
        for extent in punches {
            validate_punch(&segment, committed_end, extent)?;
            punch(&file, extent)?;
        }
        if !punches.is_empty() {
            file.sync_data()?;
        }
        let worker_file = file.try_clone()?;
        let (tx, rx) = mpsc::channel::<SyncRequest>();
        let failed = Arc::new(AtomicBool::new(false));
        let failure = Arc::clone(&failed);
        let worker = thread::Builder::new()
            .name("segment-sync".into())
            .spawn(move || {
                for request in rx {
                    let result = if failure.load(Ordering::Acquire) {
                        Err(std::io::Error::other(
                            "segment writer stopped after an earlier failure",
                        ))
                    } else {
                        worker_file.sync_data()
                    };
                    if result.is_err() {
                        failure.store(true, Ordering::Release);
                    }
                    #[cfg(test)]
                    if result.is_ok() {
                        boundary("sync");
                    }
                    // A dropped receipt has no waiting reader.
                    drop(request.reply.send(result));
                }
            })?;
        let mut identity = [0; 8];
        use chacha20poly1305::aead::rand_core::RngCore;
        chacha20poly1305::aead::OsRng.fill_bytes(&mut identity);
        Ok(Self {
            file,
            segment,
            end: committed_end,
            committed_end,
            next: 1,
            pending: HashMap::new(),
            groups: VecDeque::new(),
            sync: Some(tx),
            worker: Some(worker),
            failed,
            identity: u64::from_le_bytes(identity),
        })
    }
    /// Append in input order. Committed and uncommitted dedup both return the
    /// existing descriptor. An append or sync failure requires ordinary reopen.
    pub fn append_group(
        &mut self,
        prepared: impl IntoIterator<Item = Result<Prepared>>,
        lookup: impl FnMut(&Hash) -> Result<Option<Extent>>,
    ) -> Result<PendingGroup> {
        self.start(prepared.into_iter().map(|p| p.map(Input::Prepared)), lookup)
    }

    /// Relocate trusted catalog entries from a sealed segment. Copy exactly
    /// the named ranges and verify their encoded hashes without decrypting
    /// or re-encoding. The owner must retain the old file until the new
    /// descriptors commit and all readers and backup holds have left it.
    pub fn relocate(&mut self, source: &File, entries: &[Extent]) -> Result<PendingGroup> {
        if !self.groups.is_empty() || entries.iter().any(|e| e.segment == self.segment) {
            return Err(Error::Refused(
                "relocation needs an idle writer and a separate source segment".into(),
            ));
        }
        self.start(entries.iter().map(|e| Ok(Input::Stored(source, e))), |_| {
            Ok(None)
        })
    }

    fn start<'a>(
        &mut self,
        inputs: impl IntoIterator<Item = Result<Input<'a>>>,
        mut lookup: impl FnMut(&Hash) -> Result<Option<Extent>>,
    ) -> Result<PendingGroup> {
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::Refused(
                "segment writer failed; reopen at the committed end".into(),
            ));
        }
        let result = self.append(inputs, &mut lookup);
        if result.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        result
    }
    /// The extent of a blob appended in a group not yet acknowledged.
    pub fn uncommitted(&self, hash: &Hash) -> Option<Extent> {
        self.pending.get(hash).cloned()
    }
    fn append<'a>(
        &mut self,
        inputs: impl IntoIterator<Item = Result<Input<'a>>>,
        lookup: &mut impl FnMut(&Hash) -> Result<Option<Extent>>,
    ) -> Result<PendingGroup> {
        let mut extents = Vec::new();
        let mut hashes = Vec::new();
        let mut metrics = GroupMetrics {
            syncs: 1,
            ..GroupMetrics::default()
        };
        for input in inputs {
            let input = input?;
            let (file, mut item) = match &input {
                Input::Prepared(p) => (&p.file, p.descriptor.extent("", 0)),
                Input::Stored(file, e) => (*file, (*e).clone()),
            };
            metrics.materials = metrics
                .materials
                .checked_add(1)
                .ok_or_else(|| Error::Refused("group material count overflows".into()))?;
            let known = if let Some(extent) = self.pending.get(&item.hash) {
                Some(extent.clone())
            } else {
                lookup(&item.hash)?
            };
            if let Some(extent) = known {
                if matches!(input, Input::Stored(..)) {
                    return Err(Error::Refused("duplicate relocation hash".into()));
                }
                if extent.hash != item.hash
                    || extent.decoded_len != item.decoded_len
                    || extent.kind != item.kind
                {
                    return Err(Error::Refused(
                        "hash index returned a different blob descriptor".into(),
                    ));
                }
                metrics.deduplicated_materials += 1;
                extents.push(extent);
                continue;
            }
            // A copy hashes what it writes; a clone is hashed as it now
            // stands in the segment. Either way a producer inode changed
            // before or during the append is refused.
            let cloned = match input {
                Input::Prepared(_) => clone_into(&self.file, file, self.end, item.len)?,
                Input::Stored(_, _) => None,
            };
            let (offset, digest) = match cloned {
                Some(offset) => (offset, segment_digest(&self.file, offset, item.len)?),
                None => (
                    self.end,
                    copy_into(
                        &mut self.file,
                        file,
                        self.end,
                        item.offset,
                        item.len,
                        matches!(input, Input::Prepared(_)),
                    )?,
                ),
            };
            let end = offset
                .checked_add(item.len)
                .ok_or_else(|| Error::Refused("segment length overflows".into()))?;
            if digest != item.encoded_hash {
                return Err(Error::Refused(
                    "prepared encoding changed before append".into(),
                ));
            }
            item.segment.clone_from(&self.segment);
            item.offset = offset;
            let extent = item;
            self.end = end;
            metrics.appended_materials += 1;
            metrics.appended_bytes += extent.len;
            hashes.push(extent.hash);
            self.pending.insert(extent.hash, extent.clone());
            extents.push(extent);
        }
        // Flush user-space buffers before asking the dedicated thread to sync.
        self.file.flush()?;
        #[cfg(test)]
        boundary("append");
        let (reply, rx) = mpsc::channel();
        self.sync
            .as_ref()
            .expect("live sync thread")
            .send(SyncRequest { reply })
            .map_err(|error| Error::Refused(format!("segment sync worker stopped: {error}")))?;
        let id = self.next;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| Error::Refused("group sequence overflows".into()))?;
        self.groups.push_back(GroupRecord {
            id,
            end: self.end,
            hashes,
        });
        Ok(PendingGroup {
            group: SyncedGroup {
                id,
                extents,
                end: self.end,
                metrics,
                identity: self.identity,
            },
            reply: rx,
        })
    }
    /// Called only after the product commits this group's extents and end in
    /// the same transaction as their referring rows. Acknowledgments are FIFO.
    pub fn acknowledge(&mut self, group: &SyncedGroup) -> Result<()> {
        let first = self
            .groups
            .front()
            .ok_or_else(|| Error::Refused("no group awaits commit acknowledgment".into()))?;
        if group.identity != self.identity || first.id != group.id || first.end != group.end {
            return Err(Error::Refused(
                "commit acknowledgment is from another writer or out of order".into(),
            ));
        }
        let first = self.groups.pop_front().expect("front checked");
        self.committed_end = first.end;
        for hash in first.hashes {
            self.pending.remove(&hash);
        }
        Ok(())
    }
    pub fn committed_end(&self) -> u64 {
        self.committed_end
    }
    /// The product records these punches durably before calling this method.
    /// Linux releases whole blocks and zeroes the partial end blocks.
    pub fn punch(&mut self, extents: &[Extent]) -> Result<()> {
        for extent in extents {
            validate_punch(&self.segment, self.committed_end, extent)?;
        }
        for extent in extents {
            punch(&self.file, extent)?;
        }
        if !extents.is_empty() {
            self.file.sync_data()?;
        }
        Ok(())
    }
}
impl Drop for SegmentWriter {
    fn drop(&mut self) {
        self.sync.take();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("background worker panicked during shutdown");
        }
    }
}
/// Encodings at least this long are cloned into the segment where the
/// file system can share their extents; shorter ones are always copied.
pub(crate) const CLONE_MIN: u64 = 1 << 20;

/// Clones a whole prepared encoding into the segment at the first block
/// boundary at or after `end`, so its bytes are written once, by their
/// preparation. The skipped bytes are a hole no extent cites. Returns the
/// offset it was placed at, or `None` when this file system cannot share
/// extents between these files (another file system, no reflink, an
/// in-memory source), after restoring the segment's length for a copy.
fn clone_into(segment: &File, source: &File, end: u64, len: u64) -> Result<Option<u64>> {
    #[cfg(target_os = "linux")]
    {
        if len < CLONE_MIN || source.metadata()?.len() != len {
            return Ok(None);
        }
        let block = segment.metadata()?.blksize().max(1);
        let Some(offset) = end.checked_next_multiple_of(block) else {
            return Ok(None);
        };
        let request = libc::file_clone_range {
            src_fd: i64::from(source.as_raw_fd()),
            src_offset: 0,
            // Zero clones through the end of the source, whose last block
            // may be partial.
            src_length: 0,
            dest_offset: offset,
        };
        segment.set_len(offset)?;
        // rustix wraps only the whole-file FICLONE; this ranged form is the
        // crate's one unsafe call. `request` outlives the call, and the kernel
        // only reads it.
        #[allow(unsafe_code)]
        let cloned = unsafe { libc::ioctl(segment.as_raw_fd(), libc::FICLONERANGE, &request) } == 0;
        if cloned {
            #[cfg(test)]
            boundary("clone");
            return Ok(Some(offset));
        }
        // Whatever the attempt left past `end` is cut before the copy.
        segment.set_len(end)?;
        Ok(None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (segment, source, end, len);
        Ok(None)
    }
}

/// Hash exactly the bytes appended. A prepared inode must end at the
/// declared length, whereas a range can have neighbours on either side.
fn copy_into(
    segment: &mut File,
    source: &File,
    end: u64,
    start: u64,
    len: u64,
    whole: bool,
) -> Result<Hash> {
    segment.seek(SeekFrom::Start(end))?;
    let mut n = 0u64;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0; 65536];
    while n < len {
        let amount = (len - n).min(buffer.len() as u64) as usize;
        let offset = start
            .checked_add(n)
            .ok_or_else(|| Error::Refused("source offset overflows".into()))?;
        let got = source.read_at(&mut buffer[..amount], offset)?;
        if got == 0 {
            break;
        }
        n += got as u64;
        hasher.update(&buffer[..got]);
        segment.write_all(&buffer[..got])?;
    }
    if n != len || (whole && source.metadata()?.len() != len) {
        return Err(Error::Refused(
            "prepared encoding changed before append".into(),
        ));
    }
    Ok(Hash(*hasher.finalize().as_bytes()))
}

/// The BLAKE3 digest of `len` segment bytes at `offset`, read back.
fn segment_digest(segment: &File, offset: u64, len: u64) -> Result<Hash> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0u64;
    while done < len {
        let want = usize::try_from((len - done).min(buffer.len() as u64)).expect("bounded read");
        let got = segment.read_at(&mut buffer[..want], offset + done)?;
        if got == 0 {
            return Err(Error::Refused(
                "prepared encoding changed before append".into(),
            ));
        }
        hasher.update(&buffer[..got]);
        done += got as u64;
    }
    Ok(Hash(*hasher.finalize().as_bytes()))
}

fn validate_punch(segment: &str, end: u64, extent: &Extent) -> Result<()> {
    if extent.segment != segment
        || extent
            .offset
            .checked_add(extent.len)
            .is_none_or(|until| until > end)
    {
        return Err(Error::Refused(
            "punch lies outside the committed segment".into(),
        ));
    }
    Ok(())
}
fn punch(file: &File, extent: &Extent) -> Result<()> {
    let (offset, len) = (extent.offset, extent.len);
    if i64::try_from(offset).is_err() {
        return Err(Error::Refused(
            "punch offset exceeds filesystem address space".into(),
        ));
    }
    if i64::try_from(len).is_err() {
        return Err(Error::Refused(
            "punch length exceeds filesystem address space".into(),
        ));
    }
    if len == 0 {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::FallocateFlags;
        rustix::fs::fallocate(
            file,
            FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE,
            offset,
            len,
        )
        .map_err(io::Error::from)?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset, len);
        Err(Error::Refused(
            "hole punching is unavailable on this platform".into(),
        ))
    }
}

fn shared_directory(root: &Path, relative: &Path) -> Result<Option<(File, u32)>> {
    let mut directory = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(root)
    {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = directory.metadata()?;
    if metadata.mode() & 0o7777 != 0o2770 {
        return Ok(None);
    }
    let group = metadata.gid();
    // Anchor creation to the protected root. Its members can write entries
    // there, so do not follow symlinks into another tree while setting modes.
    for component in relative.components() {
        let name = entry_name(component.as_os_str())?;
        let created = match rustix::fs::mkdirat(&directory, name.as_c_str(), Mode::from(0o700)) {
            Ok(()) => true,
            Err(rustix::io::Errno::EXIST) => false,
            Err(error) => return Err(io::Error::from(error).into()),
        };
        let child = open_at(&directory, &name, OFlags::DIRECTORY, 0)?;
        if created {
            share_entry(&child, group, 0o2750)?;
            directory.sync_all()?;
        }
        directory = child;
    }
    Ok(Some((directory, group)))
}

fn open_shared_segment(
    directory: &File,
    name: &CStr,
    allow_create: bool,
) -> io::Result<(File, bool)> {
    if allow_create {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL;
        match open_at(directory, name, flags, 0o600) {
            Ok(file) => return Ok((file, true)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok((open_at(directory, name, OFlags::RDWR, 0)?, false))
}

fn entry_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_encoded_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn open_at(directory: &File, name: &CStr, flags: OFlags, mode: u32) -> io::Result<File> {
    let fd = rustix::fs::openat(
        directory,
        name,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from(mode),
    )?;
    Ok(File::from(fd))
}

fn share_entry(entry: &File, group: u32, mode: u32) -> Result<()> {
    let metadata = entry.metadata()?;
    if metadata.gid() != group || metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(Error::Refused(
            "new segment entry has unexpected ownership".into(),
        ));
    }
    // Apply the explicit group access only to the new inode, independently of umask.
    entry.set_permissions(std::fs::Permissions::from_mode(mode))?;
    entry.sync_all()?;
    Ok(())
}

fn create_directories(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        create_directories(parent)?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?.sync_all()?;
    Ok(())
}
#[cfg(test)]
fn boundary(point: &str) {
    if std::env::var("HASHED_BLOBS_CRASH_BOUNDARY").is_ok_and(|value| value == point) {
        devkit::process::stop_here();
    }
}
#[cfg(test)]
mod tests;
