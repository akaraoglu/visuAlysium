use super::*;

pub(super) struct Provisional {
    canvas: Canvas,
    transaction: RefCell<Option<(TabId, browser::FileSignature)>>,
}

pub(super) struct Origin {
    pub page: glib::GString,
    pub viewer: bool,
    pub focus: Option<glib::WeakRef<gtk::Widget>>,
}

impl Provisional {
    pub(super) fn mount(surface: &gtk::Overlay) -> Self {
        let canvas = Canvas::default();
        canvas.set_widget_name("viewer-provisional-canvas");
        canvas.set_can_target(false);
        canvas.set_visible(false);
        canvas.set_preview_smoothing(true);
        surface.add_overlay(&canvas);
        Self {
            canvas,
            transaction: RefCell::new(None),
        }
    }

    pub(super) fn show(
        &self,
        ticket: TabId,
        signature: browser::FileSignature,
        texture: gdk::Texture,
        dimensions: [u32; 2],
    ) {
        self.canvas.install_editor(
            ticket,
            Some(texture),
            None,
            dimensions,
            crate::view::View::default(),
            [None, None],
        );
        self.transaction.replace(Some((ticket, signature)));
        self.canvas.set_visible(true);
    }

    pub(super) fn ticket(&self) -> Option<TabId> {
        self.transaction
            .borrow()
            .as_ref()
            .map(|(ticket, _)| *ticket)
    }

    pub(super) fn matches(&self, ticket: TabId, source: &viewing::ViewSource) -> bool {
        self.transaction
            .borrow()
            .as_ref()
            .filter(|(id, _)| *id == ticket)
            .is_none_or(|(_, (path, bytes, modified))| {
                source.path == *path && source.stamp.matches_listing(*bytes, *modified)
            })
    }

    pub(super) fn clear(&self, ticket: TabId) {
        if self
            .transaction
            .borrow_mut()
            .take_if(|(id, _)| *id == ticket)
            .is_some()
        {
            self.canvas.set_visible(false);
            self.canvas.clear_editor();
        }
    }
}
