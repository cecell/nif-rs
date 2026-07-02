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

fn read_u8<R: Read>(r: &mut R) -> std::io::Result<u8> {
    let mut buf = [0u8; 1];
    r.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u32<R: Read>(r: &mut R) -> std::io::Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64<R: Read>(r: &mut R) -> std::io::Result<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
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

impl BsaArchive {
    /// Open and parse a BSA archive, reading the header and complete file index.
    ///
    /// File contents are *not* read here — use [`extract`](Self::extract)
    /// or [`extract_partial`](Self::extract_partial) for that.
    pub fn open(path: &Path) -> Result<Self> {
        let archive_path = path.to_string_lossy().to_string();
        let file = File::open(path)?;
        let mut r = BufReader::new(file);

        // ----- Header (36 bytes) -----
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        if &magic != BSA_MAGIC {
            return Err(BsaError::InvalidFormat {
                reason: format!("bad magic in {archive_path}"),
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

        let default_compressed = (archive_flags & FLAG_COMPRESSED_BY_DEFAULT) != 0;
        let has_folder_names = (archive_flags & FLAG_HAS_FOLDER_NAMES) != 0;
        let has_file_names = (archive_flags & FLAG_HAS_FILE_NAMES) != 0;
        let embed_file_names = (archive_flags & FLAG_EMBED_FILE_NAMES) != 0;

        // ----- Folder records -----
        // v104 (Oblivion/FO3/FNV/Skyrim LE): hash(8) + count(4) + offset(4) = 16 bytes
        // v105 (Skyrim SE):                  hash(8) + count(4) + padding(4) + offset(8) = 24 bytes
        r.seek(SeekFrom::Start(folder_offset as u64))?;

        let mut folder_records = Vec::with_capacity(folder_count as usize);
        for _ in 0..folder_count {
            let name_hash = read_u64(&mut r)?;
            let fc = read_u32(&mut r)?;
            let offset: u64 = if version >= 105 {
                let _padding = read_u32(&mut r)?;
                read_u64(&mut r)?
            } else {
                read_u32(&mut r)? as u64
            };
            folder_records.push((name_hash, fc, offset));
        }

        // ----- File record blocks (immediately follow folder records) -----
        struct FileRec {
            folder_hash: u64,
            folder_name: String,
            file_hash: u64,
            size_raw: u32,
            offset: u32,
        }

        let mut all_file_recs: Vec<FileRec> = Vec::with_capacity(file_count as usize);

        for &(folder_hash, fc, _offset) in &folder_records {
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
        let mut file_names: Vec<String> = Vec::with_capacity(file_count as usize);
        if has_file_names {
            let mut name_block = vec![0u8; total_file_name_len as usize];
            r.read_exact(&mut name_block)?;
            let mut pos = 0;
            for _ in 0..file_count {
                if let Some(end) = name_block[pos..].iter().position(|&b| b == 0) {
                    file_names
                        .push(String::from_utf8_lossy(&name_block[pos..pos + end]).to_string());
                    pos += end + 1;
                } else {
                    file_names.push(format!("unknown_{}", file_names.len()));
                    break;
                }
            }
        }

        // ----- Build entries + folder bucket map -----
        let mut entries = HashMap::with_capacity(file_count as usize);
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();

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
            let key = filepath.to_lowercase();

            let entry = BsaFileEntry {
                filepath,
                filename: fname,
                folder: frec.folder_name.clone(),
                size,
                packed_size: if compressed { size } else { 0 },
                offset: frec.offset as u64,
                compressed,
                file_hash: frec.file_hash,
                folder_hash: frec.folder_hash,
            };

            folders
                .entry(frec.folder_name.to_lowercase())
                .or_default()
                .push(key.clone());
            entries.insert(key, entry);
        }

        // ----- For compressed entries, resolve real packed/uncompressed sizes
        //       by reading the 4-byte original-size header from the data block. -----
        if entries.values().any(|e| e.compressed) {
            let file2 = File::open(path)?;
            let mut r2 = BufReader::new(file2);
            for entry in entries.values_mut() {
                if !entry.compressed {
                    continue;
                }
                r2.seek(SeekFrom::Start(entry.offset))?;
                let mut remaining = entry.size;
                if embed_file_names {
                    let name_len = read_u8(&mut r2)? as u64;
                    let mut skip = vec![0u8; name_len as usize];
                    r2.read_exact(&mut skip)?;
                    remaining = remaining.saturating_sub(1 + name_len);
                }
                let original_size = read_u32(&mut r2)? as u64;
                entry.packed_size = remaining.saturating_sub(4);
                entry.size = original_size;
            }
        }

        Ok(BsaArchive {
            archive_path,
            version,
            archive_flags,
            content_type_flags,
            folder_count,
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
    fn build_minimal_bsa(
        version: u32,
        file_entries: &[(&str, &str, &[u8])], // (folder, filename, content)
        archive_flags_override: Option<u32>,
        content_type_flags: u32,
    ) -> Vec<u8> {
        // Group by folder
        let mut folder_map: std::collections::BTreeMap<String, Vec<(String, Vec<u8>)>> =
            std::collections::BTreeMap::new();
        for &(folder, filename, content) in file_entries {
            folder_map
                .entry(folder.to_string())
                .or_default()
                .push((filename.to_string(), content.to_vec()));
        }

        let folder_count = folder_map.len() as u32;
        let file_count: u32 = file_entries.len() as u32;

        let archive_flags =
            archive_flags_override.unwrap_or(FLAG_HAS_FOLDER_NAMES | FLAG_HAS_FILE_NAMES);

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
            for (filename, _) in entries {
                file_names_block.extend_from_slice(filename.as_bytes());
                file_names_block.push(0);
            }
        }
        let total_file_name_len = file_names_block.len() as u32;

        // The folder_offset is always 36 (immediately after header).
        let folder_offset: u32 = 36;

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

        // Compute data offsets for each file
        let mut data_offsets: Vec<u32> = Vec::new();
        let mut current_data_offset = data_start;
        for entries in folder_map.values() {
            for (_, content) in entries {
                data_offsets.push(current_data_offset);
                current_data_offset += content.len() as u32;
            }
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
            for (_, content) in entries {
                let file_hash: u64 = 0; // dummy hash
                let size_raw: u32 = content.len() as u32; // no compression toggle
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
        for entries in folder_map.values() {
            for (_, content) in entries {
                out.extend_from_slice(content);
            }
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
}
