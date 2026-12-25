use crate::icons::Icon;
use crate::ui::{display_path, elide, row, toggle, Launcher, Page, ACCENTS, PAGES};
use egui::*;
use wineglass_launcher::{AstcMode, NetworkMode, PickKind, Theme};

pub fn settings(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.;
        let h = ui.available_height();
        Frame::none()
            .fill(p.pane)
            .inner_margin(Margin::symmetric(9., 18.))
            .show(ui, |ui| {
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.set_width(131.);
                    ui.set_height(h - 36.);
                    for (page, icon, title) in PAGES {
                        let (r, res) = ui.allocate_exact_size(vec2(131., 24.), Sense::click());
                        if app.page == page || res.hovered() {
                            ui.painter().rect_filled(r, 4., p.hover);
                        }
                        icon.at(ui, pos2(r.left() + 11., r.center().y), 13., p.muted);
                        ui.painter().text(
                            pos2(r.left() + 24., r.center().y),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(11.),
                            p.text,
                        );
                        if res.clicked() {
                            app.page = page;
                        }
                    }
                });
            });
        let (line, _) = ui.allocate_exact_size(vec2(1., h), Sense::hover());
        ui.painter().rect_filled(line, 0., p.line);
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::none()
                        .inner_margin(Margin {
                            left: 15.,
                            right: 15.,
                            top: 17.,
                            bottom: 6.,
                        })
                        .show(ui, |ui| {
                            let title = PAGES
                                .iter()
                                .find(|(page, _, _)| *page == app.page)
                                .map(|(_, _, name)| *name)
                                .unwrap_or("");
                            ui.label(RichText::new(title).size(12.).strong());
                            ui.add_space(12.);
                            match app.page {
                                Page::Appearance => appearance(app, ui),
                                Page::Display => display(app, ui),
                                Page::Performance => performance(app, ui),
                                Page::Folders => folders(app, ui),
                                Page::Networking => network(app, ui),
                                Page::Input => {
                                    ui.label(
                                        "The runtime sends mouse presses and drags as touch input.",
                                    );
                                    ui.label("F2 toggles the runtime debug overlay.");
                                }
                                Page::Developer => {
                                    developer(app, ui);
                                }
                                Page::About => {
                                    ui.label(RichText::new("Wineglass Launcher").strong());
                                    ui.label(wineglass_launcher::BUILD_TITLE);
                                    ui.label(
                                        RichText::new(format!(
                                            "Runtime: {}",
                                            display_path(&app.runtime)
                                        ))
                                        .color(p.muted)
                                        .size(10.),
                                    );
                                }
                                Page::Library => {}
                            }
                        });
                });
        });
    });
}

fn appearance(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    row(
        ui,
        p,
        "Theme",
        "Choose a light or dark launcher, or follow your system theme.",
        |ui| {
            ui.visuals_mut().selection.bg_fill = p.hover;
            ui.spacing_mut().item_spacing.x = 2.;
            for (name, t) in [
                ("Dark", Theme::Dark),
                ("Light", Theme::Light),
                ("System", Theme::System),
            ] {
                ui.selectable_value(&mut app.prefs.theme, t, RichText::new(name).size(10.));
            }
        },
    );
    row(
        ui,
        p,
        "Accent color",
        "Choose the highlight color for selected items and switches in the launcher.",
        |ui| {
            for i in (0..ACCENTS.len()).rev() {
                let (r, res) = ui.allocate_exact_size(vec2(18., 18.), Sense::click());
                ui.painter().circle_filled(r.center(), 7., ACCENTS[i]);
                if app.prefs.accent as usize == i {
                    ui.painter()
                        .circle_stroke(r.center(), 9., Stroke::new(1_f32, ACCENTS[i]));
                }
                if res.clicked() {
                    app.prefs.accent = i as u8;
                }
            }
        },
    );
    row(
        ui,
        p,
        "Status bar",
        "Show the iOS status bar when the app allows it. Takes effect on the next launch.",
        |ui| {
            toggle(ui, &mut app.prefs.status, p)
                .on_hover_text("Next launch; apps can still hide their own status bar");
        },
    );
    row(
        ui,
        p,
        "Clock 24-hour",
        "Use 24-hour time in the iOS status bar, such as 18:30 for 6:30 PM.",
        |ui| {
            toggle(ui, &mut app.prefs.clock24, p).on_hover_text("Next launch");
        },
    );
    row(
        ui,
        p,
        "Window scale",
        "Set the initial app window size as a percentage of the guest screen size.",
        |ui| {
            ui.label(RichText::new(format!("{}%", app.prefs.window_scale)).size(9.5));
            ui.spacing_mut().slider_width = 140.;
            ui.add(Slider::new(&mut app.prefs.window_scale, 50..=200).show_value(false))
                .on_hover_text("Next launch; changes the native app window");
        },
    );
    row(ui, p, "Vsync", "Sync frame presentation with your monitor to reduce tearing. Some drivers keep it enabled.", |ui| {
        toggle(ui, &mut app.prefs.vsync, p)
            .on_hover_text("Next launch; disabling depends on the display driver");
    });
}

