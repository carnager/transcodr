//! The right-hand job pane: overview (preview, trim, analysis, checks) and settings tabs.

use super::util::*;
use super::{App, dialogs};
use crate::analyze::Verdict;
use crate::caps::Caps;
use crate::model::*;
use crate::plan;
use crate::proc::Cancel;
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

pub struct TrackRow {
    pub index: u32,
    pub choice: Choice,
}

pub struct Detail {
    pub page: adw::NavigationPage,
    pub stack: adw::ViewStack,
    content_stack: gtk::Stack,
    title: adw::WindowTitle,
    banner: adw::Banner,
    preset_dd: gtk::DropDown,
    preset_ids: RefCell<Vec<String>>,
    settings_pages: Vec<gtk::Widget>,

    // overview
    picture: gtk::Picture,
    overlay_area: gtk::DrawingArea,
    overlay_info: RefCell<Option<(u32, u32, Option<CropRect>, Option<(f64, f64)>)>>,
    scrub: gtk::Scale,
    scrub_label: gtk::Label,
    trim_label: gtk::Label,
    trim_clear: gtk::Button,
    progress_group: adw::PreferencesGroup,
    progress_bar: gtk::ProgressBar,
    progress_label: gtk::Label,
    progress_actions: gtk::Box,
    analysis_group: adw::PreferencesGroup,
    analysis_rows: RefCell<Vec<gtk::Widget>>,
    pub analysis_status: gtk::Label,
    analysis_apply: gtk::Button,
    analysis_rerun: gtk::Button,
    checks_group: adw::PreferencesGroup,
    check_rows: RefCell<Vec<gtk::Widget>>,
    out_row: adw::ActionRow,
    summary_group: adw::PreferencesGroup,
    size_row: adw::ActionRow,
    compare_btn: gtk::Button,
    frame_gen: Cell<u64>,
    frame_busy: Cell<bool>,
    frame_pending: Cell<Option<f64>>,
    frame_debounce: RefCell<Option<glib::SourceId>>,

    // video
    v_codec: Choice,
    v_tier: adw::ToggleGroup,
    tier_row: adw::ActionRow,
    set_in: gtk::Button,
    set_out: gtk::Button,
    v_crf: adw::SpinRow,
    v_rc: Choice,
    v_bitrate: adw::SpinRow,
    v_target: adw::SpinRow,
    v_speed: Choice,
    v_res: Choice,
    v_ten: adw::SwitchRow,
    v_hdr: Choice,
    v_tune: Choice,
    v_fps: Choice,
    f_autocrop: adw::SwitchRow,
    f_deint: Choice,
    f_denoise: Choice,

    // audio
    a_langs: adw::EntryRow,
    a_policy: Choice,
    a_codec: Choice,
    a_stereo: adw::SpinRow,
    a_surround: adw::SpinRow,
    a_downmix: adw::SwitchRow,
    a_tracks_group: adw::PreferencesGroup,
    a_tracks: RefCell<Vec<TrackRow>>,

    // subtitles
    s_langs: adw::EntryRow,
    s_forced: adw::SwitchRow,
    s_policy: Choice,
    s_ocr: adw::SwitchRow,
    s_engine: Choice,
    s_model: adw::EntryRow,
    s_keep_fail: adw::SwitchRow,
    s_parallel: adw::SpinRow,
    s_tracks_group: adw::PreferencesGroup,
    s_tracks: RefCell<Vec<TrackRow>>,

    // output
    o_container: Choice,
    o_dir: adw::ActionRow,
    o_template: adw::EntryRow,
    o_chapters: adw::SwitchRow,
    o_metadata: adw::SwitchRow,
    o_overwrite: adw::SwitchRow,
    o_extra: adw::EntryRow,
    o_command: gtk::TextView,

    syncing: Cell<bool>,
    pub log_view: RefCell<Option<(u64, gtk::TextView)>>,
}

const VIDEO_CODECS: &[(&str, &str)] = &[
    ("libx265", "HEVC · x265"),
    ("libsvtav1", "AV1 · SVT-AV1"),
    ("libx264", "H.264 · x264"),
    ("hevc_vaapi", "HEVC · GPU (VAAPI)"),
    ("av1_vaapi", "AV1 · GPU (VAAPI)"),
    ("h264_vaapi", "H.264 · GPU (VAAPI)"),
    ("hevc_nvenc", "HEVC · NVENC"),
    ("h264_nvenc", "H.264 · NVENC"),
    ("copy", "Copy (no re-encode)"),
];

fn page_with(groups: &[&adw::PreferencesGroup]) -> adw::PreferencesPage {
    let p = adw::PreferencesPage::new();
    for g in groups {
        p.add(*g);
    }
    p
}

