//! Main window: queue sidebar, job detail, workers.

mod detail;
mod dialogs;
mod util;

use crate::analyze::{self, Analysis};
use crate::caps::{self, Caps};
use crate::encode::{self, Control, Event};
use crate::model::*;
use crate::plan::{self, Plan};
use crate::probe;
use crate::proc::Cancel;
use crate::store::{PresetStore, Settings};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use util::*;

const APP_ID: &str = "io.github.transcodr";
const MAX_LOG_LINES: usize = 3000;

pub struct Job {
    pub id: u64,
    pub media: MediaInfo,
    pub settings: JobSettings,
    pub status: JobStatus,
    pub progress: encode::Progress,
    pub analysis: Option<Analysis>,
    pub analysis_error: Option<String>,
    pub analyzing: bool,
    pub log: Vec<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub output: Option<(PathBuf, u64)>,
    pub control: Option<Arc<Control>>,
}

impl Job {
    fn push_log(&mut self, line: String) {
        self.log.push(line);
        if self.log.len() > MAX_LOG_LINES {
            self.log.drain(..self.log.len() - MAX_LOG_LINES);
        }
    }
    fn needs_analysis(&self) -> bool {
        self.analysis.is_none() && self.analysis_error.is_none() && self.media.video.is_some()
    }
}

pub struct State {
    pub jobs: Vec<Job>,
    /// The file whose details are shown.
    pub selected: Option<u64>,
    /// Every selected file (includes `selected`); setting changes apply to all of them.
    pub selection: Vec<u64>,
    next_id: u64,
    pub queue_running: bool,
    pub settings: Settings,
    pub presets: PresetStore,
}

impl State {
    pub fn job(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }
    pub fn job_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }
    pub fn selected_job(&self) -> Option<&Job> {
        self.selected.and_then(|id| self.job(id))
    }
    pub fn selected_job_mut(&mut self) -> Option<&mut Job> {
        let id = self.selected?;
        self.job_mut(id)
    }
    /// Selected files whose settings may still be changed.
    pub fn editable_selection(&self) -> Vec<u64> {
        let ids: Vec<u64> = if self.selection.is_empty() { self.selected.into_iter().collect() } else { self.selection.clone() };
        ids.into_iter().filter(|id| self.job(*id).is_some_and(|j| !j.status.is_active() && j.status != JobStatus::Done)).collect()
    }
    pub fn multi(&self) -> bool {
        self.selection.len() > 1
    }
    fn active_job(&self) -> Option<&Job> {
        self.jobs.iter().find(|j| j.status.is_active())
    }
}

struct QueueRow {
    row: gtk::ListBoxRow,
    title: gtk::Label,
    subtitle: gtk::Label,
    status: gtk::Label,
    progress: gtk::ProgressBar,
}

pub struct App {
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    pub caps: Caps,
    pub state: RefCell<State>,
    split: adw::NavigationSplitView,
    queue_list: gtk::ListBox,
    queue_stack: gtk::Stack,
    rows: RefCell<HashMap<u64, QueueRow>>,
    start_btn: gtk::Button,
    pause_btn: gtk::ToggleButton,
    stop_btn: gtk::Button,
    queue_summary: gtk::Label,
    pub detail: detail::Detail,
    analysis_running: Cell<bool>,
    syncing_pause: Cell<bool>,
    syncing_selection: Cell<bool>,
}

pub fn run() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE).build();
    let holder: Rc<RefCell<Option<Rc<App>>>> = Rc::new(RefCell::new(None));
    app.connect_startup(|_| {
        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("style.css"));
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        crate::ocr::cleanup_stale();
        std::thread::spawn(crate::preview::cleanup_cache);
    });
    let h = holder.clone();
    app.connect_activate(move |app| {
        let a = h.borrow_mut().get_or_insert_with(|| App::new(app)).clone();
        a.window.present();
    });
    let h = holder.clone();
    app.connect_open(move |app, files, _| {
        let a = h.borrow_mut().get_or_insert_with(|| App::new(app)).clone();
        a.window.present();
        a.add_paths(files.iter().filter_map(|f| f.path()).collect());
    });
    app.connect_shutdown(|_| {
        crate::proc::kill_all();
        encode::remove_live_parts();
    });
    // Ctrl+C / SIGTERM: stop encodes (their workers delete the unfinished files), then quit.
    static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        QUIT.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    let h = holder.clone();
    let app2 = app.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
        if !QUIT.load(std::sync::atomic::Ordering::SeqCst) {
            return glib::ControlFlow::Continue;
        }
        match h.borrow().as_ref() {
            Some(a) => a.stop_and_then(Box::new(|a| a.app.quit())),
            None => app2.quit(),
        }
        glib::ControlFlow::Break
    });
    app.run()
}

