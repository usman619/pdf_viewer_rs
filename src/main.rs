mod audio;
mod cache;
mod highlights;
mod loader;
mod pdf;
mod render;
mod store;
mod tts;
mod view;
mod window;

use gtk::prelude::*;
use gtk::{gio, glib};

const APP_ID: &str = "io.github.pdfv.Viewer";

fn main() -> glib::ExitCode {
    let mut flags = gio::ApplicationFlags::HANDLES_OPEN;
    if std::env::var_os("PDFV_NON_UNIQUE").is_some() {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = gtk::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name("pdfv");
        window::load_css();
        tts::prune_cache();
    });
    app.connect_activate(|app| {
        window::Window::new(app).win.present();
    });
    app.connect_open(|app, files, _| {
        let w = window::Window::existing(app).unwrap_or_else(|| window::Window::new(app));
        w.win.present();
        for f in files {
            w.open(f.clone());
        }
    });
    app.run()
}
