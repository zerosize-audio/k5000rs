//! `HOME`, `PROGRAMS`, and `SOURCE` pages for `k5000rs`.

use std::sync::atomic::Ordering;

use nih_plug_egui::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, StrokeKind};

use super::{
    black_alpha, line_ink, open_dialog, st, Cx, Gui, Page, PickKind, Rng, ACCENT, BG, BG_PANEL,
    BUTTON_H, HEADER, INK, INK2, MUTED, SCOPES, TAB_BAR_Y, W,
};
use crate::engine::Control;
use crate::patch::{
    add_idx, src_idx, SinglePatch, AM_NAMES, EFFECT_PATH_NAMES, PAN_TYPE_NAMES, POLY_MODE_NAMES,
    VELO_SW_NAMES,
};
use crate::wave_names::{wave_group_name, wave_name, WAVE_NAMES};

impl Gui {
    // ========================================================================= HOME

    pub(crate) fn page_home(&mut self, cx: &mut Cx) {
        // Hero patch title & bank selector (supports both Factory Bank A and loaded .KAA user bank)
        let using_imported = self.showing_imported_bank
            && self
                .imported_bank
                .as_ref()
                .is_some_and(|b| !b.patches.is_empty());
        let (bank_caption, prog_idx, bank_len, prog_code) = if using_imported {
            let bank = self.imported_bank.as_ref().unwrap();
            let idx = self
                .imported_loaded_idx
                .unwrap_or(0)
                .min(bank.patches.len() - 1);
            (
                format!("{} · USER BANK", bank.title),
                idx,
                bank.patches.len(),
                format!("U{:02}", idx + 1),
            )
        } else {
            let idx = self.shared.current_bank_a_idx.load(Ordering::Relaxed) as usize;
            let len = self.shared.bank_a.read().map(|b| b.len()).unwrap_or(64);
            (
                "BANK A · SINGLE PATCH".to_string(),
                idx,
                len,
                format!("A{:02}", idx + 1),
            )
        };
        cx.caption(pos2(146.0, 92.0), &bank_caption, MUTED);

        // Prev / Program Number / Next
        let prev_r = cx.text(
            pos2(68.0, 154.0),
            Align2::CENTER_CENTER,
            "‹",
            32.0,
            INK2,
            false,
            0.0,
        );
        let next_r = cx.text(
            pos2(368.0, 154.0),
            Align2::CENTER_CENTER,
            "›",
            32.0,
            INK2,
            false,
            0.0,
        );
        if cx
            .ui
            .interact(
                prev_r.expand(12.0),
                egui::Id::new("home-prev"),
                Sense::click(),
            )
            .clicked()
            && bank_len > 0
        {
            let nxt = (prog_idx + bank_len - 1) % bank_len;
            if using_imported {
                if let Some(p) = self
                    .imported_bank
                    .as_ref()
                    .and_then(|b| b.patches.get(nxt))
                    .cloned()
                {
                    self.imported_loaded_idx = Some(nxt);
                    self.params.saved_project.write_imported_idx(Some(nxt));
                    self.prog_sel = nxt;
                    self.prog_page = nxt / 28;
                    self.apply_full_patch(p, true);
                }
            } else {
                self.release_audition();
                self.imported_loaded_idx = None;
                self.params.saved_project.write_imported_idx(None);
                self.shared.push_control(Control::LoadBankAPatch(nxt as u8));
            }
        }
        if cx
            .ui
            .interact(
                next_r.expand(12.0),
                egui::Id::new("home-next"),
                Sense::click(),
            )
            .clicked()
            && bank_len > 0
        {
            let nxt = (prog_idx + 1) % bank_len;
            if using_imported {
                if let Some(p) = self
                    .imported_bank
                    .as_ref()
                    .and_then(|b| b.patches.get(nxt))
                    .cloned()
                {
                    self.imported_loaded_idx = Some(nxt);
                    self.params.saved_project.write_imported_idx(Some(nxt));
                    self.prog_sel = nxt;
                    self.prog_page = nxt / 28;
                    self.apply_full_patch(p, true);
                }
            } else {
                self.release_audition();
                self.imported_loaded_idx = None;
                self.params.saved_project.write_imported_idx(None);
                self.shared.push_control(Control::LoadBankAPatch(nxt as u8));
            }
        }
        cx.text(
            pos2(218.0, 154.0),
            Align2::CENTER_CENTER,
            &prog_code,
            56.0,
            INK,
            true,
            4.0,
        );

        // Right side hero: Patch Name + Source Summary + Randomizer with Scope + Undo
        let pname = self.patch.name();
        cx.text(
            pos2(490.0, 108.0),
            Align2::LEFT_TOP,
            &pname.to_uppercase(),
            42.0,
            INK,
            false,
            1.5,
        );
        let modified = if self.patch == self.reference {
            "UNCHANGED"
        } else {
            "MODIFIED"
        };
        let summary = format!("{}  ·  {}", self.patch.source_summary(), modified);
        cx.text(
            pos2(492.0, 162.0),
            Align2::LEFT_TOP,
            &summary,
            12.0,
            if self.patch == self.reference {
                MUTED
            } else {
                ACCENT
            },
            true,
            2.2,
        );

        // Randomizer row
        cx.text(
            pos2(492.0, 206.0),
            Align2::LEFT_CENTER,
            "AMOUNT",
            11.5,
            MUTED,
            true,
            2.0,
        );
        if let Some(a) = cx.slider_h_pct(
            pos2(572.0, 206.0),
            140.0,
            self.rand_amt,
            0.25,
            726.0,
            "home-rand-amt",
        ) {
            self.rand_amt = a;
        }
        if cx.button(
            Rect::from_min_size(pos2(796.0, 189.0), vec2(150.0, BUTTON_H)),
            "RANDOMIZE",
            true,
            "home-rand-btn",
        ) {
            self.randomize_patch();
        }
        if cx.button(
            Rect::from_min_size(pos2(958.0, 189.0), vec2(96.0, BUTTON_H)),
            "UNDO",
            !self.undo_stack.is_empty(),
            "home-undo",
        ) {
            if let Some(prev) = self.undo_stack.pop() {
                self.apply_full_patch(prev, false);
            }
        }

        // Scope selector
        cx.text(
            pos2(492.0, 248.0),
            Align2::LEFT_CENTER,
            "SCOPE",
            11.5,
            MUTED,
            true,
            2.0,
        );
        if let Some(sc) = cx.selector(
            pos2(572.0, 248.0),
            &SCOPES,
            self.rand_scope,
            11.5,
            "home-scope",
        ) {
            self.rand_scope = sc;
        }

        // Signal Flow Diagram (matching Bluebox's iconic connected circles!)
        let flow_y_top = 342.0;
        let flow_y_bot = 434.0;
        let flow_y_mid = (flow_y_top + flow_y_bot) * 0.5;
        let n_src = self.patch.common.num_sources() as usize;

        // Horizontal bus line across sources -> FF -> DCF -> DCA -> FX -> OUT
        cx.painter().line_segment(
            [pos2(96.0, flow_y_mid), pos2(1182.0, flow_y_mid)],
            st(1.0, line_ink(0.36)),
        );

        // Up to 6 sources arranged in 2 rows of 3 on the left (x = 84, 256, 428)
        for s in 0..6 {
            let col = s % 3;
            let row = s / 3;
            let x = 84.0 + (col as f32) * 172.0;
            let y = if row == 0 { flow_y_top } else { flow_y_bot };
            let exists = s < n_src;
            let enabled = exists && self.patch.common.is_src_enabled(s);
            let sub = if !exists {
                "OFF".to_string()
            } else if self.patch.sources[s].is_additive() {
                format!("ADD · {}", self.patch.sources[s].get(src_idx::VOLUME))
            } else {
                let w = self.patch.sources[s].wave_id() as usize;
                let wn = wave_name(w);
                let short: String = wn
                    .chars()
                    .take(6)
                    .collect::<String>()
                    .trim_end()
                    .to_string();
                format!("{short} · {}", self.patch.sources[s].get(src_idx::VOLUME))
            };
            if cx.flow_node(
                pos2(x, y),
                22.0,
                enabled,
                &format!("SRC {}", s + 1),
                &sub.to_uppercase(),
                false,
                &format!("flow-src-{s}"),
            ) {
                self.src = s.min(n_src.saturating_sub(1));
                self.page = if self.patch.sources[self.src].is_additive() {
                    Page::Harmonics
                } else {
                    Page::Source
                };
            }
        }

        // Right-side processing chain: FORMANT -> DCF -> DCA -> EFX/REV -> OUT
        let s = self.src.min(5);
        let first_add = (0..n_src)
            .find(|&i| self.patch.sources[i].is_additive())
            .unwrap_or(s);
        let avg_u8 = |idx: usize| -> u8 {
            let sum: u32 = (0..n_src)
                .map(|i| self.patch.sources[i].get(idx) as u32)
                .sum();
            (sum / (n_src.max(1) as u32)) as u8
        };
        let ff_bias = self.patch.add_kits[first_add].params[add_idx::FF_BIAS];
        let cut = avg_u8(src_idx::DCF_CUTOFF);
        let reso = avg_u8(src_idx::DCF_RESONANCE);
        let cur_atk = avg_u8(src_idx::DCA_ATK_TIME) as i32;
        let cur_dec = avg_u8(src_idx::DCA_D1_TIME) as i32;
        let dca_rel = avg_u8(src_idx::DCA_REL_TIME);
        let rev_wet = self.patch.fx.reverb_wet;
        let fx_en = self.params.fx_enable.value();
        let has_add = (0..n_src).any(|i| self.patch.sources[i].is_additive());
        let any_dcf_on = (0..n_src).any(|i| self.patch.sources[i].get(src_idx::DCF_ENABLE) == 0);

        if cx.flow_node(
            pos2(664.0, flow_y_mid),
            26.0,
            has_add,
            "FORMANT",
            &format!("128-BAND · B{ff_bias}"),
            true,
            "flow-ff",
        ) {
            self.src = first_add;
            self.page = Page::Formant;
        }
        if cx.flow_node(
            pos2(796.0, flow_y_mid),
            26.0,
            any_dcf_on,
            "DCF",
            &format!("CUT {cut} · Q {reso}"),
            true,
            "flow-dcf",
        ) {
            self.page = Page::Filter;
        }
        if cx.flow_node(
            pos2(928.0, flow_y_mid),
            26.0,
            true,
            "DCA",
            &format!("REL {dca_rel}"),
            true,
            "flow-dca",
        ) {
            self.page = Page::Amp;
        }
        if cx.flow_node(
            pos2(1056.0, flow_y_mid),
            26.0,
            fx_en,
            "FX + EQ",
            &format!("ALG {} · REV {rev_wet}", self.patch.fx.algorithm + 1),
            true,
            "flow-fx",
        ) {
            self.page = Page::Fx;
        }
        if cx.flow_node(
            pos2(1182.0, flow_y_mid),
            26.0,
            true,
            "OUT",
            &format!("VOL {}", self.patch.common.volume()),
            true,
            "flow-out",
        ) {
            self.page = Page::Setup;
        }

        cx.hline(536.0);

        // Bottom row: 8 large Master Performance Encoders (E1..E6 drive ALL active sources + live MIDI CCs; E7=Reverb; E8=Master Vol)
        let ref_n_src = (self.reference.common.num_sources() as usize).clamp(1, 6);
        let ref_avg = |idx: usize| -> i32 {
            let sum: u32 = (0..ref_n_src)
                .map(|i| self.reference.sources[i].get(idx) as u32)
                .sum();
            (sum / (ref_n_src.max(1) as u32)) as i32
        };
        let ref_cut = ref_avg(src_idx::DCF_CUTOFF);
        let ref_reso = ref_avg(src_idx::DCF_RESONANCE);
        let ref_atk = ref_avg(src_idx::DCA_ATK_TIME);
        let ref_dec = ref_avg(src_idx::DCA_D1_TIME);
        let ref_rel = ref_avg(src_idx::DCA_REL_TIME);
        let ref_ff_bias = self.reference.add_kits[first_add].params[add_idx::FF_BIAS] as i32;
        let ref_rev = self.reference.fx.reverb_wet as i32;
        let ref_vol = self.reference.common.volume() as i32;

        let dial_y = 694.0;
        let dial_r = 52.0;
        let xs = [110.0, 261.0, 412.0, 563.0, 714.0, 865.0, 1016.0, 1167.0];

        if let Some(v) = cx.dial(
            pos2(xs[0], dial_y),
            dial_r,
            "CUTOFF",
            Some("E1"),
            cut as i32,
            0,
            127,
            ref_cut,
            false,
            None,
            "home-e1",
        ) {
            self.set_source_param_all(src_idx::DCF_CUTOFF, v as u8);
            cx.sync_int_param(&self.params.macro_cutoff, v);
        }
        if let Some(v) = cx.dial(
            pos2(xs[1], dial_y),
            dial_r,
            "RESONANCE",
            Some("E2"),
            reso as i32,
            0,
            7,
            ref_reso,
            false,
            None,
            "home-e2",
        ) {
            self.set_source_param_all(src_idx::DCF_RESONANCE, v as u8);
            cx.sync_int_param(&self.params.macro_reso, v);
        }
        if let Some(v) = cx.dial(
            pos2(xs[2], dial_y),
            dial_r,
            "FF BIAS",
            Some("E3"),
            ff_bias as i32,
            0,
            127,
            ref_ff_bias,
            true,
            None,
            "home-e3",
        ) {
            self.set_add_common_all(add_idx::FF_BIAS, v as u8);
            cx.sync_int_param(&self.params.macro_ff_bias, v);
        }
        if let Some(v) = cx.dial(
            pos2(xs[3], dial_y),
            dial_r,
            "ATTACK",
            Some("E4"),
            cur_atk,
            0,
            127,
            ref_atk,
            false,
            None,
            "home-e4",
        ) {
            self.set_source_param_all(src_idx::DCA_ATK_TIME, v as u8);
            cx.sync_int_param(&self.params.macro_attack, v);
        }
        if let Some(v) = cx.dial(
            pos2(xs[4], dial_y),
            dial_r,
            "DECAY",
            Some("E5"),
            cur_dec,
            0,
            127,
            ref_dec,
            false,
            None,
            "home-e5",
        ) {
            self.set_source_param_all(src_idx::DCA_D1_TIME, v as u8);
            cx.sync_int_param(&self.params.macro_decay, v);
        }
        if let Some(v) = cx.dial(
            pos2(xs[5], dial_y),
            dial_r,
            "RELEASE",
            Some("E6"),
            dca_rel as i32,
            0,
            127,
            ref_rel,
            false,
            None,
            "home-e6",
        ) {
            self.set_source_param_all(src_idx::DCA_REL_TIME, v as u8);
            cx.sync_int_param(&self.params.macro_release, v);
        }
        let cur_rev = self.patch.fx.reverb_wet as i32;
        if let Some(v) = cx.dial(
            pos2(xs[6], dial_y),
            dial_r,
            "REVERB",
            Some("E7"),
            cur_rev,
            0,
            100,
            ref_rev,
            false,
            None,
            "home-e7",
        ) {
            self.set_reverb(1, v as u8);
            cx.sync_int_param(&self.params.macro_reverb, v);
        }
        let cur_vol = self.patch.common.volume() as i32;
        if let Some(v) = cx.dial(
            pos2(xs[7], dial_y),
            dial_r,
            "VOLUME",
            Some("E8"),
            cur_vol,
            0,
            127,
            ref_vol,
            false,
            None,
            "home-e8",
        ) {
            self.set_common(8, v as u8);
        }

        // Active ROM badge subtly displayed above tab bar
        let rom_lbl = self
            .shared
            .rom_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        cx.text(
            pos2(48.0, TAB_BAR_Y - 26.0),
            Align2::LEFT_CENTER,
            &format!("PCM ROM  ·  {rom_lbl}"),
            11.0,
            MUTED,
            true,
            1.8,
        );
        let active_src_lbl = format!("ENCODERS E1–E6  ·  ALL {n_src} SOURCES");
        cx.text(
            pos2(W - 48.0, TAB_BAR_Y - 26.0),
            Align2::RIGHT_CENTER,
            &active_src_lbl,
            11.0,
            MUTED,
            true,
            1.8,
        );
    }

