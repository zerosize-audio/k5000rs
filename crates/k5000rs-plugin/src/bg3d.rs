//! Native OpenGL 3.2 Core architectural hidden-line CAD 3D background renderer for `k5000rs`.
//!
//! Renders the embedded 24-part watertight Kawai K5000R 3D CAD model (`assets/k5000r_cad.glb`)
//! behind the Silver & Black `egui` faceplate with:
//! - Matte satin-silver (`#D6DAE0`) hidden-line depth occluder pass
//! - Vertex-welded crisp black & charcoal architectural crease lines with clip-space Z-bias
//! - GPU view-dependent silhouette contours for curved knobs, jog wheel, and rack fillets
//! - Subtle drafting floor dot-matrix, orthogonal datum rules, rotating CAD dimension witness
//!   lines, live cutoff/formant scanning frame, and per-tab 3D focus callout bracket.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use nih_plug_egui::egui::{self, Color32, PaintCallback, Rect};
use nih_plug_egui::egui_glow::{self, glow};
use zerosize_ui::{Backdrop, Skin};

// --------------------------------------------------------------------------- Silver & Black palette

const HARDWARE_GLB: &[u8] = include_bytes!("../assets/k5000r_cad.glb");

#[inline]
const fn srgb_f32(c: Color32) -> [f32; 3] {
    [
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
    ]
}

/// Satin silver background & hidden-line occluder (`Skin::SILVER.ground`, `#D6DAE0`).
pub const SILVER_BG: [f32; 3] = srgb_f32(Skin::SILVER.ground);
/// Subtle graphite-slate tint for recessed LCD screen plate.
const LCD_TINT: [f32; 3] = [
    0x2A as f32 / 255.0,
    0x34 as f32 / 255.0,
    0x44 as f32 / 255.0,
];

const FOG_DENSITY: f32 = 0.011;

// K5000R real-world dimensions: 482mm × 93mm × 285mm scaled by 17.5 -> 8.44 × 1.63 × 4.99 units.
const MODEL_SCALE: f32 = 17.5;
const BOX_W: f32 = 0.482 * MODEL_SCALE;
const BOX_H: f32 = 0.093 * MODEL_SCALE;
const BOX_D: f32 = 0.285 * MODEL_SCALE;
const FLOOR_Y: f32 = -1.45;

/// Active editor tab mapped to a tailored 3D camera preset on the K5000R chassis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgView {
    Home,
    Programs,
    Source,
    Harmonics,
    Formant,
    Filter,
    Amp,
    Mod,
    Fx,
    Analyzer,
    Rom,
    Setup,
}

impl BgView {
    #[must_use]
    pub const fn from_page(page: usize) -> Self {
        match page {
            0 => Self::Home,
            1 => Self::Programs,
            2 => Self::Source,
            3 => Self::Harmonics,
            4 => Self::Formant,
            5 => Self::Filter,
            6 => Self::Amp,
            7 => Self::Mod,
            8 => Self::Fx,
            9 => Self::Analyzer,
            10 => Self::Rom,
            _ => Self::Setup,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BgParams {
    pub cutoff: f32,
    pub resonance: f32,
    pub ff_bias: f32,
    pub energy: f32,
    pub speed: f32,
    pub pointer_parallax: bool,
}

impl Default for BgParams {
    fn default() -> Self {
        Self {
            cutoff: 0.72,
            resonance: 0.25,
            ff_bias: 0.50,
            energy: 0.45,
            speed: 0.55,
            pointer_parallax: true,
        }
    }
}

/// How opaque the model's main lines are unless the user changes it. The setting is this
/// opacity, and the other parts keep their proportion to it.
pub const DEFAULT_OPACITY: f32 = IntensityValues::subtle().primary_alpha;

#[derive(Debug, Clone, Copy)]
struct IntensityValues {
    primary_alpha: f32,
    control_alpha: f32,
    detail_alpha: f32,
    xray_alpha: f32,
    floor_alpha: f32,
    callout_alpha: f32,
    occluder_enabled: bool,
}

impl IntensityValues {
    const fn off() -> Self {
        Self {
            primary_alpha: 0.0,
            control_alpha: 0.0,
            detail_alpha: 0.0,
            xray_alpha: 0.0,
            floor_alpha: 0.0,
            callout_alpha: 0.0,
            occluder_enabled: false,
        }
    }

    /// Whisper-soft architectural hairline contrast tuned for light satin silver `#D6DAE0`.
    const fn subtle() -> Self {
        Self {
            primary_alpha: 0.068,
            control_alpha: 0.088,
            detail_alpha: 0.042,
            xray_alpha: 0.012,
            floor_alpha: 0.032,
            callout_alpha: 0.13,
            occluder_enabled: true,
        }
    }

    const fn for_enabled(enabled: bool) -> Self {
        if enabled {
            Self::subtle()
        } else {
            Self::off()
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FocusBox {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
    h: f32,
    d: f32,
}

#[derive(Debug, Clone, Copy)]
struct ViewPreset {
    cam_pos: [f32; 3],
    look_at: [f32; 3],
    base_yaw: f32,
    sway_amp: f32,
    spin_speed: f32,
    cutoff_alpha: f32,
    hover_tilt_x: f32,
    focus_box: Option<FocusBox>,
}

const fn view_preset(view: BgView) -> ViewPreset {
    match view {
        BgView::Home => ViewPreset {
            cam_pos: [11.6, 10.2, 23.6],
            look_at: [0.0, -0.15, 0.0],
            base_yaw: -0.24,
            sway_amp: 0.32,
            spin_speed: 0.06,
            cutoff_alpha: 0.20,
            hover_tilt_x: 0.05,
            focus_box: None,
        },
        BgView::Programs => ViewPreset {
            cam_pos: [3.2, 4.0, 12.8],
            look_at: [0.35, 0.12, 2.20],
            base_yaw: 0.0,
            sway_amp: 0.045,
            spin_speed: 0.05,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: 0.0,
                y: 0.17,
                z: 2.20,
                w: 2.60,
                h: 1.05,
                d: 0.32,
            }),
        },
        BgView::Source => ViewPreset {
            cam_pos: [-5.8, 4.4, 12.6],
            look_at: [-0.8, 0.08, 2.25],
            base_yaw: 0.0,
            sway_amp: 0.045,
            spin_speed: 0.05,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: -0.50,
                y: 0.12,
                z: 2.30,
                w: 3.40,
                h: 0.95,
                d: 0.45,
            }),
        },
        BgView::Harmonics => ViewPreset {
            cam_pos: [-1.6, 3.6, 11.4],
            look_at: [0.0, 0.14, 2.20],
            base_yaw: 0.0,
            sway_amp: 0.035,
            spin_speed: 0.045,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: 0.0,
                y: 0.14,
                z: 2.20,
                w: 2.55,
                h: 1.02,
                d: 0.28,
            }),
        },
        BgView::Formant => ViewPreset {
            cam_pos: [5.4, 4.8, 12.4],
            look_at: [0.0, 0.10, 2.15],
            base_yaw: 0.0,
            sway_amp: 0.04,
            spin_speed: 0.045,
            cutoff_alpha: 0.82,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: 0.0,
                y: 0.10,
                z: 2.20,
                w: 4.20,
                h: 1.15,
                d: 0.35,
            }),
        },
        BgView::Filter => ViewPreset {
            cam_pos: [4.8, 4.2, 12.2],
            look_at: [1.4, 0.05, 2.25],
            base_yaw: 0.0,
            sway_amp: 0.04,
            spin_speed: 0.045,
            cutoff_alpha: 0.90,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: 1.45,
                y: 0.02,
                z: 2.25,
                w: 2.80,
                h: 1.08,
                d: 0.40,
            }),
        },
        BgView::Amp => ViewPreset {
            cam_pos: [-8.2, 3.8, 11.6],
            look_at: [-2.85, -0.10, 2.25],
            base_yaw: 0.0,
            sway_amp: 0.045,
            spin_speed: 0.05,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: -3.05,
                y: -0.18,
                z: 2.30,
                w: 1.25,
                h: 0.90,
                d: 0.48,
            }),
        },
        BgView::Mod => ViewPreset {
            cam_pos: [6.4, 9.6, 12.2],
            look_at: [0.6, 0.0, 1.4],
            base_yaw: 0.0,
            sway_amp: 0.04,
            spin_speed: 0.045,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.01,
            focus_box: Some(FocusBox {
                x: 0.48,
                y: -0.04,
                z: 2.24,
                w: 5.90,
                h: 1.16,
                d: 0.30,
            }),
        },
        BgView::Fx => ViewPreset {
            cam_pos: [-7.2, 3.8, -12.6],
            look_at: [-2.10, -0.25, -2.42],
            base_yaw: 0.0,
            sway_amp: 0.05,
            spin_speed: 0.05,
            cutoff_alpha: 0.0,
            hover_tilt_x: -0.015,
            focus_box: Some(FocusBox {
                x: -2.10,
                y: -0.31,
                z: -2.42,
                w: 1.65,
                h: 0.48,
                d: 0.38,
            }),
        },
        BgView::Analyzer => ViewPreset {
            cam_pos: [-9.2, 6.4, -15.4],
            look_at: [-1.40, -0.15, -2.20],
            base_yaw: 0.0,
            sway_amp: 0.045,
            spin_speed: 0.04,
            cutoff_alpha: 0.35,
            hover_tilt_x: -0.012,
            focus_box: Some(FocusBox {
                x: -1.40,
                y: -0.22,
                z: -2.38,
                w: 2.20,
                h: 0.56,
                d: 0.36,
            }),
        },
        // ROM Builder focuses right onto the K5000R's 3.5" Floppy Disk Drive!
        BgView::Rom => ViewPreset {
            cam_pos: [-6.8, 3.8, 10.6],
            look_at: [-2.68, 0.40, 2.21],
            base_yaw: 0.0,
            sway_amp: 0.04,
            spin_speed: 0.045,
            cutoff_alpha: 0.0,
            hover_tilt_x: 0.015,
            focus_box: Some(FocusBox {
                x: -2.68,
                y: 0.43,
                z: 2.21,
                w: 1.98,
                h: 0.62,
                d: 0.36,
            }),
        },
        BgView::Setup => ViewPreset {
            cam_pos: [6.8, 3.8, -13.0],
            look_at: [0.30, -0.08, -2.42],
            base_yaw: 0.0,
            sway_amp: 0.04,
            spin_speed: 0.04,
            cutoff_alpha: 0.0,
            hover_tilt_x: -0.015,
            focus_box: Some(FocusBox {
                x: -2.10,
                y: 0.17,
                z: -2.40,
                w: 1.35,
                h: 0.45,
                d: 0.32,
            }),
        },
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// --------------------------------------------------------------------------- minimal 3D math