fn folders(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    let mut remove = None;
    for (i, f) in app.prefs.folders.iter().enumerate() {
        ui.separator();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(17., 17.), Sense::hover());
            Icon::Folder.at(ui, r.center(), 16., p.muted);
            ui.vertical(|ui| {
                ui.label(RichText::new(&f.name).size(11.));
                ui.label(
                    RichText::new(elide(&display_path(&f.path), 46))
                        .color(p.muted)
                        .size(9.),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Icon::Close.button("Stop indexing this folder"))
                    .on_hover_text("Stop indexing this folder")
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        });
        ui.add_space(4.);
    }
    if let Some(i) = remove {
        app.prefs.folders.remove(i);
        app.invalidate(ui.ctx());
    }
    if app.prefs.folders.is_empty() {
        ui.label(
            RichText::new("Your selected source folders will appear here.")
                .color(p.muted)
                .size(10.),
        );
    }
    ui.separator();
    ui.add_space(4.);
    if ui
        .add_enabled(
            cfg!(windows) && !app.picker_busy(),
            Button::new("+ Add folder").small(),
        )
        .clicked()
    {
        app.browse(PickKind::Folder, ui.ctx());
    }
    ui.add_space(12.);
    row(
        ui,
        p,
        "Watch folders for new apps",
        "Automatically check your library folders for new IPA files while the launcher is open.",
        |ui| {
            if toggle(ui, &mut app.prefs.watch_folders, p).changed() {
                app.invalidate(ui.ctx());
            }
        },
    );
    if let Some(error) = app.picker_notice() {
        ui.label(RichText::new(error).size(10.).color(p.red));
    }
    if !app.prefs.hidden.is_empty() && ui.small_button("Restore hidden apps").clicked() {
        app.prefs.hidden.clear();
    }
}

fn display(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    row(
        ui,
        p,
        "Guest screen",
        "Choose the screen size and aspect ratio the app sees. This can change its layout.",
        |ui| {
            ComboBox::from_id_source("guest-screen")
                .selected_text(&app.prefs.screen)
                .show_ui(ui, |ui| {
                    for (label, value) in [
                        ("Default · 844×390", "844x390"),
                        ("16:9 · 720×405", "720x405"),
                        ("16:9 · 960×540", "960x540"),
                    ] {
                        ui.selectable_value(&mut app.prefs.screen, value.into(), label);
                    }
                });
        },
    );
    row(ui, p, "2× guest render density", "Request twice as many pixels in each direction for sharper graphics. This can lower frame rates.", |ui| {
        toggle(ui, &mut app.prefs.high_density, p);
    });
    row(ui, p, "Open maximized", "Start the next app with its window expanded to fill the desktop. The guest screen size stays the same.", |ui| {
        toggle(ui, &mut app.prefs.maximized, p);
    });
    ui.label(
        RichText::new(
            "Applies to the next app you open. The app still chooses portrait or landscape.",
        )
        .color(p.muted)
        .size(10.),
    );
}

