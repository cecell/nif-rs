//! Typed extra-data decode (BSXFlags, strings, inventory marker, bound,
//! furniture markers, behaviour graph, ...) and the `NiObjectNET` /
//! `NiAVObject` links that say which scene object owns which extra data.
//!
//! Layouts are `nif.xml` (Skyrim LE = BS version 83, SE = 100; they do not
//! differ for any block decoded here: `BS_GT_FO3` is `bsver > 34`, so a
//! `FurniturePosition` is `offset, heading, animation type, entry properties`
//! in both). Extra-data blocks are kept as [`NifBlock::Other`] raw bytes by the
//! main parser; this module decodes them on demand.

use crate::NifFile;
use crate::blockread::{BlockDecodeError, Rd};
use crate::blocks::NifBlock;

/// What a node / shape block points at besides its children.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectLinks {
    /// `NiObjectNET` extra-data block refs (`-1` entries are possible).
    pub extra_data_refs: Vec<i32>,
    /// `NiObjectNET` controller ref (`-1` = none).
    pub controller_ref: i32,
    /// `NiAVObject` collision-object ref (`-1` = none).
    pub collision_ref: i32,
    /// `BSValueNode` payload; `None` for every other block type.
    pub value_node: Option<ValueNodeData>,
    /// The fields a node type adds after the `NiNode` body (switch index, LOD
    /// data ref, range bytes, ...); `None` for a non-node block, and for a node
    /// whose tail did not decode to exactly the block end (see `node_tail_error`).
    pub node_tail: Option<NodeTail>,
    /// Why a node block's tail was not decoded (stray bytes, truncated, or a
    /// type whose tail layout is not implemented); `None` when it decoded or the
    /// block is not a node. The refs above are valid either way.
    pub node_tail_error: Option<String>,
}

/// Type-specific node fields (nif.xml, bsver 83 / 100); each is `None` for a
/// node type that does not carry it. A switch / LOD node's children are ALL
/// included in BOUNDS / VBO / INTERSECT (the game shows one child at a time:
/// `switch_index` is the active one; an `NiLODNode` picks by distance through
/// its `lod_data_ref` block), so a consumer wanting the active child reads this.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NodeTail {
    /// `NiSwitchFlags` (bit 0 update only visible, bit 1 update controllers).
    pub switch_flags: Option<u16>,
    /// `NiSwitchNode` active child index (position in the children list).
    pub switch_index: Option<u32>,
    /// `NiLODNode` LOD level data block ref (decoded by [`NifFile::lod_ranges`]).
    pub lod_data_ref: Option<i32>,
    /// `BSRangeNode` (and Blast / DamageStage / Debris) min, max, current.
    pub range: Option<[u8; 3]>,
    /// `NiBillboardNode` mode.
    pub billboard_mode: Option<u16>,
    /// `BSMultiBoundNode` multi-bound block ref.
    pub multi_bound_ref: Option<i32>,
    /// `BSMultiBoundNode` culling mode (`BSCPCullingType`).
    pub culling_mode: Option<u32>,
}

/// The two fields a `BSValueNode` adds to a `NiNode` (an addon node's index
/// is its `value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueNodeData {
    /// `Value` (the addon-node index an `ADDN` record refers to).
    pub value: u32,
    /// `BSValueNodeFlags`: bit 0 BillboardWorldZ, bit 1 UsePlayerAdjust.
    pub flags: u8,
}

/// Decode the `NiObjectNET` + `NiAVObject` prefix of a node or shape block
/// (and, for a `BSValueNode`, the trailing value + flags).
pub(crate) fn parse_object_links(
    block: usize,
    type_name: &str,
    raw: &[u8],
) -> Result<ObjectLinks, BlockDecodeError> {
    let mut r = Rd::new(block, type_name, raw);
    let _name = r.i32()?;
    let n_extra = r.u32()?;
    let mut extra_data_refs = Vec::new();
    for _ in 0..n_extra {
        extra_data_refs.push(r.i32()?);
    }
    let controller_ref = r.i32()?;
    // flags (u16 + 2 pad), translation, rotation, scale
    r.skip(4 + 12 + 36 + 4)?;
    let collision_ref = r.i32()?;
    let mut value_node = None;
    let mut node_tail = None;
    let mut node_tail_error = None;
    if crate::parser::is_node_type(type_name) {
        let n_children = r.u32()?;
        r.skip_items(n_children, 4)?;
        let n_effects = r.u32()?; // NI_BS_LT_FO4: Skyrim streams always have it
        r.skip_items(n_effects, 4)?;
        // The tail is decoded on its own: a tail that does not end EXACTLY at
        // the block end (or that runs short) drops only the tail, never the
        // extra-data / controller / collision refs above, and is recorded in
        // `node_tail_error` so a consumer reports it instead of guessing.
        match parse_node_tail(&mut r, type_name) {
            Ok((t, v)) if r.remaining() == 0 => {
                node_tail = Some(t);
                value_node = v;
            }
            Ok(_) => {
                node_tail_error = Some(format!(
                    "{} bytes after the {type_name} fields",
                    r.remaining()
                ));
            }
            Err(e) => node_tail_error = Some(e.to_string()),
        }
    }
    Ok(ObjectLinks {
        extra_data_refs,
        controller_ref,
        collision_ref,
        value_node,
        node_tail,
        node_tail_error,
    })
}

