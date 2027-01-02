//! `ROM` (Built-in CC0 / Custom WAV ROM Builder & External ROM Loader),
//! `SETUP` (OS Firmware Loader, Audio/Engine Telemetry), and OS Onboarding Screen for `k5000rs`.

use std::sync::atomic::Ordering;

use nih_plug_egui::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, StrokeKind};

use super::{
    black_alpha, line_ink, open_dialog, shown_path, st, Cx, Gui, Page, PickKind, ACCENT, BG,
    BUTTON_H, INK, INK2, MUTED, TAB_BAR_Y, W,
};
use crate::engine::{Control, EngineStatus};
use crate::os_files::{data_dir, wav_preview_peaks, RomMode};
use crate::wave_names::{wave_group_name, wave_name, WAVE_NAMES};

impl Gui {
    // ========================================================================= OS ONBOARDING PROMPT

    pub(crate) fn page_firmware_prompt(&mut self, cx: &mut Cx) {
        let card = Rect::from_center_size(pos2(W * 0.5, 460.0), vec2(780.0, 420.0));
        cx.painter().rect_filled(card, CornerRadius::same(6), BG);
        cx.painter().rect_stroke(
            card,
            CornerRadius::same(6),
            st(1.5, INK),
            StrokeKind::Inside,
        );

        let x = card.min.x + 44.0;
        cx.caption(
            pos2(x, card.min.y + 36.0),
            "K5000RS  ·  FIRMWARE SETUP REQUIRED",
            ACCENT,
        );
        cx.text(
            pos2(x, card.min.y + 66.0),
            Align2::LEFT_TOP,
            "Load Kawai K5000W OS v4.03",
            32.0,
            INK,
            false,
            0.8,
        );
        cx.text(
            pos2(x, card.min.y + 116.0),
            Align2::LEFT_TOP,
            "k5000rs runs the real unmodified Fujitsu FR30 firmware (STMATE.SYS) on emulated\nK018-FP additive & K015-FP tone-generator silicon. No copyrighted Kawai files are\nbundled with this plugin.\n\nSelect your STMATE.SYS (or k5kw403.zip directly — it is extracted automatically).\nOur open CC0 1.0 Public Domain PCM ROM is built automatically as the default,\nso all 64/64 Bank A patches play immediately.",
            13.5,
            INK2,
            false,
            0.2,
        );

        if cx.button(
            Rect::from_min_size(pos2(x, card.min.y + 278.0), vec2(268.0, BUTTON_H)),
            "CHOOSE OS FILE...",
            true,
            "onboard-pick",
        ) {
            self.trigger_firmware_dialog();
        }
        if cx.button(
            Rect::from_min_size(pos2(x + 284.0, card.min.y + 278.0), vec2(212.0, BUTTON_H)),
            "OPEN ROM BUILDER",
            false,
            "onboard-rom",
        ) {
            self.page = Page::Rom;
        }
        if cx.button(
            Rect::from_min_size(pos2(x + 512.0, card.min.y + 278.0), vec2(180.0, BUTTON_H)),
            "OPEN SETUP",
            false,
            "onboard-setup",
        ) {
            self.page = Page::Setup;
        }

        let dir_str = format!("DATA FOLDER:  {}", shown_path(&data_dir()));
        cx.text(
            pos2(x, card.max.y - 54.0),
            Align2::LEFT_CENTER,
            &dir_str,
            11.5,
            MUTED,
            true,
            1.4,
        );
        if let Some(ref msg) = self.fw_msg {
            cx.text(
                pos2(x, card.max.y - 28.0),
                Align2::LEFT_CENTER,
                msg,
                11.5,
                ACCENT,
                true,
                1.4,
            );
        }
    }

    pub(crate) fn trigger_firmware_dialog(&self) {
        open_dialog(&self.pick, PickKind::Firmware, || {
            Box::pin(
                zerosize_dialog::AsyncFileDialog::new()
                    .set_title("Choose Kawai K5000W OS (STMATE.SYS or k5kw403.zip)")
                    .add_filter("K5000W OS Firmware", &["sys", "SYS", "zip", "ZIP"])
                    .pick_file(),
            )
        });
    }

    // ========================================================================= ROM BUILDER TAB