impl Detail {
    pub fn build(caps: &Caps) -> Self {
        let title = adw::WindowTitle::new("Transcodr", "");
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));
        let preset_dd = gtk::DropDown::builder().tooltip_text("Preset").build();
        let job_menu = gio::Menu::new();
        let p = gio::Menu::new();
        p.append(Some("Save as New Preset…"), Some("win.preset-save-as"));
        p.append(Some("Update Preset"), Some("win.preset-update"));
        p.append(Some("Delete Preset"), Some("win.preset-delete"));
        job_menu.append_section(None, &p);
        let j = gio::Menu::new();
        j.append(Some("Apply Settings to All Ready Files"), Some("win.apply-all"));
        j.append(Some("Show Log"), Some("win.show-log"));
        j.append(Some("Remove Selected from Queue"), Some("win.remove-selected"));
        job_menu.append_section(None, &j);
        header.pack_end(&gtk::MenuButton::builder().icon_name("view-more-symbolic").menu_model(&job_menu).tooltip_text("File & Preset").build());
        header.pack_end(&preset_dd);

        // ---------------- Overview ----------------
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).height_request(240).vexpand(true).css_classes(["preview"]).build();
        let overlay_area = gtk::DrawingArea::builder().can_target(false).build();
        let overlay = gtk::Overlay::builder().child(&picture).build();
        overlay.add_overlay(&overlay_area);
        let preview_frame = gtk::Frame::builder().child(&overlay).css_classes(["preview-frame"]).build();

        let scrub = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        scrub.set_draw_value(false);
        scrub.set_hexpand(true);
        let scrub_label = gtk::Label::builder().css_classes(["numeric", "dim-label"]).width_chars(8).build();
        let set_in = gtk::Button::builder().label("Set In").tooltip_text("Start the encode here").css_classes(["flat"]).build();
        let set_out = gtk::Button::builder().label("Set Out").tooltip_text("End the encode here").css_classes(["flat"]).build();
        let trim_clear = gtk::Button::builder().label("Clear").tooltip_text("Encode the whole file").css_classes(["flat"]).build();
        let trim_label = gtk::Label::builder().css_classes(["dim-label", "caption"]).build();
        let scrub_box = gtk::Box::builder().spacing(6).build();
        scrub_box.append(&scrub_label);
        scrub_box.append(&scrub);
        let trim_box = gtk::Box::builder().spacing(6).build();
        trim_box.append(&set_in);
        trim_box.append(&set_out);
        trim_box.append(&trim_clear);
        trim_box.append(&gtk::Box::builder().hexpand(true).build());
        trim_box.append(&trim_label);
        let preview_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        preview_box.append(&preview_frame);
        preview_box.append(&scrub_box);
        preview_box.append(&trim_box);
        let preview_group = group("", "");
        preview_group.add(&preview_box);

        let progress_group = group("Progress", "");
        let progress_bar = gtk::ProgressBar::builder().margin_top(6).build();
        let progress_label = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["dim-label"]).selectable(true).build();
        let progress_actions = gtk::Box::builder().spacing(6).halign(gtk::Align::End).build();
        let pv = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
        pv.append(&progress_bar);
        pv.append(&progress_label);
        pv.append(&progress_actions);
        progress_group.add(&pv);

        let analysis_group = group("Analysis", "");
        let analysis_status = gtk::Label::builder().css_classes(["dim-label"]).xalign(0.0).wrap(true).build();
        let analysis_apply = gtk::Button::builder().label("Use Suggestion").css_classes(["suggested-action"]).valign(gtk::Align::Center).build();
        let analysis_rerun = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text("Analyze again").css_classes(["flat"]).valign(gtk::Align::Center).build();
        let hdr = gtk::Box::builder().spacing(6).build();
        hdr.append(&analysis_rerun);
        hdr.append(&analysis_apply);
        analysis_group.set_header_suffix(Some(&hdr));
        analysis_group.add(&analysis_status);

        let checks_group = group("Checks", "");
        let summary_group = group("Result", "");
        let out_row = adw::ActionRow::builder().title("Output file").subtitle_selectable(true).build();
        out_row.add_css_class("property");
        let size_row = adw::ActionRow::builder().title("Estimated size").build();
        size_row.add_css_class("property");
        let compare_btn = gtk::Button::builder().label("Compare Quality…").tooltip_text("Encode a short sample and compare it with the source").valign(gtk::Align::Center).build();
        size_row.add_suffix(&compare_btn);
        summary_group.add(&out_row);
        summary_group.add(&size_row);

        let overview = page_with(&[&preview_group, &progress_group, &summary_group, &checks_group, &analysis_group]);

        // ---------------- Video ----------------
        let codecs: Vec<(&str, &str)> = VIDEO_CODECS.iter().copied().filter(|(c, _)| *c == "copy" || caps.has_encoder(c)).collect();
        let v_codec = Choice::new("Codec", &codecs);
        let v_tier = adw::ToggleGroup::builder().valign(gtk::Align::Center).build();
        for (n, l) in [("fast", "Fast"), ("balanced", "Balanced"), ("quality", "Quality"), ("archival", "Archival")] {
            v_tier.add(adw::Toggle::builder().name(n).label(l).build());
        }
        let tier_row = adw::ActionRow::builder().title("Speed / quality").build();
        tier_row.add_suffix(&v_tier);
        let v_crf = spin_row("Quality (CRF)", 0.0, 63.0, 1.0);
        v_crf.set_subtitle("Lower is better quality and bigger files");
        let v_rc = Choice::new("Rate control", &[("crf", "Constant quality"), ("bitrate", "Average bitrate"), ("target_size", "Target file size")]);
        let v_bitrate = spin_row("Bitrate (kb/s)", 200.0, 100_000.0, 100.0);
        let v_target = spin_row("Target size (MB)", 50.0, 200_000.0, 50.0);
        let v_speed = Choice::new("Encoder speed", &[("medium", "medium")]);
        let v_res = Choice::new("Maximum resolution", &[("original", "Original"), ("2160p", "4K · 3840×2160"), ("1440p", "1440p · 2560×1440"), ("1080p", "1080p · 1920×1080"), ("720p", "720p · 1280×720"), ("480p", "480p · 854×480")])
            .subtitle("Fits the picture inside the box, keeping its shape");
        let v_ten = switch_row("10-bit", "Less banding at the same size");
        let v_hdr = Choice::new("HDR", &[("preserve", "Keep HDR"), ("tonemap_sdr", "Convert to SDR")]);
        let v_tune = Choice::new("Tune", &[("none", "None"), ("film", "Film (x264)"), ("animation", "Animation"), ("grain", "Film grain")]);
        let v_fps = Choice::new("Frame rate", &[("source", "Same as source"), ("23.976", "23.976"), ("24", "24"), ("25", "25"), ("29.97", "29.97"), ("30", "30"), ("60", "60")]);
        let g_codec = group("Encoder", "");
        for r in [v_codec.row.upcast_ref::<gtk::Widget>(), tier_row.upcast_ref(), v_rc.row.upcast_ref(), v_crf.upcast_ref(), v_bitrate.upcast_ref(), v_target.upcast_ref(), v_speed.row.upcast_ref()] {
            g_codec.add(r);
        }
        let g_pic = group("Picture", "");
        for r in [v_res.row.upcast_ref::<gtk::Widget>(), v_ten.upcast_ref(), v_hdr.row.upcast_ref(), v_tune.row.upcast_ref(), v_fps.row.upcast_ref()] {
            g_pic.add(r);
        }
        let f_autocrop = switch_row("Remove black bars", "Uses the crop found by the analysis");
        let f_deint = Choice::new("Deinterlace", &[("auto", "Automatic"), ("on", "Always"), ("off", "Never")]);
        let f_denoise = Choice::new("Denoise", &[("off", "Off"), ("light", "Light"), ("medium", "Medium")]);
        let g_filters = group("Filters", "");
        g_filters.add(&f_autocrop);
        g_filters.add(&f_deint.row);
        g_filters.add(&f_denoise.row);
        let video = page_with(&[&g_codec, &g_pic, &g_filters]);

        // ---------------- Audio ----------------
        let a_langs = adw::EntryRow::builder().title("Languages to keep (e.g. deu, eng)").show_apply_button(true).build();
        let a_policy = Choice::new("Re-encode", &[("smart_compact", "Only large or incompatible tracks"), ("copy_all", "Never (copy everything)"), ("transcode_all", "Every track")]);
        let a_codec = Choice::new("Audio codec", &[("libopus", "Opus"), ("aac", "AAC"), ("ac3", "AC-3"), ("flac", "FLAC (lossless)")]);
        let a_stereo = spin_row("Stereo bitrate (kb/s)", 48.0, 512.0, 16.0);
        let a_surround = spin_row("Surround bitrate (kb/s)", 96.0, 1024.0, 32.0);
        let a_downmix = switch_row("Downmix surround to stereo", "");
        let g_arules = group("Rules", "");
        for r in [a_langs.upcast_ref::<gtk::Widget>(), a_policy.row.upcast_ref(), a_codec.row.upcast_ref(), a_stereo.upcast_ref(), a_surround.upcast_ref(), a_downmix.upcast_ref()] {
            g_arules.add(r);
        }
        let a_tracks_group = group("Tracks", "");
        let audio = page_with(&[&a_tracks_group, &g_arules]);

        // ---------------- Subtitles ----------------
        let s_langs = adw::EntryRow::builder().title("Languages to keep (e.g. deu, eng)").show_apply_button(true).build();
        let s_forced = switch_row("Keep forced subtitles in any language", "");
        let s_policy = Choice::new("Handling", &[("smart_text", "Keep as text"), ("copy_all", "Copy as-is"), ("drop_all", "Drop all")]);
        let s_ocr = switch_row("Convert picture subtitles to text", "PGS / VobSub / DVB → SRT via OCR");
        let engines: Vec<(&str, &str)> = OcrEngine::ALL.iter().map(|e| (e.id(), e.label())).collect();
        let s_engine = Choice::new("OCR engine", &engines);
        let s_model = adw::EntryRow::builder().title("Model (optional)").show_apply_button(true).build();
        let s_keep_fail = switch_row("Keep the picture subtitle if OCR fails", "MKV only");
        let s_parallel = spin_row("Parallel requests", 1.0, 8.0, 1.0);
        s_parallel.set_subtitle("Batches sent to the OCR engine at once. Lower it if you hit rate limits.");
        let g_srules = group("Rules", "");
        for r in [s_langs.upcast_ref::<gtk::Widget>(), s_forced.upcast_ref(), s_policy.row.upcast_ref()] {
            g_srules.add(r);
        }
        let g_ocr = group("OCR", "");
        for r in [s_ocr.upcast_ref::<gtk::Widget>(), s_engine.row.upcast_ref(), s_model.upcast_ref(), s_parallel.upcast_ref(), s_keep_fail.upcast_ref()] {
            g_ocr.add(r);
        }
        let s_tracks_group = group("Tracks", "");
        let subs = page_with(&[&s_tracks_group, &g_srules, &g_ocr]);

        // ---------------- Output ----------------
        let o_container = Choice::new("Container", &[("mkv", "MKV"), ("mp4", "MP4"), ("webm", "WebM")]);
        let o_dir = adw::ActionRow::builder().title("Folder").activatable(true).build();
        let dir_reset = gtk::Button::builder().icon_name("edit-clear-symbolic").tooltip_text("Next to the source file").css_classes(["flat"]).valign(gtk::Align::Center).action_name("win.output-dir-reset").build();
        o_dir.add_suffix(&dir_reset);
        o_dir.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
        o_dir.set_action_name(Some("win.output-dir"));
        let o_template = adw::EntryRow::builder().title("File name — {name} {res} {codec}").show_apply_button(true).build();
        let o_chapters = switch_row("Keep chapters", "");
        let o_metadata = switch_row("Keep metadata", "");
        let o_overwrite = switch_row("Overwrite existing files", "Otherwise a number is appended");
        let o_extra = adw::EntryRow::builder().title("Extra ffmpeg arguments").show_apply_button(true).build();
        let g_out = group("File", "");
        for r in [o_container.row.upcast_ref::<gtk::Widget>(), o_dir.upcast_ref(), o_template.upcast_ref(), o_overwrite.upcast_ref()] {
            g_out.add(r);
        }
        let g_meta = group("Contents", "");
        g_meta.add(&o_chapters);
        g_meta.add(&o_metadata);
        g_meta.add(&o_extra);
        let o_command = gtk::TextView::builder().editable(false).wrap_mode(gtk::WrapMode::WordChar).monospace(true).css_classes(["command"]).top_margin(10).bottom_margin(10).left_margin(10).right_margin(10).build();
        let g_cmd = group("ffmpeg command", "");
        let copy_btn = gtk::Button::builder().icon_name("edit-copy-symbolic").tooltip_text("Copy command").css_classes(["flat"]).action_name("win.copy-command").build();
        g_cmd.set_header_suffix(Some(&copy_btn));
        g_cmd.add(&gtk::Frame::builder().child(&o_command).build());
        let output = page_with(&[&g_out, &g_meta, &g_cmd]);

        // ---------------- Assemble ----------------
        let stack = adw::ViewStack::new();
        stack.add_titled_with_icon(&overview, Some("overview"), "Overview", "view-reveal-symbolic");
        stack.add_titled_with_icon(&video, Some("video"), "Video", "camera-video-symbolic");
        stack.add_titled_with_icon(&audio, Some("audio"), "Audio", "audio-speakers-symbolic");
        stack.add_titled_with_icon(&subs, Some("subs"), "Subtitles", "media-view-subtitles-symbolic");
        stack.add_titled_with_icon(&output, Some("output"), "Output", "document-save-symbolic");
        let switcher = adw::InlineViewSwitcher::builder().stack(&stack).halign(gtk::Align::Center).margin_top(6).margin_bottom(6).margin_start(12).margin_end(12).build();
        switcher.add_css_class("round");
        let banner = adw::Banner::new("");

        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&header);
        tv.add_top_bar(&switcher);
        tv.add_top_bar(&banner);
        tv.set_content(Some(&stack));

        let empty = adw::StatusPage::builder().icon_name("video-x-generic-symbolic").title("Nothing Selected").description("Add a video to see its details and settings").build();
        let empty_tv = adw::ToolbarView::new();
        empty_tv.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        empty_tv.set_content(Some(&empty));
        let content_stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        content_stack.add_named(&empty_tv, Some("empty"));
        content_stack.add_named(&tv, Some("job"));
        let page = adw::NavigationPage::builder().title("Details").child(&content_stack).build();

        Self {
            page,
            stack,
            content_stack,
            title,
            banner,
            preset_dd,
            preset_ids: RefCell::new(Vec::new()),
            settings_pages: vec![video.upcast(), audio.upcast(), subs.upcast(), output.upcast()],
            picture,
            overlay_area,
            overlay_info: RefCell::new(None),
            scrub,
            scrub_label,
            trim_label,
            trim_clear,
            progress_group,
            progress_bar,
            progress_label,
            progress_actions,
            analysis_group,
            analysis_rows: RefCell::new(Vec::new()),
            analysis_status,
            analysis_apply,
            analysis_rerun,
            checks_group,
            check_rows: RefCell::new(Vec::new()),
            out_row,
            summary_group,
            size_row,
            compare_btn,
            frame_gen: Cell::new(0),
            frame_busy: Cell::new(false),
            frame_pending: Cell::new(None),
            frame_debounce: RefCell::new(None),
            v_codec,
            v_tier,
            tier_row,
            set_in,
            set_out,
            v_crf,
            v_rc,
            v_bitrate,
            v_target,
            v_speed,
            v_res,
            v_ten,
            v_hdr,
            v_tune,
            v_fps,
            f_autocrop,
            f_deint,
            f_denoise,
            a_langs,
            a_policy,
            a_codec,
            a_stereo,
            a_surround,
            a_downmix,
            a_tracks_group,
            a_tracks: RefCell::new(Vec::new()),
            s_langs,
            s_forced,
            s_policy,
            s_ocr,
            s_engine,
            s_model,
            s_keep_fail,
            s_parallel,
            s_tracks_group,
            s_tracks: RefCell::new(Vec::new()),
            o_container,
            o_dir,
            o_template,
            o_chapters,
            o_metadata,
            o_overwrite,
            o_extra,
            o_command,
            syncing: Cell::new(false),
            log_view: RefCell::new(None),
        }
    }

    pub fn setup_actions(&self, app: &Rc<App>) {
        let win = &app.window;
        let simple = |name: &str, f: Box<dyn Fn(&Rc<App>)>| {
            let act = gio::SimpleAction::new(name, None);
            let me = Rc::downgrade(app);
            act.connect_activate(move |_, _| {
                if let Some(a) = me.upgrade() {
                    f(&a)
                }
            });
            win.add_action(&act);
        };
        simple("preset-save-as", Box::new(dialogs::save_preset_as));
        simple("preset-update", Box::new(|a| a.preset_update()));
        simple("preset-delete", Box::new(|a| a.preset_delete()));
        simple("apply-all", Box::new(|a| a.apply_to_all()));
        simple("show-log", Box::new(|a| {
            if let Some(id) = a.state.borrow().selected {
                dialogs::log(a, id);
            }
        }));
        simple("remove-selected", Box::new(|a| {
            let ids = { let st = a.state.borrow(); if st.selection.is_empty() { st.selected.into_iter().collect() } else { st.selection.clone() } };
            for id in ids {
                a.remove_job(id);
            }
        }));
        simple("copy-command", Box::new(|a| {
            if let Some(p) = a.current_plan() {
                a.window.clipboard().set_text(&p.command_line());
                a.toast("Command copied");
            }
        }));
        simple("output-dir", Box::new(|a| a.pick_output_dir()));
        simple("output-dir-reset", Box::new(|a| {
            a.set_output_dir(String::new());
        }));

        let job_action = |name: &str, f: Box<dyn Fn(&Rc<App>, u64)>| {
            let act = gio::SimpleAction::new(name, Some(glib::VariantTy::UINT64));
            let me = Rc::downgrade(app);
            act.connect_activate(move |_, p| {
                if let (Some(a), Some(id)) = (me.upgrade(), p.and_then(|p| p.get::<u64>())) {
                    f(&a, id)
                }
            });
            win.add_action(&act);
        };
        job_action("job-retry", Box::new(|a, id| a.retry_job(id)));
        job_action("job-log", Box::new(dialogs::log));
        job_action("job-remove", Box::new(|a, id| a.remove_job(id)));
        job_action("job-open", Box::new(|a, id| a.open_output_folder(id)));
    }

    pub fn append_log_if_open(&self, id: u64, st: &super::State) {
        let lv = self.log_view.borrow();
        let Some((lid, view)) = lv.as_ref() else { return };
        if *lid != id {
            return;
        }
        if let Some(line) = st.job(id).and_then(|j| j.log.last()) {
            let buf = view.buffer();
            let mut end = buf.end_iter();
            buf.insert(&mut end, &format!("{line}\n"));
            if buf.line_count() > super::MAX_LOG_LINES as i32 {
                let mut s = buf.start_iter();
                let mut e = buf.iter_at_line(buf.line_count() - super::MAX_LOG_LINES as i32).unwrap_or(buf.start_iter());
                buf.delete(&mut s, &mut e);
            }
            let mark = buf.create_mark(None, &buf.end_iter(), false);
            view.scroll_mark_onscreen(&mark);
            buf.delete_mark(&mark);
        }
    }
}

