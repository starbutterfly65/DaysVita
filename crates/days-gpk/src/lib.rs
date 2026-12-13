//! Reader for the `.GPK` archives that ship with School Days HQ and its
//! siblings (Shiny Days, Cross Days) — Overflow's "FILMEngine" packs.
//!
//! # Format
//!
//! A GPK is a blob of file data followed by an encrypted index and a 32-byte
//! footer:
//!
//! ```text
//! [ leading stub ][ entry data ... ][ encrypted index ][ 32-byte footer ]
//!
//! footer: "STKFile0PIDX"  (12 bytes)
//!         index_length    (u32 LE)
//!         "STKFile0PACKFILE" (16 bytes)
//! ```
//!
//! The index sits immediately before the footer. It is XOR'd with a repeating
//! 16-byte key, after which the first `u32` is the inflated length and the rest
//! is a raw zlib stream. The inflated index is a flat sequence of entries:
//!
//! ```text
//! name_len_utf16  u16      (in UTF-16 code units, not bytes)
//! name            [u16]    UTF-16LE, backslash-separated paths
//! reserved        [u8; 6]
//! offset          u32      absolute file offset of the entry's stored bytes
//! size            u32      total compressed size, INCLUDING the inline header
//! method          u32      FourCC, "DFLT" for deflate
//! unpacked_size   u32      inflated size, 0 if stored uncompressed
//! header_len      u8
//! header          [u8]     first `header_len` bytes of the compressed stream
//! ```
//!
//! The `header` field is the detail that trips up naive extractors. The first
//! `header_len` bytes of each entry's compressed stream live *in the index*,
//! not in the data region. So the bytes on disk at `offset` are
//! `size - header_len` long, and the real stream is `header ++ disk_bytes`.
//! Reading `size` bytes at `offset` and prepending the header — which is what
//! the GARbro-derived extractors floating around do — overruns into the next
//! entry and produces a corrupt tail.
//!
//! # Key
//!
//! The XOR key is not embedded here. It ships as a `CODE` / `CIPHERCODE`
//! resource inside the game executable, and [`Key::from_executable`] reads it
//! out of the user's own install. Some builds store a 20-byte resource whose
//! last 16 bytes are the key.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod packdecryptor;
pub mod pe;

/// Vita's newlib stat uses a signed 32-bit off_t. The frontend installs a
/// native 64-bit path query so files above 2 GiB never become sign-extended.
type LengthQuery = fn(&Path) -> std::io::Result<u64>;
static LENGTH_QUERY: std::sync::OnceLock<LengthQuery> = std::sync::OnceLock::new();

pub fn install_length_query(query: LengthQuery) -> Result<(), LengthQuery> {
    LENGTH_QUERY.set(query)
}

pub fn file_length(path: &Path) -> std::io::Result<u64> {
    let length = match LENGTH_QUERY.get() {
        Some(query) => query(path)?,
        None => std::fs::metadata(path)?.len(),
    };
    // A sign-extended off_t is not a valid archive length. Fail before any
    // copying or allocation if a frontend forgot to install the native query.
    if length > i64::MAX as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "文件长度溢出，无法读取大文件大小",
        ));
    }
    Ok(length)
}

/// A platform-owned file handle whose reads do not change a shared cursor.
/// Frontends install this before mounting archives; no descriptor ABI crosses
/// this safe interface (newlib fds are not native Vita SceUIDs).
pub trait ReadAt: Send + Sync {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize>;
}
type ReadAtFactory = fn(&Path) -> std::io::Result<Box<dyn ReadAt>>;
static READ_AT_FACTORY: std::sync::OnceLock<ReadAtFactory> = std::sync::OnceLock::new();
pub fn install_read_at_factory(factory: ReadAtFactory) -> Result<(), ReadAtFactory> {
    READ_AT_FACTORY.set(factory)
}

const FOOTER_LEN: u64 = 32;
const MAGIC_PIDX: &[u8; 12] = b"STKFile0PIDX";
const MAGIC_PACKFILE: &[u8; 16] = b"STKFile0PACKFILE";
const KEY_LEN: usize = 16;