    pub(crate) fn page_rom(&mut self, cx: &mut Cx) {
        let settings = self.settings_clone();
        let cur_mode = settings.rom_mode;

        // Top mode selector bar
        cx.text(
            pos2(48.0, 94.0),
            Align2::LEFT_CENTER,
            "ROM MODE",
            12.0,
            MUTED,
            true,
            2.2,
        );
        let modes = ["CC0 1.0 DEFAULT", "CUSTOM WAV BUILDER", "EXTERNAL DUMP"];
        let mode_idx = match cur_mode {
            RomMode::Cc0Default => 0,
            RomMode::CustomBuilt => 1,
            RomMode::ExternalDump => 2,
        };
        if let Some(m) = cx.selector(pos2(162.0, 94.0), &modes, mode_idx, 12.5, "rom-mode-sel") {
            let next_mode = match m {
                0 => RomMode::Cc0Default,
                1 => RomMode::CustomBuilt,
                _ => RomMode::ExternalDump,
            };
            let s = self.update_settings(|st| st.rom_mode = next_mode);
            self.rom_msg = Some(format!(
                "SWITCHED TO {} — REBUILDING ROM...",
                next_mode.label()
            ));
            self.shared.push_control(Control::RebuildRom(s));
        }

        let rom_lbl = self
            .shared
            .rom_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        cx.text(
            pos2(W - 48.0, 94.0),
            Align2::RIGHT_CENTER,
            &rom_lbl,
            11.5,
            INK2,
            true,
            1.4,
        );

        cx.hline(124.0);

        // Left Column (x=48..768): 464-Wave Slot Browser & Filter
        cx.caption(pos2(48.0, 142.0), "464 KAWAI K5000W PCM WAVE SLOTS", INK);

        let filters = [
            "ALL (464)",
            "BANK A / S·R·W (342–464)",
            "GM BANK B (1–341)",
            "CUSTOM WAVS",
        ];
        if let Some(f) = cx.selector(
            pos2(48.0, 178.0),
            &filters,
            self.rom_group_filter,
            11.0,
            "rom-filt",
        ) {
            self.rom_group_filter = f;
            self.rom_scroll_page = 0;
        }

        let search_r = Rect::from_min_size(pos2(48.0, 204.0), vec2(340.0, 28.0));
        cx.ui.put(
            search_r,
            egui::TextEdit::singleline(&mut self.rom_search)
                .hint_text("Search wave # or name...")
                .font(egui::FontId::monospace(12.5))
                .align(egui::Align2::LEFT_CENTER)
                .min_size(search_r.size())
                .margin(egui::Margin::symmetric(8, 0)),
        );

        let q = self.rom_search.to_ascii_lowercase();
        let filtered: Vec<usize> = (0..WAVE_NAMES.len())
            .filter(|&w| {
                let grp_ok = match self.rom_group_filter {
                    1 => w >= 341,
                    2 => w < 341,
                    3 => settings.custom_wav_slots.contains_key(&w),
                    _ => true,
                };
                grp_ok
                    && (q.is_empty()
                        || WAVE_NAMES[w].to_ascii_lowercase().contains(&q)
                        || format!("{}", w + 1).contains(&q)
                        || wave_group_name(w).to_ascii_lowercase().contains(&q))
            })
            .collect();

        let per_page = 14usize;
        let total_pages = filtered.len().div_ceil(per_page).max(1);
        if self.rom_scroll_page >= total_pages {
            self.rom_scroll_page = total_pages - 1;
        }
        let pg_str = format!(
            "‹  PAGE {} / {} ({} WAVES)  ›",
            self.rom_scroll_page + 1,
            total_pages,
            filtered.len()
        );
        let pr = cx.text(
            pos2(768.0, 218.0),
            Align2::RIGHT_CENTER,
            &pg_str,
            11.5,
            INK2,
            true,
            1.4,
        );
        if cx
            .ui
            .interact(
                Rect::from_min_size(pos2(pr.min.x - 8.0, pr.min.y - 8.0), vec2(40.0, 30.0)),
                egui::Id::unique("rom-pg-l"),
                Sense::click(),
            )
            .clicked()
        {
            self.rom_scroll_page = (self.rom_scroll_page + total_pages - 1) % total_pages;
        }
        if cx
            .ui
            .interact(
                Rect::from_min_size(pos2(pr.max.x - 32.0, pr.min.y - 8.0), vec2(40.0, 30.0)),
                egui::Id::unique("rom-pg-r"),
                Sense::click(),
            )
            .clicked()
        {
            self.rom_scroll_page = (self.rom_scroll_page + 1) % total_pages;
        }

        // Slot list rows
        let start = self.rom_scroll_page * per_page;
        for r_i in 0..per_page {
            let idx = start + r_i;
            if idx >= filtered.len() {
                break;
            }
            let w = filtered[idx];
            let y0 = 248.0 + r_i as f32 * 43.0;
            let row_r = Rect::from_min_size(pos2(48.0, y0), vec2(720.0, 38.0));
            let resp = cx
                .ui
                .interact(row_r, egui::Id::unique(("rom-row", w)), Sense::click());
            let is_sel = self.rom_selected_slot == w;
            let custom_path = settings.custom_wav_slots.get(&w);

            if is_sel {
                cx.painter()
                    .rect_filled(row_r, CornerRadius::same(2), black_alpha(0.08));
                cx.painter().rect_stroke(
                    row_r,
                    CornerRadius::same(2),
                    st(1.0, INK),
                    StrokeKind::Inside,
                );
            } else if resp.hovered() {
                cx.painter()
                    .rect_filled(row_r, CornerRadius::same(2), black_alpha(0.04));
            }
            cx.painter().line_segment(
                [
                    pos2(row_r.min.x, row_r.max.y),
                    pos2(row_r.max.x, row_r.max.y),
                ],
                st(1.0, line_ink(0.18)),
            );

            cx.text(
                pos2(row_r.min.x + 10.0, row_r.center().y),
                Align2::LEFT_CENTER,
                &format!("#{:03}", w + 1),
                12.0,
                if custom_path.is_some() || is_sel {
                    ACCENT
                } else {
                    MUTED
                },
                true,
                1.0,
            );
            cx.text(
                pos2(row_r.min.x + 68.0, row_r.center().y),
                Align2::LEFT_CENTER,
                &wave_name(w).to_uppercase(),
                12.5,
                INK,
                true,
                1.2,
            );
            cx.text(
                pos2(row_r.min.x + 360.0, row_r.center().y),
                Align2::LEFT_CENTER,
                wave_group_name(w),
                10.5,
                MUTED,
                true,
                1.0,
            );
            let badge = if let Some(p) = custom_path {
                format!(
                    "WAV: {}",
                    p.file_name().and_then(|n| n.to_str()).unwrap_or("CUSTOM")
                )
            } else {
                "CC0 BUILT-IN".into()
            };
            cx.text(
                pos2(row_r.max.x - 10.0, row_r.center().y),
                Align2::RIGHT_CENTER,
                &badge.chars().take(26).collect::<String>(),
                10.5,
                if custom_path.is_some() { ACCENT } else { MUTED },
                true,
                0.8,
            );

            if resp.clicked() {
                self.rom_selected_slot = w;
                if let Some(p) = custom_path {
                    if self.rom_preview_cache.as_ref().map(|c| &c.0) != Some(p) {
                        let peaks = wav_preview_peaks(p, 160);
                        self.rom_preview_cache = Some((p.clone(), peaks));
                    }
                }
            }
        }

        // Right Column (x=800..1232): Selected Wave Slot Inspector, Custom WAV Builder & External ROM Loader
        cx.vline(792.0, 140.0, TAB_BAR_Y - 22.0);
        let rx = 816.0;
        let rw = W - 48.0 - rx;
        let w = self.rom_selected_slot.min(463);

        cx.caption(
            pos2(rx, 142.0),
            &format!("SELECTED SLOT  ·  INDEX {} (#{:03})", w, w + 1),
            MUTED,
        );
        cx.text(
            pos2(rx, 168.0),
            Align2::LEFT_TOP,
            &wave_name(w).to_uppercase(),
            24.0,
            INK,
            false,
            0.8,
        );
        let cat_note = if w < 341 {
            format!(
                "CATEGORY: {}  ·  GM BANK B ONLY (SINGLE PATCHES USE #342–#464)",
                wave_group_name(w)
            )
        } else {
            format!(
                "CATEGORY: {}  ·  K5000 SINGLE SYNTH PCM",
                wave_group_name(w)
            )
        };
        cx.text(
            pos2(rx, 200.0),
            Align2::LEFT_TOP,
            &cat_note,
            10.5,
            MUTED,
            true,
            1.2,
        );

        // Waveform Preview Box
        let wf_r = Rect::from_min_size(pos2(rx, 232.0), vec2(rw, 112.0));
        cx.painter().rect_stroke(
            wf_r,
            CornerRadius::same(3),
            st(1.0, line_ink(0.35)),
            StrokeKind::Inside,
        );
        cx.plot_grid(wf_r.shrink(6.0), 13, 3);
        let mid_y = wf_r.center().y;
        cx.painter().line_segment(
            [pos2(wf_r.min.x + 6.0, mid_y), pos2(wf_r.max.x - 6.0, mid_y)],
            st(1.0, line_ink(0.24)),
        );

        if let Some(custom_p) = settings.custom_wav_slots.get(&w) {
            if self.rom_preview_cache.as_ref().map(|c| &c.0) != Some(custom_p) {
                let peaks = wav_preview_peaks(custom_p, 160);
                self.rom_preview_cache = Some((custom_p.clone(), peaks));
            }
            if let Some((ref cp, Some(ref peaks))) = self.rom_preview_cache {
                if cp == custom_p && !peaks.is_empty() {
                    let bw = (wf_r.width() - 16.0) / peaks.len() as f32;
                    for (i, &(lo, hi)) in peaks.iter().enumerate() {
                        let x = wf_r.min.x + 8.0 + (i as f32 + 0.5) * bw;
                        let y0 = mid_y - hi * (wf_r.height() * 0.42);
                        let y1 = mid_y - lo * (wf_r.height() * 0.42);
                        cx.painter()
                            .line_segment([pos2(x, y0), pos2(x, y1)], st(bw.max(1.2), INK));
                    }
                }
            } else {
                cx.text(
                    wf_r.center(),
                    Align2::CENTER_CENTER,
                    "PREVIEW UNAVAILABLE",
                    11.0,
                    MUTED,
                    true,
                    1.4,
                );
            }
            cx.text(
                pos2(wf_r.min.x + 10.0, wf_r.max.y - 12.0),
                Align2::LEFT_CENTER,
                &shown_path(custom_p),
                10.0,
                ACCENT,
                true,
                0.6,
            );
        } else {
            // Draw real CC0 1.0 procedural waveform preview for this slot
            if self.rom_cc0_preview_cache.as_ref().map(|c| c.0) != Some(w) {
                let peaks = k5000_rs::rom_builder::cc0_wave_preview_peaks(w, 160);
                self.rom_cc0_preview_cache = Some((w, peaks));
            }
            if let Some((_, ref peaks)) = self.rom_cc0_preview_cache {
                if !peaks.is_empty() {
                    let bw = (wf_r.width() - 16.0) / peaks.len() as f32;
                    for (i, &(lo, hi)) in peaks.iter().enumerate() {
                        let x = wf_r.min.x + 8.0 + (i as f32 + 0.5) * bw;
                        let y0 = mid_y - hi * (wf_r.height() * 0.40);
                        let y1 = mid_y - lo * (wf_r.height() * 0.40);
                        cx.painter()
                            .line_segment([pos2(x, y0), pos2(x, y1)], st(bw.max(1.2), INK));
                    }
                }
            }
            cx.text(
                pos2(wf_r.min.x + 10.0, wf_r.max.y - 12.0),
                Align2::LEFT_CENTER,
                "CC0 1.0 PROCEDURAL WAVEFORM (BUILT BY US)",
                10.0,
                MUTED,
                true,
                1.0,
            );
        }

        // Per-slot WAV assignment, loop mode toggle & reset buttons
        let has_custom = settings.custom_wav_slots.contains_key(&w);
        if cx.button(
            Rect::from_min_size(pos2(rx, 360.0), vec2(158.0, BUTTON_H)),
            "LOAD .WAV...",
            true,
            "rom-load-wav",
        ) {
            open_dialog(&self.pick, PickKind::CustomWavSlot(w), move || {
                Box::pin(
                    zerosize_dialog::AsyncFileDialog::new()
                        .set_title("Choose WAV sample (8/16/24/32-bit PCM or Float, auto-resampled to 44.1 kHz)")
                        .add_filter("WAV Audio", &["wav", "WAV"])
                        .pick_file(),
                )
            });
        }
        let is_looped = settings
            .custom_wav_loops
            .get(&w)
            .copied()
            .unwrap_or_else(|| k5000_rs::rom_builder::default_wave_looped(w));
        if cx.capsule(
            Rect::from_min_size(pos2(rx + 168.0, 360.0), vec2(118.0, BUTTON_H)),
            if is_looped { "LOOPED" } else { "ONE-SHOT" },
            is_looped,
            "rom-loop-tog",
        ) {
            let next_lp = !is_looped;
            let s = self.update_settings(|st| {
                st.custom_wav_loops.insert(w, next_lp);
            });
            self.rom_msg = Some(format!(
                "SLOT #{:03} SET TO {}",
                w + 1,
                if next_lp { "LOOPED" } else { "ONE-SHOT" }
            ));
            if has_custom {
                self.shared.push_control(Control::RebuildRom(s));
            }
        }
        if cx.button(
            Rect::from_min_size(pos2(rx + 296.0, 360.0), vec2(120.0, BUTTON_H)),
            "RESET CC0",
            has_custom,
            "rom-clr-slot",
        ) {
            let s = self.update_settings(|st| {
                st.custom_wav_slots.remove(&w);
                st.custom_wav_loops.remove(&w);
                if st.custom_wav_slots.is_empty() && st.rom_mode == RomMode::CustomBuilt {
                    st.rom_mode = RomMode::Cc0Default;
                }
            });
            self.rom_msg = Some(format!("SLOT #{:03} RESET TO CC0", w + 1));
            self.shared.push_control(Control::RebuildRom(s));
        }

        // Bulk Builder & Hot-Reload section
        cx.painter().line_segment(
            [pos2(rx, 412.0), pos2(rx + rw, 412.0)],
            st(1.0, line_ink(0.24)),
        );
        cx.caption(
            pos2(rx, 426.0),
            &format!(
                "BUILD CUSTOM ROM  ({} CUSTOM WAVS ASSIGNED)",
                settings.custom_wav_slots.len()
            ),
            INK,
        );

        if cx.button(
            Rect::from_min_size(pos2(rx, 456.0), vec2(rw, BUTTON_H)),
            "IMPORT WAV FOLDER (<ID>_NAME.WAV)...",
            false,
            "rom-imp-dir",
        ) {
            open_dialog(&self.pick, PickKind::CustomWavFolder, || {
                Box::pin(
                    zerosize_dialog::AsyncFileDialog::new()
                        .set_title("Choose folder containing <000..463>_*.wav samples")
                        .pick_folder(),
                )
            });
        }
        if cx.button(
            Rect::from_min_size(pos2(rx, 502.0), vec2(202.0, BUTTON_H)),
            "BUILD & LOAD ROM",
            true,
            "rom-build-now",
        ) {
            let s = self.update_settings(|st| {
                if !st.custom_wav_slots.is_empty() {
                    st.rom_mode = RomMode::CustomBuilt;
                }
            });
            self.rom_msg = Some("COMPILING K5000W ROM (BOOT + PCM) & LOADING...".into());
            self.shared.push_control(Control::RebuildRom(s));
        }
        if cx.button(
            Rect::from_min_size(pos2(rx + 214.0, 502.0), vec2(202.0, BUTTON_H)),
            "EXPORT .BIN...",
            false,
            "rom-export",
        ) {
            open_dialog(&self.pick, PickKind::ExportRomDir, || {
                Box::pin(
                    zerosize_dialog::AsyncFileDialog::new()
                        .set_title("Choose folder to export boot_rom.bin + pcm_rom.bin")
                        .pick_folder(),
                )
            });
        }

        // External / Physical Hardware ROM Loader section
        cx.painter().line_segment(
            [pos2(rx, 558.0), pos2(rx + rw, 558.0)],
            st(1.0, line_ink(0.24)),
        );
        cx.caption(
            pos2(rx, 572.0),
            "OR LOAD EXTERNAL / PHYSICAL HARDWARE ROM DUMPS",
            MUTED,
        );

        let boot_txt = settings
            .external_boot_rom
            .as_ref()
            .map(|p| shown_path(p))
            .unwrap_or_else(|| "NOT SET (256 KiB boot_rom.bin)".into());
        let pcm_txt = settings
            .external_pcm_rom
            .as_ref()
            .map(|p| shown_path(p))
            .unwrap_or_else(|| "NOT SET (16-bit BE pcm_rom.bin)".into());

        cx.text(
            pos2(rx, 608.0),
            Align2::LEFT_CENTER,
            &format!("BOOT: {boot_txt}"),
            11.0,
            INK2,
            true,
            0.8,
        );
        cx.text(
            pos2(rx, 632.0),
            Align2::LEFT_CENTER,
            &format!("PCM:  {pcm_txt}"),
            11.0,
            INK2,
            true,
            0.8,
        );

        if cx.button(
            Rect::from_min_size(pos2(rx, 654.0), vec2(202.0, BUTTON_H)),
            "LOAD BOOT ROM...",
            false,
            "rom-ext-boot",
        ) {
            open_dialog(&self.pick, PickKind::ExternalBootRom, || {
                Box::pin(
                    zerosize_dialog::AsyncFileDialog::new()
                        .set_title("Choose K5000W Boot ROM (256 KiB .bin/.rom)")
                        .add_filter("ROM Binary", &["bin", "BIN", "rom", "ROM"])
                        .pick_file(),
                )
            });
        }
        if cx.button(
            Rect::from_min_size(pos2(rx + 214.0, 654.0), vec2(202.0, BUTTON_H)),
            "LOAD PCM ROM...",
            false,
            "rom-ext-pcm",
        ) {
            open_dialog(&self.pick, PickKind::ExternalPcmRom, || {
                Box::pin(
                    zerosize_dialog::AsyncFileDialog::new()
                        .set_title("Choose K5000W PCM Mask ROM (.bin/.rom)")
                        .add_filter("ROM Binary", &["bin", "BIN", "rom", "ROM"])
                        .pick_file(),
                )
            });
        }

        cx.text(
            pos2(rx, 712.0),
            Align2::LEFT_TOP,
            "All built-in waveforms are CC0 1.0 Public Domain,\nsynthesized from scratch in Rust. They are our\nguesses at Kawai's waves, not copies. The K015\nand K018 chip emulation is a best guess too.",
            11.5,
            MUTED,
            false,
            0.2,
        );
        let eng_warn = self.shared.last_error.lock().ok().and_then(|g| g.clone());
        if let Some(ref msg) = self.rom_msg {
            cx.text(
                pos2(rx, 804.0),
                Align2::LEFT_TOP,
                msg,
                11.0,
                ACCENT,
                true,
                1.0,
            );
        } else if let Some(ref warn) = eng_warn {
            cx.text(
                pos2(rx, 804.0),
                Align2::LEFT_TOP,
                &warn.to_uppercase(),
                11.0,
                ACCENT,
                true,
                1.0,
            );
        }
    }

