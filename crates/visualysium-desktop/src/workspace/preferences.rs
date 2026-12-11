use super::inspector::{body, heading};
use super::tools::{check, choice, number, unavailable};
use super::workflows::{entry, form};
use super::*;

impl Workspace {
    pub(super) fn apply_theme_to(&self, root: &gtk::Box) {
        for class in ["theme-gray", "theme-light", "theme-system"] {
            root.remove_css_class(class);
        }
        match self.theme.get() {
            1 => root.add_css_class("theme-gray"),
            2 => root.add_css_class("theme-light"),
            3 => root.add_css_class("theme-system"),
            _ => {}
        }
        if adw::StyleManager::default().is_high_contrast() {
            root.add_css_class("high-contrast");
        }
    }
    fn set_theme(&self, theme: u32) {
        self.theme.set(theme);
        adw::StyleManager::default().set_color_scheme(match theme {
            2 => adw::ColorScheme::ForceLight,
            3 => adw::ColorScheme::Default,
            _ => adw::ColorScheme::ForceDark,
        });
        for window in gtk::Window::list_toplevels() {
            if let Ok(window) = window.downcast::<adw::Window>() {
                if let Some(root) = window.content().and_downcast::<gtk::Box>() {
                    self.apply_theme_to(&root);
                }
            }
        }
        if let Some(root) = self.window.content().and_downcast::<gtk::Box>() {
            self.apply_theme_to(&root);
        }
    }
    pub(super) fn preferences_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Preferences", 720, 560);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search preferences by category or control"));
        content.append(&search);
        content.append(&body("Theme and layout changes apply to this session. Other controls below inspect proposed values only: service application, validation and persistence are unavailable unless explicitly stated."));
        let labels = [
            "General",
            "Appearance",
            "Canvas",
            "Processing",
            "Colour",
            "Import / RAW",
            "Shortcuts",
            "Recovery",
        ];
        let category = choice(&content, "Category", &labels);
        category.set_widget_name("preferences-category");
        let layout = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);
        let sidebar = gtk::StackSidebar::new();
        sidebar.set_stack(&stack);
        sidebar.set_width_request(176);
        layout.append(&sidebar);
        layout.append(&stack);
        content.append(&layout);
        let pages = labels
            .iter()
            .map(|label| {
                let page = form();
                page.set_margin_start(0);
                page.set_margin_end(0);
                page.append(&heading(label));
                stack.add_titled(&page, Some(label), label);
                page
            })
            .collect::<Vec<_>>();
        let s = stack.downgrade();
        category.connect_selected_notify(move |c| {
            if let Some(s) = s.upgrade() {
                if let Some(label) = labels.get(c.selected() as usize) {
                    s.set_visible_child_name(label);
                }
            }
        });
        let cat = category.downgrade();
        stack.connect_visible_child_name_notify(move |s| {
            if let (Some(c), Some(name)) = (cat.upgrade(), s.visible_child_name()) {
                if let Some(at) = labels.iter().position(|l| *l == name) {
                    c.set_selected(at as u32);
                }
            }
        });
        let side = sidebar.downgrade();
        let cat = category.downgrade();
        let main = self.window.downgrade();
        dialog.add_tick_callback(move |d, _| {
            if let (Some(side), Some(cat), Some(main)) =
                (side.upgrade(), cat.upgrade(), main.upgrade())
            {
                // Utility width is bounded by its parent, including font-scaled layouts.
                let wide = main.width() >= 1100 && d.width() >= 820;
                side.set_visible(wide);
                cat.set_visible(!wide);
            }
            glib::ControlFlow::Continue
        });
        let page = &pages[0];
        choice(page, "Startup", &["Welcome / Browser", "Editor"]);
        choice(
            page,
            "Native save policy",
            &["Committed project snapshots / receipts (current)"],
        );
        choice(
            page,
            "Default metadata export privacy",
            &["RemoveLocation", "Keep · includes location", "StripAll"],
        );
        unavailable(page, "Clear Recent", "Recent-file persistence and privacy clearing are not connected. Browser session selections are not recovery data.");
        let help = gtk::Button::with_label("Help / Diagnostics and capability information…");
        let weak = Rc::downgrade(self);
        help.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.about_workflow();
            }
        });
        page.append(&help);
        let page = &pages[1];
        let theme = choice(
            page,
            "Theme · applied immediately to this session",
            &["Dark", "Gray", "Light", "System"],
        );
        theme.set_widget_name("preferences-theme");
        theme.set_selected(self.theme.get());
        let weak = Rc::downgrade(self);
        theme.connect_selected_notify(move |d| {
            if let Some(ui) = weak.upgrade() {
                ui.set_theme(d.selected());
            }
        });
        page.append(&body("Compact native controls; system font scaling, focus indicators and high contrast remain authoritative. Theme choice is not persisted."));
        if let Some(texture) = self.tabs.borrow().active().and_then(|t| t.current.clone()) {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_can_shrink(true);
            picture.set_size_request(240, 144);
            picture.set_tooltip_text(Some("Current local editor image · appearance reference"));
            page.append(&picture);
        } else {
            page.append(&body("No local image is open for the miniature canvas. No image or curve has been fabricated."));
        }
        page.append(&body(
            "Twelve curve channels are available in Photo / Curves.",
        ));
        let reset = gtk::Button::with_label("Reset session layout");
        let weak = Rc::downgrade(self);
        reset.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.dock_width.set(304);
                ui.instrument_command("reset-layout");
                ui.panels_hidden.set(false);
                ui.rail.set_visible(true);
                ui.show_inspector(true);
                ui.last_size.set((0, 0, 0));
                ui.responsive();
            }
        });
        page.append(&reset);
        let page = &pages[2];
        choice(
            page,
            "Canvas surround",
            &["Charcoal", "Gray", "White", "Black"],
        );
        check(page, "Transparency checker", true);
        check(page, "Show rulers by default", false);
        check(page, "Show guides by default", true);
        check(
            page,
            "Selection animation · system reduced motion takes precedence",
            true,
        );
        choice(
            page,
            "Default comparison source",
            &["Opening committed state", "Current committed state"],
        );
        choice(
            page,
            "Default comparison mode",
            &["Off", "Opening / Current", "Wipe"],
        );
        unavailable(page, "Apply canvas defaults", "These defaults are inspection controls. Canvas surround/checker/guide and durable default services are not connected; current view actions remain available.");
        let page = &pages[3];
        choice(
            page,
            "Backend",
            &["Auto (default)", "CPU", "GPU · unavailable in this UI"],
        );
        page.append(&body("The desktop uses its existing renderer. GPU adapter selection/retry and budget application are not connected. Used/reserved resource measurements are unavailable; no utilization is synthesized."));
        number(page, "CPU budget (MiB)", 1., 1048576., 2048., 1.);
        number(page, "GPU budget (MiB)", 1., 1048576., 512., 1.);
        for (name, value) in [
            ("Scratch budget (MiB)", 2048.),
            ("Display budget (MiB)", 512.),
            ("Spill budget (MiB)", 4096.),
        ] {
            number(page, name, 1., 1048576., value, 1.);
        }
        let cpus = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        number(page, "Worker threads", 1., 256., cpus as f64, 1.);
        number(page, "Decode concurrency", 1., 256., 2., 1.);
        number(page, "Export / batch concurrency", 1., 2., 2., 1.);
        entry(page, "Scratch folder", "");
        unavailable(page, "Apply resource values / Retry GPU", "Architecture resource validation and actual reservations are unavailable. Positive integer fields are inspection only; raising budgets would require explicit old/new review and a successful reservation.");
        unavailable(page, "Clear Disposable Cache", "A disposable-cache service is not connected. Authoritative unsaved/recovery blobs must be excluded.");
        let page = &pages[4];
        page.append(&body(&format!("Display owner: {} · approximate preview, sRGB assumed; no verified monitor profile or HDR display claim.", gdk::Display::default().map_or_else(|| "unknown".to_string(), |d| d.type_().name().to_string()))));
        choice(
            page,
            "X11 profile detection",
            &[
                "Canvas-centre monitor · integration unavailable",
                "Manual override · unavailable",
            ],
        );
        entry(page, "App-managed ICC override (inspection only)", "");
        choice(
            page,
            "Wayland ownership / advanced override",
            &[
                "Compositor-managed sRGB SDR",
                "App-managed override · mutually exclusive, unavailable",
            ],
        );
        choice(
            page,
            "SDR preview mapper",
            &["Reinhard · reference white → 0.8", "Clip"],
        );
        entry(page, "Proof profile path", "");
        choice(
            page,
            "Proof intent",
            &["Relative", "Perceptual", "Saturation", "Absolute"],
        );
        check(page, "Proof black point compensation", true);
        page.append(&body("Working linear Rec.2020 f32 → Proof / SDR mapper → App profile or sRGB → Display owner. Untagged RGB assumes sRGB; EXR assumes linear Rec.709; untagged CMYK requires explicit assignment. Actual importer provenance is shown in document status."));
        let ramp = gtk::DrawingArea::new();
        ramp.set_content_width(240);
        ramp.set_content_height(48);
        ramp.update_property(&[gtk::accessible::Property::Label(
            "Neutral ramp preview aid, not calibration evidence",
        )]);
        ramp.set_draw_func(|_, c, w, h| {
            for i in 0..w {
                let v = f64::from(i) / f64::from(w.max(1));
                c.set_source_rgb(v, v, v);
                c.rectangle(f64::from(i), 0., 1., f64::from(h));
                let _ = c.fill();
            }
        });
        page.append(&ramp);
        unavailable(page, "Apply colour / proof settings", "Profile detection, ICC assignment, final proof and display-owner override services are not connected. This neutral ramp is a preview aid, not calibration evidence.");
        let page = &pages[5];
        choice(
            page,
            "RAW demosaic",
            &["AHD for Bayer / supported X-Trans path"],
        );
        choice(
            page,
            "White balance",
            &[
                "Camera / As-shot (default)",
                "Daylight fallback (reported)",
                "Custom",
            ],
        );
        number(page, "RAW exposure (EV)", -20., 20., 0., 0.1);
        choice(
            page,
            "Highlight handling",
            &["Reconstruct · mode 3", "Clip"],
        );
        number(page, "Black override", 0., 65535., 0., 1.);
        number(page, "White override", 1., 65535., 65535., 1.);
        check(page, "Half Size · preview only", false);
        page.append(&body("Existing RAW imports retain original provenance and use developed linear RGB16. Auto bright off; canonical source is full resolution. Linear16 may quantize or clip sensor headroom; later float processing cannot restore it."));
        unavailable(page, "Apply / Redevelop RAW", "Source-bound RAW settings validation, cancellable redevelopment and revisioned source replacement are not connected to this screen. Existing imports remain available.");
        let page = &pages[6];
        page.append(&body("Native text/IME editing has priority. The shortcut editor uses the actual action inventory and GTK parsing. Remapping applies only to this window session; no local binding-file persistence is connected."));
        let open = gtk::Button::with_label("Open shortcut editor…");
        let weak = Rc::downgrade(self);
        open.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.shortcuts_dialog();
            }
        });
        page.append(&open);
        let page = &pages[7];
        page.append(&body("Native save remains explicit and receipt based. Recovery scheduler is unavailable: the design targets 2 s idle / 30 s continuous and checkpoints every 100 records / 5 min, but no background autosave job is running here."));
        entry(
            page,
            "Recovery location · unknown until service discovery",
            "",
        )
        .set_editable(false);
        page.append(&body(
            "Recovery status: not scanned. No safety time or durable recovery claim is available.",
        ));
        let recovery = gtk::Button::with_label("Inspect recovery…");
        let weak = Rc::downgrade(self);
        recovery.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.recovery_dialog();
            }
        });
        page.append(&recovery);
        let feedback = body("");
        content.append(&feedback);
        let s = stack.downgrade();
        search.connect_search_changed(move |search| {
            let query = search.text().to_lowercase();
            let matches = pages
                .iter()
                .enumerate()
                .filter(|(at, page)| {
                    format!("{} {}", labels[*at], widget_text(page.upcast_ref()))
                        .to_lowercase()
                        .contains(&query)
                })
                .map(|(at, _)| at)
                .collect::<Vec<_>>();
            if let (Some(s), Some(at)) = (s.upgrade(), matches.first()) {
                s.set_visible_child_name(labels[*at]);
            }
            feedback.set_text(&if query.is_empty() {
                String::new()
            } else {
                format!(
                    "{} matching categories · showing the first; use Categories to browse.",
                    matches.len()
                )
            });
        });
        dialog.present();
    }
}
fn widget_text(widget: &gtk::Widget) -> String {
    let mut text = widget
        .downcast_ref::<gtk::Label>()
        .map_or_else(String::new, |l| l.text().to_string());
    let mut child = widget.first_child();
    while let Some(w) = child {
        text.push_str(&widget_text(&w));
        text.push(' ');
        child = w.next_sibling();
    }
    text
}
