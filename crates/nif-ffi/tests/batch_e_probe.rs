//! Batch E evidence on real vanilla meshes (ignored: needs `SKYRIM_DATA_PATH`
//! and the vanilla `Skyrim - Meshes0/1.bsa`). Each test asserts the facts the
//! README states about these files, so a decoder change that breaks one fails
//! here instead of leaving the README wrong. (Review continuation: the first
//! draft of this file printed and asserted nothing.)
use nif_header::{NifBlock, NifFile};
use std::path::PathBuf;

fn bsa_bytes(path: &str) -> Vec<u8> {
    let data = PathBuf::from(std::env::var("SKYRIM_DATA_PATH").expect("SKYRIM_DATA_PATH"));
    for a in ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"] {
        if let Ok(b) = bsa_reader::BsaArchive::open(&data.join(a))
            && let Ok(bytes) = b.extract(path)
        {
            return bytes;
        }
    }
    panic!("{path} not in the vanilla mesh BSAs");
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// README `bounds` note 8: the NaN vertices are in the FILE bytes (read at
/// fixed offsets, no decoder), and the decoder agrees: one `lightRays:0`
/// whose 297 positions are all NaN, every other shape finite.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn nan_vertices_are_in_the_file_bytes() {
    let b = bsa_bytes("meshes\\effects\\irkngthandpipeexplosion.nif");
    let nan = 0xffc0_0000u32;
    // Vertex desc at 0x379C, then vertex 0 at 0x37AC and vertex 1 at 0x37CC
    // (32-byte stride): positions are three quiet NaNs.
    let desc = u64::from_le_bytes(b[0x379c..0x37a4].try_into().unwrap());
    assert_eq!(desc, 0x0003_B000_0765_0408, "vertex desc");
    for v in [0x37ac, 0x37cc] {
        for k in 0..3 {
            assert_eq!(u32_at(&b, v + 4 * k), nan, "vertex at {v:#x}, comp {k}");
        }
    }
    let nif = NifFile::from_bytes(&b, "").unwrap();
    let mut nan_shapes = Vec::new();
    for (i, blk) in nif.blocks.iter().enumerate() {
        if let NifBlock::Shape(s) = blk {
            let bad = s
                .verts
                .iter()
                .filter(|v| !v.iter().all(|c| c.is_finite()))
                .count();
            if bad > 0 {
                assert_eq!(bad, s.verts.len(), "#{i}: partly NaN");
                nan_shapes.push((i, s.name.clone(), s.verts.len()));
            }
        }
    }
    assert_eq!(nan_shapes.len(), 1, "{nan_shapes:?}");
    assert_eq!(nan_shapes[0].0, 143);
    assert_eq!(nan_shapes[0].2, 297);
    assert!(
        format!("{:?}", nan_shapes[0].1).contains("lightRays:0"),
        "{nan_shapes:?}"
    );
}

/// Item 4 of the review: the consumer counts MESHES (5 with a
/// `bhkBallSocketConstraintChain`), the library BLOCKS (6):
/// `traptripwire01.nif` carries two chains. Every chain decodes to its end.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn chain_blocks_per_mesh_explain_six_vs_five() {
    let mut total = 0;
    for (p, want) in [
        ("meshes\\traps\\bonealarm01\\trapbonealarmhavok01.nif", 1),
        ("meshes\\traps\\bonealarm02\\trapbonealarmbhavok.nif", 1),
        ("meshes\\traps\\macetrap\\trapmace01.nif", 1),
        ("meshes\\traps\\skullram\\trapskullram01.nif", 1),
        ("meshes\\traps\\tripwire\\traptripwire01.nif", 2),
    ] {
        let nif = NifFile::from_bytes(&bsa_bytes(p), "").unwrap();
        let chains: Vec<_> = nif
            .collision()
            .constraints
            .into_iter()
            .filter(|c| c.kind == "bhkBallSocketConstraintChain")
            .collect();
        assert_eq!(chains.len(), want, "{p}");
        for c in &chains {
            assert_eq!(c.error, None, "{p} #{}", c.block);
            assert!(
                c.chained_entities.as_ref().is_some_and(|e| e.len() >= 2),
                "{p} #{}",
                c.block
            );
        }
        total += chains.len();
    }
    assert_eq!(total, 6);
}

/// Items 2/3: the one vanilla `bhkPlaneShape` is on a SOLID layer (1, static),
/// so it is new solid geometry for occluder-solver: a flat 4-triangle quad
/// (both windings) at z = -0.008418838 m = -0.5892 units, i.e. through its
/// AABB centre (n . x + w = 0), not at +0.5892.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn vanilla_plane_is_solid_and_through_its_box_centre() {
    let p = "meshes\\plants\\switchnodechildren\\slaughterfisheggcluster01_1.nif";
    let nif = NifFile::from_bytes(&bsa_bytes(p), "").unwrap();
    let objs: Vec<_> = nif
        .collision()
        .objects
        .into_iter()
        .filter(|o| o.shape_kinds.iter().any(|k| k == "bhkPlaneShape"))
        .collect();
    assert_eq!(objs.len(), 1);
    let o = &objs[0];
    assert!(o.is_solid());
    assert_eq!(o.body.as_ref().map(|b| b.layer), Some(1));
    assert_eq!(o.tris.len(), 4);
    let z = -0.008_418_838_f32 * 69.991_25;
    for v in o.tris.iter().flatten() {
        assert!((v[2] - z).abs() < 1e-3, "{v:?}");
    }
}

/// Item 2: the 3 vanilla needle hulls (8 points within ~2e-6 m of a segment)
/// come out as a radius capsule, noted in the shape tree, on a NON-solid layer
/// (weapons), so occluder-solver's solid-layer input does not change.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn needle_hulls_are_capsules_on_non_solid_layers() {
    fn notes(n: &nif_header::collision::ShapeNode, out: &mut Vec<String>) {
        out.extend(n.note.clone());
        for c in &n.children {
            notes(c, out);
        }
    }
    for p in [
        "meshes\\weapons\\daedric\\daedricmace.nif",
        "meshes\\weapons\\daedric\\1stpersondaedricmace.nif",
        "meshes\\weapons\\daedric\\1stpersondaedricwaraxe.nif",
    ] {
        let nif = NifFile::from_bytes(&bsa_bytes(p), "").unwrap();
        let mut hit = 0;
        for o in nif.collision().objects {
            let mut n = Vec::new();
            if let Some(t) = &o.shape_tree {
                notes(t, &mut n);
            }
            if n.iter().any(|s| s.starts_with("degenerate hull")) {
                hit += 1;
                assert!(!o.is_solid(), "{p} #{}: solid needle", o.block);
                assert!(!o.tris.is_empty(), "{p} #{}", o.block);
                assert!(
                    n.iter().any(|s| s.contains("collinear")),
                    "{p} #{}: {n:?}",
                    o.block
                );
            }
        }
        assert_eq!(hit, 1, "{p}");
    }
}