fn performance(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    ui.label(RichText::new("Acceleration preview").strong().size(11.));
    ui.label(
        RichText::new("Try tested CPU fast paths, verified texture loading and GPU rendering. Compatibility varies by app; reset if rendering or execution fails.")
            .color(p.muted).size(10.),
    );
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("Enable acceleration").clicked() {
            app.prefs.set_acceleration_preview(true);
        }
        if ui.small_button("Reset acceleration").clicked() {
            app.prefs.set_acceleration_preview(false);
        }
    });
    ui.add_space(8.);
    ui.label(RichText::new("CPU emulation").strong().size(11.));
    row(
        ui,
        p,
        "Fast instruction slices",
        "Use the checked instruction dispatch paths for supported guest instructions.",
        |ui| {
            if toggle(ui, &mut app.prefs.experimental_fast_instruction_slice, p).changed()
                && !app.prefs.experimental_fast_instruction_slice
            {
                app.prefs.experimental_fast_worker_slice = false;
            }
        },
    );
    row(ui, p, "Fast worker slices", "Use the checked CPU slice path on background guest threads. Requires fast instruction slices.", |ui| {
        ui.add_enabled_ui(app.prefs.experimental_fast_instruction_slice, |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_worker_slice, p);
        });
    });
    row(ui, p, "Paired memory access", "Combine supported register-pair memory accesses when the complete span is valid; otherwise use ordinary accesses.", |ui| {
        toggle(ui, &mut app.prefs.experimental_fast_cpu_pairs, p);
    });
    row(ui, p, "Scalar FP memory", "Use faster checked scalar floating-point load/store dispatch. Also enabled by the separate GL effect performance option.", |ui| {
        if app.prefs.experimental_effect_performance {
            let mut active = true;
            ui.add_enabled_ui(false, |ui| { toggle(ui, &mut active, p); });
        } else {
            toggle(ui, &mut app.prefs.experimental_fast_scalar_fp_memory, p);
        }
    });
    row(
        ui,
        p,
        "String fast paths",
        "Accelerate supported guest string operations without changing their results.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_string_paths, p);
        },
    );
    row(
        ui,
        p,
        "GC scan acceleration",
        "Accelerate verified guest pointer-rejection loops, not garbage collection itself.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_gc_scan, p);
        },
    );
    row(
        ui,
        p,
        "Fast bit operations",
        "Accelerate verified guest bit-reversal, index and integer-length loops.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_bit_reverse, p);
        },
    );
    row(
        ui,
        p,
        "Fast bitset comparisons",
        "Accelerate matching guest bitset equality and search loops with checked memory and instruction budgets.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_inline_bitset_compare, p);
        },
    );
    ui.add_space(8.);
    ui.label(RichText::new("Texture loading").strong().size(11.));
    row(ui, p, "ASTC decode", "Local cache for verified Crossy Road and Subway Surfers decoder profiles; native decode is restricted to eligible Crossy Road profiles. Other decoders run normally.", |ui| {
        let mode = match app.prefs.astc_mode {
            AstcMode::Off => "Guest",
            AstcMode::VerifiedCache => "Verified cache",
            AstcMode::NativeAndCache => "Native + cache",
        };
        ui.add_enabled_ui(!app.prefs.profile_guest_callbacks, |ui| {
            ComboBox::from_id_source("astc-mode").selected_text(mode).show_ui(ui, |ui| {
                ui.selectable_value(&mut app.prefs.astc_mode, AstcMode::Off, "Guest");
                ui.selectable_value(&mut app.prefs.astc_mode, AstcMode::VerifiedCache, "Verified cache");
                ui.selectable_value(&mut app.prefs.astc_mode, AstcMode::NativeAndCache, "Native + cache");
            });
        });
    });
    if app.prefs.profile_guest_callbacks {
        ui.label(
            RichText::new("ASTC acceleration is paused by detailed callback profiling.")
                .color(p.muted)
                .size(10.),
        );
    }
    ui.add_space(8.);
    ui.label(RichText::new("Metal graphics").strong().size(11.));
    row(ui, p, "GPU draw batches", "Send compatible Metal draw batches to the host GPU; unsupported work uses the software renderer. Experimental.", |ui| {
        toggle(ui, &mut app.prefs.experimental_metal_gpu_batch, p);
    });
    row(ui, p, "Software raster workers", "Use up to four CPU workers for large supported software draws (limited by available cores). Also applies to GPU fallback.", |ui| {
        ComboBox::from_id_source("metal-raster-workers")
            .selected_text(format!("{}", app.prefs.metal_raster_threads))
            .show_ui(ui, |ui| {
                for n in 1..=4 {
                    ui.selectable_value(&mut app.prefs.metal_raster_threads, n, format!("{n}"));
                }
            });
    });
    ui.add_space(8.);
    ui.label(RichText::new("Audio").strong().size(11.));
    row(
        ui,
        p,
        "Audio output",
        "Play sound from the next app you open.",
        |ui| {
            toggle(ui, &mut app.prefs.audio, p);
        },
    );
    if cfg!(windows) {
        row(ui, p, "Windows audio backend", "Choose how Windows plays app audio. Try the other option if sound crackles or cuts out.", |ui| {
            ui.add_enabled_ui(app.prefs.audio, |ui| {
                ui.selectable_value(&mut app.prefs.wasapi, true, "WASAPI");
                ui.selectable_value(&mut app.prefs.wasapi, false, "WinMM");
            });
        });
    }
    row(
        ui,
        p,
        "Guest audio DSP fast paths",
        "Accelerate verified guest audio processing loops, even if host sound output is off.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_fast_audio_dsp, p);
        },
    );
    ui.add_space(8.);
    CollapsingHeader::new(RichText::new("OpenGL ES previews").strong().size(11.)).show(ui, |ui| {
        ui.label(RichText::new("Separate experimental GL features; not needed by Metal apps. The acceleration buttons above leave these unchanged.").color(p.muted).size(10.));
        row(ui, p, "Vulkan framebuffer preview", "Enable the GL Vulkan framebuffer path for supported draws.", |ui| {
            toggle(ui, &mut app.prefs.experimental_vulkan_fbo, p);
        });
        row(ui, p, "Wide Vulkan batches", "Expand supported Vulkan batches. Requires the framebuffer preview.", |ui| {
            ui.add_enabled_ui(app.prefs.experimental_vulkan_fbo, |ui| {
                toggle(ui, &mut app.prefs.experimental_wide_vulkan_batch, p);
            });
        });
        row(ui, p, "GL effect performance", "Enable the indexed effect cache and checked scalar FP path; Vulkan effect readback reuse also requires framebuffer preview.", |ui| {
            toggle(ui, &mut app.prefs.experimental_effect_performance, p);
        });
        row(ui, p, "Sampled UV effects", "Try the experimental sampled-UV effect paths for supported GL shaders.", |ui| {
            toggle(ui, &mut app.prefs.experimental_sampled_uv_effects, p);
        });
        row(ui, p, "Resident presentation", "Try presenting supported GPU render targets without intermediate host copies.", |ui| {
            toggle(ui, &mut app.prefs.experimental_resident_present, p);
        });
        row(ui, p, "Resident plain targets", "Extend resident presentation to supported plain targets. Requires resident presentation.", |ui| {
            ui.add_enabled_ui(app.prefs.experimental_resident_present, |ui| {
                toggle(ui, &mut app.prefs.experimental_resident_plain, p);
            });
        });
    });
    ui.label(
        RichText::new("Applies next launch. These previews do not promise a particular frame rate or render resolution. Use Display for resolution and density.")
            .color(p.muted)
            .size(10.),
    );
}