/// The fields `type_name` adds after the `NiNode` body (nif.xml, version
/// 20.2.0.7, bsver 83 / 100). The caller checks that they end at the block end.
fn parse_node_tail(
    r: &mut Rd<'_>,
    type_name: &str,
) -> Result<(NodeTail, Option<ValueNodeData>), BlockDecodeError> {
    let mut t = NodeTail::default();
    let mut value_node = None;
    match type_name {
        "BSValueNode" => {
            value_node = Some(ValueNodeData {
                value: r.u32()?,
                flags: r.u8()?,
            });
        }
        "NiSwitchNode" | "NiLODNode" => {
            t.switch_flags = Some(r.u16()?); // since 10.1.0.0
            t.switch_index = Some(r.u32()?);
            if type_name == "NiLODNode" {
                // LOD Center / LOD Levels end at 10.0.1.0; the ref starts at 10.1.0.0.
                t.lod_data_ref = Some(r.i32()?);
            }
        }
        "BSRangeNode" | "BSBlastNode" | "BSDamageStage" | "BSDebrisNode" => {
            t.range = Some([r.u8()?, r.u8()?, r.u8()?]);
        }
        "BSMultiBoundNode" => {
            t.multi_bound_ref = Some(r.i32()?);
            t.culling_mode = Some(r.u32()?); // BS_GTE_SKY
        }
        "BSOrderedNode" => {
            r.skip(16 + 1)?; // alpha sort bound (Vector4) + static bound (bool)
        }
        "NiSortAdjustNode" => {
            r.skip(4)?; // sorting mode (uint); the accumulator ref ends at 20.0.0.3
        }
        "NiBillboardNode" => {
            t.billboard_mode = Some(r.u16()?); // since 10.1.0.0
        }
        "BSTreeNode" => {
            let n1 = r.u32()?;
            r.skip_items(n1, 4)?;
            let n2 = r.u32()?;
            r.skip_items(n2, 4)?;
        }
        "BSMasterParticleSystem" => {
            r.skip(2)?; // max emitter objects
            let n = r.u32()?;
            r.skip_items(n, 4)?;
        }
        // Fallout 76 only (nif.xml `#F76#`): a BSMultiBoundNode followed by an
        // instance array whose element layout is not decoded. The NiNode body
        // still places the children; the tail is refused, so it is reported.
        "BSDistantObjectInstancedNode" => {
            return r.malformed("BSDistantObjectInstancedNode tail not decoded (Fallout 76 type)");
        }
        // NiNode, BSFadeNode, NiBone, NiCollisionSwitch, AvoidNode,
        // RootCollisionNode, NiBSAnimationNode, NiBSParticleNode,
        // BSLeafAnimNode, JPSJigsawNode: nif.xml adds no field.
        _ => {}
    }
    Ok((t, value_node))
}

/// A decoded `NiRangeLODData` block (nif.xml): the LOD center and one
/// `[near, far]` distance range per LOD level, in the `NiLODNode`'s children
/// order (level `i` is child `i`).
#[derive(Debug, Clone, PartialEq)]
pub struct RangeLodData {
    /// `LOD Center` (Vector3), in the LOD node's space.
    pub center: [f32; 3],
    /// `LOD Levels`: `[near extent, far extent]` per level.
    pub ranges: Vec<[f32; 2]>,
}

/// Decode an `NiRangeLODData` body; the fields must end exactly at its end.
pub fn parse_range_lod_data(block: usize, raw: &[u8]) -> Result<RangeLodData, BlockDecodeError> {
    let mut r = Rd::new(block, "NiRangeLODData", raw);
    let center = r.v3()?;
    let n = r.u32()?;
    let mut ranges = Vec::new();
    for _ in 0..n {
        ranges.push([r.f32()?, r.f32()?]);
    }
    if r.remaining() != 0 {
        return r.malformed(format!("{} bytes after the LOD levels", r.remaining()));
    }
    Ok(RangeLodData { center, ranges })
}

