// Compiles the crate's test proto (`proto/greeter.proto`) into `$OUT_DIR`.
// Applications do not use this build script: each app compiles its own
// `proto/*.proto` files in its own `build.rs` (proto-first workflow, see the
// crate docs).
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure().compile_protos(&["proto/greeter.proto"], &["proto"])?;
    Ok(())
}
