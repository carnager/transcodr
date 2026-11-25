//! Dialogs: log viewer, quality comparison, OCR test, save preset, about.

use super::App;
use super::util::*;
use crate::model::*;
use crate::proc::Cancel;
use adw::prelude::*;
use gtk::{cairo, gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub fn about(app: &Rc<App>) {
    let caps = &app.caps;
    let encoders: Vec<&str> = caps.encoders.iter().filter(|(_, v)| **v).map(|(k, _)| k.as_str()).collect();
    let tools: Vec<&str> = caps.tools.iter().filter(|(_, v)| **v).map(|(k, _)| k.as_str()).collect();
    let d = adw::AboutDialog::builder()
        .application_name("Transcodr")
        .application_icon("video-x-generic")
        .version(env!("CARGO_PKG_VERSION"))
        .comments("Get movies and shows into shape for your library.")
        .debug_info(format!(
            "ffmpeg {}\nVAAPI device: {}\nlibvmaf: {}\nzscale: {}\nEncoders: {}\nTools: {}",
            caps.ffmpeg_version,
            caps.vaapi_device.as_deref().unwrap_or("none"),
            caps.has_libvmaf,
            caps.has_zscale,
            encoders.join(", "),
            tools.join(", ")
        ))
        .build();
    d.present(Some(&app.window));
}

pub fn log(app: &Rc<App>, id: u64) {
    let (title, text) = {
        let st = app.state.borrow();
        let Some(j) = st.job(id) else { return };
        (j.media.file_name.clone(), j.log.join("\n"))
    };
    let view = gtk::TextView::builder().editable(false).monospace(true).wrap_mode(gtk::WrapMode::WordChar).css_classes(["log"]).top_margin(12).bottom_margin(12).left_margin(12).right_margin(12).build();
    view.buffer().set_text(if text.is_empty() { "Nothing logged yet." } else { &text });
    let scroller = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
    let header = adw::HeaderBar::new();
    let copy = gtk::Button::builder().icon_name("edit-copy-symbolic").tooltip_text("Copy log").build();
    let v2 = view.clone();
    let win = app.window.clone();
    copy.connect_clicked(move |_| {
        let b = v2.buffer();
        win.clipboard().set_text(&b.text(&b.start_iter(), &b.end_iter(), false));
    });
    header.pack_start(&copy);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&scroller));
    let dlg = adw::Dialog::builder().title(format!("Log — {title}")).content_width(820).content_height(560).child(&tv).build();
    *app.detail.log_view.borrow_mut() = Some((id, view.clone()));
    let me = Rc::downgrade(app);
    dlg.connect_closed(move |_| {
        if let Some(a) = me.upgrade() {
            a.detail.log_view.borrow_mut().take();
        }
    });
    dlg.present(Some(&app.window));
    glib::idle_add_local_once(move || {
        let b = view.buffer();
        let mark = b.create_mark(None, &b.end_iter(), false);
        view.scroll_mark_onscreen(&mark);
    });
}

pub fn save_preset_as(app: &Rc<App>) {
    let Some(cfg) = app.state.borrow().selected_job().map(|j| j.settings.config.clone()) else { return };
    let dlg = adw::AlertDialog::new(Some("Save Preset"), Some("Saves the current file's settings as a new preset."));
    let entry = gtk::Entry::builder().placeholder_text("Preset name").activates_default(true).build();
    dlg.set_extra_child(Some(&entry));
    dlg.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    dlg.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dlg.set_default_response(Some("save"));
    dlg.set_response_enabled("save", false);
    let d2 = dlg.clone();
    entry.connect_changed(move |e| d2.set_response_enabled("save", !e.text().trim().is_empty()));
    let me = Rc::downgrade(app);
    dlg.connect_response(Some("save"), move |_, _| {
        let Some(a) = me.upgrade() else { return };
        let name = entry.text().to_string();
        let res = a.state.borrow_mut().presets.create(&name, cfg.clone());
        match res {
            Ok(id) => {
                if let Some(j) = a.state.borrow_mut().selected_job_mut() {
                    j.settings.preset_id = id;
                }
                a.show_detail();
                a.toast(&format!("Saved preset “{name}”"));
            }
            Err(e) => a.toast(&format!("Couldn't save preset: {e:#}")),
        }
    });
    dlg.present(Some(&app.window));
}

