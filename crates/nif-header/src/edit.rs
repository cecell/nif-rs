//! Byte-exact string location and replacement for 20.2.0.7 NIFs.
//!
//! [`locate`] finds, with byte offsets, every string the decoders read that can
//! be rewritten in place: the header string table and the `SizedString`s stored
//! INSIDE block bodies (`BSShaderTextureSet` slots, the `BSEffectShaderProperty`
//! source and greyscale textures, the `BSSkyShaderProperty` source texture,
//! `NiStringsExtraData` entries, `NiDefaultAVObjectPalette` object names). Each
//! such block is walked field by field per nif.xml and must end exactly at its
//! declared size, or none of its strings are rewritten. [`rebuild`] splices new
//! content into those spans and fixes ONLY the fields that depend on a length:
//! each changed string's `u32` length prefix, the header's block-size table
//! entry of each changed block, and the header's maximum-string-length field.
//! Every other byte is copied verbatim; nothing is re-encoded.

use crate::{NifBlock, NifError, NifFile, decode_nif_string};

/// A byte range `[start, end)` of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// First byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
}

/// One entry of the header string table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderString {
    /// The `u32` length prefix plus the content bytes.
    pub span: Span,
    /// Content bytes as stored.
    pub raw: Vec<u8>,
    /// Content decoded the way `NifFile::strings` decodes it.
    pub text: String,
}

/// A `SizedString` inside a block body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineString {
    /// Block index.
    pub block: usize,
    /// Block type name.
    pub block_type: String,
    /// Field label, identical to the `field` in `nif_inspect`'s STRINGS list
    /// (`textures[k]`, `source_texture`, `greyscale_texture`, `strings[k]`,
    /// `objects[k].name`).
    pub field: String,
    /// The `u32` length prefix plus the content bytes.
    pub span: Span,
    /// Content bytes as stored (including any trailing NULs).
    pub raw: Vec<u8>,
    /// Decoded text; for texture slots and shader textures trailing NULs are
    /// trimmed, as the decoders do.
    pub text: String,
    /// Trailing NUL bytes that `text` leaves out (kept when the string is replaced).
    pub trailing_nuls: usize,
}

/// A string the decoders report but this module cannot rewrite safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlocatable {
    /// Block index.
    pub block: usize,
    /// Block type name.
    pub block_type: String,
    /// Field label.
    pub field: String,
    /// The decoded value.
    pub text: String,
    /// Why it cannot be rewritten.
    pub reason: String,
}

/// A block of a type that holds inline strings whose layout did not verify, so
/// none of its inline strings were located (any the decoders report are in
/// [`Located::unlocatable`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// Block index.
    pub block: usize,
    /// Block type name.
    pub block_type: String,
    /// Why.
    pub reason: String,
}

/// Everything [`rebuild`] needs to know about a file's layout.
#[derive(Debug, Clone)]
pub struct Located {
    /// Offset of the first block-size `u32`.
    pub block_sizes_off: usize,
    /// Offset of the header's maximum-string-length `u32`.
    pub max_len_off: usize,
    /// Value stored there.
    pub max_len_field: u32,
    /// Block sizes from the header.
    pub block_sizes: Vec<u32>,
    /// Block type names, one per block.
    pub block_types: Vec<String>,
    /// Byte range of each block body.
    pub block_ranges: Vec<Span>,
    /// Header string table entries.
    pub header_strings: Vec<HeaderString>,
    /// Rewritable strings inside block bodies, in block then field order.
    pub inline: Vec<InlineString>,
    /// Strings that are decoded but cannot be rewritten safely.
    pub unlocatable: Vec<Unlocatable>,
    /// Inline-string blocks whose layout did not verify.
    pub skipped: Vec<Skipped>,
}

/// New content for strings, by index into [`Located::header_strings`] /
/// [`Located::inline`]. Content excludes the length prefix.
#[derive(Debug, Clone, Default)]
pub struct Edits {
    /// `(index, new content)` for header strings.
    pub header: Vec<(usize, Vec<u8>)>,
    /// `(index, new content)` for inline strings.
    pub inline: Vec<(usize, Vec<u8>)>,
}

fn bad(reason: impl Into<String>) -> NifError {
    NifError::InvalidFormat {
        reason: reason.into(),
    }
}

