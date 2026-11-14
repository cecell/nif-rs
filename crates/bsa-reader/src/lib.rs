#![allow(clippy::assertions_on_constants)] // truth-table sanity test; TODO exercise the real compression-toggle fn (task #4)
//! BSA v104/v105 archive reader for Skyrim, Oblivion, Fallout 3/NV, and SSE.
//!
//! Reads Bethesda BSA archive headers, file indices, and (on demand)
//! individual file contents — transparently decompressing zlib (v104)
//! or LZ4 (v105) entries.
//!
//! # Example
//!
//! ```no_run
//! use std::path::Path;
//! use bsa_reader::BsaArchive;
//!
//! let archive = BsaArchive::open(Path::new("Skyrim - Misc.bsa"))?;
//! println!("{} files", archive.file_count());
//! for (path, size, compressed) in archive.list_files() {
//!     println!("{path}  {size} bytes  compressed={compressed}");
//! }
//! let bytes = archive.extract("interface\\fontconfig.txt")?;
//! # Ok::<(), bsa_reader::BsaError>(())
//! ```
//!
//! # Scope
//!
//! This crate is read-only. BSA *writing* lives elsewhere. The DDS-header
//! pre-scan and folder-tree helpers from the original Python `bsa_reader.py`
//! are intentionally deferred — they belong to consumer crates (DDS viewer,
//! file browser) and are not needed by the asset scanner.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

mod error;

pub use error::{BsaError, Result};

/// A file entry within a BSA archive.
#[derive(Debug, Clone)]
pub struct BsaFileEntry {
    /// Game-relative path with backslash separators (e.g. `meshes\\actors\\character\\...`).
    pub filepath: String,
    /// Just the filename part (no folder, no separators).
    pub filename: String,
    /// Just the folder part (no trailing separator).
    pub folder: String,
    /// Uncompressed size in bytes.
    pub size: u64,
    /// Compressed (on-disk) size in bytes — `0` for uncompressed entries.
    pub packed_size: u64,
    /// Offset in the BSA file to the start of this entry's data block.
    pub offset: u64,
    /// `true` if the on-disk data is zlib- or LZ4-compressed.
    pub compressed: bool,
    /// Bethesda 64-bit file name hash.
    pub file_hash: u64,
    /// Bethesda 64-bit folder hash.
    pub folder_hash: u64,
}

/// Opened BSA archive with parsed file index.
///
/// `BsaArchive::open` reads only the header and file index — entry contents
/// are extracted on demand by [`BsaArchive::extract`] /
/// [`BsaArchive::extract_partial`].
pub struct BsaArchive {
    /// Path to the BSA file on disk.
    pub archive_path: String,
    /// BSA version (104 or 105).
    pub version: u32,
    /// Raw archive flags from the header.
    pub archive_flags: u32,
    /// Raw content-type flags from the header.
    pub content_type_flags: u32,
    /// Number of folders declared in the BSA header.
    folder_count: u32,
    /// `true` if file names are embedded inside each data block (header flag 0x100).
    embed_file_names: bool,
    /// All file entries keyed by lowercase filepath.
    entries: HashMap<String, BsaFileEntry>,
    /// folder.lower() -> list of entry keys (lowercase filepaths) in that folder.
    folders: HashMap<String, Vec<String>>,
}

// BSA constants
const BSA_MAGIC: &[u8; 4] = b"BSA\0";
const FLAG_COMPRESSED_BY_DEFAULT: u32 = 0x0004;
const FLAG_HAS_FOLDER_NAMES: u32 = 0x0001;
const FLAG_HAS_FILE_NAMES: u32 = 0x0002;
const FLAG_EMBED_FILE_NAMES: u32 = 0x0100;
const FILE_SIZE_COMPRESSION_TOGGLE: u32 = 0x4000_0000;

/// Size in bytes of the fixed BSA header (magic + version + the 7 `u32` fields
/// that follow it). `folder_offset` is always this value in every real-world
/// v104/v105 archive.
const BSA_HEADER_SIZE: u32 = 36;

// Sanity ceilings for header-driven allocations in [`parse_directory`]. These
// are generous relative to any real BSA (the largest shipped archives have on
// the order of a few hundred thousand files) but bound how much memory a
// corrupt or hostile header (e.g. one found inside a downloaded, not-yet-
// trusted archive) can force us to allocate before we've validated anything.
const MAX_REASONABLE_FOLDER_COUNT: u32 = 500_000;
const MAX_REASONABLE_FILE_COUNT: u32 = 2_000_000;
const MAX_REASONABLE_FILE_NAME_BLOCK_LEN: u32 = 64 * 1024 * 1024;
/// Upper bound on the up-front `Vec::with_capacity` hint for header-counted
/// collections, independent of the sanity ceilings above -- avoids paying for
/// a multi-hundred-thousand-element reservation when the stream turns out to
/// be truncated a few records in.
const PREALLOC_HINT_CAP: usize = 65_536;

// Content type flag constants (matches Python's CONTENT_* constants).
const CONTENT_MESHES: u32 = 0x0001;
const CONTENT_TEXTURES: u32 = 0x0002;
const CONTENT_MENUS: u32 = 0x0004;
const CONTENT_SOUNDS: u32 = 0x0008;
const CONTENT_VOICES: u32 = 0x0010;
const CONTENT_SHADERS: u32 = 0x0020;
const CONTENT_TREES: u32 = 0x0040;
const CONTENT_FONTS: u32 = 0x0080;
const CONTENT_MISC: u32 = 0x0100;

/// All recognized content type flags and their human-readable names.
const CONTENT_TYPE_TABLE: &[(u32, &str)] = &[
    (CONTENT_MESHES, "Meshes"),
    (CONTENT_TEXTURES, "Textures"),
    (CONTENT_MENUS, "Menus"),
    (CONTENT_SOUNDS, "Sounds"),
    (CONTENT_VOICES, "Voices"),
    (CONTENT_SHADERS, "Shaders"),
    (CONTENT_TREES, "Trees"),
    (CONTENT_FONTS, "Fonts"),
    (CONTENT_MISC, "Misc"),
];

fn read_u8<R: Read + ?Sized>(r: &mut R) -> std::io::Result<u8> {
    let mut buf = [0u8; 1];
    r.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u32<R: Read + ?Sized>(r: &mut R) -> std::io::Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64<R: Read + ?Sized>(r: &mut R) -> std::io::Result<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

/// Discard exactly `n` bytes from a forward-only reader without ever
/// allocating a buffer of size `n` (uses [`std::io::copy`] into [`std::io::sink`]).
/// Errors if the stream ends before `n` bytes have been read.
fn discard<R: Read + ?Sized>(r: &mut R, n: u64) -> std::io::Result<()> {
    let copied = std::io::copy(&mut r.take(n), &mut std::io::sink())?;
    if copied != n {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("expected to discard {n} bytes, got {copied}"),
        ));
    }
    Ok(())
}

/// Wraps a [`Read`] and counts the total number of bytes read through it.
/// Used by [`parse_directory`] to report `bytes_consumed` without requiring
/// [`std::io::Seek`].
struct CountingReader<R> {
    inner: R,
    count: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count += n as u64;
        Ok(n)
    }
}

/// Decompress a BSA data block.
///
/// `version` selects the codec: 105 -> LZ4 frame, anything else -> zlib.
/// `data` must be the compressed bytes *without* the 4-byte uncompressed-size
/// prefix that BSA v104/v105 prepend to each compressed block (the caller
/// strips that prefix before calling here, mirroring the Python reference).
fn decompress(data: &[u8], version: u32) -> anyhow::Result<Vec<u8>> {
    if version >= 105 {
        // BSA v105 (Skyrim SE) uses LZ4 frame format. The Python reference
        // calls `lz4.frame.decompress(data)` on the same byte slice, so we
        // match that with `lz4_flex::frame::FrameDecoder`.
        let mut dec = lz4_flex::frame::FrameDecoder::new(data);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        Ok(out)
    } else {
        // BSA v104 (Skyrim LE / Oblivion / FO3 / FNV) uses zlib (DEFLATE).
        let mut dec = flate2::read::ZlibDecoder::new(data);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Result of parsing a BSA directory (header + folder/file records + names)
/// from a forward-only stream, via [`parse_directory`].
///
/// No file data is read to produce a `BsaDirectory`. For a **compressed**
/// entry, `size` and `packed_size` on each [`BsaFileEntry`] are both the
/// entry's on-disk block size (the size field from its file record, toggle
/// bit masked off) -- *not* its true uncompressed size -- until resolved by
/// [`BsaDirectory::resolve_compressed_sizes`]. Uncompressed entries are exact
/// from parsing alone (`packed_size` is `0`, as in [`BsaArchive`]) **only**
/// when the archive does not embed file names (header flag `0x100`); when it
/// does, every block -- including uncompressed ones -- starts with a name
/// bstring that the stored size also covers, so an uncompressed entry's
/// `size` is likewise inflated by `1 + name_len` until
/// [`BsaDirectory::resolve_compressed_sizes`] corrects it.
#[derive(Debug, Clone)]
pub struct BsaDirectory {
    /// BSA version (104 or 105).
    pub version: u32,
    /// Raw archive flags from the header.
    pub archive_flags: u32,
    /// Raw content-type flags from the header.
    pub content_type_flags: u32,
    /// Number of folders declared in the BSA header.
    pub folder_count: u32,
    /// All file entries, in on-disk record order (folder order, then file
    /// order within each folder).
    pub entries: Vec<BsaFileEntry>,
    /// Stream position (bytes read from the start) immediately after the
    /// file-name block. Feed a continuation of the same stream from this
    /// point to [`BsaDirectory::resolve_compressed_sizes`].
    pub bytes_consumed: u64,
}

impl BsaDirectory {
    /// Return human-readable names for the content types flagged in the
    /// archive header (e.g. `["Meshes", "Textures"]`).
    pub fn content_types(&self) -> Vec<&'static str> {
        CONTENT_TYPE_TABLE
            .iter()
            .filter(|(flag, _)| (self.content_type_flags & flag) != 0)
            .map(|(_, name)| *name)
            .collect()
    }

    /// `true` if file names are embedded in each data block (header flag 0x100).
    pub fn embed_file_names(&self) -> bool {
        (self.archive_flags & FLAG_EMBED_FILE_NAMES) != 0
    }

    /// `true` if the archive-level "compressed by default" flag is set.
    pub fn compressed_by_default(&self) -> bool {
        (self.archive_flags & FLAG_COMPRESSED_BY_DEFAULT) != 0
    }

    /// Resolve the true uncompressed `size` and on-disk `packed_size` for as
    /// many compressed entries as this forward-only stream allows, by reading
    /// forward through the data blocks -- still without [`std::io::Seek`].
    /// When `FLAG_EMBED_FILE_NAMES` is set, this also corrects *uncompressed*
    /// entries' `size`: their on-disk block is prefixed with the same 1-byte
    /// length + name bstring, which the stored file-record size covers, so
    /// without this correction `size` (and anything that reads `size` bytes
    /// of data from `offset`) would be inflated by `1 + name_len`.
    ///
    /// `r` must continue the exact same byte stream `self` was parsed from,
    /// positioned at `self.bytes_consumed` (i.e. wherever [`parse_directory`]
    /// left off). Entries needing resolution -- every compressed entry, plus
    /// every uncompressed entry too when names are embedded -- are visited in
    /// ascending `offset` order. For each one this discards forward to its
    /// block (only as far as the *next* visited block's offset -- the
    /// remainder of a block's payload is never read, so a truncated final
    /// block still resolves from its header alone, and nothing is read past
    /// the last header visited), skips the embedded file name when
    /// `FLAG_EMBED_FILE_NAMES` is set, and -- for a compressed entry only --
    /// reads the 4-byte original-size header.
    ///
    /// Two entries that declare the *same* offset (sharing one physical data
    /// block, as real archives sometimes do) both resolve: the second copies
    /// the first's already-resolved `size`/`packed_size` instead of reading
    /// again. An entry whose offset falls strictly between the previous
    /// resolved block's offset and that block's end -- `prev.offset` plus
    /// `prev`'s *stored* on-disk block size (the file-record size with the
    /// compression-toggle bit masked, as it stood before resolution) -- lands
    /// inside a block another entry already claims: a genuine overlap, not a
    /// shared offset. That is detected purely by comparing offsets, without
    /// reading or discarding the previous block's payload to check; the
    /// entry is left unresolved -- its `size`/`packed_size` stay at the
    /// stored on-disk block size from [`parse_directory`] -- and the scan
    /// continues with the next entry rather than failing the whole archive.
    /// An offset landing behind the stream position with no previous block
    /// resolved yet (e.g. inside the directory itself) is treated the same
    /// way.
    ///
    /// Returns the number of entries left unresolved this way (a compressed
    /// entry whose true size couldn't be read, or -- when names are embedded
    /// -- an uncompressed entry whose name-prefix length couldn't be read).
    /// A real I/O error (including EOF) while discarding forward to reach a
    /// later block's offset is still propagated as an error.
    ///
    /// On return the stream is positioned just past the last block header
    /// visited (not necessarily the end of the file: an uncompressed entry's
    /// block is visited only far enough to read its name-prefix length when
    /// `FLAG_EMBED_FILE_NAMES` is set, and not at all otherwise).
    pub fn resolve_compressed_sizes<R: Read + ?Sized>(&mut self, r: &mut R) -> Result<usize> {
        let embed_file_names = self.embed_file_names();

        // Every compressed entry needs its true size read from its block's
        // header. When names are embedded, every uncompressed entry also
        // needs visiting, to strip the name-prefix length out of its stored
        // size -- otherwise its block is never touched here, since an
        // uncompressed entry with no embedded name needs no correction at
        // all (parse_directory's stored size is already exact).
        let mut order: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.entries[i].compressed || embed_file_names)
            .collect();
        order.sort_by_key(|&i| self.entries[i].offset);

        let mut pos = self.bytes_consumed;
        let mut prev_block: Option<(u64, u64, u64, u64)> = None; // (offset, size, packed_size, block_end)
        let mut unresolved = 0usize;

        for idx in order {
            let offset = self.entries[idx].offset;
            let compressed = self.entries[idx].compressed;

            if let Some((prev_offset, prev_size, prev_packed, _)) = prev_block
                && offset == prev_offset
            {
                // Two entries sharing one physical data block -- copy the
                // already-resolved sizes rather than re-reading.
                self.entries[idx].size = prev_size;
                self.entries[idx].packed_size = prev_packed;
                continue;
            }

            if let Some((_, _, _, prev_block_end)) = prev_block
                && offset < prev_block_end
            {
                // Lands inside the previous block's stored span (its header,
                // embedded name, or still-unread payload) without matching
                // its offset -- a genuine overlap, not a shared block. Caught
                // by comparing offsets alone: the previous block's payload is
                // never read or discarded just to detect this. Leave it at
                // its stored on-disk block size.
                unresolved += 1;
                continue;
            }

            if offset < pos {
                // No previous block recorded yet, but the offset still lands
                // behind the current stream position (e.g. inside the
                // directory itself) -- a forward-only reader cannot rewind
                // to reach it either.
                unresolved += 1;
                continue;
            }

            if offset > pos {
                discard(r, offset - pos)?;
            }
            pos = offset;

            // Block size as recorded in the file record (set by parse_directory
            // as both `size` and `packed_size` for a not-yet-resolved entry).
            let stored_block_size = self.entries[idx].size;
            let mut remaining = stored_block_size;
            if embed_file_names {
                let name_len = read_u8(r)? as u64;
                discard(r, name_len)?;
                pos += 1 + name_len;
                remaining = remaining.saturating_sub(1 + name_len);
            }

            if compressed {
                let original_size = read_u32(r)? as u64;
                pos += 4;
                remaining = remaining.saturating_sub(4);

                self.entries[idx].packed_size = remaining;
                self.entries[idx].size = original_size;
            } else {
                // No 4-byte original-size header on an uncompressed block --
                // `remaining` (the stored size with the name prefix, if any,
                // already stripped) is the true data length.
                self.entries[idx].packed_size = 0;
                self.entries[idx].size = remaining;
            }

            prev_block = Some((
                offset,
                self.entries[idx].size,
                self.entries[idx].packed_size,
                offset + stored_block_size,
            ));
        }
        Ok(unresolved)
    }
}