// ---------------------------------------------------------------------------
// Wiring and syncing (App methods that deal with the detail pane)
// ---------------------------------------------------------------------------

impl App {
    /// Apply a settings change to every selected, still-editable file, then re-plan.
    /// Only the field the closure touches changes, so other per-file differences survive.
    pub fn edit_config(self: &Rc<Self>, f: impl Fn(&mut EncodingConfig)) {
        if self.detail.syncing.get() {
            return;
        }
        let ids = {
            let mut st = self.state.borrow_mut();
            let ids = st.editable_selection();
            for id in &ids {
                if let Some(j) = st.job_mut(*id) {
                    f(&mut j.settings.config);
                }
            }
            ids
        };
        for id in ids {
            self.refresh_row(id);
        }
        self.refresh_plan();
    }

    /// Per-file changes (trim, individual tracks): only the file being shown.
    fn edit_job(self: &Rc<Self>, f: impl FnOnce(&mut JobSettings)) {
        if self.detail.syncing.get() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            let Some(j) = st.selected_job_mut() else { return };
            if j.status.is_active() || j.status == JobStatus::Done {
                return;
            }
            f(&mut j.settings);
        }
        self.refresh_plan();
    }

    pub fn wire_detail(self: &Rc<Self>) {
        let d = &self.detail;
        macro_rules! on_choice {
            ($choice:expr, |$c:ident, $v:ident| $body:expr) => {{
                let me = Rc::downgrade(self);
                $choice.on_change(move |$v| {
                    if let Some(a) = me.upgrade() {
                        a.edit_config(|$c| {
                            #[allow(clippy::redundant_clone)]
                            let $v = $v.clone();
                            $body
                        });
                    }
                });
            }};
        }
        macro_rules! on_switch {
            ($row:expr, |$c:ident, $v:ident| $body:expr) => {{
                let me = Rc::downgrade(self);
                $row.connect_active_notify(move |r| {
                    let $v = r.is_active();
                    if let Some(a) = me.upgrade() {
                        a.edit_config(|$c| {
                            #[allow(clippy::redundant_clone)]
                            let $v = $v.clone();
                            $body
                        });
                    }
                });
            }};
        }
        macro_rules! on_spin {
            ($row:expr, |$c:ident, $v:ident| $body:expr) => {{
                let me = Rc::downgrade(self);
                $row.connect_value_notify(move |r| {
                    let $v = r.value() as u32;
                    if let Some(a) = me.upgrade() {
                        a.edit_config(|$c| {
                            #[allow(clippy::redundant_clone)]
                            let $v = $v.clone();
                            $body
                        });
                    }
                });
            }};
        }
        macro_rules! on_apply {
            ($row:expr, |$c:ident, $v:ident| $body:expr) => {{
                let me = Rc::downgrade(self);
                $row.connect_apply(move |r| {
                    let $v = r.text().to_string();
                    if let Some(a) = me.upgrade() {
                        a.edit_config(|$c| {
                            #[allow(clippy::redundant_clone)]
                            let $v = $v.clone();
                            $body
                        });
                    }
                });
            }};
        }

        // Preset dropdown
        let me = Rc::downgrade(self);
        d.preset_dd.connect_selected_notify(move |dd| {
            let Some(a) = me.upgrade() else { return };
            if a.detail.syncing.get() {
                return;
            }
            let id = a.detail.preset_ids.borrow().get(dd.selected() as usize).cloned();
            if let Some(id) = id {
                a.apply_preset(&id);
            }
        });

        // Video
        let me = Rc::downgrade(self);
        d.v_codec.on_change(move |codec| {
            let Some(a) = me.upgrade() else { return };
            a.edit_config(|c| {
                if c.video.codec != codec {
                    let (preset, crf) = plan::tier_settings(&codec, "balanced");
                    c.video.encoder_preset = preset;
                    c.video.crf = crf;
                    c.video.codec = codec.clone();
                }
            });
            a.sync_video_widgets();
        });
        let me = Rc::downgrade(self);
        d.v_tier.connect_active_name_notify(move |g| {
            let (Some(a), Some(tier)) = (me.upgrade(), g.active_name()) else { return };
            a.edit_config(|c| {
                let (p, crf) = plan::tier_settings(&c.video.codec, &tier);
                c.video.encoder_preset = p;
                c.video.crf = crf;
            });
            a.sync_video_widgets();
        });
        let me = Rc::downgrade(self);
        d.v_crf.connect_value_notify(move |r| {
            let Some(a) = me.upgrade() else { return };
            let v = r.value() as u32;
            a.edit_config(|c| c.video.crf = v);
            a.sync_tier();
        });
        let me = Rc::downgrade(self);
        d.v_rc.on_change(move |v| {
            let Some(a) = me.upgrade() else { return };
            a.edit_config(|c| c.video.rate_control = v.clone());
            a.sync_video_widgets();
        });
        on_spin!(d.v_bitrate, |c, v| c.video.bitrate_kbps = v);
        on_spin!(d.v_target, |c, v| c.video.target_size_mb = v);
        let me = Rc::downgrade(self);
        d.v_speed.on_change(move |v| {
            let Some(a) = me.upgrade() else { return };
            a.edit_config(|c| c.video.encoder_preset = v.clone());
            a.sync_tier();
        });
        on_choice!(d.v_res, |c, v| c.video.resolution_cap = v);
        on_switch!(d.v_ten, |c, v| c.video.ten_bit = v);
        on_choice!(d.v_hdr, |c, v| c.video.hdr_mode = v);
        on_choice!(d.v_tune, |c, v| c.video.tune = v);
        on_choice!(d.v_fps, |c, v| c.video.fps = v);
        on_switch!(d.f_autocrop, |c, v| c.filters.auto_crop = v);
        on_choice!(d.f_deint, |c, v| c.filters.deinterlace = v);
        on_choice!(d.f_denoise, |c, v| c.filters.denoise = v);

        // Audio
        on_apply!(d.a_langs, |c, v| c.audio.keep_languages = split_langs(&v));
        on_choice!(d.a_policy, |c, v| c.audio.policy = v);
        on_choice!(d.a_codec, |c, v| c.audio.transcode_codec = v);
        on_spin!(d.a_stereo, |c, v| c.audio.stereo_kbps = v);
        on_spin!(d.a_surround, |c, v| c.audio.surround_kbps = v);
        on_switch!(d.a_downmix, |c, v| c.audio.downmix_to_stereo = v);

        // Subtitles
        on_apply!(d.s_langs, |c, v| c.subtitles.keep_languages = split_langs(&v));
        on_switch!(d.s_forced, |c, v| c.subtitles.keep_forced_any_language = v);
        on_choice!(d.s_policy, |c, v| c.subtitles.policy = v);
        on_switch!(d.s_ocr, |c, v| c.subtitles.ocr_bitmap = v);
        on_choice!(d.s_engine, |c, v| c.subtitles.ocr.engine = OcrEngine::from_id(&v).unwrap_or(OcrEngine::Claude));
        on_apply!(d.s_model, |c, v| c.subtitles.ocr.model = v.trim().to_string());
        on_switch!(d.s_keep_fail, |c, v| c.subtitles.keep_original_on_ocr_fail = v);
        on_spin!(d.s_parallel, |c, v| c.subtitles.ocr.parallel = v as usize);

        // Output
        on_choice!(d.o_container, |c, v| c.output.container = v);
        on_apply!(d.o_template, |c, v| c.output.filename_template = v);
        on_switch!(d.o_chapters, |c, v| c.output.keep_chapters = v);
        on_switch!(d.o_metadata, |c, v| c.output.keep_metadata = v);
        on_switch!(d.o_overwrite, |c, v| c.output.overwrite_existing = v);
        on_apply!(d.o_extra, |c, v| c.output.extra_ffmpeg_args = v);

        // Overview: scrubbing (debounced) and trimming
        let me = Rc::downgrade(self);
        d.scrub.connect_value_changed(move |s| {
            let Some(a) = me.upgrade() else { return };
            let ts = s.value();
            a.detail.scrub_label.set_label(&format_duration(ts));
            if a.detail.syncing.get() {
                return;
            }
            if let Some(src) = a.detail.frame_debounce.borrow_mut().take() {
                src.remove();
            }
            let a2 = a.clone();
            let id = glib::timeout_add_local_once(Duration::from_millis(120), move || {
                a2.detail.frame_debounce.borrow_mut().take();
                a2.request_frame(ts);
            });
            *a.detail.frame_debounce.borrow_mut() = Some(id);
        });
        let trim_btn = |btn: &gtk::Button, which: u8| {
            let me = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                let Some(a) = me.upgrade() else { return };
                let ts = a.detail.scrub.value();
                a.edit_job(|j| match which {
                    0 => j.trim.start = (ts > 0.05).then_some(ts),
                    1 => j.trim.end = Some(ts),
                    _ => j.trim = Trim::default(),
                });
                a.sync_trim();
            });
        };
        trim_btn(&d.set_in, 0);
        trim_btn(&d.set_out, 1);
        trim_btn(&d.trim_clear, 2);

        let me = Rc::downgrade(self);
        d.overlay_area.set_draw_func(move |_, cr, w, h| {
            if let Some(a) = me.upgrade() {
                draw_overlay(&a.detail, cr, w as f64, h as f64);
            }
        });

        let me = Rc::downgrade(self);
        d.analysis_apply.connect_clicked(move |_| {
            if let Some(a) = me.upgrade() {
                a.apply_suggestion()
            }
        });
        let me = Rc::downgrade(self);
        d.analysis_rerun.connect_clicked(move |_| {
            let Some(a) = me.upgrade() else { return };
            let job = a.state.borrow().selected_job().map(|j| (j.id, j.media.clone(), j.settings.config.clone(), j.analyzing));
            match job {
                Some((_, _, _, true)) => {}
                Some((id, m, c, false)) => {
                    if let Some(j) = a.state.borrow_mut().job_mut(id) {
                        j.analysis = None;
                        j.analysis_error = None;
                    }
                    a.run_analysis(id, m, c)
                }
                None => {}
            }
        });
        let me = Rc::downgrade(self);
        d.compare_btn.connect_clicked(move |_| {
            if let Some(a) = me.upgrade() {
                dialogs::compare(&a)
            }
        });
    }

    // ------------------------------------------------------------------

    pub fn show_detail(self: &Rc<Self>) {
        let d = &self.detail;
        let has = self.state.borrow().selected_job().is_some();
        d.content_stack.set_visible_child_name(if has { "job" } else { "empty" });
        if !has {
            return;
        }
        d.syncing.set(true);
        self.sync_presets();
        self.sync_video_widgets();
        {
            let st = self.state.borrow();
            let j = st.selected_job().unwrap();
            let c = &j.settings.config;
            d.f_autocrop.set_active(c.filters.auto_crop);
            d.f_deint.set(&c.filters.deinterlace);
            d.f_denoise.set(&c.filters.denoise);
            d.a_langs.set_text(&c.audio.keep_languages.join(", "));
            d.a_policy.set(&c.audio.policy);
            d.a_codec.set(&c.audio.transcode_codec);
            d.a_stereo.set_value(c.audio.stereo_kbps as f64);
            d.a_surround.set_value(c.audio.surround_kbps as f64);
            d.a_downmix.set_active(c.audio.downmix_to_stereo);
            d.s_langs.set_text(&c.subtitles.keep_languages.join(", "));
            d.s_forced.set_active(c.subtitles.keep_forced_any_language);
            d.s_policy.set(&c.subtitles.policy);
            d.s_ocr.set_active(c.subtitles.ocr_bitmap);
            d.s_engine.set(c.subtitles.ocr.engine.id());
            d.s_model.set_text(&c.subtitles.ocr.model);
            d.s_keep_fail.set_active(c.subtitles.keep_original_on_ocr_fail);
            d.s_parallel.set_value(c.subtitles.ocr.parallel as f64);
            d.o_container.set(&c.output.container);
            d.o_template.set_text(&c.output.filename_template);
            d.o_chapters.set_active(c.output.keep_chapters);
            d.o_metadata.set_active(c.output.keep_metadata);
            d.o_overwrite.set_active(c.output.overwrite_existing);
            d.o_extra.set_text(&c.output.extra_ffmpeg_args);

            let dur = j.media.duration_sec.max(1.0);
            d.scrub.set_range(0.0, dur);
            d.scrub.set_sensitive(j.media.video.is_some());
            let locked = j.status.is_active() || j.status == JobStatus::Done;
            for p in &d.settings_pages {
                p.set_sensitive(!locked);
            }
            d.preset_dd.set_sensitive(!locked);
            d.set_in.set_sensitive(!locked);
            d.set_out.set_sensitive(!locked);
            d.trim_clear.set_visible(!locked);
            d.summary_group.set_visible(j.status != JobStatus::Done);
        }
        self.sync_output_dir();
        self.rebuild_tracks();
        self.sync_trim();
        d.syncing.set(false);

        // Load a frame for a newly selected file.
        let (path, dur, has_video, cur) = {
            let st = self.state.borrow();
            let j = st.selected_job().unwrap();
            (j.media.path.clone(), j.media.duration_sec, j.media.video.is_some(), self.detail.overlay_info.borrow().is_some())
        };
        let changed = self.detail.picture.widget_name() != path;
        if changed && has_video {
            self.detail.picture.set_widget_name(&path);
            self.detail.picture.set_paintable(gtk::gdk::Paintable::NONE);
            d.syncing.set(true);
            d.scrub.set_value(dur * 0.25);
            d.syncing.set(false);
            self.request_frame(dur * 0.25);
        } else if !has_video {
            self.detail.picture.set_paintable(gtk::gdk::Paintable::NONE);
            self.detail.picture.set_widget_name("");
        }
        let _ = cur;
        self.detail_refresh_analysis();
        self.detail_refresh_progress();
        self.refresh_plan();
    }

    fn sync_presets(&self) {
        let d = &self.detail;
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let names: Vec<String> = st.presets.all().iter().map(|p| p.name.clone()).collect();
        let ids: Vec<String> = st.presets.all().iter().map(|p| p.id.clone()).collect();
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let was = d.syncing.replace(true);
        d.preset_dd.set_model(Some(&gtk::StringList::new(&refs)));
        if let Some(i) = ids.iter().position(|i| *i == j.settings.preset_id) {
            d.preset_dd.set_selected(i as u32);
        }
        *d.preset_ids.borrow_mut() = ids;
        d.syncing.set(was);
    }

    fn sync_video_widgets(&self) {
        let d = &self.detail;
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let v = &j.settings.config.video;
        let was = d.syncing.replace(true);
        d.v_codec.set(&v.codec);
        let copy = v.codec == "copy";
        let hw = plan::is_hw(&v.codec);
        d.v_rc.set(&v.rate_control);
        d.v_crf.set_value(v.crf as f64);
        d.v_crf.set_title(if hw { "Quality (QP)" } else { "Quality (CRF)" });
        d.v_bitrate.set_value(v.bitrate_kbps as f64);
        d.v_target.set_value(v.target_size_mb as f64);
        let presets = plan::encoder_presets(&v.codec);
        let items: Vec<(&str, &str)> = presets.iter().map(|p| (*p, *p)).collect();
        d.v_speed.set_items(&items);
        d.v_speed.set(&v.encoder_preset);
        d.v_res.set(&v.resolution_cap);
        d.v_ten.set_active(v.ten_bit);
        d.v_hdr.set(&v.hdr_mode);
        d.v_tune.set(&v.tune);
        d.v_fps.set(&v.fps);
        let is_hdr = j.media.video.as_ref().is_some_and(|x| x.is_hdr);
        d.tier_row.set_visible(!copy);
        d.v_rc.row.set_visible(!copy && !hw);
        d.v_crf.set_visible(!copy && (v.rate_control == "crf" || hw));
        d.v_bitrate.set_visible(!copy && !hw && v.rate_control == "bitrate");
        d.v_target.set_visible(!copy && !hw && v.rate_control == "target_size");
        d.v_speed.row.set_visible(!copy && !presets.is_empty());
        d.v_ten.set_visible(!copy && !v.codec.contains("264"));
        d.v_hdr.row.set_visible(!copy && is_hdr);
        d.v_tune.row.set_visible(!copy && !hw);
        d.v_fps.row.set_visible(!copy);
        d.v_res.row.set_sensitive(!copy);
        d.f_autocrop.set_sensitive(!copy);
        let crop = j.settings.detected_crop;
        d.f_autocrop.set_subtitle(&match (crop, j.analyzing) {
            (_, true) => "Detecting…".to_string(),
            (Some(c), _) => format!("Detected {}×{} picture area", c.w, c.h),
            (None, _) if j.analysis.is_some() => "No black bars found".into(),
            _ => "Runs during analysis".into(),
        });
        drop(st);
        self.sync_tier();
        d.syncing.set(was);
    }

    /// Light up the tier toggle only if CRF + preset match one exactly.
    fn sync_tier(&self) {
        let d = &self.detail;
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let v = &j.settings.config.video;
        let tier = ["fast", "balanced", "quality", "archival"].into_iter().find(|t| {
            let (p, c) = plan::tier_settings(&v.codec, t);
            c == v.crf && (plan::is_hw(&v.codec) || p == v.encoder_preset)
        });
        let was = d.syncing.replace(true);
        match tier {
            Some(t) => d.v_tier.set_active_name(Some(t)),
            None => d.v_tier.set_active(gtk::INVALID_LIST_POSITION),
        }
        d.syncing.set(was);
    }

    fn sync_output_dir(&self) {
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let dir = &j.settings.config.output.output_dir;
        self.detail.o_dir.set_subtitle(&markup_escape(if dir.is_empty() { "Next to the source file" } else { dir }));
    }

    fn sync_trim(&self) {
        let d = &self.detail;
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let t = j.settings.trim;
        if t.is_set() {
            let (s, e) = t.range(j.media.duration_sec);
            d.trim_label.set_label(&format!("Encoding {} – {} ({})", format_duration(s), format_duration(e), format_duration(e - s)));
        } else {
            d.trim_label.set_label("Whole file");
        }
        d.trim_clear.set_sensitive(t.is_set());
        let range = t.is_set().then(|| t.range(j.media.duration_sec));
        let mut oi = d.overlay_info.borrow_mut();
        if let Some(info) = oi.as_mut() {
            info.3 = range.map(|(s, e)| (s / j.media.duration_sec.max(1.0), e / j.media.duration_sec.max(1.0)));
        }
        drop(oi);
        d.overlay_area.queue_draw();
    }

    fn rebuild_tracks(self: &Rc<Self>) {
        let d = &self.detail;
        for t in d.a_tracks.borrow_mut().drain(..) {
            d.a_tracks_group.remove(&t.choice.row);
        }
        for t in d.s_tracks.borrow_mut().drain(..) {
            d.s_tracks_group.remove(&t.choice.row);
        }
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        d.a_tracks_group.set_description(if j.media.audio.is_empty() { Some("This file has no audio") } else { None });
        for a in &j.media.audio {
            let c = Choice::new(
                &format!("{} · {} {}", lang_name(&a.language), a.codec.to_uppercase(), a.channel_layout),
                &[("drop", "Drop"), ("copy", "Copy"), ("libopus", "Opus"), ("aac", "AAC"), ("ac3", "AC-3"), ("flac", "FLAC")],
            );
            c.row.set_title_lines(1);
            c.row.set_subtitle_lines(2);
            let me = Rc::downgrade(self);
            let proto = a.clone();
            c.on_change(move |v| {
                let Some(app) = me.upgrade() else { return };
                // Applies to every selected file that has a matching track (a season's episodes).
                app.edit_tracks(&|media, s| {
                    let Some(t) = matching_audio(&proto, &media.audio) else { return false };
                    let r = &s.config.audio;
                    let br = if t.channels > 2 && !r.downmix_to_stereo { r.surround_kbps } else { r.stereo_kbps };
                    let first_default = !s.audio_overrides.iter().any(|(i, o)| *i != t.index && o.is_default);
                    s.audio_overrides.insert(
                        t.index,
                        AudioOverride { keep: v != "drop", codec: if v == "drop" { "copy".into() } else { v.clone() }, bitrate_kbps: br, channels: None, is_default: first_default && v != "drop" },
                    );
                    true
                });
            });
            d.a_tracks_group.add(&c.row);
            d.a_tracks.borrow_mut().push(TrackRow { index: a.index, choice: c });
        }
        d.s_tracks_group.set_description(if j.media.subtitles.is_empty() { Some("This file has no subtitles") } else { None });
        for s in &j.media.subtitles {
            let opts: Vec<(&str, &str)> = if s.is_bitmap {
                vec![("drop", "Drop"), ("copy", "Copy"), ("ocr", "OCR to text"), ("burn", "Burn in")]
            } else {
                vec![("drop", "Drop"), ("copy", "Copy"), ("srt", "Convert to SRT"), ("burn", "Burn in")]
            };
            let kind = if s.is_bitmap { "picture" } else { "text" };
            let mut title = format!("{} · {} ({kind})", lang_name(&s.language), s.codec.replace("hdmv_pgs_subtitle", "PGS").replace("dvd_subtitle", "VobSub").replace("subrip", "SRT").to_uppercase());
            if s.is_forced {
                title.push_str(" · forced");
            }
            let c = Choice::new(&title, &opts);
            c.row.set_subtitle_lines(2);
            if s.is_bitmap {
                let test = gtk::Button::builder().label("Test OCR").css_classes(["flat"]).valign(gtk::Align::Center).build();
                let me = Rc::downgrade(self);
                let stream = s.clone();
                test.connect_clicked(move |_| {
                    if let Some(a) = me.upgrade() {
                        dialogs::ocr_test(&a, stream.clone());
                    }
                });
                c.row.add_suffix(&test);
            }
            let me = Rc::downgrade(self);
            let proto = s.clone();
            c.on_change(move |v| {
                let Some(app) = me.upgrade() else { return };
                let action = match v.as_str() {
                    "copy" => SubAction::Copy,
                    "ocr" => SubAction::OcrSrt,
                    "srt" => SubAction::ConvertSrt,
                    "burn" => SubAction::Burn,
                    _ => SubAction::Drop,
                };
                app.edit_tracks(&|media, js| {
                    let Some(t) = matching_sub(&proto, &media.subtitles) else { return false };
                    js.sub_overrides.insert(t.index, SubOverride { action, is_default: t.is_default && action != SubAction::Drop, is_forced: t.is_forced });
                    true
                });
            });
            d.s_tracks_group.add(&c.row);
            d.s_tracks.borrow_mut().push(TrackRow { index: s.index, choice: c });
        }
    }

    /// Recompute the plan for the selected job and update everything derived from it.
    pub fn refresh_plan(self: &Rc<Self>) {
        let Some(plan) = self.current_plan() else { return };
        let d = &self.detail;
        let (id, file_name, size, status, job_warnings, crop_info) = {
            let st = self.state.borrow();
            let j = st.selected_job().unwrap();
            (j.id, j.media.file_name.clone(), j.media.size_bytes, j.status, j.warnings.clone(), j.media.video.as_ref().map(|v| (v.width, v.height)))
        };
        d.title.set_title(&file_name);
        let n_sel = self.state.borrow().selection.len();
        let pct = (1.0 - plan.est_bytes as f64 / size.max(1) as f64) * 100.0;
        let dims = plan.out_dims.map(|(w, h)| format!("{w}×{h} · ")).unwrap_or_default();
        if n_sel > 1 {
            d.title.set_subtitle(&format!("+ {} more selected · changes apply to all", n_sel - 1));
        } else {
            d.title.set_subtitle(&format!("{dims}{} · {}", plan::codec_short(&plan.video.codec), plan.container.to_uppercase()));
        }
        d.out_row.set_subtitle(&markup_escape(&plan.final_path.to_string_lossy()));
        d.size_row.set_subtitle(&format!("{} → ~{} ({}{:.0}%)", format_bytes(size), format_bytes(plan.est_bytes), if pct >= 0.0 { "−" } else { "+" }, pct.abs()));
        d.compare_btn.set_sensitive(plan.video.codec != "copy" && crop_info.is_some() && plan.errors.is_empty());
        d.o_command.buffer().set_text(&plan.command_line());

        // crop overlay
        {
            let mut oi = d.overlay_info.borrow_mut();
            let trim = oi.as_ref().and_then(|o| o.3);
            *oi = crop_info.map(|(w, h)| (w, h, plan.crop, trim));
        }
        d.overlay_area.queue_draw();

        // banner
        let (banner, btn): (Option<String>, Option<&str>) = if let Some(e) = plan.errors.first() {
            (Some(e.clone()), None)
        } else {
            match status {
                s if s.is_active() => (Some("Encoding — settings are locked".into()), None),
                JobStatus::Done => (Some("Finished — settings are locked".into()), Some("Encode Again")),
                JobStatus::Failed => (Some("Encoding failed".into()), Some("Retry")),
                JobStatus::Cancelled => (Some("Stopped".into()), Some("Retry")),
                _ => (None, None),
            }
        };
        d.banner.set_title(&markup_escape(banner.as_deref().unwrap_or("")));
        d.banner.set_revealed(banner.is_some());
        d.banner.set_button_label(btn);
        if btn.is_some() {
            d.banner.set_action_target_value(Some(&id.to_variant()));
            d.banner.set_action_name(Some("win.job-retry"));
        } else {
            d.banner.set_action_name(None);
        }

        // checks
        let mut rows = d.check_rows.borrow_mut();
        for r in rows.drain(..) {
            d.checks_group.remove(&r);
        }
        let mut add = |icon: &str, class: &str, text: &str| {
            let r = adw::ActionRow::builder().title(markup_escape(text)).title_lines(3).build();
            let img = gtk::Image::from_icon_name(icon);
            img.add_css_class(class);
            r.add_prefix(&img);
            d.checks_group.add(&r);
            rows.push(r.upcast());
        };
        for e in &plan.errors {
            add("dialog-error-symbolic", "error", e);
        }
        let multi = self.selection_summary();
        if let Some((_, _, _, problems)) = &multi {
            for p in problems {
                add("dialog-error-symbolic", "error", p);
            }
        }
        for w in plan.warnings.iter().chain(job_warnings.iter()) {
            add("dialog-warning-symbolic", "warning", w);
        }
        if let Some((n, diff, locked, _)) = &multi {
            let mut msg = format!("{n} files selected — setting changes apply to all of them, track choices to every file with a matching track. Trim applies to this file only.");
            if !diff.is_empty() {
                msg.push_str(&format!(" Different between them: {}.", diff.join(", ")));
            }
            if *locked > 0 {
                msg.push_str(&format!(" {locked} of them are running or finished and won't change."));
            }
            add("dialog-information-symbolic", "accent", &msg);
        }
        if plan.errors.is_empty() && plan.warnings.is_empty() && job_warnings.is_empty() && multi.as_ref().is_none_or(|m| m.3.is_empty()) {
            add("object-select-symbolic", "success", "No problems found");
        }
        drop(rows);

        // track rows: show the effective action and why
        let was = d.syncing.replace(true);
        for t in d.a_tracks.borrow().iter() {
            if let Some(r) = plan.audio.iter().find(|a| a.src.index == t.index) {
                let id = if !r.ov.keep { "drop".to_string() } else { r.ov.codec.clone() };
                t.choice.set(&id);
                let size = if r.ov.keep { format!(" · ~{}", format_bytes(r.est_bytes)) } else { String::new() };
                let def = if r.ov.keep && r.ov.is_default { " · default" } else { "" };
                t.choice.row.set_subtitle(&markup_escape(&format!("{}{size}{def}", r.reason)));
            }
        }
        for t in d.s_tracks.borrow().iter() {
            if let Some(r) = plan.subs.iter().find(|s| s.src.index == t.index) {
                t.choice.set(match r.ov.action {
                    SubAction::Copy => "copy",
                    SubAction::OcrSrt => "ocr",
                    SubAction::ConvertSrt => "srt",
                    SubAction::Burn => "burn",
                    SubAction::Drop => "drop",
                });
                t.choice.row.set_subtitle(&markup_escape(&r.reason));
            }
        }
        d.syncing.set(was);
        self.refresh_row(id);
    }

    pub fn detail_refresh_progress(self: &Rc<Self>) {
        let d = &self.detail;
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        let show = j.status != JobStatus::Ready;
        d.progress_group.set_visible(show);
        if !show {
            return;
        }
        let p = &j.progress;
        let (title, frac, text) = match j.status {
            JobStatus::Ocr => ("Reading subtitles (OCR)", p.percent / 100.0, p.detail.clone()),
            JobStatus::Encoding => {
                let paused = j.control.as_ref().is_some_and(|c| c.is_paused());
                let eta = p.eta_secs.map(|e| format!(" · {} left", format_duration(e))).unwrap_or_default();
                (
                    if paused { "Paused" } else { "Encoding" },
                    p.percent / 100.0,
                    format!("{:.1}% · {:.0} fps · {}{eta} · {} written", p.percent, p.fps, if p.speed.is_empty() { "–" } else { &p.speed }, format_bytes(p.out_bytes)),
                )
            }
            JobStatus::Verifying => ("Checking the result", 1.0, "Reading the new file back…".into()),
            JobStatus::Done => {
                let (path, bytes) = j.output.clone().unwrap_or_default();
                ("Finished", 1.0, format!("{} · {}", path.display(), format_bytes(bytes)))
            }
            JobStatus::Failed => ("Failed", 0.0, j.error.clone().unwrap_or_default()),
            JobStatus::Cancelled => ("Stopped", 0.0, "The unfinished file was removed.".into()),
            _ => ("", 0.0, String::new()),
        };
        d.progress_group.set_title(title);
        d.progress_bar.set_fraction(frac.clamp(0.0, 1.0));
        d.progress_bar.set_visible(j.status.is_active());
        d.progress_label.set_label(&text);
        while let Some(c) = d.progress_actions.first_child() {
            d.progress_actions.remove(&c);
        }
        let id = j.id;
        let mk = |label: &str, action: &str| {
            let b = gtk::Button::builder().label(label).action_name(action).action_target(&id.to_variant()).build();
            d.progress_actions.append(&b);
            b
        };
        mk("Show Log", "win.job-log");
        if j.status == JobStatus::Done {
            mk("Open Folder", "win.job-open").add_css_class("suggested-action");
        }
        if matches!(j.status, JobStatus::Failed | JobStatus::Cancelled) {
            mk("Retry", "win.job-retry").add_css_class("suggested-action");
        }
    }

    pub fn detail_refresh_analysis(self: &Rc<Self>) {
        let d = &self.detail;
        let mut rows = d.analysis_rows.borrow_mut();
        for r in rows.drain(..) {
            d.analysis_group.remove(&r);
        }
        let st = self.state.borrow();
        let Some(j) = st.selected_job() else { return };
        d.analysis_rerun.set_sensitive(!j.analyzing && j.status == JobStatus::Ready);
        d.analysis_apply.set_visible(false);
        d.analysis_status.set_visible(true);
        if j.analyzing {
            d.analysis_group.set_description(None);
            d.analysis_status.set_label("Analyzing…");
            return;
        }
        if let Some(e) = &j.analysis_error {
            d.analysis_status.set_label(&format!("Analysis failed: {e}"));
            return;
        }
        let Some(an) = &j.analysis else {
            d.analysis_status.set_label(if j.media.video.is_none() { "Nothing to analyze" } else { "Waiting…" });
            return;
        };
        d.analysis_status.set_visible(false);
        let icon = match an.verdict {
            Verdict::Transcode => "emblem-synchronizing-symbolic",
            Verdict::CopyVideo => "edit-copy-symbolic",
            Verdict::AlreadyGood => "object-select-symbolic",
        };
        let head = adw::ActionRow::builder().title(markup_escape(&an.headline)).title_lines(2).build();
        head.add_css_class("heading-row");
        head.add_prefix(&gtk::Image::from_icon_name(icon));
        d.analysis_group.add(&head);
        rows.push(head.upcast());
        for r in &an.reasons {
            let row = adw::ActionRow::builder().title(markup_escape(r)).title_lines(4).css_classes(["dim-row"]).build();
            d.analysis_group.add(&row);
            rows.push(row.upcast());
        }
        // Offer the suggestion only if it differs from the current settings.
        let v = &j.settings.config.video;
        let differs = match &an.suggested {
            Some((codec, crf, _)) => v.codec != *codec || v.crf != *crf,
            None => v.codec != "copy",
        };
        d.analysis_apply.set_visible(differs && j.status == JobStatus::Ready);
        d.analysis_apply.set_label(if an.suggested.is_some() { "Use Suggestion" } else { "Copy Video" });
    }

    /// Each selected file gets the suggestion from its own analysis.
    fn apply_suggestion(self: &Rc<Self>) {
        let ids = {
            let mut st = self.state.borrow_mut();
            let ids = st.editable_selection();
            for id in &ids {
                let Some(j) = st.job_mut(*id) else { continue };
                let Some(an) = &j.analysis else { continue };
                let c = &mut j.settings.config;
                match an.suggested.clone() {
                    Some((codec, crf, preset)) => {
                        c.video.codec = codec;
                        c.video.crf = crf;
                        c.video.encoder_preset = preset;
                    }
                    None => c.video.codec = "copy".into(),
                }
            }
            ids
        };
        for id in ids {
            self.refresh_row(id);
        }
        self.show_detail();
    }

    pub fn apply_preset(self: &Rc<Self>, id: &str) {
        let preset = self.state.borrow().presets.get(id).cloned();
        let Some(p) = preset else { return };
        let ids = {
            let mut st = self.state.borrow_mut();
            st.settings.last_preset = p.id.clone();
            let _ = st.settings.save();
            let ids = st.editable_selection();
            for id in &ids {
                let Some(j) = st.job_mut(*id) else { continue };
                // The folder is "where", not "how": keep it when switching presets.
                let dir = std::mem::take(&mut j.settings.config.output.output_dir);
                j.settings.preset_id = p.id.clone();
                j.settings.config = p.config.clone();
                if p.config.output.output_dir.is_empty() {
                    j.settings.config.output.output_dir = dir;
                }
                j.settings.audio_overrides.clear();
                j.settings.sub_overrides.clear();
            }
            ids
        };
        for id in ids {
            self.refresh_row(id);
        }
        self.show_detail();
    }

    /// Remember the folder for files added later, too.
    fn set_output_dir(self: &Rc<Self>, dir: String) {
        {
            let mut st = self.state.borrow_mut();
            st.settings.last_output_dir = dir.clone();
            let _ = st.settings.save();
        }
        self.edit_config(|c| c.output.output_dir = dir.clone());
        self.sync_output_dir();
    }

    fn apply_to_all(self: &Rc<Self>) {
        let src = self.state.borrow().selected_job().map(|j| (j.id, j.settings.preset_id.clone(), j.settings.config.clone()));
        let Some((sid, pid, cfg)) = src else { return };
        let ids: Vec<u64> = {
            let mut st = self.state.borrow_mut();
            st.jobs
                .iter_mut()
                .filter(|j| j.id != sid && j.status == JobStatus::Ready)
                .map(|j| {
                    j.settings.preset_id = pid.clone();
                    j.settings.config = cfg.clone();
                    j.settings.audio_overrides.clear();
                    j.settings.sub_overrides.clear();
                    j.id
                })
                .collect()
        };
        for id in &ids {
            self.refresh_row(*id);
        }
        self.toast(&format!("Applied to {} file(s)", ids.len()));
    }

    fn preset_update(self: &Rc<Self>) {
        let job = self.state.borrow().selected_job().map(|j| (j.settings.preset_id.clone(), j.settings.config.clone()));
        let Some((pid, cfg)) = job else { return };
        let res = self.state.borrow_mut().presets.update(&pid, cfg);
        match res {
            Ok(()) => self.toast("Preset updated"),
            Err(e) => self.toast(&format!("{e:#} — use “Save as New Preset” instead")),
        }
    }

    fn preset_delete(self: &Rc<Self>) {
        let pid = self.state.borrow().selected_job().map(|j| j.settings.preset_id.clone());
        let Some(pid) = pid else { return };
        if self.state.borrow().presets.get(&pid).is_some_and(|p| p.built_in) {
            self.toast("Built-in presets can't be deleted");
            return;
        }
        if let Err(e) = self.state.borrow_mut().presets.delete(&pid) {
            self.toast(&format!("Couldn't delete preset: {e:#}"));
        }
        self.sync_presets();
    }

    fn pick_output_dir(self: &Rc<Self>) {
        let dlg = gtk::FileDialog::builder().title("Output Folder").modal(true).build();
        let me = Rc::downgrade(self);
        dlg.select_folder(Some(&self.window), gio::Cancellable::NONE, move |res| {
            let (Some(a), Ok(Some(p))) = (me.upgrade(), res.map(|f| f.path())) else { return };
            a.set_output_dir(p.to_string_lossy().into_owned());
        });
    }

    pub fn open_output_folder(&self, id: u64) {
        let path = self.state.borrow().job(id).and_then(|j| j.output.as_ref().map(|o| o.0.clone()));
        let Some(p) = path else { return };
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&p)));
        launcher.open_containing_folder(Some(&self.window), gio::Cancellable::NONE, |_| {});
    }

    // ------------------------------------------------------------------
    // Frame preview: one ffmpeg at a time, newest request wins.
    // ------------------------------------------------------------------

    fn request_frame(self: &Rc<Self>, ts: f64) {
        let d = &self.detail;
        if d.frame_busy.get() {
            d.frame_pending.set(Some(ts));
            return;
        }
        let path = d.picture.widget_name().to_string();
        if path.is_empty() {
            return;
        }
        d.frame_busy.set(true);
        d.frame_gen.set(d.frame_gen.get() + 1);
        let me = Rc::downgrade(self);
        let p2 = path.clone();
        spawn_bg(
            move || crate::preview::frame(&p2, ts, 1280, &Cancel::new()),
            move |res| {
                let Some(a) = me.upgrade() else { return };
                let d = &a.detail;
                d.frame_busy.set(false);
                if let Some(next) = d.frame_pending.take() {
                    a.request_frame(next);
                    return;
                }
                if d.picture.widget_name() != path {
                    return;
                }
                match res {
                    Ok(img) => d.picture.set_filename(Some(&img)),
                    Err(e) => a.toast(&format!("Preview: {e:#}")),
                }
            },
        );
    }
}