impl App {
    fn new(app: &adw::Application) -> Rc<Self> {
        let caps = caps::detect();
        let (settings, warn_settings) = Settings::load();
        let (presets, warn_presets) = PresetStore::load();
        apply_theme(&settings.theme);

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Transcodr")
            .default_width(settings.window_width.max(900))
            .default_height(settings.window_height.max(600))
            .width_request(360)
            .height_request(400)
            .build();
        let toasts = adw::ToastOverlay::new();

        // ---------------- Sidebar: queue ----------------
        let side_header = adw::HeaderBar::new();
        let add_menu = gio::Menu::new();
        add_menu.append(Some("Add Files…"), Some("win.add-files"));
        add_menu.append(Some("Add Folder…"), Some("win.add-folder"));
        let add_btn = adw::SplitButton::builder().icon_name("list-add-symbolic").tooltip_text("Add videos (Ctrl+O)").menu_model(&add_menu).action_name("win.add-files").build();
        side_header.pack_start(&add_btn);
        side_header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&main_menu()).tooltip_text("Main Menu").primary(true).build());

        let queue_list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Multiple).css_classes(["navigation-sidebar"]).build();
        let empty = adw::StatusPage::builder()
            .icon_name("video-x-generic-symbolic")
            .title("No Videos")
            .description("Drop files or folders here, or add them with the + button")
            .css_classes(["compact"])
            .build();
        let add_empty = gtk::Button::builder().label("Add Videos…").halign(gtk::Align::Center).css_classes(["pill", "suggested-action"]).action_name("win.add-files").build();
        empty.set_child(Some(&add_empty));
        let queue_stack = gtk::Stack::new();
        queue_stack.add_named(&empty, Some("empty"));
        queue_stack.add_named(&gtk::ScrolledWindow::builder().child(&queue_list).vexpand(true).build(), Some("list"));

        let start_btn = gtk::Button::builder().label("Start").css_classes(["suggested-action", "pill"]).hexpand(true).build();
        let pause_btn = gtk::ToggleButton::builder().icon_name("media-playback-pause-symbolic").tooltip_text("Pause").css_classes(["circular"]).visible(false).build();
        let stop_btn = gtk::Button::builder().icon_name("media-playback-stop-symbolic").tooltip_text("Stop").css_classes(["circular", "destructive-action"]).visible(false).build();
        let queue_summary = gtk::Label::builder().css_classes(["dim-label", "caption"]).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let bottom = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).margin_start(12).margin_end(12).margin_top(8).margin_bottom(12).build();
        let btns = gtk::Box::builder().spacing(8).build();
        btns.append(&start_btn);
        btns.append(&pause_btn);
        btns.append(&stop_btn);
        bottom.append(&queue_summary);
        bottom.append(&btns);

        let side_tv = adw::ToolbarView::new();
        side_tv.add_top_bar(&side_header);
        side_tv.set_content(Some(&queue_stack));
        side_tv.add_bottom_bar(&bottom);
        let side_page = adw::NavigationPage::builder().title("Transcodr").child(&side_tv).build();

        // ---------------- Content: job detail ----------------
        let detail = detail::Detail::build(&caps);
        let split = adw::NavigationSplitView::builder().sidebar(&side_page).content(&detail.page).min_sidebar_width(300.0).max_sidebar_width(380.0).sidebar_width_fraction(0.3).build();

        toasts.set_child(Some(&split));
        window.set_content(Some(&toasts));
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 720.0, adw::LengthUnit::Sp));
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);

        let app_rc = Rc::new(Self {
            app: app.clone(),
            window,
            toasts,
            caps,
            state: RefCell::new(State { jobs: Vec::new(), selected: None, selection: Vec::new(), next_id: 1, queue_running: false, settings, presets }),
            split,
            queue_list,
            queue_stack,
            rows: RefCell::new(HashMap::new()),
            start_btn,
            pause_btn,
            stop_btn,
            queue_summary,
            detail,
            analysis_running: Cell::new(false),
            syncing_pause: Cell::new(false),
            syncing_selection: Cell::new(false),
        });
        app_rc.setup_actions();
        app_rc.wire_queue();
        app_rc.wire_detail();
        app_rc.setup_drop();
        app_rc.refresh_queue_controls();
        app_rc.show_detail();
        snapshot_mode(&app_rc);

        for w in [warn_settings, warn_presets].into_iter().flatten() {
            app_rc.toast(&w);
        }
        if !app_rc.caps.has_tool("ffmpeg") || !app_rc.caps.has_tool("ffprobe") {
            app_rc.toast("ffmpeg / ffprobe not found — install ffmpeg to use Transcodr");
        }
        let weak = Rc::downgrade(&app_rc);
        app_rc.window.connect_close_request(move |w| {
            let Some(a) = weak.upgrade() else { return glib::Propagation::Proceed };
            a.on_close_request(w)
        });
        app_rc
    }

    pub fn toast(&self, msg: &str) {
        let t = adw::Toast::new(&util::markup_escape(msg));
        t.set_timeout(5);
        self.toasts.add_toast(t);
    }

    // ------------------------------------------------------------------
    // Actions & menus
    // ------------------------------------------------------------------

    fn setup_actions(self: &Rc<Self>) {
        let add = |name: &str, f: Box<dyn Fn(&Rc<App>)>| {
            let act = gio::SimpleAction::new(name, None);
            let me = Rc::downgrade(self);
            act.connect_activate(move |_, _| {
                if let Some(a) = me.upgrade() {
                    f(&a)
                }
            });
            self.window.add_action(&act);
        };
        add("add-files", Box::new(|a| a.pick_files()));
        add("add-folder", Box::new(|a| a.pick_folder()));
        add("start", Box::new(|a| a.start_queue()));
        add("clear-done", Box::new(|a| a.clear_done()));
        add("about", Box::new(dialogs::about));

        let theme = gio::SimpleAction::new_stateful("theme", Some(glib::VariantTy::STRING), &self.state.borrow().settings.theme.to_variant());
        let me = Rc::downgrade(self);
        theme.connect_activate(move |act, param| {
            let Some(v) = param.and_then(|p| p.get::<String>()) else { return };
            act.set_state(&v.to_variant());
            apply_theme(&v);
            if let Some(a) = me.upgrade() {
                let mut st = a.state.borrow_mut();
                st.settings.theme = v;
                let _ = st.settings.save();
            }
        });
        self.window.add_action(&theme);

        self.app.set_accels_for_action("win.add-files", &["<Ctrl>o"]);
        self.app.set_accels_for_action("win.add-folder", &["<Ctrl><Shift>o"]);
        self.app.set_accels_for_action("win.start", &["<Ctrl>Return"]);
        self.app.set_accels_for_action("window.close", &["<Ctrl>w", "<Ctrl>q"]);
        self.detail.setup_actions(self);
    }

    fn setup_drop(self: &Rc<Self>) {
        let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let me = Rc::downgrade(self);
        target.connect_drop(move |_, value, _, _| {
            let (Some(a), Ok(list)) = (me.upgrade(), value.get::<gdk::FileList>()) else { return false };
            a.add_paths(list.files().iter().filter_map(|f| f.path()).collect());
            true
        });
        self.window.add_controller(target);
    }

    fn pick_files(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Videos"));
        for e in probe::VIDEO_EXTENSIONS {
            filter.add_suffix(e);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dlg = gtk::FileDialog::builder().title("Add Videos").modal(true).filters(&filters).build();
        let last = self.state.borrow().settings.last_dir.clone();
        if !last.is_empty() {
            dlg.set_initial_folder(Some(&gio::File::for_path(last)));
        }
        let me = Rc::downgrade(self);
        dlg.open_multiple(Some(&self.window), gio::Cancellable::NONE, move |res| {
            let (Some(a), Ok(model)) = (me.upgrade(), res) else { return };
            let paths: Vec<PathBuf> = (0..model.n_items()).filter_map(|i| model.item(i).and_downcast::<gio::File>().and_then(|f| f.path())).collect();
            a.add_paths(paths);
        });
    }

    fn pick_folder(self: &Rc<Self>) {
        let dlg = gtk::FileDialog::builder().title("Add Folder").modal(true).build();
        let me = Rc::downgrade(self);
        dlg.select_folder(Some(&self.window), gio::Cancellable::NONE, move |res| {
            if let (Some(a), Ok(Some(p))) = (me.upgrade(), res.map(|f| f.path())) {
                a.add_paths(vec![p]);
            }
        });
    }

    // ------------------------------------------------------------------
    // Adding & probing
    // ------------------------------------------------------------------

    pub fn add_paths(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let mut files: Vec<String> = Vec::new();
        for p in paths {
            if p.is_dir() {
                files.extend(probe::scan_dir(&p));
            } else if p.is_file() {
                files.push(p.to_string_lossy().into_owned());
            }
        }
        if let Some(first) = files.first()
            && let Some(dir) = std::path::Path::new(first).parent() {
                let mut st = self.state.borrow_mut();
                st.settings.last_dir = dir.to_string_lossy().into_owned();
                let _ = st.settings.save();
            }
        let known: Vec<String> = self.state.borrow().jobs.iter().filter(|j| j.status != JobStatus::Done).map(|j| j.media.path.clone()).collect();
        files.retain(|f| {
            let canon = std::fs::canonicalize(f).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| f.clone());
            !known.contains(&canon) && !encode::is_part_file(std::path::Path::new(f))
        });
        files.dedup();
        if files.is_empty() {
            return;
        }
        let dirs: std::collections::BTreeSet<PathBuf> = files.iter().filter_map(|f| std::path::Path::new(f).parent().map(|p| p.to_path_buf())).collect();
        std::thread::spawn(move || dirs.iter().for_each(|d| encode::clean_stale_parts(d)));
        let me = Rc::downgrade(self);
        let me2 = me.clone();
        let added: Rc<RefCell<Vec<u64>>> = Rc::default();
        let added2 = added.clone();
        spawn_streaming(
            move |emit: &dyn Fn(Result<MediaInfo, String>)| {
                for f in files {
                    emit(probe::probe(&f).map_err(|e| format!("{}: {e:#}", std::path::Path::new(&f).file_name().unwrap_or_default().to_string_lossy())));
                }
            },
            move |res| {
                let Some(a) = me.upgrade() else { return };
                match res {
                    Ok(m) => added.borrow_mut().push(a.push_job(m)),
                    Err(e) => a.toast(&format!("Couldn't read {e}")),
                }
            },
            move |_| {
                // Files added together (a season folder, a multi-pick) start out selected together.
                let (Some(a), ids) = (me2.upgrade(), added2.take()) else { return };
                if ids.len() > 1 {
                    a.select_many(&ids, ids[0]);
                    a.toast(&format!("{} files added and selected — settings changes apply to all of them", ids.len()));
                }
            },
        );
    }

    fn push_job(self: &Rc<Self>, media: MediaInfo) -> u64 {
        let id = {
            let mut st = self.state.borrow_mut();
            let mut preset_id = st.settings.last_preset.clone();
            // Episodes default to the TV preset unless the user picked something else.
            if (preset_id == "movies" || preset_id == "library-hevc") && looks_like_episode(&media.file_name) {
                preset_id = "tvshows".into();
            }
            let preset = st.presets.get(&preset_id).or_else(|| st.presets.all().first()).cloned().unwrap();
            let mut config = preset.config.clone();
            if !st.settings.last_output_dir.is_empty() {
                config.output.output_dir = st.settings.last_output_dir.clone();
            }
            let id = st.next_id;
            st.next_id += 1;
            st.jobs.push(Job {
                id,
                media,
                settings: JobSettings {
                    preset_id: preset.id.clone(),
                    config,
                    audio_overrides: BTreeMap::new(),
                    sub_overrides: BTreeMap::new(),
                    trim: Trim::default(),
                    detected_crop: None,
                },
                status: JobStatus::Ready,
                progress: Default::default(),
                analysis: None,
                analysis_error: None,
                analyzing: false,
                log: Vec::new(),
                warnings: Vec::new(),
                error: None,
                output: None,
                control: None,
            });
            id
        };
        self.add_row(id);
        if self.state.borrow().selected.is_none() {
            self.select(id);
        }
        self.refresh_queue_controls();
        self.schedule_analysis();
        id
    }

    // ------------------------------------------------------------------
    // Queue sidebar
    // ------------------------------------------------------------------

    fn wire_queue(self: &Rc<Self>) {
        // Delete removes the selected files, but only while the queue has focus (not in text fields).
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string("Delete"), Some(gtk::NamedAction::new("win.remove-selected"))));
        self.queue_list.add_controller(keys);
        let me = Rc::downgrade(self);
        self.queue_list.connect_selected_rows_changed(move |list| {
            let Some(a) = me.upgrade() else { return };
            if a.syncing_selection.get() {
                return;
            }
            let ids: Vec<u64> = list.selected_rows().iter().filter_map(|r| r.widget_name().parse().ok()).collect();
            if ids.is_empty() {
                return;
            }
            // GTK can emit this while we're mid-update (state borrowed), so apply it once idle.
            glib::idle_add_local_once(move || {
                // Keep showing the same file while it stays selected; otherwise show the newest pick.
                let (prev, cur) = {
                    let st = a.state.borrow();
                    (st.selection.clone(), st.selected)
                };
                if prev == ids {
                    return;
                }
                let primary = match cur {
                    Some(c) if ids.contains(&c) && ids.len() > 1 => c,
                    _ => ids.iter().copied().find(|i| !prev.contains(i)).unwrap_or(ids[0]),
                };
                {
                    let mut st = a.state.borrow_mut();
                    st.selection = ids;
                    st.selected = Some(primary);
                }
                a.show_detail();
            });
        });
        let me = Rc::downgrade(self);
        self.queue_list.connect_row_activated(move |_, _| {
            if let Some(a) = me.upgrade() {
                a.split.set_show_content(true);
            }
        });
        let me = Rc::downgrade(self);
        self.start_btn.connect_clicked(move |_| {
            if let Some(a) = me.upgrade() {
                a.start_queue()
            }
        });
        let me = Rc::downgrade(self);
        self.stop_btn.connect_clicked(move |_| {
            if let Some(a) = me.upgrade() {
                a.stop_queue()
            }
        });
        let me = Rc::downgrade(self);
        self.pause_btn.connect_toggled(move |b| {
            let Some(a) = me.upgrade() else { return };
            if a.syncing_pause.get() {
                return;
            }
            let ctl = a.state.borrow().active_job().and_then(|j| j.control.clone());
            if let Some(ctl) = ctl
                && !ctl.set_paused(b.is_active()) {
                    a.toast("Pausing works once encoding has started (not during OCR)");
                    a.syncing_pause.set(true);
                    b.set_active(false);
                    a.syncing_pause.set(false);
                }
            a.refresh_queue_controls();
        });
    }

    fn add_row(self: &Rc<Self>, id: u64) {
        let title = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).css_classes(["heading"]).build();
        let subtitle = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim-label", "caption"]).build();
        let status = gtk::Label::builder().css_classes(["caption", "status-chip"]).valign(gtk::Align::Center).build();
        let progress = gtk::ProgressBar::builder().visible(false).css_classes(["osd"]).margin_top(4).build();
        let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).hexpand(true).build();
        text.append(&title);
        text.append(&subtitle);
        let top = gtk::Box::builder().spacing(8).build();
        top.append(&text);
        top.append(&status);
        let remove = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text("Remove from queue (Delete)").valign(gtk::Align::Center).css_classes(["flat", "circular", "row-remove"]).build();
        remove.set_action_target_value(Some(&id.to_variant()));
        remove.set_action_name(Some("win.job-remove"));
        top.append(&remove);
        let vb = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_top(6).margin_bottom(6).margin_start(4).margin_end(4).build();
        vb.append(&top);
        vb.append(&progress);
        let row = gtk::ListBoxRow::builder().child(&vb).name(id.to_string()).build();

        let menu = gio::Menu::new();
        menu.append(Some("Retry"), Some(&job_action_target("job-retry", id)));
        menu.append(Some("Show Log"), Some(&job_action_target("job-log", id)));
        menu.append(Some("Open Output Folder"), Some(&job_action_target("job-open", id)));
        menu.append(Some("Remove"), Some(&job_action_target("job-remove", id)));
        let pop = gtk::PopoverMenu::from_model(Some(&menu));
        pop.set_parent(&row);
        pop.set_has_arrow(false);
        let click = gtk::GestureClick::builder().button(3).build();
        let p2 = pop.clone();
        click.connect_pressed(move |_, _, x, y| {
            p2.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            p2.popup();
        });
        row.add_controller(click);

        self.queue_list.append(&row);
        self.rows.borrow_mut().insert(id, QueueRow { row, title, subtitle, status, progress });
        self.refresh_row(id);
    }

    pub fn refresh_row(&self, id: u64) {
        let rows = self.rows.borrow();
        let Some(r) = rows.get(&id) else { return };
        let st = self.state.borrow();
        let Some(j) = st.job(id) else { return };
        r.title.set_label(&j.media.file_name);
        r.title.set_tooltip_text(Some(&j.media.path));
        let src = match &j.media.video {
            Some(v) => format!("{}p {}", v.height, v.codec.to_uppercase()),
            None => "Audio".into(),
        };
        let sub = match (j.status, &j.output, &j.error) {
            (JobStatus::Done, Some((_, bytes)), _) => {
                let pct = (1.0 - *bytes as f64 / j.media.size_bytes.max(1) as f64) * 100.0;
                format!("{} → {} ({}{:.0}%)", format_bytes(j.media.size_bytes), format_bytes(*bytes), if pct >= 0.0 { "−" } else { "+" }, pct.abs())
            }
            (JobStatus::Failed, _, Some(e)) => e.lines().next().unwrap_or("").to_string(),
            (s, _, _) if s.is_active() => {
                let p = &j.progress;
                if !p.detail.is_empty() {
                    p.detail.clone()
                } else {
                    let eta = p.eta_secs.map(|e| format!(" · {} left", format_duration(e))).unwrap_or_default();
                    format!("{:.0}%{}{}", p.percent, if p.speed.is_empty() { String::new() } else { format!(" · {}", p.speed) }, eta)
                }
            }
            _ => {
                let plan = plan::build(&j.media, &j.settings, &self.caps, &Default::default());
                format!("{src} · {} → ~{}", format_bytes(j.media.size_bytes), format_bytes(plan.est_bytes))
            }
        };
        r.subtitle.set_label(&sub);
        r.subtitle.set_tooltip_text(Some(&sub));
        let paused = j.control.as_ref().is_some_and(|c| c.is_paused());
        let (label, class) = match j.status {
            JobStatus::Ready if j.analyzing => ("Analyzing", "accent"),
            JobStatus::Ready => ("Ready", ""),
            JobStatus::Ocr => ("OCR", "accent"),
            JobStatus::Encoding if paused => ("Paused", "warning"),
            JobStatus::Encoding => ("Encoding", "accent"),
            JobStatus::Verifying => ("Checking", "accent"),
            JobStatus::Done => ("Done", "success"),
            JobStatus::Failed => ("Failed", "error"),
            JobStatus::Cancelled => ("Stopped", "warning"),
        };
        r.status.set_label(label);
        for c in ["accent", "success", "error", "warning"] {
            r.status.remove_css_class(c);
        }
        if !class.is_empty() {
            r.status.add_css_class(class);
        }
        r.progress.set_visible(j.status.is_active());
        r.progress.set_fraction(j.progress.percent / 100.0);
    }

    pub fn refresh_queue_controls(&self) {
        let st = self.state.borrow();
        let ready = st.jobs.iter().filter(|j| j.status == JobStatus::Ready).count();
        let done = st.jobs.iter().filter(|j| j.status == JobStatus::Done).count();
        let failed = st.jobs.iter().filter(|j| j.status == JobStatus::Failed).count();
        let running = st.queue_running;
        self.queue_stack.set_visible_child_name(if st.jobs.is_empty() { "empty" } else { "list" });
        self.start_btn.set_visible(!running);
        self.start_btn.set_sensitive(ready > 0);
        self.start_btn.set_label(if ready > 1 { "Start Queue" } else { "Start" });
        self.pause_btn.set_visible(running);
        self.stop_btn.set_visible(running);
        let paused = st.active_job().and_then(|j| j.control.as_ref()).is_some_and(|c| c.is_paused());
        self.syncing_pause.set(true);
        self.pause_btn.set_active(paused);
        self.syncing_pause.set(false);
        self.pause_btn.set_icon_name(if paused { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" });
        self.pause_btn.set_tooltip_text(Some(if paused { "Resume" } else { "Pause" }));
        let mut parts = Vec::new();
        if ready > 0 {
            parts.push(format!("{ready} ready"));
        }
        if done > 0 {
            parts.push(format!("{done} done"));
        }
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        self.queue_summary.set_label(&if parts.is_empty() { "Queue is empty".to_string() } else { parts.join(" · ") });
        self.queue_summary.set_visible(!st.jobs.is_empty());
    }

    pub fn select(self: &Rc<Self>, id: u64) {
        self.select_many(&[id], id);
    }

    /// Select `ids` in the queue and show `primary`'s details.
    pub fn select_many(self: &Rc<Self>, ids: &[u64], primary: u64) {
        {
            let mut st = self.state.borrow_mut();
            st.selection = ids.to_vec();
            st.selected = Some(primary);
        }
        self.syncing_selection.set(true);
        self.queue_list.unselect_all();
        for id in ids {
            if let Some(r) = self.rows.borrow().get(id) {
                self.queue_list.select_row(Some(&r.row));
            }
        }
        self.syncing_selection.set(false);
        self.show_detail();
    }

    pub fn remove_job(self: &Rc<Self>, id: u64) {
        let active = self.state.borrow().job(id).is_some_and(|j| j.status.is_active());
        if active {
            self.toast("Stop the job before removing it");
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            let pos = st.jobs.iter().position(|j| j.id == id);
            st.jobs.retain(|j| j.id != id);
            st.selection.retain(|s| *s != id);
            if st.selected == Some(id) {
                st.selected = st.selection.first().copied().or_else(|| pos.and_then(|p| st.jobs.get(p.min(st.jobs.len().saturating_sub(1)))).map(|j| j.id));
            }
        }
        if let Some(r) = self.rows.borrow_mut().remove(&id) {
            self.queue_list.remove(&r.row);
        }
        let (sel, selection) = { let st = self.state.borrow(); (st.selected, st.selection.clone()) };
        match sel {
            Some(s) if selection.len() > 1 => self.select_many(&selection, s),
            Some(s) => self.select(s),
            None => self.show_detail(),
        }
        self.refresh_queue_controls();
    }

    fn clear_done(self: &Rc<Self>) {
        let ids: Vec<u64> = self.state.borrow().jobs.iter().filter(|j| j.status == JobStatus::Done).map(|j| j.id).collect();
        for id in ids {
            self.remove_job(id);
        }
    }

    // ------------------------------------------------------------------
    // Analysis (runs automatically, one file at a time)
    // ------------------------------------------------------------------

    pub fn schedule_analysis(self: &Rc<Self>) {
        if self.analysis_running.get() {
            return;
        }
        let next = {
            let st = self.state.borrow();
            st.jobs.iter().find(|j| j.status == JobStatus::Ready && j.needs_analysis()).map(|j| (j.id, j.media.clone(), j.settings.config.clone()))
        };
        let Some((id, media, cfg)) = next else { return };
        self.run_analysis(id, media, cfg);
    }

    pub fn run_analysis(self: &Rc<Self>, id: u64, media: MediaInfo, cfg: EncodingConfig) {
        self.analysis_running.set(true);
        if let Some(j) = self.state.borrow_mut().job_mut(id) {
            j.analyzing = true;
        }
        self.refresh_row(id);
        self.detail_refresh_analysis();
        let caps = self.caps.clone();
        let me = Rc::downgrade(self);
        let me2 = me.clone();
        spawn_streaming(
            move |emit: &dyn Fn(String)| analyze::analyze(&media, &cfg, &caps, &Cancel::new(), &mut |m| emit(m.to_string())),
            move |msg| {
                if let Some(a) = me.upgrade()
                    && a.state.borrow().selected == Some(id) {
                        a.detail.analysis_status.set_label(&msg);
                    }
            },
            move |res| {
                let Some(a) = me2.upgrade() else { return };
                a.analysis_running.set(false);
                if let Some(j) = a.state.borrow_mut().job_mut(id) {
                    j.analyzing = false;
                    match res {
                        Ok(an) => {
                            j.settings.detected_crop = an.crop;
                            j.analysis = Some(an);
                        }
                        Err(e) => j.analysis_error = Some(format!("{e:#}")),
                    }
                }
                a.refresh_row(id);
                if a.state.borrow().selected == Some(id) {
                    a.detail_refresh_analysis();
                    a.refresh_plan();
                }
                a.schedule_analysis();
                a.advance_queue();
            },
        );
    }

    // ------------------------------------------------------------------
    // Encoding queue
    // ------------------------------------------------------------------

    pub fn current_plan(&self) -> Option<Plan> {
        let st = self.state.borrow();
        let j = st.selected_job()?;
        Some(plan::build(&j.media, &j.settings, &self.caps, &Default::default()))
    }

    fn start_queue(self: &Rc<Self>) {
        // Refuse to start jobs that can't work, and say why.
        let blocked: Vec<String> = {
            let st = self.state.borrow();
            st.jobs
                .iter()
                .filter(|j| j.status == JobStatus::Ready)
                .filter_map(|j| {
                    let p = plan::build(&j.media, &j.settings, &self.caps, &Default::default());
                    p.errors.first().map(|e| format!("{}: {e}", j.media.file_name))
                })
                .collect()
        };
        if let Some(first) = blocked.first() {
            self.toast(&format!("Can't start — {first}"));
            return;
        }
        self.state.borrow_mut().queue_running = true;
        self.refresh_queue_controls();
        self.advance_queue();
    }

    /// Stop everything, wait (max 4s) for the worker to remove its unfinished file, then run `then`.
    pub fn stop_and_then(self: &Rc<Self>, then: Box<dyn Fn(&Rc<App>)>) {
        self.stop_queue();
        let a = self.clone();
        let t0 = std::time::Instant::now();
        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            if a.state.borrow().active_job().is_some() && t0.elapsed() < std::time::Duration::from_secs(4) {
                return glib::ControlFlow::Continue;
            }
            crate::proc::kill_all();
            encode::remove_live_parts();
            then(&a);
            glib::ControlFlow::Break
        });
    }

    pub fn stop_queue(self: &Rc<Self>) {
        let ctl = {
            let mut st = self.state.borrow_mut();
            st.queue_running = false;
            st.active_job().and_then(|j| j.control.clone())
        };
        if let Some(c) = ctl {
            c.stop();
        }
        self.refresh_queue_controls();
    }

    pub fn advance_queue(self: &Rc<Self>) {
        let next = {
            let st = self.state.borrow();
            if !st.queue_running || st.active_job().is_some() {
                return;
            }
            match st.jobs.iter().find(|j| j.status == JobStatus::Ready) {
                // Wait for crop detection so the encode matches what the preview showed.
                Some(j) if j.needs_analysis() && j.settings.config.filters.auto_crop => {
                    drop(st);
                    self.schedule_analysis();
                    return;
                }
                Some(j) => Some(j.id),
                None => None,
            }
        };
        match next {
            Some(id) => self.run_encode(id),
            None => self.queue_finished(),
        }
    }

    fn queue_finished(self: &Rc<Self>) {
        let (done, failed, notify) = {
            let mut st = self.state.borrow_mut();
            st.queue_running = false;
            (
                st.jobs.iter().filter(|j| j.status == JobStatus::Done).count(),
                st.jobs.iter().filter(|j| j.status == JobStatus::Failed).count(),
                st.settings.notify_when_done,
            )
        };
        self.refresh_queue_controls();
        let msg = if failed > 0 { format!("Queue finished: {done} done, {failed} failed") } else { format!("Queue finished: {done} done") };
        self.toast(&msg);
        if notify && !self.window.is_active() {
            let n = gio::Notification::new("Transcodr");
            n.set_body(Some(&msg));
            self.app.send_notification(Some("queue-done"), &n);
        }
    }

    fn run_encode(self: &Rc<Self>, id: u64) {
        let ctl = Control::new();
        let (media, settings) = {
            let mut st = self.state.borrow_mut();
            let Some(j) = st.job_mut(id) else { return };
            j.status = JobStatus::Encoding;
            j.error = None;
            j.warnings.clear();
            j.output = None;
            j.progress = encode::Progress { detail: "Starting…".into(), ..Default::default() };
            j.control = Some(ctl.clone());
            j.push_log(format!("=== {} ===", j.media.file_name));
            (j.media.clone(), j.settings.clone()) // frozen copy: later UI edits can't leak into a running job
        };
        self.refresh_row(id);
        self.refresh_queue_controls();
        self.show_detail_if_selected(id);
        let caps = self.caps.clone();
        let me = Rc::downgrade(self);
        let me2 = me.clone();
        spawn_streaming(
            move |emit: &dyn Fn(Event)| encode::run_job(&media, &settings, &caps, &ctl, emit),
            move |ev| {
                if let Some(a) = me.upgrade() {
                    a.on_job_event(id, ev)
                }
            },
            move |_| {
                if let Some(a) = me2.upgrade() {
                    a.advance_queue();
                }
            },
        );
    }

    fn on_job_event(self: &Rc<Self>, id: u64, ev: Event) {
        let mut status_changed = false;
        let mut toast = None;
        {
            let mut st = self.state.borrow_mut();
            let Some(j) = st.job_mut(id) else { return };
            match ev {
                Event::Status(s) => {
                    j.status = s;
                    j.progress = Default::default();
                    status_changed = true;
                }
                Event::Progress(p) => j.progress = p,
                Event::Log(l) => {
                    j.push_log(l);
                    drop(st);
                    self.detail.append_log_if_open(id, &self.state.borrow());
                    return;
                }
                Event::Warning(w) => {
                    j.push_log(format!("WARNING: {w}"));
                    j.warnings.push(w);
                    status_changed = true;
                }
                Event::Done { path, bytes } => {
                    j.push_log(format!("=== Done: {} ({}) ===", path.display(), format_bytes(bytes)));
                    j.status = JobStatus::Done;
                    j.output = Some((path, bytes));
                    j.control = None;
                    status_changed = true;
                }
                Event::Failed(e) => {
                    j.push_log(format!("=== Failed: {e} ==="));
                    toast = Some(format!("{} failed — see its log", j.media.file_name));
                    j.status = JobStatus::Failed;
                    j.error = Some(e);
                    j.control = None;
                    status_changed = true;
                }
                Event::Cancelled => {
                    j.push_log("=== Stopped ===".into());
                    j.status = JobStatus::Cancelled;
                    j.control = None;
                    status_changed = true;
                }
            }
        }
        self.refresh_row(id);
        if status_changed {
            self.refresh_queue_controls();
            self.show_detail_if_selected(id);
        } else if self.state.borrow().selected == Some(id) {
            self.detail_refresh_progress();
        }
        if let Some(t) = toast {
            self.toast(&t);
        }
    }

    pub fn retry_job(self: &Rc<Self>, id: u64) {
        if let Some(j) = self.state.borrow_mut().job_mut(id)
            && matches!(j.status, JobStatus::Failed | JobStatus::Cancelled | JobStatus::Done) {
                j.status = JobStatus::Ready;
                j.error = None;
                j.progress = Default::default();
            }
        self.refresh_row(id);
        self.refresh_queue_controls();
        self.show_detail_if_selected(id);
    }

    fn show_detail_if_selected(self: &Rc<Self>, id: u64) {
        if self.state.borrow().selected == Some(id) {
            self.show_detail();
        }
    }

    // ------------------------------------------------------------------
    // Closing
    // ------------------------------------------------------------------

    fn on_close_request(self: &Rc<Self>, w: &adw::ApplicationWindow) -> glib::Propagation {
        {
            let mut st = self.state.borrow_mut();
            st.settings.window_width = w.default_width();
            st.settings.window_height = w.default_height();
            let _ = st.settings.save();
        }
        let busy = self.state.borrow().active_job().map(|j| j.media.file_name.clone());
        let Some(name) = busy else { return glib::Propagation::Proceed };
        let dlg = adw::AlertDialog::new(Some("Stop Encoding?"), Some(&format!("“{name}” is still being encoded. Quitting stops it and deletes the unfinished file.")));
        dlg.add_responses(&[("cancel", "Keep Encoding"), ("quit", "Stop and Quit")]);
        dlg.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));
        let me = Rc::downgrade(self);
        dlg.connect_response(Some("quit"), move |_, _| {
            if let Some(a) = me.upgrade() {
                a.stop_and_then(Box::new(|a| a.window.destroy()));
            }
        });
        dlg.present(Some(w));
        glib::Propagation::Stop
    }
}