/// FourCC `"DFLT"`, stored little-endian, marking a deflate-compressed entry.
const METHOD_DEFLATE: u32 = u32::from_le_bytes(*b"DFLT");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} is not a GPK archive (missing STKFile0 footer)")]
    NotGpk(PathBuf),
    #[error("{path} has a {len}-byte index, larger than the archive itself")]
    IndexTooLarge { path: PathBuf, len: u64 },
    #[error("index of {0} is truncated")]
    TruncatedIndex(PathBuf),
    #[error("could not inflate {what}: {source}")]
    Inflate {
        what: String,
        #[source]
        source: miniz_oxide::inflate::DecompressError,
    },
    #[error("{what} inflated to {got} bytes, index claimed {want}")]
    SizeMismatch {
        what: String,
        got: usize,
        want: usize,
    },
    #[error("entry name in {0} is not valid UTF-16")]
    BadName(PathBuf),
    #[error("file is not a PE executable")]
    NotPe,
    #[error("PE executable is truncated")]
    TruncatedPe,
    #[error("no CODE/CIPHERCODE resource in the executable")]
    NoResource,
    #[error("CIPHERCODE resource is {0} bytes; expected 16 or 20")]
    BadKeyLength(usize),
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// The 16-byte repeating XOR key guarding GPK indices.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key([u8; KEY_LEN]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not secret in any meaningful sense, but printing it in logs is noise.
        write!(f, "Key(<{} bytes>)", KEY_LEN)
    }
}

impl Key {
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Key(bytes)
    }

    /// Returns true when a protected/packed executable exposed a placeholder
    /// resource instead of the runtime archive key.
    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|&byte| byte == 0)
    }

    /// Reads the key from the `CODE` / `CIPHERCODE` resource of a game executable.
    ///
    /// This is how the engine stays legal to distribute: the key lives in the
    /// user's own `SCHOOLDAYS HQ.exe`, not in this repository.
    pub fn from_executable(exe: &Path) -> Result<Self, Error> {
        let bytes = std::fs::read(exe).map_err(io(exe))?;
        Self::from_image(&bytes)
    }

    /// Reads the key out of an executable already in memory.
    ///
    /// The same test as [`Key::from_executable`], for a caller that has the
    /// bytes rather than a path it can hand to `std::fs`. The engine reaches
    /// for this on Android, where the install is a Storage Access Framework
    /// tree and a game file has no path the C library can open.
    pub fn from_image(bytes: &[u8]) -> Result<Self, Error> {
        let res = pe::find_resource(bytes, "CODE", "CIPHERCODE")?;
        Self::from_resource(&res)
    }

    /// Interprets a raw `CIPHERCODE` resource blob.
    ///
    /// Retail builds store 16 bytes. Some store 20, where the first four are a
    /// length or version prefix and the key is the trailing 16.
    pub fn from_resource(res: &[u8]) -> Result<Self, Error> {
        let slice = match res.len() {
            KEY_LEN => res,
            20 => &res[4..20],
            n => return Err(Error::BadKeyLength(n)),
        };
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(slice);
        Ok(Key(key))
    }

    fn decrypt(&self, data: &mut [u8]) {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= self.0[i % KEY_LEN];
        }
    }
}

/// One file inside a GPK.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Path as stored, with backslashes normalised to `/`. Case is as-stored,
    /// which is inconsistent across packs — look entries up case-insensitively.
    pub name: String,
    /// Absolute offset of this entry's stored bytes within the archive.
    pub offset: u64,
    /// Total compressed length, *including* the `header` bytes held in the index.
    pub size: u32,
    /// Inflated length, or 0 when the entry is stored uncompressed.
    pub unpacked_size: u32,
    /// Leading bytes of the compressed stream, held in the index rather than
    /// in the data region.
    pub header: Vec<u8>,
    method: u32,
}

impl Entry {
    /// True when the entry's bytes are deflate-compressed.
    pub fn is_compressed(&self) -> bool {
        self.unpacked_size != 0 && self.method == METHOD_DEFLATE
    }

    /// Bytes actually present in the data region, i.e. excluding the inline header.
    fn stored_len(&self) -> u64 {
        u64::from(self.size).saturating_sub(self.header.len() as u64)
    }

    /// Final size of this entry once decoded.
    pub fn decoded_len(&self) -> u64 {
        if self.unpacked_size != 0 {
            u64::from(self.unpacked_size)
        } else {
            u64::from(self.size)
        }
    }
}

fn outer_xor(bytes: &mut [u8], offset: u64, key: Option<&[u8; 48]>) {
    if let Some(key) = key {
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte ^= key[(offset as usize % 48 + i) % 48];
        }
    }
}

/// An open GPK archive. Holds the index in memory and reads entry bytes lazily.
///
/// Payload reads use independent offsets so one archive can be shared with a
/// decode thread without serialising entire entries. Large packs can use bounded `.partNNN` files while retaining
/// their original index and entry offsets.
pub struct Archive {
    path: PathBuf,
    file: PackFile,
    entries: Vec<Entry>,
    /// Lowercased name -> index into `entries`.
    by_name: HashMap<String, usize>,
}