fn split_langs(s: &str) -> Vec<String> {
    s.split([',', ' ', ';']).map(|x| x.trim()).filter(|x| !x.is_empty()).map(normalize_lang).collect()
}

/// Dim the area outside the crop, outline it, and show the trim range along the bottom.
fn draw_overlay(d: &Detail, cr: &gtk::cairo::Context, w: f64, h: f64) {
    let info = *d.overlay_info.borrow();
    let Some((vw, vh, crop, trim)) = info else { return };
    if d.picture.paintable().is_none() || vw == 0 || vh == 0 {
        return;
    }
    // where the picture is drawn inside the widget (ContentFit::Contain)
    let pa = d.picture.paintable().unwrap();
    let ratio = pa.intrinsic_aspect_ratio();
    let ratio = if ratio > 0.0 { ratio } else { vw as f64 / vh as f64 };
    let (pw, ph) = if w / h > ratio { (h * ratio, h) } else { (w, w / ratio) };
    let (ox, oy) = ((w - pw) / 2.0, (h - ph) / 2.0);
    let accent = adw::StyleManager::default().accent_color_rgba();
    if let Some(c) = crop {
        let sx = pw / vw as f64;
        let sy = ph / vh as f64;
        let (cx, cy, cw, ch) = (ox + c.x as f64 * sx, oy + c.y as f64 * sy, c.w as f64 * sx, c.h as f64 * sy);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
        cr.rectangle(ox, oy, pw, ph);
        cr.rectangle(cx, cy, cw, ch);
        cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
        let _ = cr.fill();
        cr.set_source_rgba(accent.red() as f64, accent.green() as f64, accent.blue() as f64, 0.9);
        cr.set_line_width(1.5);
        cr.rectangle(cx + 0.75, cy + 0.75, cw - 1.5, ch - 1.5);
        let _ = cr.stroke();
    }
    if let Some((s, e)) = trim {
        cr.set_source_rgba(accent.red() as f64, accent.green() as f64, accent.blue() as f64, 0.95);
        cr.rectangle(ox + s * pw, oy + ph - 4.0, ((e - s) * pw).max(2.0), 4.0);
        let _ = cr.fill();
    }
}

