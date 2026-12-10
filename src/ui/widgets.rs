//! 提供列表清理、标签、图标按钮和封面容器等可复用的 GTK 组件工具。

use adw::prelude::*;
use gtk::pango;

pub fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub fn clear_list(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

pub fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    label.add_css_class(class);
    label
}

pub fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button
}

pub fn artwork_box(icon: &str, size: i32) -> (gtk::Overlay, gtk::Picture) {
    let cover = gtk::Overlay::new();
    cover.set_height_request(size);
    cover.set_overflow(gtk::Overflow::Hidden);
    cover.add_css_class("artwork");
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size((size / 3).clamp(17, 36));
    cover.set_child(Some(&image));
    let picture = gtk::Picture::builder()
        .can_shrink(true)
        .content_fit(gtk::ContentFit::Cover)
        .build();
    cover.add_overlay(&picture);
    (cover, picture)
}
