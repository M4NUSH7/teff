use std::path::PathBuf;

fn open(root: &PathBuf, filename: &str) -> PathBuf {
    root.join(filename)
}
