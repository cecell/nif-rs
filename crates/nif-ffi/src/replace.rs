//! `nif_replace_strings` core: bytes + JSON map in, bytes + report out. No FFI
//! in here, so it is directly testable and fuzzable. See `README.md`.
//!
//! The strings in scope are exactly the locations the STRINGS section of
//! `nif_inspect` lists as rewritable: header string table entries, texture-set
//! slots, the effect-shader source texture and `NiStringsExtraData` entries.
//! Block fields that merely REFERENCE a header string (names, text keys, bone
//! LOD names, extra-data strings, behaviour graph files) change by rewriting
//! that one table entry.

use std::collections::HashMap;

use nif_header::edit::{self, Edits, Located, Span, is_non_ascii_utf8};
use nif_header::encode_nif_string;
use serde_json::{Value, json};

use crate::inspect::{self, InspectError, MAX_INPUT_LEN, WHAT_STRINGS, code};

/// Largest accepted `map_json`.
pub const MAX_MAP_LEN: usize = 16 << 20;

/// Result of a successful replacement.
#[derive(Debug)]
pub struct Replaced {
    /// The new file.
    pub bytes: Vec<u8>,
    /// Report (schema in `README.md`).
    pub report: Value,
}

fn err(code: i32, message: impl Into<String>) -> InspectError {
    InspectError {
        code,
        message: message.into(),
    }
}

fn refused(message: impl Into<String>) -> InspectError {
    err(code::REFUSED, message)
}

/// Parse `{"old": "new", ...}` into a case-folded lookup.
fn parse_map(map_json: &str) -> Result<HashMap<String, (String, String)>, InspectError> {
    if map_json.len() > MAX_MAP_LEN {
        return Err(err(
            code::INVALID_MAP,
            format!(
                "map_json is {} bytes; the limit is {MAX_MAP_LEN}",
                map_json.len()
            ),
        ));
    }
    let v: Value = serde_json::from_str(map_json).map_err(|e| {
        err(
            code::INVALID_MAP,
            format!("map_json is not valid JSON: {e}"),
        )
    })?;
    let Value::Object(m) = v else {
        return Err(err(
            code::INVALID_MAP,
            "map_json must be a JSON object of old -> new strings",
        ));
    };
    let mut out: HashMap<String, (String, String)> = HashMap::new();
    for (old, new) in m {
        let Value::String(new) = new else {
            return Err(err(
                code::INVALID_MAP,
                format!("the value for {old:?} is not a string"),
            ));
        };
        if old.is_empty() {
            return Err(err(code::INVALID_MAP, "an empty old string is not allowed"));
        }
        if new.contains('\0') {
            return Err(err(
                code::INVALID_MAP,
                format!("the new string for {old:?} contains a NUL"),
            ));
        }
        let key = old.to_ascii_lowercase();
        if let Some((prev_old, prev_new)) = out.get(&key)
            && *prev_new != new
        {
            return Err(err(
                code::INVALID_MAP,
                format!(
                    "{prev_old:?} and {old:?} are the same string ignoring ASCII case but map to different values"
                ),
            ));
        }
        out.insert(key, (old, new));
    }
    Ok(out)
}

fn encode(new: &str, raw: &[u8], nuls: usize, old: &str) -> Result<Vec<u8>, InspectError> {
    let mut b = encode_nif_string(new, is_non_ascii_utf8(raw)).ok_or_else(|| {
        err(
            code::NOT_REPRESENTABLE,
            format!(
                "replacement {new:?} for {old:?} has a character that Windows-1252 cannot represent"
            ),
        )
    })?;
    b.extend(std::iter::repeat_n(0u8, nuls));
    Ok(b)
}

struct Change {
    location: Value,
    old: String,
    new: String,
}

/// Replace whole strings (ASCII case-insensitive match) in a NIF.
pub fn replace_strings(buf: &[u8], map_json: &str) -> Result<Replaced, InspectError> {
    replace_strings_with(buf, map_json, &|_| {})
}