impl Archive {
    /// Opens an archive and parses its index.
    pub fn open(path: impl AsRef<Path>, key: &Key) -> Result<Self, Error> {
        let path = path.as_ref().to_path_buf();
        let file = PackFile::open(&path).map_err(io(&path))?;
        Self::from_pack_file(path, file, key)
    }

    /// Parses the index of an archive that is already open.
    ///
    /// `path` names it for errors and for [`Archive::path`]; it is never
    /// opened. This is the door for a caller whose files do not come from
    /// `std::fs` — on Android the install is a Storage Access Framework tree,
    /// and what a document resolves to is a file descriptor and not a path.
    /// The descriptor is still seekable, which is the whole reason a pack can
    /// be read a piece at a time there as it is everywhere else.
    pub fn from_file(path: PathBuf, file: File, key: &Key) -> Result<Self, Error> {
        Self::from_pack_file(
            path.clone(),
            PackFile::single(file, &path).map_err(io(&path))?,
            key,
        )
    }

    fn from_pack_file(path: PathBuf, file: PackFile, key: &Key) -> Result<Self, Error> {
        Self::from_wrapped_pack_file(path, file, key, None)
    }

    /// Opens the PackDecryptor variant without executing its Windows DLL.
    /// Only the footer/index have the additional offset-based XOR; payload
    /// bytes and inline compressed headers retain the ordinary GPK behavior.
    /// The ordinary index key and the outer 48-byte key are separate.
    pub fn from_file_wrapped(
        path: PathBuf,
        file: File,
        key: &Key,
        wrapper: [u8; 48],
    ) -> Result<Self, Error> {
        Self::from_wrapped_pack_file(
            path.clone(),
            PackFile::single(file, &path).map_err(io(&path))?,
            key,
            Some(wrapper),
        )
    }

    fn from_wrapped_pack_file(
        path: PathBuf,
        mut file: PackFile,
        key: &Key,
        wrapper: Option<[u8; 48]>,
    ) -> Result<Self, Error> {
        let total = file.seek(SeekFrom::End(0)).map_err(io(&path))?;
        if total < FOOTER_LEN {
            return Err(Error::NotGpk(path));
        }

        let mut footer = [0u8; FOOTER_LEN as usize];
        file.seek(SeekFrom::Start(total - FOOTER_LEN))
            .map_err(io(&path))?;
        file.read_exact(&mut footer).map_err(io(&path))?;
        outer_xor(&mut footer, total - FOOTER_LEN, wrapper.as_ref());
        if &footer[..12] != MAGIC_PIDX || &footer[16..32] != MAGIC_PACKFILE {
            return Err(Error::NotGpk(path));
        }

        let index_len = u64::from(u32::from_le_bytes([
            footer[12], footer[13], footer[14], footer[15],
        ]));
        if index_len + FOOTER_LEN > total {
            return Err(Error::IndexTooLarge {
                path,
                len: index_len,
            });
        }

        let mut raw = vec![0u8; index_len as usize];
        file.seek(SeekFrom::Start(total - FOOTER_LEN - index_len))
            .map_err(io(&path))?;
        file.read_exact(&mut raw).map_err(io(&path))?;
        outer_xor(&mut raw, total - FOOTER_LEN - index_len, wrapper.as_ref());
        key.decrypt(&mut raw);

        let entries = parse_index(&path, &raw)?;
        let by_name = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.to_ascii_lowercase(), i))
            .collect();

        log::debug!("opened {} with {} entries", path.display(), entries.len());
        Ok(Archive {
            path,
            file,
            entries,
            by_name,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Looks up an entry by path, case-insensitively.
    ///
    /// Case matters here: the `.INI` files reference `System/Title/TitleBase.png`
    /// while the pack index stores `TITLE/TITLEBASE.PNG`.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        let key = name.replace('\\', "/").to_ascii_lowercase();
        self.by_name.get(&key).map(|&i| &self.entries[i])
    }

    /// Reads and decodes a single entry.
    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>, Error> {
        let started = std::time::Instant::now();
        let stored = entry.stored_len();
        if entry.unpacked_size >= 10 * 1024 * 1024 || stored >= 10 * 1024 * 1024 {
            log::warn!(
                "large GPK read {}: stored={} unpacked={} compressed={}",
                entry.name,
                stored,
                entry.unpacked_size,
                entry.is_compressed(),
            );
        }
        // Vita's main heap is small and long playback repeatedly opens media
        // entries of slightly different sizes. Use power-of-two capacity
        // classes for movie/audio/image buffers so freed blocks are reused
        // instead of leaving dozens of incompatible 256 KiB holes.
        let raw_len = entry.header.len() + stored as usize;
        let media = entry.name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(ext.to_ascii_lowercase().as_str(), "wmv" | "ogg" | "png")
        });
        let capacity = if media {
            raw_len
                .max(256 * 1024)
                .checked_next_power_of_two()
                .unwrap_or(raw_len)
        } else {
            raw_len
                .saturating_add(4 * 1024 - 1)
                .checked_div(4 * 1024)
                .unwrap_or(0)
                .saturating_mul(4 * 1024)
        };
        let mut buf = Vec::with_capacity(capacity.max(raw_len));
        buf.extend_from_slice(&entry.header);
        buf.resize(raw_len, 0);
        self.file
            .read_exact_at(entry.offset, &mut buf[entry.header.len()..])
            .map_err(io(&self.path))?;

        let result = if !entry.is_compressed() {
            buf
        } else {
            inflate_exact(&buf, entry.unpacked_size as usize, &entry.name)?
        };
        let elapsed = started.elapsed();
        if elapsed >= std::time::Duration::from_millis(250)
            && entry
                .name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "wmv" | "ogg"))
        {
            log::info!(
                "slow GPK read {}: stored={} decoded={} compressed={} elapsed={:.3}s",
                entry.name,
                stored,
                result.len(),
                entry.is_compressed(),
                elapsed.as_secs_f64(),
            );
        }
        Ok(result)
    }

    /// Seekable logical entry, including bytes stored in the index. Deflated
    /// entries deliberately retain the whole-buffer decoding path.
    pub fn reader(self: &Arc<Self>, entry: &Entry) -> Option<EntryReader> {
        (!entry.is_compressed()).then(|| EntryReader {
            archive: self.clone(),
            header: entry.header.clone(),
            offset: entry.offset,
            len: u64::from(entry.size),
            position: 0,
        })
    }

    /// Convenience: look up by name and read in one step.
    pub fn read_named(&self, name: &str) -> Option<Result<Vec<u8>, Error>> {
        let entry = self.find(name)?;
        Some(self.read(entry))
    }
}