    fn randomize_patch(&mut self) {
        self.undo_stack.push(self.patch.clone());
        if self.undo_stack.len() > 24 {
            self.undo_stack.remove(0);
        }
        let amt = self.rand_amt.max(0.05);
        let sc = self.rand_scope;
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        let mut next = self.patch.clone();
        let nudge = |rng: &mut Rng, cur: u8, lo: i32, hi: i32| -> u8 {
            let span = (((hi - lo) as f32 * amt).round() as i32).max(1);
            let d = rng.range(-span, span);
            (cur as i32 + d).clamp(lo, hi) as u8
        };

        // Randomize across ALL active sources so multi-source patches (like PowerK5K's 3 ADD + 2 PCM)
        // transform musically across both Additive and PCM voices!
        for s in 0..n_src {
            let is_add = next.sources[s].is_additive();

            if sc == 0 || sc == 1 {
                // Source pitch, wave, level & pan
                if !is_add {
                    // Pick a musical wave from the 123 K5000 S/R/W Single PCM waves (341..=463)
                    let w = if amt > 0.55 {
                        self.rng.range(341, 463) as u16
                    } else {
                        self.rng.range(391, 423) as u16
                    };
                    next.sources[s].set_wave_id(w);
                }
                next.sources[s].raw[src_idx::DCO_FINE] = nudge(
                    &mut self.rng,
                    next.sources[s].raw[src_idx::DCO_FINE],
                    44,
                    84,
                );
                next.sources[s].raw[src_idx::VOLUME] =
                    nudge(&mut self.rng, next.sources[s].raw[src_idx::VOLUME], 60, 127);
                next.sources[s].raw[src_idx::PAN_VALUE] = nudge(
                    &mut self.rng,
                    next.sources[s].raw[src_idx::PAN_VALUE],
                    16,
                    112,
                );
            }

            if (sc == 0 || sc == 2) && is_add {
                // Smooth spectral tilt + per-harmonic motion so K018 Additive voices sound musical
                let tilt = self.rng.range(-40, 40) as f32 * amt;
                let odd_boost = self.rng.range(-30, 30) as f32 * amt;
                for h in 0..64 {
                    let frac = h as f32 / 63.0;
                    let bias = (tilt * frac
                        + if h % 2 == 0 {
                            odd_boost
                        } else {
                            -odd_boost * 0.5
                        })
                    .round() as i32;
                    let s_cur = (next.add_kits[s].soft_harm[h] as i32 + bias).clamp(0, 127) as u8;
                    let l_cur = (next.add_kits[s].loud_harm[h] as i32 + bias).clamp(0, 127) as u8;
                    next.add_kits[s].soft_harm[h] = nudge(&mut self.rng, s_cur, 0, 127);
                    next.add_kits[s].loud_harm[h] = nudge(&mut self.rng, l_cur, 0, 127);
                }
                next.add_kits[s].params[add_idx::HARM_TOTAL_GAIN] = nudge(
                    &mut self.rng,
                    next.add_kits[s].params[add_idx::HARM_TOTAL_GAIN],
                    48,
                    127,
                );
            }

            if (sc == 0 || sc == 3) && is_add {
                // Smooth resonant Formant Filter curve + bias
                let mut prev = next.add_kits[s].formant[0] as i32;
                for b in 0..128 {
                    let tgt = nudge(&mut self.rng, next.add_kits[s].formant[b], 8, 127) as i32;
                    prev = (prev * 3 + tgt) / 4;
                    next.add_kits[s].formant[b] = prev.clamp(0, 127) as u8;
                }
                next.add_kits[s].params[add_idx::FF_BIAS] = nudge(
                    &mut self.rng,
                    next.add_kits[s].params[add_idx::FF_BIAS],
                    20,
                    108,
                );
                next.add_kits[s].params[add_idx::FF_ENV_DEPTH] = nudge(
                    &mut self.rng,
                    next.add_kits[s].params[add_idx::FF_ENV_DEPTH],
                    20,
                    108,
                );
            }

            if sc == 0 || sc == 4 {
                for &idx in &[
                    src_idx::DCF_CUTOFF,
                    src_idx::DCF_ENV_DEPTH,
                    src_idx::DCF_ATK_TIME,
                    src_idx::DCF_D1_TIME,
                    src_idx::DCF_D1_LVL,
                ] {
                    next.sources[s].raw[idx] =
                        nudge(&mut self.rng, next.sources[s].raw[idx], 16, 127);
                }
                next.sources[s].raw[src_idx::DCF_RESONANCE] = nudge(
                    &mut self.rng,
                    next.sources[s].raw[src_idx::DCF_RESONANCE],
                    0,
                    7,
                );
            }

            if sc == 0 || sc == 5 {
                for &idx in &[
                    src_idx::DCA_ATK_TIME,
                    src_idx::DCA_D1_TIME,
                    src_idx::DCA_D1_LVL,
                    src_idx::DCA_REL_TIME,
                ] {
                    next.sources[s].raw[idx] =
                        nudge(&mut self.rng, next.sources[s].raw[idx], 0, 120);
                }
            }

            if sc == 0 || sc == 6 {
                for &idx in &[
                    src_idx::LFO_SPEED,
                    src_idx::LFO_PITCH_DEP,
                    src_idx::LFO_DCF_DEP,
                    src_idx::LFO_DCA_DEP,
                ] {
                    next.sources[s].raw[idx] =
                        nudge(&mut self.rng, next.sources[s].raw[idx], 0, 96);
                }
            }
        }

        if sc == 0 || sc == 7 {
            next.fx.reverb_type = nudge(&mut self.rng, next.fx.reverb_type, 0, 10);
            next.fx.reverb_wet = nudge(&mut self.rng, next.fx.reverb_wet, 10, 85);
            next.fx.efx[0].depth = nudge(&mut self.rng, next.fx.efx[0].depth, 0, 90);
            next.fx.efx[1].depth = nudge(&mut self.rng, next.fx.efx[1].depth, 0, 90);
            for b in 0..7 {
                next.fx.geq[b] = nudge(&mut self.rng, next.fx.geq[b], 59, 69);
            }
        }

        self.apply_full_patch(next, false);
    }