// ---------------------------------------------------------------------------
// Busy page used by long-running dialogs
// ---------------------------------------------------------------------------

fn busy_page(text: &str) -> (gtk::Box, gtk::Label, gtk::Button) {
    let spinner = adw::Spinner::builder().width_request(48).height_request(48).build();
    let label = gtk::Label::builder().label(text).wrap(true).justify(gtk::Justification::Center).css_classes(["dim-label"]).build();
    let cancel = gtk::Button::builder().label("Cancel").halign(gtk::Align::Center).css_classes(["pill"]).build();
    let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).valign(gtk::Align::Center).margin_top(48).margin_bottom(48).margin_start(24).margin_end(24).build();
    b.append(&spinner);
    b.append(&label);
    b.append(&cancel);
    (b, label, cancel)
}

fn error_page(msg: &str) -> adw::StatusPage {
    adw::StatusPage::builder().icon_name("dialog-error-symbolic").title("Something Went Wrong").description(markup_escape(msg)).build()
}

// ---------------------------------------------------------------------------
// Quality comparison
// ---------------------------------------------------------------------------

/// Load an image file as a cairo surface (via GdkTexture, no PNG feature needed).
fn surface_from_file(path: &std::path::Path) -> Option<cairo::ImageSurface> {
    let tex = gdk::Texture::from_filename(path).ok()?;
    let (w, h) = (tex.width(), tex.height());
    let stride = cairo::Format::ARgb32.stride_for_width(w as u32).ok()?;
    let mut data = vec![0u8; (stride * h) as usize];
    let mut dl = gdk::TextureDownloader::new(&tex);
    dl.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
    let (bytes, src_stride) = dl.download_bytes();
    for y in 0..h as usize {
        let s = &bytes[y * src_stride..y * src_stride + w as usize * 4];
        data[y * stride as usize..y * stride as usize + w as usize * 4].copy_from_slice(s);
    }
    cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, w, h, stride).ok()
}

pub fn compare(app: &Rc<App>) {
    let job = app.state.borrow().selected_job().map(|j| (j.media.clone(), j.settings.clone()));
    let Some((media, settings)) = job else { return };
    let at = app.detail_scrub_value();
    let caps = app.caps.clone();

    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    let (busy, label, cancel_btn) = busy_page("Preparing…");
    stack.add_named(&busy, Some("busy"));
    let header = adw::HeaderBar::new();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&stack));
    let dlg = adw::Dialog::builder().title("Compare Quality").content_width(1000).content_height(700).child(&tv).build();

    let cancel = Cancel::new();
    let c2 = cancel.clone();
    cancel_btn.connect_clicked(move |_| c2.cancel());
    let c3 = cancel.clone();
    let work_dir: Rc<RefCell<Option<std::path::PathBuf>>> = Rc::new(RefCell::new(None));
    let wd = work_dir.clone();
    dlg.connect_closed(move |_| {
        c3.cancel();
        if let Some(d) = wd.borrow_mut().take() {
            let _ = std::fs::remove_dir_all(d);
        }
    });
    dlg.present(Some(&app.window));

    let stack2 = stack.clone();
    let header2 = header.clone();
    spawn_streaming(
        move |emit: &dyn Fn(String)| crate::preview::compare(&media, &settings, &caps, at, 4.0, &cancel, &mut |m| emit(m.to_string())),
        move |m| label.set_label(&m),
        move |res| match res {
            Ok(c) => {
                *work_dir.borrow_mut() = Some(c.work_dir.clone());
                let page = compare_result(&c, &header2);
                stack2.add_named(&page, Some("result"));
                stack2.set_visible_child_name("result");
            }
            Err(e) if crate::proc::is_cancelled(&e) => {}
            Err(e) => {
                stack2.add_named(&error_page(&format!("{e:#}")), Some("error"));
                stack2.set_visible_child_name("error");
            }
        },
    );
}