/// A seekable logical archive backed by a single file or contiguous bounded
/// sidecar parts. Reads may cross a part boundary.
struct PackFile {
    files: Vec<PackPart>,
    part_size: u64,
    len: u64,
    cursor: u64,
}

// Archives are immutable while mounted and these handles are exclusively
// owned. Cache lengths and physical cursors so sequential reads need neither
// fstat nor lseek on every read_to_end chunk (especially costly on ux0:).
struct PackPart {
    io: Option<Mutex<PartCursor>>,
    reader: Option<Box<dyn ReadAt>>,
    len: u64,
}
struct PartCursor {
    file: File,
    position: u64,
}
impl PackPart {
    fn new(file: File, path: &Path, len: u64, position: u64) -> std::io::Result<Self> {
        let reader = READ_AT_FACTORY.get().map(|open| open(path)).transpose()?;
        Ok(Self::with_reader(file, len, position, reader))
    }

    fn with_reader(file: File, len: u64, position: u64, reader: Option<Box<dyn ReadAt>>) -> Self {
        let io = reader
            .is_none()
            .then(|| Mutex::new(PartCursor { file, position }));
        Self { io, reader, len }
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
        if let Some(reader) = &self.reader {
            return reader.read_at(offset, out);
        }
        let mut io = self
            .io
            .as_ref()
            .ok_or_else(|| std::io::Error::other("GPK file handle is unavailable"))?
            .lock()
            .map_err(|_| std::io::Error::other("GPK cursor poisoned"))?;
        if io.position != offset {
            io.position = io.file.seek(SeekFrom::Start(offset))?;
        }
        let result = io.file.read(out);
        match result {
            Ok(n) => {
                io.position += n as u64;
                Ok(n)
            }
            Err(err) => {
                // A failed syscall may leave the physical cursor unspecified.
                io.position = u64::MAX;
                Err(err)
            }
        }
    }
}

