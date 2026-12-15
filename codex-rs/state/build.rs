fn main() {
    // SQLx embeds the files it saw at compile time. Watch the directory so a new migration also invalidates a cached build.
    println!("cargo:rerun-if-changed=thread_history_migrations");
}