impl NifFile {
    /// The `NiRangeLODData` an `NiLODNode` block points at, decoded. `None` when
    /// `node` is not an `NiLODNode`, has no data ref, or the ref names a block
    /// of another type (`NiScreenLODData`); `Some(Err)` when it does not decode.
    pub fn lod_ranges(&self, node: usize) -> Option<Result<RangeLodData, BlockDecodeError>> {
        let r = self
            .object_links
            .get(node)?
            .as_ref()?
            .node_tail?
            .lod_data_ref?;
        let idx = usize::try_from(r).ok()?;
        match self.blocks.get(idx)? {
            NifBlock::Other { block_type, raw } if block_type == "NiRangeLODData" => {
                Some(parse_range_lod_data(idx, raw))
            }
            _ => None,
        }
    }
}

/// One `FurniturePosition` (`BSFurnitureMarker[Node]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FurniturePosition {
    /// Offset in the marker's space (NIF units).
    pub offset: [f32; 3],
    /// Rotation about z in radians.
    pub heading: f32,
    /// `AnimationType`: 1 Sit, 2 Sleep, 4 Lean.
    pub animation_type: u16,
    /// `FurnitureEntryPoints` bits: 0 Front, 1 Behind, 2 Right, 3 Left, 4 Up.
    pub entry_points: u16,
}

/// Names of the set `FurnitureEntryPoints` bits, in bit order (an unnamed set
/// bit is reported as `"bit<N>"`).
pub fn entry_point_names(bits: u16) -> Vec<String> {
    const NAMES: [&str; 5] = ["Front", "Behind", "Right", "Left", "Up"];
    (0..16)
        .filter(|b| bits & (1 << b) != 0)
        .map(|b| {
            NAMES
                .get(b)
                .map_or_else(|| format!("bit{b}"), |n| n.to_string())
        })
        .collect()
}

/// `AnimationType` name (`"Unknown(N)"` for values nif.xml does not name).
pub fn animation_type_name(v: u16) -> String {
    match v {
        1 => "Sit".into(),
        2 => "Sleep".into(),
        4 => "Lean".into(),
        other => format!("Unknown({other})"),
    }
}

/// Names of the set `BSXFlags` bits (Skyrim names, nif.xml).
pub fn bsx_flag_names(flags: u32) -> Vec<&'static str> {
    const NAMES: [&str; 14] = [
        "Animated",
        "Havok",
        "Ragdoll",
        "Complex",
        "Addon",
        "EditorMarker",
        "Dynamic",
        "Articulated",
        "IKTarget",
        "ExternalEmit",
        "MagicShaderParticles",
        "Lights",
        "Breakable",
        "SearchedBreakable",
    ];
    NAMES
        .iter()
        .enumerate()
        .filter(|(b, _)| flags & (1 << b) != 0)
        .map(|(_, n)| *n)
        .collect()
}

/// Decoded payload of one extra-data block.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtraDataPayload {
    /// `BSXFlags` (name `BSX`).
    BsxFlags {
        /// The flag word.
        flags: u32,
    },
    /// `NiIntegerExtraData`.
    Integer {
        /// The value.
        value: u32,
    },
    /// `NiBooleanExtraData`.
    Boolean {
        /// The value.
        value: bool,
    },
    /// `NiFloatExtraData`.
    Float {
        /// The value.
        value: f32,
    },
    /// `NiStringExtraData`.
    String {
        /// Header string-table index of the value (`-1` = none).
        string_index: i32,
        /// The resolved string (empty if the index is invalid).
        value: String,
    },
    /// `NiStringsExtraData`.
    Strings {
        /// The inline strings, in order.
        values: Vec<String>,
    },
    /// `BSInvMarker`: inventory view rotation (raw shorts, /1000 radians in
    /// the engine) and zoom.
    InvMarker {
        /// Rotation X, Y, Z as stored.
        rotation: [u16; 3],
        /// Zoom factor.
        zoom: f32,
    },
    /// `BSBound`.
    Bound {
        /// Box centre.
        center: [f32; 3],
        /// Half-extents ("dimensions from centre").
        half_extents: [f32; 3],
    },
    /// `BSFurnitureMarker` / `BSFurnitureMarkerNode`.
    FurnitureMarker {
        /// The marker positions.
        positions: Vec<FurniturePosition>,
    },
    /// `BSBehaviorGraphExtraData`.
    BehaviorGraph {
        /// Header string-table index of the .hkx path (`-1` = none).
        file_index: i32,
        /// The resolved path.
        file: String,
        /// `Controls Base Skeleton`.
        controls_base_skeleton: bool,
    },
    /// `NiTextKeyExtraData`: animation text keys (`Key<string>`, linear).
    TextKeys {
        /// The keys, in order.
        keys: Vec<TextKey>,
    },
    /// `BSBoneLODExtraData`.
    BoneLod {
        /// One entry per bone LOD.
        bones: Vec<BoneLod>,
    },
    /// `BSDecalPlacementVectorExtraData` (a `NiFloatExtraData`): the float
    /// and the number of points in each vector block (points and normals
    /// themselves are not reported).
    DecalPlacement {
        /// The inherited `NiFloatExtraData` value.
        value: f32,
        /// Points per vector block.
        vector_counts: Vec<u16>,
    },
    /// `NiBinaryExtraData`: only the size of the byte array is reported.
    Binary {
        /// `Data Size`.
        data_len: usize,
    },
    /// `BSDistantObjectLargeRefExtraData` (SE).
    LargeRef {
        /// `Large Ref`.
        large_ref: bool,
    },
    /// `BSClothExtraData`: opaque cloth data, only its size is reported.
    Cloth {
        /// Total block body size in bytes.
        byte_len: usize,
    },
    /// An extra-data block of a type this module does not decode.
    Unknown {
        /// Total block body size in bytes.
        byte_len: usize,
    },
}

