fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a != "--require-hardware") || args.len() > 1 {
        return Err("usage: compute_probe [--require-hardware]".into());
    }
    let report =
        visualysium_gpu::adapter::block_on(visualysium_gpu::compute_probe(!args.is_empty()))?;
    print!("{report}");
    Ok(())
}
