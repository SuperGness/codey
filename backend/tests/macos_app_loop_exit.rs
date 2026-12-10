#[cfg(target_os = "macos")]
fn main() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    const SUBPROCESS_ENV: &str = "CODEY_TEST_MACOS_APP_LOOP_EXIT";
    if std::env::var_os(SUBPROCESS_ENV).is_some() {
        codey_lib::__test_only_run_macos_application(|| {
            std::thread::sleep(Duration::from_millis(50));
            Ok(())
        })
        .expect("run_macos_application should exit cleanly");
        return;
    }

    let test_binary = std::env::current_exe().expect("current test binary path");
    let mut child = Command::new(test_binary)
        .env(SUBPROCESS_ENV, "1")
        .spawn()
        .expect("spawn macOS app loop subprocess test");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll subprocess status") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("run_macos_application did not exit within 5 seconds");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        status.success(),
        "macOS app loop subprocess failed with status: {status}"
    );
}

#[cfg(not(target_os = "macos"))]
fn main() {}
