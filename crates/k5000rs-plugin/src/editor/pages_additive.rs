//! `HARMONICS` (64-Harmonic Drawpad + 64×4-Stage Envelopes + Morph) and
//! `FORMANT` (128-Band Formant Filter Drawpad + FF Env + FF LFO) pages for `k5000rs`.

use nih_plug_egui::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, Shape, StrokeKind};

use super::{
    black_alpha, line_ink, st, Cx, Gui, Page, ACCENT, BUTTON_H, INK, INK2, MUTED, TAB_BAR_Y, W,
};
use crate::patch::{add_idx, src_idx, FF_LFO_SHAPE_NAMES, FF_SEL_NAMES, HARM_LOOP_NAMES};

impl Gui {
    // ========================================================================= HARMONICS

    pub(crate) fn page_harmonics(&mut self, cx: &mut Cx) {
        let n_src = self.patch.common.num_sources() as usize;
        if self.src >= n_src {
            self.src = 0;
        }
        let s = self.src;

        // Top source selector & Soft/Loud toggle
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
        if let Some(p) = cx.selector(pos2(142.0, 94.0), &src_labels, s, 13.0, "harm-src-sel") {
            self.src = p;
        }

        if let Some(m) = cx.selector(
            pos2(350.0, 94.0),
            &["SOFT HARMONICS", "LOUD HARMONICS"],
            if self.harm_loud { 1 } else { 0 },
            12.0,
            "harm-sl",
        ) {
            self.harm_loud = m == 1;
        }

        let is_add = self.patch.sources[s].is_additive();
        if !is_add {
            cx.text(
                pos2(710.0, 94.0),
                Align2::LEFT_CENTER,
                "PCM SOURCE SELECTED",
                11.5,
                ACCENT,
                true,
                1.8,
            );
            if cx.button(
                Rect::from_min_size(pos2(948.0, 77.0), vec2(284.0, BUTTON_H)),
                "SWITCH SOURCE TO K018 ADDITIVE",
                true,
                "harm-to-add",
            ) {
                self.set_source_wave(s, 512);
            }
        } else {
            let morf_on = self.patch.add_kits[s].params[add_idx::MORF_FLAG] != 0;
            if cx.capsule(
                Rect::from_min_size(pos2(742.0, 77.0), vec2(148.0, BUTTON_H)),
                "MORPH MODE",
                morf_on,
                "harm-morf",
            ) {
                self.set_add_common(s, add_idx::MORF_FLAG, if morf_on { 0 } else { 1 });
            }
            if cx.button(
                Rect::from_min_size(pos2(902.0, 77.0), vec2(158.0, BUTTON_H)),
                if self.harm_loud {
                    "COPY → SOFT"
                } else {
                    "COPY → LOUD"
                },
                false,
                "harm-copy-sl",
            ) {
                self.undo_stack.push(self.patch.clone());
                let dst_loud = !self.harm_loud;
                let src_vals = if self.harm_loud {
                    self.patch.add_kits[s].loud_harm.clone()
                } else {
                    self.patch.add_kits[s].soft_harm.clone()
                };
                let mut syx = Vec::with_capacity(64 * 14);
                for (h, &src_v) in src_vals.iter().enumerate() {
                    let v = src_v & 0x7F;
                    let slot = if dst_loud {
                        &mut self.patch.add_kits[s].loud_harm[h]
                    } else {
                        &mut self.patch.add_kits[s].soft_harm[h]
                    };
                    if *slot != v {
                        *slot = v;
                        let msg = if dst_loud {
                            crate::patch::sysex_loud_harm(s as u8, h as u8, v)
                        } else {
                            crate::patch::sysex_soft_harm(s as u8, h as u8, v)
                        };
                        syx.extend_from_slice(&msg);
                    }
                }
                if !syx.is_empty() {
                    self.shared
                        .push_control(crate::engine::Control::SendSysex(syx));
                    self.persist_patch();
                }
            }
            if cx.button(
                Rect::from_min_size(pos2(1072.0, 77.0), vec2(160.0, BUTTON_H)),
                "FORMANT 128 →",
                false,
                "harm-to-ff",
            ) {
                self.page = Page::Formant;
            }
        }

        // Interactive 64-Harmonic Spectrum Drawpad
        cx.caption(
            pos2(48.0, 128.0),
            &format!(
                "64-HARMONIC SPECTRUM  ·  {}  ·  CLICK/DRAG BARS TO DRAW  ·  RIGHT-CLICK BAR TO SELECT ENVELOPE (H{:02})",
                if self.harm_loud { "LOUD" } else { "SOFT" },
                self.sel_harm + 1
            ),
            INK2,
        );

        let plot = Rect::from_min_max(pos2(48.0, 152.0), pos2(W - 48.0, 412.0));
        cx.painter().rect_stroke(
            plot,
            CornerRadius::same(3),
            st(1.0, line_ink(0.35)),
            StrokeKind::Inside,
        );
        cx.plot_grid(plot.shrink(8.0), 17, 5);

        let inner = plot.shrink2(vec2(10.0, 10.0));
        let bar_w = inner.width() / 64.0;
        let resp = cx.ui.interact(
            inner,
            egui::Id::unique("harm-drawpad"),
            Sense::click_and_drag(),
        );

        // Handle drawing (left button drag/click) and selecting harmonic (right click or shift-click)
        if let Some(p) = resp.interact_pointer_pos() {
            let h = (((p.x - inner.min.x) / bar_w).floor() as i32).clamp(0, 63) as usize;
            let shift = cx.ui.input(|i| i.modifiers.shift);
            let secondary = cx
                .ui
                .input(|i| i.pointer.secondary_down() || i.pointer.secondary_clicked());
            if secondary || shift {
                self.sel_harm = h;
            } else if resp.clicked() || resp.dragged() {
                let norm = (1.0 - (p.y - inner.min.y) / inner.height()).clamp(0.0, 1.0);
                let val = (norm * 127.0).round() as u8;
                self.sel_harm = h;
                self.set_harm_level(s, self.harm_loud, h, val);
            }
        }

        // Render ghost curve for the opposite Soft/Loud layer + crisp black bars for the active layer
        let active_hc = if self.harm_loud {
            &self.patch.add_kits[s].loud_harm
        } else {
            &self.patch.add_kits[s].soft_harm
        };
        let ghost_hc = if self.harm_loud {
            &self.patch.add_kits[s].soft_harm
        } else {
            &self.patch.add_kits[s].loud_harm
        };

        for h in 0..64 {
            let x0 = inner.min.x + h as f32 * bar_w + 1.5;
            let x1 = inner.min.x + (h + 1) as f32 * bar_w - 1.5;

            // Ghost outline of opposite layer
            let gv = ghost_hc[h] as f32 / 127.0;
            if gv > 0.01 {
                let gy = inner.max.y - gv * inner.height();
                cx.painter()
                    .line_segment([pos2(x0, gy), pos2(x1, gy)], st(1.0, line_ink(0.32)));
            }

            // Active harmonic bar
            let v = active_hc[h] as f32 / 127.0;
            let top_y = inner.max.y - v * inner.height();
            let bar_r = Rect::from_min_max(pos2(x0, top_y), pos2(x1, inner.max.y));
            let is_sel = h == self.sel_harm;
            if v > 0.005 {
                cx.painter().rect_filled(
                    bar_r,
                    CornerRadius::same(1),
                    if is_sel { ACCENT } else { INK },
                );
            }
            if is_sel {
                // Vertical hairline highlight for selected harmonic envelope
                cx.painter().line_segment(
                    [
                        pos2((x0 + x1) * 0.5, inner.min.y),
                        pos2((x0 + x1) * 0.5, inner.max.y),
                    ],
                    st(1.0, ACCENT),
                );
            }
            if h == 0 || (h + 1) % 8 == 0 {
                cx.text(
                    pos2((x0 + x1) * 0.5, plot.max.y + 11.0),
                    Align2::CENTER_CENTER,
                    &format!("{}", h + 1),
                    10.0,
                    if is_sel { ACCENT } else { MUTED },
                    true,
                    0.5,
                );
            }
        }

        // Instant Harmonic Shape Generators bar
        let shape_y = 434.0;
        let shape_btns = [
            ("SAW", 0),
            ("SQUARE", 1),
            ("ODD", 2),
            ("EVEN", 3),
            ("ORGAN", 4),
            ("BELL", 5),
            ("SMOOTH", 6),
            ("CLEAR", 7),
            ("RAND", 8),
        ];
        for (i, &(lbl, kind)) in shape_btns.iter().enumerate() {
            let bx = 48.0 + i as f32 * 133.0;
            if cx.button(
                Rect::from_min_size(pos2(bx, shape_y), vec2(122.0, BUTTON_H)),
                lbl,
                false,
                &format!("h-shape-{kind}"),
            ) {
                self.apply_harmonic_preset(s, self.harm_loud, kind);
            }
        }

        cx.hline(486.0);

        // Bottom half: Left = Per-Harmonic 4-Stage Envelope Editor (all 64 harmonics!) | Right = Global Harm & Morph params
        let h = self.sel_harm;
        cx.caption(
            pos2(48.0, 504.0),
            &format!("HARM {:02}  ·  4-STAGE ENV", h + 1),
            INK,
        );
        if let Some(nh) = cx.stepper(
            pos2(332.0, 512.0),
            116.0,
            "",
            h as i32,
            0,
            63,
            0,
            |v| format!("HARM {:02}", v + 1),
            "he-sel-h",
        ) {
            self.sel_harm = nh as usize;
        }
        let env = self.patch.add_kits[s].harm_env[self.sel_harm];
        let renv = self.reference.add_kits[s].harm_env[self.sel_harm];
        if let Some(lp) = cx.stepper(
            pos2(462.0, 512.0),
            116.0,
            "",
            env.loop_mode as i32,
            0,
            2,
            renv.loop_mode as i32,
            |v| HARM_LOOP_NAMES[v as usize].to_string(),
            "he-loop",
        ) {
            self.set_harm_env_loop(s, self.sel_harm, lp as u8);
        }
        if cx.button(
            Rect::from_min_size(pos2(592.0, 496.0), vec2(166.0, BUTTON_H)),
            "APPLY TO ALL 64",
            false,
            "he-apply-all",
        ) {
            self.undo_stack.push(self.patch.clone());
            let cur = self.patch.add_kits[s].harm_env[self.sel_harm];
            let mut syx = Vec::with_capacity(64 * 9 * 14);
            for (hi, dst) in self.patch.add_kits[s].harm_env.iter_mut().enumerate() {
                for stg in 0..4 {
                    let r = cur.rate[stg] & 0x7F;
                    if dst.rate[stg] != r {
                        dst.rate[stg] = r;
                        syx.extend_from_slice(&crate::patch::sysex_harm_env(
                            s as u8,
                            hi as u8,
                            (stg * 2) as u8,
                            r,
                        ));
                    }
                    let l = cur.level[stg] & 0x7F;
                    if dst.level[stg] != l {
                        dst.level[stg] = l;
                        syx.extend_from_slice(&crate::patch::sysex_harm_env(
                            s as u8,
                            hi as u8,
                            (stg * 2 + 1) as u8,
                            l,
                        ));
                    }
                }
                let lm = cur.loop_mode.min(2);
                if dst.loop_mode != lm {
                    dst.loop_mode = lm;
                    syx.extend_from_slice(&crate::patch::sysex_harm_env(s as u8, hi as u8, 8, lm));
                }
            }
            if !syx.is_empty() {
                self.shared
                    .push_control(crate::engine::Control::SendSysex(syx));
                self.persist_patch();
            }
        }

        // 4-stage Harmonic Envelope visual curve
        let env_r = Rect::from_min_max(pos2(48.0, 540.0), pos2(758.0, 666.0));
        cx.painter().rect_stroke(
            env_r,
            CornerRadius::same(3),
            st(1.0, line_ink(0.30)),
            StrokeKind::Inside,
        );
        cx.plot_grid(env_r.shrink(8.0), 9, 4);
        draw_4stage_env_curve(cx, env_r.shrink(12.0), env.rate, env.level);

        // 8 dials for R1/L1, R2/L2, R3/L3, R4/L4
        let er_y = 754.0;
        let dr = 34.0;
        let xs = [88.0, 178.0, 268.0, 358.0, 448.0, 538.0, 628.0, 718.0];
        let labels = [
            "R1 ATK", "L1 ATK", "R2 D1", "L2 D1", "R3 D2", "L3 D2", "R4 REL", "L4 REL",
        ];
        for stg in 0..4 {
            let r_val = env.rate[stg] as i32;
            if let Some(v) = cx.dial(
                pos2(xs[stg * 2], er_y),
                dr,
                labels[stg * 2],
                None,
                r_val,
                0,
                127,
                renv.rate[stg] as i32,
                false,
                None,
                &format!("he-r-{stg}"),
            ) {
                self.set_harm_env_rate(s, self.sel_harm, stg, v as u8);
            }
            let l_val = env.level[stg] as i32;
            if let Some(v) = cx.dial(
                pos2(xs[stg * 2 + 1], er_y),
                dr,
                labels[stg * 2 + 1],
                None,
                l_val,
                0,
                63,
                renv.level[stg] as i32,
                false,
                None,
                &format!("he-l-{stg}"),
            ) {
                self.set_harm_env_level(s, self.sel_harm, stg, v as u8);
            }
        }

        // Right column: Global Additive Gain / Velocity / KS / Group / Morph Timing & Loop
        cx.vline(786.0, 502.0, TAB_BAR_Y - 24.0);
        cx.caption(pos2(814.0, 504.0), "ADDITIVE COMMON", MUTED);

        let rp = self.reference.add_kits[s].params.clone();
        let hgrp = self.patch.add_kits[s].params[add_idx::HARM_GROUP].min(1) as i32;
        let ref_hgrp = rp[add_idx::HARM_GROUP].min(1) as i32;
        if let Some(v) = cx.stepper(
            pos2(1018.0, 512.0),
            102.0,
            "",
            hgrp,
            0,
            1,
            ref_hgrp,
            |v| if v == 0 { "GRP LO" } else { "GRP HI" }.to_string(),
            "ac-grp",
        ) {
            self.set_add_common(s, add_idx::HARM_GROUP, v as u8);
        }
        let mlp = self.patch.add_kits[s].params[add_idx::MORF_LOOP].min(2) as i32;
        let ref_mlp = rp[add_idx::MORF_LOOP].min(2) as i32;
        if let Some(v) = cx.stepper(
            pos2(1130.0, 512.0),
            102.0,
            "",
            mlp,
            0,
            2,
            ref_mlp,
            |v| HARM_LOOP_NAMES[v as usize].to_string(),
            "ac-mlp",
        ) {
            self.set_add_common(s, add_idx::MORF_LOOP, v as u8);
        }

        let rx = [864.0, 976.0, 1088.0, 1196.0];
        let gy1 = 594.0;
        let gy2 = 754.0;
        let tot = self.patch.add_kits[s].params[add_idx::HARM_TOTAL_GAIN] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[0], gy1),
            dr,
            "TOTAL GAIN",
            None,
            tot,
            0,
            127,
            rp[add_idx::HARM_TOTAL_GAIN] as i32,
            false,
            None,
            "ac-gain",
        ) {
            self.set_add_common(s, add_idx::HARM_TOTAL_GAIN, v as u8);
        }
        let ks = self.patch.add_kits[s].params[add_idx::HARM_KS_GAIN] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[1], gy1),
            dr,
            "KS GAIN",
            None,
            ks,
            1,
            127,
            rp[add_idx::HARM_KS_GAIN] as i32,
            true,
            None,
            "ac-ks",
        ) {
            self.set_add_common(s, add_idx::HARM_KS_GAIN, v as u8);
        }
        let vc = self.patch.add_kits[s].params[add_idx::HARM_VELO_CURVE] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[2], gy1),
            dr,
            "VEL CURVE",
            None,
            vc,
            0,
            11,
            rp[add_idx::HARM_VELO_CURVE] as i32,
            false,
            None,
            "ac-vc",
        ) {
            self.set_add_common(s, add_idx::HARM_VELO_CURVE, v as u8);
        }
        let vd = self.patch.add_kits[s].params[add_idx::HARM_VELO_DEPTH] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[3], gy1),
            dr,
            "VEL DEPTH",
            None,
            vd,
            1,
            127,
            rp[add_idx::HARM_VELO_DEPTH] as i32,
            true,
            None,
            "ac-vd",
        ) {
            self.set_add_common(s, add_idx::HARM_VELO_DEPTH, v as u8);
        }

        let mt1 = self.patch.add_kits[s].params[add_idx::MORF_TIME1] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[0], gy2),
            dr,
            "MORPH T1",
            None,
            mt1,
            0,
            127,
            rp[add_idx::MORF_TIME1] as i32,
            false,
            None,
            "ac-mt1",
        ) {
            self.set_add_common(s, add_idx::MORF_TIME1, v as u8);
        }
        let mt2 = self.patch.add_kits[s].params[add_idx::MORF_TIME2] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[1], gy2),
            dr,
            "MORPH T2",
            None,
            mt2,
            0,
            127,
            rp[add_idx::MORF_TIME2] as i32,
            false,
            None,
            "ac-mt2",
        ) {
            self.set_add_common(s, add_idx::MORF_TIME2, v as u8);
        }
        let mt3 = self.patch.add_kits[s].params[add_idx::MORF_TIME3] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[2], gy2),
            dr,
            "MORPH T3",
            None,
            mt3,
            0,
            127,
            rp[add_idx::MORF_TIME3] as i32,
            false,
            None,
            "ac-mt3",
        ) {
            self.set_add_common(s, add_idx::MORF_TIME3, v as u8);
        }
        let mt4 = self.patch.add_kits[s].params[add_idx::MORF_TIME4] as i32;
        if let Some(v) = cx.dial(
            pos2(rx[3], gy2),
            dr,
            "MORPH T4",
            None,
            mt4,
            0,
            127,
            rp[add_idx::MORF_TIME4] as i32,
            false,
            None,
            "ac-mt4",
        ) {
            self.set_add_common(s, add_idx::MORF_TIME4, v as u8);
        }
    }

    fn apply_harmonic_preset(&mut self, s: usize, loud: bool, kind: usize) {
        let mut vals = [0u8; 64];
        match kind {
            0 => {
                // Sawtooth
                for (h, slot) in vals.iter_mut().enumerate() {
                    *slot = (124.0 / ((h + 1) as f32).powf(0.58)).round().min(127.0) as u8;
                }
            }
            1 => {
                // Square (odd harmonics)
                for (h, slot) in vals.iter_mut().enumerate() {
                    if h % 2 == 0 {
                        *slot = (124.0 / ((h + 1) as f32).powf(0.55)).round().min(127.0) as u8;
                    }
                }
            }
            2 => {
                // Odd only (keep existing odd, zero even)
                let cur = if loud {
                    &self.patch.add_kits[s].loud_harm
                } else {
                    &self.patch.add_kits[s].soft_harm
                };
                for h in 0..64usize {
                    vals[h] = if h % 2 == 0 { cur[h] } else { 0 };
                }
            }
            3 => {
                // Even only
                let cur = if loud {
                    &self.patch.add_kits[s].loud_harm
                } else {
                    &self.patch.add_kits[s].soft_harm
                };
                for h in 0..64usize {
                    vals[h] = if h % 2 == 1 { cur[h] } else { 0 };
                }
            }
            4 => {
                // Drawbar Organ
                for &(h1, v) in &[
                    (1, 122),
                    (2, 110),
                    (3, 98),
                    (4, 92),
                    (6, 78),
                    (8, 74),
                    (10, 56),
                    (12, 50),
                    (16, 42),
                ] {
                    vals[h1 - 1] = v;
                }
            }
            5 => {
                // Crystalline Bell
                for &(h1, v) in &[
                    (1, 120),
                    (3, 88),
                    (6, 76),
                    (11, 82),
                    (17, 68),
                    (24, 58),
                    (33, 46),
                    (45, 34),
                ] {
                    vals[h1 - 1] = v;
                }
            }
            6 => {
                // Smooth
                let cur = if loud {
                    &self.patch.add_kits[s].loud_harm
                } else {
                    &self.patch.add_kits[s].soft_harm
                };
                for h in 0..64usize {
                    let a = cur[h.saturating_sub(1)] as u16;
                    let b = cur[h] as u16;
                    let c = cur[(h + 1).min(63)] as u16;
                    vals[h] = ((a + b * 2 + c) / 4) as u8;
                }
            }
            7 => {
                // Clear (keep fundamental)
                vals[0] = 110;
            }
            _ => {
                // Musical Randomize
                for (h, slot) in vals.iter_mut().enumerate() {
                    let cap = (127.0 / ((h + 1) as f32).powf(0.35)).round() as i32;
                    *slot = self.rng.range(0, cap.max(10)) as u8;
                }
            }
        }
        self.undo_stack.push(self.patch.clone());
        let mut syx = Vec::with_capacity(64 * 14);
        for (h, &val) in vals.iter().enumerate() {
            let v = val & 0x7F;
            let slot = if loud {
                &mut self.patch.add_kits[s].loud_harm[h]
            } else {
                &mut self.patch.add_kits[s].soft_harm[h]
            };
            if *slot != v {
                *slot = v;
                let msg = if loud {
                    crate::patch::sysex_loud_harm(s as u8, h as u8, v)
                } else {
                    crate::patch::sysex_soft_harm(s as u8, h as u8, v)
                };
                syx.extend_from_slice(&msg);
            }
        }
        if !syx.is_empty() {
            self.shared
                .push_control(crate::engine::Control::SendSysex(syx));
            self.persist_patch();
        }
    }

    // ========================================================================= FORMANT FILTER (128 BANDS)

    pub(crate) fn page_formant(&mut self, cx: &mut Cx) {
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
        if let Some(p) = cx.selector(pos2(142.0, 94.0), &src_labels, s, 13.0, "ff-src-sel") {
            self.src = p;
        }

        let ff_sel = self.patch.add_kits[s].params[add_idx::FF_ENV_LFO_SEL].min(1) as usize;
        let is_add = self.patch.sources[s].is_additive();
        if !is_add {
            cx.text(
                pos2(710.0, 94.0),
                Align2::LEFT_CENTER,
                "PCM SOURCE SELECTED",
                11.5,
                ACCENT,
                true,
                1.8,
            );
            if cx.button(
                Rect::from_min_size(pos2(948.0, 77.0), vec2(284.0, BUTTON_H)),
                "SWITCH SOURCE TO K018 ADDITIVE",
                true,
                "ff-to-add",
            ) {
                self.set_source_wave(s, 512);
            }
        } else {
            cx.text(
                pos2(360.0, 94.0),
                Align2::LEFT_CENTER,
                "MOD MODE",
                11.5,
                MUTED,
                true,
                2.0,
            );
            if let Some(m) = cx.selector(
                pos2(474.0, 94.0),
                &FF_SEL_NAMES,
                ff_sel,
                12.0,
                "ff-mode-sel",
            ) {
                self.set_add_common(s, add_idx::FF_ENV_LFO_SEL, m as u8);
            }

            let ff_bias = self.patch.add_kits[s].params[add_idx::FF_BIAS] as i32;
            cx.text(
                pos2(W - 48.0, 94.0),
                Align2::RIGHT_CENTER,
                &format!("128-BAND FORMANT FILTER  ·  BIAS {:+}", ff_bias - 64),
                12.0,
                INK2,
                true,
                1.8,
            );
        }
        let ff_bias = self.patch.add_kits[s].params[add_idx::FF_BIAS] as i32;

        // 128-Band Interactive Spectral Curve Drawpad
        cx.caption(
            pos2(48.0, 128.0),
            "128-BAND SPECTRAL CURVE (1 BAND / SEMITONE)  ·  MARKER = C4 FUNDAMENTAL  ·  DRAG TO PAINT",
            INK2,
        );
        let plot = Rect::from_min_max(pos2(48.0, 152.0), pos2(W - 48.0, 422.0));
        cx.painter().rect_stroke(
            plot,
            CornerRadius::same(3),
            st(1.0, line_ink(0.35)),
            StrokeKind::Inside,
        );
        cx.plot_grid(plot.shrink(8.0), 17, 5);

        let inner = plot.shrink2(vec2(10.0, 10.0));
        let band_w = inner.width() / 128.0;
        let resp = cx.ui.interact(
            inner,
            egui::Id::unique("ff-drawpad"),
            Sense::click_and_drag(),
        );

        if resp.clicked() || resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let b = (((p.x - inner.min.x) / band_w).floor() as i32).clamp(0, 127) as usize;
                let norm = (1.0 - (p.y - inner.min.y) / inner.height()).clamp(0.0, 1.0);
                let val = (norm * 127.0).round() as u8;
                // Paint with gentle 3-band brush so curves feel silky and responsive
                self.set_formant_band(s, b, val);
                if b > 0 {
                    let prev = self.patch.add_kits[s].formant[b - 1];
                    self.set_formant_band(s, b - 1, ((prev as u16 + val as u16) / 2) as u8);
                }
                if b < 127 {
                    let next = self.patch.add_kits[s].formant[b + 1];
                    self.set_formant_band(s, b + 1, ((next as u16 + val as u16) / 2) as u8);
                }
            }
        }

        // Neutral center line (band = 64)
        let mid_y = inner.center().y;
        cx.painter().line_segment(
            [pos2(inner.min.x, mid_y), pos2(inner.max.x, mid_y)],
            st(1.0, line_ink(0.25)),
        );

        // Draw 128-band filled area + crisp pitch-black polyline
        let mut pts = Vec::with_capacity(128);
        for (b, &band_val) in self.patch.add_kits[s].formant.iter().enumerate() {
            let x = inner.min.x + (b as f32 + 0.5) * band_w;
            let v = band_val as f32 / 127.0;
            let y = inner.max.y - v * inner.height();
            pts.push(pos2(x, y));
            cx.painter().line_segment(
                [pos2(x, inner.max.y), pos2(x, y)],
                st(band_w * 0.65, black_alpha(0.14)),
            );
        }
        cx.painter().add(Shape::line(pts, st(2.0, INK)));

        // Marker where the fundamental of C4 reads the curve: band = note number + bias
        let coarse = self.patch.sources[s].raw[src_idx::DCO_COARSE] as i32 - 64;
        let c4_band = (60 + coarse + ff_bias - 64).clamp(0, 127);
        let bias_x = inner.min.x + (c4_band as f32 + 0.5) * band_w;
        cx.painter().line_segment(
            [pos2(bias_x, inner.min.y), pos2(bias_x, inner.max.y)],
            st(1.4, ACCENT),
        );

        // Curve Presets Strip
        let py = 442.0;
        let presets = [
            ("FLAT", 0),
            ("VOWEL AAH", 1),
            ("VOWEL OOH", 2),
            ("STRINGS", 3),
            ("BRASS", 4),
            ("COMB", 5),
            ("BANDPASS", 6),
            ("TILT HI", 7),
            ("SMOOTH", 8),
        ];
        for (i, &(lbl, kind)) in presets.iter().enumerate() {
            let bx = 48.0 + i as f32 * 133.0;
            if cx.button(
                Rect::from_min_size(pos2(bx, py), vec2(122.0, BUTTON_H)),
                lbl,
                false,
                &format!("ff-pre-{kind}"),
            ) {
                self.apply_formant_preset(s, kind);
            }
        }

        cx.hline(492.0);

        // Bottom Controls: Left = FF Envelope (8 dials + Depth/Vel/KS) | Right = FF Bias + FF LFO
        cx.caption(pos2(48.0, 510.0), "FORMANT ENVELOPE", MUTED);
        let y1 = 602.0;
        let y2 = 758.0;
        let dr = 36.0;
        let exs = [104.0, 214.0, 324.0, 434.0, 544.0, 654.0, 764.0];

        let p = self.patch.add_kits[s].params.clone();
        let rp = self.reference.add_kits[s].params.clone();
        if let Some(v) = cx.dial(
            pos2(exs[0], y1),
            dr,
            "BIAS",
            None,
            p[add_idx::FF_BIAS] as i32,
            0,
            127,
            rp[add_idx::FF_BIAS] as i32,
            true,
            None,
            "ff-bias",
        ) {
            self.set_add_common(s, add_idx::FF_BIAS, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[1], y1),
            dr,
            "ENV DEPTH",
            None,
            p[add_idx::FF_ENV_DEPTH] as i32,
            1,
            127,
            rp[add_idx::FF_ENV_DEPTH] as i32,
            true,
            None,
            "ff-edep",
        ) {
            self.set_add_common(s, add_idx::FF_ENV_DEPTH, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[2], y1),
            dr,
            "VEL DEPTH",
            None,
            p[add_idx::FF_VELO_DEPTH] as i32,
            1,
            127,
            rp[add_idx::FF_VELO_DEPTH] as i32,
            true,
            None,
            "ff-vdep",
        ) {
            self.set_add_common(s, add_idx::FF_VELO_DEPTH, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[3], y1),
            dr,
            "KS DEPTH",
            None,
            p[add_idx::FF_KS_DEPTH] as i32,
            1,
            127,
            rp[add_idx::FF_KS_DEPTH] as i32,
            true,
            None,
            "ff-ksdep",
        ) {
            self.set_add_common(s, add_idx::FF_KS_DEPTH, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[4], y1),
            dr,
            "ATK RATE",
            None,
            p[add_idx::FF_ATK_RATE] as i32,
            0,
            127,
            rp[add_idx::FF_ATK_RATE] as i32,
            false,
            None,
            "ff-ar",
        ) {
            self.set_add_common(s, add_idx::FF_ATK_RATE, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[5], y1),
            dr,
            "ATK LVL",
            None,
            p[add_idx::FF_ATK_LVL] as i32,
            0,
            127,
            rp[add_idx::FF_ATK_LVL] as i32,
            true,
            None,
            "ff-al",
        ) {
            self.set_add_common(s, add_idx::FF_ATK_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[6], y1),
            dr,
            "D1 RATE",
            None,
            p[add_idx::FF_D1_RATE] as i32,
            0,
            127,
            rp[add_idx::FF_D1_RATE] as i32,
            false,
            None,
            "ff-d1r",
        ) {
            self.set_add_common(s, add_idx::FF_D1_RATE, v as u8);
        }

        if let Some(v) = cx.dial(
            pos2(exs[0], y2),
            dr,
            "D1 LVL",
            None,
            p[add_idx::FF_D1_LVL] as i32,
            0,
            127,
            rp[add_idx::FF_D1_LVL] as i32,
            true,
            None,
            "ff-d1l",
        ) {
            self.set_add_common(s, add_idx::FF_D1_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[1], y2),
            dr,
            "D2 RATE",
            None,
            p[add_idx::FF_D2_RATE] as i32,
            0,
            127,
            rp[add_idx::FF_D2_RATE] as i32,
            false,
            None,
            "ff-d2r",
        ) {
            self.set_add_common(s, add_idx::FF_D2_RATE, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[2], y2),
            dr,
            "D2 LVL",
            None,
            p[add_idx::FF_D2_LVL] as i32,
            0,
            127,
            rp[add_idx::FF_D2_LVL] as i32,
            true,
            None,
            "ff-d2l",
        ) {
            self.set_add_common(s, add_idx::FF_D2_LVL, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[3], y2),
            dr,
            "REL RATE",
            None,
            p[add_idx::FF_REL_RATE] as i32,
            0,
            127,
            rp[add_idx::FF_REL_RATE] as i32,
            false,
            None,
            "ff-rr",
        ) {
            self.set_add_common(s, add_idx::FF_REL_RATE, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(exs[4], y2),
            dr,
            "REL LVL",
            None,
            p[add_idx::FF_REL_LVL] as i32,
            0,
            127,
            rp[add_idx::FF_REL_LVL] as i32,
            true,
            None,
            "ff-rl",
        ) {
            self.set_add_common(s, add_idx::FF_REL_LVL, v as u8);
        }
        let ffloop = p[add_idx::FF_LOOP].min(2) as i32;
        let ref_ffloop = rp[add_idx::FF_LOOP].min(2) as i32;
        if let Some(v) = cx.dial_with_labels(
            pos2(exs[5], y2),
            dr,
            "ENV LOOP",
            None,
            ffloop,
            0,
            2,
            ref_ffloop,
            false,
            |v| HARM_LOOP_NAMES[v as usize].to_string(),
            "ff-loop",
        ) {
            self.set_add_common(s, add_idx::FF_LOOP, v as u8);
        }

        // Right column: Formant LFO
        cx.vline(840.0, 508.0, TAB_BAR_Y - 24.0);
        cx.caption(pos2(870.0, 510.0), "FORMANT FILTER LFO", MUTED);

        let lfo_sh = p[add_idx::FF_LFO_SHAPE].min(2) as usize;
        if let Some(v) = cx.selector(
            pos2(870.0, 558.0),
            &FF_LFO_SHAPE_NAMES,
            lfo_sh,
            12.0,
            "ff-lfo-sh",
        ) {
            self.set_add_common(s, add_idx::FF_LFO_SHAPE, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(954.0, 686.0),
            48.0,
            "LFO SPEED",
            None,
            p[add_idx::FF_LFO_SPEED] as i32,
            0,
            127,
            rp[add_idx::FF_LFO_SPEED] as i32,
            false,
            None,
            "ff-lfo-spd",
        ) {
            self.set_add_common(s, add_idx::FF_LFO_SPEED, v as u8);
        }
        if let Some(v) = cx.dial(
            pos2(1134.0, 686.0),
            48.0,
            "LFO DEPTH",
            None,
            p[add_idx::FF_LFO_DEPTH] as i32,
            0,
            127,
            rp[add_idx::FF_LFO_DEPTH] as i32,
            false,
            None,
            "ff-lfo-dep",
        ) {
            self.set_add_common(s, add_idx::FF_LFO_DEPTH, v as u8);
        }
    }

    fn apply_formant_preset(&mut self, s: usize, kind: usize) {
        let mut vals = [64u8; 128];
        for b in 0..128usize {
            let bf = b as f32;
            let v: f32 = match kind {
                0 => 64.0, // Flat
                1 => {
                    // Vowel "Aah" (formant peaks around bands 46, 62, 86)
                    22.0 + 96.0 * (-((bf - 46.0) / 8.0).powi(2)).exp()
                        + 84.0 * (-((bf - 62.0) / 9.0).powi(2)).exp()
                        + 52.0 * (-((bf - 86.0) / 10.0).powi(2)).exp()
                }
                2 => {
                    // Vowel "Ooh" (formant peaks around bands 34, 52, 82)
                    18.0 + 100.0 * (-((bf - 34.0) / 7.5).powi(2)).exp()
                        + 68.0 * (-((bf - 52.0) / 8.0).powi(2)).exp()
                        + 32.0 * (-((bf - 82.0) / 9.0).powi(2)).exp()
                }
                3 => {
                    // Warm Bowed Strings
                    42.0 + 62.0 * (-((bf - 44.0) / 16.0).powi(2)).exp()
                        + 44.0 * (-((bf - 78.0) / 18.0).powi(2)).exp()
                }
                4 => {
                    // Resonant Brass
                    30.0 + 88.0 * (-((bf - 58.0) / 14.0).powi(2)).exp()
                        + 50.0 * (-((bf - 84.0) / 12.0).powi(2)).exp()
                }
                5 => {
                    // Comb Filter
                    64.0 + 52.0 * (bf * 0.45).sin()
                }
                6 => {
                    // Bandpass
                    12.0 + 108.0 * (-((bf - 64.0) / 16.0).powi(2)).exp()
                }
                7 => {
                    // Bright Tilt
                    28.0 + (bf / 127.0) * 86.0
                }
                _ => {
                    // Smooth existing
                    let cur = &self.patch.add_kits[s].formant;
                    let a = cur[b.saturating_sub(1)] as f32;
                    let c = cur[b] as f32;
                    let d = cur[(b + 1).min(127)] as f32;
                    (a + c * 2.0 + d) * 0.25
                }
            };
            vals[b] = v.round().clamp(0.0, 127.0) as u8;
        }
        self.undo_stack.push(self.patch.clone());
        let mut syx = Vec::with_capacity(128 * 14);
        for (b, &val) in vals.iter().enumerate() {
            let v = val & 0x7F;
            if self.patch.add_kits[s].formant[b] != v {
                self.patch.add_kits[s].formant[b] = v;
                syx.extend_from_slice(&crate::patch::sysex_formant(s as u8, b as u8, v));
            }
        }
        if !syx.is_empty() {
            self.shared
                .push_control(crate::engine::Control::SendSysex(syx));
            self.persist_patch();
        }
    }
}

fn draw_4stage_env_curve(cx: &Cx, rect: Rect, rate: [u8; 4], level: [u8; 4]) {
    let dur = |r: u8| 0.15 + ((127 - r) as f32 / 127.0) * 0.85;
    let d = [dur(rate[0]), dur(rate[1]), dur(rate[2]), dur(rate[3])];
    let total = (d[0] + d[1] + d[2] + d[3]).max(0.1);
    let mut x = rect.min.x;
    let y_for = |l: u8| rect.max.y - (l.min(63) as f32 / 63.0) * rect.height();

    let mut pts = Vec::with_capacity(5);
    pts.push(pos2(x, rect.max.y));
    for i in 0..4 {
        x += (d[i] / total) * rect.width();
        pts.push(pos2(x, y_for(level[i])));
    }
    cx.painter().add(Shape::line(pts.clone(), st(2.0, INK)));
    for &pt in &pts[1..] {
        cx.painter().circle_filled(pt, 3.6, ACCENT);
    }
}