/// [`replace_strings`] with a hook that may damage the rebuilt bytes BEFORE
/// the read-back checks run. Test support only: it proves the checks fire.
#[doc(hidden)]
pub fn replace_strings_with(
    buf: &[u8],
    map_json: &str,
    tamper: &dyn Fn(&mut Vec<u8>),
) -> Result<Replaced, InspectError> {
    let map = parse_map(map_json)?;
    // Gates format, size, counts and parse exactly as nif_inspect does.
    let before = inspect::inspect(buf, WHAT_STRINGS)?;
    let loc = edit::locate(buf).map_err(|e| err(code::PARSE, e.to_string()))?;

    let hdr_json = before["strings"]["header"]
        .as_array()
        .ok_or_else(|| refused("internal: no header strings in the inspection"))?;
    if hdr_json.len() != loc.header_strings.len()
        || hdr_json
            .iter()
            .zip(&loc.header_strings)
            .any(|(j, s)| j["value"].as_str() != Some(s.text.as_str()))
    {
        return Err(refused(
            "internal: the byte-level string locations disagree with the decoded string table",
        ));
    }

    let mut edits = Edits::default();
    let mut changes: Vec<Change> = Vec::new();
    // Expected new texts for the verification pass.
    let mut header_new: HashMap<usize, String> = HashMap::new();
    let mut inline_new: HashMap<usize, String> = HashMap::new();

    // Bound the replacement bytes held at once: a large new string matched by
    // many locations would otherwise be encoded once per match before the
    // output-size check in `rebuild` ever runs.
    let mut budget = MAX_INPUT_LEN;
    let mut charge = |new: &str, nuls: usize| -> Result<(), InspectError> {
        // UTF-8 length >= the Windows-1252 length, so this over-counts safely.
        match budget.checked_sub(new.len().saturating_add(nuls)) {
            Some(rest) => {
                budget = rest;
                Ok(())
            }
            None => Err(refused(format!(
                "the replacements would exceed the {MAX_INPUT_LEN} byte output limit"
            ))),
        }
    };
    for (i, s) in loc.header_strings.iter().enumerate() {
        if let Some((_, new)) = map.get(&s.text.to_ascii_lowercase()) {
            charge(new, 0)?;
            let bytes = encode(new, &s.raw, 0, &s.text)?;
            if bytes != s.raw {
                edits.header.push((i, bytes));
                header_new.insert(i, new.clone());
                changes.push(Change {
                    location: json!({ "kind": "header", "index": i }),
                    old: s.text.clone(),
                    new: new.clone(),
                });
            }
        }
    }
    for (j, s) in loc.inline.iter().enumerate() {
        if let Some((_, new)) = map.get(&s.text.to_ascii_lowercase()) {
            charge(new, s.trailing_nuls)?;
            let bytes = encode(new, &s.raw, s.trailing_nuls, &s.text)?;
            if bytes != s.raw {
                edits.inline.push((j, bytes));
                inline_new.insert(j, new.clone());
                changes.push(Change {
                    location: json!({ "kind": "block", "block": s.block,
                                      "block_type": s.block_type, "field": s.field }),
                    old: s.text.clone(),
                    new: new.clone(),
                });
            }
        }
    }
    let mut refused_list = Vec::new();
    for u in &loc.unlocatable {
        if map.contains_key(&u.text.to_ascii_lowercase()) {
            refused_list.push(json!({
                "location": { "kind": "block", "block": u.block,
                              "block_type": u.block_type, "field": u.field },
                "value": u.text,
                "reason": u.reason,
            }));
        }
    }

    let bytes = if edits.header.is_empty() && edits.inline.is_empty() {
        buf.to_vec()
    } else {
        let mut out = edit::rebuild(buf, &loc, &edits, MAX_INPUT_LEN).map_err(refused)?;
        tamper(&mut out);
        verify(buf, &out, &loc, &edits, &before, &header_new, &inline_new)?;
        out
    };

    let report = json!({
        "replaced_count": changes.len(),
        "replacements": changes.iter().map(|c| json!({
            "location": c.location, "old": c.old, "new": c.new,
        })).collect::<Vec<_>>(),
        "refused": refused_list,
        "skipped_blocks": loc.skipped.iter().map(|s| json!({
            "block": s.block, "block_type": s.block_type, "reason": s.reason,
        })).collect::<Vec<_>>(),
        "input_len": buf.len(),
        "output_len": bytes.len(),
    });
    Ok(Replaced { bytes, report })
}

