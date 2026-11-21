//! Batch E diagnostics (ignored): raw evidence for the non-finite-vertex meshes
//! and the 8-vertex convex hulls. Needs `SKYRIM_DATA_PATH`.
use nif_header::{NifBlock, NifFile};
use std::path::PathBuf;

/// Review: chain blocks per mesh for the consumer's 5 chain meshes, and the
/// one vanilla bhkPlaneShape (size, layer).
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn probe_chain_and_plane() {
    let mut total = 0;
    for p in [
        "meshes\\traps\\bonealarm01\\trapbonealarmhavok01.nif",
        "meshes\\traps\\bonealarm02\\trapbonealarmbhavok.nif",
        "meshes\\traps\\macetrap\\trapmace01.nif",
        "meshes\\traps\\skullram\\trapskullram01.nif",
        "meshes\\traps\\tripwire\\traptripwire01.nif",
    ] {
        let nif = NifFile::from_bytes(&bsa_bytes(p).unwrap(), "").unwrap();
        let n = nif
            .collision()
            .constraints
            .iter()
            .filter(|c| c.kind == "bhkBallSocketConstraintChain")
            .count();
        total += n;
        eprintln!("{p}: {n} chain block(s)");
    }
    eprintln!("chain blocks in the 5 meshes: {total}");
    let p = "meshes\\plants\\switchnodechildren\\slaughterfisheggcluster01_1.nif";
    let nif = NifFile::from_bytes(&bsa_bytes(p).unwrap(), "").unwrap();
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Other { block_type, raw } = b
            && block_type == "bhkPlaneShape"
        {
            let w: Vec<f32> = raw[16..]
                .chunks(4)
                .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                .collect();
            eprintln!("{p} #{i} plane: normal/constant/half/centre {w:?}");
        }
    }
    for o in nif.collision().objects {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in o.tris.iter().flatten() {
            for a in 0..3 {
                lo[a] = lo[a].min(v[a]);
                hi[a] = hi[a].max(v[a]);
            }
        }
        eprintln!(
            "  object #{} solid={} layer={:?} kinds={:?} tris={} box {lo:?}..{hi:?}",
            o.block,
            o.is_solid(),
            o.body.as_ref().map(|b| b.layer),
            o.shape_kinds,
            o.tris.len()
        );
    }
}

fn bsa_bytes(path: &str) -> Option<Vec<u8>> {
    let data = PathBuf::from(std::env::var("SKYRIM_DATA_PATH").ok()?);
    for a in ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"] {
        if let Ok(b) = bsa_reader::BsaArchive::open(&data.join(a))
            && let Ok(bytes) = b.extract(path)
        {
            return Some(bytes);
        }
    }
    None
}

#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn probe_non_finite() {
    for p in [
        "meshes\\effects\\irkngthandpipeexplosion.nif",
        "meshes\\magic\\explosionatronachstormattack.nif",
        "meshes\\magic\\explosionilusiondark01.nif",
        "meshes\\effects\\tg08irkngthandmercershockwave.nif",
        "meshes\\magic\\tg08irkngthandmercershockwave.nif",
    ] {
        let Some(bytes) = bsa_bytes(p) else {
            eprintln!("{p}: not found");
            continue;
        };
        let pat = [0u8, 0, 0xc0, 0xff, 0, 0, 0xc0, 0xff, 0, 0, 0xc0, 0xff];
        if let Some(off) = bytes.windows(12).position(|w| w == pat) {
            let hex: Vec<String> = bytes[off..off + 48]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            eprintln!(
                "{p}: first NaN triple at file offset {off}: {}",
                hex.join(" ")
            );
        }
        let nif = NifFile::from_bytes(&bytes, "").unwrap();
        for (i, b) in nif.blocks.iter().enumerate() {
            if let NifBlock::Shape(s) = b {
                let bad: Vec<usize> = s
                    .verts
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| !v.iter().all(|c| c.is_finite()))
                    .map(|(k, _)| k)
                    .collect();
                if s.verts.is_empty() {
                    continue;
                }
                eprintln!(
                    "{p} #{i} {} {:?} verts={} nonfinite={} first={:?}",
                    s.block_type,
                    s.name,
                    s.verts.len(),
                    bad.len(),
                    bad.first()
                );
                if let Some(&k) = bad.first() {
                    let v = s.verts[k];
                    eprintln!(
                        "   vert {k}: {:?} bits {:08x} {:08x} {:08x}; prev {:?}; next {:?}",
                        v,
                        v[0].to_bits(),
                        v[1].to_bits(),
                        v[2].to_bits(),
                        k.checked_sub(1).map(|j| s.verts[j]),
                        s.verts.get(k + 1)
                    );
                }
            }
        }
    }
}