fn compare_result(c: &crate::preview::Comparison, header: &adw::HeaderBar) -> gtk::Widget {
    let before = surface_from_file(&c.before_png);
    let after = surface_from_file(&c.after_png);
    let split = Rc::new(Cell::new(0.5f64));
    let area = gtk::DrawingArea::builder().hexpand(true).vexpand(true).build();
    let (b2, a2, s2) = (before.clone(), after.clone(), split.clone());
    area.set_draw_func(move |_, cr, w, h| {
        let (Some(b), Some(a)) = (&b2, &a2) else { return };
        let (iw, ih) = (b.width() as f64, b.height() as f64);
        let scale = (w as f64 / iw).min(h as f64 / ih);
        let (dw, dh) = (iw * scale, ih * scale);
        let (ox, oy) = ((w as f64 - dw) / 2.0, (h as f64 - dh) / 2.0);
        let sx = ox + dw * s2.get();
        for (surf, x0, x1) in [(b, ox, sx), (a, sx, ox + dw)] {
            cr.save().ok();
            cr.rectangle(x0, oy, (x1 - x0).max(0.0), dh);
            cr.clip();
            cr.translate(ox, oy);
            cr.scale(scale, scale);
            let _ = cr.set_source_surface(surf, 0.0, 0.0);
            cr.source().set_filter(cairo::Filter::Good);
            let _ = cr.paint();
            cr.restore().ok();
        }
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
        cr.set_line_width(2.0);
        cr.move_to(sx, oy);
        cr.line_to(sx, oy + dh);
        let _ = cr.stroke();
        cr.arc(sx, oy + dh / 2.0, 10.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    });
    let drag = gtk::GestureDrag::new();
    let (s3, ar) = (split.clone(), area.clone());
    let start_x = Rc::new(Cell::new(0.0));
    let sx2 = start_x.clone();
    drag.connect_drag_begin(move |_, x, _| {
        sx2.set(x);
        s3.set((x / ar.width().max(1) as f64).clamp(0.0, 1.0));
        ar.queue_draw();
    });
    let (s4, ar2) = (split.clone(), area.clone());
    drag.connect_drag_update(move |_, dx, _| {
        s4.set(((start_x.get() + dx) / ar2.width().max(1) as f64).clamp(0.0, 1.0));
        ar2.queue_draw();
    });
    area.add_controller(drag);
    area.set_cursor_from_name(Some("col-resize"));

    let labels = gtk::CenterBox::new();
    labels.set_start_widget(Some(&gtk::Label::builder().label("Source").css_classes(["caption", "dim-label"]).build()));
    labels.set_end_widget(Some(&gtk::Label::builder().label("Encoded").css_classes(["caption", "dim-label"]).build()));

    let video = gtk::Video::for_filename(Some(&c.clip));
    video.set_loop(true);
    video.set_autoplay(true);
    let views = adw::ViewStack::new();
    let split_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
    split_box.append(&area);
    split_box.append(&labels);
    views.add_titled(&split_box, Some("split"), "Side by Side");
    views.add_titled(&video, Some("clip"), "Play Encoded Clip");
    let sw = adw::InlineViewSwitcher::builder().stack(&views).build();
    header.set_title_widget(Some(&sw));
    views.connect_visible_child_name_notify(glib::clone!(#[weak] video, move |v| {
        if let Some(stream) = video.media_stream() {
            if v.visible_child_name().as_deref() == Some("clip") {
                stream.play();
            } else {
                stream.pause();
            }
        }
    }));

    let stats = gtk::Box::builder().spacing(24).halign(gtk::Align::Center).margin_top(8).margin_bottom(12).build();
    let stat = |value: String, caption: &str, tip: &str| {
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).tooltip_text(tip).build();
        b.append(&gtk::Label::builder().label(value).css_classes(["title-3", "numeric"]).build());
        b.append(&gtk::Label::builder().label(caption).css_classes(["caption", "dim-label"]).build());
        b
    };
    let vmaf_text = c.vmaf.map(|v| format!("{v:.1}")).unwrap_or_else(|| "–".into());
    let vmaf_hint = match c.vmaf {
        Some(v) if v >= 95.0 => "visually lossless",
        Some(v) if v >= 90.0 => "excellent",
        Some(v) if v >= 80.0 => "good",
        Some(_) => "visible loss",
        None => "libvmaf not available",
    };
    stats.append(&stat(vmaf_text, &format!("VMAF · {vmaf_hint}"), "0–100, how close the encode looks to the source; 93+ is usually indistinguishable"));
    stats.append(&stat(c.ssim.map(|v| format!("{v:.4}")).unwrap_or_else(|| "–".into()), "SSIM", "Structural similarity, 1.0 = identical"));
    let pct = (1.0 - c.projected_video_bytes as f64 / c.source_video_bytes.max(1) as f64) * 100.0;
    stats.append(&stat(format!("~{}", format_bytes(c.projected_video_bytes)), &format!("video size ({}{:.0}%)", if pct >= 0.0 { "−" } else { "+" }, pct.abs()), "Projected from this sample; scenes vary, so treat it as a rough guide"));
    stats.append(&stat(format!("{:.1}×", c.duration / c.encode_secs.max(0.01)), "encode speed", "Realtime factor for this sample"));

    let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).margin_start(12).margin_end(12).build();
    root.append(&views);
    root.append(&stats);
    views.set_vexpand(true);
    root.upcast()
}

