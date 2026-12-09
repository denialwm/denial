//! Render-node-only, offscreen paced transfer probe. Never opens a KMS device.

use denial_kms::gpu_transfer;

fn main() {
    // The probe always records transfer timings.
    // SAFETY: nothing else runs yet, so no thread reads the environment.
    unsafe { std::env::set_var("DENIAL_RENDER_AUDIT", "1") };
    {
        use tracing_subscriber::prelude::*;

        let filter = denial_core::log_filter::LogFilter::from_default_env_or("info");
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_filter(filter),
            )
            .init();
    }
    if let Err(error) = gpu_transfer::benchmark::run() {
        eprintln!("transfer benchmark failed: {error}");
        std::process::exit(1);
    }
}
