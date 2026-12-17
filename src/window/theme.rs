//! System dark/light preference detection (for Theme::Auto).
//! Queries the XDG Desktop Portal (`org.freedesktop.portal.Settings`) asynchronously
//! and listens for live `SettingChanged` updates, falling back gracefully to GTK settings.

use gtk::{gio, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Extract a `u32` from arbitrarily nested D-Bus tuple/variant wrappers.
fn extract_u32(v: &glib::Variant) -> Option<u32> {
    if v.is_type(glib::VariantTy::UINT32) {
        return v.get::<u32>();
    }
    if v.is_type(glib::VariantTy::VARIANT) {
        return v.get::<glib::Variant>().and_then(|inner| extract_u32(&inner));
    }
    if v.is_container() && v.n_children() > 0 {
        return extract_u32(&v.child_value(0));
    }
    None
}

/// Fallback heuristic from GTK settings when the XDG portal is unavailable or returns "no preference".
fn gtk_fallback_dark() -> bool {
    let Some(s) = gtk::Settings::default() else { return false };
    if let Some(name) = s.gtk_theme_name()
        && name.to_ascii_lowercase().contains("dark")
    {
        return true;
    }
    s.is_gtk_application_prefer_dark_theme()
}

type ThemeCb = Rc<dyn Fn(bool)>;

pub struct SystemTheme {
    dark: Cell<bool>,
    /// Keep the D-Bus proxy alive so `SettingChanged` signals keep arriving.
    proxy: RefCell<Option<gio::DBusProxy>>,
    on_change: RefCell<Option<ThemeCb>>,
}

impl SystemTheme {
    pub fn new() -> Rc<Self> {
        let this = Rc::new(Self {
            dark: Cell::new(gtk_fallback_dark()),
            proxy: RefCell::new(None),
            on_change: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        glib::spawn_future_local(async move {
            let Ok(proxy) = gio::DBusProxy::for_bus_future(
                gio::BusType::Session,
                gio::DBusProxyFlags::NONE,
                None,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
            )
            .await
            else {
                return;
            };
            let Some(st) = weak.upgrade() else { return };

            // Initial query.
            if let Ok(val) = proxy
                .call_future(
                    "Read",
                    Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
                    gio::DBusCallFlags::NONE,
                    1000,
                )
                .await
                && let Some(scheme) = extract_u32(&val)
            {
                st.apply_scheme(scheme);
            }

            // Live updates when the user toggles OS dark mode.
            let (tx, rx) = async_channel::unbounded::<u32>();
            proxy.connect_g_signal(move |_, _, signal, params| {
                if signal != "SettingChanged" || params.n_children() < 3 {
                    return;
                }
                let ns = params.child_value(0).get::<String>();
                let key = params.child_value(1).get::<String>();
                if ns.as_deref() == Some("org.freedesktop.appearance")
                    && key.as_deref() == Some("color-scheme")
                    && let Some(scheme) = extract_u32(&params.child_value(2))
                {
                    let _ = tx.try_send(scheme);
                }
            });
            *st.proxy.borrow_mut() = Some(proxy);
            let w2 = Rc::downgrade(&st);
            glib::spawn_future_local(async move {
                while let Ok(scheme) = rx.recv().await {
                    let Some(st) = w2.upgrade() else { break };
                    st.apply_scheme(scheme);
                }
            });
        });
        this
    }

    pub fn is_dark(&self) -> bool {
        self.dark.get()
    }

    pub fn connect_changed(&self, f: impl Fn(bool) + 'static) {
        *self.on_change.borrow_mut() = Some(Rc::new(f));
    }

    fn apply_scheme(&self, scheme: u32) {
        // XDG spec: 1 = prefer dark, 2 = prefer light, 0 = no preference.
        let dark = match scheme {
            1 => true,
            2 => false,
            _ => gtk_fallback_dark(),
        };
        if self.dark.replace(dark) != dark
            && let Some(cb) = self.on_change.borrow().clone()
        {
            cb(dark);
        }
    }
}