/// Writes the named vanilla meshes to cargo's per-target temp dir so their
/// bytes can be read with a hex dump, independently of our decoder (review,
/// Batch E), and dumps the phantom / chain / breakable blocks word by word.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH), writes to CARGO_TARGET_TMPDIR"]
fn probe_extract() {
    let out = env!("CARGO_TARGET_TMPDIR");
    eprintln!("writing to {out}");
    for p in [
        "meshes\\effects\\irkngthandpipeexplosion.nif",
        "meshes\\critters\\bee\\critterbeehive.nif",
        "meshes\\traps\\macetrap\\trapmace01.nif",
        "meshes\\actors\\atronachflame\\character assets\\skeleton.nif",
    ] {
        let Some(bytes) = bsa_bytes(p) else {
            eprintln!("{p}: not found");
            continue;
        };
        let name = p.rsplit('\\').next().unwrap();
        std::fs::write(PathBuf::from(&out).join(name), &bytes).unwrap();
        let nif = NifFile::from_bytes(&bytes, "").unwrap();
        for (i, b) in nif.blocks.iter().enumerate() {
            if let NifBlock::Other { block_type, raw } = b
                && matches!(
                    block_type.as_str(),
                    "bhkSimpleShapePhantom"
                        | "bhkBallSocketConstraintChain"
                        | "bhkBreakableConstraint"
                )
            {
                let words: Vec<String> = raw
                    .chunks(4)
                    .map(|c| {
                        if c.len() == 4 {
                            let u = u32::from_le_bytes(c.try_into().unwrap());
                            format!("{u:08x}({})", f32::from_bits(u))
                        } else {
                            format!("{c:02x?}")
                        }
                    })
                    .collect();
                eprintln!(
                    "{name} #{i} {block_type} len={}: {}",
                    raw.len(),
                    words.join(" ")
                );
            }
        }
    }
}

#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn probe_hulls() {
    for p in [
        "meshes\\weapons\\daedric\\daedricmace.nif",
        "meshes\\weapons\\daedric\\1stpersondaedricmace.nif",
        "meshes\\weapons\\daedric\\1stpersondaedricwaraxe.nif",
    ] {
        let Some(bytes) = bsa_bytes(p) else {
            eprintln!("{p}: not found");
            continue;
        };
        let nif = NifFile::from_bytes(&bytes, "").unwrap();
        for (i, b) in nif.blocks.iter().enumerate() {
            if let NifBlock::Other { block_type, raw } = b
                && block_type == "bhkConvexVerticesShape"
            {
                let rd = |o: usize| f32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
                let nv = u32::from_le_bytes(raw[32..36].try_into().unwrap()) as usize;
                eprintln!("{p} #{i} nv={nv} len={}", raw.len());
                for k in 0..nv {
                    let o = 36 + k * 16;
                    eprintln!(
                        "  v{k}: {:e} {:e} {:e} {:e}",
                        rd(o),
                        rd(o + 4),
                        rd(o + 8),
                        rd(o + 12)
                    );
                }
            }
        }
    }
}