/// One `NiTextKeyExtraData` key.
#[derive(Debug, Clone, PartialEq)]
pub struct TextKey {
    /// Time in seconds.
    pub time: f32,
    /// Header string-table index of the text (`-1` = none).
    pub string_index: i32,
    /// The resolved text (empty if the index is invalid).
    pub value: String,
}

/// One `BSBoneLODExtraData` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct BoneLod {
    /// LOD distance.
    pub distance: u32,
    /// Header string-table index of the bone name.
    pub name_index: i32,
    /// The resolved bone name.
    pub name: String,
}

/// One extra-data block with its owners.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtraDataBlock {
    /// Block index.
    pub block: usize,
    /// Block type string.
    pub block_type: String,
    /// Header string-table index of the block's `Name` (`-1` = none or the
    /// type has no name field).
    pub name_index: i32,
    /// Resolved name (empty when none).
    pub name: String,
    /// Block indices of the nodes / shapes whose extra-data list names this
    /// block, in block order (empty when nothing references it).
    pub owners: Vec<usize>,
    /// Decoded payload.
    pub payload: ExtraDataPayload,
    /// Set when the payload decode failed (the payload is then `Unknown`).
    pub error: Option<String>,
}

/// A `BSValueNode` (addon node).
#[derive(Debug, Clone, PartialEq)]
pub struct AddonNode {
    /// Block index.
    pub block: usize,
    /// Node name.
    pub name: String,
    /// Block type (always `BSValueNode`).
    pub block_type: String,
    /// `Value`: the addon-node index.
    pub value: u32,
    /// `BSValueNodeFlags`.
    pub flags: u8,
}

/// One furniture position with the block it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct FurnitureMarkerEntry {
    /// Block index of the `BSFurnitureMarker[Node]`.
    pub block: usize,
    /// Position index within the block.
    pub index: usize,
    /// The position.
    pub position: FurniturePosition,
}

/// Everything [`NifFile::extra_data`] reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtraDataInfo {
    /// Every extra-data block, in block order.
    pub blocks: Vec<ExtraDataBlock>,
    /// Every `BSValueNode`, in block order.
    pub addon_nodes: Vec<AddonNode>,
    /// Every furniture position, in block order.
    pub furniture_markers: Vec<FurnitureMarkerEntry>,
}

/// Block types that are extra data although their name does not end in
/// `ExtraData`.
fn is_extra_data_type(t: &str) -> bool {
    t.ends_with("ExtraData")
        || matches!(
            t,
            "BSBound"
                | "BSFurnitureMarker"
                | "BSFurnitureMarkerNode"
                | "BSInvMarker"
                | "BSXFlags"
                | "BSConnectPoint::Parents"
                | "BSConnectPoint::Children"
        )
}

fn resolve(strings: &[String], idx: i32) -> String {
    usize::try_from(idx)
        .ok()
        .and_then(|u| strings.get(u))
        .cloned()
        .unwrap_or_default()
}