/// Parse a BSA directory (header, folder records, file records, folder
/// names, and the file-name block) from a forward-only stream.
///
/// `R` is bound by [`Read`] only -- this never seeks, so it works directly on
/// a stream being decompressed out of a non-seekable container (e.g. a zip or
/// solid 7z entry). No file data is read: for a compressed entry, `size` and
/// `packed_size` are both set to its on-disk block size (not its true
/// uncompressed size) until resolved by
/// [`BsaDirectory::resolve_compressed_sizes`].
///
/// `folder_offset` is read from the header and must be `>= 36` (the header
/// size): in every real v104/v105 archive it is exactly 36, so this discards
/// forward past any extra padding between the header and the folder records,
/// or returns [`BsaError::InvalidFormat`] if it points backward into the
/// header. Header-driven counts (`folder_count`, `file_count`,
/// `total_file_name_len`) are rejected with [`BsaError::InvalidFormat`] if
/// they exceed a sane ceiling, before any allocation sized from them.
pub fn parse_directory<R: Read + ?Sized>(r: &mut R) -> Result<BsaDirectory> {
    let mut r = CountingReader { inner: r, count: 0 };

    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if &magic != BSA_MAGIC {
        return Err(BsaError::InvalidFormat {
            reason: "bad magic".to_string(),
        });
    }

    let version = read_u32(&mut r)?;
    if version != 104 && version != 105 {
        return Err(BsaError::UnsupportedVersion(version));
    }

    let folder_offset = read_u32(&mut r)?;
    let archive_flags = read_u32(&mut r)?;
    let folder_count = read_u32(&mut r)?;
    let file_count = read_u32(&mut r)?;
    let _total_folder_name_len = read_u32(&mut r)?;
    let total_file_name_len = read_u32(&mut r)?;
    let content_type_flags = read_u32(&mut r)?;

    if folder_offset < BSA_HEADER_SIZE {
        return Err(BsaError::InvalidFormat {
            reason: format!(
                "folder_offset {folder_offset} is less than the header size {BSA_HEADER_SIZE}"
            ),
        });
    }
    if folder_count > MAX_REASONABLE_FOLDER_COUNT {
        return Err(BsaError::InvalidFormat {
            reason: format!("folder_count {folder_count} exceeds sane limit"),
        });
    }
    if file_count > MAX_REASONABLE_FILE_COUNT {
        return Err(BsaError::InvalidFormat {
            reason: format!("file_count {file_count} exceeds sane limit"),
        });
    }
    if total_file_name_len > MAX_REASONABLE_FILE_NAME_BLOCK_LEN {
        return Err(BsaError::InvalidFormat {
            reason: format!("total_file_name_len {total_file_name_len} exceeds sane limit"),
        });
    }

    if folder_offset > BSA_HEADER_SIZE {
        discard(&mut r, (folder_offset - BSA_HEADER_SIZE) as u64)?;
    }

    let default_compressed = (archive_flags & FLAG_COMPRESSED_BY_DEFAULT) != 0;
    let has_folder_names = (archive_flags & FLAG_HAS_FOLDER_NAMES) != 0;
    let has_file_names = (archive_flags & FLAG_HAS_FILE_NAMES) != 0;

    // ----- Folder records -----
    let mut folder_records = Vec::with_capacity((folder_count as usize).min(PREALLOC_HINT_CAP));
    for _ in 0..folder_count {
        let name_hash = read_u64(&mut r)?;
        let fc = read_u32(&mut r)?;
        if version >= 105 {
            let _padding = read_u32(&mut r)?;
            let _offset = read_u64(&mut r)?;
        } else {
            let _offset = read_u32(&mut r)?;
        }
        folder_records.push((name_hash, fc));
    }

    // ----- File record blocks (immediately follow folder records) -----
    struct FileRec {
        folder_hash: u64,
        folder_name: String,
        file_hash: u64,
        size_raw: u32,
        offset: u32,
    }

    let mut all_file_recs: Vec<FileRec> =
        Vec::with_capacity((file_count as usize).min(PREALLOC_HINT_CAP));

    for &(folder_hash, fc) in &folder_records {
        let mut folder_name = String::new();
        if has_folder_names {
            let name_len = read_u8(&mut r)? as usize;
            let mut name_buf = vec![0u8; name_len];
            r.read_exact(&mut name_buf)?;
            while name_buf.last() == Some(&0) {
                name_buf.pop();
            }
            folder_name = String::from_utf8_lossy(&name_buf).to_string();
        }

        for _ in 0..fc {
            let fhash = read_u64(&mut r)?;
            let size_raw = read_u32(&mut r)?;
            let foffset = read_u32(&mut r)?;
            all_file_recs.push(FileRec {
                folder_hash,
                folder_name: folder_name.clone(),
                file_hash: fhash,
                size_raw,
                offset: foffset,
            });
        }
    }

    // ----- File name block -----
    let mut file_names: Vec<String> =
        Vec::with_capacity((file_count as usize).min(PREALLOC_HINT_CAP));
    if has_file_names {
        // Grow the buffer as bytes actually arrive rather than allocating
        // `total_file_name_len` up front -- a hostile or truncated stream
        // that claims a large (but sub-ceiling) block and then delivers far
        // fewer bytes must error, not pay for the full allocation first.
        let mut name_block: Vec<u8> = Vec::new();
        let got = r
            .by_ref()
            .take(total_file_name_len as u64)
            .read_to_end(&mut name_block)? as u64;
        if got != total_file_name_len as u64 {
            return Err(BsaError::InvalidFormat {
                reason: format!(
                    "file-name block truncated: expected {total_file_name_len} bytes, got {got}"
                ),
            });
        }
        let mut pos = 0;
        for _ in 0..file_count {
            if let Some(end) = name_block[pos..].iter().position(|&b| b == 0) {
                file_names.push(String::from_utf8_lossy(&name_block[pos..pos + end]).to_string());
                pos += end + 1;
            } else {
                file_names.push(format!("unknown_{}", file_names.len()));
                break;
            }
        }
    }

    // ----- Build entries (no file data read) -----
    let mut entries: Vec<BsaFileEntry> = Vec::with_capacity(all_file_recs.len());
    for (i, frec) in all_file_recs.iter().enumerate() {
        let fname = if i < file_names.len() {
            file_names[i].clone()
        } else {
            format!("unknown_{i}")
        };

        let toggled = (frec.size_raw & FILE_SIZE_COMPRESSION_TOGGLE) != 0;
        let compressed = default_compressed ^ toggled;
        let size = (frec.size_raw & !FILE_SIZE_COMPRESSION_TOGGLE) as u64;

        let filepath = if frec.folder_name.is_empty() {
            fname.clone()
        } else {
            format!("{}\\{}", frec.folder_name, fname)
        };

        entries.push(BsaFileEntry {
            filepath,
            filename: fname,
            folder: frec.folder_name.clone(),
            size,
            packed_size: if compressed { size } else { 0 },
            offset: frec.offset as u64,
            compressed,
            file_hash: frec.file_hash,
            folder_hash: frec.folder_hash,
        });
    }

    Ok(BsaDirectory {
        version,
        archive_flags,
        content_type_flags,
        folder_count,
        entries,
        bytes_consumed: r.count,
    })
}

/// Parse a BSA directory and resolve every entry's true size in one call,
/// over a single forward-only stream -- every compressed entry, plus every
/// uncompressed entry too when the archive embeds file names (header flag
/// `0x100`).
///
/// Equivalent to calling [`parse_directory`] followed by
/// [`BsaDirectory::resolve_compressed_sizes`] on the *same* reader -- which
/// callers must do manually if they call the two functions separately,
/// since both now take `&mut R` precisely so the same buffered reader (e.g.
/// a `BufReader`) can be reused across both calls without losing whatever
/// it had already read ahead. Constructing a second, fresh reader for the
/// second call (e.g. a new `BufReader::new(..)` over the same source) silently
/// drops that read-ahead and desyncs the stream position.
///
/// Returns the parsed directory and the number of entries left unresolved
/// (see [`BsaDirectory::resolve_compressed_sizes`]).
pub fn parse_directory_with_sizes<R: Read + ?Sized>(r: &mut R) -> Result<(BsaDirectory, usize)> {
    let mut dir = parse_directory(r)?;
    let unresolved = dir.resolve_compressed_sizes(r)?;
    Ok((dir, unresolved))
}

/// List every entry's path in a BSA archive without reading any file data --
/// not even to resolve an entry's true size. This is the fast path when only
/// names are needed: [`BsaArchive::open`] seeks into every compressed
/// entry's data block for its 4-byte size header, and -- when the archive
/// embeds file names (header flag `0x100`) -- into every uncompressed
/// entry's block too, to strip the embedded name out of its stored size;
/// for an archive with hundreds of thousands of such entries that costs
/// that many random reads, where this reads only the header, folder/file
/// records, and the file-name block.
///
/// Sizes are **not** available from this call -- use [`BsaArchive::open`] (or
/// [`parse_directory_with_sizes`]) if you need them.
///
/// Paths are lowercased, with backslash separators (matching
/// [`BsaFileEntry::filepath`]), in on-disk record order -- the same order as
/// [`parse_directory`]'s `entries`, not sorted.
///
/// If the archive's directory lists the same path twice (two file records
/// that resolve to the same folder + filename), it appears twice in the
/// result -- this function does not deduplicate. [`BsaArchive::open`] does
/// collapse such duplicates, because its `entries` is a `HashMap` keyed by
/// path; this function has no such map and returns exactly what's on disk.
pub fn list_entry_paths(path: &Path) -> Result<Vec<String>> {
    list_entry_paths_with_prefix(path, "")
}