/// A cheap independent cursor over one uncompressed archive entry.
/// The archive and all native handles stay alive until the last reader drops.
pub struct EntryReader {
    archive: Arc<Archive>,
    header: Vec<u8>,
    offset: u64,
    len: u64,
    position: u64,
}
impl Read for EntryReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = (self.len.saturating_sub(self.position)).min(out.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let mut done = 0;
        if self.position < self.header.len() as u64 {
            let first = count.min(self.header.len() - self.position as usize);
            out[..first].copy_from_slice(
                &self.header[self.position as usize..self.position as usize + first],
            );
            self.position += first as u64;
            done = first;
        }
        if done < count {
            let offset = self
                .offset
                .checked_add(self.position - self.header.len() as u64)
                .ok_or_else(|| std::io::Error::other("entry offset overflow"))?;
            match self.archive.file.read_at(offset, &mut out[done..count]) {
                Ok(0) if done == 0 => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "truncated GPK entry",
                    ));
                }
                Ok(n) => {
                    self.position += n as u64;
                    done += n;
                }
                // Return the header already delivered; retry the payload on the
                // next read rather than losing bytes after a partial result.
                Err(_) if done > 0 => return Ok(done),
                Err(err) => return Err(err),
            }
        }
        Ok(done)
    }
}
impl Seek for EntryReader {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let target = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
        };
        if !(0..=i128::from(self.len)).contains(&target) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek outside GPK entry",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

impl PackFile {
    fn single(mut file: File, path: &Path) -> std::io::Result<Self> {
        let len = file_length(path)?;
        let position = file.stream_position()?;
        Ok(Self {
            files: vec![PackPart::new(file, path, len, position)?],
            part_size: len,
            len,
            cursor: 0,
        })
    }

    fn open(path: &Path) -> std::io::Result<Self> {
        if path.is_file() {
            return Self::single(File::open(path)?, path);
        }

        let first = PathBuf::from(format!("{}.part000", path.display()));
        if !first.is_file() {
            if PathBuf::from(format!("{}.parts", path.display())).is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "GPK parts manifest exists but {} is missing",
                        first.display()
                    ),
                ));
            }
            return Self::single(File::open(path)?, path);
        }
        let manifest = PathBuf::from(format!("{}.parts", path.display()));
        let manifest_text = std::fs::read_to_string(&manifest)?;
        let mut fields = manifest_text.split_whitespace();
        let count: usize = fields.next().and_then(|s| s.parse().ok()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid GPK parts manifest",
            )
        })?;
        let part_size: u64 = fields.next().and_then(|s| s.parse().ok()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid GPK parts manifest",
            )
        })?;
        let expected_len: u64 = fields.next().and_then(|s| s.parse().ok()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid GPK parts manifest",
            )
        })?;
        let Some(max_len) = part_size.checked_mul(count as u64) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GPK parts manifest length overflow",
            ));
        };
        let Some(min_len) = part_size.checked_mul(count.saturating_sub(1) as u64) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GPK parts manifest length overflow",
            ));
        };
        if count == 0
            || part_size == 0
            || fields.next().is_some()
            || expected_len <= min_len
            || expected_len > max_len
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid GPK parts manifest",
            ));
        }
        let mut files = Vec::new();
        let mut len = 0u64;
        for index in 0..count {
            let part = PathBuf::from(format!("{}.part{index:03}", path.display()));
            let file = File::open(&part)?;
            let size = file_length(&part)?;
            let expected_part_len = if index + 1 == count {
                expected_len - part_size * (count as u64 - 1)
            } else {
                part_size
            };
            if size == 0 || size != expected_part_len {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid GPK part size at {}", part.display()),
                ));
            }
            len = len
                .checked_add(size)
                .ok_or_else(|| std::io::Error::other("GPK part length overflow"))?;
            files.push(PackPart::new(file, &part, size, 0)?);
            if size < part_size {
                break;
            }
        }
        if files.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no GPK parts found",
            ));
        }
        if len != expected_len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GPK parts do not match manifest length",
            ));
        }
        Ok(Self {
            files,
            part_size,
            len,
            cursor: 0,
        })
    }
}

impl PackFile {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.len || out.is_empty() {
            return Ok(0);
        }
        let index = (offset / self.part_size) as usize;
        let local = offset % self.part_size;
        let available = self.files[index].len.saturating_sub(local);
        // Short bounded operations allow cancellation and fair interleaving
        // even when a frontend has only the mutex/seek fallback.
        let count = (out.len() as u64).min(available).min(256 * 1024) as usize;
        self.files[index].read_at(local, &mut out[..count])
    }
    fn read_exact_at(&self, mut offset: u64, mut out: &mut [u8]) -> std::io::Result<()> {
        while !out.is_empty() {
            match self.read_at(offset, out) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "truncated GPK payload",
                    ));
                }
                Ok(n) => {
                    offset += n as u64;
                    out = &mut out[n..];
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}
impl Read for PackFile {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let mut done = 0;
        while done < out.len() && self.cursor < self.len {
            match self.read_at(self.cursor, &mut out[done..]) {
                Ok(0) => break,
                Ok(n) => {
                    done += n;
                    self.cursor += n as u64;
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) if done > 0 => break,
                Err(err) => return Err(err),
            }
        }
        Ok(done)
    }
}

