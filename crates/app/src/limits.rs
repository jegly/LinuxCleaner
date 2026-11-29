//! Journal size and age limits, written by the helper to a journald
//! drop-in file.

use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};
use linuxcleaner_core::protocol::{Op, Request, Retention, JOURNALD_DROPIN};

use crate::broker::{Client, HelperError};

fn current() -> Retention {
    let mut r = Retention::default();
    let Ok(text) = std::fs::read_to_string(JOURNALD_DROPIN) else { return r };
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("SystemMaxUse=") {
            r.max_use_mb = v.trim_end_matches('M').parse().ok();
        } else if let Some(v) = line.strip_prefix("MaxRetentionSec=") {
            r.max_age_days = v.trim_end_matches("day").parse().ok();
        } else if line == "Storage=volatile" {
            r.volatile = true;
        }
    }
    r
}

fn send(toasts: &adw::ToastOverlay, client: &Arc<Client>, op: Op, done: &'static str) {
    let client = client.clone();
    let toasts = toasts.clone();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || client.request(&Request::new(op))).await;
        let msg = match result {
            Ok(Ok(resp)) if resp.ok => done.to_string(),
            Ok(Ok(resp)) => resp.error.unwrap_or_else(|| "Failed".into()),
            Ok(Err(HelperError::Cancelled)) => "Cancelled".into(),
            Ok(Err(HelperError::Failed(e))) => e,
            Err(_) => "Failed".into(),
        };
        toasts.add_toast(adw::Toast::new(&msg));
    });
}

pub fn page(toasts: &adw::ToastOverlay, client: Arc<Client>) -> gtk::Widget {
    let cur = current();
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    group.set_title("systemd journal");

    let size_on = adw::SwitchRow::new();
    size_on.set_title("Limit size");
    size_on.set_active(cur.max_use_mb.is_some());
    let size = adw::SpinRow::with_range(16.0, 100_000.0, 16.0);
    size.set_title("Maximum size in MB");
    size.set_value(f64::from(cur.max_use_mb.unwrap_or(200)));
    size_on.bind_property("active", &size, "sensitive").sync_create().build();

    let age_on = adw::SwitchRow::new();
    age_on.set_title("Limit age");
    age_on.set_active(cur.max_age_days.is_some());
    let age = adw::SpinRow::with_range(1.0, 3650.0, 1.0);
    age.set_title("Maximum age in days");
    age.set_value(f64::from(cur.max_age_days.unwrap_or(7)));
    age_on.bind_property("active", &age, "sensitive").sync_create().build();

    let volatile = adw::SwitchRow::new();
    volatile.set_title("Keep the journal in memory only");
    volatile.set_subtitle("Lost at every reboot");
    volatile.set_active(cur.volatile);

    group.add(&size_on);
    group.add(&size);
    group.add(&age_on);
    group.add(&age);
    group.add(&volatile);
    page.add(&group);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_margin_top(12);
    let remove = gtk::Button::with_label("Remove limits");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    buttons.append(&remove);
    buttons.append(&apply);
    group.add(&buttons);

    {
        let toasts = toasts.clone();
        let client = client.clone();
        apply.connect_clicked(move |_| {
            let retention = Retention {
                max_use_mb: size_on.is_active().then(|| size.value() as u32),
                max_age_days: age_on.is_active().then(|| age.value() as u32),
                volatile: volatile.is_active(),
            };
            send(&toasts, &client, Op::SetRetention { retention }, "Journal limits saved");
        });
    }
    {
        let toasts = toasts.clone();
        remove.connect_clicked(move |_| {
            send(&toasts, &client, Op::ClearRetention, "Journal limits removed");
        });
    }
    page.upcast()
}
