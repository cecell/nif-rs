//! BSA v104/v105 archive reader for Skyrim Special Edition.
//!
//! Reads Bethesda BSA archive headers and file indices, exposing per-file
//! metadata (path, hashes, sizes) without extracting file contents.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{bail, Context, Result};

/// A file entry within a BSA archive.
#[derive(Debug, Clone)]
pub struct BsaFileEntry {
    /// Game-relative path (e.g. "meshes\\actors\\character\\...")
    pub filepath: String,
    /// Just the filename part
    pub filename: String,
    /// Just the folder part
    pub folder: String,
    /// Uncompressed size in bytes
    pub size: u64,
    /// Compressed size (0 if not compressed)
    pub packed_size: u64,
    /// Offset in BSA file to raw data
    pub offset: u64,
    /// Whether data is compressed
    pub compressed: bool,
    /// Bethesda 64-bit file name hash
    pub file_hash: u64,
    /// Bethesda 64-bit folder hash
    pub folder_hash: u64,
}

/// Opened BSA archive with parsed file index.
pub struct BsaArchive {
    /// Path to the BSA file on disk
    pub archive_path: String,
    /// BSA version (104 or 105)
    pub version: u32,
    /// Archive flags from header
    pub archive_flags: u32,
    /// Content type flags
    pub content_type_flags: u32,
    /// All file entries keyed by lowercase filepath
    entries: HashMap<String, BsaFileEntry>,
}

// BSA constants
const BSA_MAGIC: &[u8; 4] = b"BSA\0";
const FLAG_COMPRESSED_BY_DEFAULT: u32 = 0x0004;
const FLAG_HAS_FOLDER_NAMES: u32 = 0x0001;
const FLAG_HAS_FILE_NAMES: u32 = 0x0002;
const FLAG_EMBED_FILE_NAMES: u32 = 0x0100;
const FILE_SIZE_COMPRESSION_TOGGLE: u32 = 0x4000_0000;

fn read_u8(r: &mut impl Read) -> Result<u8> {
    let mut buf = [0u8; 1];
    r.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

impl BsaArchive {
    /// Open and parse a BSA archive, reading only the header and file index.
    pub fn open(path: &Path) -> Result<Self> {
        let archive_path = path.to_string_lossy().to_string();
        let file = File::open(path)
            .with_context(|| format!("opening BSA: {}", archive_path))?;
        let mut r = BufReader::new(file);

        // Read magic
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        if &magic != BSA_MAGIC {
            bail!("not a BSA file: {}", archive_path);
        }

        let version = read_u32(&mut r)?;
        if version != 104 && version != 105 {
            bail!("unsupported BSA version {}: {}", version, archive_path);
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

        // Seek to folder records
        r.seek(SeekFrom::Start(folder_offset as u64))?;

        // Folder records: hash(8) + count(4) + padding(4) + offset(8) = 24 bytes (SSE)
        let mut folder_records = Vec::with_capacity(folder_count as usize);
        for _ in 0..folder_count {
            let name_hash = read_u64(&mut r)?;
            let fc = read_u32(&mut r)?;
            let _padding = read_u32(&mut r)?;
            let offset = read_u64(&mut r)?;
            folder_records.push((name_hash, fc, offset));
        }

        // File record blocks (immediately follow folder records)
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
                // Trim trailing null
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

        // File name block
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

        // Build entries
        let mut entries = HashMap::with_capacity(file_count as usize);
        for (i, frec) in all_file_recs.iter().enumerate() {
            let fname = if i < file_names.len() {
                &file_names[i]
            } else {
                "unknown"
            };

            let toggled = (frec.size_raw & FILE_SIZE_COMPRESSION_TOGGLE) != 0;
            let compressed = default_compressed ^ toggled;
            let size = (frec.size_raw & !FILE_SIZE_COMPRESSION_TOGGLE) as u64;

            let filepath = if frec.folder_name.is_empty() {
                fname.to_string()
            } else {
                format!("{}\\{}", frec.folder_name, fname)
            };

            let entry = BsaFileEntry {
                filepath: filepath.clone(),
                filename: fname.to_string(),
                folder: frec.folder_name.clone(),
                size,
                packed_size: if compressed { size } else { 0 },
                offset: frec.offset as u64,
                compressed,
                file_hash: frec.file_hash,
                folder_hash: frec.folder_hash,
            };

            entries.insert(filepath.to_lowercase(), entry);
        }

        // For compressed files, resolve actual sizes from data blocks
        if entries.values().any(|e| e.compressed) {
            // Re-open file for size resolution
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
                    remaining -= 1 + name_len;
                }
                // First 4 bytes = original uncompressed size
                let original_size = read_u32(&mut r2)? as u64;
                entry.packed_size = remaining - 4;
                entry.size = original_size;
            }
        }

        Ok(BsaArchive {
            archive_path,
            version,
            archive_flags,
            content_type_flags,
            entries,
        })
    }

    /// Get all file entries.
    pub fn entries(&self) -> impl Iterator<Item = &BsaFileEntry> {
        self.entries.values()
    }

    /// Number of files in the archive.
    pub fn file_count(&self) -> usize {
        self.entries.len()
    }
}
