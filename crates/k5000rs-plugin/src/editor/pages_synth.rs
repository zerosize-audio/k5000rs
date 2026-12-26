//! `FILTER` (DCF + 6-Stage Env), `AMP` (DCA + 6-Stage Env), `MOD` (LFO + Controller Matrix + Macros),
//! and `FX` (Routing Alg 1..4 + EFX 1..4 + Reverb + 7-Band Graphic EQ) pages for `k5000rs`.

use nih_plug_egui::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, Shape, StrokeKind};

use k5000_rs::synth::{dcf_panel_cutoff_hz, dcf_panel_magnitude};

use super::{
    line_ink, parse_label_range, st, Cx, Gui, ACCENT, BUTTON_H, INK, INK2, MUTED, TAB_BAR_Y, W,
};
use crate::patch::{
    efx_name, reverb_name, src_idx, ASSIGN_SRC_NAMES, DCF_MODE_NAMES, FX_CTRL_DEST_NAMES,
    GEQ_BAND_LABELS, LFO_WAVE_NAMES, MOD_DEST_NAMES,
};

impl Gui {
    // ========================================================================= FILTER (DCF)

    pub(crate) fn page_filter(&mut self, cx: &mut Cx) {
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        if self.src >= n_src {
            self.src = 0;
        }
        let s = self.src;
        let all = self.edit_all_sources;

        cx.text(
            pos2(48.0, 94.0),
            Align2::LEFT_CENTER,
            "SOURCE",
            12.0,
            MUTED,
            true,
            2.2,
        );
        let mut src_labels: Vec<&str> = Vec::with_capacity(n_src + 1);
        src_labels.push("ALL");
        src_labels.extend_from_slice(&["1", "2", "3", "4", "5", "6"][..n_src]);
        let sel_idx = if all { 0 } else { s + 1 };
        if let Some(p) = cx.selector(pos2(142.0, 94.0), &src_labels, sel_idx, 13.0, "flt-src-sel") {
            if p == 0 {
                self.edit_all_sources = true;
            } else {
                self.edit_all_sources = false;
                self.src = p - 1;
            }
        }
        let all = self.edit_all_sources;
        let s = self.src;

        let apply = |gui: &mut Gui, idx: usize, v: u8| {
            if gui.edit_all_sources {
                gui.set_source_param_all(idx, v);
            } else {
                gui.set_source_param(s, idx, v);
            }
        };

        let dcf_en = self.patch.sources[s].get(src_idx::DCF_ENABLE) == 0;
        let dcf_mode = self.patch.sources[s].get(src_idx::DCF_MODE).min(1) as usize;
        if let Some(m) = cx.selector(
            pos2(450.0, 94.0),
            &DCF_MODE_NAMES,
            dcf_mode,
            12.0,
            "flt-mode",
        ) {
            apply(self, src_idx::DCF_MODE, m as u8);
        }
        if cx.capsule(
            Rect::from_min_size(pos2(1076.0, 77.0), vec2(156.0, BUTTON_H)),
            if dcf_en { "DCF ACTIVE" } else { "DCF BYPASS" },
            dcf_en,
            "flt-en",
        ) {
            apply(self, src_idx::DCF_ENABLE, if dcf_en { 1 } else { 0 });
        }

        let cut = if all {
            let sum: u32 = (0..n_src)
                .map(|i| self.patch.sources[i].get(src_idx::DCF_CUTOFF) as u32)
                .sum();
            (sum / n_src as u32) as u8
        } else {
            self.patch.sources[s].get(src_idx::DCF_CUTOFF)
        };
        let reso = if all {
            let sum: u32 = (0..n_src)
                .map(|i| self.patch.sources[i].get(src_idx::DCF_RESONANCE) as u32)
                .sum();
            (sum / n_src as u32) as u8
        } else {
            self.patch.sources[s].get(src_idx::DCF_RESONANCE)
        };
        let scope_lbl = if all {
            format!("ALL {n_src} SOURCES")
        } else {
            format!("SOURCE {}", s + 1)
        };
        let title = if dcf_mode == 0 {
            "LOW-PASS 12 DB/OCT"
        } else {
            "HIGH-PASS 12 DB/OCT"
        };
        cx.text(
            pos2(48.0, 128.0),
            Align2::LEFT_TOP,
            title,
            34.0,
            INK,
            false,
            1.0,
        );
        cx.text(
            pos2(50.0, 172.0),
            Align2::LEFT_TOP,
            &format!("K015-FP RESONANT DCF  ·  {scope_lbl}  ·  CUTOFF {cut}  ·  RESO {reso}"),
            11.5,
            MUTED,
            true,
            1.8,
        );

        // Frequency Response Plot (matching Bluebox FILTER screen!)
        let plot = Rect::from_min_max(pos2(48.0, 202.0), pos2(W - 48.0, 356.0));
        cx.plot_grid(plot, 25, 5);
        draw_dcf_response_curve(cx, plot, dcf_mode == 1, cut, reso);
        for &(x, lbl) in &[
            (48.0, "20 HZ"),
            (415.0, "200"),
            (820.0, "2K"),
            (W - 48.0, "20K"),
        ] {
            let al = if x > W - 100.0 {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            cx.text(pos2(x, plot.max.y + 14.0), al, lbl, 10.5, MUTED, true, 1.5);
        }

        // Row 1: 8 Primary DCF Dials
        let y1 = 446.0;
        let dr = 42.0;
        let xs = [110.0, 261.0, 412.0, 563.0, 714.0, 865.0, 1016.0, 1167.0];
        let rsrc = self.reference.sources[s].clone();

        if let Some(v) = cx.dial(
            pos2(xs[0], y1),
            dr,
            "CUTOFF",
            None,
            cut as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_CUTOFF) as i32,
            false,
            None,
            "flt-cut",
        ) {
            apply(self, src_idx::DCF_CUTOFF, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[1], y1),
            dr,
            "RESO",
            None,
            reso as i32,
            0,
            7,
            rsrc.get(src_idx::DCF_RESONANCE) as i32,
            false,
            None,
            "flt-res",
        ) {
            apply(self, src_idx::DCF_RESONANCE, v as u8);
        }
        let p_ed = self.patch.sources[s].get(src_idx::DCF_ENV_DEPTH) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[2], y1),
            dr,
            "ENV AMT",
            None,
            p_ed,
            1,
            127,
            rsrc.get(src_idx::DCF_ENV_DEPTH) as i32,
            true,
            None,
            "flt-ed",
        ) {
            apply(self, src_idx::DCF_ENV_DEPTH, v as u8);
        }
        let p_vel = self.patch.sources[s].get(src_idx::DCF_VELO_DEPTH) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[3], y1),
            dr,
            "VELO",
            None,
            p_vel,
            1,
            127,
            rsrc.get(src_idx::DCF_VELO_DEPTH) as i32,
            true,
            None,
            "flt-vel",
        ) {
            apply(self, src_idx::DCF_VELO_DEPTH, v as u8);
        }
        let p_ks = self.patch.sources[s].get(src_idx::DCF_KS_DEPTH) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[4], y1),
            dr,
            "KEY SCALE",
            None,
            p_ks,
            1,
            127,
            rsrc.get(src_idx::DCF_KS_DEPTH) as i32,
            true,
            None,
            "flt-ks",
        ) {
            apply(self, src_idx::DCF_KS_DEPTH, v as u8);
        }
        let p_lvl = self.patch.sources[s].get(src_idx::DCF_LEVEL) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[5], y1),
            dr,
            "DCF LEVEL",
            None,
            p_lvl,
            0,
            7,
            rsrc.get(src_idx::DCF_LEVEL) as i32,
            false,
            None,
            "flt-lvl",
        ) {
            apply(self, src_idx::DCF_LEVEL, v as u8);
        }
        let p_vc = self.patch.sources[s].get(src_idx::DCF_VELO_CURVE) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[6], y1),
            dr,
            "VEL CURVE",
            None,
            p_vc,
            0,
            11,
            rsrc.get(src_idx::DCF_VELO_CURVE) as i32,
            false,
            None,
            "flt-vc",
        ) {
            apply(self, src_idx::DCF_VELO_CURVE, v as u8);
        }
        let p_bc = self.patch.sources[s].get(src_idx::BENDER_CUTOFF) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[7], y1),
            dr,
            "BEND CUT",
            None,
            p_bc,
            0,
            31,
            rsrc.get(src_idx::BENDER_CUTOFF) as i32,
            false,
            None,
            "flt-bc",
        ) {
            apply(self, src_idx::BENDER_CUTOFF, v as u8);
        }

        cx.hline(526.0);

        // Bottom half: Interactive DCF Envelope Graph (left) + 6 Env Dials + KS/Velo Mod (right)
        cx.caption(pos2(48.0, 546.0), "FILTER ENVELOPE (6-STAGE)", MUTED);
        let a = self.patch.sources[s].get(src_idx::DCF_ATK_TIME);
        let d1 = self.patch.sources[s].get(src_idx::DCF_D1_TIME);
        let l1 = self.patch.sources[s].get(src_idx::DCF_D1_LVL);
        let d2 = self.patch.sources[s].get(src_idx::DCF_D2_TIME);
        let l2 = self.patch.sources[s].get(src_idx::DCF_D2_LVL);
        let rel = self.patch.sources[s].get(src_idx::DCF_REL_TIME);

        let env_r = Rect::from_min_max(pos2(48.0, 584.0), pos2(624.0, 840.0));
        cx.plot_grid(env_r, 13, 5);
        draw_k5k_6stage_env(cx, env_r.shrink(8.0), a, d1, l1, d2, l2, rel);

        let er1 = 626.0;
        let er2 = 772.0;
        let exs = [696.0, 798.0, 900.0, 1002.0, 1104.0, 1206.0];
        let sr = 32.0;
        if let Some(v) = cx.dial(
            pos2(exs[0], er1),
            sr,
            "ATTACK",
            None,
            a as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_ATK_TIME) as i32,
            false,
            None,
            "fe-a",
        ) {
            apply(self, src_idx::DCF_ATK_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[1], er1),
            sr,
            "DECAY 1",
            None,
            d1 as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_D1_TIME) as i32,
            false,
            None,
            "fe-d1",
        ) {
            apply(self, src_idx::DCF_D1_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[2], er1),
            sr,
            "LEVEL 1",
            None,
            l1 as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_D1_LVL) as i32,
            false,
            None,
            "fe-l1",
        ) {
            apply(self, src_idx::DCF_D1_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[3], er1),
            sr,
            "DECAY 2",
            None,
            d2 as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_D2_TIME) as i32,
            false,
            None,
            "fe-d2",
        ) {
            apply(self, src_idx::DCF_D2_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[4], er1),
            sr,
            "LEVEL 2",
            None,
            l2 as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_D2_LVL) as i32,
            false,
            None,
            "fe-l2",
        ) {
            apply(self, src_idx::DCF_D2_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[5], er1),
            sr,
            "RELEASE",
            None,
            rel as i32,
            0,
            127,
            rsrc.get(src_idx::DCF_REL_TIME) as i32,
            false,
            None,
            "fe-rel",
        ) {
            apply(self, src_idx::DCF_REL_TIME, v as u8);
        }

        let ks_a = self.patch.sources[s].get(src_idx::DCF_KS_ATK) as i32;
        if let Some(v) = cx.dial(
            pos2(exs[0], er2),
            sr,
            "KS ATK",
            None,
            ks_a,
            1,
            127,
            rsrc.get(src_idx::DCF_KS_ATK) as i32,
            true,
            None,
            "fe-ksa",
        ) {
            apply(self, src_idx::DCF_KS_ATK, v as u8);
        }
        let ks_d1 = self.patch.sources[s].get(src_idx::DCF_KS_D1) as i32;
        if let Some(v) = cx.dial(
            pos2(exs[1], er2),
            sr,
            "KS D1",
            None,
            ks_d1,
            1,
            127,
            rsrc.get(src_idx::DCF_KS_D1) as i32,
            true,
            None,
            "fe-ksd1",
        ) {
            apply(self, src_idx::DCF_KS_D1, v as u8);
        }
        let vl_l = self.patch.sources[s].get(src_idx::DCF_VELO_LVL) as i32;
        if let Some(v) = cx.dial(
            pos2(exs[2], er2),
            sr,
            "VEL LVL",
            None,
            vl_l,
            1,
            127,
            rsrc.get(src_idx::DCF_VELO_LVL) as i32,
            true,
            None,
            "fe-vll",
        ) {
            apply(self, src_idx::DCF_VELO_LVL, v as u8);
        }
        let vl_a = self.patch.sources[s].get(src_idx::DCF_VELO_ATK) as i32;
        if let Some(v) = cx.dial(
            pos2(exs[3], er2),
            sr,
            "VEL ATK",
            None,
            vl_a,
            1,
            127,
            rsrc.get(src_idx::DCF_VELO_ATK) as i32,
            true,
            None,
            "fe-vla",
        ) {
            apply(self, src_idx::DCF_VELO_ATK, v as u8);
        }
        let vl_d1 = self.patch.sources[s].get(src_idx::DCF_VELO_D1) as i32;
        if let Some(v) = cx.dial(
            pos2(exs[4], er2),
            sr,
            "VEL D1",
            None,
            vl_d1,
            1,
            127,
            rsrc.get(src_idx::DCF_VELO_D1) as i32,
            true,
            None,
            "fe-vld1",
        ) {
            apply(self, src_idx::DCF_VELO_D1, v as u8);
        }
    }

    // ========================================================================= AMP (DCA)

    pub(crate) fn page_amp(&mut self, cx: &mut Cx) {
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        if self.src >= n_src {
            self.src = 0;
        }
        let s = self.src;
        let all = self.edit_all_sources;

        cx.text(
            pos2(48.0, 94.0),
            Align2::LEFT_CENTER,
            "SOURCE",
            12.0,
            MUTED,
            true,
            2.2,
        );
        let mut src_labels: Vec<&str> = Vec::with_capacity(n_src + 1);
        src_labels.push("ALL");
        src_labels.extend_from_slice(&["1", "2", "3", "4", "5", "6"][..n_src]);
        let sel_idx = if all { 0 } else { s + 1 };
        if let Some(p) = cx.selector(pos2(142.0, 94.0), &src_labels, sel_idx, 13.0, "amp-src-sel") {
            if p == 0 {
                self.edit_all_sources = true;
            } else {
                self.edit_all_sources = false;
                self.src = p - 1;
            }
        }
        let all = self.edit_all_sources;
        let s = self.src;
        let apply = |gui: &mut Gui, idx: usize, v: u8| {
            if gui.edit_all_sources {
                gui.set_source_param_all(idx, v);
            } else {
                gui.set_source_param(s, idx, v);
            }
        };

        let a = self.patch.sources[s].get(src_idx::DCA_ATK_TIME);
        let d1 = self.patch.sources[s].get(src_idx::DCA_D1_TIME);
        let l1 = self.patch.sources[s].get(src_idx::DCA_D1_LVL);
        let d2 = self.patch.sources[s].get(src_idx::DCA_D2_TIME);
        let l2 = self.patch.sources[s].get(src_idx::DCA_D2_LVL);
        let rel = self.patch.sources[s].get(src_idx::DCA_REL_TIME);
        let scope_lbl = if all {
            format!("ALL {n_src} SOURCES")
        } else {
            format!("SOURCE {}", s + 1)
        };

        cx.text(
            pos2(48.0, 128.0),
            Align2::LEFT_TOP,
            "AMPLIFIER & 6-STAGE DCA",
            34.0,
            INK,
            false,
            1.0,
        );
        cx.text(
            pos2(50.0, 172.0),
            Align2::LEFT_TOP,
            &format!(
                "{scope_lbl}  ·  ATK {a}  ·  D1 {d1} / L1 {l1}  ·  D2 {d2} / L2 {l2}  ·  REL {rel}"
            ),
            11.5,
            MUTED,
            true,
            1.6,
        );

        let env_r = Rect::from_min_max(pos2(48.0, 206.0), pos2(W - 48.0, 412.0));
        cx.plot_grid(env_r, 25, 5);
        draw_k5k_6stage_env(cx, env_r.shrink(10.0), a, d1, l1, d2, l2, rel);

        // Row 1: Primary DCA Envelope + Output Level/Pan
        let y1 = 506.0;
        let dr = 42.0;
        let xs = [110.0, 261.0, 412.0, 563.0, 714.0, 865.0, 1016.0, 1167.0];
        let rsrc = self.reference.sources[s].clone();

        if let Some(v) = cx.dial(
            pos2(xs[0], y1),
            dr,
            "ATTACK",
            None,
            a as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_ATK_TIME) as i32,
            false,
            None,
            "amp-a",
        ) {
            apply(self, src_idx::DCA_ATK_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[1], y1),
            dr,
            "DECAY 1",
            None,
            d1 as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_D1_TIME) as i32,
            false,
            None,
            "amp-d1",
        ) {
            apply(self, src_idx::DCA_D1_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[2], y1),
            dr,
            "LEVEL 1",
            None,
            l1 as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_D1_LVL) as i32,
            false,
            None,
            "amp-l1",
        ) {
            apply(self, src_idx::DCA_D1_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[3], y1),
            dr,
            "DECAY 2",
            None,
            d2 as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_D2_TIME) as i32,
            false,
            None,
            "amp-d2",
        ) {
            apply(self, src_idx::DCA_D2_TIME, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[4], y1),
            dr,
            "LEVEL 2",
            None,
            l2 as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_D2_LVL) as i32,
            false,
            None,
            "amp-l2",
        ) {
            apply(self, src_idx::DCA_D2_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(xs[5], y1),
            dr,
            "RELEASE",
            None,
            rel as i32,
            0,
            127,
            rsrc.get(src_idx::DCA_REL_TIME) as i32,
            false,
            None,
            "amp-rel",
        ) {
            apply(self, src_idx::DCA_REL_TIME, v as u8);
        }
        let vol = self.patch.sources[s].get(src_idx::VOLUME) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[6], y1),
            dr,
            "SRC VOL",
            None,
            vol,
            0,
            127,
            rsrc.get(src_idx::VOLUME) as i32,
            false,
            None,
            "amp-vol",
        ) {
            apply(self, src_idx::VOLUME, v as u8);
        }
        let pan = self.patch.sources[s].get(src_idx::PAN_VALUE) as i32;
        if let Some(v) = cx.dial(
            pos2(xs[7], y1),
            dr,
            "PAN",
            None,
            pan,
            1,
            127,
            rsrc.get(src_idx::PAN_VALUE) as i32,
            true,
            None,
            "amp-pan",
        ) {
            apply(self, src_idx::PAN_VALUE, v as u8);
        }

        cx.hline(596.0);
        cx.caption(
            pos2(48.0, 616.0),
            "KEY SCALING & VELOCITY MODULATION",
            MUTED,
        );

        let y2 = 724.0;
        let sr = 38.0;
        let xs2 = [
            104.0, 236.0, 368.0, 500.0, 632.0, 764.0, 896.0, 1028.0, 1160.0,
        ];
        let items: [(usize, &str, bool); 9] = [
            (src_idx::DCA_VELO_CURVE, "VEL CURVE", false),
            (src_idx::DCA_KS_LVL, "KS LEVEL", true),
            (src_idx::DCA_KS_ATK, "KS ATK", true),
            (src_idx::DCA_KS_D1, "KS D1", true),
            (src_idx::DCA_KS_REL, "KS REL", true),
            (src_idx::DCA_VELO_LVL, "VEL LVL", true),
            (src_idx::DCA_VELO_ATK, "VEL ATK", true),
            (src_idx::DCA_VELO_D1, "VEL D1", true),
            (src_idx::DCA_VELO_REL, "VEL REL", true),
        ];
        for (i, &(idx, lbl, bip)) in items.iter().enumerate() {
            let cur = self.patch.sources[s].get(idx) as i32;
            let (lo, hi) = if idx == src_idx::DCA_VELO_CURVE {
                (0, 11)
            } else {
                (1, 127)
            };
            let def = (rsrc.get(idx) as i32).clamp(lo, hi);
            if let Some(v) = cx.dial(
                pos2(xs2[i], y2),
                sr,
                lbl,
                None,
                cur,
                lo,
                hi,
                def,
                bip,
                None,
                &format!("amp-m-{i}"),
            ) {
                apply(self, idx, v as u8);
            }
        }
    }

    // ========================================================================= MOD (LFO + Matrix + Macros)

    pub(crate) fn page_mod(&mut self, cx: &mut Cx) {
        let n_src = self.patch.common.num_sources() as usize;
        if self.src >= n_src {
            self.src = 0;
        }
        let s = self.src;

        cx.text(
            pos2(48.0, 94.0),
            Align2::LEFT_CENTER,
            "SOURCE",
            12.0,
            MUTED,
            true,
            2.2,
        );
        let src_labels: Vec<&str> = ["1", "2", "3", "4", "5", "6"][..n_src].to_vec();
        if let Some(p) = cx.selector(pos2(142.0, 94.0), &src_labels, s, 13.0, "mod-src-sel") {
            self.src = p;
        }

        // Top Band: Per-Source LFO
        let lfo_w = self.patch.sources[s].get(src_idx::LFO_WAVE).min(4) as usize;
        cx.text(
            pos2(360.0, 94.0),
            Align2::LEFT_CENTER,
            "LFO WAVE",
            11.5,
            MUTED,
            true,
            2.0,
        );
        if let Some(w) = cx.selector(pos2(468.0, 94.0), &LFO_WAVE_NAMES, lfo_w, 12.0, "mod-lfo-w") {
            self.set_source_param(s, src_idx::LFO_WAVE, w as u8);
        }

        cx.caption(
            pos2(48.0, 134.0),
            &format!("SOURCE {}  ·  LOW-FREQUENCY OSCILLATOR", s + 1),
            INK,
        );
        let y_lfo = 224.0;
        let lr = 38.0;
        let lxs = [
            98.0, 218.0, 338.0, 458.0, 578.0, 698.0, 818.0, 938.0, 1058.0, 1178.0,
        ];
        let lfo_specs: [(usize, &str, bool); 10] = [
            (src_idx::LFO_SPEED, "SPEED", false),
            (src_idx::LFO_DELAY, "DELAY", false),
            (src_idx::LFO_FADE_IN, "FADE IN", false),
            (src_idx::LFO_FADE_SPEED, "FADE SPD", false),
            (src_idx::LFO_PITCH_DEP, "VIBRATO", false),
            (src_idx::LFO_PITCH_KS, "VIB KS", true),
            (src_idx::LFO_DCF_DEP, "GROWL", false),
            (src_idx::LFO_DCF_KS, "GRW KS", true),
            (src_idx::LFO_DCA_DEP, "TREMOLO", false),
            (src_idx::LFO_DCA_KS, "TRM KS", true),
        ];
        let rsrc = self.reference.sources[s].clone();
        for (i, &(idx, lbl, bip)) in lfo_specs.iter().enumerate() {
            let cur = self.patch.sources[s].get(idx) as i32;
            let (lo, hi) = if bip { (1, 127) } else { (0, 127) };
            let def = (rsrc.get(idx) as i32).clamp(lo, hi);
            if let Some(v) = cx.dial(
                pos2(lxs[i], y_lfo),
                lr,
                lbl,
                None,
                cur,
                lo,
                hi,
                def,
                bip,
                None,
                &format!("lfo-{i}"),
            ) {
                self.set_source_param(s, idx, v as u8);
            }
        }

        cx.hline(306.0);

        // Middle Band: Full Source Controller Modulation Matrix (Aftertouch 1/2, Mod Wheel 1/2, Express 1/2, Assign 1/2)
        cx.caption(
            pos2(48.0, 326.0),
            &format!("SOURCE {}  ·  CONTROLLER MODULATION MATRIX", s + 1),
            INK,
        );

        let matrix_rows: [(&str, Option<usize>, usize, usize); 8] = [
            (
                "AFTERTOUCH 1",
                None,
                src_idx::PRESS_DST1,
                src_idx::PRESS_DEP1,
            ),
            (
                "AFTERTOUCH 2",
                None,
                src_idx::PRESS_DST2,
                src_idx::PRESS_DEP2,
            ),
            (
                "MOD WHEEL 1",
                None,
                src_idx::WHEEL_DST1,
                src_idx::WHEEL_DEP1,
            ),
            (
                "MOD WHEEL 2",
                None,
                src_idx::WHEEL_DST2,
                src_idx::WHEEL_DEP2,
            ),
            ("EXPRESSION 1", None, src_idx::EXPR_DST1, src_idx::EXPR_DEP1),
            ("EXPRESSION 2", None, src_idx::EXPR_DST2, src_idx::EXPR_DEP2),
            (
                "ASSIGNABLE 1",
                Some(src_idx::ASSIGN1_SRC),
                src_idx::ASSIGN1_DST,
                src_idx::ASSIGN1_DEP,
            ),
            (
                "ASSIGNABLE 2",
                Some(src_idx::ASSIGN2_SRC),
                src_idx::ASSIGN2_DST,
                src_idx::ASSIGN2_DEP,
            ),
        ];
        for (i, &(name, src_opt, dst_i, dep_i)) in matrix_rows.iter().enumerate() {
            let col = i / 4;
            let row = i % 4;
            let bx = 48.0 + col as f32 * 604.0;
            let by = 374.0 + row as f32 * 64.0;

            if let Some(si) = src_opt {
                let hi = (ASSIGN_SRC_NAMES.len() - 1) as i32;
                let sv = (self.patch.sources[s].get(si) as i32).min(hi);
                let ref_sv = (rsrc.get(si) as i32).min(hi);
                if let Some(v) = cx.stepper(
                    pos2(bx, by),
                    160.0,
                    name,
                    sv,
                    0,
                    hi,
                    ref_sv,
                    |v| ASSIGN_SRC_NAMES[v as usize].to_string(),
                    &format!("msrc-{i}"),
                ) {
                    self.set_source_param(s, si, v as u8);
                }
            } else {
                cx.text(
                    pos2(bx, by),
                    Align2::LEFT_CENTER,
                    name,
                    12.0,
                    INK2,
                    true,
                    1.6,
                );
            }

            let d_hi = (MOD_DEST_NAMES.len() - 1) as i32;
            let dv = (self.patch.sources[s].get(dst_i) as i32).min(d_hi);
            let ref_dv = (rsrc.get(dst_i) as i32).min(d_hi);
            if let Some(v) = cx.stepper(
                pos2(bx + 178.0, by),
                188.0,
                if row == 0 { "DESTINATION" } else { "" },
                dv,
                0,
                d_hi,
                ref_dv,
                |v| MOD_DEST_NAMES[v as usize].to_string(),
                &format!("mdst-{i}"),
            ) {
                self.set_source_param(s, dst_i, v as u8);
            }

            let dep = self.patch.sources[s].get(dep_i) as i32;
            let ref_dep = (rsrc.get(dep_i) as i32).clamp(1, 127);
            if let Some(v) = cx.stepper(
                pos2(bx + 382.0, by),
                146.0,
                if row == 0 { "DEPTH" } else { "" },
                dep,
                1,
                127,
                ref_dep,
                |v| format!("{:+}", v - 64),
                &format!("mdep-{i}"),
            ) {
                self.set_source_param(s, dep_i, v as u8);
            }
        }

        cx.hline(638.0);

        // Bottom Band: K5000S/R macro controllers 1..4 (each has 2 target params + 2 depths).
        // The K5000W OS ignores them (see `COMMON_SR_ONLY`): they only matter for exported patches.
        cx.caption(
            pos2(48.0, 658.0),
            "K5000S/R MACRO CONTROLLERS 1–4 (SAVED IN THE PATCH, NO EFFECT IN THE K5000W OS)",
            MUTED,
        );
        for m in 0..4 {
            let mx = 48.0 + m as f32 * 300.0;
            let p1_idx = 22 + m * 2;
            let p2_idx = 23 + m * 2;
            let d1_idx = 30 + m * 2;
            let d2_idx = 31 + m * 2;

            let p1 = (self.patch.common.raw[p1_idx] as i32).min(19);
            let p2 = (self.patch.common.raw[p2_idx] as i32).min(19);
            let d1 = self.patch.common.raw[d1_idx] as i32;
            let d2 = self.patch.common.raw[d2_idx] as i32;
            let ref_p1 = (self.reference.common.raw[p1_idx] as i32).min(19);
            let ref_p2 = (self.reference.common.raw[p2_idx] as i32).min(19);
            let ref_d1 = (self.reference.common.raw[d1_idx] as i32).clamp(33, 95);
            let ref_d2 = (self.reference.common.raw[d2_idx] as i32).clamp(33, 95);

            cx.text(
                pos2(mx, 694.0),
                Align2::LEFT_CENTER,
                &format!("MACRO {}", m + 1),
                11.5,
                ACCENT,
                true,
                2.0,
            );
            if let Some(v) = cx.stepper(
                pos2(mx, 734.0),
                160.0,
                "TARGET A",
                p1,
                0,
                19,
                ref_p1,
                |v| MOD_DEST_NAMES[v as usize].to_string(),
                &format!("mac-p1-{m}"),
            ) {
                self.set_common(p1_idx, v as u8);
            }
            if let Some(v) = cx.stepper(
                pos2(mx + 170.0, 734.0),
                108.0,
                "DEPTH",
                d1,
                33,
                95,
                ref_d1,
                |v| format!("{:+}", v - 64),
                &format!("mac-d1-{m}"),
            ) {
                self.set_common(d1_idx, v as u8);
            }
            if let Some(v) = cx.stepper(
                pos2(mx, 804.0),
                160.0,
                "TARGET B",
                p2,
                0,
                19,
                ref_p2,
                |v| MOD_DEST_NAMES[v as usize].to_string(),
                &format!("mac-p2-{m}"),
            ) {
                self.set_common(p2_idx, v as u8);
            }
            if let Some(v) = cx.stepper(
                pos2(mx + 170.0, 804.0),
                108.0,
                "DEPTH",
                d2,
                33,
                95,
                ref_d2,
                |v| format!("{:+}", v - 64),
                &format!("mac-d2-{m}"),
            ) {
                self.set_common(d2_idx, v as u8);
            }
        }
    }

    // ========================================================================= FX & 7-BAND GRAPHIC EQ

    pub(crate) fn page_fx(&mut self, cx: &mut Cx) {
        // Top signal chain (matching Bluebox FX screen!)
        let y_chain = 128.0;
        cx.painter().line_segment(
            [pos2(118.0, y_chain), pos2(1162.0, y_chain)],
            st(1.0, line_ink(0.35)),
        );

        let alg = self.patch.fx.algorithm as usize;
        for slot in 0..4 {
            let x = 118.0 + slot as f32 * 184.0;
            let e = self.patch.fx.efx[slot];
            let active = e.depth > 0;
            let sub = format!(
                "{} · {}",
                efx_name(e.fx_type)
                    .chars()
                    .take(10)
                    .collect::<String>()
                    .to_uppercase(),
                e.depth
            );
            if cx.flow_node(
                pos2(x, y_chain),
                26.0,
                active,
                &format!("EFX {}", slot + 1),
                &sub,
                true,
                &format!("fx-n-{slot}"),
            ) {
                self.fx_slot = slot;
            }
        }
        let rev = self.patch.fx.reverb_type;
        let rwet = self.patch.fx.reverb_wet;
        cx.flow_node(
            pos2(870.0, y_chain),
            26.0,
            rwet > 0,
            "REVERB",
            &format!("{} · {rwet}", reverb_name(rev).to_uppercase()),
            true,
            "fx-n-rev",
        );
        cx.flow_node(
            pos2(1024.0, y_chain),
            26.0,
            true,
            "7-BAND EQ",
            "63HZ–16KHZ",
            true,
            "fx-n-eq",
        );
        let fx_en = self.params.fx_enable.value();
        cx.flow_node(
            pos2(1162.0, y_chain),
            26.0,
            fx_en,
            "OUT",
            &format!("ALG {}", alg + 1),
            true,
            "fx-n-out",
        );

        cx.hline(214.0);

        // Algorithm Selector & Active EFX Slot Editor (left half) + Reverb Editor (right half)
        cx.caption(pos2(48.0, 232.0), "ROUTING ALGORITHM", MUTED);
        if let Some(a) = cx.selector(
            pos2(240.0, 238.0),
            &[
                "ALG 1 (SER)",
                "ALG 2 (PAR 1)",
                "ALG 3 (PAR 2)",
                "ALG 4 (DUAL)",
            ],
            alg,
            11.5,
            "fx-alg",
        ) {
            self.set_fx_alg(a as u8);
        }

        if cx.capsule(
            Rect::from_min_size(pos2(1062.0, 214.0), vec2(170.0, BUTTON_H)),
            if fx_en {
                "FX RACK ON"
            } else {
                "BYPASSED (DRY)"
            },
            fx_en,
            "fx-en-cap",
        ) {
            let next = !fx_en;
            self.update_settings(|st| st.enable_fx = next);
            cx.sync_bool_param(&self.params.fx_enable, next);
            self.shared
                .push_control(crate::engine::Control::SetEnableFx(next));
        }

        // Left Panel: EFX 1..4 Slot Editor
        cx.caption(pos2(48.0, 274.0), "MULTI-EFFECT SLOTS", MUTED);
        if let Some(sl) = cx.selector(
            pos2(240.0, 282.0),
            &["EFX 1", "EFX 2", "EFX 3", "EFX 4"],
            self.fx_slot,
            12.0,
            "fx-slot-sel",
        ) {
            self.fx_slot = sl;
        }
        let slot = self.fx_slot;
        let e = self.patch.fx.efx[slot];
        let re = self.reference.fx.efx[slot];
        if let Some(v) = cx.stepper(
            pos2(48.0, 344.0),
            340.0,
            &format!("EFX {} TYPE (37 ALGORITHMS)", slot + 1),
            e.fx_type as i32,
            11,
            47,
            (re.fx_type as i32).clamp(11, 47),
            |v| format!("{:02}  {}", v, efx_name(v as u8).to_uppercase()),
            "fx-efx-type",
        ) {
            self.set_efx(slot, 0, v as u8);
        }

        let ey = 456.0;
        let er = 38.0;
        let exs = [104.0, 224.0, 344.0, 464.0, 584.0];
        if let Some(v) = cx.dial(
            pos2(exs[0], ey),
            er,
            "DEPTH",
            None,
            e.depth as i32,
            0,
            100,
            re.depth as i32,
            false,
            None,
            "efx-dep",
        ) {
            self.set_efx(slot, 1, v as u8);
        }
        for p_i in 0..4 {
            let pv = e.p[p_i] as i32;
            if let Some(v) = cx.dial(
                pos2(exs[p_i + 1], ey),
                er,
                &format!("PARAM {}", p_i + 1),
                None,
                pv,
                0,
                127,
                re.p[p_i] as i32,
                false,
                None,
                &format!("efx-p-{p_i}"),
            ) {
                self.set_efx(slot, p_i + 2, v as u8);
            }
        }

        // Right Panel: Reverb Unit (11 Algorithms)
        cx.vline(656.0, 268.0, 530.0);
        cx.caption(pos2(686.0, 274.0), "REVERB PROCESSOR", MUTED);
        let ref_rev = (self.reference.fx.reverb_type as i32).min(10);
        if let Some(v) = cx.stepper(
            pos2(686.0, 344.0),
            340.0,
            "REVERB TYPE (11 ALGORITHMS)",
            rev as i32,
            0,
            10,
            ref_rev,
            |v| format!("{:02}  {}", v + 1, reverb_name(v as u8).to_uppercase()),
            "fx-rev-type",
        ) {
            self.set_reverb(0, v as u8);
        }

        let rxs = [734.0, 852.0, 970.0, 1088.0, 1202.0];
        let rev_labels = ["WET MIX", "TIME", "DAMP", "PRE-DLY", "HI-CUT"];
        if let Some(v) = cx.dial(
            pos2(rxs[0], ey),
            er,
            rev_labels[0],
            None,
            rwet as i32,
            0,
            100,
            self.reference.fx.reverb_wet as i32,
            false,
            None,
            "rev-wet",
        ) {
            self.set_reverb(1, v as u8);
        }
        for i in 0..4 {
            let rv = self.patch.fx.reverb_p[i] as i32;
            if let Some(v) = cx.dial(
                pos2(rxs[i + 1], ey),
                er,
                rev_labels[i + 1],
                None,
                rv,
                0,
                100,
                self.reference.fx.reverb_p[i] as i32,
                false,
                None,
                &format!("rev-p-{i}"),
            ) {
                self.set_reverb(i + 2, v as u8);
            }
        }

        cx.hline(546.0);

        // Bottom Band: Interactive 7-Band Graphic EQ (-12..+12 dB) + Real-time FX Control 1/2
        cx.caption(
            pos2(48.0, 566.0),
            "7-BAND GRAPHIC EQ  ·  DRAG / DBL-CLICK / ALT-RESET",
            INK,
        );
        if cx.button(
            Rect::from_min_size(pos2(598.0, 558.0), vec2(118.0, BUTTON_H)),
            "FLAT EQ",
            false,
            "eq-flat",
        ) {
            let mut syx = Vec::with_capacity(7 * 14);
            for (b, slot) in self.patch.fx.geq.iter_mut().enumerate() {
                if *slot != 64 {
                    *slot = 64;
                    syx.extend_from_slice(&crate::patch::sysex_geq(b as u8, 64));
                }
            }
            if !syx.is_empty() {
                self.shared
                    .push_control(crate::engine::Control::SendSysex(syx));
                self.persist_patch();
            }
        }

        let eq_r = Rect::from_min_max(pos2(48.0, 608.0), pos2(716.0, 832.0));
        cx.painter().rect_stroke(
            eq_r,
            CornerRadius::same(3),
            st(1.0, line_ink(0.32)),
            StrokeKind::Inside,
        );
        let mid_y = eq_r.center().y;
        cx.painter().line_segment(
            [pos2(eq_r.min.x + 8.0, mid_y), pos2(eq_r.max.x - 8.0, mid_y)],
            st(1.0, line_ink(0.28)),
        );

        let col_w = (eq_r.width() - 32.0) / 7.0;
        for (b, &band_lbl) in GEQ_BAND_LABELS.iter().enumerate() {
            let cx_b = eq_r.min.x + 16.0 + (b as f32 + 0.5) * col_w;
            let bar_hit = Rect::from_center_size(
                pos2(cx_b, mid_y + 4.0),
                vec2(col_w - 14.0, eq_r.height() - 52.0),
            );
            let lbl_hit = Rect::from_center_size(pos2(cx_b, eq_r.min.y + 15.0), vec2(56.0, 22.0));
            let resp = cx.ui.interact(
                bar_hit,
                egui::Id::new(("geq-b", b)),
                Sense::click_and_drag(),
            );
            let lbl_resp = cx
                .ui
                .interact(lbl_hit, egui::Id::new(("geq-lbl", b)), Sense::click());
            let raw = self.patch.fx.geq[b] as i32;
            let ref_raw = self.reference.fx.geq[b];
            let db = 2 * (raw - 64); // -12..+12, as on the K5000's display
            let norm = db as f32 / 12.0;
            let y_val = mid_y - norm * (bar_hit.height() * 0.45);
            let fill_r = Rect::from_min_max(
                pos2(cx_b - 14.0, y_val.min(mid_y)),
                pos2(cx_b + 14.0, y_val.max(mid_y)),
            );
            cx.painter().rect_filled(
                fill_r,
                CornerRadius::same(2),
                if db != 0 { INK } else { line_ink(0.35) },
            );
            cx.painter().circle_filled(
                pos2(cx_b, y_val),
                4.0,
                if resp.dragged_by(egui::PointerButton::Primary) {
                    ACCENT
                } else {
                    INK
                },
            );

            cx.text(
                pos2(cx_b, eq_r.min.y + 15.0),
                Align2::CENTER_CENTER,
                &format!("{db:+}dB"),
                11.0,
                if lbl_resp.hovered() { ACCENT } else { INK2 },
                true,
                0.5,
            );
            cx.text(
                pos2(cx_b, eq_r.max.y - 14.0),
                Align2::CENTER_CENTER,
                band_lbl,
                11.0,
                MUTED,
                true,
                1.0,
            );

            let before = cx.before_press(&resp, raw);
            if let Some(prev) = before {
                self.set_geq(b, prev as u8);
            } else if (resp.clicked() || lbl_resp.clicked()) && cx.alt() {
                self.set_geq(b, ref_raw);
            } else if (resp.clicked() || resp.dragged_by(egui::PointerButton::Primary)) && !cx.alt()
            {
                if let Some(p) = resp.interact_pointer_pos() {
                    let frac = ((mid_y - p.y) / (bar_hit.height() * 0.45)).clamp(-1.0, 1.0);
                    let next = (64.0 + frac * 6.0).round() as u8;
                    self.set_geq(b, next);
                }
            } else if resp.hovered() || lbl_resp.hovered() {
                let sc = cx.ui.input(|i| i.raw_scroll_delta.y);
                if sc.abs() > 0.5 {
                    let next = (raw + if sc > 0.0 { 1 } else { -1 }).clamp(58, 70) as u8;
                    self.set_geq(b, next);
                }
            }

            let open_raw = before.or_else(|| lbl_resp.double_clicked().then_some(raw));
            let open = open_raw.map(|v| format!("{:+}dB", 2 * (v - 64)));
            if let Some(next_v) = cx.entry(egui::Id::new(("geq-entry", b)), open, lbl_hit, |t| {
                parse_label_range(58, 70, t, |v| format!("{:+}dB", 2 * (v - 64)))
            }) {
                self.set_geq(b, next_v as u8);
            }
        }

        // Right Bottom: Effect Control 1 & 2 (Common bytes 14..19)
        cx.vline(756.0, 566.0, TAB_BAR_Y - 24.0);
        cx.caption(pos2(786.0, 566.0), "REALTIME EFFECT CONTROL 1 & 2", MUTED);
        for c in 0..2 {
            let cy = 636.0 + c as f32 * 114.0;
            let base = 14 + c * 3;
            let s_hi = (ASSIGN_SRC_NAMES.len() - 1) as i32;
            let src_v = (self.patch.common.raw[base] as i32).min(s_hi);
            let t_hi = (FX_CTRL_DEST_NAMES.len() - 1) as i32;
            let dst_v = (self.patch.common.raw[base + 1] as i32).min(t_hi);
            let dep_v = self.patch.common.raw[base + 2] as i32;
            let ref_src = (self.reference.common.raw[base] as i32).min(s_hi);
            let ref_dst = (self.reference.common.raw[base + 1] as i32).min(t_hi);
            let ref_dep = (self.reference.common.raw[base + 2] as i32).clamp(1, 127);

            cx.text(
                pos2(786.0, cy - 30.0),
                Align2::LEFT_CENTER,
                &format!("EFFECT CTRL {}", c + 1),
                11.5,
                ACCENT,
                true,
                1.8,
            );
            if let Some(v) = cx.stepper(
                pos2(786.0, cy),
                156.0,
                "SOURCE",
                src_v,
                0,
                s_hi,
                ref_src,
                |v| ASSIGN_SRC_NAMES[v as usize].to_string(),
                &format!("ec-s-{c}"),
            ) {
                self.set_common(base, v as u8);
            }
            if let Some(v) = cx.stepper(
                pos2(954.0, cy),
                132.0,
                "TARGET",
                dst_v,
                0,
                t_hi,
                ref_dst,
                |v| FX_CTRL_DEST_NAMES[v as usize].to_string(),
                &format!("ec-t-{c}"),
            ) {
                self.set_common(base + 1, v as u8);
            }
            if let Some(v) = cx.stepper(
                pos2(1098.0, cy),
                134.0,
                "DEPTH",
                dep_v,
                1,
                127,
                ref_dep,
                |v| format!("{:+}", v - 64),
                &format!("ec-d-{c}"),
            ) {
                self.set_common(base + 2, v as u8);
            }
        }
    }
}