/// Independent checks on a rebuilt file; any failure refuses the write.
fn verify(
    buf: &[u8],
    out: &[u8],
    loc: &Located,
    edits: &Edits,
    before: &Value,
    header_new: &HashMap<usize, String>,
    inline_new: &HashMap<usize, String>,
) -> Result<(), InspectError> {
    // 1. The result parses and inspects.
    let after = inspect::inspect(out, WHAT_STRINGS)
        .map_err(|e| refused(format!("the result does not re-parse: {}", e.message)))?;
    let loc2 =
        edit::locate(out).map_err(|e| refused(format!("the result does not re-parse: {e}")))?;

    // 2. Same shape: block count and types; sizes equal except changed blocks.
    if loc2.block_types != loc.block_types {
        return Err(refused("the result's block types differ from the input's"));
    }
    if loc2.header_strings.len() != loc.header_strings.len()
        || loc2.inline.len() != loc.inline.len()
        || loc2.unlocatable.len() != loc.unlocatable.len()
        || loc2.skipped != loc.skipped
    {
        return Err(refused(
            "the result's string counts differ from the input's",
        ));
    }
    // The maximum-string-length field: exactly the value `rebuild` computes,
    // and never below the longest header string.
    let want_max = edit::max_len_after(loc, edits).map_err(refused)?;
    let longest = loc2
        .header_strings
        .iter()
        .map(|s| s.raw.len())
        .max()
        .unwrap_or(0);
    if loc2.max_len_field != want_max || (loc2.max_len_field as usize) < longest {
        return Err(refused(format!(
            "the result's maximum string length is {}; expected {want_max} (longest string {longest})",
            loc2.max_len_field
        )));
    }
    let mut expect_size: Vec<i64> = loc.block_sizes.iter().map(|&s| i64::from(s)).collect();
    for (j, new) in &edits.inline {
        expect_size[loc.inline[*j].block] += new.len() as i64 - loc.inline[*j].raw.len() as i64;
    }
    for (b, (&got, &want)) in loc2.block_sizes.iter().zip(&expect_size).enumerate() {
        if i64::from(got) != want {
            return Err(refused(format!(
                "block {b} size is {got} in the result; expected {want}"
            )));
        }
    }

    // 3. Each edited string reads back as exactly the requested text; every
    //    other string reads back byte-identical.
    let hdr_edit: HashMap<usize, &Vec<u8>> = edits.header.iter().map(|(i, b)| (*i, b)).collect();
    let inl_edit: HashMap<usize, &Vec<u8>> = edits.inline.iter().map(|(i, b)| (*i, b)).collect();
    for (i, (a, b)) in loc
        .header_strings
        .iter()
        .zip(&loc2.header_strings)
        .enumerate()
    {
        match hdr_edit.get(&i) {
            Some(new) => {
                if b.raw != **new || Some(&b.text) != header_new.get(&i) {
                    return Err(refused(format!(
                        "header string {i} does not read back as {:?} (encoding ambiguity)",
                        header_new[&i]
                    )));
                }
            }
            None if a.raw != b.raw => {
                return Err(refused(format!("header string {i} changed unexpectedly")));
            }
            None => {}
        }
    }
    for (j, (a, b)) in loc.inline.iter().zip(&loc2.inline).enumerate() {
        if a.block != b.block || a.field != b.field {
            return Err(refused(
                "the result's string locations differ from the input's",
            ));
        }
        match inl_edit.get(&j) {
            Some(new) => {
                if b.raw != **new || Some(&b.text) != inline_new.get(&j) {
                    return Err(refused(format!(
                        "block {} {} does not read back as {:?} (encoding ambiguity)",
                        a.block, a.field, inline_new[&j]
                    )));
                }
            }
            None if a.raw != b.raw => {
                return Err(refused(format!(
                    "block {} {} changed unexpectedly",
                    a.block, a.field
                )));
            }
            None => {}
        }
    }

    // 4. The STRINGS list is the input's with exactly the requested changes.
    let mut expected = before["strings"].clone();
    let inline_idx: HashMap<(usize, &str), usize> = loc
        .inline
        .iter()
        .enumerate()
        .map(|(j, s)| ((s.block, s.field.as_str()), j))
        .collect();
    if let Some(h) = expected["header"].as_array_mut() {
        for (i, e) in h.iter_mut().enumerate() {
            if let Some(n) = header_new.get(&i) {
                e["value"] = json!(n);
            }
        }
    }
    if let Some(bl) = expected["blocks"].as_array_mut() {
        for e in bl.iter_mut() {
            let new = if let Some(si) = e["string_index"].as_u64() {
                header_new.get(&(si as usize))
            } else {
                let key = (
                    e["block"].as_u64().unwrap_or(u64::MAX) as usize,
                    e["field"].as_str().unwrap_or(""),
                );
                inline_idx.get(&key).and_then(|j| inline_new.get(j))
            };
            if let Some(n) = new {
                e["value"] = json!(n);
            }
        }
    }
    if expected != after["strings"] {
        return Err(refused(
            "re-inspecting the result does not give the input's STRINGS list with exactly the requested changes",
        ));
    }

    // 5. Every byte outside the changed strings, the block-size table and the
    //    max-string-length field is identical.
    let mut regions_in: Vec<Span> = vec![
        Span {
            start: loc.block_sizes_off,
            end: loc.block_sizes_off + 4 * loc.block_sizes.len(),
        },
        Span {
            start: loc.max_len_off,
            end: loc.max_len_off + 4,
        },
    ];
    let mut regions_out = regions_in.clone();
    for (i, _) in &edits.header {
        regions_in.push(loc.header_strings[*i].span);
        regions_out.push(loc2.header_strings[*i].span);
    }
    for (j, _) in &edits.inline {
        regions_in.push(loc.inline[*j].span);
        regions_out.push(loc2.inline[*j].span);
    }
    let gaps = |data: &[u8], mut r: Vec<Span>| -> Vec<u8> {
        r.sort_by_key(|s| s.start);
        let mut g = Vec::with_capacity(data.len());
        let mut at = 0;
        for s in r {
            g.extend_from_slice(&data[at..s.start]);
            at = s.end;
        }
        g.extend_from_slice(&data[at..]);
        g
    };
    if gaps(buf, regions_in) != gaps(out, regions_out) {
        return Err(refused(
            "bytes outside the changed strings differ between input and result",
        ));
    }
    Ok(())
}