impl Detail {
    pub fn scrub_value(&self) -> f64 {
        self.scrub.value()
    }
}

/// Human names for settings, used to say which ones differ between selected files.
fn setting_label(path: &str) -> String {
    let l = match path {
        "preset" => "Preset",
        "video.codec" => "Codec",
        "video.crf" => "Quality",
        "video.encoder_preset" => "Encoder speed",
        "video.resolution_cap" => "Maximum resolution",
        "video.rate_control" => "Rate control",
        "video.bitrate_kbps" => "Bitrate",
        "video.target_size_mb" => "Target size",
        "video.ten_bit" => "10-bit",
        "video.hdr_mode" => "HDR",
        "video.tune" => "Tune",
        "video.fps" => "Frame rate",
        "filters.auto_crop" => "Remove black bars",
        "filters.deinterlace" => "Deinterlace",
        "filters.denoise" => "Denoise",
        "audio.keep_languages" => "Audio languages",
        "audio.policy" => "Audio re-encode rule",
        "audio.transcode_codec" => "Audio codec",
        "audio.stereo_kbps" | "audio.surround_kbps" => "Audio bitrate",
        "audio.downmix_to_stereo" => "Downmix",
        "subtitles.keep_languages" => "Subtitle languages",
        "subtitles.policy" => "Subtitle handling",
        "subtitles.ocr_bitmap" | "subtitles.ocr.engine" | "subtitles.ocr.model" => "OCR",
        "output.container" => "Container",
        "output.output_dir" => "Output folder",
        "output.filename_template" => "File name",
        "output.overwrite_existing" => "Overwrite",
        "output.keep_chapters" | "output.keep_metadata" => "Chapters / metadata",
        "output.extra_ffmpeg_args" => "Extra ffmpeg arguments",
        other => return other.to_string(),
    };
    l.to_string()
}