type Mat4 = [f32; 16];

fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0_f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

fn mat4_translate(x: f32, y: f32, z: f32) -> Mat4 {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, y, z, 1.0,
    ]
}

fn mat4_rot_x(rad: f32) -> Mat4 {
    let (s, c) = rad.sin_cos();
    [
        1.0, 0.0, 0.0, 0.0, 0.0, c, s, 0.0, 0.0, -s, c, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_rot_y(rad: f32) -> Mat4 {
    let (s, c) = rad.sin_cos();
    [
        c, 0.0, -s, 0.0, 0.0, 1.0, 0.0, 0.0, s, 0.0, c, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_rot_z(rad: f32) -> Mat4 {
    let (s, c) = rad.sin_cos();
    [
        c, s, 0.0, 0.0, -s, c, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec3_normalize(v: [f32; 3]) -> [f32; 3] {
    let len = vec3_dot(v, v).sqrt();
    if len > 1e-12 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 0.0]
    }
}

fn mat4_perspective(fov_deg: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fov_deg.to_radians() * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        f / aspect.max(1e-4),
        0.0,
        0.0,
        0.0,
        0.0,
        f,
        0.0,
        0.0,
        0.0,
        0.0,
        (far + near) * nf,
        -1.0,
        0.0,
        0.0,
        2.0 * far * near * nf,
        0.0,
    ]
}

fn mat4_look_at(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> Mat4 {
    let f = vec3_normalize(vec3_sub(target, eye));
    let s = vec3_normalize(vec3_cross(f, up));
    let u = vec3_cross(s, f);
    [
        s[0],
        u[0],
        -f[0],
        0.0,
        s[1],
        u[1],
        -f[1],
        0.0,
        s[2],
        u[2],
        -f[2],
        0.0,
        -vec3_dot(s, eye),
        -vec3_dot(u, eye),
        vec3_dot(f, eye),
        1.0,
    ]
}

// --------------------------------------------------------------------------- GLB & edge extractor

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PosVertex([f32; 3]);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SilVertex {
    pos: [f32; 3],
    mid: [f32; 3],
    n_a: [f32; 3],
    n_b: [f32; 3],
}

struct HardwareGeometry {
    occluder_verts: Vec<PosVertex>,
    occluder_indices: Vec<u32>,
    lit_accent_verts: Vec<PosVertex>,
    lit_accent_indices: Vec<u32>,
    lit_lcd_verts: Vec<PosVertex>,
    lit_lcd_indices: Vec<u32>,
    primary_creases: Vec<PosVertex>,
    control_creases: Vec<PosVertex>,
    detail_creases: Vec<PosVertex>,
    xray_creases: Vec<PosVertex>,
    primary_sils: Vec<SilVertex>,
    control_sils: Vec<SilVertex>,
    detail_sils: Vec<SilVertex>,
    floor_dots: Vec<PosVertex>,
    floor_rules: Vec<PosVertex>,
    dim_lines: Vec<PosVertex>,
    cutoff_slice: Vec<PosVertex>,
}

fn is_primary_mesh(name: &str) -> bool {
    matches!(
        name,
        "chassis_body" | "front_faceplate" | "lcd_bezel_plate" | "rear_panel_plate"
    )
}

fn is_control_mesh(name: &str) -> bool {
    matches!(
        name,
        "knobs_black"
            | "knob_pointers"
            | "front_buttons"
            | "front_button_bezels"
            | "fdd_assembly"
            | "front_power_switch"
            | "front_phones_jack"
            | "front_phones_ring"
    )
}

fn is_xray_mesh(name: &str) -> bool {
    matches!(name, "chassis_body" | "front_faceplate")
}

fn skip_occlude(name: &str) -> bool {
    matches!(
        name,
        "lcd_cover_glass" | "lcd_screen" | "front_led_arp_lit" | "front_led_porta_off" | "fdd_led"
    )
}

fn skip_edges(name: &str) -> bool {
    matches!(
        name,
        "lcd_cover_glass" | "lcd_screen" | "front_led_arp_lit" | "front_led_porta_off" | "fdd_led"
    )
}

struct RawMesh {
    name: String,
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

fn parse_glb(bytes: &[u8]) -> Vec<RawMesh> {
    assert!(bytes.len() >= 20 && &bytes[0..4] == b"glTF", "invalid GLB");
    let json_len = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes")) as usize;
    assert_eq!(&bytes[16..20], b"JSON", "missing GLB JSON chunk");
    let json_end = 20 + json_len;
    let doc: serde_json::Value =
        serde_json::from_slice(&bytes[20..json_end]).expect("valid GLB JSON");

    let bin_header = json_end;
    let bin_len = u32::from_le_bytes(
        bytes[bin_header..bin_header + 4]
            .try_into()
            .expect("4 bytes"),
    ) as usize;
    assert_eq!(&bytes[bin_header + 4..bin_header + 8], b"BIN\0");
    let bin = &bytes[bin_header + 8..bin_header + 8 + bin_len];

    let accessors = doc["accessors"].as_array().expect("accessors");
    let buffer_views = doc["bufferViews"].as_array().expect("bufferViews");
    let meshes = doc["meshes"].as_array().expect("meshes");
    let nodes = doc["nodes"].as_array().expect("nodes");

    let accessor_slice = |idx: usize| -> (&[u8], usize, u64) {
        let acc = &accessors[idx];
        let bv_idx = acc["bufferView"].as_u64().expect("bufferView") as usize;
        let bv = &buffer_views[bv_idx];
        let bv_offset = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
        let acc_offset = acc["byteOffset"].as_u64().unwrap_or(0) as usize;
        let count = acc["count"].as_u64().expect("count") as usize;
        let comp_type = acc["componentType"].as_u64().expect("componentType");
        (&bin[bv_offset + acc_offset..], count, comp_type)
    };

    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(mesh_idx) = node["mesh"].as_u64() else {
            continue;
        };
        let name = node["name"].as_str().unwrap_or("").to_owned();
        let prims = meshes[mesh_idx as usize]["primitives"]
            .as_array()
            .expect("primitives");
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for prim in prims {
            let base = positions.len() as u32;
            let pos_idx = prim["attributes"]["POSITION"].as_u64().expect("POSITION") as usize;
            let (pos_bytes, pos_count, pos_type) = accessor_slice(pos_idx);
            assert_eq!(pos_type, 5126, "expected f32 POSITION");
            positions.reserve(pos_count);
            for i in 0..pos_count {
                let b = &pos_bytes[i * 12..i * 12 + 12];
                positions.push([
                    f32::from_le_bytes(b[0..4].try_into().expect("4")),
                    f32::from_le_bytes(b[4..8].try_into().expect("4")),
                    f32::from_le_bytes(b[8..12].try_into().expect("4")),
                ]);
            }
            if let Some(idx_acc) = prim["indices"].as_u64() {
                let (idx_bytes, idx_count, idx_type) = accessor_slice(idx_acc as usize);
                indices.reserve(idx_count);
                match idx_type {
                    5123 => {
                        for i in 0..idx_count {
                            let b = &idx_bytes[i * 2..i * 2 + 2];
                            indices.push(base + u32::from(u16::from_le_bytes([b[0], b[1]])));
                        }
                    }
                    5125 => {
                        for i in 0..idx_count {
                            let b = &idx_bytes[i * 4..i * 4 + 4];
                            indices.push(base + u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                        }
                    }
                    other => panic!("unsupported index component type {other}"),
                }
            } else {
                for i in 0..pos_count as u32 {
                    indices.push(base + i);
                }
            }
        }
        out.push(RawMesh {
            name,
            positions,
            indices,
        });
    }
    out
}

#[derive(Clone, Copy)]
struct EdgeRec {
    a: usize,
    b: usize,
    n1: [f32; 3],
    n2: [f32; 3],
    count: u32,
}

fn extract_blueprint_edges(
    positions: &[[f32; 3]],
    indices: &[u32],
    threshold_deg: f32,
    center: [f32; 3],
    creases_out: &mut Vec<PosVertex>,
    sils_out: &mut Vec<SilVertex>,
    xray_out: Option<&mut Vec<PosVertex>>,
) {
    const QUANT: f64 = 1e5;
    let mut vert_map: HashMap<(i64, i64, i64), usize> = HashMap::with_capacity(positions.len());
    let mut unique_pos: Vec<[f32; 3]> = Vec::with_capacity(positions.len());
    let mut welded_ids: Vec<usize> = Vec::with_capacity(positions.len());

    for &p in positions {
        let key = (
            (f64::from(p[0]) * QUANT).round() as i64,
            (f64::from(p[1]) * QUANT).round() as i64,
            (f64::from(p[2]) * QUANT).round() as i64,
        );
        let id = *vert_map.entry(key).or_insert_with(|| {
            let id = unique_pos.len();
            unique_pos.push(p);
            id
        });
        welded_ids.push(id);
    }

    let tri_count = indices.len() / 3;
    let mut edges: HashMap<(usize, usize), EdgeRec> = HashMap::with_capacity(tri_count * 2);

    for t in 0..tri_count {
        let w0 = welded_ids[indices[t * 3] as usize];
        let w1 = welded_ids[indices[t * 3 + 1] as usize];
        let w2 = welded_ids[indices[t * 3 + 2] as usize];
        if w0 == w1 || w1 == w2 || w2 == w0 {
            continue;
        }
        let v0 = unique_pos[w0];
        let v1 = unique_pos[w1];
        let v2 = unique_pos[w2];
        let e1 = vec3_sub(v1, v0);
        let e2 = vec3_sub(v2, v0);
        let n_raw = vec3_cross(e1, e2);
        let len_sq = vec3_dot(n_raw, n_raw);
        if len_sq < 1e-18 {
            continue;
        }
        let inv_len = len_sq.sqrt().recip();
        let n = [n_raw[0] * inv_len, n_raw[1] * inv_len, n_raw[2] * inv_len];

        for (u, v) in [(w0, w1), (w1, w2), (w2, w0)] {
            let (a, b) = if u < v { (u, v) } else { (v, u) };
            edges
                .entry((a, b))
                .and_modify(|rec| {
                    if rec.count == 1 {
                        rec.n2 = n;
                    }
                    rec.count += 1;
                })
                .or_insert(EdgeRec {
                    a,
                    b,
                    n1: n,
                    n2: [0.0; 3],
                    count: 1,
                });
        }
    }

    let cos_thresh = threshold_deg.to_radians().cos();
    let coplanar_eps = 0.9997_f32;
    let scale_pt = |p: [f32; 3]| -> [f32; 3] {
        [
            (p[0] - center[0]) * MODEL_SCALE,
            (p[1] - center[1]) * MODEL_SCALE,
            (p[2] - center[2]) * MODEL_SCALE,
        ]
    };

    let mut xray = xray_out;
    for rec in edges.values() {
        let a = scale_pt(unique_pos[rec.a]);
        let b = scale_pt(unique_pos[rec.b]);

        if rec.count != 2 {
            creases_out.push(PosVertex(a));
            creases_out.push(PosVertex(b));
            if let Some(xr) = xray.as_deref_mut() {
                xr.push(PosVertex(a));
                xr.push(PosVertex(b));
            }
            continue;
        }

        let dot = vec3_dot(rec.n1, rec.n2);
        if dot <= cos_thresh {
            creases_out.push(PosVertex(a));
            creases_out.push(PosVertex(b));
            if let Some(xr) = xray.as_deref_mut() {
                xr.push(PosVertex(a));
                xr.push(PosVertex(b));
            }
        } else if dot < coplanar_eps {
            let mid = [
                (a[0] + b[0]) * 0.5,
                (a[1] + b[1]) * 0.5,
                (a[2] + b[2]) * 0.5,
            ];
            sils_out.push(SilVertex {
                pos: a,
                mid,
                n_a: rec.n1,
                n_b: rec.n2,
            });
            sils_out.push(SilVertex {
                pos: b,
                mid,
                n_a: rec.n1,
                n_b: rec.n2,
            });
        }
    }
}

fn append_mesh(
    verts: &mut Vec<PosVertex>,
    indices: &mut Vec<u32>,
    raw_pos: &[[f32; 3]],
    raw_idx: &[u32],
    center: [f32; 3],
) {
    let base = verts.len() as u32;
    verts.extend(raw_pos.iter().map(|p| {
        PosVertex([
            (p[0] - center[0]) * MODEL_SCALE,
            (p[1] - center[1]) * MODEL_SCALE,
            (p[2] - center[2]) * MODEL_SCALE,
        ])
    }));
    indices.extend(raw_idx.iter().map(|&i| base + i));
}

fn push_seg(out: &mut Vec<PosVertex>, a: [f32; 3], b: [f32; 3]) {
    out.push(PosVertex(a));
    out.push(PosVertex(b));
}

fn build_hardware_geometry() -> HardwareGeometry {
    let raw_meshes = parse_glb(HARDWARE_GLB);

    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for m in &raw_meshes {
        for p in &m.positions {
            for k in 0..3 {
                bmin[k] = bmin[k].min(p[k]);
                bmax[k] = bmax[k].max(p[k]);
            }
        }
    }
    let center = [
        (bmin[0] + bmax[0]) * 0.5,
        (bmin[1] + bmax[1]) * 0.5,
        (bmin[2] + bmax[2]) * 0.5,
    ];

    let mut occluder_verts = Vec::new();
    let mut occluder_indices = Vec::new();
    let mut lit_accent_verts = Vec::new();
    let mut lit_accent_indices = Vec::new();
    let mut lit_lcd_verts = Vec::new();
    let mut lit_lcd_indices = Vec::new();
    let mut primary_creases = Vec::new();
    let mut control_creases = Vec::new();
    let mut detail_creases = Vec::new();
    let mut xray_creases = Vec::new();
    let mut primary_sils = Vec::new();
    let mut control_sils = Vec::new();
    let mut detail_sils = Vec::new();

    for m in &raw_meshes {
        let name = m.name.as_str();
        if matches!(name, "front_led_arp_lit" | "fdd_led") {
            append_mesh(
                &mut lit_accent_verts,
                &mut lit_accent_indices,
                &m.positions,
                &m.indices,
                center,
            );
            continue;
        }
        if name == "lcd_screen" {
            append_mesh(
                &mut lit_lcd_verts,
                &mut lit_lcd_indices,
                &m.positions,
                &m.indices,
                center,
            );
            continue;
        }

        if !skip_occlude(name) {
            append_mesh(
                &mut occluder_verts,
                &mut occluder_indices,
                &m.positions,
                &m.indices,
                center,
            );
        }

        if !skip_edges(name) {
            let xray_target = if is_xray_mesh(name) {
                Some(&mut xray_creases)
            } else {
                None
            };
            if is_primary_mesh(name) {
                extract_blueprint_edges(
                    &m.positions,
                    &m.indices,
                    18.0,
                    center,
                    &mut primary_creases,
                    &mut primary_sils,
                    xray_target,
                );
            } else if is_control_mesh(name) {
                extract_blueprint_edges(
                    &m.positions,
                    &m.indices,
                    22.0,
                    center,
                    &mut control_creases,
                    &mut control_sils,
                    xray_target,
                );
            } else {
                extract_blueprint_edges(
                    &m.positions,
                    &m.indices,
                    24.0,
                    center,
                    &mut detail_creases,
                    &mut detail_sils,
                    xray_target,
                );
            }
        }
    }

    // 1. Minimal drafting floor dot-matrix
    let cols = 25usize;
    let rows = 17usize;
    let span_x = 24.0_f32;
    let span_z = 16.0_f32;
    let mut floor_dots = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        let z = (r as f32 / (rows - 1) as f32 - 0.5) * span_z;
        for c in 0..cols {
            let x = (c as f32 / (cols - 1) as f32 - 0.5) * span_x;
            floor_dots.push(PosVertex([x, FLOOR_Y, z]));
        }
    }

    // 2. Orthogonal floor datum lines + registration crosshairs
    let mut floor_rules = Vec::with_capacity(4 + 4 * 2 * 4);
    push_seg(
        &mut floor_rules,
        [-12.0, FLOOR_Y, 0.0],
        [12.0, FLOOR_Y, 0.0],
    );
    push_seg(&mut floor_rules, [0.0, FLOOR_Y, -8.5], [0.0, FLOOR_Y, 8.5]);
    let cross = 0.25_f32;
    for gx in [-8.0_f32, -4.0, 4.0, 8.0] {
        for gz in [-5.5_f32, 5.5] {
            push_seg(
                &mut floor_rules,
                [gx - cross, FLOOR_Y, gz],
                [gx + cross, FLOOR_Y, gz],
            );
            push_seg(
                &mut floor_rules,
                [gx, FLOOR_Y, gz - cross],
                [gx, FLOOR_Y, gz + cross],
            );
        }
    }

    // 3. Rotating CAD dimension witness lines & orthographic footprint (482mm × 285mm)
    let hw = BOX_W * 0.5;
    let hd = BOX_D * 0.5;
    let dim_gap = 0.65_f32;
    let tick = 0.18_f32;
    let foot_y = FLOOR_Y + 0.01;
    let mut dim_lines = Vec::with_capacity(28);
    push_seg(&mut dim_lines, [-hw, foot_y, -hd], [hw, foot_y, -hd]);
    push_seg(&mut dim_lines, [hw, foot_y, -hd], [hw, foot_y, hd]);
    push_seg(&mut dim_lines, [hw, foot_y, hd], [-hw, foot_y, hd]);
    push_seg(&mut dim_lines, [-hw, foot_y, hd], [-hw, foot_y, -hd]);
    push_seg(
        &mut dim_lines,
        [-hw, foot_y, hd + dim_gap],
        [hw, foot_y, hd + dim_gap],
    );
    push_seg(
        &mut dim_lines,
        [-hw, foot_y, hd + 0.18],
        [-hw, foot_y, hd + dim_gap + tick],
    );
    push_seg(
        &mut dim_lines,
        [hw, foot_y, hd + 0.18],
        [hw, foot_y, hd + dim_gap + tick],
    );
    push_seg(
        &mut dim_lines,
        [hw + dim_gap, foot_y, -hd],
        [hw + dim_gap, foot_y, hd],
    );
    push_seg(
        &mut dim_lines,
        [hw + 0.18, foot_y, -hd],
        [hw + dim_gap + tick, foot_y, -hd],
    );
    push_seg(
        &mut dim_lines,
        [hw + 0.18, foot_y, hd],
        [hw + dim_gap + tick, foot_y, hd],
    );
    for &(cx, cz) in &[(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)] {
        push_seg(&mut dim_lines, [cx, -BOX_H * 0.5, cz], [cx, foot_y, cz]);
    }

    // 4. Cutoff / Formant scanning slice frame
    let slice_h = BOX_H * 0.72;
    let slice_d = hd + 0.25;
    let mut cutoff_slice = Vec::with_capacity(10);
    push_seg(
        &mut cutoff_slice,
        [0.0, -slice_h, -slice_d],
        [0.0, slice_h, -slice_d],
    );
    push_seg(
        &mut cutoff_slice,
        [0.0, slice_h, -slice_d],
        [0.0, slice_h, slice_d],
    );
    push_seg(
        &mut cutoff_slice,
        [0.0, slice_h, slice_d],
        [0.0, -slice_h, slice_d],
    );
    push_seg(
        &mut cutoff_slice,
        [0.0, -slice_h, slice_d],
        [0.0, -slice_h, -slice_d],
    );
    push_seg(
        &mut cutoff_slice,
        [0.0, -slice_h, slice_d],
        [0.0, foot_y, slice_d],
    );

    HardwareGeometry {
        occluder_verts,
        occluder_indices,
        lit_accent_verts,
        lit_accent_indices,
        lit_lcd_verts,
        lit_lcd_indices,
        primary_creases,
        control_creases,
        detail_creases,
        xray_creases,
        primary_sils,
        control_sils,
        detail_sils,
        floor_dots,
        floor_rules,
        dim_lines,
        cutoff_slice,
    }
}

fn shared_geometry() -> &'static HardwareGeometry {
    static GEOM: OnceLock<HardwareGeometry> = OnceLock::new();
    GEOM.get_or_init(build_hardware_geometry)
}

fn build_focus_bracket_vertices(w: f32, h: f32, d: f32) -> [PosVertex; 48] {
    let hw = w * 0.5;
    let hh = h * 0.5;
    let hd = d * 0.5;
    let arm_x = (hw * 0.45).min(0.24);
    let arm_y = (hh * 0.72).min(0.20);
    let arm_z = (hd * 0.45).min(0.24);
    let mut out = [PosVertex([0.0; 3]); 48];
    let mut idx = 0;
    for sx in [-1.0_f32, 1.0] {
        for sy in [-1.0_f32, 1.0] {
            for sz in [-1.0_f32, 1.0] {
                let x = sx * hw;
                let y = sy * hh;
                let z = sz * hd;
                out[idx] = PosVertex([x, y, z]);
                out[idx + 1] = PosVertex([x - sx * arm_x, y, z]);
                out[idx + 2] = PosVertex([x, y, z]);
                out[idx + 3] = PosVertex([x, y - sy * arm_y, z]);
                out[idx + 4] = PosVertex([x, y, z]);
                out[idx + 5] = PosVertex([x, y, z - sz * arm_z]);
                idx += 6;
            }
        }
    }
    out
}

// --------------------------------------------------------------------------- simulation snapshot

#[derive(Clone, Copy)]
struct FrameSnapshot {
    cam_pos: [f32; 3],
    look_at: [f32; 3],
    turntable_yaw: f32,
    hover_y: f32,
    tilt_x: f32,
    tilt_z: f32,
    cutoff_x: f32,
    focus_pos: [f32; 3],
    focus_size: [f32; 3],
    show_model: bool,
    primary_alpha: f32,
    control_alpha: f32,
    detail_alpha: f32,
    xray_alpha: f32,
    floor_alpha: f32,
    lit_accent_alpha: f32,
    lit_lcd_alpha: f32,
    cutoff_slice_alpha: f32,
    focus_bracket_alpha: f32,
    backing_scale: f32,
    bg_color: [f32; 3],
    line_mid: [f32; 3],
    line_dark: [f32; 3],
    line_ink: [f32; 3],
    callout: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MsaaSpec {
    width: i32,
    height: i32,
    requested_samples: i32,
    scaled: bool,
}

fn msaa_target_spec(w_phys: i32, h_phys: i32, backing_scale: f32) -> MsaaSpec {
    let scale = if backing_scale.is_finite() {
        backing_scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    if scale > 1.05 {
        let fbo_w = ((w_phys as f32 / scale).round() as i32).clamp(1, w_phys);
        let fbo_h = ((h_phys as f32 / scale).round() as i32).clamp(1, h_phys);
        let requested_samples = if scale >= 2.0 { 2 } else { 4 };
        MsaaSpec {
            width: fbo_w,
            height: fbo_h,
            requested_samples,
            scaled: fbo_w != w_phys || fbo_h != h_phys,
        }
    } else {
        MsaaSpec {
            width: w_phys,
            height: h_phys,
            requested_samples: 4,
            scaled: false,
        }
    }
}

fn focus_size_changed(prev: [f32; 3], next: [f32; 3]) -> bool {
    (next[0] - prev[0]).abs() > 1e-4
        || (next[1] - prev[1]).abs() > 1e-4
        || (next[2] - prev[2]).abs() > 1e-4
}

pub struct Bg3d {
    target_params: BgParams,
    params: BgParams,
    target_intensity: IntensityValues,
    intensity: IntensityValues,
    enabled: bool,
    /// The user's opacity over [`DEFAULT_OPACITY`].
    strength: f32,
    view: BgView,
    target_view: ViewPreset,
    current_cam_pos: [f32; 3],
    current_look_at: [f32; 3],
    base_yaw: f32,
    sway_amp: f32,
    spin_speed: f32,
    cutoff_alpha: f32,
    hover_tilt_x: f32,
    focus_alpha: f32,
    fx: f32,
    fy: f32,
    fz: f32,
    fw: f32,
    fh: f32,
    fd: f32,
    pointer: [f32; 2],
    pointer_target: [f32; 2],
    time: f32,
    spin_accum: f32,
    backing_scale: f32,
    last_instant: Option<Instant>,
    gl_state: Arc<Mutex<Option<GlScene>>>,
    gl_failed: Arc<Mutex<Option<Weak<glow::Context>>>>,
}

impl Bg3d {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        let init_int = IntensityValues::for_enabled(enabled);
        let init_view = view_preset(BgView::Home);
        let (focus_alpha, fx, fy, fz, fw, fh, fd) = match init_view.focus_box {
            Some(b) => (1.0, b.x, b.y, b.z, b.w, b.h, b.d),
            None => (0.0, 0.0, 0.2, 0.0, 2.0, 0.5, 1.0),
        };
        Self {
            target_params: BgParams::default(),
            params: BgParams::default(),
            target_intensity: init_int,
            intensity: init_int,
            enabled,
            strength: 1.0,
            view: BgView::Home,
            target_view: init_view,
            current_cam_pos: init_view.cam_pos,
            current_look_at: init_view.look_at,
            base_yaw: init_view.base_yaw,
            sway_amp: init_view.sway_amp,
            spin_speed: init_view.spin_speed,
            cutoff_alpha: init_view.cutoff_alpha,
            hover_tilt_x: init_view.hover_tilt_x,
            focus_alpha,
            fx,
            fy,
            fz,
            fw,
            fh,
            fd,
            pointer: [0.0; 2],
            pointer_target: [0.0; 2],
            time: 0.0,
            spin_accum: 0.0,
            backing_scale: 1.0,
            last_instant: None,
            gl_state: Arc::new(Mutex::new(None)),
            gl_failed: Arc::new(Mutex::new(None)),
        }
    }

    pub fn reset_gl_context(&self) {
        *self
            .gl_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .gl_failed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub fn set_view(&mut self, view: BgView) {
        if self.view != view {
            self.view = view;
            self.target_view = view_preset(view);
        }
    }

    pub fn snap_to_view(&mut self, view: BgView) {
        self.view = view;
        let tv = view_preset(view);
        self.target_view = tv;
        self.current_cam_pos = tv.cam_pos;
        self.current_look_at = tv.look_at;
        self.base_yaw = tv.base_yaw;
        self.sway_amp = tv.sway_amp;
        self.spin_speed = tv.spin_speed;
        self.cutoff_alpha = tv.cutoff_alpha;
        self.hover_tilt_x = tv.hover_tilt_x;
        if let Some(b) = tv.focus_box {
            self.focus_alpha = 1.0;
            self.fx = b.x;
            self.fy = b.y;
            self.fz = b.z;
            self.fw = b.w;
            self.fh = b.h;
            self.fd = b.d;
        } else {
            self.focus_alpha = 0.0;
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            let iv = IntensityValues::for_enabled(enabled);
            self.target_intensity = iv;
            if !enabled {
                self.intensity = iv;
                self.last_instant = None;
            }
        }
    }

    /// Sets how opaque the model's main lines are, 0..=1; the rest follows in proportion.
    pub fn set_opacity(&mut self, opacity: f32) {
        self.strength = opacity.clamp(0.0, 1.0) / DEFAULT_OPACITY;
    }

    pub fn set_params(&mut self, next: BgParams) {
        self.target_params = next;
    }

    pub fn set_pointer(&mut self, nx: f32, ny: f32) {
        self.pointer_target = [nx.clamp(-1.0, 1.0), ny.clamp(-1.0, 1.0)];
    }

    pub fn set_backing_scale(&mut self, scale: f32) {
        self.backing_scale = if scale.is_finite() {
            scale.clamp(1.0, 4.0)
        } else {
            1.0
        };
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub fn is_transitioning(&self) -> bool {
        if !self.enabled {
            return false;
        }
        let tv = self.target_view;
        let cam_moving = (0..3).any(|k| {
            (self.current_cam_pos[k] - tv.cam_pos[k]).abs() > 0.03
                || (self.current_look_at[k] - tv.look_at[k]).abs() > 0.03
        });
        let target_focus = if tv.focus_box.is_some() { 1.0 } else { 0.0 };
        let focus_moving = (self.focus_alpha - target_focus).abs() > 0.01;
        let pointer_moving = (self.pointer[0] - self.pointer_target[0]).abs() > 0.01
            || (self.pointer[1] - self.pointer_target[1]).abs() > 0.01;
        cam_moving || focus_moving || pointer_moving
    }

    pub fn step_realtime(&mut self) {
        let now = Instant::now();
        let dt = self.last_instant.map_or(0.016, |prev| {
            now.saturating_duration_since(prev)
                .as_secs_f32()
                .clamp(0.001, 0.05)
        });
        self.last_instant = Some(now);
        self.step(dt);
    }

    pub fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0.001, 0.05);
        let smooth = 1.0 - (-dt * 4.5).exp();

        self.params.cutoff = lerp(self.params.cutoff, self.target_params.cutoff, smooth);
        self.params.resonance = lerp(self.params.resonance, self.target_params.resonance, smooth);
        self.params.ff_bias = lerp(self.params.ff_bias, self.target_params.ff_bias, smooth);
        self.params.energy = lerp(self.params.energy, self.target_params.energy, smooth);
        self.params.speed = lerp(self.params.speed, self.target_params.speed, smooth);
        self.params.pointer_parallax = self.target_params.pointer_parallax;

        self.intensity.primary_alpha = lerp(
            self.intensity.primary_alpha,
            self.target_intensity.primary_alpha,
            smooth,
        );
        self.intensity.control_alpha = lerp(
            self.intensity.control_alpha,
            self.target_intensity.control_alpha,
            smooth,
        );
        self.intensity.detail_alpha = lerp(
            self.intensity.detail_alpha,
            self.target_intensity.detail_alpha,
            smooth,
        );
        self.intensity.xray_alpha = lerp(
            self.intensity.xray_alpha,
            self.target_intensity.xray_alpha,
            smooth,
        );
        self.intensity.floor_alpha = lerp(
            self.intensity.floor_alpha,
            self.target_intensity.floor_alpha,
            smooth,
        );
        self.intensity.callout_alpha = lerp(
            self.intensity.callout_alpha,
            self.target_intensity.callout_alpha,
            smooth,
        );
        self.intensity.occluder_enabled = self.target_intensity.occluder_enabled;

        let view_smooth = 1.0 - (-dt * 3.0).exp();
        let tv = self.target_view;
        for k in 0..3 {
            self.current_cam_pos[k] = lerp(self.current_cam_pos[k], tv.cam_pos[k], view_smooth);
            self.current_look_at[k] = lerp(self.current_look_at[k], tv.look_at[k], view_smooth);
        }

        self.base_yaw = lerp(self.base_yaw, tv.base_yaw, view_smooth);
        self.sway_amp = lerp(self.sway_amp, tv.sway_amp, view_smooth);
        self.spin_speed = lerp(self.spin_speed, tv.spin_speed, view_smooth);
        self.cutoff_alpha = lerp(self.cutoff_alpha, tv.cutoff_alpha, view_smooth);
        self.hover_tilt_x = lerp(self.hover_tilt_x, tv.hover_tilt_x, view_smooth);

        let has_focus = tv.focus_box.is_some();
        self.focus_alpha = lerp(
            self.focus_alpha,
            if has_focus { 1.0 } else { 0.0 },
            view_smooth,
        );
        if let Some(b) = tv.focus_box {
            self.fx = lerp(self.fx, b.x, view_smooth);
            self.fy = lerp(self.fy, b.y, view_smooth);
            self.fz = lerp(self.fz, b.z, view_smooth);
            self.fw = lerp(self.fw, b.w, view_smooth);
            self.fh = lerp(self.fh, b.h, view_smooth);
            self.fd = lerp(self.fd, b.d, view_smooth);
        }

        self.time += dt * (0.55 + self.params.speed * 0.65);
        self.spin_accum += dt * self.spin_speed * (0.55 + self.params.speed * 0.65);

        let ptr_smooth = 1.0 - (-dt * 3.2).exp();
        self.pointer[0] = lerp(self.pointer[0], self.pointer_target[0], ptr_smooth);
        self.pointer[1] = lerp(self.pointer[1], self.pointer_target[1], ptr_smooth);
    }

    fn snapshot(&self, skin: &Skin) -> FrameSnapshot {
        let has_focus = self.target_view.focus_box.is_some();
        let parallax_scale = if has_focus { 0.45 } else { 1.0 };
        let px = if self.params.pointer_parallax {
            self.pointer[0] * 1.0 * parallax_scale
        } else {
            0.0
        };
        let py = if self.params.pointer_parallax {
            self.pointer[1] * 0.55 * parallax_scale
        } else {
            0.0
        };

        let cam_pos = [
            self.current_cam_pos[0] + px,
            self.current_cam_pos[1] - py,
            self.current_cam_pos[2],
        ];

        let t = self.time;
        let hover_y = (t * 0.7).sin()
            * if has_focus { 0.03 } else { 0.08 }
            * (0.4 + self.params.energy * 0.6);
        let turntable_yaw = self.base_yaw + self.spin_accum.sin() * self.sway_amp;
        let tilt_x = self.hover_tilt_x + (t * 0.52).cos() * if has_focus { 0.009 } else { 0.022 };
        let tilt_z = (t * 0.44).sin() * if has_focus { 0.007 } else { 0.015 };
        let led_pulse = 0.75 + 0.25 * (0.5 + 0.5 * (t * 2.5).sin());
        let cutoff_x = (self.params.cutoff - 0.5) * (BOX_W - 0.5);

        let shown = |alpha: f32| (alpha * self.strength).min(1.0);
        FrameSnapshot {
            cam_pos,
            look_at: self.current_look_at,
            turntable_yaw,
            hover_y,
            tilt_x,
            tilt_z,
            cutoff_x,
            focus_pos: [self.fx, self.fy, self.fz],
            focus_size: [self.fw, self.fh, self.fd],
            show_model: self.intensity.primary_alpha > 0.005,
            primary_alpha: shown(self.intensity.primary_alpha),
            control_alpha: shown(self.intensity.control_alpha),
            detail_alpha: shown(self.intensity.detail_alpha),
            xray_alpha: shown(self.intensity.xray_alpha),
            floor_alpha: shown(self.intensity.floor_alpha),
            lit_accent_alpha: shown(self.intensity.callout_alpha * led_pulse),
            lit_lcd_alpha: shown(self.intensity.primary_alpha * 0.30),
            cutoff_slice_alpha: shown(self.intensity.callout_alpha * self.cutoff_alpha * 0.75),
            focus_bracket_alpha: shown(self.intensity.callout_alpha * self.focus_alpha * 0.75),
            backing_scale: self.backing_scale,
            bg_color: srgb_f32(skin.ground),
            line_mid: srgb_f32(skin.mix(0.60)),
            line_dark: srgb_f32(skin.mix(0.88)),
            line_ink: srgb_f32(skin.ink),
            callout: srgb_f32(skin.accent),
        }
    }

    #[must_use]
    pub fn paint_callback(&self, rect: Rect) -> PaintCallback {
        self.paint_callback_with_skin(rect, &Skin::SILVER)
    }

    #[must_use]
    pub fn paint_callback_with_skin(&self, rect: Rect, skin: &Skin) -> PaintCallback {
        let snap = self.snapshot(skin);
        let gl_state = Arc::clone(&self.gl_state);
        let gl_failed = Arc::clone(&self.gl_failed);
        PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
                let gl = painter.gl();
                let matches =
                    |w: &Weak<glow::Context>| w.upgrade().is_some_and(|a| Arc::ptr_eq(&a, gl));
                let mut guard = gl_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let needs_init = guard.as_ref().is_none_or(|s| !s.matches_ctx(gl));
                if needs_init {
                    *guard = None;
                    let failed = gl_failed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .is_some_and(matches);
                    if !failed {
                        match GlScene::new(gl) {
                            Ok(scene) => *guard = Some(scene),
                            Err(_) => {
                                *gl_failed
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                    Some(Arc::downgrade(gl));
                            }
                        }
                    }
                }
                if let Some(scene) = guard.as_mut() {
                    if scene.matches_ctx(gl) {
                        use glow::HasContext as _;
                        let target_fbo = painter.intermediate_fbo().or_else(|| {
                            let id = unsafe { gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) }
                                as u32;
                            std::num::NonZeroU32::new(id).map(glow::NativeFramebuffer)
                        });
                        scene.render(gl, &info, target_fbo, &snap);
                    }
                }
            })),
        }
    }
}

