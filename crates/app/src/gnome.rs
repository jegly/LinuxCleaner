//! GNOME privacy settings. These are normal GSettings keys, the same ones
//! GNOME Settings changes, so they need no root.

use adw::prelude::*;
use gtk::{gio, glib};

struct Tweak {
    schema: &'static str,
    key: &'static str,
    title: &'static str,
    /// The key means "disable", so the switch shows the opposite.
    invert: bool,
}

const fn t(schema: &'static str, key: &'static str, title: &'static str, invert: bool) -> Tweak {
    Tweak { schema, key, title, invert }
}

const PRIVACY: &str = "org.gnome.desktop.privacy";

const GROUPS: &[(&str, &[Tweak])] = &[
    (
        "History",
        &[
            t(PRIVACY, "remember-recent-files", "Remember recently used files", false),
            t(PRIVACY, "remember-app-usage", "Remember app usage", false),
            t(PRIVACY, "remove-old-trash-files", "Empty old trash automatically", false),
            t(PRIVACY, "remove-old-temp-files", "Delete old temporary files automatically", false),
            t("org.gnome.desktop.thumbnailers", "disable-all", "Make thumbnails", true),
        ],
    ),
    (
        "Reporting",
        &[
            t(PRIVACY, "send-software-usage-stats", "Send usage statistics", false),
            t(PRIVACY, "report-technical-problems", "Report technical problems", false),
        ],
    ),
    (
        "Lock screen",
        &[
            t("org.gnome.desktop.notifications", "show-in-lock-screen", "Show notifications on the lock screen", false),
            t(PRIVACY, "usb-protection", "Block new USB devices while locked", false),
        ],
    ),
    (
        "Devices and search",
        &[
            t(PRIVACY, "disable-camera", "Allow camera", true),
            t(PRIVACY, "disable-microphone", "Allow microphone", true),
            t("org.gnome.system.location", "enabled", "Location services", false),
            t("org.gnome.desktop.search-providers", "disable-external", "Search results from apps", true),
        ],
    ),
];

fn has_bool_key(source: &gio::SettingsSchemaSource, schema: &str, key: &str) -> bool {
    source
        .lookup(schema, true)
        .filter(|s| s.has_key(key))
        .map(|s| s.key(key).value_type() == *glib::VariantTy::BOOLEAN)
        .unwrap_or(false)
}

pub fn page() -> gtk::Widget {
    let page = adw::PreferencesPage::new();
    let Some(source) = gio::SettingsSchemaSource::default() else {
        return page.upcast();
    };
    for (title, tweaks) in GROUPS {
        let group = adw::PreferencesGroup::new();
        group.set_title(title);
        let mut any = false;
        for tw in *tweaks {
            if !has_bool_key(&source, tw.schema, tw.key) {
                continue;
            }
            let row = adw::SwitchRow::new();
            row.set_title(tw.title);
            let settings = gio::Settings::new(tw.schema);
            let flags = if tw.invert {
                gio::SettingsBindFlags::DEFAULT | gio::SettingsBindFlags::INVERT_BOOLEAN
            } else {
                gio::SettingsBindFlags::DEFAULT
            };
            settings.bind(tw.key, &row, "active").flags(flags).build();
            group.add(&row);
            any = true;
        }
        if any {
            page.add(&group);
        }
    }
    page.upcast()
}
