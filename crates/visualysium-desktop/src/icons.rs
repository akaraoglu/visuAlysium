use gtk::{gio, glib, prelude::*};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

type Binding = (glib::WeakRef<gtk::Image>, PathBuf, &'static [&'static str]);

#[derive(Default)]
pub(crate) struct Icons {
    cache: RefCell<HashMap<PathBuf, Option<gio::FileInfo>>>,
    bindings: RefCell<HashMap<usize, Binding>>,
    pending: RefCell<HashMap<PathBuf, gio::Cancellable>>,
}

impl Icons {
    pub fn bind(
        self: &Rc<Self>,
        image: &gtk::Image,
        path: &Path,
        fallback: &'static [&'static str],
    ) {
        self.bindings.borrow_mut().insert(
            image.as_ptr() as usize,
            (image.downgrade(), path.to_owned(), fallback),
        );
        if let Some(info) = self.cache.borrow().get(path) {
            Self::paint(image, info.as_ref(), fallback);
            return;
        }
        Self::paint(image, None, fallback);
        if self.pending.borrow().contains_key(path) {
            return;
        }
        let path = path.to_owned();
        let cancel = gio::Cancellable::new();
        self.pending
            .borrow_mut()
            .insert(path.clone(), cancel.clone());
        let weak = Rc::downgrade(self);
        let guard = cancel.clone();
        gio::File::for_path(&path).query_info_async(
            "standard::icon,standard::content-type",
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT_IDLE,
            Some(&cancel),
            move |result| {
                let Some(icons) = weak.upgrade().filter(|_| !guard.is_cancelled()) else {
                    return;
                };
                icons.pending.borrow_mut().remove(&path);
                let info = result.ok();
                icons
                    .bindings
                    .borrow_mut()
                    .retain(|_, (image, bound, fallback)| {
                        let Some(image) = image.upgrade() else {
                            return false;
                        };
                        if *bound == path {
                            Self::paint(&image, info.as_ref(), fallback);
                        }
                        true
                    });
                let mut cache = icons.cache.borrow_mut();
                if cache.len() >= 1024 {
                    cache.clear();
                }
                cache.insert(path, info);
            },
        );
    }

    pub fn invalidate(self: &Rc<Self>) {
        for (_, cancel) in self.pending.borrow_mut().drain() {
            cancel.cancel();
        }
        self.cache.borrow_mut().clear();
        let bindings = std::mem::take(&mut *self.bindings.borrow_mut());
        for (_, (image, path, fallback)) in bindings {
            if let Some(image) = image.upgrade() {
                self.bind(&image, &path, fallback);
            }
        }
    }

    fn paint(image: &gtk::Image, info: Option<&gio::FileInfo>, fallback: &[&str]) {
        let theme = gtk::IconTheme::for_display(&image.display());
        for icon in [
            info.and_then(gio::FileInfo::icon),
            info.and_then(gio::FileInfo::content_type)
                .map(|kind| gio::content_type_get_icon(&kind)),
        ]
        .into_iter()
        .flatten()
        {
            let paintable = theme.lookup_by_gicon(
                &icon,
                image.pixel_size(),
                image.scale_factor(),
                image.direction(),
                gtk::IconLookupFlags::empty(),
            );
            if theme.has_gicon(&icon) && !paintable.is_symbolic() {
                image.set_from_gicon(&icon);
                return;
            }
        }
        let name = fallback
            .iter()
            .copied()
            .find(|name| theme.has_icon(name))
            .or_else(|| fallback.last().copied());
        image.set_icon_name(name);
    }
}

pub(crate) const FOLDER: &[&str] = &["folder", "folder-symbolic"];
pub(crate) const IMAGE: &[&str] = &["image-x-generic", "image-x-generic-symbolic"];
pub(crate) const TEXT: &[&str] = &["text-x-generic", "text-x-generic-symbolic"];
pub(crate) const FILE: &[&str] = &["application-octet-stream", "text-x-generic-symbolic"];