// --------------------------------------------------------------------------- OpenGL 3.2 Core

const SOLID_VS: &str = r"#version 150 core
in vec3 aPos;
uniform mat4 uModelView;
uniform mat4 uProj;
uniform float uDepthBias;
out float vFogDepth;
void main() {
    vec4 mvPos = uModelView * vec4(aPos, 1.0);
    vFogDepth = -mvPos.z;
    vec4 clip = uProj * mvPos;
    clip.z -= uDepthBias * clip.w;
    gl_Position = clip;
}
";

const FOG_FS: &str = r"#version 150 core
uniform vec3 uColor;
uniform float uOpacity;
uniform vec3 uFogColor;
uniform float uFogDensity;
in float vFogDepth;
out vec4 fragColor;
void main() {
    float fogFactor = 1.0 - exp(-uFogDensity * uFogDensity * vFogDepth * vFogDepth);
    vec3 col = mix(uColor, uFogColor, clamp(fogFactor, 0.0, 1.0));
    fragColor = vec4(col, uOpacity);
}
";

const SIL_VS: &str = r"#version 150 core
in vec3 aPos;
in vec3 aMid;
in vec3 aNormalA;
in vec3 aNormalB;
uniform mat4 uModel;
uniform mat4 uView;
uniform mat4 uProj;
uniform vec3 uCamPos;
uniform float uDepthBias;
out float vFogDepth;
void main() {
    vec3 worldMid = (uModel * vec4(aMid, 1.0)).xyz;
    mat3 nMat = mat3(uModel);
    vec3 nA = normalize(nMat * aNormalA);
    vec3 nB = normalize(nMat * aNormalB);
    vec3 viewDir = normalize(uCamPos - worldMid);

    float dA = dot(nA, viewDir);
    float dB = dot(nB, viewDir);
    if (dA * dB > 0.0) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        vFogDepth = 0.0;
        return;
    }

    vec4 mvPos = uView * (uModel * vec4(aPos, 1.0));
    vFogDepth = -mvPos.z;
    vec4 clip = uProj * mvPos;
    clip.z -= uDepthBias * clip.w;
    gl_Position = clip;
}
";