impl Seek for PackFile {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let next = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => self.len as i128 + n as i128,
            SeekFrom::Current(n) => self.cursor as i128 + n as i128,
        };
        if !(0..=u64::MAX as i128).contains(&next) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid GPK seek",
            ));
        }
        self.cursor = next as u64;
        Ok(self.cursor)
    }
}

/// GPK records the exact output length. Inflate into one fixed allocation
/// rather than repeatedly growing/copying a Vec on the fragmented Vita heap.
/// A stream exceeding its declared length fails without growing the buffer.
fn inflate_exact(raw: &[u8], want: usize, what: &str) -> Result<Vec<u8>, Error> {
    let mut out = vec![0; want];
    let got = miniz_oxide::inflate::decompress_slice_iter_to_slice(
        &mut out,
        std::iter::once(raw),
        true,
        false,
    )
    .map_err(|status| Error::Inflate {
        what: what.to_string(),
        // An error need not keep a potentially multi-megabyte partial asset alive.
        source: miniz_oxide::inflate::DecompressError {
            status,
            output: Vec::new(),
        },
    })?;
    if got != want {
        return Err(Error::SizeMismatch {
            what: what.to_string(),
            got,
            want,
        });
    }
    Ok(out)
}

fn parse_index(path: &Path, raw: &[u8]) -> Result<Vec<Entry>, Error> {
    if raw.len() < 4 {
        return Err(Error::TruncatedIndex(path.to_path_buf()));
    }
    let want = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let index = inflate_exact(&raw[4..], want, &format!("{} index", path.display()))?;

    let mut entries = Vec::new();
    let mut c = Cursor::new(&index, path);
    // A zero-length name terminates the index; trailing padding after it is normal.
    while c.remaining() >= 2 {
        let name_units = c.u16()? as usize;
        if name_units == 0 {
            break;
        }
        let name_bytes = c.take(name_units * 2)?;
        let units: Vec<u16> = name_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes(*p))
            .collect();
        let name = String::from_utf16(&units)
            .map_err(|_| Error::BadName(path.to_path_buf()))?
            .replace('\\', "/");

        c.take(6)?; // reserved; zero in every retail pack observed
        let offset = u64::from(c.u32()?);
        let size = c.u32()?;
        let method = c.u32()?;
        let unpacked_size = c.u32()?;
        let header_len = c.u8()? as usize;
        let header = c.take(header_len)?.to_vec();

        entries.push(Entry {
            name,
            offset,
            size,
            unpacked_size,
            header,
            method,
        });
    }
    Ok(entries)
}

