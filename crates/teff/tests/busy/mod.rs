use std::io::ErrorKind;
use std::process::{Command, Output};
use std::time::Duration;

/// Runs `cmd` like `Command::output`, retrying only ETXTBSY (`ExecutableFileBusy`) with backoff.
#[allow(dead_code)]
pub fn output_retrying_busy(cmd: &mut Command) -> std::io::Result<Output> {
    // 10 ms doubling to a 500 ms cap: 15 sleeps, about 5.1 s in all.
    const RETRIES: u32 = 15;
    let mut delay = Duration::from_millis(10);
    for _ in 0..RETRIES {
        match cmd.output() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(500));
            }
            other => return other,
        }
    }
    cmd.output()
}