const DOT_VS: &str = r"#version 150 core
in vec3 aPos;
uniform mat4 uModelView;
uniform mat4 uProj;
uniform float uSize;
uniform float uPixelRatio;
void main() {
    vec4 mvPosition = uModelView * vec4(aPos, 1.0);
    gl_PointSize = uSize * uPixelRatio * (24.0 / max(-mvPosition.z, 1.0));
    gl_Position = uProj * mvPosition;
}
";

const DOT_FS: &str = r"#version 150 core
uniform vec3 uColor;
uniform float uOpacity;
out vec4 fragColor;
void main() {
    float d = length(gl_PointCoord - vec2(0.5));
    float alpha = 1.0 - smoothstep(0.30, 0.50, d);
    if (alpha <= 0.01) discard;
    fragColor = vec4(uColor, alpha * uOpacity);
}
";

struct SolidUniforms {
    model_view: Option<glow::UniformLocation>,
    proj: Option<glow::UniformLocation>,
    depth_bias: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    opacity: Option<glow::UniformLocation>,
    fog_color: Option<glow::UniformLocation>,
    fog_density: Option<glow::UniformLocation>,
}

struct SilUniforms {
    model: Option<glow::UniformLocation>,
    view: Option<glow::UniformLocation>,
    proj: Option<glow::UniformLocation>,
    cam_pos: Option<glow::UniformLocation>,
    depth_bias: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    opacity: Option<glow::UniformLocation>,
    fog_color: Option<glow::UniformLocation>,
    fog_density: Option<glow::UniformLocation>,
}

