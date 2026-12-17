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
    let app = gtk::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name("pdfv");
        window::load_css();
        tts::prune_cache();
    });
    app.connect_activate(|app| {
        window::Window::new(app).win.present();
    });
    app.connect_open(|app, files, _| {
        for f in files {
            let w = window::Window::new(app);
            w.win.present();
            w.open(f.clone());
        }
    });
    app.run()
}
