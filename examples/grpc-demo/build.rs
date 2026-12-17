// proto-first workflow: the application owns its proto pipeline; the
// framework only carries the server lifecycle. A file descriptor set is
// emitted so reflection (when enabled) can describe the application's own
// services.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = std::env::var("OUT_DIR")?;
    tonic_prost_build::configure()
        .file_descriptor_set_path(format!("{out_dir}/greeter_descriptor.bin"))
        .compile_protos(&["proto/greeter.proto"], &["proto"])?;
    Ok(())
}
