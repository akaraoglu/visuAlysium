use gtk::{glib, prelude::*};
use std::{cell::RefCell, collections::HashMap};

type Fallback = &'static [&'static str];
type Binding = (glib::WeakRef<gtk::Image>, Fallback);

#[derive(Default)]
pub(crate) struct Icons {
    cache: RefCell<HashMap<Fallback, Option<&'static str>>>,
    bindings: RefCell<HashMap<usize, Binding>>,
}

impl Icons {
    pub fn bind(&self, image: &gtk::Image, fallback: Fallback) {
        let key = image.as_ptr() as usize;
        let same = self
            .bindings
            .borrow()
            .get(&key)
            .is_some_and(|(_, current)| std::ptr::eq(*current, fallback));
        if !same {
            self.bindings
                .borrow_mut()
                .insert(key, (image.downgrade(), fallback));
        }
        self.paint(image, fallback);
    }

    pub fn invalidate(&self) {
        self.cache.borrow_mut().clear();
        let bindings = self.bindings.take();
        for (_, (image, fallback)) in bindings {
            if let Some(image) = image.upgrade() {
                self.bind(&image, fallback);
            }
        }
    }

    fn resolve(&self, fallback: Fallback, has_icon: impl Fn(&str) -> bool) -> Option<&'static str> {
        *self.cache.borrow_mut().entry(fallback).or_insert_with(|| {
            fallback
                .iter()
                .copied()
                .find(|name| has_icon(name))
                .or_else(|| fallback.last().copied())
        })
    }

    fn paint(&self, image: &gtk::Image, fallback: Fallback) {
        let name = self.resolve(fallback, |name| {
            gtk::IconTheme::for_display(&image.display()).has_icon(name)
        });
        if image.icon_name().as_deref() != name {
            image.set_icon_name(name);
        }
    }
}

pub(crate) const FOLDER: &[&str] = &["folder", "folder-symbolic"];
pub(crate) const IMAGE: &[&str] = &["image-x-generic", "image-x-generic-symbolic"];
pub(crate) const TEXT: &[&str] = &["text-x-generic", "text-x-generic-symbolic"];
pub(crate) const FILE: &[&str] = &["application-octet-stream", "text-x-generic-symbolic"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_resolution_is_cached_until_theme_invalidation() {
        let icons = Icons::default();
        assert_eq!(icons.resolve(IMAGE, |_| false), IMAGE.last().copied());
        assert_eq!(icons.resolve(FOLDER, |_| true), FOLDER.first().copied());
        assert_eq!(
            icons.resolve(IMAGE, |_| panic!("cached")),
            IMAGE.last().copied()
        );
        icons.invalidate();
        assert_eq!(icons.resolve(IMAGE, |_| true), IMAGE.first().copied());
    }
}