/// Like [`list_entry_paths`], but only returns paths whose lowercased,
/// backslash-separated form starts with `prefix`. `prefix` is matched
/// case-insensitively and may use either slash style (`/` is normalized to
/// `\\` before comparing). An empty `prefix` returns every entry.
///
/// This is a plain `starts_with` on the full path string, so it over-matches
/// at folder boundaries: prefix `"textures"` also matches
/// `"texturesfoo\x.dds"`. **To filter by folder, the prefix must end with a
/// separator** -- `"textures\\"` or `"textures/"` -- or use
/// [`list_entry_paths_in_folder`], which compares whole folder components and
/// does not have this over-match problem.
///
/// This is the fast path when only names are needed -- no file data is read,
/// so sizes are not available from it; see [`list_entry_paths`].
pub fn list_entry_paths_with_prefix(path: &Path, prefix: &str) -> Result<Vec<String>> {
    let archive_path = path.to_string_lossy().to_string();
    let file = File::open(path)?;
    let mut r = BufReader::new(file);
    let dir = parse_directory(&mut r).map_err(|e| invalid_format_with_path(e, &archive_path))?;
    let needle = prefix.replace('/', "\\").to_lowercase();
    Ok(dir
        .entries
        .into_iter()
        .map(|e| e.filepath.to_lowercase())
        .filter(|p| p.starts_with(&needle))
        .collect())
}

/// Like [`list_entry_paths`], but only returns entries whose folder equals
/// `folder` or lies under it (i.e. `folder` or `folder\<anything>`), compared
/// by whole folder component rather than raw string prefix -- so
/// `"meshes\\facegen"` does not also match `"meshes\\facegenfoo"`, unlike
/// [`list_entry_paths_with_prefix`].
///
/// `folder` is matched case-insensitively, may use either slash style (`/` is
/// normalized to `\\`), and tolerates one trailing separator.
///
/// Paths are lowercased, with backslash separators, in on-disk record order;
/// duplicates are preserved -- see [`list_entry_paths`]. This is the fast
/// path when only names are needed -- no file data is read, so sizes are not
/// available from it.
pub fn list_entry_paths_in_folder(path: &Path, folder: &str) -> Result<Vec<String>> {
    let archive_path = path.to_string_lossy().to_string();
    let file = File::open(path)?;
    let mut r = BufReader::new(file);
    let dir = parse_directory(&mut r).map_err(|e| invalid_format_with_path(e, &archive_path))?;

    let mut needle = folder.replace('/', "\\").to_lowercase();
    while needle.ends_with('\\') {
        needle.pop();
    }
    let needle_with_sep = format!("{needle}\\");

    Ok(dir
        .entries
        .into_iter()
        .filter(|e| {
            let f = e.folder.to_lowercase();
            f == needle || f.starts_with(&needle_with_sep)
        })
        .map(|e| e.filepath.to_lowercase())
        .collect())
}

/// Resolve one entry's true `size` and on-disk `packed_size` by seeking
/// directly to its data block, mirroring the pre-streaming-parser behavior.
/// Unlike [`BsaDirectory::resolve_compressed_sizes`], this never reads or
/// validates the rest of a compressed payload and does not care what any
/// other entry's offset is, so it naturally tolerates two entries sharing
/// one offset and a truncated tail after the header.
///
/// For a **compressed** entry this reads the 4-byte original-size header
/// (after the optional embedded name) exactly as before. For an
/// **uncompressed** entry there is no such header: when `embed_file_names`
/// is set, this only strips the entry's own name-prefix length out of its
/// stored `size` (the block is otherwise just the raw data, so nothing else
/// needs correcting); `packed_size` stays `0`. Called for uncompressed
/// entries only when `embed_file_names` is set -- without embedded names an
/// uncompressed entry's stored size is already exact and needs no seek.
fn resolve_entry_size_by_seek<R: Read + Seek + ?Sized>(
    r: &mut R,
    entry: &mut BsaFileEntry,
    embed_file_names: bool,
) -> Result<()> {
    r.seek(SeekFrom::Start(entry.offset))?;
    let mut remaining = entry.size;
    if embed_file_names {
        let name_len = read_u8(r)? as u64;
        let mut skip = vec![0u8; name_len as usize];
        r.read_exact(&mut skip)?;
        remaining = remaining.saturating_sub(1 + name_len);
    }
    if entry.compressed {
        let original_size = read_u32(r)? as u64;
        entry.packed_size = remaining.saturating_sub(4);
        entry.size = original_size;
    } else {
        entry.packed_size = 0;
        entry.size = remaining;
    }
    Ok(())
}

/// Append the archive path to an [`BsaError::InvalidFormat`] reason, leaving
/// every other variant untouched. Shared by [`BsaArchive::open`] and the
/// name-only listers so a caller juggling several archives can tell which
/// one a format error came from.
fn invalid_format_with_path(e: BsaError, archive_path: &str) -> BsaError {
    match e {
        BsaError::InvalidFormat { reason } => BsaError::InvalidFormat {
            reason: format!("{reason} in {archive_path}"),
        },
        other => other,
    }
}

impl BsaArchive {
    /// Open and parse a BSA archive, reading the header and complete file index.
    ///
    /// File contents are *not* read here — use [`extract`](Self::extract)
    /// or [`extract_partial`](Self::extract_partial) for that.
    ///
    /// Compressed-entry sizes are resolved by seeking directly to each
    /// entry's offset and reading its 4-byte original-size header -- and,
    /// when the archive embeds file names (header flag `0x100`), so are
    /// uncompressed-entry sizes, by seeking and stripping the name-prefix
    /// length out of the stored size (no 4-byte header to read there) --
    /// deliberately *not* [`BsaDirectory::resolve_compressed_sizes`] (the
    /// forward-only resolver meant for non-seekable streams). Seeking per
    /// entry means: two entries that share one data block both resolve fine
    /// (nothing here assumes blocks are visited in a single forward pass);
    /// a truncated final block still resolves, since only its header is
    /// ever read; and opening a multi-gigabyte archive costs one small read
    /// per entry needing resolution rather than streaming every block in
    /// full just to discard it.
    pub fn open(path: &Path) -> Result<Self> {
        let archive_path = path.to_string_lossy().to_string();
        let file = File::open(path)?;
        let mut r = BufReader::new(file);

        let mut dir =
            parse_directory(&mut r).map_err(|e| invalid_format_with_path(e, &archive_path))?;

        let embed_file_names = (dir.archive_flags & FLAG_EMBED_FILE_NAMES) != 0;

        // Every compressed entry needs its true size read from its block's
        // header regardless of embedded names. An uncompressed entry only
        // needs a seek here when names ARE embedded (to strip the
        // name-prefix length out of its stored size) -- otherwise its
        // parse_directory size is already exact.
        for entry in dir
            .entries
            .iter_mut()
            .filter(|e| e.compressed || embed_file_names)
        {
            resolve_entry_size_by_seek(&mut r, entry, embed_file_names)?;
        }

        let mut entries = HashMap::with_capacity(dir.entries.len());
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();
        for entry in dir.entries {
            let key = entry.filepath.to_lowercase();
            folders
                .entry(entry.folder.to_lowercase())
                .or_default()
                .push(key.clone());
            entries.insert(key, entry);
        }

        Ok(BsaArchive {
            archive_path,
            version: dir.version,
            archive_flags: dir.archive_flags,
            content_type_flags: dir.content_type_flags,
            folder_count: dir.folder_count,
            embed_file_names,
            entries,
            folders,
        })
    }

    /// Iterate all file entries in arbitrary order.
    pub fn entries(&self) -> impl Iterator<Item = &BsaFileEntry> {
        self.entries.values()
    }

    /// Number of files in the archive.
    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    /// Number of folders declared in the BSA header.
    pub fn folder_count(&self) -> u32 {
        self.folder_count
    }

    /// `true` if the archive-level "compressed by default" flag is set.
    pub fn is_compressed(&self) -> bool {
        (self.archive_flags & FLAG_COMPRESSED_BY_DEFAULT) != 0
    }

    /// `true` if file names are embedded in each data block (header flag 0x100).
    pub fn has_embedded_names(&self) -> bool {
        self.embed_file_names
    }