fn flatten(prefix: &str, v: &serde_json::Value, out: &mut BTreeMap<String, String>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                flatten(&if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") }, x, out);
            }
        }
        other => {
            out.insert(prefix.to_string(), other.to_string());
        }
    }
}

/// Names of settings that aren't the same across `configs`.
pub fn differing_settings(configs: &[(String, &EncodingConfig)]) -> Vec<String> {
    let flat: Vec<BTreeMap<String, String>> = configs
        .iter()
        .map(|(preset, c)| {
            let mut m = BTreeMap::new();
            flatten("", &serde_json::to_value(c).unwrap_or_default(), &mut m);
            m.insert("preset".into(), preset.clone());
            m
        })
        .collect();
    let Some(first) = flat.first() else { return Vec::new() };
    let mut labels: Vec<String> = Vec::new();
    for key in first.keys() {
        if flat.iter().any(|m| m.get(key) != first.get(key)) {
            let l = setting_label(key);
            if !labels.contains(&l) {
                labels.push(l);
            }
        }
    }
    labels
}

impl App {
    /// (selected count, differing settings, locked count, problems in other selected files)
    fn selection_summary(&self) -> Option<(usize, Vec<String>, usize, Vec<String>)> {
        let st = self.state.borrow();
        if !st.multi() {
            return None;
        }
        let editable = st.editable_selection();
        let jobs: Vec<&super::Job> = editable.iter().filter_map(|id| st.job(*id)).collect();
        let configs: Vec<(String, &EncodingConfig)> = jobs.iter().map(|j| (j.settings.preset_id.clone(), &j.settings.config)).collect();
        let problems = jobs
            .iter()
            .filter(|j| Some(j.id) != st.selected)
            .filter_map(|j| {
                let p = plan::build(&j.media, &j.settings, &self.caps, &Default::default());
                p.errors.first().map(|e| format!("{}: {e}", j.media.file_name))
            })
            .collect();
        Some((st.selection.len(), differing_settings(&configs), st.selection.len() - editable.len(), problems))
    }
}