/// Decode one extra-data body. Returns `(name_index, payload)`.
pub(crate) fn decode_extra_data(
    block: usize,
    ty: &str,
    raw: &[u8],
    strings: &[String],
) -> Result<(i32, ExtraDataPayload), BlockDecodeError> {
    let mut r = Rd::new(block, ty, raw);
    if ty == "BSClothExtraData" {
        // BSExtraData: no name field.
        return Ok((
            -1,
            ExtraDataPayload::Cloth {
                byte_len: raw.len(),
            },
        ));
    }
    let name_index = r.i32()?;
    let payload = match ty {
        "BSXFlags" => ExtraDataPayload::BsxFlags { flags: r.u32()? },
        "NiIntegerExtraData" => ExtraDataPayload::Integer { value: r.u32()? },
        "NiBooleanExtraData" => ExtraDataPayload::Boolean {
            value: r.u8()? != 0,
        },
        "NiFloatExtraData" => ExtraDataPayload::Float { value: r.f32()? },
        "NiStringExtraData" => {
            let string_index = r.i32()?;
            ExtraDataPayload::String {
                string_index,
                value: resolve(strings, string_index),
            }
        }
        "NiStringsExtraData" => {
            let n = r.u32()?;
            let mut values = Vec::new();
            for _ in 0..n {
                let len = r.u32()? as usize;
                let bytes = r.take(len)?;
                values.push(crate::decode_nif_string(bytes));
            }
            ExtraDataPayload::Strings { values }
        }
        "BSInvMarker" => ExtraDataPayload::InvMarker {
            rotation: [r.u16()?, r.u16()?, r.u16()?],
            zoom: r.f32()?,
        },
        "BSBound" => ExtraDataPayload::Bound {
            center: r.v3()?,
            half_extents: r.v3()?,
        },
        "BSFurnitureMarker" | "BSFurnitureMarkerNode" => {
            let n = r.u32()?;
            let mut positions = Vec::new();
            for _ in 0..n {
                positions.push(FurniturePosition {
                    offset: r.v3()?,
                    heading: r.f32()?,
                    animation_type: r.u16()?,
                    entry_points: r.u16()?,
                });
            }
            ExtraDataPayload::FurnitureMarker { positions }
        }
        "BSBehaviorGraphExtraData" => {
            let file_index = r.i32()?;
            ExtraDataPayload::BehaviorGraph {
                file_index,
                file: resolve(strings, file_index),
                controls_base_skeleton: r.u8()? != 0,
            }
        }
        "NiTextKeyExtraData" => {
            let n = r.u32()?;
            let mut keys = Vec::new();
            for _ in 0..n {
                let time = r.f32()?;
                let string_index = r.i32()?;
                keys.push(TextKey {
                    time,
                    string_index,
                    value: resolve(strings, string_index),
                });
            }
            ExtraDataPayload::TextKeys { keys }
        }
        "BSBoneLODExtraData" => {
            let n = r.u32()?;
            let mut bones = Vec::new();
            for _ in 0..n {
                let distance = r.u32()?;
                let name_index = r.i32()?;
                bones.push(BoneLod {
                    distance,
                    name_index,
                    name: resolve(strings, name_index),
                });
            }
            ExtraDataPayload::BoneLod { bones }
        }
        "BSDecalPlacementVectorExtraData" => {
            let value = r.f32()?;
            let n = r.u16()?;
            let mut vector_counts = Vec::new();
            for _ in 0..n {
                let nv = r.u16()?;
                // points then normals, Vector3 each
                r.skip_items(u32::from(nv), 24)?;
                vector_counts.push(nv);
            }
            ExtraDataPayload::DecalPlacement {
                value,
                vector_counts,
            }
        }
        "NiBinaryExtraData" => {
            let n = r.u32()?;
            r.skip(n as usize)?;
            ExtraDataPayload::Binary {
                data_len: n as usize,
            }
        }
        "BSDistantObjectLargeRefExtraData" => ExtraDataPayload::LargeRef {
            large_ref: r.u8()? != 0,
        },
        _ => {
            return Ok((
                name_index,
                ExtraDataPayload::Unknown {
                    byte_len: raw.len(),
                },
            ));
        }
    };
    // Every decoded layout must land on the block end: bytes left over mean
    // the layout is wrong for this file (the real-mesh sweep relies on it).
    if r.remaining() != 0 {
        return r.malformed(format!(
            "{} bytes after the last decoded field",
            r.remaining()
        ));
    }
    Ok((name_index, payload))
}