fn draw_dcf_response_curve(cx: &Cx, rect: Rect, highpass: bool, cutoff: u8, reso: u8) {
    // 20 Hz .. 20 kHz, logarithmic
    let cut_norm = ((dcf_panel_cutoff_hz(cutoff).max(20.0) / 20.0).log10() / 3.0).min(1.0);

    let n = 220usize;
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let frac = i as f32 / (n - 1) as f32;
        let f = 20.0 * (1000.0_f32).powf(frac);
        let mag = dcf_panel_magnitude(highpass, cutoff, reso, f);
        let db = 20.0 * mag.max(1e-4).log10();
        let y_norm = ((db + 48.0) / 90.0).clamp(0.0, 1.0);
        let x = rect.min.x + frac * rect.width();
        let y = rect.max.y - y_norm * rect.height();
        pts.push(pos2(x, y));
    }
    let cut_x = rect.min.x + cut_norm * rect.width();
    cx.painter().line_segment(
        [pos2(cut_x, rect.min.y), pos2(cut_x, rect.max.y)],
        st(1.2, ACCENT),
    );
    cx.painter().add(Shape::line(pts, st(2.2, INK)));
}

fn draw_k5k_6stage_env(cx: &Cx, rect: Rect, a: u8, d1: u8, l1: u8, d2: u8, l2: u8, rel: u8) {
    let t_a = 0.08 + (a as f32 / 127.0) * 0.92;
    let t_d1 = 0.08 + (d1 as f32 / 127.0) * 0.92;
    let t_d2 = 0.08 + (d2 as f32 / 127.0) * 0.92;
    let t_r = 0.10 + (rel as f32 / 127.0) * 0.90;
    let tot = t_a + t_d1 + t_d2 + t_r;
    let y_of = |lvl: u8| rect.max.y - (lvl as f32 / 127.0) * rect.height();

    let x0 = rect.min.x;
    let x1 = x0 + (t_a / tot) * rect.width();
    let x2 = x1 + (t_d1 / tot) * rect.width();
    let x3 = x2 + (t_d2 / tot) * rect.width();
    let x4 = rect.max.x;

    let pts = vec![
        pos2(x0, rect.max.y),
        pos2(x1, rect.min.y),
        pos2(x2, y_of(l1)),
        pos2(x3, y_of(l2)),
        pos2(x4, rect.max.y),
    ];
    cx.painter().add(Shape::line(pts.clone(), st(2.0, INK)));
    for &p in &pts[1..4] {
        cx.painter().circle_filled(p, 4.0, ACCENT);
    }
}
