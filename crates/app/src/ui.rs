use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};
use linuxcleaner_core::protocol::{Op, Request, SystemAction};
use linuxcleaner_core::safefs::Root;
use linuxcleaner_core::util::format_size;

use crate::broker::{Client, HelperError};
use crate::home;
use crate::items::{self, Item, Kind, Section};

const CSS: &str = include_str!("style.css");
const OVERVIEW: &str = "overview";
const GNOME: &str = "gnome";
const LIMITS: &str = "limits";
const PREVIEW_LINES_PER_ITEM: usize = 300;

pub fn run(client: Client) -> glib::ExitCode {
    let app = adw::Application::builder().application_id(crate::APP_ID).build();
    let client = Arc::new(client);
    app.connect_startup(|app| {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        let about = gio::SimpleAction::new("about", None);
        let app_ref = app.clone();
        about.connect_activate(move |_, _| {
            let dialog = adw::AboutDialog::builder()
                .application_name("LinuxCleaner")
                .application_icon(crate::APP_ID)
                .developer_name("jegly")
                .version(env!("CARGO_PKG_VERSION"))
                .license_type(gtk::License::Gpl30)
                .website("https://github.com/jegly/LinuxCleaner")
                .build();
            dialog.present(app_ref.active_window().as_ref());
        });
        app.add_action(&about);
    });
    app.connect_activate(move |app| {
        if let Some(w) = app.active_window() {
            w.present();
            return;
        }
        let ui = Ui::new(app, client.clone());
        // Signal handlers only hold weak references, so the window keeps
        // the one strong reference for as long as it exists.
        let keep = RefCell::new(Some(ui.clone()));
        ui.window.connect_destroy(move |_| {
            keep.borrow_mut().take();
        });
        ui.window.present();
        ui.rebuild();
    });
    app.run_with_args::<&str>(&[])
}

#[derive(Default)]
struct State {
    items: Vec<Item>,
    checked: Vec<bool>,
    sizes: Vec<Option<u64>>,
    size_labels: Vec<gtk::Label>,
    section_labels: HashMap<Section, gtk::Label>,
}

#[derive(Default)]
struct Outcome {
    freed: u64,
    errors: Vec<String>,
    cancelled: bool,
}

struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    split: adw::NavigationSplitView,
    sidebar: gtk::ListBox,
    content: adw::NavigationPage,
    toolbar: adw::ToolbarView,
    stack: gtk::Stack,
    total: gtk::Label,
    clean: gtk::Button,
    preview: gtk::Button,
    refresh: gtk::Button,
    home: PathBuf,
    client: Arc<Client>,
    state: RefCell<State>,
    generation: Cell<u64>,
    busy: Cell<bool>,
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::Widget {
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 12);
    inner.set_margin_top(18);
    inner.set_margin_bottom(18);
    inner.set_margin_start(18);
    inner.set_margin_end(18);
    inner.append(child);
    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(760);
    clamp.set_child(Some(&inner));
    let sw = gtk::ScrolledWindow::new();
    sw.set_hscrollbar_policy(gtk::PolicyType::Never);
    sw.set_child(Some(&clamp));
    sw.upcast()
}