impl NifFile {
    /// Decode every extra-data block, the owner of each (from the nodes' and
    /// shapes' `NiObjectNET` extra-data lists), the `BSValueNode` addon nodes
    /// and the furniture positions. Never fails: a block whose payload cannot
    /// be decoded is reported with `error` set and an `Unknown` payload.
    pub fn extra_data(&self) -> ExtraDataInfo {
        let n = self.blocks.len();
        let mut owners: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, links) in self.object_links.iter().enumerate() {
            let Some(l) = links else { continue };
            for &r in &l.extra_data_refs {
                if let Ok(u) = usize::try_from(r)
                    && u < n
                    && !owners[u].contains(&i)
                {
                    owners[u].push(i);
                }
            }
        }
        let mut info = ExtraDataInfo::default();
        for (i, b) in self.blocks.iter().enumerate() {
            // BSValueNode is a decoded node; report it as an addon node.
            if let NifBlock::Node(node) = b
                && let Some(v) = self.object_links.get(i).and_then(|l| l.as_ref())
                && let Some(vn) = v.value_node
            {
                info.addon_nodes.push(AddonNode {
                    block: i,
                    name: node.name.clone(),
                    block_type: node.block_type.clone(),
                    value: vn.value,
                    flags: vn.flags,
                });
            }
            let NifBlock::Other { block_type, raw } = b else {
                continue;
            };
            if !is_extra_data_type(block_type) && owners[i].is_empty() {
                continue;
            }
            let (name_index, payload, error) =
                match decode_extra_data(i, block_type, raw, &self.strings) {
                    Ok((ni, p)) => (ni, p, None),
                    Err(e) => (
                        -1,
                        ExtraDataPayload::Unknown {
                            byte_len: raw.len(),
                        },
                        Some(e.to_string()),
                    ),
                };
            if let ExtraDataPayload::FurnitureMarker { positions } = &payload {
                for (index, p) in positions.iter().enumerate() {
                    info.furniture_markers.push(FurnitureMarkerEntry {
                        block: i,
                        index,
                        position: *p,
                    });
                }
            }
            info.blocks.push(ExtraDataBlock {
                block: i,
                block_type: block_type.clone(),
                name_index,
                name: resolve(&self.strings, name_index),
                owners: std::mem::take(&mut owners[i]),
                payload,
                error,
            });
        }
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    fn strings() -> Vec<String> {
        vec!["BSX".into(), "hello".into(), "INV".into()]
    }

    #[test]
    fn bsx_flags_and_names() {
        let mut raw = le(0).to_vec();
        raw.extend(le(0b1_0011));
        let (ni, p) = decode_extra_data(3, "BSXFlags", &raw, &strings()).unwrap();
        assert_eq!(ni, 0);
        assert_eq!(p, ExtraDataPayload::BsxFlags { flags: 0b1_0011 });
        assert_eq!(bsx_flag_names(0b1_0011), ["Animated", "Havok", "Addon"]);
    }