struct DotUniforms {
    model_view: Option<glow::UniformLocation>,
    proj: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    pixel_ratio: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    opacity: Option<glow::UniformLocation>,
}

#[allow(dead_code)]
struct IndexedMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    index_count: i32,
}

struct VertexArrayBuf {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    vert_count: i32,
}

struct MsaaTarget {
    fbo: glow::Framebuffer,
    color_rbo: glow::Renderbuffer,
    depth_rbo: glow::Renderbuffer,
    resolve_fbo: Option<glow::Framebuffer>,
    resolve_color_rbo: Option<glow::Renderbuffer>,
    width: i32,
    height: i32,
    requested_samples: i32,
    scaled: bool,
}

impl MsaaTarget {
    unsafe fn destroy(self, gl: &glow::Context) {
        use glow::HasContext as _;
        gl.delete_framebuffer(self.fbo);
        gl.delete_renderbuffer(self.color_rbo);
        gl.delete_renderbuffer(self.depth_rbo);
        if let Some(rfbo) = self.resolve_fbo {
            gl.delete_framebuffer(rfbo);
        }
        if let Some(rcol) = self.resolve_color_rbo {
            gl.delete_renderbuffer(rcol);
        }
    }
}

struct GlScene {
    ctx: Weak<glow::Context>,
    solid_prog: glow::Program,
    solid_u: SolidUniforms,
    sil_prog: glow::Program,
    sil_u: SilUniforms,
    dot_prog: glow::Program,
    dot_u: DotUniforms,
    occluder: IndexedMesh,
    lit_accent: IndexedMesh,
    lit_lcd: IndexedMesh,
    primary_creases: VertexArrayBuf,
    control_creases: VertexArrayBuf,
    detail_creases: VertexArrayBuf,
    xray_creases: VertexArrayBuf,
    primary_sils: VertexArrayBuf,
    control_sils: VertexArrayBuf,
    detail_sils: VertexArrayBuf,
    floor_dots: VertexArrayBuf,
    floor_rules: VertexArrayBuf,
    dim_lines: VertexArrayBuf,
    cutoff_slice: VertexArrayBuf,
    focus_bracket: VertexArrayBuf,
    last_focus_size: [f32; 3],
    msaa: Option<MsaaTarget>,
    msaa_failed: bool,
}