impl Detail {
    /// Snapshot mode only: simulate the user changing the quality, to show multi-file edits.
    pub fn snapshot_poke(&self) {
        self.v_crf.set_value(26.0);
    }
    /// Snapshot mode only: set the first subtitle track to Drop, as a user would.
    pub fn snapshot_poke_sub(&self) {
        if let Some(t) = self.s_tracks.borrow().first() {
            t.choice.set("drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_differing_settings() {
        let a = EncodingConfig::default();
        let mut b = EncodingConfig::default();
        b.video.crf = 25;
        b.output.output_dir = "/x".into();
        b.audio.stereo_kbps = 96;
        b.audio.surround_kbps = 256;
        let d = differing_settings(&[("p".into(), &a), ("p".into(), &b)]);
        assert_eq!(d, vec!["Audio bitrate", "Output folder", "Quality"]);
        assert!(differing_settings(&[("p".into(), &a), ("q".into(), &a)]) == vec!["Preset"]);
    }
}

/// The track in another file that corresponds to `proto` (same release, same layout):
/// same language, codec and title; if titles differ, accept a unique language+codec match.
pub fn matching_sub<'a>(proto: &SubtitleStream, tracks: &'a [SubtitleStream]) -> Option<&'a SubtitleStream> {
    let base = |t: &&SubtitleStream| t.language == proto.language && t.codec == proto.codec && t.is_forced == proto.is_forced;
    tracks.iter().filter(base).find(|t| t.title == proto.title).or_else(|| {
        let mut it = tracks.iter().filter(base);
        match (it.next(), it.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    })
}

pub fn matching_audio<'a>(proto: &AudioStream, tracks: &'a [AudioStream]) -> Option<&'a AudioStream> {
    let base = |t: &&AudioStream| t.language == proto.language && t.codec == proto.codec && t.channels == proto.channels;
    tracks.iter().filter(base).find(|t| t.title == proto.title).or_else(|| {
        let mut it = tracks.iter().filter(base);
        match (it.next(), it.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    })
}