impl Ui {
    fn new(app: &adw::Application, client: Arc<Client>) -> Rc<Ui> {
        let home = glib::home_dir();

        // Sidebar
        let sidebar = gtk::ListBox::new();
        sidebar.add_css_class("navigation-sidebar");
        let add_heading = |text: &str| {
            let row = gtk::ListBoxRow::new();
            row.set_selectable(false);
            row.set_activatable(false);
            let l = label(text, &["sidebar-heading"]);
            l.set_xalign(0.0);
            row.set_child(Some(&l));
            sidebar.append(&row);
        };
        let add_page = |name: &str, title: &str| {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(name);
            let l = gtk::Label::new(Some(title));
            l.set_xalign(0.0);
            row.set_child(Some(&l));
            sidebar.append(&row);
        };
        add_heading("Clean");
        add_page(OVERVIEW, "Overview");
        for s in Section::ALL {
            if s != Section::Leftovers {
                add_page(s.id(), s.title());
            }
        }
        add_heading("Tools");
        add_page(Section::Leftovers.id(), Section::Leftovers.title());
        add_page(GNOME, "GNOME privacy");
        add_page(LIMITS, "Journal limits");

        let sidebar_scroll = gtk::ScrolledWindow::new();
        sidebar_scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
        sidebar_scroll.set_child(Some(&sidebar));
        let sidebar_toolbar = adw::ToolbarView::new();
        sidebar_toolbar.add_top_bar(&adw::HeaderBar::new());
        sidebar_toolbar.set_content(Some(&sidebar_scroll));
        let sidebar_page = adw::NavigationPage::new(&sidebar_toolbar, "LinuxCleaner");

        // Content
        let stack = gtk::Stack::new();
        let header = adw::HeaderBar::new();
        let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh.set_tooltip_text(Some("Scan again"));
        let menu = gio::Menu::new();
        menu.append(Some("About LinuxCleaner"), Some("app.about"));
        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_menu_model(Some(&menu));
        header.pack_end(&menu_button);
        header.pack_end(&refresh);

        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bottom.add_css_class("bottom");
        let total = label("", &["total"]);
        total.set_hexpand(true);
        total.set_xalign(1.0);
        let preview = gtk::Button::with_label("Preview");
        let clean = gtk::Button::with_label("Clean");
        clean.add_css_class("destructive-action");
        bottom.append(&total);
        bottom.append(&preview);
        bottom.append(&clean);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_bottom_bar(&bottom);
        toolbar.set_content(Some(&stack));
        let content = adw::NavigationPage::new(&toolbar, "Overview");

        let split = adw::NavigationSplitView::new();
        split.set_sidebar(Some(&sidebar_page));
        split.set_content(Some(&content));
        split.set_min_sidebar_width(180.0);
        split.set_max_sidebar_width(220.0);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("LinuxCleaner")
            .default_width(1000)
            .default_height(700)
            .content(&toasts)
            .build();
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            640.0,
            adw::LengthUnit::Sp,
        ));
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(breakpoint);

        let ui = Rc::new(Ui {
            window,
            toasts,
            split,
            sidebar,
            content,
            toolbar,
            stack,
            total,
            clean,
            preview,
            refresh,
            home,
            client,
            state: RefCell::new(State::default()),
            generation: Cell::new(0),
            busy: Cell::new(false),
        });

        let loading = adw::Spinner::new();
        loading.set_size_request(32, 32);
        loading.set_halign(gtk::Align::Center);
        loading.set_valign(gtk::Align::Center);
        ui.stack.add_named(&loading, Some(OVERVIEW));
        ui.stack.add_named(&crate::gnome::page(), Some(GNOME));
        ui.stack.add_named(&crate::limits::page(&ui.toasts, ui.client.clone()), Some(LIMITS));

        let weak = Rc::downgrade(&ui);
        ui.sidebar.connect_row_selected(move |_, row| {
            if let (Some(ui), Some(row)) = (weak.upgrade(), row) {
                ui.show_page(&row.widget_name());
            }
        });
        ui.select_page(OVERVIEW);
        let weak = Rc::downgrade(&ui);
        ui.refresh.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.rebuild();
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.clean.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.on_clean();
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.preview.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.on_preview();
            }
        });
        ui
    }

    fn page_title(name: &str) -> &'static str {
        match name {
            OVERVIEW => "Overview",
            GNOME => "GNOME privacy",
            LIMITS => "Journal limits",
            _ => Section::ALL.iter().find(|s| s.id() == name).map(|s| s.title()).unwrap_or(""),
        }
    }

    fn show_page(&self, name: &str) {
        if self.stack.child_by_name(name).is_none() {
            return;
        }
        self.stack.set_visible_child_name(name);
        self.content.set_title(Self::page_title(name));
        self.toolbar.set_reveal_bottom_bars(name != GNOME && name != LIMITS);
        self.split.set_show_content(true);
    }

    fn select_page(&self, name: &str) {
        let mut child = self.sidebar.first_child();
        while let Some(w) = child {
            if let Some(row) = w.downcast_ref::<gtk::ListBoxRow>() {
                if row.widget_name() == name {
                    self.sidebar.select_row(Some(row));
                    return;
                }
            }
            child = w.next_sibling();
        }
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh.set_sensitive(!busy);
        self.preview.set_sensitive(!busy);
        self.clean.set_label(if busy { "Cleaning…" } else { "Clean" });
        self.update_total();
    }

    /// Finds everything again and rebuilds the cleaning pages.
    fn rebuild(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.refresh.set_sensitive(false);
        let weak = Rc::downgrade(self);
        let home = self.home.clone();
        glib::spawn_future_local(async move {
            let Ok(items) = gio::spawn_blocking(move || items::build(&home)).await else { return };
            let Some(ui) = weak.upgrade() else { return };
            if ui.generation.get() != generation {
                return;
            }
            ui.install_items(items);
            ui.refresh.set_sensitive(!ui.busy.get());
            ui.scan(generation);
        });
    }

    fn install_items(self: &Rc<Self>, items: Vec<Item>) {
        let current = self.stack.visible_child_name().map(|s| s.to_string());
        {
            let mut st = self.state.borrow_mut();
            st.checked = items.iter().map(|i| i.default_on).collect();
            st.sizes = vec![None; items.len()];
            st.size_labels = items.iter().map(|_| label("…", &["size"])).collect();
            st.section_labels = Section::ALL.iter().map(|s| (*s, label("…", &["size"]))).collect();
            st.items = items;
        }
        for name in std::iter::once(OVERVIEW).chain(Section::ALL.iter().map(|s| s.id())) {
            if let Some(child) = self.stack.child_by_name(name) {
                self.stack.remove(&child);
            }
        }
        self.stack.add_named(&self.overview_page(), Some(OVERVIEW));
        for s in Section::ALL {
            self.stack.add_named(&self.section_page(s), Some(s.id()));
        }
        self.show_page(current.as_deref().unwrap_or(OVERVIEW));
        self.update_total();
    }

    fn overview_page(self: &Rc<Self>) -> gtk::Widget {
        let st = self.state.borrow();
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        for s in Section::ALL {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(s.title());
            row.set_activatable(true);
            row.add_suffix(&st.section_labels[&s]);
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.select_page(s.id());
                }
            });
            list.append(&row);
        }
        scrolled(&list)
    }

    fn section_page(self: &Rc<Self>, section: Section) -> gtk::Widget {
        let st = self.state.borrow();
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        let mut count = 0;
        for (i, item) in st.items.iter().enumerate().filter(|(_, it)| it.section == section) {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&item.name);
            if !item.detail.is_empty() {
                row.set_subtitle(&item.detail);
            }
            if item.detail.starts_with('/') || item.detail.starts_with('~') {
                row.add_css_class("path-row");
            }
            let check = gtk::CheckButton::new();
            check.set_active(st.checked[i]);
            check.set_valign(gtk::Align::Center);
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            row.add_suffix(&st.size_labels[i]);
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |c| {
                if let Some(ui) = weak.upgrade() {
                    if let Some(v) = ui.state.borrow_mut().checked.get_mut(i) {
                        *v = c.is_active();
                    }
                    ui.update_total();
                }
            });
            list.append(&row);
            count += 1;
        }
        if count == 0 {
            let empty = label("Nothing found", &["dim-label"]);
            empty.set_margin_top(24);
            return scrolled(&empty);
        }
        scrolled(&list)
    }

    fn scan(self: &Rc<Self>, generation: u64) {
        let kinds: Vec<Kind> = self.state.borrow().items.iter().map(|i| i.kind.clone()).collect();
        let weak = Rc::downgrade(self);
        let home = self.home.clone();
        glib::spawn_future_local(async move {
            for (i, kind) in kinds.into_iter().enumerate() {
                let home = home.clone();
                let size = gio::spawn_blocking(move || items::size_of(&kind, &home)).await.unwrap_or(0);
                let Some(ui) = weak.upgrade() else { return };
                if ui.generation.get() != generation {
                    return;
                }
                ui.set_size(i, size);
            }
        });
    }

    fn set_size(&self, i: usize, size: u64) {
        let mut st = self.state.borrow_mut();
        st.sizes[i] = Some(size);
        st.size_labels[i].set_text(&format_size(size));
        let section = st.items[i].section;
        let (sum, done) = st
            .items
            .iter()
            .zip(&st.sizes)
            .filter(|(it, _)| it.section == section)
            .fold((0, true), |(sum, done), (_, s)| (sum + s.unwrap_or(0), done && s.is_some()));
        let text = if done { format_size(sum) } else { format!("{}…", format_size(sum)) };
        st.section_labels[&section].set_text(&text);
        drop(st);
        self.update_total();
    }

    fn selected(&self) -> (Vec<Item>, u64) {
        let st = self.state.borrow();
        let mut items = Vec::new();
        let mut total = 0;
        for (i, item) in st.items.iter().enumerate() {
            if st.checked[i] {
                items.push(item.clone());
                total += st.sizes[i].unwrap_or(0);
            }
        }
        (items, total)
    }

    fn update_total(&self) {
        let (items, total) = self.selected();
        if items.is_empty() {
            self.total.set_text("");
        } else {
            self.total.set_text(&format!("{} selected", format_size(total)));
        }
        self.clean.set_sensitive(!items.is_empty() && !self.busy.get());
    }

    fn on_preview(self: &Rc<Self>) {
        let (items, _) = self.selected();
        if items.is_empty() {
            return;
        }
        let home = self.home.clone();
        let weak = Rc::downgrade(self);
        self.preview.set_sensitive(false);
        glib::spawn_future_local(async move {
            let text = gio::spawn_blocking(move || {
                let mut out = String::new();
                for item in &items {
                    out.push_str(&item.name);
                    out.push('\n');
                    let lines = items::preview(item, &home);
                    if lines.is_empty() {
                        out.push_str("  nothing to clean\n");
                    }
                    for line in lines.iter().take(PREVIEW_LINES_PER_ITEM) {
                        out.push_str("  ");
                        out.push_str(line);
                        out.push('\n');
                    }
                    if lines.len() > PREVIEW_LINES_PER_ITEM {
                        out.push_str(&format!("  and {} more\n", lines.len() - PREVIEW_LINES_PER_ITEM));
                    }
                    out.push('\n');
                }
                out
            })
            .await
            .unwrap_or_default();
            let Some(ui) = weak.upgrade() else { return };
            ui.preview.set_sensitive(!ui.busy.get());
            ui.show_text("Preview", &text);
        });
    }

    fn show_text(&self, title: &str, text: &str) {
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_monospace(true);
        view.add_css_class("log");
        view.set_left_margin(14);
        view.set_right_margin(14);
        view.set_top_margin(12);
        view.set_bottom_margin(12);
        view.buffer().set_text(text);
        let sw = gtk::ScrolledWindow::new();
        sw.set_child(Some(&view));
        sw.set_vexpand(true);
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());
        tv.set_content(Some(&sw));
        let dialog = adw::Dialog::new();
        dialog.set_title(title);
        dialog.set_content_width(760);
        dialog.set_content_height(540);
        dialog.set_child(Some(&tv));
        dialog.present(Some(&self.window));
    }

    fn on_clean(self: &Rc<Self>) {
        let (items, total) = self.selected();
        if items.is_empty() || self.busy.get() {
            return;
        }
        let dialog = adw::AlertDialog::new(Some(&format!("Delete {}?", format_size(total))), Some("This can't be undone."));
        dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "delete" {
                if let Some(ui) = weak.upgrade() {
                    ui.run_clean(items.clone());
                }
            }
        });
        dialog.present(Some(&self.window));
    }

    fn run_clean(self: &Rc<Self>, items: Vec<Item>) {
        self.set_busy(true);
        let home = self.home.clone();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || clean(&home, &items, &client)).await;
            let Some(ui) = weak.upgrade() else { return };
            ui.set_busy(false);
            match outcome {
                Ok(o) => ui.show_outcome(o),
                Err(_) => ui.toasts.add_toast(adw::Toast::new("Cleaning failed")),
            }
            ui.rebuild();
        });
    }

    fn show_outcome(&self, o: Outcome) {
        let mut msg = format!("Freed {}", format_size(o.freed));
        if o.cancelled {
            msg = if o.freed == 0 && o.errors.is_empty() {
                "Cancelled".into()
            } else {
                format!("{msg}. System items were skipped.")
            };
        }
        self.toasts.add_toast(adw::Toast::new(&msg));
        if !o.errors.is_empty() {
            let mut body: Vec<String> = o.errors.iter().take(12).cloned().collect();
            if o.errors.len() > 12 {
                body.push(format!("and {} more", o.errors.len() - 12));
            }
            let dialog = adw::AlertDialog::new(Some("Some things weren't cleaned"), Some(&body.join("\n")));
            dialog.add_response("close", "Close");
            dialog.present(Some(&self.window));
        }
    }
}

