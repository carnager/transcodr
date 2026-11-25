//! Small UI helpers.

use adw::prelude::*;
use gtk::glib;

/// Run `work` on a worker thread and hand its result to `done` on the GTK main thread.
pub fn spawn_bg<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            done(v);
        }
    });
}

/// Like `spawn_bg`, but the worker can stream messages to the main thread while it runs.
pub fn spawn_streaming<M: Send + 'static, T: Send + 'static>(
    work: impl FnOnce(&dyn Fn(M)) -> T + Send + 'static,
    on_msg: impl Fn(M) + 'static,
    done: impl FnOnce(T) + 'static,
) {
    enum Out<M, T> {
        Msg(M),
        Done(T),
    }
    let (tx, rx) = async_channel::unbounded::<Out<M, T>>();
    std::thread::spawn(move || {
        let tx2 = tx.clone();
        let r = work(&move |m| {
            let _ = tx2.send_blocking(Out::Msg(m));
        });
        let _ = tx.send_blocking(Out::Done(r));
    });
    glib::spawn_future_local(async move {
        let mut done = Some(done);
        while let Ok(o) = rx.recv().await {
            match o {
                Out::Msg(m) => on_msg(m),
                Out::Done(t) => {
                    if let Some(d) = done.take() {
                        d(t);
                    }
                    break;
                }
            }
        }
    });
}

/// An `adw::ComboRow` paired with the machine ids behind its labels.
#[derive(Clone)]
pub struct Choice {
    pub row: adw::ComboRow,
    ids: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl Choice {
    pub fn new(title: &str, items: &[(&str, &str)]) -> Self {
        let labels: Vec<&str> = items.iter().map(|(_, l)| *l).collect();
        let row = adw::ComboRow::builder().title(title).model(&gtk::StringList::new(&labels)).build();
        Self { row, ids: std::rc::Rc::new(std::cell::RefCell::new(items.iter().map(|(i, _)| i.to_string()).collect())) }
    }
    pub fn subtitle(self, s: &str) -> Self {
        self.row.set_subtitle(s);
        self
    }
    pub fn set(&self, id: &str) {
        if let Some(i) = self.ids.borrow().iter().position(|x| x == id)
            && self.row.selected() != i as u32 {
                self.row.set_selected(i as u32);
            }
    }
    pub fn on_change(&self, f: impl Fn(String) + 'static) {
        let ids = self.ids.clone();
        self.row.connect_selected_notify(move |r| {
            let id = ids.borrow().get(r.selected() as usize).cloned();
            if let Some(id) = id {
                f(id);
            }
        });
    }
}

pub fn switch_row(title: &str, subtitle: &str) -> adw::SwitchRow {
    let r = adw::SwitchRow::builder().title(title).build();
    if !subtitle.is_empty() {
        r.set_subtitle(subtitle);
    }
    r
}

pub fn spin_row(title: &str, min: f64, max: f64, step: f64) -> adw::SpinRow {
    let r = adw::SpinRow::with_range(min, max, step);
    r.set_title(title);
    r
}

pub fn group(title: &str, description: &str) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::builder().title(title).build();
    if !description.is_empty() {
        g.set_description(Some(description));
    }
    g
}

pub fn markup_escape(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

impl Choice {
    /// Replace the options (keeps the same row and change handler).
    pub fn set_items(&self, items: &[(&str, &str)]) {
        let labels: Vec<&str> = items.iter().map(|(_, l)| *l).collect();
        *self.ids.borrow_mut() = items.iter().map(|(i, _)| i.to_string()).collect();
        self.row.set_model(Some(&gtk::StringList::new(&labels)));
    }
}