const NETWORK_MODES: [(NetworkMode, &str); 3] = [
    (NetworkMode::Offline, "Offline"),
    (NetworkMode::ApprovedHosts, "Approved hosts"),
    (NetworkMode::AllPublicHosts, "All hosts"),
];

fn network(app: &mut Launcher, ui: &mut Ui) {
    let p = app.color;
    row(ui, p, "Network access", "Block network requests, allow approved public hosts, or allow all public hosts. Local devices stay blocked.", |ui| {
        // The row controls are right-to-left, so render these in reverse.
        for (mode, label) in NETWORK_MODES.into_iter().rev() {
            ui.selectable_value(&mut app.prefs.network_mode, mode, label);
        }
    });
    let text = match app.prefs.network_mode {
        NetworkMode::Offline => "No network access.",
        NetworkMode::ApprovedHosts => "Only public hosts you approve below.",
        NetworkMode::AllPublicHosts => "Public internet only. Apps can contact public endpoints they request, not local devices.",
    };
    ui.label(RichText::new(text).color(p.muted).size(10.));
    if app.prefs.network_mode == NetworkMode::ApprovedHosts {
        let r = ui.add(
            TextEdit::multiline(&mut app.network_text)
                .hint_text("example.com or example.com:443")
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .char_limit(4096),
        );
        if r.changed() {
            app.prefs.public_hosts = app
                .network_text
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        ui.label(
            RichText::new("One host per line. Host-only rules use port 443.")
                .color(p.muted)
                .size(10.),
        );
    }
    ui.label(
        RichText::new("Applies to the next app you open.")
            .color(p.muted)
            .size(10.),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn networking_exposes_only_the_three_requested_choices() {
        assert_eq!(
            NETWORK_MODES.map(|(_, label)| label),
            ["Offline", "Approved hosts", "All hosts"]
        );
    }
}
fn developer(app: &mut Launcher, ui: &mut Ui) {
    if cfg!(any(windows, target_os = "linux")) {
        row(
            ui,
            app.color,
            "Game log window",
            "Open a separate read-only window showing live runtime messages for the game.",
            |ui| {
                toggle(ui, &mut app.prefs.game_log_console, app.color)
                    .on_hover_text("Open a separate read-only log window on the next launch");
            },
        );
    }
    let p = app.color;
    row(
        ui,
        p,
        "Experimental Swift object support",
        "Enable additional Swift object lifetime and bridging support for newer Swift apps. Turn off if compatibility regresses; not full Swift support.",
        |ui| {
            toggle(ui, &mut app.prefs.experimental_native_swift_arc, p)
                .on_hover_text("Compatibility preview; applies next launch and is independent of performance settings");
        },
    );
    row(
        ui,
        p,
        "Debug logging",
        "Record loading, frame and renderer summaries, plus bounded guest crash stacks on the next launch.",
        |ui| {
            toggle(ui, &mut app.prefs.debug_logging, p).on_hover_text(
                "Adds capped address-only crash stacks and slow-frame diagnostics. No raw exception messages or guest buffers are added by this option.",
            );
        },
    );
    ui.label(
        RichText::new("Applies next launch. Debug logging may affect performance.")
            .color(p.muted)
            .size(10.),
    );
    row(
        ui,
        p,
        "Asset loading profile",
        "Record bounded resource loading phase timings.",
        |ui| {
            toggle(ui, &mut app.prefs.profile_asset_loading, p);
        },
    );
    row(ui, p, "Guest callback profile", "Record detailed guest callback measurements. Pauses verified ASTC acceleration and can slow the app.", |ui| {
        toggle(ui, &mut app.prefs.profile_guest_callbacks, p);
    });
    row(
        ui,
        p,
        "Rejected GL shader trace",
        "Record details of rejected OpenGL ES shader draws in the local log.",
        |ui| {
            toggle(ui, &mut app.prefs.trace_rejected_shaders, p);
        },
    );
    row(ui, p, "Startup budget", "Limit how many instructions the app can run during startup. Raise it if an app hits the limit while loading.", |ui| {
        if app.prefs.startup_steps.is_some() {
            if ui.small_button("Remove limit").clicked() {
                app.prefs.startup_steps = None;
            }
            if let Some(steps) = app.prefs.startup_steps.as_mut() {
                ui.add(
                    DragValue::new(steps)
                        .range(1..=500_000_000)
                        .speed(1_000_000.),
                );
            }
        } else if ui
            .small_button("Set limit")
            .on_hover_text("Click to set a custom startup step limit")
            .clicked()
        {
            app.prefs.startup_steps = Some(500_000_000);
        }
    });
    ui.label(
        RichText::new(
            "Startup runs without a step limit by default. Click Set limit to add a diagnostic limit.",
        )
        .color(p.muted)
        .size(10.),
    );
}