fn apply_theme(theme: &str) {
    adw::StyleManager::default().set_color_scheme(match theme {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
}

fn main_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let style = gio::Menu::new();
    style.append(Some("Follow System"), Some("win.theme::system"));
    style.append(Some("Light"), Some("win.theme::light"));
    style.append(Some("Dark"), Some("win.theme::dark"));
    menu.append_section(Some("Appearance"), &style);
    let q = gio::Menu::new();
    q.append(Some("Clear Finished"), Some("win.clear-done"));
    menu.append_section(None, &q);
    let about = gio::Menu::new();
    about.append(Some("About Transcodr"), Some("win.about"));
    menu.append_section(None, &about);
    menu
}

/// Development aid: `TRANSCODR_SNAPSHOT=/dir/prefix transcodr files…` renders every tab in
/// light and dark to PNGs and exits; with `TRANSCODR_SNAPSHOT_ENCODE=1` it starts the queue and
/// captures the overview while encoding. Works on any GDK backend (e.g. headless broadway).
fn snapshot_mode(app: &Rc<App>) {
    let Ok(prefix) = std::env::var("TRANSCODR_SNAPSHOT") else { return };
    let encode = std::env::var_os("TRANSCODR_SNAPSHOT_ENCODE").is_some();
    let shots: Vec<(String, String)> = if encode {
        (0..8).map(|i| ("dark".to_string(), format!("overview{i}"))).collect()
    } else {
        ["light", "dark"].iter().flat_map(|t| ["overview", "video", "audio", "subs", "output"].map(move |p| (t.to_string(), p.to_string()))).collect()
    };
    let a = app.clone();
    glib::timeout_add_local_once(std::time::Duration::from_secs(5), move || {
        if std::env::var_os("TRANSCODR_SNAPSHOT_POKE").is_some() {
            a.detail.snapshot_poke();
        }
        if std::env::var_os("TRANSCODR_SNAPSHOT_POKE_SUB").is_some() {
            a.detail.snapshot_poke_sub();
            for j in &a.state.borrow().jobs {
                let p = plan::build(&j.media, &j.settings, &a.caps, &Default::default());
                let subs: Vec<String> = p.subs.iter().map(|s| format!("{}={:?}", s.src.language, s.ov.action)).collect();
                eprintln!("SUB-CHECK {}: {}", j.media.file_name, subs.join(" "));
            }
        }
        if std::env::var_os("TRANSCODR_SNAPSHOT_REMOVE").is_some() {
            let w = &a.window;
            let n0 = a.state.borrow().jobs.len();
            gtk::prelude::WidgetExt::activate_action(w, "win.job-remove", Some(&1u64.to_variant())).ok();
            let n1 = a.state.borrow().jobs.len();
            gtk::prelude::WidgetExt::activate_action(w, "win.remove-selected", None).ok();
            let n2 = a.state.borrow().jobs.len();
            eprintln!("REMOVE-CHECK jobs: start={n0} after job-remove(1)={n1} after remove-selected={n2} rows={}", a.rows.borrow().len());
        }
        if encode {
            gtk::prelude::WidgetExt::activate_action(&a.window, "win.start", None).ok();
        }
        let step = Rc::new(Cell::new(0usize));
        let pending = Rc::new(Cell::new(false));
        let a2 = a.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(if encode { 2500 } else { 800 }), move || {
            let i = step.get();
            if pending.get() {
                let (theme, tab) = &shots[i];
                let w = &a2.window;
                let paintable = gtk::WidgetPaintable::new(Some(w));
                let snap = gtk::Snapshot::new();
                paintable.snapshot(&snap, w.width() as f64, w.height() as f64);
                match (snap.to_node(), w.native().and_then(|n| n.renderer())) {
                    (Some(node), Some(r)) => {
                        if let Err(e) = r.render_texture(&node, None).save_to_png(format!("{prefix}-{theme}-{tab}.png")) {
                            eprintln!("snapshot {theme}-{tab}: {e}");
                        }
                        pending.set(false);
                        step.set(i + 1);
                    }
                    _ => return glib::ControlFlow::Continue, // not drawn yet; retry next tick
                }
            }
            let i = step.get();
            if i == shots.len() {
                a2.stop_and_then(Box::new(|a| a.app.quit()));
                return glib::ControlFlow::Break;
            }
            let (theme, tab) = &shots[i];
            apply_theme(theme);
            a2.detail.stack.set_visible_child_name(tab.trim_end_matches(|c: char| c.is_ascii_digit()));
            pending.set(true);
            glib::ControlFlow::Continue
        });
    });
}

