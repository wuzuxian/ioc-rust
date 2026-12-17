// proto-first workflow: the application owns its proto pipeline; the
// framework only carries the server lifecycle.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure().compile_protos(&["proto/greeter.proto"], &["proto"])?;
    Ok(())
}