    // ========================================================================= SETUP TAB

    pub(crate) fn page_setup(&mut self, cx: &mut Cx) {
        let settings = self.settings_clone();

        cx.caption(pos2(48.0, 96.0), "KAWAI K5000W OS FIRMWARE (REQUIRED)", INK);
        cx.text(
            pos2(48.0, 124.0),
            Align2::LEFT_TOP,
            "k5000rs executes unmodified Kawai K5000W OS v4.03 (STMATE.SYS) on emulated FR30/K018/K015 silicon.\nSelect STMATE.SYS or k5kw403.zip below — it is copied into your local data folder and reused across all instances.",
            13.0,
            INK2,
            false,
            0.2,
        );

        let fw_path_disp = settings
            .firmware_path
            .as_ref()
            .map(|p| shown_path(p))
            .unwrap_or_else(|| {
                format!("AUTO-SEARCH: {} / roms/STMATE.SYS", shown_path(&data_dir()))
            });
        cx.ui.scope_builder(
            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                pos2(48.0, 182.0),
                vec2(780.0, zerosize_ui::metrics::FIELD_H),
            )),
            |ui| {
                ui.add(zerosize_ui::Field::new(&fw_path_disp).width(780.0));
            },
        );

        if cx.button(
            Rect::from_min_size(pos2(844.0, 184.0), vec2(264.0, BUTTON_H)),
            "CHOOSE OS FILE...",
            true,
            "set-pick-fw",
        ) {
            self.trigger_firmware_dialog();
        }
        if cx.button(
            Rect::from_min_size(pos2(1120.0, 184.0), vec2(112.0, BUTTON_H)),
            "REBOOT",
            false,
            "set-reboot",
        ) {
            let s = self.settings_clone();
            self.shared.push_control(Control::ReloadFirmware(s));
        }

        let fw_lbl = self
            .shared
            .fw_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        cx.text(
            pos2(48.0, 236.0),
            Align2::LEFT_CENTER,
            &format!("ACTIVE FIRMWARE:  {fw_lbl}"),
            11.5,
            INK2,
            true,
            1.5,
        );
        if let Some(ref msg) = self.fw_msg {
            cx.text(
                pos2(48.0, 260.0),
                Align2::LEFT_CENTER,
                msg,
                11.5,
                ACCENT,
                true,
                1.4,
            );
        }

        cx.hline(294.0);

        // Options section (matching Bluebox SETUP layout)
        cx.caption(pos2(48.0, 318.0), "PREFERENCES & SILICON OPTIONS", MUTED);

        let opt_x = 300.0;
        cx.text(
            pos2(48.0, 366.0),
            Align2::LEFT_CENTER,
            "PCM ROM SOURCE",
            12.0,
            INK2,
            true,
            1.8,
        );
        let rm_idx = match settings.rom_mode {
            RomMode::Cc0Default => 0,
            RomMode::CustomBuilt => 1,
            RomMode::ExternalDump => 2,
        };
        if let Some(m) = cx.selector(
            pos2(opt_x, 366.0),
            &["CC0 DEFAULT", "CUSTOM WAV ROM", "EXTERNAL DUMP"],
            rm_idx,
            12.0,
            "set-rom-m",
        ) {
            let next = match m {
                0 => RomMode::Cc0Default,
                1 => RomMode::CustomBuilt,
                _ => RomMode::ExternalDump,
            };
            let s = self.update_settings(|st| st.rom_mode = next);
            self.shared.push_control(Control::RebuildRom(s));
        }

        cx.text(
            pos2(48.0, 416.0),
            Align2::LEFT_CENTER,
            "EFFECTS RACK (FX + EQ)",
            12.0,
            INK2,
            true,
            1.8,
        );
        let fx_on = self.params.fx_enable.value();
        if let Some(m) = cx.selector(
            pos2(opt_x, 416.0),
            &["BYPASS (DRY SILICON)", "ENABLED"],
            if fx_on { 1 } else { 0 },
            12.0,
            "set-fx-m",
        ) {
            let en = m == 1;
            self.update_settings(|st| st.enable_fx = en);
            cx.sync_bool_param(&self.params.fx_enable, en);
            self.shared.push_control(Control::SetEnableFx(en));
        }

        cx.text(
            pos2(48.0, 466.0),
            Align2::LEFT_CENTER,
            "3D K5000R BACKGROUND",
            12.0,
            INK2,
            true,
            1.8,
        );
        if let Some(m) = cx.selector(
            pos2(opt_x, 466.0),
            &["OFF", "ON"],
            if settings.bg_animation { 1 } else { 0 },
            12.0,
            "set-bg-m",
        ) {
            let on = m == 1;
            self.update_settings(|st| st.bg_animation = on);
            self.bg3d.set_enabled(on);
        }
        let mut opacity = settings.bg_opacity;
        let slider = zerosize_ui::AmountSlider::new(&mut opacity)
            .caption("OPACITY")
            .track(120.0)
            .default(crate::bg3d::DEFAULT_OPACITY);
        let at = Rect::from_min_size(
            pos2(opt_x + 120.0, 466.0 - BUTTON_H / 2.0),
            vec2(300.0, BUTTON_H),
        );
        let resp = cx.ui.put(at, slider);
        if resp.changed() {
            if let Ok(mut st) = self.params.settings.write() {
                st.bg_opacity = opacity;
            }
        }
        if resp.drag_stopped() || resp.clicked() {
            self.update_settings(|st| st.bg_opacity = opacity);
        }

        cx.text(
            pos2(48.0, 516.0),
            Align2::LEFT_CENTER,
            "UI WINDOW SCALE",
            12.0,
            INK2,
            true,
            1.8,
        );
        let scales = [
            ("60%", 0.60f32),
            ("75%", 0.75),
            ("100%", 1.0),
            ("125%", 1.25),
        ];
        for (i, &(lbl, sc)) in scales.iter().enumerate() {
            if cx.button(
                Rect::from_min_size(pos2(opt_x + i as f32 * 82.0, 499.0), vec2(72.0, BUTTON_H)),
                lbl,
                false,
                &format!("set-sc-{i}"),
            ) {
                self.params
                    .editor_state
                    .set_requested_size(crate::scale::size_for(sc));
            }
        }

        cx.text(
            pos2(740.0, 356.0),
            Align2::LEFT_TOP,
            "All synthesis runs on genuine emulated hardware:\n• Fujitsu MB91101 (FR30) executing STMATE.SYS\n• Kawai K018-FP 256-pt Radix-2 IFFT additive ASIC\n• Kawai K015-FP 32-voice TG, DCF, DCA & PCM reader\n• 3× Panasonic MN19412A bit-banged I2C capture\n\nSwitch to the ROM tab at any time to load custom\n.wav samples or physical K5000W ROM dumps.",
            12.5,
            INK2,
            false,
            0.2,
        );

        cx.hline(586.0);

        // Live Engine Telemetry (matching Bluebox SETUP bottom band!)
        cx.caption(pos2(48.0, 610.0), "SILICON ENGINE TELEMETRY", MUTED);

        let rt = self.shared.rt_speed_x100.load(Ordering::Relaxed) as f32 / 100.0;
        let voices = self.shared.active_voices.load(Ordering::Relaxed);
        let add_v = self.shared.additive_voices.load(Ordering::Relaxed);
        let pcm_v = self.shared.pcm_voices.load(Ordering::Relaxed);
        let underruns = self.shared.underruns.load(Ordering::Relaxed);
        let i2c_tx = self.shared.mn19412_tx.load(Ordering::Relaxed);
        let rom_lbl = self
            .shared
            .rom_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let status = match self.shared.status() {
            EngineStatus::Running => "RUNNING",
            EngineStatus::Booting => "BOOTING",
            EngineStatus::NoFirmware => "WAITING FOR STMATE.SYS",
            EngineStatus::Failed => "FAILED",
            EngineStatus::Idle => "IDLE",
        };

        let lead_ms = self.shared.lead_frames.load(Ordering::Relaxed) as f32 / 44.1;
        let rows = [
            ("STATUS", status.to_string()),
            ("SPEED", format!("{rt:.2}× REAL TIME  (FR30 @ 20 MHZ)")),
            (
                "ACTIVE VOICES",
                format!("{voices} / 64  ({add_v} K018 ADDITIVE · {pcm_v} K015 PCM)"),
            ),
            ("ACTIVE PCM ROM", rom_lbl),
            (
                "MN19412A I2C",
                format!("{i2c_tx} CAPTURED TRANSACTIONS (3× DSPs)"),
            ),
            (
                "RING UNDERRUNS",
                format!("{underruns}  (LATENCY: {lead_ms:.1} MS @ 44.1 KHZ)"),
            ),
        ];
        for (i, (k, v)) in rows.iter().enumerate() {
            let y = 652.0 + i as f32 * 34.0;
            cx.text(
                pos2(48.0, y),
                Align2::LEFT_CENTER,
                k,
                11.5,
                MUTED,
                true,
                1.8,
            );
            cx.text(pos2(260.0, y), Align2::LEFT_CENTER, v, 12.5, INK, true, 1.2);
        }
    }
}
