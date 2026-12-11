//! cargo run -p visualysium-formats --example headless_edit -- INPUT OUTPUT.exr EV
use std::{fs::File, sync::Arc};
use visualysium_core::{ops::OperationKind, *};
use visualysium_formats::{metadata::MetadataPolicy, raw::RawSettings, *};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 {
        return Err("usage: headless_edit INPUT OUTPUT.exr EV".into());
    }
    let limits = ResourceLimits::new(100_000_000, 1_600_000_000, 512_000_000)?;
    let cancel = CancelToken::default();
    let blobs: Arc<dyn BlobStore> = Arc::new(MemoryBlobStore::default());
    let imported = import(
        &mut File::open(&args[1])?,
        &ImportOptions {
            limits: limits.clone(),
            profile_policy: ProfilePolicy::HonorEmbedded,
            raw: RawSettings::default(),
            metadata: MetadataPolicy::Keep,
            strict_nonfinite: true,
        },
        blobs.as_ref(),
        &cancel,
    )?;
    println!("{}", imported.provenance.detail);
    for warning in &imported.warnings {
        println!("warning: {warning}");
    }
    let layer = imported.initial.roots()[0];
    let mut document = Document::new(imported.initial, imported.sources, HistoryLimits::default())?;
    document.apply(
        document.revision(),
        EditCommand::SetOperation {
            layer,
            at: 0,
            operation: Operation::new(OperationKind::Exposure {
                ev: args[3].parse()?,
            })?,
        },
    )?;
    let snapshot = document.snapshot();
    let receipt = export(
        &snapshot,
        &mut File::create_new(&args[2])?,
        &ExportSettings {
            format: ExportFormat::ExrFloat,
            metadata: MetadataPolicy::default(),
            limits: limits.clone(),
        },
        &Renderer::cpu(limits),
        &cancel,
    )?;
    println!("{} bytes: {}", receipt.bytes, receipt.detail);
    Ok(())
}