/// True when `raw` is non-ASCII but valid UTF-8 (so a replacement should be
/// written as UTF-8 to match).
pub fn is_non_ascii_utf8(raw: &[u8]) -> bool {
    !raw.is_ascii() && std::str::from_utf8(raw).is_ok()
}

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn u32(&mut self) -> Result<u32, NifError> {
        let e = self
            .p
            .checked_add(4)
            .ok_or_else(|| bad("offset overflow"))?;
        let b = self.d.get(self.p..e).ok_or_else(|| bad("truncated"))?;
        self.p = e;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn skip(&mut self, n: usize) -> Result<(), NifError> {
        let e = self
            .p
            .checked_add(n)
            .ok_or_else(|| bad("offset overflow"))?;
        if e > self.d.len() {
            return Err(bad("truncated"));
        }
        self.p = e;
        Ok(())
    }
    /// Read a `SizedString` at the cursor: (span, content range).
    fn sized(&mut self) -> Result<(Span, &'a [u8]), NifError> {
        let start = self.p;
        let n = self.u32()? as usize;
        let c0 = self.p;
        self.skip(n)?;
        Ok((Span { start, end: self.p }, &self.d[c0..self.p]))
    }
}

fn trim_nuls(raw: &[u8]) -> (String, usize) {
    let text = decode_nif_string(raw);
    let trimmed = text.trim_end_matches('\0');
    let nuls = raw.iter().rev().take_while(|&&b| b == 0).count();
    (trimmed.to_string(), nuls)
}

/// Locate every rewritable string of a 20.2.0.7 NIF.
pub fn locate(buf: &[u8]) -> Result<Located, NifError> {
    let nif = NifFile::from_bytes(buf, "")?;
    let nl = buf
        .iter()
        .take(257)
        .position(|&b| b == b'\n')
        .ok_or_else(|| bad("no export-string terminator"))?;
    let mut c = Cur { d: buf, p: nl + 1 };
    let version = c.u32()?;
    let endian = *buf.get(c.p).ok_or_else(|| bad("truncated"))?;
    c.skip(1)?;
    let user_version = c.u32()?;
    let num_blocks = c.u32()? as usize;
    let bs = c.u32()?;
    // The walk below (and every block walk) follows nif.xml for exactly this
    // format: Skyrim LE (bs 83) / SE (bs 100), little-endian 20.2.0.7.
    if version != 0x1402_0007 || endian != 1 || user_version != 12 || !matches!(bs, 83 | 100) {
        return Err(bad(format!(
            "string editing supports 20.2.0.7 little-endian, user version 12, bs_version 83/100 \
             only (got {version:#x}, endian {endian}, user {user_version}, bs {bs})"
        )));
    }
    // BSStreamHeader: Author, Process Script (bs < 131), Export Script,
    // Max Filepath (bs >= 103); bs 83/100 has no Unknown Int (bs > 130).
    let shorts = 2 + usize::from(bs < 131) + usize::from(bs >= 103);
    for _ in 0..shorts {
        let n = *buf.get(c.p).ok_or_else(|| bad("truncated"))? as usize;
        c.skip(1 + n)?;
    }
    let ntypes = {
        let b = buf.get(c.p..c.p + 2).ok_or_else(|| bad("truncated"))?;
        c.p += 2;
        u16::from_le_bytes([b[0], b[1]])
    };
    for _ in 0..ntypes {
        let n = c.u32()? as usize;
        c.skip(n)?;
    }
    c.skip(num_blocks.checked_mul(2).ok_or_else(|| bad("overflow"))?)?;
    let block_sizes_off = c.p;
    let mut block_sizes = Vec::with_capacity(num_blocks.min(buf.len() / 4));
    for _ in 0..num_blocks {
        block_sizes.push(c.u32()?);
    }
    let nstr = c.u32()? as usize;
    let max_len_off = c.p;
    let max_len_field = c.u32()?;
    let mut header_strings = Vec::new();
    for _ in 0..nstr {
        let (span, raw) = c.sized()?;
        header_strings.push(HeaderString {
            span,
            raw: raw.to_vec(),
            text: decode_nif_string(raw),
        });
    }
    let ngroups = c.u32()? as usize;
    c.skip(ngroups.checked_mul(4).ok_or_else(|| bad("overflow"))?)?;

    let mut block_ranges = Vec::with_capacity(block_sizes.len());
    let mut at = c.p;
    for &s in &block_sizes {
        let end = at
            .checked_add(s as usize)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| bad("block sizes exceed the file"))?;
        block_ranges.push(Span { start: at, end });
        at = end;
    }
    let block_types: Vec<String> = (0..block_sizes.len())
        .map(|i| nif.block_type_name(i).unwrap_or("").to_string())
        .collect();

    let mut inline = Vec::new();
    let mut unlocatable = Vec::new();
    let mut skipped = Vec::new();
    for (i, r) in block_ranges.iter().enumerate() {
        let body = &buf[r.start..r.end];
        let ty = block_types[i].as_str();
        let Some(walk) = walker(ty) else { continue };
        // Every walk covers the WHOLE body per nif.xml (bs_version 83/100) and
        // must end exactly at the block's declared end: that is what proves
        // each length prefix sits where the format puts it.
        let found = match walk(body) {
            Ok(f) => f,
            Err(reason) => {
                // What the decoders did report for this block cannot be
                // rewritten: list it so a matching map entry is refused.
                for (field, text) in decoded_strings(&nif, i) {
                    unlocatable.push(Unlocatable {
                        block: i,
                        block_type: ty.to_string(),
                        field,
                        text,
                        reason: format!(
                            "the block's layout could not be verified ({reason}), so its \
                             strings cannot be rewritten safely"
                        ),
                    });
                }
                skipped.push(Skipped {
                    block: i,
                    block_type: ty.to_string(),
                    reason,
                });
                continue;
            }
        };
        for f in found {
            let raw = &body[f.content.start..f.content.end];
            let (text, trailing_nuls) = if f.trim {
                trim_nuls(raw)
            } else {
                (decode_nif_string(raw), 0)
            };
            // The effect shader's source texture is in STRINGS only as the
            // decoder read it; a structural string that differs from that (the
            // decoder fell back to its heuristic scan) is not rewritten.
            if ty == "BSEffectShaderProperty" && f.field == "source_texture" {
                let decoded = match nif.block(i) {
                    Some(NifBlock::Shader(sh)) => sh.source_texture.clone(),
                    _ => None,
                };
                if let Some(d) = decoded
                    && d != text
                {
                    unlocatable.push(Unlocatable {
                        block: i,
                        block_type: ty.to_string(),
                        field: "source_texture".into(),
                        text: d,
                        reason: "the decoder recovered this source texture by a heuristic scan, \
                                 not from its structural position, so its bytes cannot be \
                                 rewritten safely"
                            .into(),
                    });
                    continue;
                }
            }
            inline.push(InlineString {
                block: i,
                block_type: ty.to_string(),
                field: f.field,
                span: Span {
                    start: r.start + f.content.start - 4,
                    end: r.start + f.content.end,
                },
                raw: raw.to_vec(),
                text,
                trailing_nuls,
            });
        }
    }
    Ok(Located {
        block_sizes_off,
        max_len_off,
        max_len_field,
        block_sizes,
        block_types,
        block_ranges,
        header_strings,
        inline,
        unlocatable,
        skipped,
    })
}