    #[test]
    fn string_boolean_integer_float() {
        let mut raw = le(0).to_vec();
        raw.extend(le(1));
        let (_, p) = decode_extra_data(0, "NiStringExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::String {
                string_index: 1,
                value: "hello".into()
            }
        );
        let mut raw = le(0).to_vec();
        raw.push(1);
        let (_, p) = decode_extra_data(0, "NiBooleanExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Boolean { value: true });
        let mut raw = le(0).to_vec();
        raw.extend(le(7));
        let (_, p) = decode_extra_data(0, "NiIntegerExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Integer { value: 7 });
        let mut raw = le(0).to_vec();
        raw.extend(1.5f32.to_le_bytes());
        let (_, p) = decode_extra_data(0, "NiFloatExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Float { value: 1.5 });
    }

    #[test]
    fn strings_extra_data_inline() {
        let mut raw = le(0).to_vec();
        raw.extend(le(2));
        for s in ["ab", "cde"] {
            raw.extend(le(s.len() as u32));
            raw.extend(s.as_bytes());
        }
        let (_, p) = decode_extra_data(0, "NiStringsExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::Strings {
                values: vec!["ab".into(), "cde".into()]
            }
        );
    }

    #[test]
    fn inv_marker_bound_and_graph() {
        let mut raw = le(2).to_vec();
        for v in [4712u16, 0, 959] {
            raw.extend(v.to_le_bytes());
        }
        raw.extend(1.25f32.to_le_bytes());
        let (_, p) = decode_extra_data(0, "BSInvMarker", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::InvMarker {
                rotation: [4712, 0, 959],
                zoom: 1.25
            }
        );
        let mut raw = le(0).to_vec();
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            raw.extend(v.to_le_bytes());
        }
        let (_, p) = decode_extra_data(0, "BSBound", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::Bound {
                center: [1.0, 2.0, 3.0],
                half_extents: [4.0, 5.0, 6.0]
            }
        );
        let mut raw = le(0).to_vec();
        raw.extend(le(1));
        raw.push(1);
        let (_, p) = decode_extra_data(0, "BSBehaviorGraphExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::BehaviorGraph {
                file_index: 1,
                file: "hello".into(),
                controls_base_skeleton: true
            }
        );
    }

    #[test]
    fn furniture_marker_positions_and_entry_flags() {
        let mut raw = le(0).to_vec();
        raw.extend(le(2));
        for (off, h, anim, entry) in [
            ([1.0f32, 2.0, 3.0], 1.5f32, 1u16, 0b00101u16),
            ([0.0, 0.0, 0.0], 0.0, 2, 0b10000),
        ] {
            for v in off {
                raw.extend(v.to_le_bytes());
            }
            raw.extend(h.to_le_bytes());
            raw.extend(anim.to_le_bytes());
            raw.extend(entry.to_le_bytes());
        }
        let (_, p) = decode_extra_data(0, "BSFurnitureMarkerNode", &raw, &strings()).unwrap();
        let ExtraDataPayload::FurnitureMarker { positions } = p else {
            panic!("not a marker");
        };
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].offset, [1.0, 2.0, 3.0]);
        assert_eq!(positions[0].heading, 1.5);
        assert_eq!(animation_type_name(positions[0].animation_type), "Sit");
        assert_eq!(
            entry_point_names(positions[0].entry_points),
            ["Front", "Right"]
        );
        assert_eq!(entry_point_names(positions[1].entry_points), ["Up"]);
        assert_eq!(animation_type_name(9), "Unknown(9)");
    }

    #[test]
    fn text_keys_bone_lod_decal_binary_large_ref() {
        // NiTextKeyExtraData: name, n, (time f32, string index) * n.
        let mut raw = le(0).to_vec();
        raw.extend(le(2));
        raw.extend(0.5f32.to_le_bytes());
        raw.extend(le(1));
        raw.extend(1.25f32.to_le_bytes());
        raw.extend((-1i32).to_le_bytes());
        let (_, p) = decode_extra_data(0, "NiTextKeyExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::TextKeys {
                keys: vec![
                    TextKey {
                        time: 0.5,
                        string_index: 1,
                        value: "hello".into()
                    },
                    TextKey {
                        time: 1.25,
                        string_index: -1,
                        value: String::new()
                    },
                ]
            }
        );
        // BSBoneLODExtraData: name, n, (distance u32, bone name index) * n.
        let mut raw = le(0).to_vec();
        raw.extend(le(1));
        raw.extend(le(300));
        raw.extend(le(2));
        let (_, p) = decode_extra_data(0, "BSBoneLODExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::BoneLod {
                bones: vec![BoneLod {
                    distance: 300,
                    name_index: 2,
                    name: "INV".into()
                }]
            }
        );
        // BSDecalPlacementVectorExtraData: name, float, u16 blocks,
        // (u16 n, n points, n normals) per block.
        let mut raw = le(0).to_vec();
        raw.extend(2.0f32.to_le_bytes());
        raw.extend(2u16.to_le_bytes());
        for n in [1u16, 2] {
            raw.extend(n.to_le_bytes());
            raw.extend(vec![0u8; n as usize * 24]);
        }
        let (_, p) =
            decode_extra_data(0, "BSDecalPlacementVectorExtraData", &raw, &strings()).unwrap();
        assert_eq!(
            p,
            ExtraDataPayload::DecalPlacement {
                value: 2.0,
                vector_counts: vec![1, 2]
            }
        );
        // NiBinaryExtraData: name, ByteArray.
        let mut raw = le(0).to_vec();
        raw.extend(le(3));
        raw.extend([9, 8, 7]);
        let (_, p) = decode_extra_data(0, "NiBinaryExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Binary { data_len: 3 });
        // BSDistantObjectLargeRefExtraData (SE): name, bool.
        let mut raw = le(0).to_vec();
        raw.push(1);
        let (_, p) =
            decode_extra_data(0, "BSDistantObjectLargeRefExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::LargeRef { large_ref: true });
    }

    #[test]
    fn decoded_types_must_end_exactly() {
        // A layout that leaves bytes over is a wrong layout, not a success.
        let mut raw = le(0).to_vec();
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0] {
            raw.extend(v.to_le_bytes());
        }
        assert!(decode_extra_data(0, "BSBound", &raw, &strings()).is_err());
        let mut raw = le(0).to_vec();
        raw.extend(le(1));
        raw.push(0);
        assert!(decode_extra_data(0, "BSXFlags", &raw, &strings()).is_err());
        // A text-key count bomb fails on the first missing byte.
        let mut raw = le(0).to_vec();
        raw.extend(le(u32::MAX));
        assert!(decode_extra_data(0, "NiTextKeyExtraData", &raw, &strings()).is_err());
    }

    #[test]
    fn cloth_reports_length_only_and_unknown_is_not_fatal() {
        let raw = vec![0u8; 37];
        let (_, p) = decode_extra_data(0, "BSClothExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Cloth { byte_len: 37 });
        let mut raw = le(0).to_vec();
        raw.extend([1, 2, 3]);
        let (_, p) = decode_extra_data(0, "BSSomethingNewExtraData", &raw, &strings()).unwrap();
        assert_eq!(p, ExtraDataPayload::Unknown { byte_len: 7 });
    }

    #[test]
    fn truncated_and_count_bomb_fail_without_allocating() {
        // A furniture marker claiming 4 billion positions with no bytes.
        let mut raw = le(0).to_vec();
        raw.extend(le(u32::MAX));
        assert!(decode_extra_data(0, "BSFurnitureMarker", &raw, &strings()).is_err());
        let mut raw = le(0).to_vec();
        raw.extend(le(u32::MAX));
        assert!(decode_extra_data(0, "NiStringsExtraData", &raw, &strings()).is_err());
        assert!(decode_extra_data(0, "BSBound", &le(0), &strings()).is_err());
    }

    #[test]
    fn object_links_read_extra_refs_collision_and_value_node() {
        // NiNode-like body: name, 2 extra refs, controller, flags, T, R, S,
        // collision ref, children, effects.
        let mut raw = Vec::new();
        raw.extend(le(0)); // name
        raw.extend(le(2));
        raw.extend(le(5));
        raw.extend(le(6));
        raw.extend((-1i32).to_le_bytes()); // controller
        raw.extend([0u8; 4 + 12 + 36 + 4]);
        raw.extend(le(9)); // collision ref
        raw.extend(le(1));
        raw.extend(le(3)); // one child
        raw.extend(le(0)); // no effects
        raw.extend(le(77));
        raw.push(2);
        let l = parse_object_links(1, "BSValueNode", &raw).unwrap();
        assert_eq!(l.extra_data_refs, [5, 6]);
        assert_eq!(l.controller_ref, -1);
        assert_eq!(l.collision_ref, 9);
        assert_eq!(
            l.value_node,
            Some(ValueNodeData {
                value: 77,
                flags: 2
            })
        );
        assert_eq!(l.node_tail_error, None);
        // The same bytes as a NiNode: 5 stray bytes. The refs survive; only the
        // tail is dropped, and the reason is recorded (never silent).
        let l = parse_object_links(1, "NiNode", &raw).unwrap();
        assert_eq!(l.value_node, None);
        assert_eq!(l.node_tail, None);
        assert_eq!(l.collision_ref, 9);
        assert_eq!(l.extra_data_refs, [5, 6]);
        assert!(
            l.node_tail_error
                .as_deref()
                .unwrap()
                .contains("5 bytes after"),
            "{l:?}"
        );
        // A truncated tail (switch node, 1 of its 6 bytes) is the same.
        let mut sw = raw[..raw.len() - 5].to_vec();
        sw.push(3);
        let l = parse_object_links(1, "NiSwitchNode", &sw).unwrap();
        assert_eq!((l.node_tail, l.collision_ref), (None, 9));
        assert!(l.node_tail_error.is_some());
        // Exact: flags 3, index 0.
        let mut sw = raw[..raw.len() - 5].to_vec();
        sw.extend(3u16.to_le_bytes());
        sw.extend(le(0));
        let t = parse_object_links(1, "NiSwitchNode", &sw)
            .unwrap()
            .node_tail
            .unwrap();
        assert_eq!((t.switch_flags, t.switch_index), (Some(3), Some(0)));
        // The Fallout 76 instanced node is never accepted with an unread tail.
        let l = parse_object_links(1, "BSDistantObjectInstancedNode", &sw).unwrap();
        assert!(l.node_tail.is_none() && l.node_tail_error.is_some());
    }

    #[test]
    fn range_lod_data_decodes_exactly() {
        let mut raw = Vec::new();
        for f in [1.0f32, 2.0, 3.0] {
            raw.extend(f.to_le_bytes());
        }
        raw.extend(le(2));
        for f in [0.0f32, 500.0, 500.0, 2000.0] {
            raw.extend(f.to_le_bytes());
        }
        let d = parse_range_lod_data(4, &raw).unwrap();
        assert_eq!(d.center, [1.0, 2.0, 3.0]);
        assert_eq!(d.ranges, [[0.0, 500.0], [500.0, 2000.0]]);
        let mut extra = raw.clone();
        extra.push(0);
        assert!(parse_range_lod_data(4, &extra).is_err());
        assert!(parse_range_lod_data(4, &raw[..raw.len() - 1]).is_err());
        // A count bomb fails at the first missing byte.
        let mut bomb = raw[..12].to_vec();
        bomb.extend(le(u32::MAX));
        assert!(parse_range_lod_data(4, &bomb).is_err());
        // A count that cannot fit is an error, not an allocation.
        let mut bomb = le(0).to_vec();
        bomb.extend(le(u32::MAX));
        assert!(parse_object_links(1, "NiNode", &bomb).is_err());
    }
}