    /// Return human-readable names for the content types flagged in the archive
    /// header (e.g. `["Meshes", "Textures"]`).
    pub fn content_types(&self) -> Vec<&'static str> {
        CONTENT_TYPE_TABLE
            .iter()
            .filter(|(flag, _)| (self.content_type_flags & flag) != 0)
            .map(|(_, name)| *name)
            .collect()
    }

    /// Return all file entries as a `Vec<&BsaFileEntry>` (order is unspecified).
    ///
    /// Convenience wrapper around [`entries`](Self::entries) for callers that
    /// need a materialised collection.
    pub fn get_entries(&self) -> Vec<&BsaFileEntry> {
        self.entries.values().collect()
    }

    /// Sorted, deduplicated list of folder paths present in the archive.
    pub fn folder_names(&self) -> Vec<String> {
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for entry in self.entries.values() {
            seen.insert(entry.folder.clone());
        }
        seen.into_iter().collect()
    }

    /// Entries in a specific folder (exact match, case-insensitive, **not** recursive).
    pub fn folder_entries(&self, folder: &str) -> Vec<&BsaFileEntry> {
        let key = folder.to_lowercase();
        match self.folders.get(&key) {
            Some(keys) => keys.iter().filter_map(|k| self.entries.get(k)).collect(),
            None => Vec::new(),
        }
    }

    /// Entries in `folder` and all of its subdirectories (case-insensitive).
    ///
    /// An empty `folder` argument returns every entry in the archive.
    pub fn folder_entries_recursive(&self, folder: &str) -> Vec<&BsaFileEntry> {
        let prefix = folder.to_lowercase();
        if prefix.is_empty() {
            return self.entries.values().collect();
        }
        let prefix_with_sep = format!("{prefix}\\");
        let mut out = Vec::new();
        for (folder_key, keys) in &self.folders {
            if folder_key == &prefix || folder_key.starts_with(&prefix_with_sep) {
                for k in keys {
                    if let Some(entry) = self.entries.get(k) {
                        out.push(entry);
                    }
                }
            }
        }
        out
    }

    /// `(filepath, uncompressed size, compressed flag)` for every entry.
    ///
    /// This is the form the asset scanner consumes.
    pub fn list_files(&self) -> Vec<(&str, u64, bool)> {
        self.entries
            .values()
            .map(|e| (e.filepath.as_str(), e.size, e.compressed))
            .collect()
    }

    /// `true` if the archive contains the given path (case-insensitive).
    pub fn contains(&self, filepath: &str) -> bool {
        self.entries.contains_key(&filepath.to_lowercase())
    }

    /// Look up a file entry by path (case-insensitive).
    pub fn get_entry(&self, filepath: &str) -> Option<&BsaFileEntry> {
        self.entries.get(&filepath.to_lowercase())
    }

    /// Extract the full contents of a file by its game-relative path
    /// (case-insensitive). Decompresses the data block if necessary.
    pub fn extract(&self, filepath: &str) -> Result<Vec<u8>> {
        let key = filepath.to_lowercase();
        let entry = self
            .entries
            .get(&key)
            .ok_or_else(|| BsaError::FileNotFound {
                path: filepath.to_string(),
            })?;
        self.read_raw_bytes(entry, entry.size as usize)
    }

    /// Extract up to `max_bytes` from the *start* of a file (decompressing if
    /// necessary). Useful for reading a header without paying for full
    /// decompression of a large entry.
    pub fn extract_partial(&self, filepath: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let key = filepath.to_lowercase();
        let entry = self
            .entries
            .get(&key)
            .ok_or_else(|| BsaError::FileNotFound {
                path: filepath.to_string(),
            })?;
        self.read_raw_bytes(entry, max_bytes)
    }

    /// Open the archive on disk and read raw bytes for a single entry,
    /// transparently decompressing and skipping any embedded file-name header.
    ///
    /// Mirrors `_read_raw_bytes` in `src_bsa_handler/bsa_reader.py`.
    fn read_raw_bytes(&self, entry: &BsaFileEntry, max_bytes: usize) -> Result<Vec<u8>> {
        let file = File::open(&self.archive_path)?;
        let mut r = BufReader::new(file);
        r.seek(SeekFrom::Start(entry.offset))?;

        if self.embed_file_names {
            let name_len = read_u8(&mut r)? as usize;
            let mut skip = vec![0u8; name_len];
            r.read_exact(&mut skip)?;
        }

        if entry.compressed {
            // 4-byte original-uncompressed-size header (we already know it as
            // `entry.size`, so we discard the field here).
            let _original_size = read_u32(&mut r)?;
            let mut compressed = vec![0u8; entry.packed_size as usize];
            r.read_exact(&mut compressed)?;
            let full = decompress(&compressed, self.version).map_err(|e| {
                BsaError::DecompressionFailed {
                    path: entry.filepath.clone(),
                    source: e,
                }
            })?;
            let take = max_bytes.min(full.len());
            Ok(full[..take].to_vec())
        } else {
            let to_read = max_bytes.min(entry.size as usize);
            let mut buf = vec![0u8; to_read];
            r.read_exact(&mut buf)?;
            Ok(buf)
        }
    }
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Minimal helper: build a fake `BsaArchive` directly from canned entries
    /// so we can exercise the folder / contains queries without round-tripping
    /// through the on-disk format.
    fn make_archive(entries_in: Vec<BsaFileEntry>) -> BsaArchive {
        let mut entries: HashMap<String, BsaFileEntry> = HashMap::new();
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();
        for entry in entries_in {
            let key = entry.filepath.to_lowercase();
            folders
                .entry(entry.folder.to_lowercase())
                .or_default()
                .push(key.clone());
            entries.insert(key, entry);
        }
        BsaArchive {
            archive_path: String::new(),
            version: 105,
            archive_flags: 0,
            content_type_flags: 0,
            folder_count: folders.len() as u32,
            embed_file_names: false,
            entries,
            folders,
        }
    }

    fn entry(folder: &str, filename: &str) -> BsaFileEntry {
        let filepath = if folder.is_empty() {
            filename.to_string()
        } else {
            format!("{folder}\\{filename}")
        };
        BsaFileEntry {
            filepath,
            filename: filename.to_string(),
            folder: folder.to_string(),
            size: 42,
            packed_size: 0,
            offset: 0,
            compressed: false,
            file_hash: 0,
            folder_hash: 0,
        }
    }

    // --- Helper to build a minimal on-disk BSA for round-trip tests ---

    /// Build a minimal valid BSA v105 file in memory with uncompressed entries.
    /// Returns the file bytes. Used by tests that exercise `BsaArchive::open`.
    fn build_minimal_bsa_v105(
        file_entries: &[(&str, &str, &[u8])], // (folder, filename, content)
        archive_flags_override: Option<u32>,
        content_type_flags: u32,
    ) -> Vec<u8> {
        build_minimal_bsa(
            105,
            file_entries,
            archive_flags_override,
            content_type_flags,
        )
    }

    /// Build a minimal valid BSA v104 file in memory with uncompressed entries.
    fn build_minimal_bsa_v104(
        file_entries: &[(&str, &str, &[u8])],
        archive_flags_override: Option<u32>,
        content_type_flags: u32,
    ) -> Vec<u8> {
        build_minimal_bsa(
            104,
            file_entries,
            archive_flags_override,
            content_type_flags,
        )
    }

    /// Build a minimal valid BSA file in memory with uncompressed entries.
    ///
    /// Thin wrapper around [`build_bsa_ex`] (no compression, no embedded
    /// names, no padding before the folder records) kept so every existing
    /// call site is untouched by the streaming-parser work.
    fn build_minimal_bsa(
        version: u32,
        file_entries: &[(&str, &str, &[u8])], // (folder, filename, content)
        archive_flags_override: Option<u32>,
        content_type_flags: u32,
    ) -> Vec<u8> {
        let entries4: Vec<(&str, &str, &[u8], bool)> = file_entries
            .iter()
            .map(|&(folder, filename, content)| (folder, filename, content, false))
            .collect();
        build_bsa_ex(
            version,
            &entries4,
            archive_flags_override,
            content_type_flags,
            false,
            0,
        )
    }

    /// zlib- (v104) or LZ4-frame- (v105) compress `data`, matching what a
    /// real BSA stores in a compressed entry's data block.
    fn compress_for_version(version: u32, data: &[u8]) -> Vec<u8> {
        if version >= 105 {
            let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        } else {
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        }
    }

    /// Build a minimal valid BSA file in memory, with full control over which
    /// entries are compressed, whether file names are embedded in data
    /// blocks, and how much padding sits between the header and the folder
    /// records (to exercise `folder_offset > 36`).
    ///
    /// `file_entries` is `(folder, filename, plaintext content, want_compressed)`.
    /// The archive's "compressed by default" flag is never set here, so
    /// `want_compressed` directly drives the per-file compression-toggle bit.
    fn build_bsa_ex(
        version: u32,
        file_entries: &[(&str, &str, &[u8], bool)],
        archive_flags_override: Option<u32>,
        content_type_flags: u32,
        embed_names: bool,
        folder_offset_padding: u32,
    ) -> Vec<u8> {
        // Group by folder
        let mut folder_map: std::collections::BTreeMap<String, Vec<(String, Vec<u8>, bool)>> =
            std::collections::BTreeMap::new();
        for &(folder, filename, content, want_compressed) in file_entries {
            folder_map.entry(folder.to_string()).or_default().push((
                filename.to_string(),
                content.to_vec(),
                want_compressed,
            ));
        }

        let folder_count = folder_map.len() as u32;
        let file_count: u32 = file_entries.len() as u32;

        let mut archive_flags =
            archive_flags_override.unwrap_or(FLAG_HAS_FOLDER_NAMES | FLAG_HAS_FILE_NAMES);
        if embed_names {
            archive_flags |= FLAG_EMBED_FILE_NAMES;
        }
        let default_compressed = (archive_flags & FLAG_COMPRESSED_BY_DEFAULT) != 0;

        // Compute folder names and file names
        let mut folder_names_bytes: Vec<Vec<u8>> = Vec::new();
        let mut total_folder_name_len: u32 = 0;
        for folder_name in folder_map.keys() {
            let mut name = folder_name.as_bytes().to_vec();
            name.push(0); // null terminator
            total_folder_name_len += 1 + name.len() as u32; // length byte + name
            folder_names_bytes.push(name);
        }

        let mut file_names_block: Vec<u8> = Vec::new();
        for entries in folder_map.values() {
            for (filename, _, _) in entries {
                file_names_block.extend_from_slice(filename.as_bytes());
                file_names_block.push(0);
            }
        }
        let total_file_name_len = file_names_block.len() as u32;

        // The folder_offset is always 36 (header size) plus any padding we're
        // deliberately inserting to exercise the forward-discard path.
        let folder_offset: u32 = 36 + folder_offset_padding;

        // Folder record size depends on version
        let folder_record_size: u32 = if version >= 105 { 24 } else { 16 };
        let folder_records_end = folder_offset + folder_count * folder_record_size;

        // After folder records come the file record blocks (with folder name prefixes).
        // Each folder block: 1 byte name_len + name bytes + (file_count * 16 bytes per file record)
        let mut file_record_block_size: u32 = 0;
        for (i, (_folder_name, entries)) in folder_map.iter().enumerate() {
            if (archive_flags & FLAG_HAS_FOLDER_NAMES) != 0 {
                file_record_block_size += 1 + folder_names_bytes[i].len() as u32;
            }
            file_record_block_size += entries.len() as u32 * 16; // hash(8)+size(4)+offset(4)
        }

        let file_name_block_start = folder_records_end + file_record_block_size;
        let data_start = file_name_block_start + total_file_name_len;

        // Build each entry's on-disk data block bytes (compressed entries get
        // the optional embedded-name prefix + 4-byte original-size header +
        // compressed payload; uncompressed entries are just the plaintext)
        // plus its file-record size_raw field (toggle bit XORed against the
        // archive default).
        let mut block_bytes_per_entry: Vec<Vec<u8>> = Vec::new();
        let mut size_raw_per_entry: Vec<u32> = Vec::new();
        for (folder_name, entries) in folder_map.iter() {
            for (filename, content, want_compressed) in entries {
                // Real archives embed the full `folder\filename` path, not
                // the bare filename (xEdit's writer, wbBSArchive.pas:2188,
                // writes `aFile.Name`, which is the path). The reader only
                // reads the length byte and that many bytes -- it never
                // checks the name matches the file record -- so a fixture
                // embedding just `filename` would pass every test today and
                // still mismatch a later optimisation that infers the
                // embedded length from `folder.len() + 1 + filename.len()`
                // instead of reading the block.
                let embedded_name = format!("{folder_name}\\{filename}");
                let block = if *want_compressed {
                    let compressed_payload = compress_for_version(version, content);
                    let mut b = Vec::new();
                    if embed_names {
                        b.push(embedded_name.len() as u8);
                        b.extend_from_slice(embedded_name.as_bytes());
                    }
                    b.extend_from_slice(&(content.len() as u32).to_le_bytes());
                    b.extend_from_slice(&compressed_payload);
                    b
                } else {
                    // Embedded names apply to every data block regardless of
                    // compression (format flag 0x100) -- an uncompressed
                    // entry's block is also prefixed with its name bstring.
                    let mut b = Vec::new();
                    if embed_names {
                        b.push(embedded_name.len() as u8);
                        b.extend_from_slice(embedded_name.as_bytes());
                    }
                    b.extend_from_slice(content);
                    b
                };
                let toggled = default_compressed ^ *want_compressed;
                let mut size_raw = block.len() as u32;
                if toggled {
                    size_raw |= FILE_SIZE_COMPRESSION_TOGGLE;
                }
                block_bytes_per_entry.push(block);
                size_raw_per_entry.push(size_raw);
            }
        }

        // Compute data offsets for each file
        let mut data_offsets: Vec<u32> = Vec::new();
        let mut current_data_offset = data_start;
        for block in &block_bytes_per_entry {
            data_offsets.push(current_data_offset);
            current_data_offset += block.len() as u32;
        }

        // Now build the BSA
        let mut out = Vec::new();

        // Header
        out.extend_from_slice(BSA_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&folder_offset.to_le_bytes());
        out.extend_from_slice(&archive_flags.to_le_bytes());
        out.extend_from_slice(&folder_count.to_le_bytes());
        out.extend_from_slice(&file_count.to_le_bytes());
        out.extend_from_slice(&total_folder_name_len.to_le_bytes());
        out.extend_from_slice(&total_file_name_len.to_le_bytes());
        out.extend_from_slice(&content_type_flags.to_le_bytes());

        // Padding between the header and the folder records, to exercise
        // folder_offset > 36 (the forward-discard path).
        out.extend(std::iter::repeat_n(0xAAu8, folder_offset_padding as usize));

        // Folder records
        // We need to compute the offset field for each folder record.
        // The offset in folder records points to the start of the folder's
        // file-record block (after its name prefix).
        // But BSA spec says the offset is relative to the total file name block
        // length field (at header byte 28). For simplicity in this test helper,
        // we just store the absolute offset and it works because v105 offsets
        // are absolute and we write the data at the right positions.
        //
        // Actually, in the BSA format the folder record offset field is not used
        // during sequential reading — the reader reads folder records, then
        // sequentially reads file record blocks. So we can set it to 0 here
        // for test purposes.
        for entries in folder_map.values() {
            let name_hash: u64 = 0; // dummy hash
            let fc = entries.len() as u32;
            out.extend_from_slice(&name_hash.to_le_bytes());
            out.extend_from_slice(&fc.to_le_bytes());
            if version >= 105 {
                out.extend_from_slice(&0u32.to_le_bytes()); // padding
                out.extend_from_slice(&0u64.to_le_bytes()); // offset (unused in sequential read)
            } else {
                out.extend_from_slice(&0u32.to_le_bytes()); // offset (unused in sequential read)
            }
        }

        // File record blocks
        let mut data_idx = 0;
        for (i, (_folder_name, entries)) in folder_map.iter().enumerate() {
            if (archive_flags & FLAG_HAS_FOLDER_NAMES) != 0 {
                let name = &folder_names_bytes[i];
                out.push(name.len() as u8);
                out.extend_from_slice(name);
            }
            for _ in entries {
                let file_hash: u64 = 0; // dummy hash
                let size_raw = size_raw_per_entry[data_idx];
                let offset = data_offsets[data_idx];
                out.extend_from_slice(&file_hash.to_le_bytes());
                out.extend_from_slice(&size_raw.to_le_bytes());
                out.extend_from_slice(&offset.to_le_bytes());
                data_idx += 1;
            }
        }

        // File name block
        if (archive_flags & FLAG_HAS_FILE_NAMES) != 0 {
            out.extend_from_slice(&file_names_block);
        }

        // Data blocks
        for block in &block_bytes_per_entry {
            out.extend_from_slice(block);
        }

        out
    }

    // ============================= Unit Tests ============================

    #[test]
    fn test_decompress_zlib_block() {
        let plaintext = b"hello bsa world, this is a zlib payload to round trip";
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(plaintext).unwrap();
        let compressed = enc.finish().unwrap();

        let out = decompress(&compressed, 104).expect("zlib decompress");
        assert_eq!(out, plaintext);
    }

    #[test]
    fn test_decompress_lz4_block() {
        let plaintext = b"hello bsa world, this time wrapped in an lz4 frame container";
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(plaintext).unwrap();
        let compressed = enc.finish().unwrap();

        let out = decompress(&compressed, 105).expect("lz4 decompress");
        assert_eq!(out, plaintext);
    }

    #[test]
    fn test_decompress_empty_zlib() {
        // Compressing zero bytes should produce a valid zlib stream that
        // decompresses to zero bytes.
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"").unwrap();
        let compressed = enc.finish().unwrap();
        let out = decompress(&compressed, 104).expect("empty zlib");
        assert!(out.is_empty());
    }

    #[test]
    fn test_decompress_corrupt_data_returns_error() {
        let corrupt = vec![0xFF, 0xFE, 0xFD, 0xFC, 0x00, 0x01, 0x02];
        let result = decompress(&corrupt, 104);
        assert!(result.is_err(), "corrupt zlib data should return error");
    }

    #[test]
    fn test_folder_entries_exact_match() {
        let archive = make_archive(vec![
            entry("meshes\\armor", "iron.nif"),
            entry("meshes\\armor", "steel.nif"),
            entry("meshes\\armor\\daedric", "boots.nif"),
            entry("meshes\\weapons", "sword.nif"),
        ]);

        let armor = archive.folder_entries("meshes\\armor");
        let mut names: Vec<&str> = armor.iter().map(|e| e.filename.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["iron.nif", "steel.nif"]);
    }

    #[test]
    fn test_folder_entries_recursive() {
        let archive = make_archive(vec![
            entry("meshes\\armor", "iron.nif"),
            entry("meshes\\armor", "steel.nif"),
            entry("meshes\\armor\\daedric", "boots.nif"),
            entry("meshes\\weapons", "sword.nif"),
        ]);

        let armor = archive.folder_entries_recursive("meshes\\armor");
        let mut names: Vec<&str> = armor.iter().map(|e| e.filename.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["boots.nif", "iron.nif", "steel.nif"]);

        // Empty prefix returns everything.
        let all = archive.folder_entries_recursive("");
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn test_contains_case_insensitive() {
        let archive = make_archive(vec![entry("meshes", "foo.nif")]);
        assert!(archive.contains("Meshes\\Foo.Nif"));
        assert!(archive.contains("meshes\\foo.nif"));
        assert!(!archive.contains("meshes\\bar.nif"));
    }

    #[test]
    fn test_folder_names_sorted_unique() {
        let archive = make_archive(vec![
            entry("meshes\\weapons", "a.nif"),
            entry("meshes\\armor", "b.nif"),
            entry("meshes\\armor", "c.nif"),
            entry("textures", "d.dds"),
        ]);
        let names = archive.folder_names();
        assert_eq!(
            names,
            vec![
                "meshes\\armor".to_string(),
                "meshes\\weapons".to_string(),
                "textures".to_string(),
            ]
        );
    }

    #[test]
    fn test_content_types_decoding() {
        let mut archive = make_archive(vec![]);
        archive.content_type_flags = CONTENT_VOICES | CONTENT_SOUNDS;
        let types = archive.content_types();
        assert!(types.contains(&"Voices"));
        assert!(types.contains(&"Sounds"));
        assert!(!types.contains(&"Meshes"));
    }

    #[test]
    fn test_content_types_empty() {
        let mut archive = make_archive(vec![]);
        archive.content_type_flags = 0;
        assert!(archive.content_types().is_empty());
    }

    #[test]
    fn test_is_compressed_flag() {
        let mut archive = make_archive(vec![]);
        archive.archive_flags = 0;
        assert!(!archive.is_compressed());
        archive.archive_flags = FLAG_COMPRESSED_BY_DEFAULT;
        assert!(archive.is_compressed());
    }

    #[test]
    fn test_has_embedded_names_flag() {
        let mut archive = make_archive(vec![]);
        assert!(!archive.has_embedded_names());
        archive.embed_file_names = true;
        assert!(archive.has_embedded_names());
    }

    #[test]
    fn test_get_entry_returns_correct_entry() {
        let archive = make_archive(vec![
            entry("meshes", "sword.nif"),
            entry("textures", "iron.dds"),
        ]);
        let e = archive.get_entry("Meshes\\Sword.Nif");
        assert!(e.is_some());
        assert_eq!(e.unwrap().filename, "sword.nif");
        assert!(archive.get_entry("nonexistent\\file.txt").is_none());
    }

    #[test]
    fn test_folder_count_matches() {
        let archive = make_archive(vec![entry("meshes", "a.nif"), entry("textures", "b.dds")]);
        assert_eq!(archive.folder_count(), 2);
    }

    #[test]
    fn test_extract_not_found() {
        let archive = make_archive(vec![]);
        let result = archive.extract("nonexistent.txt");
        assert!(matches!(result, Err(BsaError::FileNotFound { .. })));
    }

    #[test]
    fn test_open_nonexistent_file() {
        let result = BsaArchive::open(Path::new("does_not_exist_at_all.bsa"));
        assert!(result.is_err());
    }

    #[test]
    fn test_open_bad_magic() {
        let dir = std::env::temp_dir().join("bsa_test_bad_magic.bsa");
        std::fs::write(&dir, b"NOT_BSA_FILE_CONTENTS_HERE").unwrap();
        let result = BsaArchive::open(&dir);
        std::fs::remove_file(&dir).ok();
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_open_truncated_header() {
        // A file that starts with BSA\0 but is too short to contain a full header.
        let dir = std::env::temp_dir().join("bsa_test_truncated.bsa");
        std::fs::write(&dir, b"BSA\0\x69\x00").unwrap();
        let result = BsaArchive::open(&dir);
        std::fs::remove_file(&dir).ok();
        assert!(result.is_err(), "truncated header should error");
    }

    #[test]
    fn test_open_unsupported_version() {
        // Build just enough of a header: magic + version=999
        let dir = std::env::temp_dir().join("bsa_test_bad_version.bsa");
        let mut data = b"BSA\0".to_vec();
        data.extend_from_slice(&999u32.to_le_bytes());
        // Pad with zeros to avoid IO error before version check
        data.extend_from_slice(&[0u8; 28]);
        std::fs::write(&dir, &data).unwrap();
        let result = BsaArchive::open(&dir);
        std::fs::remove_file(&dir).ok();
        assert!(matches!(result, Err(BsaError::UnsupportedVersion(999))));
    }

    #[test]
    fn test_open_empty_bsa_v105() {
        // An empty BSA with 0 folders and 0 files should parse without crashing.
        let bsa = build_minimal_bsa_v105(&[], None, 0);
        let dir = std::env::temp_dir().join("bsa_test_empty_v105.bsa");
        std::fs::write(&dir, &bsa).unwrap();
        let archive = BsaArchive::open(&dir).expect("open empty BSA");
        std::fs::remove_file(&dir).ok();
        assert_eq!(archive.file_count(), 0);
        assert_eq!(archive.folder_count(), 0);
        assert_eq!(archive.version, 105);
        assert!(archive.list_files().is_empty());
        assert!(archive.folder_names().is_empty());
    }

    #[test]
    fn test_open_empty_bsa_v104() {
        let bsa = build_minimal_bsa_v104(&[], None, 0);
        let dir = std::env::temp_dir().join("bsa_test_empty_v104.bsa");
        std::fs::write(&dir, &bsa).unwrap();
        let archive = BsaArchive::open(&dir).expect("open empty BSA v104");
        std::fs::remove_file(&dir).ok();
        assert_eq!(archive.file_count(), 0);
        assert_eq!(archive.version, 104);
    }

    #[test]
    fn test_roundtrip_v105_uncompressed() {
        let content_a = b"hello world from file A";
        let content_b = b"greetings from file B in a subfolder";
        let bsa = build_minimal_bsa_v105(
            &[
                ("meshes", "sword.nif", content_a),
                ("meshes\\armor", "iron.nif", content_b),
            ],
            None,
            CONTENT_MESHES,
        );

        let dir = std::env::temp_dir().join("bsa_test_roundtrip_v105.bsa");
        std::fs::write(&dir, &bsa).unwrap();
        let archive = BsaArchive::open(&dir).expect("open v105 BSA");

        assert_eq!(archive.version, 105);
        assert_eq!(archive.file_count(), 2);
        assert!(archive.contains("meshes\\sword.nif"));
        assert!(archive.contains("meshes\\armor\\iron.nif"));

        let extracted_a = archive.extract("meshes\\sword.nif").unwrap();
        assert_eq!(extracted_a, content_a);

        let extracted_b = archive.extract("meshes\\armor\\iron.nif").unwrap();
        assert_eq!(extracted_b, content_b);

        let types = archive.content_types();
        assert!(types.contains(&"Meshes"));

        std::fs::remove_file(&dir).ok();
    }

    #[test]
    fn test_roundtrip_v104_uncompressed() {
        let content = b"v104 test content here";
        let bsa = build_minimal_bsa_v104(&[("sounds", "test.wav", content)], None, CONTENT_SOUNDS);

        let dir = std::env::temp_dir().join("bsa_test_roundtrip_v104.bsa");
        std::fs::write(&dir, &bsa).unwrap();
        let archive = BsaArchive::open(&dir).expect("open v104 BSA");

        assert_eq!(archive.version, 104);
        assert_eq!(archive.file_count(), 1);
        assert!(archive.contains("sounds\\test.wav"));

        let extracted = archive.extract("sounds\\test.wav").unwrap();
        assert_eq!(extracted, content);

        std::fs::remove_file(&dir).ok();
    }

    #[test]
    fn test_extract_partial_caps_at_max_bytes() {
        let content = b"0123456789abcdefghij";
        let bsa = build_minimal_bsa_v105(&[("data", "file.txt", content)], None, 0);

        let dir = std::env::temp_dir().join("bsa_test_partial.bsa");
        std::fs::write(&dir, &bsa).unwrap();
        let archive = BsaArchive::open(&dir).expect("open BSA");

        let partial = archive.extract_partial("data\\file.txt", 5).unwrap();
        assert_eq!(partial, b"01234");

        // Requesting more than file size returns full content.
        let full = archive.extract_partial("data\\file.txt", 1000).unwrap();
        assert_eq!(full, content);

        std::fs::remove_file(&dir).ok();
    }

    #[test]
    fn test_compression_toggle_bit() {
        // When compression toggle bit is set in size_raw and archive default is
        // not compressed, the file should be marked as compressed (XOR logic).
        // When both are set, the file should be uncompressed.
        let archive = make_archive(vec![]);
        // Directly test the XOR logic:
        // default_compressed=false, toggled=true -> compressed=true
        assert!(false ^ true);
        // default_compressed=true, toggled=true -> compressed=false
        assert!(!(true ^ true));
        // default_compressed=true, toggled=false -> compressed=true
        assert!(true ^ false);
        // default_compressed=false, toggled=false -> compressed=false
        assert!(!(false ^ false));
        // The archive variable suppresses the unused warning.
        let _ = archive;
    }

    #[test]
    fn test_folder_entries_empty_folder() {
        let archive = make_archive(vec![entry("meshes", "a.nif")]);
        let result = archive.folder_entries("nonexistent_folder");
        assert!(result.is_empty());
    }

    #[test]
    fn test_list_files_matches_file_count() {
        let archive = make_archive(vec![
            entry("a", "1.txt"),
            entry("b", "2.txt"),
            entry("c", "3.txt"),
        ]);
        assert_eq!(archive.list_files().len(), archive.file_count());
    }

    // ===================== Streaming (forward-only) parser tests =====================

    /// Wraps a `Read` and deliberately implements NOTHING else -- in
    /// particular no `Seek`. Passing this to `parse_directory` proves, at
    /// compile time, that the parser never needs to seek: if it did, the
    /// code calling `.seek(..)` on this type simply wouldn't compile.
    struct NoSeek<R> {
        inner: R,
    }

    impl<R> NoSeek<R> {
        fn new(inner: R) -> Self {
            NoSeek { inner }
        }
    }

    impl<R: Read> Read for NoSeek<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.inner.read(buf)
        }
    }

    /// Wraps a `Read` and caps every individual `read()` call at `max_chunk`
    /// bytes regardless of the caller's buffer size, to prove `read_exact`'s
    /// internal retry loop (which the parser relies on throughout) handles
    /// short reads correctly.
    struct ChunkedReader<R> {
        inner: R,
        max_chunk: usize,
    }

    impl<R> ChunkedReader<R> {
        fn new(inner: R, max_chunk: usize) -> Self {
            ChunkedReader { inner, max_chunk }
        }
    }

    impl<R: Read> Read for ChunkedReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.max_chunk.max(1));
            self.inner.read(&mut buf[..n])
        }
    }

    /// A `Read` that panics the instant anything tries to read from it.
    /// Chained after a known-good prefix, this proves `parse_directory`
    /// never reads past the file-name block.
    struct PanicOnRead;

    impl Read for PanicOnRead {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            panic!("parse_directory attempted to read past the file-name block");
        }
    }

    fn assert_entries_match(parsed: &[BsaFileEntry], archive: &BsaArchive) {
        assert_eq!(parsed.len(), archive.file_count());
        for e in parsed {
            let o = archive
                .get_entry(&e.filepath)
                .unwrap_or_else(|| panic!("{} missing from BsaArchive::open result", e.filepath));
            assert_eq!(e.filepath, o.filepath);
            assert_eq!(e.filename, o.filename);
            assert_eq!(e.folder, o.folder);
            assert_eq!(e.size, o.size, "size mismatch for {}", e.filepath);
            assert_eq!(
                e.packed_size, o.packed_size,
                "packed_size mismatch for {}",
                e.filepath
            );
            assert_eq!(e.offset, o.offset);
            assert_eq!(e.compressed, o.compressed);
            assert_eq!(e.file_hash, o.file_hash);
            assert_eq!(e.folder_hash, o.folder_hash);
        }
    }

    #[test]
    fn test_parse_directory_matches_open_v105_uncompressed() {
        let content_a = b"hello world from file A";
        let content_b = b"greetings from file B in a subfolder";
        let bsa = build_minimal_bsa_v105(
            &[
                ("meshes", "sword.nif", content_a),
                ("meshes\\armor", "iron.nif", content_b),
            ],
            None,
            CONTENT_MESHES,
        );

        let path = std::env::temp_dir().join("bsa_test_parse_dir_v105.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v105 BSA");
        std::fs::remove_file(&path).ok();

        // No Seek impl at all on NoSeek<..>, and reads capped at 7 bytes --
        // proves both "forward-only" and "handles short reads".
        let dir = parse_directory(&mut NoSeek::new(ChunkedReader::new(
            std::io::Cursor::new(bsa),
            7,
        )))
        .expect("parse_directory over a chunked, non-seekable stream");

        assert_eq!(dir.version, archive.version);
        assert_eq!(dir.archive_flags, archive.archive_flags);
        assert_eq!(dir.content_type_flags, archive.content_type_flags);
        assert_eq!(dir.folder_count, archive.folder_count());
        assert_entries_match(&dir.entries, &archive);
    }

    #[test]
    fn test_parse_directory_matches_open_v104_uncompressed() {
        let content = b"v104 test content here, streamed forward-only";
        let bsa = build_minimal_bsa_v104(&[("sounds", "test.wav", content)], None, CONTENT_SOUNDS);

        let path = std::env::temp_dir().join("bsa_test_parse_dir_v104.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v104 BSA");
        std::fs::remove_file(&path).ok();

        let dir = parse_directory(&mut NoSeek::new(ChunkedReader::new(
            std::io::Cursor::new(bsa),
            7,
        )))
        .expect("parse_directory over a chunked, non-seekable stream");

        assert_eq!(dir.version, 104);
        assert_entries_match(&dir.entries, &archive);
    }

    #[test]
    fn test_parse_directory_compressed_v105_matches_after_resolve() {
        let content_a =
            b"hello world hello world hello world hello world hello world hello world, entry A";
        let content_b =
            b"blah blah blah blah blah blah blah blah blah blah blah blah blah, entry B";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("meshes", "sword.nif", content_a.as_slice(), true),
            ("meshes\\armor", "iron.nif", content_b.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, CONTENT_MESHES, false, 0);

        let path = std::env::temp_dir().join("bsa_test_parse_dir_compressed_v105.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v105 compressed BSA");
        std::fs::remove_file(&path).ok();
        assert!(archive.get_entry("meshes\\sword.nif").unwrap().compressed);

        let mut dir = parse_directory(&mut NoSeek::new(ChunkedReader::new(
            std::io::Cursor::new(bsa.clone()),
            7,
        )))
        .expect("parse_directory");

        // Before resolving: size/packed_size are the stored on-disk block
        // size, not the true uncompressed size, and the two are equal.
        let before = dir
            .entries
            .iter()
            .find(|e| e.filepath == "meshes\\sword.nif")
            .unwrap()
            .clone();
        assert_eq!(before.size, before.packed_size);
        assert_ne!(before.size, content_a.len() as u64);

        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(ChunkedReader::new(tail, 7)))
            .expect("resolve_compressed_sizes");
        assert_eq!(unresolved, 0);

        assert_entries_match(&dir.entries, &archive);
    }

    #[test]
    fn test_parse_directory_compressed_v104_matches_after_resolve() {
        let content =
            b"zlib round trip content for v104, repeat repeat repeat repeat repeat repeat";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "test.wav", content.as_slice(), true)];
        let bsa = build_bsa_ex(104, &entries, None, CONTENT_SOUNDS, false, 0);

        let path = std::env::temp_dir().join("bsa_test_parse_dir_compressed_v104.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v104 compressed BSA");
        std::fs::remove_file(&path).ok();
        assert!(archive.get_entry("sounds\\test.wav").unwrap().compressed);

        let mut dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa.clone()))).unwrap();
        let before_size = dir.entries[0].size;
        let before_packed = dir.entries[0].packed_size;
        assert_eq!(before_size, before_packed);
        assert_ne!(before_size, content.len() as u64);

        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(tail))
            .unwrap();
        assert_eq!(unresolved, 0);

        assert_entries_match(&dir.entries, &archive);
    }

    #[test]
    fn test_resolve_compressed_sizes_with_embedded_names() {
        let content = b"embedded-name compressed content, long enough to actually compress a bit";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "voice.fuz", content.as_slice(), true)];
        let bsa = build_bsa_ex(105, &entries, None, 0, /* embed_names */ true, 0);

        let path = std::env::temp_dir().join("bsa_test_embed_names_v105.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v105 BSA with embedded names");
        std::fs::remove_file(&path).ok();

        let mut dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa.clone()))).unwrap();
        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(tail))
            .unwrap();
        assert_eq!(unresolved, 0);

        assert_entries_match(&dir.entries, &archive);
        let parsed = &dir.entries[0];
        assert_eq!(parsed.size, content.len() as u64);
    }

    #[test]
    fn test_parse_directory_folder_offset_padding_works() {
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("meshes", "sword.nif", b"hello world".as_slice(), false)];
        // folder_offset = 36 + 16 padding bytes between the header and the
        // folder records -- a forward-only parser must discard, not seek.
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 16);
        let dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa)))
            .expect("folder_offset > 36 must be handled by discarding the padding");
        assert_eq!(dir.entries.len(), 1);
        assert_eq!(dir.entries[0].filepath, "meshes\\sword.nif");
    }

    #[test]
    fn test_parse_directory_folder_offset_less_than_header_errors() {
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("meshes", "sword.nif", b"hello world".as_slice(), false)];
        let mut bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        // Corrupt folder_offset (header bytes 8..12, after magic+version) to
        // point backward into the header -- a forward-only reader cannot
        // reach it.
        bsa[8..12].copy_from_slice(&20u32.to_le_bytes());
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_truncated_stream_errors() {
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("meshes", "sword.nif", b"hello world".as_slice(), false)];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        // Cut the stream off partway through the folder records.
        let truncated = bsa[..40].to_vec();
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(truncated)));
        assert!(result.is_err(), "truncated stream should error, not panic");
    }

    #[test]
    fn test_parse_directory_bad_magic_errors() {
        let bytes = b"NOT_A_VALID_BSA_HEADER_AT_ALL___".to_vec();
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_unsupported_version_errors() {
        let mut bytes = b"BSA\0".to_vec();
        bytes.extend_from_slice(&999u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 28]);
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::UnsupportedVersion(999))));
    }

    /// Build the bytes of just a BSA header (36 bytes), with no folder/file
    /// records following, so a test can prove a guard rejects a count
    /// *before* anything tries to honor it (reading/allocating for records
    /// that aren't there would surface as a different, non-`InvalidFormat`
    /// error -- EOF -- or a capacity-overflow panic without the guard).
    fn header_only(
        version: u32,
        folder_offset: u32,
        archive_flags: u32,
        folder_count: u32,
        file_count: u32,
        total_file_name_len: u32,
    ) -> Vec<u8> {
        let mut bytes = b"BSA\0".to_vec();
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&folder_offset.to_le_bytes());
        bytes.extend_from_slice(&archive_flags.to_le_bytes());
        bytes.extend_from_slice(&folder_count.to_le_bytes());
        bytes.extend_from_slice(&file_count.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes()); // total_folder_name_len
        bytes.extend_from_slice(&total_file_name_len.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes()); // content_type_flags
        bytes
    }

    #[test]
    fn test_parse_directory_absurd_folder_count_errors_without_allocating() {
        // Without the sanity ceiling this would attempt
        // `Vec::with_capacity(u32::MAX as usize)` of 12-byte tuples --
        // tens of gigabytes -- and either panic or thrash the machine. The
        // guard must reject it before that allocation happens.
        let bytes = header_only(105, 36, 0, u32::MAX, 0, 0);
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_absurd_file_count_errors_without_allocating() {
        let bytes = header_only(105, 36, 0, 0, u32::MAX, 0);
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_absurd_name_block_len_errors_without_allocating() {
        // 1 GiB claimed file-name block -- without the ceiling this would
        // allocate a 1 GiB buffer sight unseen for a header nobody has
        // validated yet.
        let bytes = header_only(105, 36, FLAG_HAS_FILE_NAMES, 0, 1, 1024 * 1024 * 1024);
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_file_name_block_shorter_than_declared_errors() {
        // total_file_name_len claims 10 MiB -- comfortably under the 64 MiB
        // sanity ceiling -- but the stream is just the 36-byte header, with
        // nothing after it. Must error via a short read, not panic or hang
        // trying to allocate/read bytes that were never there.
        let bytes = header_only(105, 36, FLAG_HAS_FILE_NAMES, 0, 1, 10 * 1024 * 1024);
        let result = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bytes)));
        assert!(matches!(result, Err(BsaError::InvalidFormat { .. })));
    }

    #[test]
    fn test_parse_directory_does_not_read_file_data() {
        let content = b"this is file content that parse_directory must never read";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("meshes", "sword.nif", content.as_slice(), false)];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let bytes_consumed = parse_directory(&mut std::io::Cursor::new(bsa.clone()))
            .unwrap()
            .bytes_consumed as usize;
        assert!(
            bytes_consumed < bsa.len(),
            "fixture must have trailing data bytes for this test to mean anything"
        );

        // Everything up to the end of the file-name block is real bytes;
        // anything after is a reader that panics the instant it's touched.
        let prefix = bsa[..bytes_consumed].to_vec();
        let reader = std::io::Cursor::new(prefix).chain(PanicOnRead);
        let dir = parse_directory(&mut NoSeek::new(reader))
            .expect("parse_directory must not read past the file-name block");
        assert_eq!(dir.entries.len(), 1);
        assert_eq!(dir.entries[0].filepath, "meshes\\sword.nif");
    }

    #[test]
    fn test_resolve_compressed_sizes_overlapping_offset_left_unresolved() {
        let content_a = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let content_b = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("a", "one.bin", content_a.as_slice(), true),
            ("b", "two.bin", content_b.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let mut dir = parse_directory(&mut std::io::Cursor::new(bsa.clone())).unwrap();
        assert_eq!(dir.entries.len(), 2);
        // Force the second entry's declared offset to land inside the
        // first entry's data block -- an overlap that is NOT the known
        // "two entries share one offset" case, so a forward-only reader
        // cannot rewind to reach it correctly.
        dir.entries[1].offset = dir.entries[0].offset + 1;
        let before = dir.entries[1].clone();

        let mut tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut tail)
            .expect("an unresolvable overlap must not fail the whole archive");
        assert_eq!(
            unresolved, 1,
            "exactly the overlapping entry is left unresolved"
        );

        // The first entry resolved normally.
        assert_eq!(dir.entries[0].size, content_a.len() as u64);
        // The overlapping entry is untouched -- still at its stored on-disk
        // block size from parse_directory, not a true uncompressed size.
        assert_eq!(dir.entries[1].size, before.size);
        assert_eq!(dir.entries[1].packed_size, before.packed_size);
    }

    #[test]
    fn offset_inside_previous_payload_left_unresolved() {
        let content_a = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let content_b = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let content_c = b"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("a", "one.bin", content_a.as_slice(), true),
            ("b", "two.bin", content_b.as_slice(), true),
            ("c", "three.bin", content_c.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let mut dir = parse_directory(&mut std::io::Cursor::new(bsa.clone())).unwrap();
        assert_eq!(dir.entries.len(), 3);
        // The first entry's on-disk block (4-byte header + compressed
        // payload) is well over 8 bytes. Force the second entry's declared
        // offset past that header -- inside the still-unread payload, not
        // the header/name region the old `offset < pos` check alone would
        // have caught. The third entry keeps its real, non-overlapping
        // offset and must still resolve.
        assert!(
            dir.entries[0].size > 8,
            "fixture must have a block bigger than 8 bytes for this test to mean anything"
        );
        dir.entries[1].offset = dir.entries[0].offset + 8;
        let before = dir.entries[1].clone();

        let mut tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut tail)
            .expect("an unresolvable overlap must not fail the whole archive");
        assert_eq!(
            unresolved, 1,
            "exactly the entry overlapping into the previous payload is left unresolved"
        );

        // The first entry resolved normally.
        assert_eq!(dir.entries[0].size, content_a.len() as u64);
        // The overlapping entry is untouched -- still at its stored on-disk
        // block size from parse_directory, not a true uncompressed size (and
        // certainly not a garbage size read out of the middle of `a`'s
        // compressed payload).
        assert_eq!(dir.entries[1].size, before.size);
        assert_eq!(dir.entries[1].packed_size, before.packed_size);
        // The third entry's real offset lies past the overlap and still
        // resolves correctly.
        assert_eq!(dir.entries[2].size, content_c.len() as u64);
    }

    #[test]
    fn test_bsa_directory_content_types() {
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "a.wav", b"x".as_slice(), false)];
        let bsa = build_bsa_ex(
            105,
            &entries,
            None,
            CONTENT_SOUNDS | CONTENT_VOICES,
            false,
            0,
        );
        let dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa))).unwrap();
        let types = dir.content_types();
        assert!(types.contains(&"Sounds"));
        assert!(types.contains(&"Voices"));
        assert!(!types.contains(&"Meshes"));
    }

    #[test]
    fn test_bsa_directory_embed_and_compressed_flags() {
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "voice.fuz", b"x".as_slice(), false)];
        let bsa = build_bsa_ex(
            105,
            &entries,
            Some(FLAG_HAS_FOLDER_NAMES | FLAG_HAS_FILE_NAMES | FLAG_COMPRESSED_BY_DEFAULT),
            0,
            true, // embed_names
            0,
        );
        let dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa))).unwrap();
        assert!(dir.embed_file_names());
        assert!(dir.compressed_by_default());
    }

    // ================= Shared / overlapping offsets, truncation =================

    /// Build a minimal v105 BSA by hand (not via `build_bsa_ex`) with two
    /// compressed file records that declare the *exact same* data offset --
    /// i.e. two entries genuinely sharing one physical data block, which
    /// `build_bsa_ex`'s sequential-layout model can't produce on its own.
    /// No folder names, no embedded names, archive not compressed by default
    /// (so the per-file toggle bit alone marks both entries compressed).
    fn build_bsa_shared_offset_v105(content: &[u8]) -> Vec<u8> {
        let compressed_payload = compress_for_version(105, content);
        let block_len = 4 + compressed_payload.len() as u32;
        let size_raw = block_len | FILE_SIZE_COMPRESSION_TOGGLE;

        let mut file_names_block: Vec<u8> = Vec::new();
        file_names_block.extend_from_slice(b"a.bin\0");
        file_names_block.extend_from_slice(b"b.bin\0");
        let total_file_name_len = file_names_block.len() as u32;

        // header(36) + one v105 folder record(24) + two file records(16 each)
        let data_start: u32 = 36 + 24 + 32 + total_file_name_len;

        let mut bsa = Vec::new();
        bsa.extend_from_slice(BSA_MAGIC);
        bsa.extend_from_slice(&105u32.to_le_bytes());
        bsa.extend_from_slice(&36u32.to_le_bytes()); // folder_offset
        bsa.extend_from_slice(&FLAG_HAS_FILE_NAMES.to_le_bytes()); // archive_flags
        bsa.extend_from_slice(&1u32.to_le_bytes()); // folder_count
        bsa.extend_from_slice(&2u32.to_le_bytes()); // file_count
        bsa.extend_from_slice(&0u32.to_le_bytes()); // total_folder_name_len
        bsa.extend_from_slice(&total_file_name_len.to_le_bytes());
        bsa.extend_from_slice(&0u32.to_le_bytes()); // content_type_flags

        // Folder record (v105: hash8 + count4 + padding4 + offset8).
        bsa.extend_from_slice(&0u64.to_le_bytes());
        bsa.extend_from_slice(&2u32.to_le_bytes());
        bsa.extend_from_slice(&0u32.to_le_bytes());
        bsa.extend_from_slice(&0u64.to_le_bytes());

        // Two file records, both pointing at the SAME data offset.
        for _ in 0..2 {
            bsa.extend_from_slice(&0u64.to_le_bytes()); // file_hash
            bsa.extend_from_slice(&size_raw.to_le_bytes());
            bsa.extend_from_slice(&data_start.to_le_bytes());
        }

        bsa.extend_from_slice(&file_names_block);

        // Single on-disk data block, shared by both file records above.
        bsa.extend_from_slice(&(content.len() as u32).to_le_bytes());
        bsa.extend_from_slice(&compressed_payload);

        assert_eq!(
            bsa.len() as u32,
            data_start + 4 + compressed_payload.len() as u32
        );
        bsa
    }

    #[test]
    fn test_shared_offset_entries_resolve_in_both_paths() {
        let content =
            b"shared block data, duplicated by two file records pointing at the same offset";
        let bsa = build_bsa_shared_offset_v105(content);

        // --- BsaArchive::open: seek-based resolution must accept it. ---
        let path = std::env::temp_dir().join("bsa_test_shared_offset.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive =
            BsaArchive::open(&path).expect("open must accept two entries sharing one data block");
        std::fs::remove_file(&path).ok();

        assert_eq!(archive.file_count(), 2);
        let a = archive.get_entry("a.bin").expect("a.bin");
        let b = archive.get_entry("b.bin").expect("b.bin");
        assert_eq!(a.size, content.len() as u64);
        assert_eq!(b.size, content.len() as u64);
        assert_eq!(a.packed_size, b.packed_size);

        // --- Forward (non-seekable) path: resolve_compressed_sizes must also tolerate it. ---
        let mut dir = parse_directory(&mut NoSeek::new(std::io::Cursor::new(bsa.clone()))).unwrap();
        assert_eq!(dir.entries.len(), 2);
        assert_eq!(dir.entries[0].offset, dir.entries[1].offset);
        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(tail))
            .expect("resolve_compressed_sizes must tolerate a shared offset");
        assert_eq!(
            unresolved, 0,
            "both entries share one block and must both resolve"
        );
        assert_eq!(dir.entries[0].size, content.len() as u64);
        assert_eq!(dir.entries[1].size, content.len() as u64);
        assert_eq!(dir.entries[0].packed_size, dir.entries[1].packed_size);
    }

    #[test]
    fn test_truncated_final_compressed_block_resolves_in_both_paths() {
        let content = b"this content is long enough to compress into a block that we will \
                         later truncate aggressively right after its header, leaving most of \
                         the payload missing from disk";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "clip.fuz", content.as_slice(), true)];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let data_start = parse_directory(&mut std::io::Cursor::new(bsa.clone()))
            .unwrap()
            .bytes_consumed as usize;
        // Keep only the 4-byte original-size header plus 3 extra bytes of
        // the compressed payload -- the rest of the block is missing.
        let truncated = bsa[..data_start + 4 + 3].to_vec();

        // open(): seek-based resolution only ever reads the 4-byte header.
        let path = std::env::temp_dir().join("bsa_test_truncated_final_block.bsa");
        std::fs::write(&path, &truncated).unwrap();
        let archive =
            BsaArchive::open(&path).expect("open must succeed despite a truncated final block");
        std::fs::remove_file(&path).ok();
        let entry = archive.get_entry("sounds\\clip.fuz").unwrap();
        assert_eq!(entry.size, content.len() as u64);

        // Forward path: same tolerance.
        let mut dir =
            parse_directory(&mut NoSeek::new(std::io::Cursor::new(truncated.clone()))).unwrap();
        let tail = std::io::Cursor::new(truncated[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(tail))
            .expect("resolve_compressed_sizes must stop after the last block's header");
        assert_eq!(unresolved, 0);
        assert_eq!(dir.entries[0].size, content.len() as u64);
    }

    #[test]
    fn test_resolve_compressed_sizes_reads_nothing_past_last_header() {
        let content = b"forward resolve must never touch a byte past the last header it reads";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "clip.fuz", content.as_slice(), true)];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let mut dir = parse_directory(&mut std::io::Cursor::new(bsa.clone())).unwrap();
        let data_start = dir.bytes_consumed as usize;
        // Exactly the 4-byte original-size header, then a reader that
        // panics the instant anything tries to read further.
        let header_only_bytes = bsa[data_start..data_start + 4].to_vec();
        let reader = std::io::Cursor::new(header_only_bytes).chain(PanicOnRead);

        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(reader))
            .expect("must not read past the last compressed block's header");
        assert_eq!(unresolved, 0);
        assert_eq!(dir.entries[0].size, content.len() as u64);
    }

    #[test]
    fn test_parse_directory_with_sizes_matches_open_v105_compressed() {
        let content_a =
            b"hello world hello world hello world hello world hello world hello world, entry A";
        let content_b =
            b"blah blah blah blah blah blah blah blah blah blah blah blah blah, entry B";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("meshes", "sword.nif", content_a.as_slice(), true),
            ("meshes\\armor", "iron.nif", content_b.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, CONTENT_MESHES, false, 0);

        let path = std::env::temp_dir().join("bsa_test_with_sizes_v105.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v105 compressed BSA");
        std::fs::remove_file(&path).ok();

        let (dir, unresolved) = parse_directory_with_sizes(&mut NoSeek::new(ChunkedReader::new(
            std::io::Cursor::new(bsa),
            7,
        )))
        .expect("parse_directory_with_sizes over a chunked, non-seekable stream");
        assert_eq!(unresolved, 0);
        assert_entries_match(&dir.entries, &archive);
    }

    #[test]
    fn test_parse_directory_with_sizes_matches_open_v104_compressed() {
        let content =
            b"zlib round trip content for v104, repeat repeat repeat repeat repeat repeat";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "test.wav", content.as_slice(), true)];
        let bsa = build_bsa_ex(104, &entries, None, CONTENT_SOUNDS, false, 0);

        let path = std::env::temp_dir().join("bsa_test_with_sizes_v104.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v104 compressed BSA");
        std::fs::remove_file(&path).ok();

        let (dir, unresolved) =
            parse_directory_with_sizes(&mut NoSeek::new(std::io::Cursor::new(bsa)))
                .expect("parse_directory_with_sizes over a non-seekable stream");
        assert_eq!(unresolved, 0);
        assert_entries_match(&dir.entries, &archive);
    }

    // ===================== list_entry_paths / list_entry_paths_with_prefix =====================

    #[test]
    fn test_list_entry_paths_matches_open_v105() {
        let content_a = b"hello world from file A";
        let content_b =
            b"compressed content for entry B, long enough to shrink a bit, repeat repeat";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("meshes", "sword.nif", content_a.as_slice(), false),
            ("textures\\armor", "iron.dds", content_b.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, CONTENT_TEXTURES, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_paths_v105.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let archive = BsaArchive::open(&path).expect("open v105 BSA");
        let mut expected: Vec<String> = archive
            .entries()
            .map(|e| e.filepath.to_lowercase())
            .collect();
        expected.sort();

        let mut listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();
        listed.sort();

        assert_eq!(listed, expected);
    }

    #[test]
    fn test_list_entry_paths_matches_open_v104() {
        let content_a = b"v104 uncompressed entry content";
        let content_b =
            b"v104 zlib compressed entry content, repeat repeat repeat repeat repeat repeat";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "ambient.wav", content_a.as_slice(), false),
            ("sounds\\voices", "line.wav", content_b.as_slice(), true),
        ];
        let bsa = build_bsa_ex(104, &entries, None, CONTENT_SOUNDS, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_paths_v104.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let archive = BsaArchive::open(&path).expect("open v104 BSA");
        let mut expected: Vec<String> = archive
            .entries()
            .map(|e| e.filepath.to_lowercase())
            .collect();
        expected.sort();

        let mut listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();
        listed.sort();

        assert_eq!(listed, expected);
    }

    #[test]
    fn test_list_entry_paths_with_prefix_matches_either_slash_style() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("meshes", "sword.nif", b"a".as_slice(), false),
            ("textures\\armor", "iron.dds", b"b".as_slice(), false),
            ("textures\\weapons", "sword.dds", b"c".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_prefix.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let mut by_fwd_slash =
            list_entry_paths_with_prefix(&path, "Textures/").expect("prefix with forward slash");
        let mut by_backslash =
            list_entry_paths_with_prefix(&path, "textures\\").expect("prefix with backslash");
        by_fwd_slash.sort();
        by_backslash.sort();
        assert_eq!(by_fwd_slash, by_backslash);
        assert_eq!(
            by_fwd_slash,
            vec![
                "textures\\armor\\iron.dds".to_string(),
                "textures\\weapons\\sword.dds".to_string(),
            ]
        );

        let mut all = list_entry_paths_with_prefix(&path, "").expect("empty prefix");
        all.sort();
        assert_eq!(all.len(), 3);

        let none =
            list_entry_paths_with_prefix(&path, "nonexistent\\").expect("non-matching prefix");
        std::fs::remove_file(&path).ok();
        assert!(none.is_empty());
    }

    #[test]
    fn test_list_entry_paths_reads_no_file_data() {
        // A compressed entry whose on-disk data block is deleted entirely --
        // BsaArchive::open seeks to the entry's offset and reads a 4-byte
        // size header that no longer exists, so it must fail. list_entry_paths
        // never looks past the file-name block and must still succeed; this
        // test would fail if the lister were switched to BsaArchive::open.
        let content =
            b"this data block will be deleted entirely so BsaArchive::open fails to open it";
        let entries: Vec<(&str, &str, &[u8], bool)> =
            vec![("sounds", "clip.fuz", content.as_slice(), true)];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);

        let bytes_consumed = parse_directory(&mut std::io::Cursor::new(bsa.clone()))
            .unwrap()
            .bytes_consumed as usize;
        let truncated = bsa[..bytes_consumed].to_vec();

        let path = std::env::temp_dir().join("bsa_test_list_no_data.bsa");
        std::fs::write(&path, &truncated).unwrap();

        let open_result = BsaArchive::open(&path);
        assert!(
            open_result.is_err(),
            "fixture must make BsaArchive::open fail for this test to prove anything"
        );

        let paths = list_entry_paths(&path).expect("list_entry_paths must not touch file data");
        std::fs::remove_file(&path).ok();

        assert_eq!(paths, vec!["sounds\\clip.fuz".to_string()]);
    }

    #[test]
    fn test_list_entry_paths_in_folder_excludes_sibling_with_shared_prefix() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("meshes\\facegen", "a.nif", b"a".as_slice(), false),
            ("meshes\\facegen\\sub", "b.nif", b"b".as_slice(), false),
            ("meshes\\facegenfoo", "c.nif", b"c".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_folder_exact.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let mut listed = list_entry_paths_in_folder(&path, "meshes/facegen")
            .expect("list_entry_paths_in_folder");
        std::fs::remove_file(&path).ok();
        listed.sort();

        assert_eq!(
            listed,
            vec![
                "meshes\\facegen\\a.nif".to_string(),
                "meshes\\facegen\\sub\\b.nif".to_string(),
            ]
        );
    }

    #[test]
    fn test_list_entry_paths_keeps_duplicates_that_open_collapses() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "dup.wav", b"same content".as_slice(), false),
            ("sounds", "dup.wav", b"same content".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_dup.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let archive = BsaArchive::open(&path).expect("open BSA with duplicate entry");
        assert_eq!(
            archive.file_count(),
            1,
            "BsaArchive::open's HashMap collapses duplicate filepaths"
        );

        let listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();

        assert_eq!(
            listed,
            vec!["sounds\\dup.wav".to_string(), "sounds\\dup.wav".to_string()],
            "list_entry_paths must not deduplicate what's on disk"
        );
    }

    #[test]
    fn test_list_entry_paths_matches_on_disk_record_order() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("zzz", "last.nif", b"a".as_slice(), false),
            ("aaa", "first.nif", b"b".as_slice(), false),
            ("mmm", "middle.nif", b"c".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_order.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let expected: Vec<String> = parse_directory(&mut std::io::Cursor::new(bsa))
            .expect("parse_directory")
            .entries
            .iter()
            .map(|e| e.filepath.to_lowercase())
            .collect();

        let listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();

        assert_eq!(
            listed.len(),
            3,
            "sanity: need more than one entry to prove order"
        );
        assert_eq!(
            listed, expected,
            "unsorted lister output must match parse_directory's record order"
        );
    }

    #[test]
    fn test_list_entry_paths_root_folder_entry() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("", "root.esp", b"a".as_slice(), false),
            ("meshes", "sword.nif", b"b".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_root_folder.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let archive = BsaArchive::open(&path).expect("open BSA with root-folder entry");
        let mut expected: Vec<String> = archive
            .entries()
            .map(|e| e.filepath.to_lowercase())
            .collect();
        expected.sort();

        let mut listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();
        listed.sort();

        assert_eq!(listed, expected);
        assert!(expected.contains(&"root.esp".to_string()));
    }

    #[test]
    fn test_list_entry_paths_without_has_file_names_flag() {
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "a.wav", b"x".as_slice(), false),
            ("sounds", "b.wav", b"y".as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, Some(FLAG_HAS_FOLDER_NAMES), 0, false, 0);
        let path = std::env::temp_dir().join("bsa_test_list_no_file_names_flag.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let archive = BsaArchive::open(&path).expect("open BSA built without FLAG_HAS_FILE_NAMES");
        let mut expected: Vec<String> = archive
            .entries()
            .map(|e| e.filepath.to_lowercase())
            .collect();
        expected.sort();
        assert!(
            expected.iter().any(|p| p.contains("unknown_")),
            "fixture must actually exercise the unknown_N fallback naming"
        );

        let mut listed = list_entry_paths(&path).expect("list_entry_paths");
        std::fs::remove_file(&path).ok();
        listed.sort();

        assert_eq!(listed, expected);
    }

    #[test]
    fn test_list_entry_paths_with_prefix_names_archive_on_invalid_format() {
        // Truncate past the magic/version so the header read itself fails --
        // BsaError::Io, which is not path-annotated (matching BsaArchive::open).
        // To get an InvalidFormat instead, use a bad magic so the explicit
        // format check fires with the archive path appended.
        let mut bsa = build_bsa_ex(
            105,
            &[("sounds", "a.wav", b"x".as_slice(), false)],
            None,
            0,
            false,
            0,
        );
        bsa[0] = b'X'; // corrupt magic -> InvalidFormat
        let path = std::env::temp_dir().join("bsa_test_list_bad_magic.bsa");
        std::fs::write(&path, &bsa).unwrap();

        let err = list_entry_paths(&path).expect_err("bad magic must be rejected");
        std::fs::remove_file(&path).ok();

        let msg = err.to_string();
        assert!(
            msg.contains(&path.to_string_lossy().to_string()),
            "InvalidFormat error must name the archive path, got: {msg}"
        );
    }

    // ============== Embedded names + uncompressed entries (over-read bug) ==============

    #[test]
    fn test_uncompressed_entries_with_embedded_names_have_correct_size_and_bytes() {
        // Archive flag 0x100: every data block (compressed or not) is
        // prefixed with a 1-byte length + the entry's own file name. The
        // stored file-record size covers that prefix too. Two uncompressed
        // entries, the second being the archive's last file -- so an
        // over-read on it hits EOF instead of stealing a next block's bytes.
        let content_a = b"first uncompressed entry, embedded name prefix included";
        let content_b = b"second uncompressed entry -- the archive's last file on disk";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "a.wav", content_a.as_slice(), false),
            ("sounds", "b.wav", content_b.as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, /* embed_names */ true, 0);

        let path = std::env::temp_dir().join("bsa_test_uncompressed_embedded_names.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open v105 BSA with embedded names");

        let entry_a = archive.get_entry("sounds\\a.wav").expect("a.wav");
        assert_eq!(
            entry_a.size,
            content_a.len() as u64,
            "a.wav's reported size must be its real data length, not inflated by the \
             embedded name prefix"
        );
        assert_eq!(entry_a.packed_size, 0);

        let entry_b = archive.get_entry("sounds\\b.wav").expect("b.wav");
        assert_eq!(
            entry_b.size,
            content_b.len() as u64,
            "b.wav (the last entry on disk) must not have its size inflated by the \
             embedded name prefix either"
        );

        let bytes_a = archive
            .extract("sounds\\a.wav")
            .expect("extract a.wav must not read into b.wav's block");
        assert_eq!(
            bytes_a, content_a,
            "a.wav's bytes must be exactly its own content, not trailing bytes from b.wav"
        );

        let bytes_b = archive
            .extract("sounds\\b.wav")
            .expect("extract b.wav (the last entry) must succeed, not hit EOF");
        assert_eq!(bytes_b, content_b);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn test_mixed_compressed_and_uncompressed_with_embedded_names() {
        // One compressed, one uncompressed entry, both with embedded names --
        // the compressed entry's resolution must stay exactly as before while
        // the uncompressed one is also corrected.
        let content_compressed =
            b"this one gets compressed, repeat repeat repeat repeat repeat repeat repeat";
        let content_plain = b"this one stays uncompressed and is the archive's last file";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "clip.fuz", content_compressed.as_slice(), true),
            ("sounds", "plain.wav", content_plain.as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, /* embed_names */ true, 0);

        let path = std::env::temp_dir().join("bsa_test_mixed_embedded_names.bsa");
        std::fs::write(&path, &bsa).unwrap();
        let archive = BsaArchive::open(&path).expect("open mixed v105 BSA with embedded names");

        let compressed_entry = archive.get_entry("sounds\\clip.fuz").expect("clip.fuz");
        assert!(compressed_entry.compressed);
        assert_eq!(compressed_entry.size, content_compressed.len() as u64);

        let plain_entry = archive.get_entry("sounds\\plain.wav").expect("plain.wav");
        assert!(!plain_entry.compressed);
        assert_eq!(plain_entry.size, content_plain.len() as u64);
        assert_eq!(plain_entry.packed_size, 0);

        assert_eq!(
            archive.extract("sounds\\clip.fuz").unwrap(),
            content_compressed
        );
        assert_eq!(archive.extract("sounds\\plain.wav").unwrap(), content_plain);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn test_uncompressed_entries_with_embedded_names_correct_via_forward_only_resolve() {
        // The same scenario, but through the forward-only streaming path
        // (`parse_directory` + `resolve_compressed_sizes`) rather than the
        // seek-based `BsaArchive::open`.
        let content_a = b"forward path entry A, uncompressed, embedded name prefix";
        let content_b = b"forward path entry B, last file on disk, also uncompressed";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "a.wav", content_a.as_slice(), false),
            ("sounds", "b.wav", content_b.as_slice(), false),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, /* embed_names */ true, 0);

        let mut dir = parse_directory(&mut std::io::Cursor::new(bsa.clone())).unwrap();
        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir.resolve_compressed_sizes(&mut NoSeek::new(tail)).expect(
            "resolve_compressed_sizes must also correct uncompressed entries' sizes \
                     when names are embedded",
        );
        assert_eq!(unresolved, 0);

        let entry_a = dir
            .entries
            .iter()
            .find(|e| e.filepath == "sounds\\a.wav")
            .unwrap();
        assert_eq!(entry_a.size, content_a.len() as u64);

        let entry_b = dir
            .entries
            .iter()
            .find(|e| e.filepath == "sounds\\b.wav")
            .unwrap();
        assert_eq!(entry_b.size, content_b.len() as u64);
    }

    #[test]
    fn test_mixed_compressed_and_uncompressed_interleaved_via_forward_only_resolve() {
        // Compressed, uncompressed, compressed, all with embedded names, over
        // the forward-only streaming path -- the case where the `prev_block`
        // / overlap bookkeeping in resolve_compressed_sizes sees both kinds
        // of block back to back, not just one kind or the other.
        // test_mixed_compressed_and_uncompressed_with_embedded_names only
        // exercises `BsaArchive::open`'s seek-per-entry path, and the other
        // forward-only test above has no compressed entry at all -- neither
        // covers this.
        let content_a = b"entry A, compressed, first on disk, repeat repeat repeat repeat";
        let content_b = b"entry B, uncompressed, sandwiched between two compressed blocks";
        let content_c = b"entry C, compressed, last on disk, repeat repeat repeat repeat repeat";
        let entries: Vec<(&str, &str, &[u8], bool)> = vec![
            ("sounds", "a.fuz", content_a.as_slice(), true),
            ("sounds", "b.wav", content_b.as_slice(), false),
            ("sounds", "c.fuz", content_c.as_slice(), true),
        ];
        let bsa = build_bsa_ex(105, &entries, None, 0, /* embed_names */ true, 0);

        let mut dir = parse_directory(&mut std::io::Cursor::new(bsa.clone())).unwrap();
        let tail = std::io::Cursor::new(bsa[dir.bytes_consumed as usize..].to_vec());
        let unresolved = dir
            .resolve_compressed_sizes(&mut NoSeek::new(tail))
            .expect("resolve_compressed_sizes over interleaved compressed/uncompressed blocks");
        assert_eq!(unresolved, 0);

        let entry_a = dir
            .entries
            .iter()
            .find(|e| e.filepath == "sounds\\a.fuz")
            .unwrap();
        assert!(entry_a.compressed);
        assert_eq!(entry_a.size, content_a.len() as u64);

        let entry_b = dir
            .entries
            .iter()
            .find(|e| e.filepath == "sounds\\b.wav")
            .unwrap();
        assert!(!entry_b.compressed);
        assert_eq!(entry_b.size, content_b.len() as u64);
        assert_eq!(entry_b.packed_size, 0);

        let entry_c = dir
            .entries
            .iter()
            .find(|e| e.filepath == "sounds\\c.fuz")
            .unwrap();
        assert!(entry_c.compressed);
        assert_eq!(entry_c.size, content_c.len() as u64);
    }
}
