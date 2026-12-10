use std::path::PathBuf;

fn open(root: &PathBuf) -> PathBuf {
    root.join("static")
}
