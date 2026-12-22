use embed_manifest::manifest::ExecutionLevel;

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Windows allows writing to a raw disk only for an administrator.
        let manifest = embed_manifest::new_manifest("Barnacle")
            .requested_execution_level(ExecutionLevel::RequireAdministrator);
        embed_manifest::embed_manifest(manifest).expect("маніфест Windows");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