/// Bounds-checked forward reader over the inflated index.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
    path: &'a Path,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8], path: &'a Path) -> Self {
        Cursor { data, pos: 0, path }
    }
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let s = self
            .data
            .get(self.pos..self.pos + n)
            .ok_or_else(|| Error::TruncatedIndex(self.path.to_path_buf()))?;
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn key_accepts_both_resource_layouts() {
        let sixteen = [0xABu8; 16];
        assert_eq!(Key::from_resource(&sixteen).unwrap(), Key(sixteen));

        let mut twenty = vec![0x00, 0x01, 0x02, 0x03];
        twenty.extend_from_slice(&sixteen);
        assert_eq!(Key::from_resource(&twenty).unwrap(), Key(sixteen));

        assert!(matches!(
            Key::from_resource(&[0u8; 8]),
            Err(Error::BadKeyLength(8))
        ));
        assert!(Key::from_bytes([0; 16]).is_zero());
        assert!(!Key::from_bytes(sixteen).is_zero());
    }

    #[test]
    fn decrypt_is_its_own_inverse() {
        let key = Key([0x5A; 16]);
        let original = b"STKFile0PIDX and then some payload".to_vec();
        let mut buf = original.clone();
        key.decrypt(&mut buf);
        assert_ne!(buf, original);
        key.decrypt(&mut buf);
        assert_eq!(buf, original);
    }

    /// The inline header is carved out of the compressed stream, not duplicated
    /// alongside it. Getting this backwards is the bug in every ported GARbro
    /// extractor we have seen.
    #[test]
    fn stored_len_excludes_inline_header() {
        let entry = Entry {
            name: "x".into(),
            offset: 0,
            size: 70,
            unpacked_size: 83,
            header: vec![0u8; 8],
            method: METHOD_DEFLATE,
        };
        assert_eq!(entry.stored_len(), 62);
        assert!(entry.is_compressed());
    }

    #[test]
    fn fixed_inflate_checks_length_checksum_and_truncation() {
        for plain in [Vec::new(), b"small script".to_vec(), vec![42; 1024 * 1024]] {
            let zipped = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
            assert_eq!(inflate_exact(&zipped, plain.len(), "test").unwrap(), plain);
            assert!(inflate_exact(&zipped, plain.len() + 1, "test").is_err());
            if !plain.is_empty() {
                assert!(inflate_exact(&zipped, plain.len() - 1, "test").is_err());
            }
            assert!(inflate_exact(&zipped[..zipped.len() - 2], plain.len(), "test").is_err());
            let mut corrupt = zipped;
            *corrupt.last_mut().unwrap() ^= 1;
            assert!(inflate_exact(&corrupt, plain.len(), "test").is_err());
        }
    }

    #[test]
    fn segmented_pack_reads_and_seeks_across_parts() {
        let root = std::env::temp_dir().join(format!("days-gpk-parts-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let pack = root.join("test.GPK");
        for (index, bytes) in [b"abcde".as_slice(), b"fghij", b"klm"].iter().enumerate() {
            let mut file = File::create(format!("{}.part{index:03}", pack.display())).unwrap();
            file.write_all(bytes).unwrap();
        }
        std::fs::write(format!("{}.parts", pack.display()), "3 5 13\n").unwrap();
        let mut file = PackFile::open(&pack).unwrap();
        file.seek(SeekFrom::Start(3)).unwrap();
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"defghijk");
        file.seek(SeekFrom::End(-3)).unwrap();
        assert_eq!(file.stream_position().unwrap(), 10);
        // Revisit already-read parts and interleave partial reads with seeks.
        for (at, want) in [(1, b"bcd"), (9, b"jkl"), (0, b"abc"), (10, b"klm")] {
            file.seek(SeekFrom::Start(at)).unwrap();
            let mut got = [0; 3];
            file.read_exact(&mut got).unwrap();
            assert_eq!(&got, want);
        }
        file.seek(SeekFrom::End(4)).unwrap();
        assert_eq!(file.read(&mut bytes).unwrap(), 0);
        file.seek(SeekFrom::Start(5)).unwrap();
        assert_eq!(file.read(&mut bytes[..2]).unwrap(), 2);
        assert_eq!(&bytes[..2], b"fg");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn complete_archive_takes_precedence_over_existing_split_sidecars() {
        let root = std::env::temp_dir().join(format!("days-gpk-whole-pack-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let pack = root.join("test.GPK");
        std::fs::write(&pack, b"complete archive").unwrap();
        std::fs::write(format!("{}.part000", pack.display()), b"old split data").unwrap();
        std::fs::write(format!("{}.parts", pack.display()), "1 14 14").unwrap();

        let mut file = PackFile::open(&pack).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"complete archive");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn positioned_reads_keep_offsets_above_two_gib_and_retry_short_reads() {
        struct Pattern;
        impl ReadAt for Pattern {
            fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
                let count = out.len().min(3);
                for (i, byte) in out[..count].iter_mut().enumerate() {
                    *byte = ((offset + i as u64) % 251) as u8;
                }
                Ok(count)
            }
        }
        let path = std::env::temp_dir().join(format!("days-gpk-offsets-{}", std::process::id()));
        std::fs::write(&path, []).unwrap();
        let file = PackFile {
            files: vec![PackPart {
                io: None,
                reader: Some(Box::new(Pattern)),
                len: 4 * 1024 * 1024 * 1024,
            }],
            part_size: 4 * 1024 * 1024 * 1024,
            len: 4 * 1024 * 1024 * 1024,
            cursor: 0,
        };
        let offset = 3 * 1024 * 1024 * 1024 + 71;
        let mut got = [0; 29];
        file.read_exact_at(offset, &mut got).unwrap();
        for (i, byte) in got.into_iter().enumerate() {
            assert_eq!(byte, ((offset + i as u64) % 251) as u8);
        }
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_reader_releases_the_duplicate_seekable_file_handle() {
        struct Pattern;
        impl ReadAt for Pattern {
            fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
                let count = out.len().min(3);
                for (index, byte) in out[..count].iter_mut().enumerate() {
                    *byte = (offset + index as u64) as u8;
                }
                Ok(count)
            }
        }

        let path =
            std::env::temp_dir().join(format!("days-gpk-native-reader-{}", std::process::id()));
        std::fs::write(&path, b"unused duplicate handle").unwrap();
        let part = PackPart::with_reader(File::open(&path).unwrap(), 8, 0, Some(Box::new(Pattern)));
        assert!(part.io.is_none());
        let mut bytes = [0; 5];
        assert_eq!(part.read_at(4, &mut bytes).unwrap(), 3);
        assert_eq!(&bytes[..3], &[4, 5, 6]);
        drop(part);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn independent_entry_cursors_preserve_inline_headers_and_part_boundaries() {
        let root = std::env::temp_dir().join(format!("days-gpk-cursors-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("test.GPK");
        std::fs::write(format!("{}.part000", path.display()), b"abcde").unwrap();
        std::fs::write(format!("{}.part001", path.display()), b"fghij").unwrap();
        std::fs::write(format!("{}.parts", path.display()), "2 5 10").unwrap();
        let archive = Arc::new(Archive {
            path: path.clone(),
            file: PackFile::open(&path).unwrap(),
            entries: Vec::new(),
            by_name: HashMap::new(),
        });
        let entry = Entry {
            name: "test.wmv".into(),
            offset: 3,
            size: 9,
            unpacked_size: 0,
            header: b"XY".to_vec(),
            method: 0,
        };
        let mut first = archive.reader(&entry).unwrap();
        let mut second = archive.reader(&entry).unwrap();
        let worker = std::thread::spawn(move || {
            let mut got = Vec::new();
            second.read_to_end(&mut got).unwrap();
            got
        });
        first.seek(SeekFrom::Start(1)).unwrap();
        let mut got = [0; 6];
        first.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"Ydefgh");
        assert_eq!(worker.join().unwrap(), b"XYdefghij");
        assert_eq!(archive.read(&entry).unwrap(), b"XYdefghij");
        first.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(first.read(&mut got).unwrap(), 0);
        assert!(first.seek(SeekFrom::End(1)).is_err());
        let bad = Entry { size: 10, ..entry };
        let mut broken = archive.reader(&bad).unwrap();
        assert!(broken.read_to_end(&mut Vec::new()).is_err());
        drop(first);
        drop(broken);
        drop(archive);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn segmented_pack_rejects_a_missing_or_wrong_sized_part() {
        let root = std::env::temp_dir().join(format!("days-gpk-bad-parts-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let pack = root.join("test.GPK");
        std::fs::write(format!("{}.part000", pack.display()), b"abc").unwrap();
        std::fs::write(format!("{}.parts", pack.display()), "2 3 6\n").unwrap();
        assert!(PackFile::open(&pack).is_err());
        let missing_first = root.join("missing.GPK");
        std::fs::write(format!("{}.parts", missing_first.display()), "1 3 3\n").unwrap();
        assert!(PackFile::open(&missing_first).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn real_segmented_pack_matches_the_original_across_boundaries() {
        let Ok(original) = std::env::var("DAYS_GPK_VERIFY_SEGMENTS") else {
            return;
        };
        let original = PathBuf::from(original);
        let mut joined = PackFile::open(&original).unwrap();
        let mut plain = File::open(&original).unwrap();
        let mut a = vec![0; 128 * 1024];
        let mut b = vec![0; 128 * 1024];
        loop {
            let na = joined.read(&mut a).unwrap();
            let nb = plain.read(&mut b).unwrap();
            assert_eq!(na, nb);
            assert_eq!(&a[..na], &b[..nb]);
            if na == 0 {
                break;
            }
        }
        let end = joined.seek(SeekFrom::End(-64)).unwrap();
        let mut tail = [0; 64];
        joined.read_exact(&mut tail).unwrap();
        plain.seek(SeekFrom::Start(end)).unwrap();
        let mut expected = [0; 64];
        plain.read_exact(&mut expected).unwrap();
        assert_eq!(tail, expected);
        if let Ok(executable) = std::env::var("DAYS_GPK_VERIFY_EXE") {
            let key = Key::from_executable(Path::new(&executable)).unwrap();
            let archive = Archive::open(&original, &key).unwrap();
            assert!(!archive.entries().is_empty());
            let entry = &archive.entries()[0];
            let bytes = archive.read(entry).unwrap();
            assert_eq!(bytes.len() as u64, entry.decoded_len());
        }
    }
}

/// On-device GPK maintenance with verification and transactional output.
pub mod maintenance;
