use gtk4::prelude::*;
use gtk4::{self as gtk};

use crate::model::ProjectConfig;
use crate::pty_manager::{ProcessManager, ServiceKey};

pub fn count_active_services(manager: &ProcessManager, project: &ProjectConfig) -> usize {
    project
        .services
        .iter()
        .filter(|svc| {
            manager
                .status(&ServiceKey::new(&project.id, &svc.id))
                .is_active()
        })
        .count()
}

pub fn build_sidebar_row(
    project: &ProjectConfig,
    active_count: usize,
    total_count: usize,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_widget_name(&project.id);

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    hbox.set_margin_top(8);
    hbox.set_margin_bottom(8);
    hbox.set_margin_start(6);
    hbox.set_margin_end(6);

    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.set_valign(gtk::Align::Center);
    dot.add_css_class("status-dot");
    dot.add_css_class(if active_count > 0 {
        "status-dot-running"
    } else {
        "status-dot-idle"
    });
    hbox.append(&dot);

    let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_col.set_hexpand(true);

    let title = gtk::Label::builder()
        .label(&project.name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["heading"])
        .build();
    text_col.append(&title);

    if !project.description.is_empty() {
        let sub = gtk::Label::builder()
            .label(&project.description)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build();
        text_col.append(&sub);
    }
    hbox.append(&text_col);

    let badge = gtk::Label::builder()
        .label(format!("{active_count}/{total_count}"))
        .valign(gtk::Align::Center)
        .css_classes(if active_count > 0 {
            vec!["sidebar-counter", "sidebar-counter-active"]
        } else {
            vec!["sidebar-counter"]
        })
        .build();
    hbox.append(&badge);

    row.set_child(Some(&hbox));
    row
}