unsafe impl Send for GlScene {}

unsafe fn slice_as_bytes<T>(slice: &[T]) -> &[u8] {
    std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
}

unsafe fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
    attribs: &[(u32, &str)],
) -> Result<glow::Program, String> {
    use glow::HasContext as _;
    let program = gl.create_program()?;
    let vs = gl.create_shader(glow::VERTEX_SHADER)?;
    gl.shader_source(vs, vs_src);
    gl.compile_shader(vs);
    if !gl.get_shader_compile_status(vs) {
        let log = gl.get_shader_info_log(vs);
        gl.delete_shader(vs);
        gl.delete_program(program);
        return Err(format!("vs error: {log}"));
    }
    let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
    gl.shader_source(fs, fs_src);
    gl.compile_shader(fs);
    if !gl.get_shader_compile_status(fs) {
        let log = gl.get_shader_info_log(fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        gl.delete_program(program);
        return Err(format!("fs error: {log}"));
    }
    gl.attach_shader(program, vs);
    gl.attach_shader(program, fs);
    for &(loc, name) in attribs {
        gl.bind_attrib_location(program, loc, name);
    }
    gl.link_program(program);
    gl.detach_shader(program, vs);
    gl.detach_shader(program, fs);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    if !gl.get_program_link_status(program) {
        let log = gl.get_program_info_log(program);
        gl.delete_program(program);
        return Err(format!("link error: {log}"));
    }
    Ok(program)
}

unsafe fn upload_indexed(
    gl: &glow::Context,
    verts: &[PosVertex],
    indices: &[u32],
) -> Result<IndexedMesh, String> {
    use glow::HasContext as _;
    let vao = gl.create_vertex_array()?;
    let vbo = gl.create_buffer()?;
    let ebo = gl.create_buffer()?;
    gl.bind_vertex_array(Some(vao));
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, slice_as_bytes(verts), glow::STATIC_DRAW);
    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
    gl.buffer_data_u8_slice(
        glow::ELEMENT_ARRAY_BUFFER,
        slice_as_bytes(indices),
        glow::STATIC_DRAW,
    );
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, size_of::<PosVertex>() as i32, 0);
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
    Ok(IndexedMesh {
        vao,
        vbo,
        ebo,
        index_count: indices.len() as i32,
    })
}

unsafe fn upload_pos_array(
    gl: &glow::Context,
    verts: &[PosVertex],
    usage: u32,
) -> Result<VertexArrayBuf, String> {
    use glow::HasContext as _;
    let vao = gl.create_vertex_array()?;
    let vbo = gl.create_buffer()?;
    gl.bind_vertex_array(Some(vao));
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, slice_as_bytes(verts), usage);
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, size_of::<PosVertex>() as i32, 0);
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    Ok(VertexArrayBuf {
        vao,
        vbo,
        vert_count: verts.len() as i32,
    })
}

unsafe fn upload_sil_array(
    gl: &glow::Context,
    verts: &[SilVertex],
) -> Result<VertexArrayBuf, String> {
    use glow::HasContext as _;
    let vao = gl.create_vertex_array()?;
    let vbo = gl.create_buffer()?;
    let stride = size_of::<SilVertex>() as i32;
    gl.bind_vertex_array(Some(vao));
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, slice_as_bytes(verts), glow::STATIC_DRAW);
    for loc in 0..4u32 {
        gl.enable_vertex_attrib_array(loc);
        gl.vertex_attrib_pointer_f32(loc, 3, glow::FLOAT, false, stride, (loc as i32) * 12);
    }
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    Ok(VertexArrayBuf {
        vao,
        vbo,
        vert_count: verts.len() as i32,
    })
}

impl GlScene {
    fn matches_ctx(&self, gl: &Arc<glow::Context>) -> bool {
        self.ctx.upgrade().is_some_and(|a| Arc::ptr_eq(&a, gl))
    }

    fn new(gl: &Arc<glow::Context>) -> Result<Self, String> {
        use glow::HasContext as _;
        let geom = shared_geometry();
        unsafe {
            let solid_prog = compile_program(gl, SOLID_VS, FOG_FS, &[(0, "aPos")])?;
            let solid_u = SolidUniforms {
                model_view: gl.get_uniform_location(solid_prog, "uModelView"),
                proj: gl.get_uniform_location(solid_prog, "uProj"),
                depth_bias: gl.get_uniform_location(solid_prog, "uDepthBias"),
                color: gl.get_uniform_location(solid_prog, "uColor"),
                opacity: gl.get_uniform_location(solid_prog, "uOpacity"),
                fog_color: gl.get_uniform_location(solid_prog, "uFogColor"),
                fog_density: gl.get_uniform_location(solid_prog, "uFogDensity"),
            };

            let sil_prog = compile_program(
                gl,
                SIL_VS,
                FOG_FS,
                &[(0, "aPos"), (1, "aMid"), (2, "aNormalA"), (3, "aNormalB")],
            )?;
            let sil_u = SilUniforms {
                model: gl.get_uniform_location(sil_prog, "uModel"),
                view: gl.get_uniform_location(sil_prog, "uView"),
                proj: gl.get_uniform_location(sil_prog, "uProj"),
                cam_pos: gl.get_uniform_location(sil_prog, "uCamPos"),
                depth_bias: gl.get_uniform_location(sil_prog, "uDepthBias"),
                color: gl.get_uniform_location(sil_prog, "uColor"),
                opacity: gl.get_uniform_location(sil_prog, "uOpacity"),
                fog_color: gl.get_uniform_location(sil_prog, "uFogColor"),
                fog_density: gl.get_uniform_location(sil_prog, "uFogDensity"),
            };

            let dot_prog = compile_program(gl, DOT_VS, DOT_FS, &[(0, "aPos")])?;
            let dot_u = DotUniforms {
                model_view: gl.get_uniform_location(dot_prog, "uModelView"),
                proj: gl.get_uniform_location(dot_prog, "uProj"),
                size: gl.get_uniform_location(dot_prog, "uSize"),
                pixel_ratio: gl.get_uniform_location(dot_prog, "uPixelRatio"),
                color: gl.get_uniform_location(dot_prog, "uColor"),
                opacity: gl.get_uniform_location(dot_prog, "uOpacity"),
            };

            let init_bracket = build_focus_bracket_vertices(2.0, 0.5, 1.0);
            Ok(Self {
                ctx: Arc::downgrade(gl),
                solid_prog,
                solid_u,
                sil_prog,
                sil_u,
                dot_prog,
                dot_u,
                occluder: upload_indexed(gl, &geom.occluder_verts, &geom.occluder_indices)?,
                lit_accent: upload_indexed(gl, &geom.lit_accent_verts, &geom.lit_accent_indices)?,
                lit_lcd: upload_indexed(gl, &geom.lit_lcd_verts, &geom.lit_lcd_indices)?,
                primary_creases: upload_pos_array(gl, &geom.primary_creases, glow::STATIC_DRAW)?,
                control_creases: upload_pos_array(gl, &geom.control_creases, glow::STATIC_DRAW)?,
                detail_creases: upload_pos_array(gl, &geom.detail_creases, glow::STATIC_DRAW)?,
                xray_creases: upload_pos_array(gl, &geom.xray_creases, glow::STATIC_DRAW)?,
                primary_sils: upload_sil_array(gl, &geom.primary_sils)?,
                control_sils: upload_sil_array(gl, &geom.control_sils)?,
                detail_sils: upload_sil_array(gl, &geom.detail_sils)?,
                floor_dots: upload_pos_array(gl, &geom.floor_dots, glow::STATIC_DRAW)?,
                floor_rules: upload_pos_array(gl, &geom.floor_rules, glow::STATIC_DRAW)?,
                dim_lines: upload_pos_array(gl, &geom.dim_lines, glow::STATIC_DRAW)?,
                cutoff_slice: upload_pos_array(gl, &geom.cutoff_slice, glow::STATIC_DRAW)?,
                focus_bracket: upload_pos_array(gl, &init_bracket, glow::DYNAMIC_DRAW)?,
                last_focus_size: [2.0, 0.5, 1.0],
                msaa: None,
                msaa_failed: false,
            })
        }
    }