// ---------------------------------------------------------------------------
// OCR test
// ---------------------------------------------------------------------------

pub fn ocr_test(app: &Rc<App>, stream: SubtitleStream) {
    let job = app.state.borrow().selected_job().map(|j| (j.media.path.clone(), j.settings.config.subtitles.ocr.clone()));
    let Some((path, opts)) = job else { return };
    if !app.caps.has_ocr_engine(opts.engine) {
        app.toast(&format!("{} isn't installed", opts.engine.label()));
        return;
    }
    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    let (busy, label, cancel_btn) = busy_page(&format!("Extracting subtitles and asking {}…", opts.engine.label()));
    stack.add_named(&busy, Some("busy"));
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    tv.set_content(Some(&stack));
    let dlg = adw::Dialog::builder().title(format!("Test OCR — {} {}", lang_name(&stream.language), stream.codec)).content_width(980).content_height(680).child(&tv).build();
    let cancel = Cancel::new();
    let c2 = cancel.clone();
    cancel_btn.connect_clicked(move |_| c2.cancel());
    let c3 = cancel.clone();
    let work_dir: Rc<RefCell<Option<std::path::PathBuf>>> = Rc::new(RefCell::new(None));
    let wd = work_dir.clone();
    dlg.connect_closed(move |_| {
        c3.cancel();
        if let Some(d) = wd.borrow_mut().take() {
            let _ = std::fs::remove_dir_all(d);
        }
    });
    dlg.present(Some(&app.window));

    let batch = opts.batch_size.clamp(4, 25);
    spawn_streaming(
        move |emit: &dyn Fn(String)| crate::ocr::preview(std::path::Path::new(&path), &stream, &opts, batch, &cancel, &mut |m| emit(m.to_string())),
        move |m| label.set_label(&m),
        move |res| match res {
            Ok(p) => {
                *work_dir.borrow_mut() = Some(p.work_dir.clone());
                let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::ScaleDown).can_shrink(true).valign(gtk::Align::Start).build();
                pic.set_filename(Some(&p.sheet));
                let left = gtk::ScrolledWindow::builder().child(&pic).hexpand(true).build();
                let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).valign(gtk::Align::Start).build();
                for c in &p.cues {
                    let r = adw::ActionRow::builder()
                        .title(markup_escape(if c.text.trim().is_empty() { "(nothing read)" } else { &c.text }))
                        .title_lines(4)
                        .subtitle(format!("#{:03} · {}", c.id, format_duration(c.start_ms as f64 / 1000.0)))
                        .build();
                    if c.text.trim().is_empty() {
                        r.add_css_class("error");
                    }
                    list.append(&r);
                }
                let right_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_start(12).margin_end(12).margin_top(12).margin_bottom(12).build();
                if let Some(n) = &p.notice {
                    right_box.append(&gtk::Label::builder().label(n).wrap(true).xalign(0.0).css_classes(["warning"]).build());
                }
                right_box.append(&list);
                let right = gtk::ScrolledWindow::builder().child(&right_box).hexpand(true).build();
                let paned = gtk::Paned::builder().start_child(&left).end_child(&right).position(470).build();
                stack.add_named(&paned, Some("result"));
                stack.set_visible_child_name("result");
            }
            Err(e) if crate::proc::is_cancelled(&e) => {}
            Err(e) => {
                stack.add_named(&error_page(&format!("{e:#}")), Some("error"));
                stack.set_visible_child_name("error");
            }
        },
    );
}

impl App {
    pub fn detail_scrub_value(&self) -> f64 {
        self.detail.scrub_value()
    }
}
