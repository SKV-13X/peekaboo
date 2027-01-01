fn main() {
    println!("cargo:rerun-if-changed=assets/peekaboo.rc");
    println!("cargo:rerun-if-changed=assets/peekaboo.manifest");
    println!("cargo:rerun-if-changed=assets/peekaboo.ico");
    embed_resource::compile_for("assets/peekaboo.rc", ["peekaboo"], embed_resource::NONE).manifest_required().unwrap();
}