/// `Show.S01E02`, `show s1e2`, `Show 1x02`
pub fn looks_like_episode(name: &str) -> bool {
    let b = name.to_ascii_lowercase().into_bytes();
    let digits = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    (0..b.len()).any(|i| {
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if !boundary {
            return false;
        }
        if b[i] == b's' {
            let n = digits(i + 1);
            (1..=2).contains(&n) && b.get(i + 1 + n) == Some(&b'e') && digits(i + 2 + n) >= 1
        } else if b[i].is_ascii_digit() {
            let n = digits(i);
            n <= 2 && b.get(i + n) == Some(&b'x') && digits(i + n + 1) == 2
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn episode_names() {
        for yes in ["Show.S01E02.mkv", "show s1e2 720p.mkv", "Show - 1x02 - Title.mkv", "The.Office.US.S09E23.mkv"] {
            assert!(super::looks_like_episode(yes), "{yes}");
        }
        for no in ["Movie (2024).mkv", "Se7en.1995.mkv", "2001.A.Space.Odyssey.mkv", "Movie.1920x1080.mkv"] {
            assert!(!super::looks_like_episode(no), "{no}");
        }
    }
}

#[cfg(test)]
mod action_target_tests {
    use gtk::gio;

    #[test]
    fn job_menu_targets_are_u64() {
        let (_, bare) = gio::Action::parse_detailed_name("win.job-remove(5)").unwrap();
        assert_eq!(bare.unwrap().type_().as_str(), "i", "a bare number parses as int32");
        let (_, typed) = gio::Action::parse_detailed_name(&super::job_action_target("job-remove", 5)).unwrap();
        assert_eq!(typed.unwrap().get::<u64>(), Some(5));
    }
}

/// Detailed action name for a per-job action; the target must be typed as uint64
/// (a bare number would parse as int32 and GTK would disable the menu item).
pub fn job_action_target(action: &str, id: u64) -> String {
    format!("win.{action}(uint64 {id})")
}
