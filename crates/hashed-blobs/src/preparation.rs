//! Bounded frame preparation, independent of segment ownership and durability.
use crate::{
    codec::{self, Frame, Index},
    DataKey, EncodedBlob, Error, Hash, Kind, ReadLimits, Result, DEFAULT_FRAME,
};
use chacha20poly1305::{
    aead::{rand_core::RngCore, Aead, OsRng, Payload},
    ChaCha20Poly1305, KeyInit, Nonce,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Preparation {
    scratch: PathBuf,
    frame: usize,
}
pub struct Prepared {
    pub(crate) file: File,
    pub(crate) hash: Hash,
    pub(crate) decoded_len: u64,
    pub(crate) stored_len: u64,
    pub(crate) kind: Kind,
    pub(crate) index_hash: Hash,
    pub(crate) encoded_hash: Hash,
}
impl Prepared {
    /// Duplicate the handle to these immutable encoded bytes, without copying them.
    /// Readers use positional I/O, so their cursors stay independent even while
    /// the writer seeks and appends through another handle to the same inode.
    pub fn try_clone(&self) -> Result<Self> {
        Self::from_own_encoding(self.file.try_clone()?, self.descriptor())
    }
    pub fn hash(&self) -> Hash {
        self.hash
    }
    pub fn decoded_len(&self) -> u64 {
        self.decoded_len
    }
    pub fn stored_len(&self) -> u64 {
        self.stored_len
    }
    pub fn kind(&self) -> &Kind {
        &self.kind
    }
    pub fn descriptor(&self) -> EncodedBlob {
        EncodedBlob {
            hash: self.hash,
            decoded_len: self.decoded_len,
            stored_len: self.stored_len,
            kind: self.kind.clone(),
            index_hash: self.index_hash,
            encoded_hash: self.encoded_hash,
        }
    }
    /// Return ownership of the encoded inode. Products own where it is persisted.
    pub fn into_file(self) -> File {
        self.file
    }
    pub fn reader(&self, key: Option<&DataKey>, limits: ReadLimits) -> Result<crate::BlobReader> {
        self.descriptor().open(self.file.try_clone()?, key, limits)
    }
    /// Open one locally owned encoded file, deriving and verifying its descriptor.
    /// Remote input must additionally match its independently declared hash and length.
    pub fn inspect(file: File, key: Option<&DataKey>, limits: ReadLimits) -> Result<Self> {
        let descriptor = EncodedBlob::inspect(&file, limits)?;
        Self::from_encoded(file, descriptor, key, limits)
    }
    /// Adopt an encoding this owner prepared and kept private since, reopened
    /// from where it put it, with the descriptor its preparation returned.
    /// Only the file's length is checked here: the segment writer checks the
    /// whole encoded digest while appending and refuses a changed file, and
    /// the decoded identity is the preparation's own. An encoding from
    /// anywhere else goes through [`Prepared::from_encoded`].
    pub fn from_own_encoding(file: File, descriptor: EncodedBlob) -> Result<Self> {
        if file.metadata()?.len() != descriptor.stored_len {
            return Err(Error::Refused(
                "encoded file length differs from its descriptor".into(),
            ));
        }
        Ok(Self {
            file,
            hash: descriptor.hash,
            decoded_len: descriptor.decoded_len,
            stored_len: descriptor.stored_len,
            kind: descriptor.kind,
            index_hash: descriptor.index_hash,
            encoded_hash: descriptor.encoded_hash,
        })
    }
    /// Adopt an immutable owned encoding only after complete byte and decoded identity checks.
    /// No decoded bytes are written. The file is not copied or recompressed.
    pub fn from_encoded(
        mut file: File,
        descriptor: EncodedBlob,
        key: Option<&DataKey>,
        limits: ReadLimits,
    ) -> Result<Self> {
        if file.metadata()?.len() != descriptor.stored_len {
            return Err(Error::Refused(
                "encoded file length differs from its descriptor".into(),
            ));
        }
        file.rewind()?;
        let mut hash = blake3::Hasher::new();
        let encoded_len = std::io::copy(&mut file, &mut hash)?;
        if encoded_len != descriptor.stored_len
            || Hash(*hash.finalize().as_bytes()) != descriptor.encoded_hash
        {
            return Err(Error::Refused(
                "encoded bytes differ from their descriptor".into(),
            ));
        }
        let mut reader = descriptor.open(file.try_clone()?, key, limits)?;
        let mut hash = match &descriptor.kind {
            Kind::Plain => blake3::Hasher::new(),
            Kind::Sealed { .. } => blake3::Hasher::new_keyed(&codec::name_key(
                key.ok_or(Error::Locked(descriptor.hash))?,
            )),
        };
        let decoded_len = std::io::copy(&mut reader, &mut hash)?;
        if decoded_len != descriptor.decoded_len
            || Hash(*hash.finalize().as_bytes()) != descriptor.hash
        {
            return Err(Error::Refused(
                "decoded bytes differ from their descriptor".into(),
            ));
        }
        file.rewind()?;
        Ok(Self {
            file,
            hash: descriptor.hash,
            decoded_len: descriptor.decoded_len,
            stored_len: descriptor.stored_len,
            kind: descriptor.kind,
            index_hash: descriptor.index_hash,
            encoded_hash: descriptor.encoded_hash,
        })
    }
}
impl Preparation {
    pub fn new(scratch: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(scratch.as_ref())?;
        Ok(Self {
            scratch: scratch.as_ref().to_owned(),
            frame: DEFAULT_FRAME,
        })
    }
    pub fn with_frame_size(mut self, frame: usize) -> Result<Self> {
        if frame == 0 || frame > u32::MAX as usize {
            return Err(Error::Refused(
                "frame size must fit a positive zstd frame length".into(),
            ));
        }
        self.frame = frame;
        Ok(self)
    }
    pub fn plain(&self, reader: impl Read, level: i32) -> Result<Prepared> {
        self.plain_checked(reader, level, || Ok(()))
    }
    pub(crate) fn plain_checked<E: From<Error>>(
        &self,
        reader: impl Read,
        level: i32,
        check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Prepared, E> {
        let file = tempfile::tempfile_in(&self.scratch).map_err(Error::Io)?;
        self.plain_into_checked(file, reader, level, check)
    }
    /// Write the existing encoding to a caller-owned inode, without syncing it.
    pub fn plain_into(&self, file: File, reader: impl Read, level: i32) -> Result<Prepared> {
        self.plain_into_checked(file, reader, level, || Ok(()))
    }
    /// Stream a serializer directly into the existing encoded frames.
    /// Finish returns the appendable descriptor; the product owns durability.
    pub fn plain_writer(&self, mut file: File, level: i32) -> Result<PlainWriter> {
        file.set_len(0)?;
        file.rewind()?;
        Ok(PlainWriter {
            file: EncodedFile::new(file),
            compressor: compressor(level)?,
            frame: self.frame,
            buffer: Vec::with_capacity(self.frame),
            index: Index {
                hash: Hash([0; 32]),
                binding: Hash([0; 32]),
                kind: Kind::Plain,
                salt: [0; 32],
                frames: Vec::new(),
            },
            hash: blake3::Hasher::new(),
            decoded_len: 0,
            failed: false,
        })
    }
    pub(crate) fn plain_into_checked<E: From<Error>>(
        &self,
        file: File,
        mut reader: impl Read,
        level: i32,
        mut check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Prepared, E> {
        let mut writer = self.plain_writer(file, level)?;
        let mut buffer = [0; 65536];
        loop {
            check()?;
            let n = match reader.read(&mut buffer) {
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::Io(error).into()),
            };
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n]).map_err(Error::Io)?;
        }
        check()?;
        writer.finish_checked(check)
    }
    pub fn sealed(&self, reader: impl Read + Seek, level: i32, key: &DataKey) -> Result<Prepared> {
        self.sealed_checked(reader, level, key, || Ok(()))
    }
    pub fn sealed_checked<E: From<Error>>(
        &self,
        reader: impl Read + Seek,
        level: i32,
        key: &DataKey,
        check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Prepared, E> {
        let file = tempfile::tempfile_in(&self.scratch).map_err(Error::Io)?;
        self.sealed_into_checked(file, reader, level, key, check)
    }
    pub fn sealed_into(
        &self,
        file: File,
        reader: impl Read + Seek,
        level: i32,
        key: &DataKey,
    ) -> Result<Prepared> {
        self.sealed_into_checked(file, reader, level, key, || Ok(()))
    }
    pub(crate) fn sealed_into_checked<E: From<Error>>(
        &self,
        mut file: File,
        mut reader: impl Read + Seek,
        level: i32,
        key: &DataKey,
        mut check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Prepared, E> {
        file.set_len(0).map_err(Error::Io)?;
        file.rewind().map_err(Error::Io)?;
        let mut file = EncodedFile::new(file);
        let start = reader.stream_position().map_err(Error::Io)?;
        let mut compressor = compressor(level).map_err(Error::Io)?;
        let mut buffer = vec![0; self.frame];
        let mut index = Index {
            hash: Hash([0; 32]),
            binding: Hash([0; 32]),
            kind: Kind::Sealed {
                key_ref: key.key_ref.clone(),
            },
            salt: [0; 32],
            frames: Vec::new(),
        };
        OsRng.fill_bytes(&mut index.salt);
        let naming_key = codec::name_key(key);
        let mut naming = blake3::Hasher::new_keyed(&naming_key);
        let mut total = 0;
        // Determine the complete associated-data table before any encryption.
        // Compressed plaintext is held only in this frame buffer, never staged.
        loop {
            check()?;
            let n = read_frame(&mut reader, &mut buffer).map_err(Error::Io)?;
            check()?;
            if n == 0 && !index.frames.is_empty() {
                break;
            }
            naming.update(&buffer[..n]);
            total += n as u64;
            let compressed = compressor.compress(&buffer[..n]).map_err(Error::Io)?;
            index.frames.push(Frame {
                stored: compressed.len() as u64 + 16,
                decoded: n as u64,
                digest: Hash([0; 32]),
            });
            if n < self.frame {
                break;
            }
        }
        let hash = Hash(*naming.finalize().as_bytes());
        index.bind(hash);
        reader.seek(SeekFrom::Start(start)).map_err(Error::Io)?;
        let cipher = ChaCha20Poly1305::new((&codec::frame_key(key, hash, &index.salt)).into());
        let mut second = blake3::Hasher::new_keyed(&naming_key);
        for number in 0..index.frames.len() {
            check()?;
            let n = read_frame(&mut reader, &mut buffer).map_err(Error::Io)?;
            second.update(&buffer[..n]);
            let compressed = compressor.compress(&buffer[..n]).map_err(Error::Io)?;
            if n as u64 != index.frames[number].decoded
                || compressed.len() as u64 + 16 != index.frames[number].stored
            {
                return Err(
                    Error::Refused("sealed input changed during preparation".into()).into(),
                );
            }
            let encrypted = cipher
                .encrypt(
                    Nonce::from_slice(&codec::nonce(number)),
                    Payload {
                        msg: &compressed,
                        aad: &index.aad(number),
                    },
                )
                .map_err(|_| Error::Refused("frame encryption failed".into()))?;
            index.frames[number].digest = Hash::of(&encrypted);
            file.write_all(&encrypted).map_err(Error::Io)?;
        }
        if Hash(*second.finalize().as_bytes()) != hash
            || reader.read(&mut [0]).map_err(Error::Io)? != 0
        {
            return Err(Error::Refused("sealed input changed during preparation".into()).into());
        }
        check()?;
        finish(file, hash, total, index, check)
    }
    pub fn sealed_name(key: &DataKey, bytes: &[u8]) -> Hash {
        Hash(*blake3::keyed_hash(&codec::name_key(key), bytes).as_bytes())
    }
}
/// A bounded plain frame encoder implementing `Write` for streaming serializers.
/// Dropping it abandons the incomplete encoding. Call `finish` before persistence.
pub struct PlainWriter {
    file: EncodedFile,
    compressor: zstd::bulk::Compressor<'static>,
    frame: usize,
    buffer: Vec<u8>,
    index: Index,
    hash: blake3::Hasher,
    decoded_len: u64,
    failed: bool,
}
impl PlainWriter {
    fn emit(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() && !self.index.frames.is_empty() {
            return Ok(());
        }
        let encoded = self.compressor.compress(&self.buffer)?;
        self.file.write_all(&encoded)?;
        self.index.frames.push(Frame {
            stored: encoded.len() as u64,
            decoded: self.buffer.len() as u64,
            digest: Hash::of(&encoded),
        });
        self.buffer.clear();
        Ok(())
    }
    fn write_inner(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let length = bytes.len();
        while !bytes.is_empty() {
            let n = bytes.len().min(self.frame - self.buffer.len());
            self.decoded_len = self
                .decoded_len
                .checked_add(n as u64)
                .ok_or_else(|| std::io::Error::other("decoded length overflows"))?;
            self.hash.update(&bytes[..n]);
            self.buffer.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.buffer.len() == self.frame {
                self.emit()?;
            }
        }
        Ok(length)
    }
    pub fn finish(self) -> Result<Prepared> {
        self.finish_checked(|| Ok(()))
    }
    /// Finish the buffered frame and index while retaining caller cancellation.
    pub fn finish_checked<E: From<Error>>(
        mut self,
        mut check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Prepared, E> {
        check()?;
        if self.failed {
            return Err(Error::Refused("plain encoder failed before finish".into()).into());
        }
        self.emit().map_err(Error::Io)?;
        finish(
            self.file,
            Hash(*self.hash.finalize().as_bytes()),
            self.decoded_len,
            self.index,
            check,
        )
    }
}
impl Write for PlainWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.failed {
            return Err(std::io::Error::other("plain encoder failed"));
        }
        let result = self.write_inner(bytes);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if self.failed {
            return Err(std::io::Error::other("plain encoder failed"));
        }
        let result = self.emit();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

fn compressor(level: i32) -> std::io::Result<zstd::bulk::Compressor<'static>> {
    let mut c = zstd::bulk::Compressor::new(level)?;
    c.set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))?;
    Ok(c)
}
fn read_frame(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buffer.len() {
        match reader.read(&mut buffer[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
// Encoded output is append-only. Hash only bytes accepted by the file, so
// finalization needs no second payload pass and no hash can precede its write.
struct EncodedFile {
    file: File,
    hash: blake3::Hasher,
    len: u64,
}
impl EncodedFile {
    fn new(file: File) -> Self {
        Self {
            file,
            hash: blake3::Hasher::new(),
            len: 0,
        }
    }
}
impl Write for EncodedFile {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        self.len += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
fn finish<E: From<Error>>(
    mut file: EncodedFile,
    hash: Hash,
    decoded_len: u64,
    mut index: Index,
    mut check: impl FnMut() -> std::result::Result<(), E>,
) -> std::result::Result<Prepared, E> {
    check()?;
    index.bind(hash);
    let encoded = index.encode();
    check()?;
    let index_hash = Hash::of(&encoded);
    let metadata_len = encoded
        .len()
        .checked_add(16)
        .ok_or_else(|| Error::Refused("frame index length overflows".into()))?;
    file.write_all(&codec::SKIP.to_le_bytes())
        .map_err(Error::Io)?;
    file.write_all(
        &u32::try_from(metadata_len)
            .map_err(|_| Error::Refused("zstd index frame length overflows".into()))?
            .to_le_bytes(),
    )
    .map_err(Error::Io)?;
    file.write_all(&encoded).map_err(Error::Io)?;
    file.write_all(&(encoded.len() as u64).to_le_bytes())
        .map_err(Error::Io)?;
    file.write_all(codec::TAIL).map_err(Error::Io)?;
    if index.kind == Kind::Plain {
        // A standard zstd seek table includes the skippable index as a zero-byte
        // decoded frame. Stock zstd can decode the complete extent unchanged.
        let count = u32::try_from(index.frames.len() + 1)
            .map_err(|_| Error::Refused("zstd frame count overflows".into()))?;
        file.write_all(&0x184D_2A5Eu32.to_le_bytes())
            .map_err(Error::Io)?;
        file.write_all(
            &(count
                .checked_mul(8)
                .and_then(|n| n.checked_add(9))
                .ok_or_else(|| Error::Refused("zstd seek table overflows".into()))?)
            .to_le_bytes(),
        )
        .map_err(Error::Io)?;
        for f in &index.frames {
            check()?;
            file.write_all(
                &u32::try_from(f.stored)
                    .map_err(|_| Error::Refused("zstd frame length overflows".into()))?
                    .to_le_bytes(),
            )
            .map_err(Error::Io)?;
            file.write_all(&(f.decoded as u32).to_le_bytes())
                .map_err(Error::Io)?;
        }
        file.write_all(
            &u32::try_from(metadata_len + 8)
                .map_err(|_| Error::Refused("zstd metadata length overflows".into()))?
                .to_le_bytes(),
        )
        .map_err(Error::Io)?;
        file.write_all(&0u32.to_le_bytes()).map_err(Error::Io)?;
        file.write_all(&count.to_le_bytes()).map_err(Error::Io)?;
        file.write_all(&[0]).map_err(Error::Io)?;
        file.write_all(&0x8F92_EAB1u32.to_le_bytes())
            .map_err(Error::Io)?;
    }
    check()?;
    let stored_len = file.len;
    let encoded_hash = Hash(*file.hash.finalize().as_bytes());
    let mut file = file.file;
    file.rewind().map_err(Error::Io)?;
    Ok(Prepared {
        file,
        hash,
        decoded_len,
        stored_len,
        kind: index.kind,
        index_hash,
        encoded_hash,
    })
}