    unsafe fn ensure_msaa(
        &mut self,
        gl: &glow::Context,
        spec: MsaaSpec,
        target_fbo: Option<glow::Framebuffer>,
    ) {
        use glow::HasContext as _;
        if self.msaa_failed {
            return;
        }
        if let Some(ref m) = self.msaa {
            if m.width == spec.width
                && m.height == spec.height
                && m.requested_samples == spec.requested_samples
                && m.scaled == spec.scaled
            {
                return;
            }
        }
        if let Some(old) = self.msaa.take() {
            old.destroy(gl);
        }
        let max_samples = gl.get_parameter_i32(glow::MAX_SAMPLES).clamp(0, 4);
        let (Ok(fbo), Ok(color_rbo), Ok(depth_rbo)) = (
            gl.create_framebuffer(),
            gl.create_renderbuffer(),
            gl.create_renderbuffer(),
        ) else {
            self.msaa_failed = true;
            return;
        };

        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        let attach = |samples: i32| -> bool {
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(color_rbo));
            if samples >= 2 {
                gl.renderbuffer_storage_multisample(
                    glow::RENDERBUFFER,
                    samples,
                    glow::RGBA8,
                    spec.width,
                    spec.height,
                );
            } else {
                gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, spec.width, spec.height);
            }
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(color_rbo),
            );
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth_rbo));
            if samples >= 2 {
                gl.renderbuffer_storage_multisample(
                    glow::RENDERBUFFER,
                    samples,
                    glow::DEPTH_COMPONENT24,
                    spec.width,
                    spec.height,
                );
            } else {
                gl.renderbuffer_storage(
                    glow::RENDERBUFFER,
                    glow::DEPTH_COMPONENT24,
                    spec.width,
                    spec.height,
                );
            }
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth_rbo),
            );
            gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE
        };

        let target_samples = max_samples.min(spec.requested_samples);
        let actual_samples = if target_samples >= 2 && attach(target_samples) {
            Some(target_samples)
        } else if attach(0) {
            Some(0)
        } else {
            None
        };

        let Some(samples) = actual_samples else {
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
            gl.delete_framebuffer(fbo);
            gl.delete_renderbuffer(color_rbo);
            gl.delete_renderbuffer(depth_rbo);
            self.msaa_failed = true;
            return;
        };

        let (resolve_fbo, resolve_color_rbo) = if spec.scaled && samples >= 2 {
            let (Ok(rfbo), Ok(rcol)) = (gl.create_framebuffer(), gl.create_renderbuffer()) else {
                gl.bind_renderbuffer(glow::RENDERBUFFER, None);
                gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                gl.delete_framebuffer(fbo);
                gl.delete_renderbuffer(color_rbo);
                gl.delete_renderbuffer(depth_rbo);
                self.msaa_failed = true;
                return;
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(rfbo));
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rcol));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, spec.width, spec.height);
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(rcol),
            );
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                gl.bind_renderbuffer(glow::RENDERBUFFER, None);
                gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                gl.delete_framebuffer(rfbo);
                gl.delete_renderbuffer(rcol);
                gl.delete_framebuffer(fbo);
                gl.delete_renderbuffer(color_rbo);
                gl.delete_renderbuffer(depth_rbo);
                self.msaa_failed = true;
                return;
            }
            (Some(rfbo), Some(rcol))
        } else {
            (None, None)
        };

        gl.bind_renderbuffer(glow::RENDERBUFFER, None);
        self.msaa = Some(MsaaTarget {
            fbo,
            color_rbo,
            depth_rbo,
            resolve_fbo,
            resolve_color_rbo,
            width: spec.width,
            height: spec.height,
            requested_samples: spec.requested_samples,
            scaled: spec.scaled,
        });
    }

    fn render(
        &mut self,
        gl: &glow::Context,
        info: &egui::PaintCallbackInfo,
        target_fbo: Option<glow::Framebuffer>,
        snap: &FrameSnapshot,
    ) {
        use glow::HasContext as _;

        let vp = info.viewport_in_pixels();
        if vp.width_px <= 0 || vp.height_px <= 0 {
            return;
        }
        let w = vp.width_px;
        let h = vp.height_px;

        let aspect = w as f32 / h as f32;
        let proj = mat4_perspective(20.0, aspect, 0.5, 160.0);
        let view = mat4_look_at(snap.cam_pos, snap.look_at, [0.0, 1.0, 0.0]);

        let turntable = mat4_rot_y(snap.turntable_yaw);
        let model_local = mat4_mul(
            &mat4_translate(0.0, snap.hover_y, 0.0),
            &mat4_mul(&mat4_rot_x(snap.tilt_x), &mat4_rot_z(snap.tilt_z)),
        );
        let model = mat4_mul(&turntable, &model_local);
        let mv_root = view;
        let mv_turntable = mat4_mul(&view, &turntable);
        let mv_model = mat4_mul(&view, &model);

        let spec = msaa_target_spec(w, h, snap.backing_scale);

        unsafe {
            self.ensure_msaa(gl, spec, target_fbo);
            let use_msaa = self.msaa.is_some();
            let render_w = if let Some(ref m) = self.msaa {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(m.fbo));
                gl.disable(glow::SCISSOR_TEST);
                gl.viewport(0, 0, m.width, m.height);
                m.width
            } else {
                w
            };

            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);

            if use_msaa {
                gl.clear_color(snap.bg_color[0], snap.bg_color[1], snap.bg_color[2], 1.0);
                gl.clear_depth_f64(1.0);
                gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            } else {
                gl.clear_depth_f64(1.0);
                gl.clear(glow::DEPTH_BUFFER_BIT);
            }

            // Pass 1: Matte satin-silver depth occluder for clean architectural hidden-line removal.
            if snap.show_model {
                gl.disable(glow::BLEND);
                gl.enable(glow::POLYGON_OFFSET_FILL);
                gl.polygon_offset(2.0, 2.5);
                self.bind_solid(
                    gl,
                    &mv_model,
                    &proj,
                    0.0,
                    snap.bg_color,
                    snap.bg_color,
                    1.0,
                    0.0,
                );
                gl.bind_vertex_array(Some(self.occluder.vao));
                gl.draw_elements(
                    glow::TRIANGLES,
                    self.occluder.index_count,
                    glow::UNSIGNED_INT,
                    0,
                );
                gl.disable(glow::POLYGON_OFFSET_FILL);
                gl.polygon_offset(0.0, 0.0);
            }

            gl.enable(glow::BLEND);
            gl.blend_equation_separate(glow::FUNC_ADD, glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            gl.depth_mask(false);

            // Pass 2: Subtle drafting floor & rotating CAD witness lines
            if snap.floor_alpha > 0.001 {
                gl.depth_func(glow::LESS);
                let dpr = (render_w as f32 / 800.0).clamp(1.0, 2.0);
                gl.enable(glow::PROGRAM_POINT_SIZE);
                gl.use_program(Some(self.dot_prog));
                gl.uniform_matrix_4_f32_slice(self.dot_u.model_view.as_ref(), false, &mv_root);
                gl.uniform_matrix_4_f32_slice(self.dot_u.proj.as_ref(), false, &proj);
                gl.uniform_1_f32(self.dot_u.size.as_ref(), 2.2);
                gl.uniform_1_f32(self.dot_u.pixel_ratio.as_ref(), dpr);
                gl.uniform_3_f32_slice(self.dot_u.color.as_ref(), &snap.line_dark);
                gl.uniform_1_f32(self.dot_u.opacity.as_ref(), snap.floor_alpha * 1.4);
                gl.bind_vertex_array(Some(self.floor_dots.vao));
                gl.draw_arrays(glow::POINTS, 0, self.floor_dots.vert_count);
                gl.disable(glow::PROGRAM_POINT_SIZE);

                self.bind_solid(
                    gl,
                    &mv_root,
                    &proj,
                    0.0,
                    snap.line_mid,
                    snap.bg_color,
                    snap.floor_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.floor_rules.vao));
                gl.draw_arrays(glow::LINES, 0, self.floor_rules.vert_count);

                self.bind_solid(
                    gl,
                    &mv_turntable,
                    &proj,
                    0.0,
                    snap.line_mid,
                    snap.bg_color,
                    snap.floor_alpha * 1.15,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.dim_lines.vao));
                gl.draw_arrays(glow::LINES, 0, self.dim_lines.vert_count);
            }

            // Pass 3: Ultra-faint X-ray hidden-line hint on outer chassis
            if snap.xray_alpha > 0.001 {
                gl.depth_func(glow::GREATER);
                self.bind_solid(
                    gl,
                    &mv_model,
                    &proj,
                    0.0,
                    snap.line_mid,
                    snap.bg_color,
                    snap.xray_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.xray_creases.vao));
                gl.draw_arrays(glow::LINES, 0, self.xray_creases.vert_count);
            }

            // Pass 4: Welded black/graphite creases + GPU silhouette contours
            gl.depth_func(glow::LEQUAL);
            if snap.primary_alpha > 0.001 {
                self.bind_solid(
                    gl,
                    &mv_model,
                    &proj,
                    0.0012,
                    snap.line_dark,
                    snap.bg_color,
                    snap.primary_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.primary_creases.vao));
                gl.draw_arrays(glow::LINES, 0, self.primary_creases.vert_count);
            }
            if snap.control_alpha > 0.001 {
                self.bind_solid(
                    gl,
                    &mv_model,
                    &proj,
                    0.0014,
                    snap.line_ink,
                    snap.bg_color,
                    snap.control_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.control_creases.vao));
                gl.draw_arrays(glow::LINES, 0, self.control_creases.vert_count);
            }
            if snap.detail_alpha > 0.001 {
                self.bind_solid(
                    gl,
                    &mv_model,
                    &proj,
                    0.0011,
                    snap.line_mid,
                    snap.bg_color,
                    snap.detail_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.detail_creases.vao));
                gl.draw_arrays(glow::LINES, 0, self.detail_creases.vert_count);
            }

            if snap.primary_alpha > 0.001 && self.primary_sils.vert_count > 0 {
                self.bind_sil(
                    gl,
                    &model,
                    &view,
                    &proj,
                    snap.cam_pos,
                    0.0018,
                    snap.line_dark,
                    snap.bg_color,
                    snap.primary_alpha,
                );
                gl.bind_vertex_array(Some(self.primary_sils.vao));
                gl.draw_arrays(glow::LINES, 0, self.primary_sils.vert_count);
            }
            if snap.control_alpha > 0.001 && self.control_sils.vert_count > 0 {
                self.bind_sil(
                    gl,
                    &model,
                    &view,
                    &proj,
                    snap.cam_pos,
                    0.0020,
                    snap.line_ink,
                    snap.bg_color,
                    snap.control_alpha,
                );
                gl.bind_vertex_array(Some(self.control_sils.vao));
                gl.draw_arrays(glow::LINES, 0, self.control_sils.vert_count);
            }
            if snap.detail_alpha > 0.001 && self.detail_sils.vert_count > 0 {
                self.bind_sil(
                    gl,
                    &model,
                    &view,
                    &proj,
                    snap.cam_pos,
                    0.0015,
                    snap.line_mid,
                    snap.bg_color,
                    snap.detail_alpha,
                );
                gl.bind_vertex_array(Some(self.detail_sils.vao));
                gl.draw_arrays(glow::LINES, 0, self.detail_sils.vert_count);
            }

            // Pass 5: Cutoff / Formant scanning slice frame
            if snap.cutoff_slice_alpha > 0.005 {
                let slice_mv = mat4_mul(&mv_turntable, &mat4_translate(snap.cutoff_x, 0.0, 0.0));
                self.bind_solid(
                    gl,
                    &slice_mv,
                    &proj,
                    0.0,
                    snap.callout,
                    snap.bg_color,
                    snap.cutoff_slice_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.cutoff_slice.vao));
                gl.draw_arrays(glow::LINES, 0, self.cutoff_slice.vert_count);
            }

            // Pass 6: Subtle LCD plate & active ARP/FDD LEDs
            if snap.lit_accent_alpha > 0.005 {
                gl.depth_func(glow::LESS);
                gl.enable(glow::POLYGON_OFFSET_FILL);
                gl.polygon_offset(-1.5, -1.5);
                if self.lit_accent.index_count > 0 {
                    self.bind_solid(
                        gl,
                        &mv_model,
                        &proj,
                        0.0,
                        snap.callout,
                        snap.bg_color,
                        snap.lit_accent_alpha,
                        FOG_DENSITY,
                    );
                    gl.bind_vertex_array(Some(self.lit_accent.vao));
                    gl.draw_elements(
                        glow::TRIANGLES,
                        self.lit_accent.index_count,
                        glow::UNSIGNED_INT,
                        0,
                    );
                }
                if self.lit_lcd.index_count > 0 {
                    self.bind_solid(
                        gl,
                        &mv_model,
                        &proj,
                        0.0,
                        LCD_TINT,
                        snap.bg_color,
                        snap.lit_lcd_alpha,
                        FOG_DENSITY,
                    );
                    gl.bind_vertex_array(Some(self.lit_lcd.vao));
                    gl.draw_elements(
                        glow::TRIANGLES,
                        self.lit_lcd.index_count,
                        glow::UNSIGNED_INT,
                        0,
                    );
                }
                gl.disable(glow::POLYGON_OFFSET_FILL);
                gl.polygon_offset(0.0, 0.0);
            }

            // Pass 7: Dynamic 3D corner-bracket callout box
            if snap.focus_bracket_alpha > 0.01 {
                if focus_size_changed(self.last_focus_size, snap.focus_size) {
                    let verts = build_focus_bracket_vertices(
                        snap.focus_size[0],
                        snap.focus_size[1],
                        snap.focus_size[2],
                    );
                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.focus_bracket.vbo));
                    gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, slice_as_bytes(&verts));
                    self.last_focus_size = snap.focus_size;
                }
                let focus_mv = mat4_mul(
                    &mv_model,
                    &mat4_translate(snap.focus_pos[0], snap.focus_pos[1], snap.focus_pos[2]),
                );
                gl.depth_func(glow::LEQUAL);
                self.bind_solid(
                    gl,
                    &focus_mv,
                    &proj,
                    0.0,
                    snap.callout,
                    snap.bg_color,
                    snap.focus_bracket_alpha,
                    FOG_DENSITY,
                );
                gl.bind_vertex_array(Some(self.focus_bracket.vao));
                gl.draw_arrays(glow::LINES, 0, self.focus_bracket.vert_count);
            }

            // Resolve MSAA FBO into egui's target framebuffer
            if let Some(ref m) = self.msaa {
                let clip = info.clip_rect_in_pixels();
                if m.scaled {
                    let src_fbo = if let Some(rfbo) = m.resolve_fbo {
                        gl.disable(glow::SCISSOR_TEST);
                        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(m.fbo));
                        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(rfbo));
                        gl.blit_framebuffer(
                            0,
                            0,
                            m.width,
                            m.height,
                            0,
                            0,
                            m.width,
                            m.height,
                            glow::COLOR_BUFFER_BIT,
                            glow::NEAREST,
                        );
                        rfbo
                    } else {
                        m.fbo
                    };
                    gl.enable(glow::SCISSOR_TEST);
                    gl.scissor(
                        clip.left_px,
                        clip.from_bottom_px,
                        clip.width_px,
                        clip.height_px,
                    );
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(src_fbo));
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_fbo);
                    gl.blit_framebuffer(
                        0,
                        0,
                        m.width,
                        m.height,
                        vp.left_px,
                        vp.from_bottom_px,
                        vp.left_px + w,
                        vp.from_bottom_px + h,
                        glow::COLOR_BUFFER_BIT,
                        glow::LINEAR,
                    );
                } else {
                    gl.enable(glow::SCISSOR_TEST);
                    gl.scissor(
                        clip.left_px,
                        clip.from_bottom_px,
                        clip.width_px,
                        clip.height_px,
                    );
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(m.fbo));
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_fbo);
                    gl.blit_framebuffer(
                        0,
                        0,
                        m.width,
                        m.height,
                        vp.left_px,
                        vp.from_bottom_px,
                        vp.left_px + w,
                        vp.from_bottom_px + h,
                        glow::COLOR_BUFFER_BIT,
                        glow::NEAREST,
                    );
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
            }

            // Restore clean GL state (including viewport!) for egui_glow
            gl.viewport(vp.left_px, vp.from_bottom_px, w, h);
            gl.depth_mask(false);
            gl.depth_func(glow::LESS);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::POLYGON_OFFSET_FILL);
            gl.disable(glow::PROGRAM_POINT_SIZE);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
            gl.use_program(None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn bind_solid(
        &self,
        gl: &glow::Context,
        mv: &Mat4,
        proj: &Mat4,
        depth_bias: f32,
        color: [f32; 3],
        fog_color: [f32; 3],
        opacity: f32,
        fog_density: f32,
    ) {
        use glow::HasContext as _;
        gl.use_program(Some(self.solid_prog));
        gl.uniform_matrix_4_f32_slice(self.solid_u.model_view.as_ref(), false, mv);
        gl.uniform_matrix_4_f32_slice(self.solid_u.proj.as_ref(), false, proj);
        gl.uniform_1_f32(self.solid_u.depth_bias.as_ref(), depth_bias);
        gl.uniform_3_f32_slice(self.solid_u.color.as_ref(), &color);
        gl.uniform_1_f32(self.solid_u.opacity.as_ref(), opacity);
        gl.uniform_3_f32_slice(self.solid_u.fog_color.as_ref(), &fog_color);
        gl.uniform_1_f32(self.solid_u.fog_density.as_ref(), fog_density);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn bind_sil(
        &self,
        gl: &glow::Context,
        model: &Mat4,
        view: &Mat4,
        proj: &Mat4,
        cam_pos: [f32; 3],
        depth_bias: f32,
        color: [f32; 3],
        fog_color: [f32; 3],
        opacity: f32,
    ) {
        use glow::HasContext as _;
        gl.use_program(Some(self.sil_prog));
        gl.uniform_matrix_4_f32_slice(self.sil_u.model.as_ref(), false, model);
        gl.uniform_matrix_4_f32_slice(self.sil_u.view.as_ref(), false, view);
        gl.uniform_matrix_4_f32_slice(self.sil_u.proj.as_ref(), false, proj);
        gl.uniform_3_f32_slice(self.sil_u.cam_pos.as_ref(), &cam_pos);
        gl.uniform_1_f32(self.sil_u.depth_bias.as_ref(), depth_bias);
        gl.uniform_3_f32_slice(self.sil_u.color.as_ref(), &color);
        gl.uniform_1_f32(self.sil_u.opacity.as_ref(), opacity);
        gl.uniform_3_f32_slice(self.sil_u.fog_color.as_ref(), &fog_color);
        gl.uniform_1_f32(self.sil_u.fog_density.as_ref(), FOG_DENSITY);
    }
}

impl Backdrop for Bg3d {
    fn prepare(&mut self, ctx: &egui::Context) {
        let native_ppp = ctx
            .native_pixels_per_point()
            .unwrap_or_else(|| ctx.pixels_per_point());
        self.set_backing_scale(native_ppp);
    }

    fn step(&mut self, dt: f32) {
        Bg3d::step(self, dt);
    }

    fn set_page(&mut self, page: usize) {
        self.set_view(BgView::from_page(page));
    }

    fn set_pointer(&mut self, x: f32, y: f32) {
        Bg3d::set_pointer(self, x, y);
    }

    fn repaint_after(&self) -> Option<Duration> {
        if !self.is_visible() {
            return None;
        }
        Some(if self.is_transitioning() {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(33)
        })
    }

    fn shape(&mut self, rect: Rect, skin: &Skin) -> Option<egui::Shape> {
        self.is_visible()
            .then(|| egui::Shape::Callback(self.paint_callback_with_skin(rect, skin)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opacity_scales_every_layer_from_todays_look() {
        let mut bg = Bg3d::new(true);
        let alphas = |bg: &Bg3d| {
            let s = bg.snapshot(&Skin::SILVER);
            [
                s.primary_alpha,
                s.control_alpha,
                s.detail_alpha,
                s.floor_alpha,
            ]
        };
        let today = alphas(&bg);
        bg.set_opacity(DEFAULT_OPACITY);
        assert_eq!(alphas(&bg), today, "the default changes nothing");
        bg.set_opacity(DEFAULT_OPACITY * 2.0);
        for (now, was) in alphas(&bg).into_iter().zip(today) {
            assert!((now - was * 2.0).abs() < 1e-5, "{now} is not twice {was}");
        }
        bg.set_opacity(1.0);
        assert!(alphas(&bg).into_iter().all(|a| a <= 1.0));
        bg.set_opacity(0.0);
        assert_eq!(alphas(&bg), [0.0; 4]);
    }
}
