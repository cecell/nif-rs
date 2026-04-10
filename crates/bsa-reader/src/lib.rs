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
//! pre-scan, folder-tree, and content-type-name helpers from the original
//! Python `bsa_reader.py` are intentionally deferred — they belong to
//! consumer crates (DDS viewer, file browser) and are not needed by the
//! asset scanner.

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
    /// `true` if file names are embedded inside each data block (header flag 0x100).
    embed_file_names: bool,
    /// All file entries keyed by lowercase filepath.
    entries: HashMap<String, BsaFileEntry>,
    /// folder.lower() → list of entry keys (lowercase filepaths) in that folder.
    folders: HashMap<String, Vec<String>>,
}

// BSA constants
const BSA_MAGIC: &[u8; 4] = b"BSA\0";
const FLAG_COMPRESSED_BY_DEFAULT: u32 = 0x0004;
const FLAG_HAS_FOLDER_NAMES: u32 = 0x0001;
const FLAG_HAS_FILE_NAMES: u32 = 0x0002;
const FLAG_EMBED_FILE_NAMES: u32 = 0x0100;
const FILE_SIZE_COMPRESSION_TOGGLE: u32 = 0x4000_0000;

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
/// `version` selects the codec: 105 → LZ4 frame, anything else → zlib.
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

        // ----- Header -----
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
        r.seek(SeekFrom::Start(folder_offset as u64))?;

        let mut folder_records = Vec::with_capacity(folder_count as usize);
        for _ in 0..folder_count {
            let name_hash = read_u64(&mut r)?;
            let fc = read_u32(&mut r)?;
            let _padding = read_u32(&mut r)?;
            let offset = read_u64(&mut r)?;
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
                    file_names.push(
                        String::from_utf8_lossy(&name_block[pos..pos + end]).to_string(),
                    );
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

    /// Extract the full contents of a file by its game-relative path
    /// (case-insensitive). Decompresses the data block if necessary.
    pub fn extract(&self, filepath: &str) -> Result<Vec<u8>> {
        let key = filepath.to_lowercase();
        let entry = self.entries.get(&key).ok_or_else(|| BsaError::FileNotFound {
            path: filepath.to_string(),
        })?;
        // For uncompressed entries `size` is the canonical length; for compressed
        // entries we want the full decompressed length, which `read_raw_bytes`
        // produces internally — passing `entry.size` as the cap mirrors Python.
        self.read_raw_bytes(entry, entry.size as usize)
    }

    /// Extract up to `max_bytes` from the *start* of a file (decompressing if
    /// necessary). Useful for reading a header without paying for full
    /// decompression of a large entry.
    pub fn extract_partial(&self, filepath: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let key = filepath.to_lowercase();
        let entry = self.entries.get(&key).ok_or_else(|| BsaError::FileNotFound {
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
    use std::collections::HashMap;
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

    #[test]
    fn test_decompress_zlib_block() {
        // Build a zlib-compressed payload from known plaintext.
        let plaintext = b"hello bsa world, this is a zlib payload to round trip";
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(plaintext).unwrap();
        let compressed = enc.finish().unwrap();

        let out = decompress(&compressed, 104).expect("zlib decompress");
        assert_eq!(out, plaintext);
    }

    #[test]
    fn test_decompress_lz4_block() {
        // Round-trip via LZ4 frame format (matches what BSA v105 stores after
        // its 4-byte original-size prefix).
        let plaintext = b"hello bsa world, this time wrapped in an lz4 frame container";
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(plaintext).unwrap();
        let compressed = enc.finish().unwrap();

        let out = decompress(&compressed, 105).expect("lz4 decompress");
        assert_eq!(out, plaintext);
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
}