impl App {
    /// Apply a per-track change to every selected, editable file; `f` finds that file's
    /// matching track and returns whether it had one.
    fn edit_tracks(self: &Rc<Self>, f: &dyn Fn(&MediaInfo, &mut JobSettings) -> bool) {
        if self.detail.syncing.get() {
            return;
        }
        let (ids, hit, multi) = {
            let mut st = self.state.borrow_mut();
            let ids = st.editable_selection();
            let multi = ids.len() > 1;
            let mut hit = 0;
            for id in &ids {
                if let Some(j) = st.job_mut(*id) {
                    let media = j.media.clone();
                    if f(&media, &mut j.settings) {
                        hit += 1;
                    }
                }
            }
            (ids, hit, multi)
        };
        for id in &ids {
            self.refresh_row(*id);
        }
        self.refresh_plan();
        if multi && hit < ids.len() {
            self.toast(&format!("Applied to {hit} of {} selected files — the others have no matching track", ids.len()));
        }
    }
}

#[cfg(test)]
mod track_matching_tests {
    use super::*;

    fn sub(index: u32, lang: &str, codec: &str, title: &str) -> SubtitleStream {
        SubtitleStream { index, order: 0, codec: codec.into(), language: lang.into(), title: title.into(), is_bitmap: true, is_default: false, is_forced: false }
    }

    #[test]
    fn matches_same_layout_across_episodes() {
        let e1 = [sub(3, "deu", "hdmv_pgs_subtitle", "Full PGS"), sub(4, "deu", "dvd_subtitle", "Full VobSub"), sub(5, "eng", "hdmv_pgs_subtitle", "Full PGS"), sub(6, "eng", "dvd_subtitle", "Full VobSub")];
        // Another episode with shifted stream indexes (e.g. one more audio track)
        let e2 = [sub(4, "deu", "hdmv_pgs_subtitle", "Full PGS"), sub(5, "deu", "dvd_subtitle", "Full VobSub"), sub(6, "eng", "hdmv_pgs_subtitle", "Full PGS"), sub(7, "eng", "dvd_subtitle", "Full VobSub")];
        assert_eq!(matching_sub(&e1[1], &e2).map(|t| t.index), Some(5));
        assert_eq!(matching_sub(&e1[2], &e2).map(|t| t.index), Some(6));
        // Different titles but a unique language+codec match still counts.
        let e3 = [sub(3, "deu", "dvd_subtitle", "German")];
        assert_eq!(matching_sub(&e1[1], &e3).map(|t| t.index), Some(3));
        // Ambiguous (two German VobSubs, neither with the same title) → no guess.
        let e4 = [sub(3, "deu", "dvd_subtitle", "A"), sub(4, "deu", "dvd_subtitle", "B")];
        assert!(matching_sub(&e1[1], &e4).is_none());
        // No such track
        assert!(matching_sub(&e1[1], &[sub(3, "fra", "dvd_subtitle", "Full VobSub")]).is_none());
    }
}
