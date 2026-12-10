use std::process::Command;

fn main() {
    let d = "x";
    let _ = Command::new("ls").arg(d).status();
}
