fn main() {
    println!("cargo:rerun-if-changed=broker.rc");
    println!("cargo:rerun-if-changed=broker.manifest");
    println!("cargo:rerun-if-changed=worker.rc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "broker.rc",
            ["explorer-extension-broker"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("compile Windows broker resources");
        embed_resource::compile_for(
            "worker.rc",
            ["explorer-extension-worker"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("compile Windows worker resources");
    }
}