    // ========================================================================= PROGRAMS

    pub(crate) fn page_programs(&mut self, cx: &mut Cx) {
        let bank_a: Vec<(String, String)> = self
            .shared
            .bank_a
            .read()
            .map(|b| {
                b.iter()
                    .map(|e| (e.name.clone(), e.summary.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let has_imported = self
            .imported_bank
            .as_ref()
            .is_some_and(|b| !b.patches.is_empty());
        if !has_imported {
            self.showing_imported_bank = false;
        }

        if let Some(ref bank) = self.imported_bank {
            let user_lbl = format!("{} ({})", bank.title, bank.patches.len());
            let opts = ["FACTORY BANK A (64)", user_lbl.as_str()];
            if let Some(pick) = cx.selector(
                pos2(48.0, 96.0),
                &opts,
                if self.showing_imported_bank { 1 } else { 0 },
                11.5,
                "prog-bank-sel",
            ) {
                self.showing_imported_bank = pick == 1;
                self.prog_page = 0;
                self.prog_sel = 0;
            }
        } else {
            cx.caption(
                pos2(48.0, 88.0),
                "FACTORY BANK A  ·  64 SINGLE PATCHES",
                INK,
            );
        }

        let entries: Vec<(String, String)> = if self.showing_imported_bank {
            self.imported_bank
                .as_ref()
                .map(|b| {
                    b.patches
                        .iter()
                        .map(|p| (p.name(), p.source_summary()))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            bank_a
        };

        let per_col = 14usize;
        let per_page = per_col * 2;
        let total_pages = entries.len().div_ceil(per_page).max(1);
        self.prog_page = self.prog_page.min(total_pages - 1);
        if !entries.is_empty() {
            self.prog_sel = self.prog_sel.min(entries.len() - 1);
        } else {
            self.prog_sel = 0;
        }

        let pg_str = format!("‹  PAGE {} OF {}  ›", self.prog_page + 1, total_pages);
        let p_rect = cx.text(
            pos2(800.0, 96.0),
            Align2::RIGHT_CENTER,
            &pg_str,
            12.0,
            INK2,
            true,
            1.8,
        );
        let l_hit = Rect::from_min_size(
            pos2(p_rect.min.x - 10.0, p_rect.min.y - 8.0),
            vec2(44.0, 32.0),
        );
        let r_hit = Rect::from_min_size(
            pos2(p_rect.max.x - 34.0, p_rect.min.y - 8.0),
            vec2(44.0, 32.0),
        );
        if cx
            .ui
            .interact(l_hit, egui::Id::new("prog-pg-l"), Sense::click())
            .clicked()
        {
            self.prog_page = (self.prog_page + total_pages - 1) % total_pages;
        }
        if cx
            .ui
            .interact(r_hit, egui::Id::new("prog-pg-r"), Sense::click())
            .clicked()
        {
            self.prog_page = (self.prog_page + 1) % total_pages;
        }

        // Two-column 28-item list
        let start = self.prog_page * per_page;
        let loaded_idx = if self.showing_imported_bank {
            self.imported_loaded_idx
        } else if self.imported_loaded_idx.is_none() {
            Some(self.shared.current_bank_a_idx.load(Ordering::Relaxed) as usize)
        } else {
            None
        };

        let mut click_load: Option<usize> = None;
        for row_i in 0..per_page {
            let idx = start + row_i;
            if idx >= entries.len() {
                break;
            }
            let (ref name, ref summary) = entries[idx];
            let col = row_i / per_col;
            let row = row_i % per_col;
            let x0 = 48.0 + col as f32 * 384.0;
            let y0 = 136.0 + row as f32 * 51.0;
            let cell = Rect::from_min_size(pos2(x0, y0), vec2(360.0, 44.0));
            let resp = cx.ui.interact(
                cell,
                egui::Id::new(("prog-row", self.showing_imported_bank, idx)),
                Sense::click(),
            );
            let is_sel = self.prog_sel == idx;
            let is_loaded = loaded_idx == Some(idx);

            if is_sel {
                cx.painter()
                    .rect_filled(cell, CornerRadius::same(2), black_alpha(0.08));
                cx.painter().rect_stroke(
                    cell,
                    CornerRadius::same(2),
                    st(1.0, INK),
                    StrokeKind::Inside,
                );
            } else if resp.hovered() {
                cx.painter()
                    .rect_filled(cell, CornerRadius::same(2), black_alpha(0.04));
            }
            cx.painter().line_segment(
                [pos2(cell.min.x, cell.max.y), pos2(cell.max.x, cell.max.y)],
                st(1.0, line_ink(0.20)),
            );

            cx.text(
                pos2(x0 + 10.0, cell.center().y),
                Align2::LEFT_CENTER,
                &format!("{:02}", idx + 1),
                13.0,
                if is_loaded || is_sel { ACCENT } else { MUTED },
                true,
                1.0,
            );
            cx.text(
                pos2(x0 + 48.0, cell.center().y),
                Align2::LEFT_CENTER,
                &name.to_uppercase(),
                13.5,
                INK,
                true,
                1.4,
            );
            cx.text(
                pos2(cell.max.x - 10.0, cell.center().y),
                Align2::RIGHT_CENTER,
                summary,
                10.5,
                MUTED,
                true,
                0.8,
            );

            if resp.clicked() {
                click_load = Some(idx);
            }
        }

        if let Some(idx) = click_load {
            self.prog_sel = idx;
            if self.showing_imported_bank {
                if let Some(p) = self
                    .imported_bank
                    .as_ref()
                    .and_then(|b| b.patches.get(idx))
                    .cloned()
                {
                    self.imported_loaded_idx = Some(idx);
                    self.params.saved_project.write_imported_idx(Some(idx));
                    self.apply_full_patch(p, true);
                }
            } else {
                self.release_audition();
                self.imported_loaded_idx = None;
                self.params.saved_project.write_imported_idx(None);
                self.shared.push_control(Control::LoadBankAPatch(idx as u8));
            }
        }

        // Right-hand inspector column
        cx.vline(842.0, 88.0, TAB_BAR_Y - 24.0);
        let rx = 876.0;
        let (bank_hdr, code_prefix) = if self.showing_imported_bank {
            (
                format!(
                    "{}  ·  PROGRAM",
                    self.imported_bank
                        .as_ref()
                        .map(|b| b.title.as_str())
                        .unwrap_or("USER BANK")
                ),
                "U",
            )
        } else {
            ("BANK A  ·  PROGRAM".to_string(), "A")
        };
        cx.caption(pos2(rx, 92.0), &bank_hdr, MUTED);
        cx.text(
            pos2(rx, 132.0),
            Align2::LEFT_TOP,
            &format!("{code_prefix}{:02}", self.prog_sel + 1),
            84.0,
            INK,
            true,
            2.0,
        );
        let sel_name = entries
            .get(self.prog_sel)
            .map(|e| e.0.clone())
            .unwrap_or_else(|| self.patch.name());
        let sel_sum = entries
            .get(self.prog_sel)
            .map(|e| e.1.clone())
            .unwrap_or_else(|| self.patch.source_summary());
        cx.text(
            pos2(rx, 240.0),
            Align2::LEFT_TOP,
            &sel_name.to_uppercase(),
            24.0,
            INK,
            false,
            1.0,
        );
        cx.text(
            pos2(rx, 274.0),
            Align2::LEFT_TOP,
            &sel_sum,
            12.5,
            MUTED,
            true,
            1.8,
        );

        if cx.button(
            Rect::from_min_size(pos2(rx, 326.0), vec2(170.0, BUTTON_H)),
            "LOAD",
            true,
            "prog-load",
        ) {
            if self.showing_imported_bank {
                if let Some(p) = self
                    .imported_bank
                    .as_ref()
                    .and_then(|b| b.patches.get(self.prog_sel))
                    .cloned()
                {
                    self.imported_loaded_idx = Some(self.prog_sel);
                    self.params
                        .saved_project
                        .write_imported_idx(Some(self.prog_sel));
                    self.apply_full_patch(p, true);
                }
            } else {
                self.release_audition();
                self.imported_loaded_idx = None;
                self.params.saved_project.write_imported_idx(None);
                self.shared
                    .push_control(Control::LoadBankAPatch(self.prog_sel as u8));
            }
        }
        if cx.button(
            Rect::from_min_size(pos2(rx + 184.0, 326.0), vec2(170.0, BUTTON_H)),
            "INIT",
            false,
            "prog-init",
        ) {
            self.undo_stack.push(self.patch.clone());
            self.apply_full_patch(SinglePatch::init_patch(), false);
        }
        if cx.button(
            Rect::from_min_size(pos2(rx, 376.0), vec2(170.0, BUTTON_H)),
            "REVERT",
            false,
            "prog-revert",
        ) {
            let r = self.reference.clone();
            self.apply_full_patch(r, true);
        }
        if cx.button(
            Rect::from_min_size(pos2(rx + 184.0, 376.0), vec2(170.0, BUTTON_H)),
            "IMPORT BANK",
            false,
            "prog-imp-syx",
        ) {
            open_dialog(&self.pick, PickKind::ImportSysex, || {
                Box::pin(
                    rfd::AsyncFileDialog::new()
                        .set_title("Import K5000 Bank or Patch (.kaa, .ka1, .syx, .zip)")
                        .add_filter(
                            "K5000 Banks & Patches",
                            &["kaa", "KAA", "ka1", "KA1", "syx", "SYX", "zip", "ZIP"],
                        )
                        .pick_file(),
                )
            });
        }
        if cx.button(
            Rect::from_min_size(pos2(rx, 426.0), vec2(170.0, BUTTON_H)),
            "EXPORT .SYX",
            false,
            "prog-exp-syx",
        ) {
            let def_name = format!(
                "{}.syx",
                crate::patch::sanitize_filename(&self.patch.name())
            );
            open_dialog(&self.pick, PickKind::ExportSysex, move || {
                Box::pin(
                    rfd::AsyncFileDialog::new()
                        .set_title("Export Kawai K5000 Single Patch (.syx)")
                        .set_file_name(&def_name)
                        .add_filter("K5000 SysEx", &["syx"])
                        .save_file(),
                )
            });
        }

        // Inline Patch Rename (focus once on open, Escape or click-away cancels, batched 8-byte SysEx)
        if let Some(ref mut editing) = self.renaming {
            let edit_r = Rect::from_min_size(pos2(rx, 480.0), vec2(230.0, 32.0));
            let resp = cx.ui.put(
                edit_r,
                egui::TextEdit::singleline(editing)
                    .id(egui::Id::new("prog-ren-input"))
                    .char_limit(8)
                    .font(egui::FontId::monospace(15.0))
                    .vertical_align(egui::Align::Center)
                    .min_size(edit_r.size())
                    .margin(egui::Margin::symmetric(8, 0)),
            );
            let just_opened = self.rename_just_opened;
            if just_opened {
                resp.request_focus();
                self.rename_just_opened = false;
            }
            let done_click = cx.button(
                Rect::from_min_size(pos2(rx + 242.0, 480.0), vec2(112.0, BUTTON_H)),
                "APPLY",
                true,
                "prog-ren-ok",
            );
            let (enter, esc) = cx.ui.input(|i| {
                (
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if done_click || enter {
                let new_name = editing.clone();
                self.renaming = None;
                self.patch.set_name(&new_name);
                let mut syx = Vec::with_capacity(8 * 14);
                for i in 0..8 {
                    let b = self.patch.common.raw[i];
                    syx.extend_from_slice(&crate::patch::sysex_common(i as u8, b));
                }
                self.shared.push_control(Control::SendSysex(syx));
                if let Some(imp_i) = self.imported_loaded_idx {
                    if let Some(ref mut bank) = self.imported_bank {
                        if let Some(slot) = bank.patches.get_mut(imp_i) {
                            *slot = self.patch.clone();
                        }
                    }
                    self.params
                        .saved_project
                        .update_imported_patch(imp_i, self.patch.clone());
                }
                self.persist_patch();
            } else if esc || (!just_opened && resp.lost_focus()) {
                self.renaming = None;
            }
        } else if cx.button(
            Rect::from_min_size(pos2(rx + 184.0, 426.0), vec2(170.0, BUTTON_H)),
            "RENAME",
            false,
            "prog-ren",
        ) {
            self.renaming = Some(self.patch.name());
            self.rename_just_opened = true;
        }

        // Info note
        cx.text(
            pos2(rx, 540.0),
            Align2::LEFT_TOP,
            "Factory Bank A patches are read live from\nyour STMATE.SYS OS image. Import native\n.KAA banks, .KA1 singles, .SYX dumps, or\n.ZIP archives to browse & play directly.\n\nEvery edit is sent as genuine K5000 SysEx\ninto the running FR30 & K018/K015 silicon.",
            12.5,
            INK2,
            false,
            0.3,
        );
        if let Some(ref msg) = self.fw_msg {
            cx.text(
                pos2(rx, 710.0),
                Align2::LEFT_TOP,
                msg,
                11.5,
                ACCENT,
                true,
                1.4,
            );
        }
    }

    // ========================================================================= SOURCE (DCO + Pitch Env + Zones + Common)

    pub(crate) fn page_source(&mut self, cx: &mut Cx) {
        let n_src = self.patch.common.num_sources() as usize;
        if self.src >= n_src {
            self.src = 0;
        }
        let s = self.src;

        // Top source bar: SOURCE 1 2 3 4 5 6 | ADD / PCM | ENABLED capsule | NUM SOURCES stepper
        cx.text(
            pos2(48.0, 96.0),
            Align2::LEFT_CENTER,
            "SOURCE",
            12.0,
            MUTED,
            true,
            2.2,
        );
        let src_labels: Vec<&str> = ["1", "2", "3", "4", "5", "6"][..n_src].to_vec();
        if let Some(picked) = cx.selector(pos2(142.0, 96.0), &src_labels, s, 13.0, "src-sel") {
            self.src = picked;
        }

        let is_add = self.patch.sources[s].is_additive();
        if let Some(mode) = cx.selector(
            pos2(360.0, 96.0),
            &["ADDITIVE (K018)", "PCM ROM (K015)"],
            if is_add { 0 } else { 1 },
            12.0,
            "src-mode",
        ) {
            if mode == 0 && !is_add {
                self.set_source_wave(s, 512);
            } else if mode == 1 && is_add {
                self.set_source_wave(s, 396); // Texture Loop
            }
        }

        let enabled = self.patch.common.is_src_enabled(s);
        if cx.capsule(
            Rect::from_min_size(pos2(836.0, 79.0), vec2(128.0, BUTTON_H)),
            if enabled { "SRC ACTIVE" } else { "SRC MUTED" },
            enabled,
            "src-mute",
        ) {
            let mask = self.patch.common.src_enable_mask() ^ (1 << s);
            self.set_common(12, mask);
        }
        let ref_n_src = self.reference.common.num_sources() as i32;
        if let Some(ns) = cx.stepper(
            pos2(984.0, 96.0),
            118.0,
            "COUNT",
            n_src as i32,
            1,
            6,
            ref_n_src,
            |v| format!("{v} SRC"),
            "src-count",
        ) {
            let mut next = self.patch.clone();
            next.common.raw[11] = ns as u8;
            next.common.raw[12] = next.common.src_enable_mask() | ((1u8 << ns) - 1);
            self.apply_full_patch(next, false);
        }
        let am = self.patch.common.am() as i32;
        let ref_am = self.reference.common.am() as i32;
        if let Some(v) = cx.stepper(
            pos2(1118.0, 96.0),
            114.0,
            "AM RING",
            am,
            0,
            5,
            ref_am,
            |v| AM_NAMES[v as usize].to_string(),
            "src-am",
        ) {
            self.set_common(13, v as u8);
        }

        // Hero Waveform Title + Interactive Wave Picker Trigger
        let wid = self.patch.sources[s].wave_id();
        let hero_title = if is_add {
            "K018 ADDITIVE".to_string()
        } else {
            format!(
                "#{:03}  {}",
                wid + 1,
                wave_name(wid as usize).to_uppercase()
            )
        };
        cx.text(
            pos2(48.0, 144.0),
            Align2::LEFT_TOP,
            &hero_title,
            34.0,
            INK,
            false,
            1.0,
        );
        let sub = if is_add {
            format!("SOURCE {}  ·  64 HARMONICS + 128-BAND FORMANT FILTER  ·  EDIT IN HARMONICS / FORMANT TABS", s + 1)
        } else {
            format!(
                "SOURCE {}  ·  {}  ·  K015-FP HARDWARE PCM ROM",
                s + 1,
                wave_group_name(wid as usize)
            )
        };
        cx.text(
            pos2(50.0, 190.0),
            Align2::LEFT_TOP,
            &sub,
            11.5,
            MUTED,
            true,
            1.8,
        );

        if !is_add {
            if cx.button(
                Rect::from_min_size(pos2(948.0, 148.0), vec2(284.0, BUTTON_H)),
                if self.wave_picker_open {
                    "CLOSE WAVE CATALOG"
                } else {
                    "BROWSE 123 PCM WAVES..."
                },
                true,
                "src-wave-pick",
            ) {
                self.wave_picker_open = !self.wave_picker_open;
            }
        } else if cx.button(
            Rect::from_min_size(pos2(948.0, 148.0), vec2(284.0, BUTTON_H)),
            "OPEN 64-HARMONIC EDITOR →",
            true,
            "src-go-harm",
        ) {
            self.page = Page::Harmonics;
        }

        // Row 1: DCO Pitch & Level Dials
        let r1_y = 312.0;
        let dr = 44.0;
        let dco_xs = [118.0, 268.0, 418.0, 568.0, 718.0, 868.0, 1018.0, 1168.0];
        let rsrc = self.reference.sources[s].clone();

        let coarse = self.patch.sources[s].get(src_idx::DCO_COARSE) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[0], r1_y),
            dr,
            "COARSE",
            None,
            coarse,
            40,
            88,
            rsrc.get(src_idx::DCO_COARSE) as i32,
            true,
            None,
            "src-coarse",
        ) {
            self.set_source_param(s, src_idx::DCO_COARSE, v as u8);
        }
        let fine = self.patch.sources[s].get(src_idx::DCO_FINE) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[1], r1_y),
            dr,
            "FINE",
            None,
            fine,
            1,
            127,
            rsrc.get(src_idx::DCO_FINE) as i32,
            true,
            None,
            "src-fine",
        ) {
            self.set_source_param(s, src_idx::DCO_FINE, v as u8);
        }
        let fk = self.patch.sources[s].get(src_idx::DCO_FIXED_KEY) as i32;
        if let Some(v) = cx.dial_midi(
            pos2(dco_xs[2], r1_y),
            dr,
            "FIXED KEY",
            None,
            fk,
            0,
            108,
            rsrc.get(src_idx::DCO_FIXED_KEY) as i32,
            true,
            "src-fixed",
        ) {
            self.set_source_param(s, src_idx::DCO_FIXED_KEY, v as u8);
        }
        let ks_p = self.patch.sources[s].get(src_idx::DCO_KS_PITCH) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[3], r1_y),
            dr,
            "KS PITCH",
            None,
            ks_p,
            1,
            127,
            rsrc.get(src_idx::DCO_KS_PITCH) as i32,
            true,
            None,
            "src-kspitch",
        ) {
            self.set_source_param(s, src_idx::DCO_KS_PITCH, v as u8);
        }
        let vol = self.patch.sources[s].get(src_idx::VOLUME) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[4], r1_y),
            dr,
            "SRC LEVEL",
            None,
            vol,
            0,
            127,
            rsrc.get(src_idx::VOLUME) as i32,
            false,
            None,
            "src-vol",
        ) {
            self.set_source_param(s, src_idx::VOLUME, v as u8);
        }
        let pan = self.patch.sources[s].get(src_idx::PAN_VALUE) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[5], r1_y),
            dr,
            "PAN",
            None,
            pan,
            1,
            127,
            rsrc.get(src_idx::PAN_VALUE) as i32,
            true,
            None,
            "src-pan",
        ) {
            self.set_source_param(s, src_idx::PAN_VALUE, v as u8);
        }
        let dly = self.patch.sources[s].get(src_idx::KEY_ON_DELAY) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[6], r1_y),
            dr,
            "KEY DELAY",
            None,
            dly,
            0,
            127,
            rsrc.get(src_idx::KEY_ON_DELAY) as i32,
            false,
            None,
            "src-delay",
        ) {
            self.set_source_param(s, src_idx::KEY_ON_DELAY, v as u8);
        }
        let bend_p = self.patch.sources[s].get(src_idx::BENDER_PITCH) as i32;
        if let Some(v) = cx.dial(
            pos2(dco_xs[7], r1_y),
            dr,
            "BEND SEMI",
            None,
            bend_p,
            0,
            12,
            rsrc.get(src_idx::BENDER_PITCH) as i32,
            false,
            None,
            "src-bendp",
        ) {
            self.set_source_param(s, src_idx::BENDER_PITCH, v as u8);
        }

        cx.hline(412.0);

        // Row 2: Pitch Envelope (left) + Zones & Common Poly/Portamento (right)
        cx.caption(pos2(48.0, 434.0), "PITCH ENVELOPE", MUTED);
        let r2_y = 534.0;
        let sr = 38.0;
        let p_xs = [108.0, 224.0, 340.0, 456.0, 572.0, 688.0];
        let p_start = self.patch.sources[s].get(src_idx::PITCH_START) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[0], r2_y),
            sr,
            "START",
            None,
            p_start,
            1,
            127,
            rsrc.get(src_idx::PITCH_START) as i32,
            true,
            None,
            "pe-start",
        ) {
            self.set_source_param(s, src_idx::PITCH_START, v as u8);
        }
        let p_at = self.patch.sources[s].get(src_idx::PITCH_ATK_TIME) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[1], r2_y),
            sr,
            "ATK TIME",
            None,
            p_at,
            0,
            127,
            rsrc.get(src_idx::PITCH_ATK_TIME) as i32,
            false,
            None,
            "pe-at",
        ) {
            self.set_source_param(s, src_idx::PITCH_ATK_TIME, v as u8);
        }
        let p_al = self.patch.sources[s].get(src_idx::PITCH_ATK_LVL) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[2], r2_y),
            sr,
            "ATK LVL",
            None,
            p_al,
            1,
            127,
            rsrc.get(src_idx::PITCH_ATK_LVL) as i32,
            true,
            None,
            "pe-al",
        ) {
            self.set_source_param(s, src_idx::PITCH_ATK_LVL, v as u8);
        }
        let p_dt = self.patch.sources[s].get(src_idx::PITCH_DEC_TIME) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[3], r2_y),
            sr,
            "DEC TIME",
            None,
            p_dt,
            0,
            127,
            rsrc.get(src_idx::PITCH_DEC_TIME) as i32,
            false,
            None,
            "pe-dt",
        ) {
            self.set_source_param(s, src_idx::PITCH_DEC_TIME, v as u8);
        }
        let p_vt = self.patch.sources[s].get(src_idx::PITCH_VELO_TIME) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[4], r2_y),
            sr,
            "VEL TIME",
            None,
            p_vt,
            1,
            127,
            rsrc.get(src_idx::PITCH_VELO_TIME) as i32,
            true,
            None,
            "pe-vt",
        ) {
            self.set_source_param(s, src_idx::PITCH_VELO_TIME, v as u8);
        }
        let p_vl = self.patch.sources[s].get(src_idx::PITCH_VELO_LVL) as i32;
        if let Some(v) = cx.dial(
            pos2(p_xs[5], r2_y),
            sr,
            "VEL LVL",
            None,
            p_vl,
            1,
            127,
            rsrc.get(src_idx::PITCH_VELO_LVL) as i32,
            true,
            None,
            "pe-vl",
        ) {
            self.set_source_param(s, src_idx::PITCH_VELO_LVL, v as u8);
        }

        cx.vline(766.0, 434.0, 626.0);
        cx.caption(pos2(796.0, 434.0), "KEY ZONE & VOICE COMMON", MUTED);

        let zlo = self.patch.sources[s].get(src_idx::ZONE_LO);
        let zhi = self.patch.sources[s].get(src_idx::ZONE_HI);
        if let Some(v) = cx.stepper_midi(
            pos2(796.0, 484.0),
            130.0,
            "ZONE LOW",
            zlo as i32,
            0,
            127,
            rsrc.get(src_idx::ZONE_LO) as i32,
            "src-zlo",
        ) {
            self.set_source_param(s, src_idx::ZONE_LO, v as u8);
        }
        if let Some(v) = cx.stepper_midi(
            pos2(944.0, 484.0),
            130.0,
            "ZONE HIGH",
            zhi as i32,
            0,
            127,
            rsrc.get(src_idx::ZONE_HI) as i32,
            "src-zhi",
        ) {
            self.set_source_param(s, src_idx::ZONE_HI, v as u8);
        }
        let ptype = self.patch.sources[s].get(src_idx::PAN_TYPE).min(3) as i32;
        let ref_ptype = rsrc.get(src_idx::PAN_TYPE).min(3) as i32;
        if let Some(v) = cx.stepper(
            pos2(1092.0, 484.0),
            140.0,
            "PAN TYPE",
            ptype,
            0,
            3,
            ref_ptype,
            |v| PAN_TYPE_NAMES[v as usize].to_string(),
            "src-ptype",
        ) {
            self.set_source_param(s, src_idx::PAN_TYPE, v as u8);
        }

        // Velocity Switch (bits 5..6) + Velocity Curve (bits 0..4) in `VELO_SW_CURVE` & FX Routing Path (`ZONE_PATH`)
        let vsc = self.patch.sources[s].get(src_idx::VELO_SW_CURVE);
        let vsw = ((vsc >> 5) & 0x03).min(2) as i32;
        let vcrv = (vsc & 0x1F).min(11) as i32;
        let rvsc = rsrc.get(src_idx::VELO_SW_CURVE);
        let ref_vsw = ((rvsc >> 5) & 0x03).min(2) as i32;
        let ref_vcrv = (rvsc & 0x1F).min(11) as i32;
        if let Some(v) = cx.stepper(
            pos2(796.0, 544.0),
            130.0,
            "VELO SW",
            vsw,
            0,
            2,
            ref_vsw,
            |v| VELO_SW_NAMES[v as usize].to_string(),
            "src-vsw",
        ) {
            let next_byte = ((v as u8) << 5) | ((vcrv as u8) & 0x1F);
            self.set_source_param(s, src_idx::VELO_SW_CURVE, next_byte);
        }
        if let Some(v) = cx.stepper(
            pos2(944.0, 544.0),
            130.0,
            "VEL CURVE",
            vcrv,
            0,
            11,
            ref_vcrv,
            |v| format!("CURVE {}", v + 1),
            "src-vcrv",
        ) {
            let next_byte = ((vsw as u8) << 5) | ((v as u8) & 0x1F);
            self.set_source_param(s, src_idx::VELO_SW_CURVE, next_byte);
        }
        let zpath = self.patch.sources[s].get(src_idx::ZONE_PATH).min(3) as i32;
        let ref_zpath = rsrc.get(src_idx::ZONE_PATH).min(3) as i32;
        if let Some(v) = cx.stepper(
            pos2(1092.0, 544.0),
            140.0,
            "EFX PATH",
            zpath,
            0,
            3,
            ref_zpath,
            |v| EFFECT_PATH_NAMES[v as usize].to_string(),
            "src-epath",
        ) {
            self.set_source_param(s, src_idx::ZONE_PATH, v as u8);
        }

        let poly = self.patch.common.poly_mode() as i32;
        let ref_poly = self.reference.common.poly_mode() as i32;
        if let Some(v) = cx.stepper(
            pos2(796.0, 608.0),
            130.0,
            "POLY MODE",
            poly,
            0,
            2,
            ref_poly,
            |v| POLY_MODE_NAMES[v as usize].to_string(),
            "cmn-poly",
        ) {
            self.set_common(9, v as u8);
        }
        let porta = self.patch.common.portamento() != 0;
        if cx.capsule(
            Rect::from_min_size(pos2(944.0, 592.0), vec2(130.0, BUTTON_H)),
            "PORTAMENTO",
            porta,
            "cmn-porta",
        ) {
            self.set_common(20, if porta { 0 } else { 1 });
        }
        let pspd = self.patch.common.porta_speed() as i32;
        let ref_pspd = self.reference.common.porta_speed() as i32;
        if let Some(v) = cx.stepper(
            pos2(1092.0, 608.0),
            140.0,
            "PORTA SPD",
            pspd,
            0,
            127,
            ref_pspd,
            |v| format!("{v}"),
            "cmn-pspd",
        ) {
            self.set_common(21, v as u8);
        }

        cx.hline(648.0);
        // Bottom summary strip of all 6 sources (click any card to enable/disable!)
        cx.caption(
            pos2(48.0, 672.0),
            "PATCH SOURCE MAP  ·  CLICK CARD TO ENABLE / DISABLE",
            MUTED,
        );
        for i in 0..6 {
            let x = 48.0 + (i as f32) * 198.0;
            let rect = Rect::from_min_size(pos2(x, 706.0), vec2(184.0, 124.0));
            let exists = i < n_src;
            let enabled = exists && self.patch.common.is_src_enabled(i);
            let active_s = i == s;
            let r = cx
                .ui
                .interact(rect, egui::Id::new(("src-card", i)), Sense::click());
            if active_s {
                cx.painter()
                    .rect_filled(rect, CornerRadius::same(4), black_alpha(0.06));
            } else if r.hovered() {
                cx.painter()
                    .rect_filled(rect, CornerRadius::same(4), black_alpha(0.03));
            }
            cx.painter().rect_stroke(
                rect,
                CornerRadius::same(4),
                st(
                    if active_s { 1.6 } else { 1.0 },
                    if active_s {
                        INK
                    } else if enabled {
                        line_ink(0.45)
                    } else {
                        line_ink(0.24)
                    },
                ),
                StrokeKind::Inside,
            );
            // Status dot in top-right corner of card
            let dot_c = pos2(rect.max.x - 16.0, rect.min.y + 18.0);
            if enabled {
                cx.painter().circle_filled(dot_c, 4.0, ACCENT);
            } else {
                cx.painter().circle_stroke(dot_c, 4.0, st(1.0, MUTED));
            }

            cx.text(
                pos2(x + 12.0, rect.min.y + 18.0),
                Align2::LEFT_CENTER,
                &format!("SOURCE {}", i + 1),
                11.5,
                if active_s {
                    ACCENT
                } else if enabled {
                    INK
                } else {
                    MUTED
                },
                true,
                1.8,
            );

            if exists {
                let w = self.patch.sources[i].wave_id();
                let wn = if w == 512 {
                    "ADDITIVE K018"
                } else {
                    wave_name(w as usize)
                };
                cx.text(
                    pos2(x + 12.0, rect.min.y + 46.0),
                    Align2::LEFT_CENTER,
                    &wn.chars().take(15).collect::<String>().to_uppercase(),
                    12.5,
                    if enabled { INK } else { MUTED },
                    true,
                    0.8,
                );
                let c_st = self.patch.sources[i].get(src_idx::DCO_COARSE) as i32 - 64;
                cx.text(
                    pos2(x + 12.0, rect.min.y + 72.0),
                    Align2::LEFT_CENTER,
                    &format!(
                        "LVL {} · {:+} ST",
                        self.patch.sources[i].get(src_idx::VOLUME),
                        c_st
                    ),
                    11.0,
                    if enabled { INK2 } else { MUTED },
                    true,
                    0.8,
                );
                let footer = if enabled {
                    if r.hovered() {
                        "CLICK TO DISABLE"
                    } else {
                        "ACTIVE"
                    }
                } else if r.hovered() {
                    "+ CLICK TO ENABLE"
                } else {
                    "INACTIVE"
                };
                let footer_col = if r.hovered() {
                    ACCENT
                } else if enabled {
                    INK
                } else {
                    MUTED
                };
                cx.text(
                    pos2(x + 12.0, rect.min.y + 98.0),
                    Align2::LEFT_CENTER,
                    footer,
                    10.5,
                    footer_col,
                    true,
                    1.4,
                );
            } else {
                cx.text(
                    pos2(x + 12.0, rect.min.y + 52.0),
                    Align2::LEFT_CENTER,
                    "INACTIVE",
                    11.5,
                    MUTED,
                    true,
                    1.5,
                );
                cx.text(
                    pos2(x + 12.0, rect.min.y + 82.0),
                    Align2::LEFT_CENTER,
                    if r.hovered() {
                        "+ CLICK TO ENABLE"
                    } else {
                        "CLICK TO ENABLE"
                    },
                    10.5,
                    if r.hovered() { ACCENT } else { MUTED },
                    true,
                    1.2,
                );
            }

            if r.clicked() {
                if enabled {
                    // Disable this source via common[12] enable bitmask (preserves its settings!)
                    let mask = self.patch.common.src_enable_mask() & !(1u8 << i);
                    self.set_common(12, mask);
                } else if !exists {
                    // Expanding source count: route through apply_full_patch so newly allocated
                    // sources & additive kits sync cleanly with STMATE.SYS.
                    let mut next = self.patch.clone();
                    next.common.raw[11] = (i + 1).clamp(1, 6) as u8;
                    next.common.raw[12] = next.common.src_enable_mask() | (1u8 << i);
                    self.apply_full_patch(next, false);
                    self.src = i;
                } else {
                    let mask = self.patch.common.src_enable_mask() | (1u8 << i);
                    self.set_common(12, mask);
                    self.src = i;
                }
            }
        }

        // Floating searchable 464-wave PCM catalog overlay when open
        if self.wave_picker_open && !is_add {
            self.draw_wave_picker_overlay(cx, s);
        }
    }

    fn draw_wave_picker_overlay(&mut self, cx: &mut Cx, s: usize) {
        if cx.ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.wave_picker_open = false;
            return;
        }
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(W, super::H));
        let panel = Rect::from_min_max(
            pos2(120.0, HEADER + 60.0),
            pos2(W - 120.0, TAB_BAR_Y - 24.0),
        );
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("wave-picker-fg"));
        let mut ui = cx
            .ui
            .new_child(egui::UiBuilder::new().layer_id(layer).max_rect(full));
        let backdrop = ui.interact(full, egui::Id::new("wave-picker-backdrop"), Sense::click());
        ui.painter().rect_filled(full, 0.0, black_alpha(0.22));
        if backdrop.clicked() {
            if let Some(p) = backdrop.interact_pointer_pos() {
                if !panel.contains(p) {
                    self.wave_picker_open = false;
                    return;
                }
            }
        }
        let _ = ui.interact(panel, egui::Id::new("wave-picker-bg"), Sense::click());
        ui.painter().rect(
            panel,
            CornerRadius::same(6),
            BG,
            st(1.5, INK),
            StrokeKind::Inside,
        );

        let mut fg = Cx {
            ui: &mut ui,
            setter: None,
        };
        fg.caption(
            pos2(panel.min.x + 24.0, panel.min.y + 20.0),
            "KAWAI K5000W SINGLE SYNTH PCM CATALOG  (123 S/R/W WAVES · #342–#464)",
            INK,
        );
        if fg.button(
            Rect::from_min_size(
                pos2(panel.max.x - 108.0, panel.min.y + 12.0),
                vec2(88.0, BUTTON_H),
            ),
            "CLOSE",
            false,
            "wp-close",
        ) {
            self.wave_picker_open = false;
        }

        let search_r = Rect::from_min_size(
            pos2(panel.min.x + 24.0, panel.min.y + 52.0),
            vec2(320.0, 28.0),
        );
        fg.ui.put(
            search_r,
            egui::TextEdit::singleline(&mut self.wave_search)
                .hint_text("Filter wave name (e.g. Saw, Texture, PWM, Bass)...")
                .font(egui::FontId::monospace(13.0))
                .vertical_align(egui::Align::Center)
                .min_size(search_r.size())
                .margin(egui::Margin::symmetric(8, 0)),
        );

        let q = self.wave_search.to_ascii_lowercase();
        let cur_w = self.patch.sources[s].wave_id() as usize;
        // STMATE.SYS Single patches accept only the 123 S/R/W synth waves (indices 341..464, Kawai #342..#464).
        let matches: Vec<usize> = (341..WAVE_NAMES.len())
            .filter(|&i| {
                q.is_empty()
                    || WAVE_NAMES[i].to_ascii_lowercase().contains(&q)
                    || format!("{}", i + 1).contains(&q)
            })
            .collect();

        let scroll_r = Rect::from_min_max(
            pos2(panel.min.x + 20.0, panel.min.y + 92.0),
            pos2(panel.max.x - 20.0, panel.max.y - 16.0),
        );
        let mut picked_wave = None;
        fg.ui
            .allocate_new_ui(egui::UiBuilder::new().max_rect(scroll_r), |sui| {
                egui::ScrollArea::vertical().show(sui, |sui| {
                    let cols = 4usize;
                    let col_w = (scroll_r.width() - 24.0) / cols as f32;
                    let rows = matches.len().div_ceil(cols);
                    for row in 0..rows {
                        sui.horizontal(|sui| {
                            for col in 0..cols {
                                let idx = row * cols + col;
                                if idx >= matches.len() {
                                    break;
                                }
                                let w = matches[idx];
                                let selected = w == cur_w;
                                let lbl = format!("{:03} {}", w + 1, WAVE_NAMES[w]);
                                let resp = sui.add_sized(
                                    vec2(col_w - 6.0, 26.0),
                                    egui::Button::new(
                                        egui::RichText::new(lbl)
                                            .monospace()
                                            .size(11.5)
                                            .color(if selected { BG } else { INK }),
                                    )
                                    .fill(if selected { INK } else { BG_PANEL })
                                    .stroke(st(1.0, line_ink(0.30))),
                                );
                                if resp.clicked() {
                                    picked_wave = Some(w as u16);
                                }
                            }
                        });
                    }
                });
            });

        if let Some(w) = picked_wave {
            self.set_source_wave(s, w);
            self.wave_picker_open = false;
        }
    }
}
