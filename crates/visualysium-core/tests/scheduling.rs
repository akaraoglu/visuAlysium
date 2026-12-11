use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Condvar, Mutex,
};
use visualysium_core::*;
struct LostBackend {
    entered: Mutex<mpsc::Sender<()>>,
    released: (Mutex<bool>, Condvar),
    first: AtomicBool,
}
impl RenderBackend for LostBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 7,
            hardware: true,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, _: &RenderPlan, ctx: &RenderContext) -> Result<RenderedTiles, RenderError> {
        ctx.cancel.check()?;
        if !self.first.swap(true, Ordering::SeqCst) {
            self.entered.lock().unwrap().send(()).unwrap();
            let mut released = self.released.0.lock().unwrap();
            while !*released {
                released = self.released.1.wait(released).unwrap();
            }
        }
        Err(RenderError::DeviceLost)
    }
}
fn document() -> Document {
    let blobs = MemoryBlobStore::default();
    let frame =
        LinearFrame::new(1, 1, vec![-2., 4., 0.5, 0.25], &ResourceLimits::default()).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "generated".into(),
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], blobs.shared()).unwrap());
    Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap()
}
fn request(d: &Document) -> RenderRequest {
    RenderRequest {
        snapshot: d.snapshot(),
        preview: None,
        view_epoch: 0,
        roi: RectI {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        mip: 0,
        purpose: RenderPurpose::Interactive,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
#[test]
fn visible_queue_cancellation_device_loss_and_content_reuse() {
    let mut d = document();
    let before = d.snapshot().state_id;
    let (tx, rx) = mpsc::channel();
    let backend = Arc::new(LostBackend {
        entered: Mutex::new(tx),
        released: (Mutex::new(false), Condvar::new()),
        first: AtomicBool::new(false),
    });
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        d.snapshot().sources.blobs().clone(),
        Some(backend.clone()),
    )
    .unwrap();
    let first = renderer.submit(request(&d)).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let cancelled = renderer.submit(request(&d)).unwrap();
    let third = renderer.submit(request(&d)).unwrap();
    assert!(matches!(
        renderer.submit(request(&d)),
        Err(CoreError::ResourceLimit(LimitKind::Queue))
    ));
    cancelled.cancel();
    *backend.released.0.lock().unwrap() = true;
    backend.released.1.notify_all();
    let first = first.wait().unwrap();
    assert!(first.stats.cpu_fallback);
    assert_eq!(first.pixels.tiles[0].1.sample(0, 0), &[-2., 4., 0.5, 0.25]);
    assert!(matches!(
        cancelled.wait(),
        Err(RenderError::Core(CoreError::Cancelled))
    ));
    let third = third.wait().unwrap();
    assert!(Arc::ptr_eq(
        &first.pixels.tiles[0].1,
        &third.pixels.tiles[0].1
    ));
    assert_eq!(d.snapshot().state_id, before);
    let p = dependency_plan(request(&d)).unwrap().tasks[0].output;
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                name: Some("renamed".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_ne!(d.snapshot().state_id, before);
    assert_eq!(dependency_plan(request(&d)).unwrap().tasks[0].output, p);
}
