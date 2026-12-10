use std::process::Command;

fn main() {
    let d = "x";
    let _ = Command::new("sh").arg("-c").arg(format!("ls {d}")).status();
}