/// One `SizedString` found by a structural walk.
struct Found {
    field: String,
    /// Content range within the block body (the `u32` prefix is the 4 bytes before).
    content: Span,
    /// Trailing NULs are not part of the text (texture paths).
    trim: bool,
}

type Walk = fn(&[u8]) -> Result<Vec<Found>, String>;

/// Block types that hold inline `SizedString`s in a 20.2.0.7 bs 83/100 file
/// (every `SizedString` field in nif.xml reachable at that version). Header
/// string-table references (`string` fields) are not here: they change by
/// rewriting the table entry.
fn walker(ty: &str) -> Option<Walk> {
    Some(match ty {
        "BSShaderTextureSet" => walk_texture_set,
        "NiStringsExtraData" => walk_strings_extra,
        "BSEffectShaderProperty" => walk_effect_shader,
        "BSSkyShaderProperty" => walk_sky_shader,
        "NiDefaultAVObjectPalette" => walk_av_palette,
        // Inline SizedStrings whose layout this module does not rewrite:
        // NiStringPalette (other blocks address it by byte offset) and the
        // Fallout-era shader properties nif.xml still allows in Bethesda files.
        "NiStringPalette" | "SkyShaderProperty" | "TallGrassShaderProperty" => walk_refuse,
        _ => return None,
    })
}

fn cur_err(e: NifError) -> String {
    match e {
        NifError::InvalidFormat { reason } => reason,
        other => other.to_string(),
    }
}

/// Read a SizedString at the cursor and record it.
fn take(c: &mut Cur<'_>, out: &mut Vec<Found>, field: String, trim: bool) -> Result<(), String> {
    let (span, _) = c.sized().map_err(cur_err)?;
    out.push(Found {
        field,
        content: Span {
            start: span.start + 4,
            end: span.end,
        },
        trim,
    });
    Ok(())
}

