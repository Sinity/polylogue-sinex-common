//! Lock-free readers addressed by immutable extent descriptors.
use crate::{
    codec::{self, Index},
    DataKey, EncodedBlob, Error, Extent, Hash, Kind, Result,
};
use chacha20poly1305::{
    aead::{Aead, Payload},
    ChaCha20Poly1305, KeyInit, Nonce,
};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

/// Per-operation budgets. Values exceeding these remain valid input; the
/// caller chooses whether this operation has enough memory to read them.
#[derive(Clone, Copy, Debug)]
pub struct ReadLimits {
    pub frame_bytes: usize,
    pub index_bytes: usize,
}
/// Budgets for encodings written with the default frame size: one decoded
/// frame of [`DEFAULT_FRAME`](crate::DEFAULT_FRAME) bytes, and a frame index
/// of up to 16 MiB, which describes about 350,000 frames (over 1 TiB of
/// decoded bytes per extent at the default frame size). An encoding prepared
/// with larger frames needs explicit limits.
impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            frame_bytes: crate::DEFAULT_FRAME,
            index_bytes: 16 << 20,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerificationStats {
    pub compressed_bytes: u64,
    pub decoded_bytes: u64,
    pub metadata_bytes: u64,
    pub frames: u64,
}
#[derive(Debug)]
pub struct Mismatch {
    pub extent: Extent,
    pub error: String,
}
/// One selected part of a stream: stored in a segment, or prepared for admission.
/// Both are decoded and checked by the same reader.
#[derive(Clone, Copy)]
pub enum ReadPart<'a> {
    Stored(&'a Extent),
    Prepared(&'a crate::Prepared),
}

#[derive(Clone)]
pub struct Reader {
    root: PathBuf,
}
/// One extent of a [`BlobReader`]'s stream. A stored extent stays pending,
/// with only its segment's identity recorded, until a read reaches it; its
/// index is then read and checked, and its segment descriptor is closed
/// again when another extent is read. Opening a stream therefore reads no
/// extent metadata, and a stream holds at most one segment descriptor however
/// many extents it spans. A prepared part is opened at once and keeps its own
/// duplicated descriptor.
enum Slot {
    Pending {
        extent: Extent,
        path: PathBuf,
        identity: (u64, u64),
    },
    Open(OpenExtent),
}
/// A checked extent.
struct OpenExtent {
    file: Option<File>,
    source: Source,
    extent: Extent,
    index: Index,
    starts: Vec<(u64, u64)>,
}
enum Source {
    /// The segment path and the (device, inode) checked at open.
    Stored {
        path: PathBuf,
        identity: (u64, u64),
    },
    Held,
}
pub struct BlobReader {
    extents: Vec<Slot>,
    limits: ReadLimits,
    starts: Vec<u64>,
    len: u64,
    position: u64,
    key: Option<DataKey>,
    check: Box<dyn FnMut() -> Result<()> + Send>,
    cache: Option<(usize, usize, Vec<u8>)>,
    stats: VerificationStats,
    failed: bool,
}
impl Reader {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_owned(),
        }
    }
    pub fn open(&self, extents: &[Extent], key: Option<&DataKey>) -> Result<BlobReader> {
        self.open_checked(extents, key, || Ok(()))
    }
    pub fn open_checked(
        &self,
        extents: &[Extent],
        key: Option<&DataKey>,
        check: impl FnMut() -> Result<()> + Send + 'static,
    ) -> Result<BlobReader> {
        self.open_checked_with_limits(extents, key, ReadLimits::default(), check)
    }
    pub fn open_checked_with_limits(
        &self,
        extents: &[Extent],
        key: Option<&DataKey>,
        limits: ReadLimits,
        check: impl FnMut() -> Result<()> + Send + 'static,
    ) -> Result<BlobReader> {
        self.open_parts_checked_with_limits(
            extents.iter().map(ReadPart::Stored),
            key,
            limits,
            check,
        )
    }
    /// Open only the supplied parts, checking every part's index now: a
    /// missing, replaced or damaged extent, or one over the caller's limits,
    /// is refused here. Prepared handles keep their owned inode; reading them
    /// neither appends a segment nor changes any catalog. Segment descriptors
    /// are closed again before this returns.
    pub fn open_parts_checked_with_limits<'a>(
        &self,
        parts: impl IntoIterator<Item = ReadPart<'a>>,
        key: Option<&DataKey>,
        limits: ReadLimits,
        check: impl FnMut() -> Result<()> + Send + 'static,
    ) -> Result<BlobReader> {
        let mut reader = self.open_range_parts_checked_with_limits(parts, key, limits, check)?;
        for index in 0..reader.extents.len() {
            reader.acquire(index)?;
        }
        for slot in &mut reader.extents {
            if let Slot::Open(open) = slot {
                open.release();
            }
        }
        Ok(reader)
    }
    /// Open the supplied parts for a range read. Each stored extent's segment
    /// is identified now, but its index is read and checked, against the
    /// caller's limits, only when a read first reaches it, so reading a range
    /// of a large chunked blob reads only the extents that range touches. A
    /// damaged extent the range never reaches is not reported; use
    /// [`Self::open_parts_checked_with_limits`] or [`Self::scan`] to check a
    /// whole stream. A segment file replaced after this call is refused.
    pub fn open_range_parts_checked_with_limits<'a>(
        &self,
        parts: impl IntoIterator<Item = ReadPart<'a>>,
        key: Option<&DataKey>,
        limits: ReadLimits,
        mut check: impl FnMut() -> Result<()> + Send + 'static,
    ) -> Result<BlobReader> {
        let parts = parts.into_iter();
        let mut opened = Vec::with_capacity(parts.size_hint().0);
        let mut starts = Vec::with_capacity(parts.size_hint().0);
        let mut length = 0u64;
        let mut metadata = 0;
        let mut segments = HashMap::new();
        for part in parts {
            check()?;
            let slot = match part {
                ReadPart::Stored(extent) => {
                    codec::segment_name(&extent.segment)?;
                    let path = self.root.join(&extent.segment);
                    let identity = match segments.get(extent.segment.as_str()) {
                        Some(&identity) => identity,
                        None => {
                            use std::os::unix::fs::MetadataExt;
                            let found = std::fs::metadata(&path).map_err(|e| {
                                Error::corrupt(extent, format!("cannot open segment: {e}"))
                            })?;
                            let identity = (found.dev(), found.ino());
                            segments.insert(extent.segment.as_str(), identity);
                            identity
                        }
                    };
                    Slot::Pending {
                        extent: extent.clone(),
                        path,
                        identity,
                    }
                }
                ReadPart::Prepared(_) => {
                    let (value, bytes) = part.open(&self.root, limits)?;
                    metadata += bytes;
                    Slot::Open(value)
                }
            };
            let extent = slot.extent();
            if let Kind::Sealed { key_ref } = &extent.kind {
                let key = key.ok_or(Error::Locked(extent.hash))?;
                if &key.key_ref != key_ref {
                    return Err(Error::Unwrap("sealed key reference differs".into()));
                }
            }
            starts.push(length);
            length = length
                .checked_add(extent.decoded_len)
                .ok_or_else(|| Error::Refused("decoded stream length overflows".into()))?;
            opened.push(slot);
        }
        Ok(BlobReader {
            extents: opened,
            limits,
            starts,
            len: length,
            position: 0,
            key: key.cloned(),
            check: Box::new(check),
            cache: None,
            stats: VerificationStats {
                metadata_bytes: metadata,
                ..VerificationStats::default()
            },
            failed: false,
        })
    }
    /// A complete read verifies each blob's plain or keyed name before returning.
    pub fn read(&self, extents: &[Extent], key: Option<&DataKey>) -> Result<Vec<u8>> {
        self.read_parts(extents.iter().map(ReadPart::Stored), key)
    }
    /// Read selected parts completely, verifying each plain or keyed name.
    pub fn read_parts<'a>(
        &self,
        parts: impl IntoIterator<Item = ReadPart<'a>>,
        key: Option<&DataKey>,
    ) -> Result<Vec<u8>> {
        let mut reader =
            self.open_parts_checked_with_limits(parts, key, ReadLimits::default(), || Ok(()))?;
        let mut out = Vec::new();
        for index in 0..reader.extents.len() {
            let mut hasher = match &reader.extents[index].extent().kind {
                Kind::Plain => blake3::Hasher::new(),
                Kind::Sealed { .. } => blake3::Hasher::new_keyed(&codec::name_key(
                    reader.key.as_ref().expect("key checked"),
                )),
            };
            reader.acquire(index)?;
            let Slot::Open(open) = &reader.extents[index] else {
                unreachable!("acquired extent is open")
            };
            for frame in 0..open.index.frames.len() {
                (reader.check)()?;
                let bytes = open.decode(frame, reader.key.as_ref(), &mut reader.stats)?;
                hasher.update(&bytes);
                out.extend(bytes);
            }
            if Hash(*hasher.finalize().as_bytes()) != open.extent.hash {
                return Err(Error::corrupt(
                    &open.extent,
                    "decoded content differs from blob name",
                ));
            }
        }
        Ok(out)
    }
    /// Decode only frames intersecting this half-open decoded byte range.
    pub fn read_range(
        &self,
        extents: &[Extent],
        offset: u64,
        len: u64,
        key: Option<&DataKey>,
    ) -> Result<Vec<u8>> {
        let mut reader = self.open_range_parts_checked_with_limits(
            extents.iter().map(ReadPart::Stored),
            key,
            ReadLimits::default(),
            || Ok(()),
        )?;
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= reader.len)
            .ok_or_else(|| Error::Refused("range lies outside decoded stream".into()))?;
        reader.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::new();
        let mut remaining = end - offset;
        let mut buffer = [0; 65536];
        while remaining > 0 {
            let want = remaining.min(buffer.len() as u64) as usize;
            let n = reader.read(&mut buffer[..want])?;
            if n == 0 {
                return Err(Error::Refused("decoded stream ended inside range".into()));
            }
            out.extend_from_slice(&buffer[..n]);
            remaining -= n as u64;
        }
        Ok(out)
    }
    /// Inspect every supplied committed extent without opening a writer or
    /// modifying files. Sealed content is checked without its data key.
    pub fn scan(&self, extents: &[Extent]) -> Vec<Mismatch> {
        self.scan_checked(extents, || Ok(()))
            .unwrap_or_else(|error| {
                extents
                    .first()
                    .map(|extent| {
                        vec![Mismatch {
                            extent: extent.clone(),
                            error: error.to_string(),
                        }]
                    })
                    .unwrap_or_default()
            })
    }
    pub fn scan_checked(
        &self,
        extents: &[Extent],
        check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Mismatch>> {
        self.scan_parts_checked(extents.iter().map(ReadPart::Stored), check)
    }
    /// Inspect selected stored or prepared parts without changing their bytes.
    /// Sealed encodings are verified without requiring their data key.
    pub fn scan_parts_checked<'a>(
        &self,
        parts: impl IntoIterator<Item = ReadPart<'a>>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Mismatch>> {
        let mut mismatches = Vec::new();
        for part in parts {
            let extent = part.extent();
            check()?;
            let mut cancelled = None;
            let result = {
                let mut check_frame = || match check() {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        cancelled = Some(error);
                        Err(Error::Refused("scan cancelled".into()))
                    }
                };
                (|| {
                    let (value, _) = part.open(&self.root, ReadLimits::default())?;
                    value.scan(&mut check_frame)
                })()
            };
            if let Some(error) = cancelled {
                return Err(error);
            }
            if let Err(error) = result {
                mismatches.push(Mismatch {
                    extent,
                    error: error.to_string(),
                });
            }
        }
        Ok(mismatches)
    }
}
impl ReadPart<'_> {
    fn extent(self) -> Extent {
        match self {
            Self::Stored(extent) => extent.clone(),
            Self::Prepared(prepared) => prepared.descriptor.extent("prepared", 0),
        }
    }
    fn open(self, root: &Path, limits: ReadLimits) -> Result<(OpenExtent, u64)> {
        match self {
            Self::Stored(extent) => OpenExtent::open(root, extent, limits),
            Self::Prepared(prepared) => {
                let file = prepared.file.try_clone()?;
                let descriptor = &prepared.descriptor;
                if file.metadata()?.len() != descriptor.stored_len {
                    return Err(Error::Refused(
                        "encoded file length differs from its descriptor".into(),
                    ));
                }
                OpenExtent::from_file(file, &descriptor.extent("prepared", 0), limits)
            }
        }
    }
}
pub(crate) fn open_encoded(
    file: File,
    descriptor: &EncodedBlob,
    key: Option<&DataKey>,
    limits: ReadLimits,
) -> Result<BlobReader> {
    if file.metadata()?.len() != descriptor.stored_len {
        return Err(Error::Refused(
            "encoded file length differs from its descriptor".into(),
        ));
    }
    let extent = descriptor.extent("prepared", 0);
    if let Kind::Sealed { key_ref } = &descriptor.kind {
        let key = key.ok_or(Error::Locked(descriptor.hash))?;
        if &key.key_ref != key_ref {
            return Err(Error::Unwrap("sealed key reference differs".into()));
        }
    }
    let (value, metadata) = OpenExtent::from_file(file, &extent, limits)?;
    Ok(BlobReader {
        extents: vec![Slot::Open(value)],
        limits,
        starts: vec![0],
        len: descriptor.decoded_len,
        position: 0,
        key: key.cloned(),
        check: Box::new(|| Ok(())),
        cache: None,
        stats: VerificationStats {
            metadata_bytes: metadata,
            ..Default::default()
        },
        failed: false,
    })
}
impl Slot {
    fn extent(&self) -> &Extent {
        match self {
            Self::Pending { extent, .. } => extent,
            Self::Open(open) => &open.extent,
        }
    }
}
impl OpenExtent {
    fn open(root: &Path, extent: &Extent, limits: ReadLimits) -> Result<(Self, u64)> {
        codec::segment_name(&extent.segment)?;
        let path = root.join(&extent.segment);
        let file = File::open(&path)
            .map_err(|e| Error::corrupt(extent, format!("cannot open segment: {e}")))?;
        let identity = identity(&file)?;
        Self::open_identified(file, path, identity, extent, limits)
    }
    /// Open a pending stored extent, refusing a segment file that is no longer
    /// the one identified when the stream was opened.
    fn open_pending(
        path: &Path,
        expected: (u64, u64),
        extent: &Extent,
        limits: ReadLimits,
    ) -> Result<(Self, u64)> {
        let file = File::open(path)
            .map_err(|e| Error::corrupt(extent, format!("cannot open segment: {e}")))?;
        if identity(&file)? != expected {
            return Err(Error::corrupt(
                extent,
                "segment file was replaced after the reader opened",
            ));
        }
        Self::open_identified(file, path.to_owned(), expected, extent, limits)
    }
    fn open_identified(
        file: File,
        path: PathBuf,
        identity: (u64, u64),
        extent: &Extent,
        limits: ReadLimits,
    ) -> Result<(Self, u64)> {
        let (mut value, metadata) = Self::from_file(file, extent, limits)?;
        value.source = Source::Stored { path, identity };
        Ok((value, metadata))
    }
    /// Close a stored extent's segment descriptor; a held part keeps its own.
    fn release(&mut self) {
        if matches!(self.source, Source::Stored { .. }) {
            self.file = None;
        }
    }
    /// Reopen a released stored extent, refusing a segment file that is no
    /// longer the one checked at open or no longer holds the extent.
    fn reopen(&mut self) -> Result<()> {
        let Source::Stored {
            path,
            identity: expected,
        } = &self.source
        else {
            return Ok(());
        };
        let file = File::open(path)
            .map_err(|e| Error::corrupt(&self.extent, format!("cannot open segment: {e}")))?;
        if identity(&file)? != *expected {
            return Err(Error::corrupt(
                &self.extent,
                "segment file was replaced after the reader opened",
            ));
        }
        if self
            .extent
            .offset
            .checked_add(self.extent.len)
            .is_none_or(|end| end > file.metadata().map(|m| m.len()).unwrap_or(0))
        {
            return Err(Error::corrupt(&self.extent, "extent lies outside segment"));
        }
        self.file = Some(file);
        Ok(())
    }
    fn from_file(file: File, extent: &Extent, limits: ReadLimits) -> Result<(Self, u64)> {
        if extent
            .offset
            .checked_add(extent.len)
            .is_none_or(|end| end > file.metadata().map(|m| m.len()).unwrap_or(0))
        {
            return Err(Error::corrupt(extent, "extent lies outside segment"));
        }
        let mut value = Self {
            file: Some(file),
            source: Source::Held,
            extent: extent.clone(),
            index: Index {
                hash: Hash([0; 32]),
                binding: Hash([0; 32]),
                kind: Kind::Plain,
                salt: [0; 32],
                frames: Vec::new(),
            },
            starts: Vec::new(),
        };
        let mut end = extent.len;
        let mut seek_table = None;
        if extent.kind == Kind::Plain {
            if end < 17 {
                return Err(Error::corrupt(extent, "truncated zstd seek table"));
            }
            let tail = value.at(end - 9, 9)?;
            if tail[4] != 0 || u32::from_le_bytes(tail[5..].try_into().unwrap()) != 0x8F92_EAB1 {
                return Err(Error::corrupt(extent, "invalid zstd seek footer"));
            }
            let count = u32::from_le_bytes(tail[..4].try_into().unwrap()) as u64;
            let size = count
                .checked_mul(8)
                .and_then(|n| n.checked_add(17))
                .filter(|&n| n <= end)
                .ok_or_else(|| Error::corrupt(extent, "invalid zstd seek table length"))?;
            if count == 0 {
                return Err(Error::corrupt(extent, "empty zstd seek table"));
            }
            if size > limits.index_bytes as u64 {
                return Err(Error::Refused(
                    "zstd seek table exceeds caller index budget".into(),
                ));
            }
            end -= size;
            seek_table = Some(value.at(end, size)?);
        }
        if end < 24 {
            return Err(Error::corrupt(extent, "truncated frame index"));
        }
        let tail = value.at(end - 16, 16)?;
        if &tail[8..] != codec::TAIL {
            return Err(Error::corrupt(extent, "invalid frame index trailer"));
        }
        let length = u64::from_le_bytes(tail[..8].try_into().unwrap());
        let index_start = end
            .checked_sub(length)
            .and_then(|n| n.checked_sub(24))
            .ok_or_else(|| Error::corrupt(extent, "frame index length exceeds extent"))?;
        let header = value.at(index_start, 8)?;
        if u32::from_le_bytes(header[..4].try_into().unwrap()) != codec::SKIP
            || u32::from_le_bytes(header[4..].try_into().unwrap()) as u64 != length + 16
        {
            return Err(Error::corrupt(extent, "invalid frame index envelope"));
        }
        if length > limits.index_bytes as u64 {
            return Err(Error::Refused(
                "frame index exceeds caller index budget".into(),
            ));
        }
        let bytes = value.at(index_start + 8, length)?;
        if Hash::of(&bytes) != extent.index_hash {
            return Err(Error::corrupt(
                extent,
                "frame index differs from committed digest",
            ));
        }
        let index = Index::decode(&bytes).map_err(|e| Error::corrupt(extent, e.to_string()))?;
        if index.kind != extent.kind || index.hash != extent.hash {
            return Err(Error::corrupt(
                extent,
                "encoding kind differs from committed descriptor",
            ));
        }
        let (mut stored, mut decoded) = (0u64, 0u64);
        let compressed_limit =
            zstd::zstd_safe::compress_bound(limits.frame_bytes.min(u32::MAX as usize))
                .saturating_add(16) as u64;
        for frame in &index.frames {
            if frame.decoded > limits.frame_bytes as u64 || frame.stored > compressed_limit {
                return Err(Error::Refused("frame exceeds caller frame budget".into()));
            }
            value.starts.push((stored, decoded));
            stored = stored
                .checked_add(frame.stored)
                .ok_or_else(|| Error::corrupt(extent, "stored frame lengths overflow"))?;
            decoded = decoded
                .checked_add(frame.decoded)
                .ok_or_else(|| Error::corrupt(extent, "decoded frame lengths overflow"))?;
        }
        if stored != index_start || decoded != extent.decoded_len || index.frames.is_empty() {
            return Err(Error::corrupt(extent, "frame lengths differ from extent"));
        }
        if let Some(table) = seek_table {
            let count = index.frames.len() + 1;
            let expected = 17usize
                .checked_add(
                    count
                        .checked_mul(8)
                        .ok_or_else(|| Error::corrupt(extent, "seek count overflows"))?,
                )
                .ok_or_else(|| Error::corrupt(extent, "seek length overflows"))?;
            if table.len() != expected
                || u32::from_le_bytes(table[..4].try_into().unwrap()) != 0x184D_2A5E
                || u32::from_le_bytes(table[4..8].try_into().unwrap()) as usize != expected - 8
            {
                return Err(Error::corrupt(extent, "zstd seek table differs from index"));
            }
            for (number, (compressed, plain)) in index
                .frames
                .iter()
                .map(|f| (f.stored, f.decoded))
                .chain(std::iter::once((length + 24, 0)))
                .enumerate()
            {
                let at = 8 + number * 8;
                if u32::from_le_bytes(table[at..at + 4].try_into().unwrap()) as u64 != compressed
                    || u32::from_le_bytes(table[at + 4..at + 8].try_into().unwrap()) as u64 != plain
                {
                    return Err(Error::corrupt(extent, "zstd seek entry differs from index"));
                }
            }
        }
        value.index = index;
        Ok((value, extent.len - index_start))
    }
    fn checked_position(&self, offset: u64, len: u64) -> Result<u64> {
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.extent.len)
        {
            return Err(Error::corrupt(&self.extent, "read lies outside extent"));
        }
        Ok(self.extent.offset + offset)
    }
    fn read_at(&self, position: u64, bytes: &mut [u8]) -> Result<()> {
        self.file
            .as_ref()
            .ok_or_else(|| Error::corrupt(&self.extent, "segment is not open"))?
            .read_exact_at(bytes, position)
            .map_err(|e| Error::corrupt(&self.extent, format!("cannot read extent: {e}")))
    }
    fn at(&self, offset: u64, len: u64) -> Result<Vec<u8>> {
        let position = self.checked_position(offset, len)?;
        let size = usize::try_from(len).map_err(|error| {
            Error::corrupt(
                &self.extent,
                format!("frame length exceeds address space: {error}"),
            )
        })?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|error| {
            Error::corrupt(
                &self.extent,
                format!("cannot allocate encoded frame: {error}"),
            )
        })?;
        bytes.resize(size, 0);
        self.read_at(position, &mut bytes)?;
        Ok(bytes)
    }
    /// Hash the encoded stream while using those same bytes to check frames.
    /// Only the bounded index metadata was read before this pass.
    fn scan(&self, mut check: impl FnMut() -> Result<()>) -> Result<()> {
        const CHUNK_BYTES: usize = 64 * 1024;
        let mut encoded_digest = blake3::Hasher::new();
        let mut naming = blake3::Hasher::new();
        let mut stats = VerificationStats::default();
        let mut frame_error = None;
        let mut at = 0;
        for (number, frame) in self.index.frames.iter().enumerate() {
            let size = usize::try_from(frame.stored).map_err(|error| {
                Error::corrupt(
                    &self.extent,
                    format!("frame length exceeds address space: {error}"),
                )
            })?;
            let mut encoded = Vec::new();
            encoded.try_reserve_exact(size).map_err(|error| {
                Error::corrupt(
                    &self.extent,
                    format!("cannot allocate encoded frame: {error}"),
                )
            })?;
            while encoded.len() < size {
                check()?;
                let start = encoded.len();
                let take = (size - start).min(CHUNK_BYTES);
                let position = self.checked_position(at, take as u64)?;
                encoded.resize(start + take, 0);
                let bytes = &mut encoded[start..];
                self.read_at(position, bytes)?;
                encoded_digest.update(bytes);
                at += take as u64;
            }
            if frame_error.is_none() {
                if self.extent.kind == Kind::Plain {
                    match self.decode_encoded(number, encoded, None, &mut stats) {
                        Ok(bytes) => {
                            naming.update(&bytes);
                        }
                        Err(error) => frame_error = Some(error),
                    }
                } else if Hash::of(&encoded) != frame.digest {
                    frame_error = Some(Error::corrupt(&self.extent, "sealed frame digest differs"));
                }
            }
        }
        // The frame index and optional zstd seek table are part of the whole
        // encoded digest too. Cancellation retains its existing 64 KiB cadence.
        while at < self.extent.len {
            check()?;
            let take = (self.extent.len - at).min(CHUNK_BYTES as u64);
            encoded_digest.update(&self.at(at, take)?);
            at += take;
        }
        if Hash(*encoded_digest.finalize().as_bytes()) != self.extent.encoded_hash {
            return Err(Error::corrupt(
                &self.extent,
                "encoded bytes differ from committed digest",
            ));
        }
        if let Some(error) = frame_error {
            return Err(error);
        }
        if self.extent.kind == Kind::Plain
            && Hash(*naming.finalize().as_bytes()) != self.extent.hash
        {
            return Err(Error::corrupt(
                &self.extent,
                "decoded content differs from blob name",
            ));
        }
        Ok(())
    }
    fn decode(
        &self,
        number: usize,
        key: Option<&DataKey>,
        stats: &mut VerificationStats,
    ) -> Result<Vec<u8>> {
        let frame = &self.index.frames[number];
        let encoded = self.at(self.starts[number].0, frame.stored)?;
        self.decode_encoded(number, encoded, key, stats)
    }
    fn decode_encoded(
        &self,
        number: usize,
        encoded: Vec<u8>,
        key: Option<&DataKey>,
        stats: &mut VerificationStats,
    ) -> Result<Vec<u8>> {
        let frame = &self.index.frames[number];
        if Hash::of(&encoded) != frame.digest {
            return Err(Error::corrupt(&self.extent, "frame digest differs"));
        }
        let compressed = match &self.index.kind {
            Kind::Plain => encoded,
            Kind::Sealed { key_ref } => {
                let key = key.ok_or(Error::Locked(self.extent.hash))?;
                if &key.key_ref != key_ref {
                    return Err(Error::Unwrap("sealed key reference differs".into()));
                }
                let cipher = ChaCha20Poly1305::new(
                    (&codec::frame_key(key, self.extent.hash, &self.index.salt)).into(),
                );
                cipher
                    .decrypt(
                        Nonce::from_slice(&codec::nonce(number)),
                        Payload {
                            msg: &encoded,
                            aad: &self.index.aad(number),
                        },
                    )
                    .map_err(|chacha20poly1305::aead::Error| {
                        Error::corrupt(&self.extent, "sealed frame authentication failed")
                    })?
            }
        };
        let expected = usize::try_from(frame.decoded).map_err(|error| {
            Error::corrupt(
                &self.extent,
                format!("decoded frame exceeds address space: {error}"),
            )
        })?;
        let bytes = zstd::bulk::decompress(&compressed, expected).map_err(|error| {
            Error::corrupt(
                &self.extent,
                format!("zstd frame decode or checksum failed: {error}"),
            )
        })?;
        if bytes.len() != expected {
            return Err(Error::corrupt(&self.extent, "decoded frame length differs"));
        }
        stats.frames += 1;
        stats.compressed_bytes += frame.stored;
        stats.decoded_bytes += bytes.len() as u64;
        Ok(bytes)
    }
}
impl BlobReader {
    /// Make extent `index` readable, closing the segment descriptor of any
    /// other stored extent first.
    fn acquire(&mut self, index: usize) -> Result<()> {
        if matches!(&self.extents[index], Slot::Open(open) if open.file.is_some()) {
            return Ok(());
        }
        for (number, other) in self.extents.iter_mut().enumerate() {
            if let (true, Slot::Open(other)) = (number != index, other) {
                other.release();
            }
        }
        let opened = match &mut self.extents[index] {
            Slot::Open(open) => {
                open.reopen()?;
                None
            }
            Slot::Pending {
                extent,
                path,
                identity,
            } => Some(OpenExtent::open_pending(
                path,
                *identity,
                extent,
                self.limits,
            )?),
        };
        if let Some((open, metadata)) = opened {
            self.stats.metadata_bytes += metadata;
            self.extents[index] = Slot::Open(open);
        }
        Ok(())
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn stats(&self) -> VerificationStats {
        self.stats
    }
    fn next(&mut self, out: &mut [u8]) -> Result<usize> {
        (self.check)()?;
        if out.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        let extent = self
            .starts
            .partition_point(|&start| start <= self.position)
            .saturating_sub(1);
        let relative = self.position - self.starts[extent];
        self.acquire(extent)?;
        let Slot::Open(open) = &self.extents[extent] else {
            unreachable!("acquired extent is open")
        };
        let frame = open
            .starts
            .partition_point(|&(_, start)| start <= relative)
            .saturating_sub(1);
        if self
            .cache
            .as_ref()
            .is_none_or(|(e, f, _)| *e != extent || *f != frame)
        {
            let bytes = open.decode(frame, self.key.as_ref(), &mut self.stats)?;
            self.cache = Some((extent, frame, bytes));
        }
        (self.check)()?;
        let bytes = &self.cache.as_ref().expect("frame loaded").2;
        let at = (relative - open.starts[frame].1) as usize;
        let n = out.len().min(bytes.len() - at);
        out[..n].copy_from_slice(&bytes[at..at + n]);
        self.position += n as u64;
        Ok(n)
    }
}
impl Read for BlobReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::other("extent reader stopped after failure"));
        }
        match self.next(out) {
            Ok(n) => Ok(n),
            Err(error) => {
                self.failed = true;
                self.cache = None;
                Err(io::Error::other(error))
            }
        }
    }
}
impl Seek for BlobReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        if self.failed {
            return Err(io::Error::other("extent reader stopped after failure"));
        }
        if let Err(error) = (self.check)() {
            self.failed = true;
            self.cache = None;
            return Err(io::Error::other(error));
        }
        let position = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
        };
        if position < 0 || position > i128::from(u64::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek position overflows",
            ));
        }
        self.position = position as u64;
        Ok(self.position)
    }
}

fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(test)]
mod tests;