/// Runs on a worker thread. Home items are cleaned here as the user,
/// system items go to the helper in one request.
fn clean(home: &std::path::Path, items: &[Item], client: &Client) -> Outcome {
    let mut out = Outcome::default();
    let running = home::running_processes();
    match Root::open(home) {
        Ok(root) => {
            for item in items {
                let report = match &item.kind {
                    Kind::Home(def) => home::clean(def, &root, &running),
                    Kind::Leftover(rel) => root.remove(rel),
                    Kind::System(_) => continue,
                };
                out.freed += report.freed;
                out.errors.extend(report.errors);
            }
        }
        Err(e) => out.errors.push(format!("{}: {e}", home.display())),
    }

    let actions: Vec<SystemAction> = items
        .iter()
        .filter_map(|i| match &i.kind {
            Kind::System(a) => Some(a.clone()),
            _ => None,
        })
        .collect();
    if !actions.is_empty() {
        match client.request(&Request::new(Op::Clean { actions })) {
            Ok(resp) => {
                if let Some(e) = resp.error {
                    out.errors.push(e);
                }
                for r in resp.reports {
                    out.freed += r.freed;
                    out.errors.extend(r.errors);
                }
            }
            Err(HelperError::Cancelled) => out.cancelled = true,
            Err(HelperError::Failed(e)) => out.errors.push(e),
        }
    }
    out
}