fn at_end(c: &Cur<'_>) -> Result<(), String> {
    if c.p == c.d.len() {
        Ok(())
    } else {
        Err(format!(
            "the walk ends at byte {} of a {}-byte body",
            c.p,
            c.d.len()
        ))
    }
}

/// `NiObjectNET`: name (string index), extra data list, controller.
fn skip_object_net(c: &mut Cur<'_>) -> Result<(), String> {
    c.skip(4).map_err(cur_err)?;
    let ne = c.u32().map_err(cur_err)? as usize;
    c.skip(ne.checked_mul(4).ok_or("overflow")?)
        .map_err(cur_err)?;
    c.skip(4).map_err(cur_err)
}

fn walk_texture_set(d: &[u8]) -> Result<Vec<Found>, String> {
    let mut c = Cur { d, p: 0 };
    let n = c.u32().map_err(cur_err)?;
    let mut out = Vec::new();
    for k in 0..n {
        take(&mut c, &mut out, format!("textures[{k}]"), true)?;
    }
    at_end(&c)?;
    Ok(out)
}

fn walk_strings_extra(d: &[u8]) -> Result<Vec<Found>, String> {
    let mut c = Cur { d, p: 0 };
    c.skip(4).map_err(cur_err)?; // NiExtraData name (string index)
    let n = c.u32().map_err(cur_err)?;
    let mut out = Vec::new();
    for k in 0..n {
        take(&mut c, &mut out, format!("strings[{k}]"), false)?;
    }
    at_end(&c)?;
    Ok(out)
}

/// nif.xml `BSEffectShaderProperty` at bs_version < 130: NiObjectNET, Shader
/// Flags 1/2, UV Offset, UV Scale, Source Texture, 4 control bytes, 4 falloff
/// floats, Base Color (4 floats), Base Color Scale, Soft Falloff Depth,
/// Greyscale Texture -- and nothing after it.
fn walk_effect_shader(d: &[u8]) -> Result<Vec<Found>, String> {
    let mut c = Cur { d, p: 0 };
    skip_object_net(&mut c)?;
    c.skip(8 + 16).map_err(cur_err)?;
    let mut out = Vec::new();
    take(&mut c, &mut out, "source_texture".into(), true)?;
    c.skip(4 + 16 + 16 + 4 + 4).map_err(cur_err)?;
    take(&mut c, &mut out, "greyscale_texture".into(), true)?;
    at_end(&c)?;
    Ok(out)
}

/// nif.xml `BSSkyShaderProperty` at bs_version < 132: NiObjectNET, Shader
/// Flags 1/2, UV Offset, UV Scale, Source Texture, Sky Object Type.
fn walk_sky_shader(d: &[u8]) -> Result<Vec<Found>, String> {
    let mut c = Cur { d, p: 0 };
    skip_object_net(&mut c)?;
    c.skip(8 + 16).map_err(cur_err)?;
    let mut out = Vec::new();
    take(&mut c, &mut out, "source_texture".into(), true)?;
    c.skip(4).map_err(cur_err)?;
    at_end(&c)?;
    Ok(out)
}

/// nif.xml `NiDefaultAVObjectPalette`: Scene (Ptr), Num Objs, then per object
/// a Name (SizedString) and an AV Object (Ptr). The names copy node names, so
/// renaming a node in the string table without them breaks the animation
/// lookup; they are rewritable like any other inline string.
fn walk_av_palette(d: &[u8]) -> Result<Vec<Found>, String> {
    let mut c = Cur { d, p: 0 };
    c.skip(4).map_err(cur_err)?;
    let n = c.u32().map_err(cur_err)?;
    let mut out = Vec::new();
    for k in 0..n {
        take(&mut c, &mut out, format!("objects[{k}].name"), false)?;
        c.skip(4).map_err(cur_err)?;
    }
    at_end(&c)?;
    Ok(out)
}

fn walk_refuse(_: &[u8]) -> Result<Vec<Found>, String> {
    Err("this block type's inline strings are not rewritten".into())
}

/// `(field, text)` the decoders report for block `i` (inline strings only).
fn decoded_strings(nif: &NifFile, i: usize) -> Vec<(String, String)> {
    match nif.block(i) {
        Some(NifBlock::TextureSet(ts)) => ts
            .textures
            .iter()
            .enumerate()
            .map(|(k, t)| (format!("textures[{k}]"), t.clone()))
            .collect(),
        Some(NifBlock::Shader(sh)) => sh
            .source_texture
            .iter()
            .map(|t| ("source_texture".to_string(), t.clone()))
            .collect(),
        _ => nif
            .extra_data()
            .blocks
            .iter()
            .filter(|b| b.block == i)
            .flat_map(|b| match &b.payload {
                crate::extra_data::ExtraDataPayload::Strings { values } => values
                    .iter()
                    .enumerate()
                    .map(|(k, v)| (format!("strings[{k}]"), v.clone()))
                    .collect(),
                _ => Vec::new(),
            })
            .collect(),
    }
}

/// Rebuild `buf` with the given string contents. Refuses (`Err`) when a
/// length would overflow `u32`, an index is out of range or repeated, or the
/// result would exceed `max_out` bytes.
pub fn rebuild(
    buf: &[u8],
    loc: &Located,
    edits: &Edits,
    max_out: usize,
) -> Result<Vec<u8>, String> {
    // (span, new content, block)
    let mut ops: Vec<(Span, &[u8], Option<usize>)> = Vec::new();
    let mut seen_h = std::collections::BTreeSet::new();
    for (i, new) in &edits.header {
        let s = loc
            .header_strings
            .get(*i)
            .ok_or_else(|| format!("header string index {i} out of range"))?;
        if !seen_h.insert(*i) {
            return Err(format!("header string {i} edited twice"));
        }
        ops.push((s.span, new, None));
    }
    let mut seen_i = std::collections::BTreeSet::new();
    for (i, new) in &edits.inline {
        let s = loc
            .inline
            .get(*i)
            .ok_or_else(|| format!("inline string index {i} out of range"))?;
        if !seen_i.insert(*i) {
            return Err(format!("inline string {i} edited twice"));
        }
        ops.push((s.span, new, Some(s.block)));
    }
    ops.sort_by_key(|o| o.0.start);
    for w in ops.windows(2) {
        if w[0].0.end > w[1].0.start {
            return Err("overlapping string spans".into());
        }
    }
    let mut delta: i64 = 0;
    let mut block_delta = std::collections::BTreeMap::<usize, i64>::new();
    for (span, new, blk) in &ops {
        let new_len = u32::try_from(new.len())
            .map_err(|_| "replacement string length overflows u32".to_string())?;
        let d = new_len as i64 + 4 - (span.end - span.start) as i64;
        delta += d;
        if let Some(b) = blk {
            *block_delta.entry(*b).or_insert(0) += d;
        }
    }
    let total = i64::try_from(buf.len())
        .ok()
        .and_then(|l| l.checked_add(delta))
        .and_then(|t| usize::try_from(t).ok())
        .ok_or_else(|| "output length overflow".to_string())?;
    if total > max_out {
        return Err(format!(
            "output would be {total} bytes, over the {max_out} byte limit"
        ));
    }
    let mut out = Vec::with_capacity(total);
    let mut at = 0usize;
    for (span, new, _) in &ops {
        out.extend_from_slice(&buf[at..span.start]);
        out.extend_from_slice(&(new.len() as u32).to_le_bytes());
        out.extend_from_slice(new);
        at = span.end;
    }
    out.extend_from_slice(&buf[at..]);
    debug_assert_eq!(out.len(), total);

    // Block-size table (precedes every edit, so its offset is unchanged).
    for (b, d) in &block_delta {
        let new = i64::from(loc.block_sizes[*b]) + d;
        let new = u32::try_from(new).map_err(|_| format!("block {b} size overflows u32"))?;
        let o = loc.block_sizes_off + 4 * b;
        out[o..o + 4].copy_from_slice(&new.to_le_bytes());
    }
    let field = max_len_after(loc, edits)?;
    out[loc.max_len_off..loc.max_len_off + 4].copy_from_slice(&field.to_le_bytes());
    Ok(out)
}

/// The header's maximum-string-length value after `edits`: recomputed when the
/// input's value was exact; otherwise the input's value, raised to the longest
/// string when one now exceeds it. The result is never below the longest
/// string (a reader may size its string buffer from this field).
pub fn max_len_after(loc: &Located, edits: &Edits) -> Result<u32, String> {
    let mut lens: Vec<usize> = loc.header_strings.iter().map(|s| s.raw.len()).collect();
    for (i, n) in &edits.header {
        if let Some(l) = lens.get_mut(*i) {
            *l = n.len();
        }
    }
    let old_max = loc
        .header_strings
        .iter()
        .map(|s| s.raw.len())
        .max()
        .unwrap_or(0);
    let new_max = lens.into_iter().max().unwrap_or(0) as u64;
    let field = u64::from(loc.max_len_field);
    let v = if old_max as u64 == field {
        new_max
    } else {
        field.max(new_max)
    };
    u32::try_from(v).map_err(|_| "max string length overflows u32".to_string())
}
